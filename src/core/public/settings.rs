//! 設定とダイアログ（段階 5 の D）が使う、公開する項目。

use crate::{provider::Builtins, store::StoredTemplate};
use std::sync::Arc;

public_part! {
    SettingsPublic {
        /// エージェント定義。
        templates: Arc<Vec<StoredTemplate>> = kept(templates),
    }
}

agent_part! {
    SettingsAgent {
        copied {
            created_at: u64,
            updated_at: u64,
            persona: Option<String>,
            builtins: Builtins,
            context_size: Option<usize>,
            effort: Option<String>,
        }
        made {
        }
        live {
        }
    }
}
