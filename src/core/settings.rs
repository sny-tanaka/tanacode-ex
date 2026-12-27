//! 設定、接続、エージェント定義、人のステータス。

use super::{Core, Failure};
use crate::{
    avatar_id::Avatar,
    channel::Member,
    settings::ConnectionProfile,
    stamp::{self, Stamp},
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
    pub(super) fn save_template(&mut self, template: StoredTemplate) -> Result<(), Failure> {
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
    pub(super) fn delete_template(&mut self, id: &str) -> Result<(), Failure> {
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
}

/// 足しかけの自作スタンプ。
#[derive(Default)]
pub(crate) struct StampDraft {
    /// 取り込んだ画像（`stamps/` の中のファイル名）。
    pub image: Option<String>,
    pub name: String,
    pub meaning: String,
}
