//! ソース管理の変更の見せ方（平らな一覧とフォルダのツリー）。tanacode の `shared/scm-tree.ts` の移植です。
//!
//! パスの並びから木を作ります。VS Code と同じく、フォルダが先・ファイルが後（どちらも名前の順）で、
//! 子がフォルダ 1 つだけのフォルダは 1 行にまとめます（`a/b/c`）。

use std::collections::{BTreeMap, HashSet};

/// 変更の見せ方。設定に `id` で残します（次に起動したときも同じ見せ方にする）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScmLayout {
    /// ファイルを並べるだけ（名前と、その右にフォルダ）。
    #[default]
    List,
    /// フォルダごとの入れ子。
    Tree,
}

impl ScmLayout {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Tree => "tree",
        }
    }

    /// 知らない値（後の版で増えたもの）は `None`。呼ぶ側は一覧として見せ、保存し直さない
    /// （前の版で起動しても、後の版で選んだ見せ方を消さないため）。
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "list" => Some(Self::List),
            "tree" => Some(Self::Tree),
            _ => None,
        }
    }
}

/// 画面に出す 1 行。`item` は渡したパスの並びの番号です。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// フォルダの行（ツリーだけ）。`items` はその下のすべてのファイル（フォルダごとのステージ・破棄に使う）。
    Dir {
        name: String,
        path: String,
        depth: usize,
        open: bool,
        items: Vec<usize>,
    },
    /// ファイルの行。`depth` は一覧なら `None`、ツリーならフォルダの深さ（いちばん上が 0）。
    File { item: usize, depth: Option<usize> },
}

/// 木のフォルダ（作っている途中）。
#[derive(Default)]
struct Dir {
    dirs: BTreeMap<String, Dir>,
    files: Vec<(String, usize)>,
    items: Vec<usize>,
}

/// 名前の順（大文字と小文字を区別せず、同じなら字のまま）。
fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    compare_names(a, b)
}

/// 全角の英数字・記号（！〜～）を半角に寄せるときのずれ。
const FULLWIDTH_OFFSET: u32 = 0xFEE0;
/// カタカナ（ァ〜ヶ）をひらがなに寄せるときのずれ。
const KATAKANA_OFFSET: u32 = 0x60;

/// 1 字の並べ方の鍵（字の種類・字）。tanacode の `localeCompare` と同じく、記号 → 数字 → 英字 → そのほか
/// （かな・漢字）の順にし、大文字と小文字・ASCII の範囲の全角と半角（！〜～）・カタカナとひらがなは同じ字として比べます。
/// 本物の `localeCompare`（ICU）とは次の所がずれます（字の番号の順になる）: 半角カナ（ｱ）はかなの後、
/// é などアクセント付きの字は英字の後、長音（ー）はひらがなの後、記号どうしは ASCII の順。
fn char_key(ch: char) -> (u8, char) {
    let code = ch as u32;
    let ch = match code {
        0xFF01..=0xFF5E => char::from_u32(code - FULLWIDTH_OFFSET).unwrap_or(ch),
        0x30A1..=0x30F6 => char::from_u32(code - KATAKANA_OFFSET).unwrap_or(ch),
        _ => ch,
    };
    let ch = ch.to_lowercase().next().unwrap_or(ch);
    let class = if ch.is_ascii_digit() {
        1
    } else if ch.is_ascii_alphabetic() {
        2
    } else if ch.is_ascii() {
        0
    } else {
        3
    };
    (class, ch)
}

/// 名前の順（tanacode の `localeCompare` に寄せる）。字の鍵で比べ、同じなら小文字・ひらがな・半角を先にし、
/// それでも同じなら字のままで比べます。
pub(crate) fn compare_names(a: &str, b: &str) -> std::cmp::Ordering {
    let variant = |ch: char| {
        (
            ch.is_uppercase(),
            matches!(ch as u32, 0x30A1..=0x30F6 | 0xFF01..=0xFF5E),
        )
    };
    a.chars()
        .map(char_key)
        .cmp(b.chars().map(char_key))
        .then_with(|| a.chars().map(variant).cmp(b.chars().map(variant)))
        .then_with(|| a.cmp(b))
}

/// 変更の行を並べます。ツリーでは `collapsed`（畳んだフォルダのパス）の中は出しません。
pub(crate) fn lines(paths: &[&str], layout: ScmLayout, collapsed: &HashSet<String>) -> Vec<Line> {
    if layout == ScmLayout::List {
        return (0..paths.len())
            .map(|item| Line::File { item, depth: None })
            .collect();
    }
    let mut root = Dir::default();
    for (item, path) in paths.iter().enumerate() {
        let mut parts: Vec<&str> = path.split('/').collect();
        let name = parts.pop().unwrap_or_default();
        let mut dir = &mut root;
        for part in parts {
            dir = dir.dirs.entry(part.to_owned()).or_default();
            dir.items.push(item);
        }
        dir.files.push((name.to_owned(), item));
    }
    let mut out = Vec::new();
    push_children(&root, "", 0, collapsed, &mut out);
    out
}

