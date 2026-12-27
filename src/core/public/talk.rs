//! 会話を読む側（段階 5 の C1）が使う、公開する項目。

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
            reset_offer: bool,
        }
        made {
        }
        live {
        }
    }
}
