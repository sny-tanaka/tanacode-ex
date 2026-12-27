//! 一覧と受信箱、エディタ、ターミナル、ブラウザ（段階 5 の A）が使う、公開する項目。

use crate::{core::Agent, saved::Saved};
use std::sync::Arc;

public_part! {
    ListsPublic {
        /// 後で見る投稿。
        saved: Arc<Saved> = kept(saved),
    }
}

agent_part! {
    ListsAgent {
        copied {
            /// 今の作業の様子。
            current_label: String,
        }
        made {
            waits_only_for_login: bool = Agent::waits_only_for_login,
            waits_only_for_secret: bool = Agent::waits_only_for_secret,
        }
        live {
        }
    }
}
