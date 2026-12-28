//! Codex の組み込みのツール（コマンドと apply_patch）を、tanacode-ex の確認を通して使わせるための決まり
//! （`codex_app` の、app-server で動かす会話だけ）。
//!
//! 動かすのは Codex ですが、app-server は**動かす前に必ず**確認を求めてきます（`approvalPolicy: untrusted`。コマンドの実行は
//! `item/commandExecution/requestApproval`、ファイルの変更は `item/fileChange/requestApproval`）。それを Runtime に回し、
//! 答えが出てから返します。返すのは今回だけの許し（`accept`）で、Codex に覚えさせる許し（`acceptForSession` など）は使いません。
//!
//! 確認を通らずに動く道は、次のとおり塞ぎます。
//! - 聞かずに許す決まり（`rules/*.rules`）は、専用の `CODEX_HOME` に置かない。この Mac 全体の決まり（`/etc/codex/rules`）が
//!   あるときは、組み込みを使わせない（[`usable`]）。
//! - 動いているコマンドへの入力（`write_stdin`）は聞かれないので、端末の形（`unified_exec_tty`）を切り、コマンドの標準入力を
//!   いつも閉じておく。
//! - 画像を見るツール（`view_image`）は聞かれないので、切ったままにする。代わりに `builtin_tools::VIEW_MEDIA` を渡す。
//!
//! 断るときの返事には、わけを書けません。モデルが次にどうするか決められるよう、わけは発言の続き（`turn/steer`）で届けます。
//! 書いたあとの診断なども、同じ道で届けます。
//!
//! 2026-12-24 に Codex CLI 0.180.0 で確かめました（`docs/architecture.md` の「Codex CLI の Provider」）。

use super::{builtin_tools, cli_mcp::Running, mcp_server};
use crate::{
    runtime::{BuiltinRun, CliTool, ToolCall, ToolRequest},
    tools::{self, ToolResult},
};
use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokio::sync::{mpsc, oneshot};

/// 組み込みを使わせる会話の、確認の決まり。すべてのコマンドと変更を聞かせる。
pub(super) const APPROVAL_POLICY: &str = "untrusted";
/// 組み込みを使わせるときだけ入れ直す Codex の機能（`codex::DISABLED_FEATURES` のうち）。
pub(super) const SHELL_FEATURES: [&str; 2] = ["shell_tool", "unified_exec"];
/// 組み込みを使わせるときも切る、コマンドの端末の形。
pub(super) const TTY_FEATURE: &str = "unified_exec_tty";
/// この Mac 全体の、Codex の決まりの置き場。
const SYSTEM_RULES: &str = "/etc/codex/rules";

/// 組み込みを使わせられなかった CLI（管理者の決まりで、確認の決まりやサンドボックスを変えられない）。アプリを閉じるまで、
/// tanacode-ex のツールで動かす。
static REFUSED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// 組み込みを使わせてよいか。使わせないときは、これまでどおり tanacode-ex のツールを渡す。
pub(super) fn usable(cli: &Path) -> bool {
    let refused = REFUSED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|known| known == cli);
    !refused && !has_rules(Path::new(SYSTEM_RULES))
}

fn has_rules(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|it| it == "rules"))
    })
}

pub(super) fn mark_refused(cli: &Path) {
    REFUSED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(cli.to_path_buf());
}

/// 組み込みを使わせる設定を CLI が受け付けなかった失敗（tanacode-ex のツールで、依頼をやり直す）。
#[derive(Debug)]
pub(super) struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// 1 回の依頼の間の、組み込みのツールの確認と結果。
pub(super) struct Gate<'a> {
    requests: mpsc::Sender<ToolRequest>,
    workspace: &'a Path,
    /// 項目の ID から、このアプリのツールに読み替えた操作。
    calls: HashMap<String, Vec<ToolCall>>,
    /// Runtime の答えを待っている確認。
    asking: FuturesUnordered<BoxFuture<'static, Answered>>,
    /// 通して、動いている呼び出し。
    running: HashMap<String, Running>,
    /// 断った呼び出しの、わけ。
    refused: HashMap<String, String>,
    /// 動かし終えたあとの、Runtime からの添え書き。
    noting: FuturesUnordered<BoxFuture<'static, Option<String>>>,
    /// ターンの終わりに、まだ動いているコマンドがあった。
    left_running: bool,
}

/// 確認の答え。
pub(super) struct Answered {
    /// 返事をする頼みの番号。
    pub rpc: Value,
    item: String,
    answer: Result<Running, String>,
}

/// 次に CLI へ伝えること。
pub(super) enum Next {
    Answer(Answered),
    Note(String),
}

impl<'a> Gate<'a> {
    pub(super) fn new(requests: mpsc::Sender<ToolRequest>, workspace: &'a Path) -> Self {
        Self {
            requests,
            workspace,
            calls: HashMap::new(),
            asking: FuturesUnordered::new(),
            running: HashMap::new(),
            refused: HashMap::new(),
            noting: FuturesUnordered::new(),
            left_running: false,
        }
    }

