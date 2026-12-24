//! スマホの画面からの、作業フォルダの検索（ファイル名と、ファイルの中身）。
//!
//! - 探し方は、Mac の「検索」のタブと、ファイル名で開く画面と同じ物（`search`）を使います。探すのは、開いている場所の作業フォルダの
//!   中だけです。
//! - ファイルを読むので、待ち受けの糸の外で動かします。

use crate::remote_contents::{Failure, Workspace};
use crate::search::{self, Options};
use serde_json::{Value, json};

/// 検索する語の長さの上限（バイト）。
const MAX_QUERY: usize = 1024;
/// スマホに送る、見つかった行の数の上限。
const MAX_SHOWN: usize = 300;
/// 1 行の抜き出しの長さの上限（字）。見つけた所の後ろを切る。
const MAX_LINE: usize = 200;

/// 依頼の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchCall {
    /// ファイル名で探す。
    Names,
    /// ファイルの中身を探す。
    Text,
}

impl SearchCall {
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "search_names" => Some(Self::Names),
            "search_text" => Some(Self::Text),
            _ => None,
        }
    }
}

pub(crate) fn run(
    kind: SearchCall,
    workspace: Option<&Workspace>,
    message: &Value,
) -> Result<Value, Failure> {
    let root = &workspace.ok_or(Failure::NoWorkspace)?.root;
    let query = message["query"]
        .as_str()
        .filter(|query| query.len() <= MAX_QUERY)
        .ok_or(Failure::BadRequest)?;
    match kind {
        SearchCall::Names => {
            let files = search::list_files(root);
            Ok(json!({ "files": search::quick_open(&files, query) }))
        }
        SearchCall::Text => {
            let options = Options {
                case_sensitive: message["case"] == true,
                regex: message["regex"] == true,
            };
            if query.is_empty() {
                return Ok(json!({ "files": [], "count": 0, "more": false }));
            }
            let found = search::search(root, query, options, "");
            if found.error.is_some() {
                return Ok(json!({ "invalid": true }));
            }
            let mut left = MAX_SHOWN;
            let mut files = Vec::new();
            for (path, matches) in &found.files {
                let rows: Vec<Value> = matches.iter().take(left).map(row).collect();
                if rows.is_empty() {
                    break;
                }
                left -= rows.len();
                files.push(json!({ "path": path, "rows": rows }));
            }
            Ok(json!({
                "files": files,
                "found": found.files.len(),
                "count": found.count(),
                "more": found.truncated || found.count() > MAX_SHOWN,
            }))
        }
    }
}

/// 見つけた 1 行（前・見つけた所・後ろの 3 つに分けて送る。スマホは字の位置を数え直さない）。
fn row(found: &search::Match) -> Value {
    let (before, rest) = found.text.split_at(found.start);
    let (hit, after) = rest.split_at(found.len);
    let after: String = after.chars().take(MAX_LINE).collect();
    let hit: String = hit.chars().take(MAX_LINE).collect();
    json!({ "line": found.line, "text": [before, hit, after] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 作業フォルダの中を_ファイル名と中身で探せる() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/tax.ts"), "const 税率 = 0.1;\nTax\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "tax\n").unwrap();
        let place = Workspace::at(dir.path());
        let ask = |kind, message: Value| run(kind, Some(&place), &message).unwrap();
        let names = ask(SearchCall::Names, json!({ "query": "tax" }));
        assert_eq!(names["files"], json!(["src/tax.ts"]));
        let found = ask(SearchCall::Text, json!({ "query": "税率" }));
        assert_eq!(
            found["files"],
            json!([{ "path": "src/tax.ts", "rows": [{ "line": 1, "text": ["const ", "税率", " = 0.1;"] }] }])
        );
        assert_eq!(ask(SearchCall::Text, json!({ "query": "tax" }))["count"], 2);
        let exact = json!({ "query": "tax", "case": true });
        assert_eq!(ask(SearchCall::Text, exact)["count"], 1);
        let broken = json!({ "query": "(", "regex": true });
        assert_eq!(ask(SearchCall::Text, broken)["invalid"], true);
        assert_eq!(
            run(SearchCall::Names, None, &json!({ "query": "" })),
            Err(Failure::NoWorkspace)
        );
    }
}
