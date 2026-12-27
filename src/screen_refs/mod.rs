//! 画面が [`crate::core::Core`] を直接使う所を数え、増えないようにするテスト。
//!
//! `src/screen_refs/` の一覧は、直接使う関数と、使う回数です。画面を置き換える担当ごとにファイルを分けています。
//! **一覧にある関数が、その担当の変えてよい範囲です。** 置き換えて減らしたら、自分のファイルの数を下げます（0 になったら
//! 行を消す）。すべての一覧が空になったら、画面は `Core` を直接使っていません。
//!
//! 行の終わりの「共有」は、ほかの担当の関数からも呼ばれる関数です。段階 5 の最後の PR まで、引数と戻り値を変えません。

use regex::Regex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 担当と、その一覧。
const LISTS: [(&str, &str); 6] = [
    ("lists.txt", include_str!("lists.txt")),
    ("channels.txt", include_str!("channels.txt")),
    ("talk.txt", include_str!("talk.txt")),
    ("input.txt", include_str!("input.txt")),
    ("settings.txt", include_str!("settings.txt")),
    ("last.txt", include_str!("last.txt")),
];

/// 関数（ファイルと名前）ごとの、直接使う回数。
type Refs = BTreeMap<(String, String), usize>;

/// 画面のソース。コア、Provider、テストは数えません。
fn screen_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if !["core", "provider", "screen_refs", "screen_tests"].contains(&name.as_str()) {
                screen_files(&path, found);
            }
        } else if name.ends_with(".rs")
            && !name.ends_with("tests.rs")
            && !["app_screenshots.rs", "perf_bench.rs"].contains(&name.as_str())
        {
            found.push(path);
        }
    }
}

/// コメントと、テストだけの項目（`#[cfg(test)]`、`#[test]`）を除きます。項目の終わりは字下げで見ます（`cargo fmt` の形）。
fn product(code: &str) -> String {
    let test_only = Regex::new(r"^\s*#\[(cfg\((all\()?test|(tokio::)?test\b)").unwrap();
    let mut kept = Vec::new();
    let mut lines = code.lines().peekable();
    while let Some(line) = lines.next() {
        if !test_only.is_match(line) {
            kept.push(line.split("//").next().unwrap_or_default());
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let attached = |line: &&str| {
            let line = line.trim_start();
            line.starts_with("#[") || line.starts_with("//")
        };
        while lines.next_if(attached).is_some() {}
        let Some(first) = lines.next() else { break };
        if first.trim_end().ends_with([';', ',']) || first.trim_end().ends_with('}') {
            continue;
        }
        for line in lines.by_ref() {
            // 引数を折り返した関数の `) -> Self {` は、項目の終わりではない。
            let closes = line.trim_start().starts_with(['}', ')']) && !line.ends_with('{');
            if closes && line.len() - line.trim_start().len() == indent {
                break;
            }
        }
    }
    kept.join("\n")
}

fn count(file: &str, code: &str, refs: &mut Refs) {
    let start = Regex::new(r"(?m)^ {0,4}(?:pub(?:\([^)]*\))? )?(?:async |unsafe |const )*fn (\w+)")
        .unwrap();
    let direct = Regex::new(concat!(
        r"\b(?:self|app)\s*\.core\b|\bon_core\(|",
        r"\.(?:agent|agent_mut)\(\)|\.(?:agent_view|agent_view_mut|with_view)\("
    ))
    .unwrap();
    // 画面が使ってよい受け渡し（`src/core/side.rs`）は数えない。
    let link = Regex::new(concat!(
        r"\bself\s*\.core\s*\.(?:request|close|look|take|take_wait|closing|",
        r"close_overdue|wait_more|crashed|stop)\("
    ))
    .unwrap();
    let code = link.replace_all(&product(code), "link(").into_owned();
    let starts: Vec<(usize, &str)> = start
        .captures_iter(&code)
        .map(|found| {
            (
                found.get(0).unwrap().start(),
                found.get(1).unwrap().as_str(),
            )
        })
        .collect();
    for (index, (from, name)) in starts.iter().enumerate() {
        let to = starts.get(index + 1).map_or(code.len(), |next| next.0);
        let uses = direct.find_iter(&code[*from..to]).count();
        if uses > 0 {
            *refs
                .entry((file.to_owned(), (*name).to_owned()))
                .or_default() += uses;
        }
    }
}

/// 一覧の 1 行（`ファイル 関数 回数`、共有する関数は最後に「共有」）を読みます。
fn listed() -> BTreeMap<(String, String), (usize, &'static str)> {
    let mut all = BTreeMap::new();
    for (list, text) in LISTS {
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let words: Vec<&str> = line.split_whitespace().collect();
            let [file, name, uses, shared @ ..] = words.as_slice() else {
                panic!("{list} の行を読めません: {line}");
            };
            assert!(
                shared.is_empty() || shared == ["共有"],
                "{list} の行を読めません: {line}"
            );
            let key = ((*file).to_owned(), (*name).to_owned());
            let before = all.insert(key, (uses.parse().unwrap(), list));
            assert!(before.is_none(), "2 つの一覧に入っています: {line}");
        }
    }
    all
}

#[test]
fn 画面がコアを直接使う所は_担当の一覧と同じで_増えない() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    screen_files(&root.join("src"), &mut files);
    let mut refs = Refs::new();
    for path in files {
        let file = path.strip_prefix(root.join("src")).unwrap();
        let code = std::fs::read_to_string(&path).unwrap();
        count(&file.to_string_lossy(), &code, &mut refs);
    }
    let listed = listed();
    let mut wrong = Vec::new();
    for ((file, name), uses) in &refs {
        match listed.get(&(file.clone(), name.clone())) {
            None => wrong.push(format!(
                "{file} {name} {uses}: 一覧に無い関数がコアを直接使っています。公開した状態と操作（`request`）を使ってください"
            )),
            Some((known, _)) if uses > known => wrong.push(format!(
                "{file} {name}: {known} → {uses} に増えました。公開した状態と操作（`request`）を使ってください"
            )),
            Some((known, list)) if uses < known => wrong.push(format!(
                "{file} {name}: {known} → {uses} に減りました。{list} の数を下げてください"
            )),
            Some(_) => {}
        }
    }
    for ((file, name), (_, list)) in &listed {
        if !refs.contains_key(&(file.clone(), name.clone())) {
            wrong.push(format!(
                "{file} {name}: 直接使わなくなりました。{list} の行を消してください"
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn テストだけの項目とコメントは数えず_改行をまたぐ書き方も数える() {
    let code = "impl App {
    fn one(&mut self) {
        // self.core は数えない
        let name = self
            .core
            .name();
        self.on_core(|core| core.save());
        self.core.request(command, shown);
        self.core.take_effects();
        self.agent().busy
    }

    #[cfg(test)]
    fn helper(&self) {
        self.core.check();
    }

    #[cfg(test)]
    fn long_helper(
        &self,
    ) -> bool {
        self.core.check()
    }

    fn two(&self) {
        self.public.l.t(\"a\");
    }
}

#[cfg(test)]
mod tests {
    fn three(app: &App) {
        app.core.check();
    }
}
";
    let mut refs = Refs::new();
    count("a.rs", code, &mut refs);
    let expected = [(("a.rs".to_owned(), "one".to_owned()), 4)];
    assert_eq!(refs, Refs::from(expected));
}
