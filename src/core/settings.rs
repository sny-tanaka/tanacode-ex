//! 設定、接続、エージェント定義、人のステータス。

use super::{Core, Effect, Failure};
use crate::{
    avatar_id::Avatar,
    channel::{self, Member},
    settings::{self, ConnectionProfile},
    stamp::{self, Look, Stamp},
    status::UserStatus,
    store::StoredTemplate,
};

impl Core {
    /// 設定を書きます。
    pub(crate) fn save_settings(&mut self) -> Result<(), Failure> {
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_settings(&self.settings)
        {
            return Err(self.save_failed(error));
        }
        Ok(())
    }

    /// 登録した接続。
    pub(crate) fn connection_profile(&self, id: &str) -> Option<&ConnectionProfile> {
        self.settings
            .connections
            .iter()
            .find(|profile| profile.id == id)
    }

    /// 既定の接続。選んでいる接続が無くなっていれば、登録した最初の接続。
    pub(crate) fn default_connection(&self) -> Option<&ConnectionProfile> {
        self.settings
            .provider
            .as_deref()
            .and_then(|id| self.connection_profile(id))
            .or_else(|| self.settings.connections.first())
    }

    /// エージェント定義（ID）。
    pub(crate) fn template(&self, id: &str) -> Option<&StoredTemplate> {
        self.templates.iter().find(|template| template.id == id)
    }

    /// エージェント定義を一覧に入れ（同じ ID なら置き換え）、書きます。書けなくても、開いている間は一覧に残します。
    pub(in crate::core) fn save_template(
        &mut self,
        template: StoredTemplate,
    ) -> Result<(), Failure> {
        let mut written = Ok(());
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_template(&template)
        {
            written = Err(self.save_failed(error));
        }
        match self.templates.iter().position(|t| t.id == template.id) {
            Some(position) => self.templates[position] = template,
            None => self.templates.push(template),
        }
        written
    }

    /// エージェント定義を削除します。作成したエージェントはそのまま残ります。
    pub(in crate::core) fn delete_template(&mut self, id: &str) -> Result<(), Failure> {
        let mut written = Ok(());
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.delete_template(id)
        {
            written = Err(self.save_failed(error));
        }
        self.templates.retain(|template| template.id != id);
        written
    }

    /// 取り込み中の終わりを過ぎていればアクティブに戻し、前に見たときからステータスが変わっていれば返します。
    /// `secs` は今の時刻（UNIX 秒）。
    pub(crate) fn status_changed(&mut self, secs: u64) -> Option<UserStatus> {
        self.presence.expire(secs);
        let status = self.presence.status();
        let previous = std::mem::replace(&mut self.last_status, status);
        (status != previous).then_some(status)
    }

    /// 削除を待っている（まだ元に戻せる）自作のスタンプか。待つ間は、画面にもエージェントにも出しません。
    pub(crate) fn stamp_removing(&self, name: &str) -> bool {
        self.removing_stamps.iter().any(|removing| removing == name)
    }

    /// スタンプの削除を取りやめます（「元に戻す」）。
    pub(crate) fn keep_stamp(&mut self, name: &str) {
        self.removing_stamps.retain(|removing| removing != name);
    }

    /// 待っていたスタンプの削除を、本当に行います。待っていなければ何もしません。すでに付いているものは、名前の最初の
    /// 文字で描かれます。
    pub(crate) fn commit_removed_stamp(&mut self, name: &str) {
        if !self.stamp_removing(name) {
            return;
        }
        self.keep_stamp(name);
        let before = self.settings.stamps.len();
        self.settings.stamps.retain(|stamp| stamp.name != name);
        if self.settings.stamps.len() != before {
            let _ = self.save_settings();
        }
    }

    /// 待っているスタンプの削除を、すべて本当に行います（アプリを閉じる前）。
    pub(crate) fn commit_removed_stamps(&mut self) {
        for name in self.removing_stamps.clone() {
            self.commit_removed_stamp(&name);
        }
    }

    /// 同梱と自作を合わせたスタンプ。
    /// 選べるスタンプ（同梱と自作）。消すのを待っている自作のスタンプは隠します。
    pub(crate) fn stamps(&self) -> Vec<Stamp> {
        stamp::all(&self.settings.stamps)
            .into_iter()
            .filter(|stamp| !self.stamp_removing(&stamp.name))
            .collect()
    }

    /// メンバーのアイコンと、画像が読めないときに代わりに使うテンプレート。
    pub(crate) fn avatar_of(&self, member: &Member) -> (Avatar, usize) {
        let (chosen, key) = match member {
            Member::User => (
                self.settings.user_icon.as_deref().and_then(Avatar::from_id),
                "user",
            ),
            // 画面に読み込んでいないアーカイブしたエージェントと、消したエージェント（名簿）の顔も出す。
            Member::Agent(key) => (
                match self.agent_index(key) {
                    Some(index) => self.agents[index].icon.clone(),
                    None => self
                        .archived_agents
                        .get(key)
                        .and_then(|agent| agent.icon.as_deref())
                        .and_then(Avatar::from_id),
                },
                key.as_str(),
            ),
        };
        let fallback = match Avatar::default_for(key) {
            Avatar::Template(index) => index,
            Avatar::Image(_) => 0,
        };
        (chosen.unwrap_or(Avatar::Template(fallback)), fallback)
    }

