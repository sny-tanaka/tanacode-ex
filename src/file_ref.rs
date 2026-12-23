//! 入力欄の `@ファイル` の補完。書きかけの `@…` に合うファイルを出し、選ぶと `@パス` を補います。
//! ワークスペースの中は相対パス、追加したフォルダの中は絶対パスにします（tanacode と同じ）。

use crate::search;
use std::path::{Path, PathBuf};

/// 候補の数。
pub(crate) const MAX_SUGGESTIONS: usize = 8;

/// モデルに伝える、`@パス` の読み方。
pub(crate) const INSTRUCTIONS: &str = "\nIn the user's messages, `@path` (or `@\"path with spaces\"`) refers to a file: relative paths are in the workspace, absolute paths are in an added folder. Read the file with read_file only when you need its contents.\n";

/// `@` で選べるファイル。`path` は入力欄に入れるパス、`shown` は候補に出すパス。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileEntry {
    pub path: String,
    pub shown: String,
}

/// ワークスペースと追加したフォルダのファイル。
pub(crate) fn list(workspace: &Path, added: &[PathBuf]) -> Vec<FileEntry> {
    let mut files: Vec<FileEntry> = search::list_files(workspace)
        .into_iter()
        .map(|path| FileEntry {
            shown: path.clone(),
            path,
        })
        .collect();
    for folder in added {
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for relative in search::list_files(folder) {
            files.push(FileEntry {
                path: format!("{}/{relative}", folder.display()),
                shown: format!("{name}/{relative}"),
            });
        }
    }
    files
}

/// 入力の終わりの書きかけの `@…`（空白か文頭のあと）。`@` の位置と、打った文字。
pub(crate) fn partial(text: &str) -> Option<(usize, &str)> {
    let at = text.rfind('@')?;
    let query = &text[at + 1..];
    if query.contains(char::is_whitespace) || query.contains('"') {
        return None;
    }
    let before = text[..at].chars().next_back();
    before
        .is_none_or(char::is_whitespace)
        .then_some((at, query))
}

/// 打った文字に合うファイル。ファイル名の前方一致、名前の途中、パスの途中の順。同じなら短いパスを先に。
pub(crate) fn suggestions<'a>(files: &'a [FileEntry], query: &str) -> Vec<&'a FileEntry> {
    let query = query.to_lowercase();
    let mut scored: Vec<(usize, &FileEntry)> = files
        .iter()
        .filter_map(|file| {
            let lower = file.shown.to_lowercase();
            let name = &lower[lower.rfind('/').map_or(0, |slash| slash + 1)..];
            let score = if name.starts_with(&query) {
                0
            } else if name.contains(&query) {
                1
            } else if lower.contains(&query) {
                2
            } else {
                search::fuzzy_score(&file.shown, &query)? + 3
            };
            Some((score, file))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.shown.len().cmp(&b.1.shown.len())));
    scored
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(_, file)| file)
        .collect()
}

/// 書きかけの `@…` を `@パス ` に置き換えます。空白を含むパスと、MCP の resource の `サーバー:URI` で拾う側
/// （`mcp::parse_resource_mentions`）が読み戻せない字を含む物（`mcp::mention_needs_quotes`）は、`@"…"` にします。
pub(crate) fn complete(text: &mut String, at: usize, path: &str) {
    text.truncate(at);
    if crate::mcp::mention_needs_quotes(path) {
        // MCP の resource は、中の `"`・`\` も書ける形で囲む（拾う側と同じ決まり）。
        text.push_str(&format!("@{} ", crate::mcp::quote_mention(path)));
    } else if path.contains(char::is_whitespace) {
        text.push_str(&format!("@\"{path}\" "));
    } else {
        text.push_str(&format!("@{path} "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> FileEntry {
        FileEntry {
            path: path.to_owned(),
            shown: path.to_owned(),
        }
    }

    #[test]
    fn 書きかけの_at_を見つける() {
        assert_eq!(partial("見て @src/ma"), Some((7, "src/ma")));
        assert_eq!(partial("@"), Some((0, "")));
        assert_eq!(partial("mail@example"), None);
        assert_eq!(partial("@main.rs を見て"), None);
    }

    #[test]
    fn ファイル名に合うものを先に出し_選ぶとパスを補う() {
        let files = [
            entry("docs/main_notes.md"),
            entry("src/app.rs"),
            entry("src/main.rs"),
            entry("main/x.rs"),
        ];
        let found: Vec<_> = suggestions(&files, "main")
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(found, ["src/main.rs", "docs/main_notes.md", "main/x.rs"]);
        let mut text = "見て @ma".to_owned();
        complete(&mut text, 7, "src/main.rs");
        assert_eq!(text, "見て @src/main.rs ");
        let mut text = "@a".to_owned();
        complete(&mut text, 0, "my docs/a.md");
        assert_eq!(text, "@\"my docs/a.md\" ");
    }

    #[test]
    fn 追加したフォルダのファイルは絶対パスで選ぶ() {
        let workspace = tempfile::tempdir().unwrap();
        let shared = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("a.txt"), "").unwrap();
        std::fs::write(shared.path().join("b.txt"), "").unwrap();
        let files = list(workspace.path(), &[shared.path().to_path_buf()]);
        assert_eq!(files[0], entry("a.txt"));
        assert_eq!(files[1].path, format!("{}/b.txt", shared.path().display()));
        assert!(files[1].shown.ends_with("/b.txt"));
    }
}
