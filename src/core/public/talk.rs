//! 会話と入力欄（段階 5 の C）が使う、公開する項目。

public_part! {
    TalkPublic {
    }
}

agent_part! {
    TalkAgent {
        copied {
            /// 作業を始めた時刻（画面の時計）。
            run_started: Option<f64>,
            compacting: bool,
            compact_failed: bool,
            stop_pressed: bool,
            resume_offer: bool,
            reset_offer: bool,
            mcp_connecting: bool,
        }
        made {
            /// 順番待ちの依頼の数。
            queued: usize = |agent| agent.waiting().count(),
        }
    }
}
