//! 設定、接続、エージェント定義、人のステータス。

use super::{Core, Effect, Failure};
use crate::{
    avatar_id::Avatar,
    channel::Member,
    settings::Settings,
    stamp::{self, Look, Stamp},
    status::UserStatus,
    store::StoredTemplate,
};

impl Core {
    /// 今の設定を書きます。人が変えた設定は、ここではなく `change_settings` で書けてから反映します。
    pub(crate) fn save_settings(&mut self) -> Result<(), Failure> {
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_settings(&self.settings)
        {
            return Err(self.fail("settings_save_failed", error));
        }
        Ok(())
    }

    /// 設定を `change` で変えて保存します。書けなければ何も変えず、失敗を知らせます。動いている物への反映は、
    /// これが成功してから行います。
    pub(in crate::core) fn change_settings(
        &mut self,
        change: impl FnOnce(&mut Settings),
    ) -> Result<(), Failure> {
        self.edit_settings(change)
            .map_err(|error| self.fail("settings_save_failed", error))
    }

    /// `change_settings` と同じ。失敗を知らせずに返します。
    pub(in crate::core) fn edit_settings(
        &mut self,
        change: impl FnOnce(&mut Settings),
    ) -> rusqlite::Result<()> {
        let mut next = Settings::clone(&self.settings);
        change(&mut next);
        if let Some(db) = self.db.as_mut() {
            db.save_settings(&next)?;
        }
        *self.settings = next;
        Ok(())
    }

    /// エージェント定義（ID）。
    pub(crate) fn template(&self, id: &str) -> Option<&StoredTemplate> {
        self.templates.iter().find(|template| template.id == id)
    }

    /// エージェント定義を保存します。書けなければ一覧を変えず、失敗を知らせます。
    pub(crate) fn save_template(&mut self, template: StoredTemplate) -> Result<(), Failure> {
        self.write_template(template)
            .map_err(|error| self.fail("definition_save_failed", error))
    }

    /// エージェント定義を書き、書けたら一覧に入れます（同じ ID なら置き換え）。失敗は知らせずに返します。
    pub(in crate::core) fn write_template(
        &mut self,
        template: StoredTemplate,
    ) -> rusqlite::Result<()> {
        if let Some(db) = self.db.as_mut() {
            db.save_template(&template)?;
        }
        match self.templates.iter().position(|t| t.id == template.id) {
            Some(position) => self.templates[position] = template,
            None => self.templates.push(template),
        }
        Ok(())
    }

