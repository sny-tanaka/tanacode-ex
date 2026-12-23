//! 画面の外（Runtime のツールなど）で使う、画面の言語の文言。
//!
//! 文言の正本は画面と同じ `assets/locales/ja.json`・`en.json` です。どちらの言語かは画面が決め（設定の言語と OS の
//! 言語。`settings::resolve_japanese`）、起動したときと言語を変えたときに [`set_japanese`] で知らせます。
//! ツールの失敗のように、モデルにも人にも（ツールのカードで）見える文を、画面の言語で出すのに使います。

use std::{
    collections::HashMap,
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// 画面が日本語か。画面が知らせるまでは英語。
#[cfg(not(test))]
static JAPANESE: AtomicBool = AtomicBool::new(false);

// テストは並んで走り、日本語の画面を作るテストもあるので、糸（テスト）ごとに持つ（ほかのテストの途中で言語を変えない）。
#[cfg(test)]
thread_local! {
    static JAPANESE: AtomicBool = const { AtomicBool::new(false) };
}

static JA: LazyLock<HashMap<String, String>> =
    LazyLock::new(|| parse(include_str!("../assets/locales/ja.json")));
static EN: LazyLock<HashMap<String, String>> =
    LazyLock::new(|| parse(include_str!("../assets/locales/en.json")));

fn parse(text: &str) -> HashMap<String, String> {
    serde_json::from_str(text).unwrap_or_default()
}

/// 画面の言語を知らせます（画面が起動したとき・言語を変えたとき）。
pub(crate) fn set_japanese(japanese: bool) {
    #[cfg(not(test))]
    JAPANESE.store(japanese, Ordering::Relaxed);
    #[cfg(test)]
    JAPANESE.with(|now| now.store(japanese, Ordering::Relaxed));
}

/// 画面が日本語か。
pub(crate) fn is_japanese() -> bool {
    #[cfg(not(test))]
    return JAPANESE.load(Ordering::Relaxed);
    #[cfg(test)]
    JAPANESE.with(|now| now.load(Ordering::Relaxed))
}

/// 画面の言語の文言（無いキーはキーのまま）。
pub(crate) fn text(key: &str) -> String {
    text_in(is_japanese(), key)
}

/// 文言の鍵が文言の正本にあれば、その鍵（保存から読み戻した鍵を、出すときに今の言葉で引くため）。
pub(crate) fn known_key(key: &str) -> Option<&'static str> {
    JA.get_key_value(key).map(|(key, _)| key.as_str())
}

/// 決めた言語の文言（無いキーはキーのまま）。
pub(crate) fn text_in(japanese: bool, key: &str) -> String {
    let table = if japanese { &JA } else { &EN };
    table.get(key).cloned().unwrap_or_else(|| key.to_owned())
}