    /// CLI からの頼みが組み込みのツールの確認なら、Runtime に回します。確認でない・中身を読めないなら偽（断る）。
    pub(super) fn ask(&mut self, request: &Value) -> bool {
        let params = &request["params"];
        let Some(item) = params["itemId"].as_str().filter(|id| !id.is_empty()) else {
            return false;
        };
        // もう通した・断った呼び出しをもう一度聞かれることは無い（サンドボックスの外で動かし直すときの確認など）。
        if self.running.contains_key(item) || self.refused.contains_key(item) {
            return false;
        }
        match request["method"].as_str().unwrap_or_default() {
            "item/commandExecution/requestApproval" => {
                // コマンドへの入力・通信先の確認は、使わせていない。
                let kind = params["kind"].as_str().unwrap_or("command");
                if kind != "command" || !params["networkApprovalContext"].is_null() {
                    return false;
                }
                let Some(call) = self.command(item, params) else {
                    return false;
                };
                self.calls.insert(item.to_owned(), vec![call]);
            }
            "item/fileChange/requestApproval" => {}
            _ => return false,
        }
        let Some([call, also @ ..]) = self.calls.get(item).map(Vec::as_slice) else {
            return false;
        };
        let (decided, answer) = oneshot::channel();
        let (finished, wait) = oneshot::channel();
        let (reply, notes) = oneshot::channel();
        let ask = ToolRequest {
            call: call.clone(),
            by_cli: Some(CliTool::Builtin(BuiltinRun {
                also: also.to_vec(),
                own_outputs: Vec::new(),
                note_limit: None,
                judging: crate::runtime::Judging::Ours,
                decided,
                finished: wait,
            })),
            reply,
        };
        let (requests, rpc, item) = (
            self.requests.clone(),
            request["id"].clone(),
            item.to_owned(),
        );
        self.asking.push(
            async move {
                let ended =
                    || Err("エージェントが終了したため、ツールを実行できませんでした。".to_owned());
                let answer = match requests.send(ask).await {
                    Ok(()) => answer.await.unwrap_or_else(|_| ended()),
                    Err(_) => ended(),
                };
                Answered {
                    rpc,
                    item,
                    answer: answer.map(|()| Running { finished, notes }),
                }
            }
            .boxed(),
        );
        true
    }

    fn command(&self, id: &str, source: &Value) -> Option<ToolCall> {
        let command = source["command"].as_str().filter(|it| !it.is_empty())?;
        let cwd = source["cwd"].as_str().map(Path::new);
        Some(builtin_tools::codex_command(
            id,
            (command, cwd),
            self.workspace,
        ))
    }

    /// 次に CLI へ伝えることを待ちます（無ければ待ち続ける）。
    pub(super) async fn next(&mut self) -> Next {
        loop {
            tokio::select! {
                Some(answered) = self.asking.next() => return Next::Answer(answered),
                Some(note) = self.noting.next() => {
                    if let Some(note) = note {
                        return Next::Note(note);
                    }
                }
                else => std::future::pending().await,
            }
        }
    }

    /// 答えを控え、断ったならモデルに届ける文を返します。
    pub(super) fn answered(&mut self, answered: Answered) -> Option<String> {
        let Answered { item, answer, .. } = answered;
        match answer {
            Ok(running) => {
                self.running.insert(item, running);
                None
            }
            Err(reason) => {
                let what = self.calls.get(&item).and_then(|calls| calls.first());
                let what = what
                    .map(|call| tools::summarize(&call.name, &call.arguments))
                    .unwrap_or_default();
                let text = note(&format!("The call was not run: {what}\n{reason}"));
                self.refused.insert(item, reason);
                Some(text)
            }
        }
    }

    /// 組み込みのツールの項目なら、会話に残す形（tanacode-ex のツールの呼び出しと同じ項目）に直します。終わりの知らせなら、
    /// 結果を Runtime に渡します。確認を通らずに動いた呼び出しなら、その名前も返します。
    pub(super) fn item(
        &mut self,
        item: &Value,
        done: bool,
    ) -> Option<(Vec<Value>, Option<String>)> {
        let id = item["id"].as_str().unwrap_or_default();
        let calls = match item["type"].as_str().unwrap_or_default() {
            "commandExecution" if !self.calls.contains_key(id) => {
                self.command(id, item).map(|call| vec![call])
            }
            "fileChange" if !self.calls.contains_key(id) => {
                builtin_tools::codex_changes(id, &item["changes"], self.workspace)
            }
            "commandExecution" | "fileChange" => None,
            _ => return None,
        };
        if let Some(calls) = calls {
            self.calls.insert(id.to_owned(), calls);
        }
        let calls = self.calls.get(id).cloned().unwrap_or_default();
        let mut unapproved = None;
        let result = done.then(|| {
            let result = result_of(item, self.refused.get(id).map(String::as_str));
            match self.running.remove(id) {
                Some(running) => {
                    let result = if result.is_error {
                        ToolResult::error(result.content.as_str())
                    } else {
                        ToolResult::ok(result.content.as_str())
                    };
                    self.noting.push(running.finish(result).boxed());
                }
                None if item["status"] == "completed" => {
                    unapproved = calls.first().map(|call| call.name.clone());
                }
                None => {}
            }
            result
        });
        let items = calls
            .into_iter()
            .map(|call| {
                let mut shown = json!({
                    "type": "mcp_tool_call",
                    "server": mcp_server::SERVER_NAME,
                    "id": call.id,
                    "tool": call.name,
                    "arguments": call.arguments,
                    "status": "in_progress",
                });
                if let Some(result) = &result {
                    shown["status"] = json!("completed");
                    shown["result"] = json!({
                        "content": [{ "type": "text", "text": result.content }],
                        "is_error": result.is_error,
                    });
                }
                shown
            })
            .collect();
        Some((items, unapproved))
    }