    /// エージェント定義を削除します。作成したエージェントはそのまま残ります。書けなければ削除せず、失敗を知らせます。
    pub(in crate::core) fn delete_template(&mut self, id: &str) -> Result<(), Failure> {
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.delete_template(id)
        {
            return Err(self.fail("definition_delete_failed", error));
        }
        self.templates.retain(|template| template.id != id);
        Ok(())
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
    /// 文字で描かれます。書けなければ削除せず、失敗を知らせてまた選べるようにします。
    pub(crate) fn commit_removed_stamp(&mut self, name: &str) -> Result<(), Failure> {
        if !self.stamp_removing(name) {
            return Ok(());
        }
        self.keep_stamp(name);
        if !self.settings.stamps.iter().any(|stamp| stamp.name == name) {
            return Ok(());
        }
        self.change_settings(|settings| settings.stamps.retain(|stamp| stamp.name != name))
    }

    /// 待っているスタンプの削除を、すべて本当に行います（アプリを閉じる前）。
    pub(crate) fn commit_removed_stamps(&mut self) {
        for name in self.removing_stamps.clone() {
            let _ = self.commit_removed_stamp(&name);
        }
    }

    /// 選べるスタンプ（同梱と自作）。消すのを待っている自作のスタンプは隠します。
    pub(crate) fn stamps(&self) -> Vec<Stamp> {
        stamp::selectable(&self.settings.stamps, &self.removing_stamps)
    }

    /// 自作のスタンプを追加します。追加できなければ、理由を知らせたうえで、スマホにも出せる文を返します（書き込みの
    /// エラーの原文は含めない）。
    pub(crate) fn add_stamp(&mut self, draft: &StampDraft) -> Result<(), String> {
        let Some(image) = draft.image.clone() else {
            let reason = self.l.t("stamp_needs_image");
            self.refuse(reason.clone());
            return Err(reason);
        };
        let name = draft.name.trim();
        // 消すのを待っている同じ名前のスタンプは、先に本当に消してから足す。
        self.effects.push(Effect::StampReplaced(name.to_owned()));
        self.commit_removed_stamp(name)
            .map_err(|_| self.l.t("remote_app_def_save_failed"))?;
        if let Err(error) = stamp::check_new_name(&self.settings.stamps, name) {
            let reason = error.text(&self.l);
            self.refuse(reason.clone());
            return Err(reason);
        }
        let stamp = Stamp {
            look: Look::Image(image),
            name: name.to_owned(),
            meaning: draft.meaning.trim().to_owned(),
        };
        self.change_settings(|settings| settings.stamps.push(stamp))
            .map_err(|_| self.l.t("remote_app_def_save_failed"))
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

    /// メンバーのアイコンを変えます（`None` で既定に戻す）。書けなければ変えず、失敗を知らせます。
    pub(crate) fn set_avatar(
        &mut self,
        member: &Member,
        avatar: Option<Avatar>,
    ) -> Result<(), Failure> {
        match member {
            Member::User => self
                .edit_settings(|settings| settings.user_icon = avatar.as_ref().map(Avatar::id))
                .map_err(|error| self.fail("profile_save_failed", error)),
            Member::Agent(key) => match self.agent_index(key) {
                Some(index) => self.change_agent_or_tell(index, |agent| agent.icon = avatar),
                None => Ok(()),
            },
        }
    }

    /// 自分の名前を変えます（空なら既定の名前）。エージェントと重なる名前や使えない名前なら、変えずに理由を出します。
    /// 書けなければ変えず、失敗を知らせます。
    pub(crate) fn rename_user(&mut self, name: &str) -> Result<(), Failure> {
        match self.check_user_name(name) {
            Ok(name) => self
                .write_user_name(name)
                .map_err(|error| self.fail("profile_save_failed", error)),
            Err(problem) => {
                self.refuse(problem);
                Ok(())
            }
        }
    }

    /// 自分の名前を変えて書きます（使える名前かは呼ぶ側が確かめる）。書けなければ変えずに失敗を返します。
    /// 過去の投稿とメンションの相手は名前ではなく「自分」（`Member::User`）として残しているので、新しい名前で表示されます。
    pub(in crate::core) fn write_user_name(&mut self, name: String) -> rusqlite::Result<()> {
        if name != self.user_name() {
            self.edit_settings(|settings| settings.rename_user(name))?;
            // 案内の欄に残った書きかけや候補で、決めた名前を上書きしない。
            self.effects.push(Effect::UserRenamed);
        }
        Ok(())
    }

    /// 内蔵ブラウザでエージェントに確認なしで許す先を、そろえて保存し、内蔵ブラウザにもすぐ効かせます
    /// （tanacode の setBrowserHosts）。書き方の違うものがあるか、書けなければ、何も変えません。
    pub(crate) fn set_browser_hosts(&mut self, hosts: &[String]) -> Result<(), HostsRefusal> {
        let hosts = crate::browser_hosts::clean(hosts).map_err(HostsRefusal::Invalid)?;
        self.change_settings(|settings| settings.browser_hosts = hosts)
            .map_err(HostsRefusal::Unsaved)?;
        self.browsers.set_hosts(&self.settings.browser_hosts);
        Ok(())
    }

    /// エージェントが確認なしに書いてよい、`.claude/` の下のフォルダを、そろえて保存し、動いているエージェントにもすぐ
    /// 効かせます。登録できない物は除きます（画面が先に確かめる）。
    pub(crate) fn set_output_folders(&mut self, folders: &[String]) -> Result<(), Failure> {
        let folders = crate::output_folders::keep_valid(folders);
        self.change_settings(|settings| settings.output_folders = folders)?;
        for agent in &self.agents {
            agent
                .permissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .set_output_folders(&self.settings.output_folders);
        }
        Ok(())
    }

    /// 自動の再開の設定を変えます。切ったら待っている再開の予約をすべて取り消し、止めていた受け箱を動かします。
    pub(crate) fn set_usage_resume(&mut self, on: bool) -> Result<(), Failure> {
        if on == self.settings.usage_resume {
            return Ok(());
        }
        self.change_settings(|settings| settings.usage_resume = on)?;
        if !on {
            // 止めていた受け箱を動かす。
            self.resume_inbox |= self.cancel_usage_resumes(None);
        }
        Ok(())
    }

    /// 古いアーカイブを消す設定を変えます。すぐには消さず、少し置いてから片付けます（名前を見て戻せる間を置く）。
    pub(crate) fn set_archive_retention(
        &mut self,
        chosen: Option<crate::archive_retention::Retention>,
        now: f64,
    ) -> Result<(), Failure> {
        if chosen == self.settings.archive_retention {
            return Ok(());
        }
        self.change_settings(|settings| settings.archive_retention = chosen)?;
        self.prune_preview.forget();
        self.archive_prune_at = Some(now + crate::archive_retention::FIRST_DELAY_SECS);
        Ok(())
    }
}

/// 内蔵ブラウザで許す先を変えなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HostsRefusal {
    /// 書き方の違う入力。
    Invalid(Vec<String>),
    /// 書き込みの失敗（画面には知らせてある）。
    Unsaved(Failure),
}

/// 足しかけの自作スタンプ。
#[derive(Clone, Debug, Default)]
pub(crate) struct StampDraft {
    /// 取り込んだ画像（`stamps/` の中のファイル名）。
    pub image: Option<String>,
    pub name: String,
    pub meaning: String,
}
