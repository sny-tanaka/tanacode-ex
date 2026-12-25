//! macOS のメニューの文言の切り替え。本物のメニューの部品を作り、メニューバーには出さずに確かめます。
//! `harness = false` なので、`main` がそのままメインスレッドで動きます。
//! `tests/` ではなく `examples/` に置く理由は `Cargo.toml` にあります。実行は `cargo test`（これだけなら
//! `cargo test --example app_menu`）です。テスト以外でビルドしたときは何もしません。

#![allow(
    dead_code,
    unused_imports,
    reason = "アプリのモジュールを取り込み、一部だけを使うため"
)]

#[cfg(test)]
#[path = "../src/app_menu.rs"]
mod app_menu;
#[cfg(test)]
#[path = "../src/shortcuts.rs"]
mod shortcuts;

#[cfg(all(test, target_os = "macos"))]
fn main() {
    use app_menu::{AppMenu, MenuBar, MenuTexts};

    /// どの文言も `mark` で始まり、互いに違う組。
    fn texts(mark: &str) -> MenuTexts {
        let t = |name: &str| format!("{mark} {name}");
        MenuTexts {
            about: t("about"),
            services: t("services"),
            hide: t("hide"),
            hide_others: t("hide_others"),
            show_all: t("show_all"),
            quit: t("quit"),
            file: t("file"),
            edit: t("edit"),
            view: t("view"),
            go: t("go"),
            window: t("window"),
            minimize: t("minimize"),
            zoom: t("zoom"),
            fullscreen: t("fullscreen"),
            help: t("help"),
            guide: t("guide"),
            guide_url: String::new(),
            shortcuts: shortcuts::SHORTCUTS
                .iter()
                .map(|def| (def.id, t(def.text)))
                .collect(),
        }
    }

    let menu = AppMenu::build(&texts("ja")).expect("メニューを作れる");
    let before = menu.shown();
    assert_eq!(before.len(), 16 + shortcuts::SHORTCUTS.len());
    assert!(
        before.iter().all(|text| text.starts_with("ja ")),
        "{before:?}"
    );
    menu.set_texts(&texts("en"));
    let expected: Vec<String> = before
        .iter()
        .map(|text| text.replacen("ja ", "en ", 1))
        .collect();
    assert_eq!(menu.shown(), expected);
    // 「表示」のメニューと、その中の項目（表示の倍率）も入っている。
    let view: Vec<_> = shortcuts::SHORTCUTS
        .iter()
        .filter(|def| def.place == shortcuts::MenuPlace::View)
        .collect();
    assert!(!view.is_empty());
    let shown = menu.shown();
    assert!(shown.contains(&"en view".to_owned()));
    for def in view {
        assert!(shown.contains(&format!("en {}", def.text)), "{}", def.text);
    }
    println!("メニューの文言の切り替え: ok");
}

#[cfg(not(all(test, target_os = "macos")))]
fn main() {}
