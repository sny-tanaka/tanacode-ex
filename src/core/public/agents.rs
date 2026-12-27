//! 公開するエージェントの見出し。担当だけが使う項目は、`lists.rs` などの担当のファイルに加えます。

use super::{
    channels::ChannelsAgent, input::InputAgent, lists::ListsAgent, settings::SettingsAgent,
    talk::TalkAgent,
};
use crate::{avatar_id::Avatar, core::Agent};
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

    /// `agent` の今の内容と同じか。
    pub(super) fn shows(&self, agent: &Agent) -> bool {
        self.common.shows(agent)
            && self.lists.shows(agent)
            && self.threads.shows(agent)
            && self.talk.shows(agent)
            && self.input.shows(agent)
            && self.dialogs.shows(agent)
    }
}
