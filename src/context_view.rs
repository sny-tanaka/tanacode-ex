//! エージェントのコンテキストに入っているもの（tanacode の「コンテキスト」のパネルと、エクスプローラーの読んだ・書いた印の移植）。
//!
//! tanacode-ex は会話（`Message` の列）を自分で持つので、Claude Code の会話ログを読む代わりに、その列から数えます。
//! 最適化圧縮は会話を消してメモから再開するので、「圧縮より前に読んだ」印は持ちません（消えたものは数えません）。

use crate::{
    compact::estimate_text,
    runtime::{Message, ToolCall},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// 一覧の 1 行の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 利用者の依頼（再開の文を含みます）。
    Request,
    /// モデルの応答の文。
    Reply,
    /// モデルが出したツールの呼び出し（引数）。
    Call,
    /// ツールの結果。
    Result,
}

/// コンテキストの 1 行。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub kind: Kind,
    /// 何か（依頼の頭、ツールの名前と対象など）。
    pub label: String,
    pub tokens: usize,
    /// 会話の中の順番。
    pub order: usize,
}

/// ファイルについて、エージェントが知っていること。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Knowledge {
    /// 読んだ。
    Read,
    /// 書いた（中身を知っている）。
    Edited,
}

fn first_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut short: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        short.push('…');
    }
    short
}

fn call_label(call: &ToolCall) -> String {
    let summary = crate::tools::summarize(&call.name, &call.arguments);
    if summary.is_empty() {
        call.name.clone()
    } else {
        format!("{} · {}", call.name, first_line(&summary, 80))
    }
}

/// 会話を、コンテキストの行に分けます。
pub(crate) fn items(history: &[Message]) -> Vec<Item> {
    let mut calls: HashMap<&str, &ToolCall> = HashMap::new();
    let mut items = Vec::new();
    for message in history {
        let order = items.len();
        match message {
            Message::User(text) | Message::Skill { prompt: text, .. } => items.push(Item {
                kind: Kind::Request,
                label: first_line(text, 80),
                tokens: estimate_text(text) + 4,
                order,
            }),
            Message::Assistant {
                content,
                calls: made,
            } => {
                if !content.trim().is_empty() {
                    items.push(Item {
                        kind: Kind::Reply,
                        label: first_line(content, 80),
                        tokens: estimate_text(content),
                        order,
                    });
                }
                for call in made {
                    calls.insert(call.id.as_str(), call);
                    items.push(Item {
                        kind: Kind::Call,
                        label: call_label(call),
                        tokens: estimate_text(&call.name)
                            + estimate_text(&call.arguments.to_string())
                            + 8,
                        order: items.len(),
                    });
                }
            }
            Message::Tool {
                id, name, content, ..
            } => items.push(Item {
                kind: Kind::Result,
                label: calls
                    .get(id.as_str())
                    .map_or_else(|| name.clone(), |call| call_label(call)),
                tokens: estimate_text(content) + 4,
                order,
            }),
        }
    }
    items
}

/// 読んだ・書いたファイル（ワークスペースからの相対パスは、ワークスペースの中の絶対パスにします）。
/// 失敗したツールは数えません。書いたことは、あとで読んだだけの印で上書きしません。
pub(crate) fn files(history: &[Message], workspace: &Path) -> HashMap<PathBuf, Knowledge> {
    let failed: Vec<&str> = history
        .iter()
        .filter_map(|message| match message {
            Message::Tool {
                id, is_error: true, ..
            } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let mut files = HashMap::new();
    for message in history {
        let Message::Assistant { calls, .. } = message else {
            continue;
        };
        for call in calls {
            if failed.contains(&call.id.as_str()) {
                continue;
            }
            let knowledge = match call.name.as_str() {
                "read_workspace_file" => Knowledge::Read,
                "write_workspace_file"
                | "edit_workspace_file"
                | crate::read_media::NOTEBOOK_EDIT => Knowledge::Edited,
                _ => continue,
            };
            let Some(path) = call.arguments["path"]
                .as_str()
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            let path = workspace.join(path);
            let entry = files.entry(path).or_insert(knowledge);
            if knowledge == Knowledge::Edited {
                *entry = Knowledge::Edited;
            }
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, path: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: json!({ "path": path }),
            metadata: None,
        }
    }

    fn result(id: &str, name: &str, content: &str, is_error: bool) -> Message {
        Message::Tool {
            id: id.to_owned(),
            name: name.to_owned(),
            content: content.to_owned(),
            is_error,
            attachments: Vec::new(),
        }
    }

    #[test]
    fn 会話を行に分け_結果には呼び出しの対象を付ける() {
        let history = vec![
            Message::User("README を直して\n詳しく".to_owned()),
            Message::Assistant {
                content: "読みます。".to_owned(),
                calls: vec![call("1", "read_workspace_file", "README.md")],
            },
            result("1", "read_workspace_file", &"あ".repeat(500), false),
        ];
        let items = items(&history);
        assert_eq!(
            items.iter().map(|item| item.kind).collect::<Vec<_>>(),
            [Kind::Request, Kind::Reply, Kind::Call, Kind::Result]
        );
        assert_eq!(items[0].label, "README を直して");
        assert!(items[3].label.starts_with("read_workspace_file"));
        assert!(items[3].label.contains("README.md"));
        assert_eq!(items[3].tokens, 504);
        assert_eq!(
            items.iter().map(|item| item.order).collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
    }

    #[test]
    fn 読んだファイルと書いたファイルに印を付け_失敗は数えない() {
        let root = Path::new("/w");
        let history = vec![
            Message::Assistant {
                content: String::new(),
                calls: vec![
                    call("1", "read_workspace_file", "a.rs"),
                    call("2", "edit_workspace_file", "b.rs"),
                    call("3", "read_workspace_file", "missing.rs"),
                ],
            },
            result("1", "read_workspace_file", "", false),
            result("2", "edit_workspace_file", "", false),
            result("3", "read_workspace_file", "無い", true),
            Message::Assistant {
                content: String::new(),
                calls: vec![
                    call("4", "read_workspace_file", "b.rs"),
                    call("5", "write_workspace_file", "a.rs"),
                ],
            },
            result("4", "read_workspace_file", "", false),
            result("5", "write_workspace_file", "", false),
        ];
        let files = files(&history, root);
        assert_eq!(files.len(), 2);
        assert_eq!(files[&root.join("a.rs")], Knowledge::Edited);
        assert_eq!(files[&root.join("b.rs")], Knowledge::Edited);
    }

    #[test]
    fn ノートブックのセルを直したファイルは書いたファイルにする() {
        let root = Path::new("/w");
        let edit = crate::read_media::NOTEBOOK_EDIT;
        let history = vec![
            Message::Assistant {
                content: String::new(),
                calls: vec![call("1", edit, "a.ipynb")],
            },
            result("1", edit, "", false),
        ];
        assert_eq!(
            files(&history, root)[&root.join("a.ipynb")],
            Knowledge::Edited
        );
    }
}
