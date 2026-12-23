//! ワークスペースの全文検索（⌘⇧F）と、ファイル名で探して開く（⌘P）。tanacode の検索のパネルと QuickOpen の移植です。

use std::path::{Path, PathBuf};

/// 見つけた件数がこれを超えたら、残りは探しません。
const MAX_MATCHES: usize = 2000;
/// これより大きいファイルは探しません。
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// 一覧に並べるファイルの数の上限。
const MAX_LISTED_FILES: usize = 50_000;
/// ⌘P の候補の数。
pub(crate) const MAX_QUICK_OPEN: usize = 60;
/// .gitignore に無くても見ない名前。
const IGNORED_NAMES: [&str; 7] = [
    ".git",
    "node_modules",
    ".DS_Store",
    "out",
    "dist",
    ".next",
    ".turbo",
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub case_sensitive: bool,
    pub regex: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Match {
    /// 1 から数えた行。
    pub line: usize,
    /// 行の抜き出し（見つけたところの前 40 字から）。
    pub text: String,
    /// 抜き出しの中の、見つけたところ（バイト）。
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Found {
    /// ワークスペースからの相対パス（`/` 区切り）と、そのファイルで見つけたところ。
    pub files: Vec<(String, Vec<Match>)>,
    pub truncated: bool,
    pub error: Option<String>,
}

impl Found {
    pub(crate) fn count(&self) -> usize {
        self.files.iter().map(|(_, matches)| matches.len()).sum()
    }
}

/// ワークスペースのファイルの一覧。.gitignore に従い、`.git` や `node_modules` は見ません。
pub(crate) fn list_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| {
            entry
                .file_name()
                .to_str()
                .is_none_or(|name| !IGNORED_NAMES.contains(&name))
        })
        .build();
    for entry in walker.flatten() {
        if files.len() >= MAX_LISTED_FILES {
            break;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if let Ok(relative) = entry.path().strip_prefix(root) {
            files.push(slash_path(relative));
        }
    }
    files.sort();
    files
}

fn slash_path(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// 全文検索。1 行ずつ探し、1 行に 1 件だけ数えます。
pub(crate) fn search(root: &Path, query: &str, options: Options, invalid_regex: &str) -> Found {
    let mut found = Found::default();
    if query.is_empty() {
        return found;
    }
    let source = if options.regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let pattern = match regex::RegexBuilder::new(&source)
        .case_insensitive(!options.case_sensitive)
        .build()
    {
        Ok(pattern) => pattern,
        Err(_) => {
            found.error = Some(invalid_regex.to_owned());
            return found;
        }
    };
    let mut total = 0;
    for path in list_files(root) {
        let absolute: PathBuf = root.join(&path);
        if std::fs::metadata(&absolute).map_or(true, |meta| meta.len() > MAX_FILE_BYTES) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&absolute) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut matches = Vec::new();
        for (index, line) in text.split('\n').enumerate() {
            if total >= MAX_MATCHES {
                break;
            }
            let Some(hit) = pattern.find(line) else {
                continue;
            };
            total += 1;
            let begin = floor_char(line, hit.start().saturating_sub(40));
            let end =
                floor_char(line, (begin + 200).min(line.len())).max(hit.end().min(line.len()));
            matches.push(Match {
                line: index + 1,
                text: line[begin..end].to_owned(),
                start: hit.start() - begin,
                len: hit.end().min(end) - hit.start(),
            });
        }
        if !matches.is_empty() {
            found.files.push((path, matches));
        }
        if total >= MAX_MATCHES {
            found.truncated = true;
            break;
        }
    }
    found
}

/// 文字の切れ目まで戻した位置。
fn floor_char(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// `query` の文字が `path` に順番どおり含まれていればスコア（小さいほど良い）。
/// ファイル名の中で一致するほど、まとまって一致するほど良くします。
pub(crate) fn fuzzy_score(path: &str, query: &str) -> Option<usize> {
    let path = path.to_lowercase();
    let query: String = query
        .to_lowercase()
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    let name_start = path.rfind('/').map_or(0, |slash| slash + 1);
    if let Some(at) = path[name_start..].find(&query) {
        return Some(path[name_start..][..at].chars().count());
    }
    let chars: Vec<(usize, char)> = path.char_indices().collect();
    let mut score = 100;
    let mut pos = 0;
    let mut prev: Option<usize> = None;
    for ch in query.chars() {
        let index = (pos..chars.len()).find(|&index| chars[index].1 == ch)?;
        score += if prev.is_some_and(|prev| index == prev + 1) {
            0
        } else if chars[index].0 < name_start {
            3
        } else {
            1
        };
        prev = Some(index);
        pos = index + 1;
    }
    Some(score)
}

/// ⌘P の候補。
pub(crate) fn quick_open(files: &[String], query: &str) -> Vec<String> {
    if query.trim().is_empty() {
        return files.iter().take(MAX_QUICK_OPEN).cloned().collect();
    }
    let mut scored: Vec<(usize, &String)> = files
        .iter()
        .filter_map(|path| fuzzy_score(path, query).map(|score| (score, path)))
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())));
    scored
        .into_iter()
        .take(MAX_QUICK_OPEN)
        .map(|(_, path)| path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 全文検索は無視するフォルダを飛ばし_行と位置を返す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/x")).unwrap();
        std::fs::write(
            dir.path().join("src/a.rs"),
            "fn main() {\n    let Hello = 1;\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("node_modules/x/b.js"), "hello").unwrap();
        std::fs::write(dir.path().join("bin.dat"), [b'h', 0, b'e']).unwrap();
        let found = search(dir.path(), "hello", Options::default(), "bad");
        assert_eq!(found.files.len(), 1);
        let (path, matches) = &found.files[0];
        assert_eq!(path, "src/a.rs");
        assert_eq!(matches[0].line, 2);
        assert_eq!(
            &matches[0].text[matches[0].start..][..matches[0].len],
            "Hello"
        );
        // 大文字と小文字を分けると見つからない。
        let strict = Options {
            case_sensitive: true,
            regex: false,
        };
        assert_eq!(search(dir.path(), "hello", strict, "bad").count(), 0);
        // 正規表現の誤りは知らせる。
        let regex = Options {
            case_sensitive: false,
            regex: true,
        };
        assert_eq!(
            search(dir.path(), "(", regex, "bad").error.as_deref(),
            Some("bad")
        );
        assert_eq!(search(dir.path(), "let \\w+", regex, "bad").count(), 1);
    }

    #[test]
    fn ファイル名に近いものを上に出す() {
        let files = vec![
            "src/app.rs".to_owned(),
            "docs/apple.md".to_owned(),
            "src/a/p/p.rs".to_owned(),
            "README.md".to_owned(),
        ];
        assert_eq!(
            quick_open(&files, "app"),
            ["src/app.rs", "docs/apple.md", "src/a/p/p.rs"]
        );
        assert!(fuzzy_score("README.md", "xyz").is_none());
        assert_eq!(quick_open(&files, "").len(), 4);
    }
}
