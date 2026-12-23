//! 会話の本文に出てくるファイルのパス（`src/a.rs:12`・`/Users/me/a.md`・`~/a.md` など）を探して、
//! 押すとエディタで開くリンクにします（tanacode の filePaths.ts を移したもの）。
//! 本文は文章なので、パスの形をしているだけでは足りません（`/api/users` や `and/or` も形は同じ）。
//! ここでは候補を拾い、リンクにするのは、実在するファイルと確かめられたものだけです。

use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// リンクの URL の頭。これで始まるリンクは、ブラウザでなくエディタで開きます。
pub(crate) const SCHEME: &str = "tanacode-file:";

const NAME: &str = r"[\p{L}\p{N}\p{M}_@+%~.\-]";

/// 文字列の中のパス: 絶対パス（`/` か `~/` で始まる）か、2 つ以上の部分に分かれた相対パス。
/// あとに `:12`・`:12:3`・`#L12` を付けると行になります。
static RUN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"((?:~/)?(?:/{NAME}+)+|~/{NAME}+(?:/{NAME}+)*|{NAME}+(?:/{NAME}+)+)(?::(\d+)(?::\d+)?|#L(\d+)(?:-L?\d+)?)?"
    ))
    .unwrap()
});
static EXTENSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.[A-Za-z][A-Za-z0-9]{0,9}$").unwrap());

/// 拾ったパス。`range` は字（char）の位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub range: std::ops::Range<usize>,
    pub path: String,
    pub line: Option<usize>,
}

/// `/compact` のように 1 つの部分だけの絶対パスや、拡張子の無い相対パスは、パスと見ません。
fn plausible(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with("~/") {
        path.split('/').filter(|part| !part.is_empty()).count() >= 2 || EXTENSION.is_match(path)
    } else {
        EXTENSION.is_match(path)
    }
}

/// 前の字がパスの途中に見えるとき（URL の `https://host/a.md` や `2026/10/22` の途中）は拾いません。
fn inside_word(before: Option<char>) -> bool {
    before.is_some_and(|ch| ch.is_ascii_alphanumeric() || "_@+%~.:/\\-".contains(ch))
}

/// 文字列の中のパスらしい並び。日本語の助詞が続くとき（`/a/b.mdを開く`）は、拡張子までにします。
pub(crate) fn paths_in(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    for caps in RUN.captures_iter(text) {
        let whole = caps.get(0).unwrap();
        let path_match = caps.get(1).unwrap();
        if inside_word(text[..whole.start()].chars().next_back()) {
            continue;
        }
        let mut path = path_match.as_str().to_owned();
        let mut end = whole.end();
        let line = caps
            .get(2)
            .or_else(|| caps.get(3))
            .and_then(|m| m.as_str().parse().ok());
        if whole.end() == path_match.end() {
            let trimmed = path.trim_end_matches('.').to_owned();
            end -= path.len() - trimmed.len();
            path = trimmed;
        }
        // 拡張子の直後で日本語などに変わるところで切ります。
        if let Some(cut) = ascii_tail_cut(&path) {
            path.truncate(cut);
            end = path_match.start() + cut;
        }
        if path.is_empty() || !plausible(&path) {
            continue;
        }
        let start = text[..whole.start()].chars().count();
        let end = start + text[whole.start()..end].chars().count();
        found.push(Found {
            range: start..end,
            path,
            line: if end == start + text[whole.start()..whole.end()].chars().count() {
                line
            } else {
                None
            },
        });
    }
    found
}

/// `a/b.mdを` の `.md` のあと、ASCII でない字に変わる位置（バイト）。
fn ascii_tail_cut(path: &str) -> Option<usize> {
    static CUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.*?\.[A-Za-z][A-Za-z0-9]{0,9})[^\x00-\x7F]").unwrap());
    CUT.captures(path).map(|caps| caps.get(1).unwrap().end())
}

/// インラインのコードの中身が、全体で 1 つのパスのとき（絶対パスは空白を含んでもよい）。
pub(crate) fn path_of_code(code: &str) -> Option<(String, Option<usize>)> {
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(~?/[^\n]+?)(?::(\d+)(?::\d+)?|#L(\d+)(?:-L?\d+)?)?$").unwrap()
    });
    let body = code.trim();
    let caps = WHOLE.captures(body).or_else(|| {
        RUN.captures(body).filter(|caps| {
            caps.get(0)
                .is_some_and(|m| m.start() == 0 && m.end() == body.len())
        })
    })?;
    let path = caps.get(1)?.as_str().to_owned();
    let line = caps
        .get(2)
        .or_else(|| caps.get(3))
        .and_then(|m| m.as_str().parse().ok());
    plausible(&path).then_some((path, line))
}

/// リンクの URL（`tanacode-file:絶対パス#行`）。
pub(crate) fn url(path: &Path, line: Option<usize>) -> String {
    match line {
        Some(line) => format!("{SCHEME}{}#{line}", path.display()),
        None => format!("{SCHEME}{}", path.display()),
    }
}

