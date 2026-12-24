//! Claude Code CLI の側に登録してある MCP サーバーを、tanacode-ex の確認を通して使うための決まり
//! （`Connection::cli_mcp`。接続の設定で入れたときだけ）。
//!
//! 利用者が `claude mcp add` で足したサーバーや、claude.ai でつないだコネクタ（Slack など）は、CLI が自分でつなぎ、
//! ログインも CLI が持ちます。tanacode-ex はそのログインに触れません。ツールも CLI が動かすので、**動かす前に必ず**
//! tanacode-ex の確認（Permission Engine）を通すよう、CLI の公開の仕組みを 2 つ重ねます。
//!
//! 1. PreToolUse のフック（HTTP）。tanacode-ex のもの以外の MCP のツールはすべてここへ来て、答えるまで CLI は動かさない。
//!    答えを返せなければ（アプリが落ちた・断られた・送れない）、`onFailure: "block"` でツールが止まる。
//! 2. `permissions.ask` の `mcp__*` と `--permission-prompt-tool`。利用者の設定がフックを丸ごと切っていても
//!    （`disableAllHooks`）、許可の決まりや `bypassPermissions` で通していても、CLI はここで許可を聞く。
//!
//! 作業フォルダの `.mcp.json` のサーバーは、CLI には起こさせません（`disabledMcpjsonServers`）。`-p` の CLI は、取ってきた
//! リポジトリに書いてあるコマンドを聞かずに起こすためで、こちらは tanacode-ex の MCP（起動の前に確認する）が使います。
//!
//! 2026-12-24 に Claude Code 2.1.357 で確かめました（`docs/architecture.md` の「Claude Code CLI の Provider」）。

use super::mcp_server::SERVER_NAME;
use crate::runtime::ToolCall;
use serde_json::{Value, json};
use std::{collections::BTreeSet, collections::HashMap, path::Path, sync::Mutex};

/// 許可を聞くツールの名前（`--permission-prompt-tool`）。CLI だけが使い、モデルには見せない（CLI が一覧から外す）。
pub(super) const PROMPT_TOOL: &str = "approve_cli_mcp_tool";
/// 許していないツールを聞かれたときに返す文。
pub(super) const NOT_OFFERED: &str = "This tool is not offered in tanacode-ex.";
/// 人の答えを待つ間、CLI がフックを打ち切らないようにする時間（秒）。
const HOOK_TIMEOUT_SECS: u64 = super::claude_code::TOOL_TIMEOUT_MS / 1000;

/// CLI の側の MCP サーバーのツール（CLI がモデルに見せる名前 `mcp__<サーバー>__<ツール>` を分けた物）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CliMcpCall {
    pub server: String,
    pub tool: String,
}

impl CliMcpCall {
    fn of(name: &str) -> Option<Self> {
        let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
        (!server.is_empty() && !tool.is_empty()).then(|| Self {
            server: server.to_owned(),
            tool: tool.to_owned(),
        })
    }

    /// 確認のカードと、許した操作の控えに使うサーバーの名前。tanacode-ex の MCP に同じ名前のサーバーがあっても、
    /// 許した操作を取り違えないように分ける。
    pub(crate) fn server_label(&self) -> String {
        format!("Claude Code {}", self.server)
    }
}

/// tanacode-ex が渡したツール以外の、MCP のツールの名前か（CLI の側のサーバーの物）。
pub(super) fn is_cli_tool(name: &str) -> bool {
    CliMcpCall::of(name).is_some_and(|call| call.server != SERVER_NAME)
}

/// CLI が確認を求めてきた、ツールの呼び出し。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Call {
    /// 呼び出しの ID（モデルが付けた物。フックと許可を聞くツールで同じ）。
    id: String,
    name: String,
    input: Value,
    pub target: CliMcpCall,
}

/// CLI が聞いてきた中身。
#[derive(Debug, PartialEq)]
pub(super) enum Asked {
    /// tanacode-ex が渡したツール（確認は、呼び出しを受けたときに Runtime がする）。
    Ours,
    /// CLI の側の MCP サーバーのツール。
    Call(Call),
    /// どちらでもない（MCP でない・ID が無い）。通さない。
    Unknown,
}

impl Call {
    fn of(name: &Value, input: &Value, id: &Value) -> Asked {
        let Some(target) = name.as_str().and_then(CliMcpCall::of) else {
            return Asked::Unknown;
        };
        if target.server == SERVER_NAME {
            return Asked::Ours;
        }
        match (name.as_str(), id.as_str().filter(|id| !id.is_empty())) {
            (Some(name), Some(id)) => Asked::Call(Self {
                id: id.to_owned(),
                name: name.to_owned(),
                input: input.clone(),
                target,
            }),
            _ => Asked::Unknown,
        }
    }

