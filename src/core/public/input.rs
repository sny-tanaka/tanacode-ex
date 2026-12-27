//! 入力欄から送る側（段階 5 の C2）が使う、公開する項目。

use crate::mcp::McpHub;
use std::sync::Arc;

public_part! {
    InputPublic {
    }
}

agent_part! {
    InputAgent {
        copied {
            stop_pressed: bool,
            resume_offer: bool,
            mcp_connecting: bool,
            /// 最後の作業の ID。
            run_id: String,
        }
        made {
            /// 順番待ちの依頼の数。
            queued: usize = |agent| agent.waiting().count(),
            /// つないだ MCP のサーバー。
            mcp: McpHandle = |agent| McpHandle(Arc::clone(&agent.mcp)),
        }
        live {
        }
    }
}

/// エージェントがつないだ MCP のサーバーのハンドル。中身ではなく、同じ物を指しているかを比べます。
#[derive(Clone)]
pub(crate) struct McpHandle(Arc<McpHub>);

impl McpHandle {
    pub(crate) fn hub(&self) -> Arc<McpHub> {
        Arc::clone(&self.0)
    }
}

impl PartialEq for McpHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for McpHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpHandle")
    }
}

impl std::ops::Deref for McpHandle {
    type Target = McpHub;

    fn deref(&self) -> &McpHub {
        &self.0
    }
}