/// リンクの URL から、絶対パスと行。
pub(crate) fn parse_url(url: &str) -> Option<(PathBuf, Option<usize>)> {
    let rest = url.strip_prefix(SCHEME)?;
    match rest.rsplit_once('#') {
        Some((path, line)) if line.chars().all(|ch| ch.is_ascii_digit()) && !line.is_empty() => {
            Some((PathBuf::from(path), line.parse().ok()))
        }
        _ => Some((PathBuf::from(rest), None)),
    }
}

/// 見つかったファイル（リンクの先）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub path: PathBuf,
    /// ツールチップの場所の下に添える文（書き手の作業フォルダが無く、代わりのファイルを開くとき）。
    pub note: Option<String>,
}

/// 本文の中のパスが、実在するファイルかを答える物（描く間に聞かれる）。
pub(crate) trait Files {
    fn find(&self, path: &str) -> Option<Hit>;
    /// 答えが、描いたあとで変わることがあるか（裏で確かめる）。真なら、リンクになっても字の幅が変わらないよう、
    /// 色だけを替えます。
    fn late(&self) -> bool;
}

impl Files for Resolver {
    fn find(&self, path: &str) -> Option<Hit> {
        self.resolve(path).map(|path| Hit { path, note: None })
    }

    fn late(&self) -> bool {
        false
    }
}

/// パスを、実在するファイルの絶対パスにします。相対パスはワークスペース、次に追加したフォルダから探します。
/// 確かめた結果は覚えておき、数秒ごとに忘れます（エージェントが書いたファイルを、あとでリンクにするため）。
pub(crate) struct Resolver {
    pub workspace: Option<PathBuf>,
    pub added: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    cache: std::cell::RefCell<HashMap<String, Option<PathBuf>>>,
}

impl Resolver {
    pub(crate) fn new(
        workspace: Option<PathBuf>,
        added: Vec<PathBuf>,
        home: Option<PathBuf>,
    ) -> Self {
        Self {
            workspace,
            added,
            home,
            cache: Default::default(),
        }
    }

    pub(crate) fn resolve(&self, path: &str) -> Option<PathBuf> {
        if let Some(hit) = self.cache.borrow().get(path) {
            return hit.clone();
        }
        let candidates: Vec<PathBuf> = if let Some(rest) = path.strip_prefix("~/") {
            self.home.iter().map(|home| home.join(rest)).collect()
        } else if path.starts_with('/') {
            vec![PathBuf::from(path)]
        } else {
            self.workspace
                .iter()
                .chain(&self.added)
                .map(|root| root.join(path.trim_start_matches("./")))
                .collect()
        };
        let hit = candidates.into_iter().find(|path| path.is_file());
        self.cache.borrow_mut().insert(path.to_owned(), hit.clone());
        hit
    }

    /// 覚えた結果を忘れます。
    pub(crate) fn forget(&self) {
        self.cache.borrow_mut().clear();
    }

    /// 同じ場所を見ているか。
    pub(crate) fn same(&self, workspace: &Option<PathBuf>, added: &[PathBuf]) -> bool {
        &self.workspace == workspace && self.added == added
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(text: &str) -> Vec<(String, Option<usize>)> {
        paths_in(text)
            .into_iter()
            .map(|found| (found.path, found.line))
            .collect()
    }

    #[test]
    fn 文の中のパスらしいものを拾う() {
        assert_eq!(
            paths("src/app.rs:12 と /Users/me/a.md を見た。"),
            [
                ("src/app.rs".to_owned(), Some(12)),
                ("/Users/me/a.md".to_owned(), None)
            ]
        );
        assert_eq!(
            paths("~/notes/today.md."),
            [("~/notes/today.md".to_owned(), None)]
        );
        assert_eq!(paths("/a/b.mdを開く"), [("/a/b.md".to_owned(), None)]);
        assert_eq!(
            paths("docs/x.md#L5-L9"),
            [("docs/x.md".to_owned(), Some(5))]
        );
        // パスでないもの。
        assert!(paths("and/or と /compact と https://example.com/a.md と 2026/10/22").is_empty());
        let found = &paths_in("見て src/a.rs")[0];
        assert_eq!(found.range, 3..11);
    }

    #[test]
    fn コードの中は全体が_1_つのパスのときだけ() {
        assert_eq!(
            path_of_code("/Users/me/My Docs/a.md:3"),
            Some(("/Users/me/My Docs/a.md".to_owned(), Some(3)))
        );
        assert_eq!(
            path_of_code("src/main.rs"),
            Some(("src/main.rs".to_owned(), None))
        );
        assert_eq!(path_of_code("cargo test src/main.rs"), None);
    }

    #[test]
    fn 実在するファイルだけを絶対パスにする() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "").unwrap();
        let resolver = Resolver::new(Some(dir.path().to_path_buf()), Vec::new(), None);
        assert_eq!(
            resolver.resolve("src/a.rs"),
            Some(dir.path().join("src/a.rs"))
        );
        assert_eq!(resolver.resolve("src/b.rs"), None);
        std::fs::write(dir.path().join("src/b.rs"), "").unwrap();
        assert_eq!(resolver.resolve("src/b.rs"), None);
        resolver.forget();
        assert!(resolver.resolve("src/b.rs").is_some());
        let link = url(&dir.path().join("src/a.rs"), Some(4));
        assert_eq!(
            parse_url(&link),
            Some((dir.path().join("src/a.rs"), Some(4)))
        );
    }
}
