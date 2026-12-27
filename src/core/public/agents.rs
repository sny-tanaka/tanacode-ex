//! 公開するエージェントの見出し。
//!
//! 会話の行のように大きい物は入れません。項目を加えるときは、`kept!` の 1 行を増やすだけで、作り直しと比較の両方に入ります。

use crate::{avatar_id::Avatar, core::Agent, provider::Builtins};
use std::{path::PathBuf, sync::Arc};

macro_rules! agent_head {
    (
        copied { $($(#[$copied_doc:meta])* $copied:ident: $copied_type:ty,)* }
        made { $($(#[$made_doc:meta])* $made:ident: $made_type:ty = $make:expr,)* }
    ) => {
        /// エージェント 1 人の、一覧や見出しに出す内容。
        #[derive(Clone, Debug, PartialEq)]
        pub(crate) struct AgentHead {
            $($(#[$copied_doc])* pub $copied: $copied_type,)*
            $($(#[$made_doc])* pub $made: $made_type,)*
        }

        impl AgentHead {
            fn of(agent: &Agent) -> Self {
                Self {
                    $($copied: agent.$copied.clone(),)*
                    $($made: ($make as fn(&Agent) -> $made_type)(agent),)*
                }
            }

            /// `agent` の今の内容と同じか（複製せずに、項目ごとに比べる）。
            pub(super) fn shows(&self, agent: &Agent) -> bool {
                $(self.$copied == agent.$copied &&)*
                $(self.$made == ($make as fn(&Agent) -> $made_type)(agent) &&)*
                true
            }
        }
    };
}

agent_head! {
    copied {
        /// 保存用の ID。
        key: String,
        name: String,
        /// 属するチャンネルの ID。
        channel: String,
        archived: bool,
        created_at: u64,
        updated_at: u64,
        title: Option<String>,
        workspace: Option<PathBuf>,
        branch: Option<String>,
        added_folders: Vec<PathBuf>,
        persona: Option<String>,
        icon: Option<Avatar>,
        /// 接続の ID とモデル。
        connection: Option<(String, String)>,
        builtins: Builtins,
        context_size: Option<usize>,
        effort: Option<String>,
        busy: bool,
        /// 作業を始めた時刻（画面の時計）。
        run_started: Option<f64>,
        compacting: bool,
        compact_failed: bool,
        /// 今の作業の様子。
        current_label: String,
        unread: bool,
        stop_pressed: bool,
        resume_offer: bool,
        reset_offer: bool,
        mcp_connecting: bool,
        /// 答えを待っている、ブラウザでの操作の依頼。
        browser_ask: Option<u64>,
    }
    made {
        /// 停止を押して、終わるのを待っている。
        stopping: bool = Agent::stopping,
        /// 許可か質問の答えを待っている（ブラウザでの操作待ちは除く）。
        waits_for_reply: bool = Agent::waits_for_reply,
        waits_only_for_login: bool = Agent::waits_only_for_login,
        waits_only_for_secret: bool = Agent::waits_only_for_secret,
        /// 順番待ちの依頼の数。
        queued: usize = |agent| agent.waiting().count(),
    }
}

impl AgentHead {
    pub(super) fn shared(agent: &Agent) -> Arc<Self> {
        Arc::new(Self::of(agent))
    }
}