fn push_children(
    dir: &Dir,
    prefix: &str,
    depth: usize,
    collapsed: &HashSet<String>,
    out: &mut Vec<Line>,
) {
    let mut dirs: Vec<(&String, &Dir)> = dir.dirs.iter().collect();
    dirs.sort_by(|a, b| by_name(a.0, b.0));
    for (name, child) in dirs {
        // 子がフォルダ 1 つだけでファイルが無ければ、その子と 1 行にまとめる。
        let (mut name, mut child) = (name.clone(), child);
        while child.files.is_empty() && child.dirs.len() == 1 {
            let (only_name, only) = child.dirs.iter().next().expect("フォルダが 1 つある");
            name = format!("{name}/{only_name}");
            child = only;
        }
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let open = !collapsed.contains(&path);
        out.push(Line::Dir {
            name,
            path: path.clone(),
            depth,
            open,
            items: child.items.clone(),
        });
        if open {
            push_children(child, &path, depth + 1, collapsed, out);
        }
    }
    let mut files: Vec<&(String, usize)> = dir.files.iter().collect();
    files.sort_by(|a, b| by_name(&a.0, &b.0));
    out.extend(files.into_iter().map(|(_, item)| Line::File {
        item: *item,
        depth: Some(depth),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str, path: &str, depth: usize, open: bool, items: &[usize]) -> Line {
        Line::Dir {
            name: name.into(),
            path: path.into(),
            depth,
            open,
            items: items.to_vec(),
        }
    }

    fn file(item: usize, depth: usize) -> Line {
        Line::File {
            item,
            depth: Some(depth),
        }
    }

    #[test]
    fn 一覧は渡した順に並べる() {
        let paths = ["b.rs", "a/x.rs"];
        assert_eq!(
            lines(&paths, ScmLayout::List, &HashSet::new()),
            vec![
                Line::File {
                    item: 0,
                    depth: None
                },
                Line::File {
                    item: 1,
                    depth: None
                }
            ]
        );
    }

    #[test]
    fn ツリーはフォルダを先に名前の順で並べ_子が1つのフォルダをまとめる() {
        let paths = [
            "README.md",
            "src/ui/view.rs",
            "src/main.rs",
            "docs/design/system/a.md",
            "Cargo.toml",
        ];
        assert_eq!(
            lines(&paths, ScmLayout::Tree, &HashSet::new()),
            vec![
                dir("docs/design/system", "docs/design/system", 0, true, &[3]),
                file(3, 1),
                dir("src", "src", 0, true, &[1, 2]),
                dir("ui", "src/ui", 1, true, &[1]),
                file(1, 2),
                file(2, 1),
                file(4, 0),
                file(0, 0),
            ]
        );
    }

    #[test]
    fn 同じ頭のフォルダは別のフォルダとして並べる() {
        let paths = ["src2/b.rs", "src/a.rs"];
        assert_eq!(
            lines(&paths, ScmLayout::Tree, &HashSet::new()),
            vec![
                dir("src", "src", 0, true, &[1]),
                file(1, 1),
                dir("src2", "src2", 0, true, &[0]),
                file(0, 1),
            ]
        );
    }

    #[test]
    fn まとめたフォルダにファイルが増えたら_まとめを解いて並べる() {
        // a/b にファイルが 1 つだけのうちは「a/b」の 1 行
        assert_eq!(
            lines(&["a/b/x.rs"], ScmLayout::Tree, &HashSet::new()),
            vec![dir("a/b", "a/b", 0, true, &[0]), file(0, 1)]
        );
        // a の直下にもファイルが増えたら、a と b に分かれる（フォルダが先）
        assert_eq!(
            lines(&["a/b/x.rs", "a/y.rs"], ScmLayout::Tree, &HashSet::new()),
            vec![
                dir("a", "a", 0, true, &[0, 1]),
                dir("b", "a/b", 1, true, &[0]),
                file(0, 2),
                file(1, 1),
            ]
        );
    }

    #[test]
    fn localecompare_とずれる字は_字の番号の順に並べる() {
        // 本物の localeCompare なら é は e と、ｱ は あ と並ぶが、ここでは字の番号の順（今の並びを決めておく）
        let mut names = vec!["ｱ.md", "ー.md", "é.md", "あ.md", "f.md", "~x", "-x"];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(
            names,
            vec!["-x", "~x", "f.md", "é.md", "あ.md", "ー.md", "ｱ.md"]
        );
    }

    #[test]
    fn 名前の順は記号_数字_英字_かなの順で_大文字と小文字やカタカナとひらがなを同じに見る() {
        let mut names = vec![
            "b.rs", "B.md", "_x", "10.txt", "あ.md", "イ.md", "a.rs", "い.md", "Ａ.txt", "{z}",
        ];
        names.sort_by(|a, b| compare_names(a, b));
        assert_eq!(
            names,
            vec![
                "_x", "{z}", "10.txt", "a.rs", "Ａ.txt", "B.md", "b.rs", "あ.md", "い.md", "イ.md"
            ]
        );
    }

    #[test]
    fn 畳んだフォルダの中は出さないが_フォルダの操作は中のすべてに効く() {
        let paths = ["src/ui/view.rs", "src/main.rs"];
        let collapsed: HashSet<String> = ["src".to_owned()].into();
        assert_eq!(
            lines(&paths, ScmLayout::Tree, &collapsed),
            vec![dir("src", "src", 0, false, &[0, 1])]
        );
    }

    #[test]
    fn 見せ方の_id_を読み戻し_知らない値は一覧にする() {
        for layout in [ScmLayout::List, ScmLayout::Tree] {
            assert_eq!(ScmLayout::from_id(layout.id()), Some(layout));
        }
        assert_eq!(ScmLayout::from_id("grid"), None);
    }
}