    /// PreToolUse のフックの入力から。
    pub(super) fn of_hook(event: &Value) -> Asked {
        Self::of(
            &event["tool_name"],
            &event["tool_input"],
            &event["tool_use_id"],
        )
    }

    /// 許可を聞くツールの引数から。
    pub(super) fn of_prompt(arguments: &Value) -> Asked {
        Self::of(
            &arguments["tool_name"],
            &arguments["input"],
            &arguments["tool_use_id"],
        )
    }

    /// Runtime に確認を頼む形（実行はしない。`ToolRequest::approve`）。
    pub(super) fn tool_call(&self) -> ToolCall {
        ToolCall {
            id: self.id.clone(),
            name: self.name.clone(),
            arguments: self.input.clone(),
            metadata: None,
        }
    }
}

/// 呼び出しごとの答えの控え。同じ呼び出しをフックと許可を聞くツールの両方で聞かれるので、2 回は確認しない。
#[derive(Default)]
pub(super) struct Approvals(Mutex<Kept>);

/// 呼び出しの ID から、聞かれた中身と答え。
type Kept = HashMap<String, (Call, Result<(), String>)>;

/// 控えておく答えの数。超えたら、使い終わった物から選ばずに消す（消えても、もう一度聞くだけ）。
const MAX_KEPT: usize = 1000;

impl Approvals {
    fn kept(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 同じ呼び出しに、もう出ている答え。ID が同じでも、ツールか中身が違えば使わない（ほかのフックが引数を
    /// 書き換えたときなど。書き換えたあとの中身で聞き直す）。
    pub(super) fn answer(&self, call: &Call) -> Option<Result<(), String>> {
        let kept = self.kept();
        let (asked, answer) = kept.get(&call.id)?;
        (asked == call).then(|| answer.clone())
    }

    pub(super) fn keep(&self, call: Call, answer: Result<(), String>) {
        let mut kept = self.kept();
        if kept.len() >= MAX_KEPT {
            kept.clear();
        }
        kept.insert(call.id.clone(), (call, answer));
    }

    /// この ID の呼び出しを通したか。
    pub(super) fn allowed(&self, id: &str) -> bool {
        self.kept()
            .get(id)
            .is_some_and(|(_, answer)| answer.is_ok())
    }
}

/// PreToolUse のフックの答え。
pub(super) fn hook_answer(answer: &Result<(), String>) -> Value {
    let mut output = json!({ "hookEventName": "PreToolUse" });
    match answer {
        Ok(()) => output["permissionDecision"] = json!("allow"),
        Err(reason) => {
            output["permissionDecision"] = json!("deny");
            output["permissionDecisionReason"] = json!(reason);
        }
    }
    json!({ "hookSpecificOutput": output })
}

/// [`hook_answer`] の形の文か（CLI がフックの結果として知らせてくる物を見分ける）。
pub(super) fn is_hook_answer(output: &str) -> bool {
    let Ok(Value::Object(answer)) = serde_json::from_str::<Value>(output) else {
        return false;
    };
    let known = [
        "hookEventName",
        "permissionDecision",
        "permissionDecisionReason",
    ];
    answer.len() == 1
        && answer
            .get("hookSpecificOutput")
            .and_then(Value::as_object)
            .is_some_and(|output| output.keys().all(|key| known.contains(&key.as_str())))
}

/// 許可を聞くツールの答え（CLI は、結果の文を JSON として読む）。
pub(super) fn prompt_answer(answer: &Result<(), String>, input: Value) -> String {
    match answer {
        Ok(()) => json!({ "behavior": "allow", "updatedInput": input }),
        Err(reason) => json!({ "behavior": "deny", "message": reason }),
    }
    .to_string()
}

/// 許可を聞くツールの定義。
pub(super) fn prompt_tool() -> Value {
    json!({
        "name": PROMPT_TOOL,
        "description": "Used by the Claude Code CLI to ask tanacode-ex for permission. Do not call this tool.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "tool_name": { "type": "string" },
                "input": { "type": "object" },
                "tool_use_id": { "type": "string" },
            },
            "required": ["tool_name", "input"],
        },
    })
}

