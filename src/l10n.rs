//! 画面とエージェントへの返事に使う文言（`assets/locales/`）。

use std::{collections::HashMap, sync::Arc};

/// 画面の文言。
#[derive(Clone)]
pub(crate) struct L10n(Arc<HashMap<String, String>>);

impl L10n {
    pub(crate) fn load(is_ja: bool) -> Self {
        Self(Arc::new(
            serde_json::from_str(if is_ja {
                include_str!("../assets/locales/ja.json")
            } else {
                include_str!("../assets/locales/en.json")
            })
            .unwrap_or_default(),
        ))
    }

    /// `other` と同じ文言か（読み込んだ 1 回ごとに別の物とします）。
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn t(&self, key: &str) -> String {
        self.0.get(key).cloned().unwrap_or_else(|| key.to_owned())
    }

    /// `{n}` を数に置き換えた文言。
    pub(crate) fn tn(&self, key: &str, n: usize) -> String {
        self.t(key).replace("{n}", &n.to_string())
    }

    /// 返信の数の文言（「3 件の返信」）。1 件のときだけ別の文言にする（英語の「1 reply」）。
    pub(crate) fn replies(&self, n: usize) -> String {
        self.tn(if n == 1 { "replies_one" } else { "replies" }, n)
    }
}
