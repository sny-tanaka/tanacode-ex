//! 画面に公開する状態。
//!
//! コアが [`Core::update_public`] で作り、画面は受け取った `Arc` の中身だけを読みます。公開した後の値は書き換えません。
//! 使い方と決まりは `docs/core-separation.md` の「段階 5 の進め方」にあります。

use super::Core;
use crate::l10n::L10n;
use std::sync::Arc;

/// 画面が読む状態。前から変わらない物は、前と同じ `Arc` を持ちます。
#[derive(Clone)]
pub(crate) struct Public {
    /// 画面の文言。
    pub l: L10n,
}

impl Public {
    /// コアの今の状態から、すべてを作ります。
    pub(crate) fn of(core: &Core) -> Self {
        Self { l: core.l.clone() }
    }
}

impl Core {
    /// 前に公開した `public` から変わった物を作り直し、変わっていれば差し替えます。
    pub(crate) fn update_public(&self, public: &mut Arc<Public>) {
        if !public.l.same(&self.l) {
            Arc::make_mut(public).l = self.l.clone();
        }
    }
}
