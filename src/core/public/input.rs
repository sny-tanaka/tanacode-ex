//! 入力欄から送る側（段階 5 の C2）が使う、公開する項目。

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
        }
        made {
            /// 順番待ちの依頼の数。
            queued: usize = |agent| agent.waiting().count(),
        }
        live {
        }
    }
}
