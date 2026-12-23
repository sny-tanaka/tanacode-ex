//! 同梱したソフトとフォントの許諾の文を開く所（設定の「このアプリについて」）。
//!
//! 文は `.app` の `Contents/Resources/licenses` にあり、入口は `index.html` です（並べるのは `scripts/package-macos.sh`、
//! crate の一覧を作るのは `scripts/crate_licenses.py`）。大きな文があり（Chromium の物は約 5 MB）、アプリの中では
//! 描かずに、いつものブラウザで開きます。

use std::path::{Path, PathBuf};

/// 許諾の文の入口のページ。`.app` で動いていないとき（`cargo run` など）は無い。
pub(crate) fn page() -> Option<PathBuf> {
    page_for(&std::env::current_exe().ok()?)
}

/// `exe`（`.app/Contents/MacOS/…`）の `.app` に入っている入口のページ。
fn page_for(exe: &Path) -> Option<PathBuf> {
    let page = exe
        .parent()?
        .parent()?
        .join("Resources/licenses/index.html");
    page.is_file().then_some(page)
}

/// 入口のページを、いつものブラウザで開きます。
#[cfg(not(test))]
pub(crate) fn open(page: &Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open")
        .arg(page)
        .spawn();
    // `page` が見つかるのは macOS の .app だけ。
    #[cfg(not(target_os = "macos"))]
    let _ = page;
}

/// テストではブラウザを開かず、開こうとした物を控える。
#[cfg(test)]
pub(crate) fn open(page: &Path) {
    OPENED.with(|opened| opened.borrow_mut().push(page.to_owned()));
}

#[cfg(test)]
thread_local! {
    pub(crate) static OPENED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 入口のページは_app_に入っているときだけある() {
        let dir = tempfile::tempdir().unwrap();
        let contents = dir.path().join("tanacode-ex.app/Contents");
        let exe = contents.join("MacOS/tanacode-ex");
        assert_eq!(page_for(&exe), None);
        let licenses = contents.join("Resources/licenses");
        std::fs::create_dir_all(&licenses).unwrap();
        std::fs::write(licenses.join("index.html"), "x").unwrap();
        assert_eq!(page_for(&exe), Some(licenses.join("index.html")));
    }
}