/// CLI に渡す設定（`--settings`）に、確認の決まりを足します。`servers` は起こさせない `.mcp.json` のサーバーの名前。
/// 利用者の設定の同じ欄は、CLI が両方を合わせて使う（許可を聞く決まりも、起こさない名前も、利用者の設定では消せない）。
/// `disableAllHooks` は書かない（利用者が切ったフックを、こちらから入れ直さない。そのときは 2 の道だけで止まる）。
pub(super) fn add_settings(
    settings: &mut Value,
    hook_url: &str,
    token: &str,
    servers: &BTreeSet<String>,
) {
    settings["permissions"] = json!({ "ask": ["mcp__*"] });
    settings["disabledMcpjsonServers"] = json!(servers);
    settings["hooks"] = json!({
        "PreToolUse": [{
            "matcher": format!("^mcp__(?!{SERVER_NAME}__)"),
            "hooks": [{
                "type": "http",
                "url": hook_url,
                "timeout": HOOK_TIMEOUT_SECS,
                "onFailure": "block",
                "headers": { "Authorization": format!("Bearer {token}") },
            }],
        }],
    });
}

/// 作業フォルダと、その上のフォルダの `.mcp.json` に書いてあるサーバーの名前（CLI は上のフォルダの物も読む）。
/// 読めないファイルは飛ばす（CLI も使えない）。
pub(super) fn project_servers(workspace: &Path) -> BTreeSet<String> {
    // リンクをたどった先の上のフォルダも見る（CLI がどちらの形で上へたどるかによらず、取りこぼさない）。
    let real = std::fs::canonicalize(workspace).ok();
    std::iter::once(workspace)
        .chain(real.as_deref())
        .flat_map(Path::ancestors)
        .filter_map(|dir| std::fs::read(dir.join(".mcp.json")).ok())
        .filter_map(|bytes| {
            let text = String::from_utf8(bytes).ok()?;
            serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()
        })
        .flat_map(|config| {
            let servers = config["mcpServers"].as_object().cloned();
            servers
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(name: &str, id: &str) -> Asked {
        Call::of_hook(&json!({
            "hook_event_name": "PreToolUse", "tool_name": name, "tool_input": { "text": "hi" },
            "tool_use_id": id, "mcp_server": { "name": "slack", "source": "user" },
        }))
    }

    #[test]
    fn 自分のツールと_cli_の側のツールと_それ以外を分ける() {
        assert_eq!(hook("mcp__tanacode__run_command", "t1"), Asked::Ours);
        assert_eq!(hook("Bash", "t1"), Asked::Unknown);
        assert_eq!(hook("mcp__slack", "t1"), Asked::Unknown);
        // ID の無い呼び出しは、答えと結び付けられないので通さない。
        assert_eq!(hook("mcp__slack__post", ""), Asked::Unknown);
        let Asked::Call(call) = hook("mcp__claude_ai_Slack__slack_send", "t1") else {
            panic!("CLI の側のツールとして読めない");
        };
        assert_eq!(call.target.server, "claude_ai_Slack");
        assert_eq!(call.target.tool, "slack_send");
        assert_eq!(call.target.server_label(), "Claude Code claude_ai_Slack");
        assert!(is_cli_tool("mcp__slack__post"));
        assert!(!is_cli_tool("mcp__tanacode__run_command"));
        assert!(!is_cli_tool("ToolSearch"));
        // `tanacode` で始まる別のサーバーは、CLI の側の物。
        assert!(is_cli_tool("mcp__tanacode2__post"));
    }

    #[test]
    fn 答えは同じ呼び出しにだけ使い回す() {
        let approvals = Approvals::default();
        let call = |id: &str, text: &str| match Call::of_prompt(&json!({
            "tool_name": "mcp__slack__post", "input": { "text": text }, "tool_use_id": id,
        })) {
            Asked::Call(call) => call,
            other => panic!("{other:?}"),
        };
        assert_eq!(approvals.answer(&call("t1", "hi")), None);
        assert!(!approvals.allowed("t1"));
        approvals.keep(call("t1", "hi"), Ok(()));
        assert_eq!(approvals.answer(&call("t1", "hi")), Some(Ok(())));
        assert!(approvals.allowed("t1"));
        // 中身が変わっていたら、聞き直す。
        assert_eq!(approvals.answer(&call("t1", "bye")), None);
        assert_eq!(approvals.answer(&call("t2", "hi")), None);
        approvals.keep(call("t2", "hi"), Err("だめ".to_owned()));
        assert!(!approvals.allowed("t2"));
    }

    #[test]
    fn 作業フォルダと上のフォルダの_mcp_json_の名前を集める() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("a/b");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"top":{"command":"x"}}}"#,
        )
        .unwrap();
        std::fs::write(
            workspace.join(".mcp.json"),
            "\u{feff}{\"mcpServers\":{\"repo\":{\"command\":\"x\"},\"other\":{\"url\":\"y\"}}}",
        )
        .unwrap();
        std::fs::write(dir.path().join("a/.mcp.json"), "{").unwrap();
        let names = project_servers(&workspace);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["other", "repo", "top"]
        );
    }
}