    /// ターンが終わりました。まだ動いているコマンドは CLI ごと止めるので、その結果の項目を返します（呼び出しに結果の無い
    /// 会話を残さない）。
    pub(super) fn end_turn(&mut self) -> Vec<Value> {
        let ids: Vec<String> = self.running.keys().cloned().collect();
        self.left_running |= !ids.is_empty();
        ids.into_iter()
            .filter_map(|id| {
                let item = json!({
                    "type": "commandExecution",
                    "id": id,
                    "status": "stopped",
                });
                self.item(&item, true)
            })
            .flat_map(|(items, _)| items)
            .collect()
    }

    /// ターンの終わりに、まだ動いているコマンドがあったか。
    pub(super) fn left_running(&self) -> bool {
        self.left_running
    }
}

/// 終わった項目の結果。
fn result_of(item: &Value, refused: Option<&str>) -> ToolResult {
    let status = item["status"].as_str().unwrap_or_default();
    if let Some(reason) = refused {
        return ToolResult::error(reason);
    }
    if status == "stopped" {
        return ToolResult::error("ターンの終了時にまだ実行中だったため、停止しました。");
    }
    if item["type"] == "fileChange" {
        return match status {
            "completed" => ToolResult::ok("更新しました。"),
            _ => ToolResult::error("編集できませんでした（パッチをファイルに適用できません）。"),
        };
    }
    let output = item["aggregatedOutput"].as_str().unwrap_or_default();
    let code = item["exitCode"].as_i64();
    let text = tools::command_output(code, output);
    if status == "completed" && code.is_none_or(|code| code == 0) {
        ToolResult::ok(text)
    } else {
        ToolResult::error(text)
    }
}

/// アプリからモデルへ届ける文（利用者の発言ではないと分かる形）。
pub(super) fn note(text: &str) -> String {
    format!("<tanacode-ex-note>\n{text}\n</tanacode-ex-note>")
}

/// 組み込みを使わせる会話の、developer の発言として足す文。
pub(super) fn instructions(system: &str) -> String {
    let server = mcp_server::SERVER_NAME;
    format!(
        "{}\n\
         You are running inside tanacode-ex through the Codex CLI.\n\
         - Use Codex's own tools for files and commands: `exec_command` to read, search and run things, and `apply_patch` to create, edit, \
         move or delete files. They are not read-only: you can write in the workspace. tanacode-ex checks each command and each patch before it runs \
         and asks the user when approval is needed, so call them as usual and go by the result.\n\
         - A call that was refused says only `rejected by user`. The reason follows in a message wrapped in <tanacode-ex-note>. \
         These messages come from the app, not from the user; so do notes about a file you just wrote.\n\
         - Commands have no terminal, so they cannot read input. A command that is still running when you end your turn is stopped: \
         start servers, watchers and long builds with `mcp__{server}__{}` when you have it.\n\
         - Plain read commands and patches inside the workspace usually run without asking. One simple command per call (such as `rg -n foo src` or \
         `sed -n '1,200p' src/main.rs`), or plain read commands joined with `|` or `&&`, is easier to approve than a long script.\n\
         - The other tanacode-ex tools named above come from the MCP server `{server}`, so their full names look like `mcp__{server}__post_message`. \
         When a message or a skill names read_workspace_file, list_workspace_files, find_workspace_files, search_workspace or run_command, use `exec_command`; \
         for write_workspace_file and edit_workspace_file, use `apply_patch`. Look at images and PDFs with `mcp__{server}__{}`.\n\
         - Do not use Codex's built-in sub-agent tools (such as `spawn_agent`, `send_message` and `followup_task`). \
         When you are given tanacode-ex tools that create, message, mention or delegate to agents \
         (such as `mcp__{server}__create_agent`, `mcp__{server}__post_message` and `mcp__{server}__delegate_task`), you may use them as their descriptions say.\n",
        builtin_tools::renamed(builtin_tools::Cli::Codex, system),
        builtin_tools::BACKGROUND_COMMAND,
        builtin_tools::VIEW_MEDIA,
    )
}