    /// 自作のスタンプを追加します。追加できなければ、理由を知らせたうえで同じ文を返します。
    pub(crate) fn add_stamp(&mut self, draft: &StampDraft) -> Result<(), String> {
        let Some(image) = draft.image.clone() else {
            let reason = self.l.t("stamp_needs_image");
            self.refuse(reason.clone());
            return Err(reason);
        };
        let name = draft.name.trim();
        // 消すのを待っている同じ名前のスタンプは、先に本当に消してから足す。
        self.effects.push(Effect::StampReplaced(name.to_owned()));
        self.commit_removed_stamp(name);
        if let Err(error) = stamp::check_new_name(&self.settings.stamps, name) {
            let reason = error.text(&self.l);
            self.refuse(reason.clone());
            return Err(reason);
        }
        self.settings.stamps.push(Stamp {
            look: Look::Image(image),
            name: name.to_owned(),
            meaning: draft.meaning.trim().to_owned(),
        });
        let _ = self.save_settings();
        Ok(())
    }

    /// 自作のスタンプを消します。すぐには消さず、取り消しのトーストが消えたときに消します
    /// （それまでは画面から隠すだけ）。
    pub(crate) fn remove_stamp(&mut self, name: &str) {
        let text = self.l.t("stamp_removed").replace("{name}", name);
        self.removing_stamps.push(name.to_owned());
        self.effects.push(Effect::StampRemoved {
            name: name.to_owned(),
            text,
        });
    }

    /// メンバーのアイコンを変えます（`None` で既定に戻す）。
    pub(crate) fn set_avatar(&mut self, member: &Member, avatar: Option<Avatar>) {
        match member {
            Member::User => {
                self.settings.user_icon = avatar.as_ref().map(Avatar::id);
                let _ = self.save_settings();
            }
            Member::Agent(key) => {
                if let Some(index) = self.agent_index(key) {
                    self.agents[index].icon = avatar;
                    self.save_agent(index);
                }
            }
        }
    }

    /// 自分の名前を変えます（空なら既定の名前）。エージェントと重なる名前や使えない名前なら、変えずに理由を出します。
    /// 過去の投稿とメンションの相手は名前ではなく「自分」（`Member::User`）として残しているので、新しい名前で表示されます。
    pub(crate) fn rename_user(&mut self, name: &str) -> bool {
        match self.check_user_name(name) {
            Ok(name) => {
                if name != self.user_name() {
                    self.settings.rename_user(name);
                    let _ = self.save_settings();
                    // 案内の欄に残った書きかけや候補で、決めた名前を上書きしない。
                    self.effects.push(Effect::UserRenamed);
                }
                true
            }
            Err(problem) => {
                self.refuse(problem);
                false
            }
        }
    }

    /// 内蔵ブラウザでエージェントに確認なしで許す先を、そろえて保存し、内蔵ブラウザにもすぐ効かせます
    /// （tanacode の setBrowserHosts）。書き方の違うものがあれば、保存せずにその入力を返します。
    pub(crate) fn set_browser_hosts(&mut self, hosts: &[String]) -> Result<(), Vec<String>> {
        self.settings.browser_hosts = crate::browser_hosts::clean(hosts)?;
        self.browsers.set_hosts(&self.settings.browser_hosts);
        let _ = self.save_settings();
        Ok(())
    }

    /// 自動の再開の設定を変えます。切ったら待っている再開の予約をすべて取り消し、止めていた受け箱を動かします。
    pub(crate) fn set_usage_resume(&mut self, on: bool) {
        if on == self.settings.usage_resume {
            return;
        }
        self.settings.usage_resume = on;
        if !on {
            // 止めていた受け箱を動かす。
            self.resume_inbox |= self.cancel_usage_resumes(None);
        }
        let _ = self.save_settings();
    }

    /// 古いアーカイブを消す設定を変えます。すぐには消さず、少し置いてから片付けます（名前を見て戻せる間を置く）。
    pub(crate) fn set_archive_retention(
        &mut self,
        chosen: Option<crate::archive_retention::Retention>,
        now: f64,
    ) {
        if chosen == self.settings.archive_retention {
            return;
        }
        self.settings.archive_retention = chosen;
        let _ = self.save_settings();
        self.prune_preview.forget();
        // 投稿の検索が覚えているアーカイブしたチャンネルも読み直す。
        self.effects.push(Effect::ArchivesChanged);
        self.archive_prune_at = Some(now + crate::archive_retention::FIRST_DELAY_SECS);
    }

    /// 自分の名前として使えるか確かめ、そろえた名前（前後の空白と頭の `@` を除き、空なら既定の名前）を返します。
    /// どのチャンネルのエージェント（アーカイブしたものも含む）とも、大文字と小文字・全角と半角の違いを除いて重ならない
    /// ようにします（`channel::same_name`。今の名前のままなら確かめない）。メンションの相手は
    /// 投稿するときに名前から決めるので、同じ名前だと、どちらに宛てたのか決められないためです。
    pub(crate) fn check_user_name(&self, name: &str) -> Result<String, String> {
        let name = name.trim().trim_start_matches('@');
        let name = if name.is_empty() {
            settings::DEFAULT_USER_NAME
        } else {
            name
        };
        if name == self.user_name() {
            return Ok(name.to_owned());
        }
        if !channel::valid_name(name) {
            return Err(self.l.t("name_invalid"));
        }
        let taken = self
            .agents
            .iter()
            .any(|agent| channel::same_name(&agent.name, name))
            || self
                .archived_agents
                .values()
                .any(|agent| !agent.departed && channel::same_name(&agent.name, name));
        if taken {
            return Err(self.l.t("name_taken_by_agent").replace("{name}", name));
        }
        Ok(name.to_owned())
    }
}

/// 足しかけの自作スタンプ。
#[derive(Default)]
pub(crate) struct StampDraft {
    /// 取り込んだ画像（`stamps/` の中のファイル名）。
    pub image: Option<String>,
    pub name: String,
    pub meaning: String,
}
