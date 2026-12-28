//! 公開するエージェントの見出し。担当だけが使う項目は、`lists.rs` などの担当のファイルに加えます。

use super::{
    channels::ChannelsAgent, input::InputAgent, lists::ListsAgent, settings::SettingsAgent,
    talk::TalkAgent,
};
use crate::{avatar_id::Avatar, core::Agent, work_folder::WorkFolder};
use std::{path::PathBuf, sync::Arc};

agent_part! {
    /// どの画面でも使う項目。
    CommonAgent {
        copied {
            /// 保存用の ID。
            key: String,
            name: String,
            /// 属するチャンネルの ID。
            channel: String,
            archived: bool,
            title: Option<String>,
            workspace: Option<PathBuf>,
            branch: Option<String>,
            /// チャンネルの 2 つ目以降の作業フォルダと、そこで働く場所。
            work_folders: Vec<WorkFolder>,
            added_folders: Vec<PathBuf>,
            icon: Option<Avatar>,
            /// 接続の ID とモデル。
            connection: Option<(String, String)>,
            busy: bool,
            unread: bool,
            /// 答えを待っている、ブラウザでの操作の依頼。
            browser_ask: Option<u64>,
        }
        made {
            /// 許可か質問の答えを待っている（ブラウザでの操作待ちは除く）。
            waits_for_reply: bool = Agent::waits_for_reply,
        }
        live {
            /// 停止を押して、終わるのを待っている。
            stopping: bool = Agent::stopping,
        }
    }
}

/// エージェント 1 人の、一覧や見出しに出す内容。どの画面でも使う項目は、そのまま読めます（`agent.name`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentHead {
    common: CommonAgent,
    pub lists: ListsAgent,
    pub threads: ChannelsAgent,
    pub talk: TalkAgent,
    pub input: InputAgent,
    pub dialogs: SettingsAgent,
}

impl std::ops::Deref for AgentHead {
    type Target = CommonAgent;

    fn deref(&self) -> &CommonAgent {
        &self.common
    }
}

impl AgentHead {
    /// 作業フォルダのほかに使えるフォルダ（`Agent::other_folders` と同じ）。
    pub(crate) fn other_folders(&self) -> Vec<PathBuf> {
        crate::work_folder::reachable(&self.work_folders, &self.added_folders)
    }

    /// チャンネルの作業フォルダ `source` を、このエージェントが使っている場所（1 つ目は `workspace`）。
    pub(crate) fn place_of(&self, source: &std::path::Path) -> Option<&PathBuf> {
        let mut folders = self.work_folders.iter().filter(|folder| folder.active);
        folders
            .find(|folder| folder.source == source)
            .map(|folder| &folder.path)
    }

    pub(super) fn shared(agent: &Agent) -> Arc<Self> {
        Arc::new(Self {
            common: CommonAgent::of(agent),
            lists: ListsAgent::of(agent),
            threads: ChannelsAgent::of(agent),
            talk: TalkAgent::of(agent),
            input: InputAgent::of(agent),
            dialogs: SettingsAgent::of(agent),
        })
    }

    /// `agent` の今の内容と同じか（`live` は除く）。
    pub(super) fn shows(&self, agent: &Agent) -> bool {
        self.common.shows(agent)
            && self.lists.shows(agent)
            && self.threads.shows(agent)
            && self.talk.shows(agent)
            && self.input.shows(agent)
            && self.dialogs.shows(agent)
    }

    /// `Agent` を書き換えなくても変わる項目が、今の値と同じか。
    pub(super) fn shows_live(&self, agent: &Agent) -> bool {
        self.common.shows_live(agent)
            && self.lists.shows_live(agent)
            && self.threads.shows_live(agent)
            && self.talk.shows_live(agent)
            && self.input.shows_live(agent)
            && self.dialogs.shows_live(agent)
    }
}
