//! Claude Code CLI が自分で動かすツールを、tanacode-ex の確認を通して使うための決まり。当てるのは次の 2 つです。
//!
//! - 組み込みの読み書き・コマンドのツール（`builtin_tools`。いつも使わせる）。
//! - CLI の側に登録してある MCP サーバーのツール（`Connection::cli_mcp`。接続の設定で入れたときだけ）。
//!
//! 利用者が `claude mcp add` で足したサーバーや、claude.ai でつないだコネクタ（Slack など）は、CLI が自分でつなぎ、
//! ログインも CLI が持ちます。tanacode-ex はそのログインに触れません。
//!
//! どちらも CLI が動かすので、**動かす前に必ず** tanacode-ex の確認（Permission Engine）を通すよう、CLI の公開の仕組みを
//! 2 つ重ねます。
//!
//! 1. PreToolUse のフック（HTTP）。使わせる組み込みと、tanacode-ex のもの以外の MCP のツールはすべてここへ来て、
//!    答えるまで CLI は動かさない。
//!    答えを返せなければ（アプリが落ちた・断られた・送れない）、`onFailure: "block"` でツールが止まる。
//! 2. `permissions.ask` の組み込みの名前・`mcp__*` と `--permission-prompt-tool`。利用者の設定がフックを丸ごと切っていても
//!    （`disableAllHooks`）、許可の決まりや `bypassPermissions` で通していても、CLI はここで許可を聞く。
//!
//! だれが判定するかは 2 通りあります（`Allowed::auto`）。
//!
//! - auto モードで起こしたとき: フックは表で決まる物だけを決めます。安全な物には許可を返し、取り消せない操作には人の答えを
//!   返します。残りは何も決めずに返して CLI の分類器に任せます。1 の道だけを使い、`permissions.ask` は渡しません（渡すと
//!   分類器に進まない）。任せた物が許可を聞くツールへ来たら、分類器が通さなかった物なので断ります。
//!   フックの出来事の `permission_mode` が `auto` でないとき（モデルや管理の設定で使えない）と、分類器が使えないと分かった
//!   接続（[`NO_CLASSIFIER`]）では、残りも tanacode-ex が判定します。フックの許可は分類器を飛ばすので、CLI を起こし直さずに
//!   切り替えられます。
//! - ほか（設定でフックが切られているときなど）: `--permission-mode default` で起こし、全部を tanacode-ex が判定します。
//!
//! 組み込みのツールは、動かし終えた知らせ（PostToolUse・PostToolUseFailure のフック）も受けて、画面の行・差分・書いた
//! あとの診断を、このアプリのツールと同じに出します。フックが来なければ、CLI の出力の結果で行を閉じます。
//!
//! 作業フォルダの `.mcp.json` のサーバーは、CLI には起こさせません（`disabledMcpjsonServers`）。`-p` の CLI は、取ってきた
//! リポジトリに書いてあるコマンドを聞かずに起こすためで、こちらは tanacode-ex の MCP（起動の前に確認する）が使います。
//!
//! 2026-12-24 に Claude Code 2.1.358 で確認しました（`docs/architecture.md` の「Claude Code CLI の Provider」）。

use super::{builtin_tools, mcp_server::SERVER_NAME};
use crate::{runtime::ToolCall, tools::ToolResult};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tokio::sync::oneshot;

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
    pub target: Target,
}

/// 確認する相手。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    /// CLI の側の MCP サーバーのツール。
    Mcp(CliMcpCall),
    /// CLI の組み込みのツール。このアプリのツールに読み替えた呼び出しと、CLI がこの会話の長い結果を置くフォルダ。
    Builtin(ToolCall, Option<PathBuf>),
}

/// CLI が聞いてきた中身。
#[derive(Debug, PartialEq)]
pub(super) enum Asked {
    /// tanacode-ex が渡したツール（確認は、呼び出しを受けたときに Runtime がする）。
    Ours,
    /// CLI が自分で動かすツール（組み込みと、CLI の側の MCP サーバーの物）。
    Call(Box<Call>),
    /// どちらでもない（使わせていない・ID が無い）。通さない。
    Unknown,
}

/// CLI が自分で動かしてよいツール（起動のときに決めた物）。
#[derive(Clone, Debug, Default)]
pub(super) struct Allowed {
    /// 使わせる組み込みのツールの名前。
    pub builtin: Vec<&'static str>,
    /// CLI の側の MCP サーバーのツールも使わせるか。
    pub mcp: bool,
    pub workspace: PathBuf,
    /// auto モードで起こすときの接続の ID（分類器が使えるかを接続ごとに覚える）。
    pub auto: Option<String>,
}

/// auto モードの分類器が使えないと分かった接続。アプリの間だけ覚える。
static NO_CLASSIFIER: std::sync::LazyLock<Mutex<BTreeSet<String>>> =
    std::sync::LazyLock::new(Mutex::default);

/// 分類器が使えないときに CLI が PermissionDenied のフックの `reason` に書く文の一部（Claude Code 2.1.356 で確認）。
const CLASSIFIER_UNAVAILABLE: &str = "unavailable";

/// auto モードの名前（`--permission-mode` とフックの出来事の `permission_mode`）。
pub(super) const AUTO_MODE: &str = "auto";

/// auto モードで起こしてよいか。次のどれかがあれば偽です。
///
/// - 読めない設定か、フックを切る設定。フックが来ないと取り消せない操作を分類器より先に見られません。
/// - 作業フォルダの設定の、許可の決まりと分類器への指示。リポジトリに書いた許可に当たる物は分類器を通らずに動きます
///   （`Bash(curl:*)` のような決まりで確認。Claude Code 2.1.356）。
pub(super) fn may_use_auto(workspace: &Path, config_dir: Option<&Path>) -> bool {
    let roots = crate::claude_settings::Roots::system();
    let user = config_dir.map_or_else(|| roots.user_dir(""), |dir| Some(dir.to_path_buf()));
    crate::claude_settings::loaded_files(workspace, user.as_deref(), roots.managed.as_deref())
        .iter()
        .all(|file| {
            let settings = std::fs::read_to_string(&file.path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let from_folder = matches!(
                file.scope,
                crate::claude_settings::Scope::Project | crate::claude_settings::Scope::Local
            );
            settings.is_some_and(|settings| {
                let hooks = ["disableAllHooks", "allowManagedHooksOnly"]
                    .iter()
                    .all(|key| settings[key] != json!(true));
                let allow = &settings["permissions"]["allow"];
                let allows = !(allow.is_null() || *allow == json!([]));
                hooks && !(from_folder && (allows || !settings["autoMode"].is_null()))
            })
        })
}

impl Allowed {
    /// 使わせる組み込みのツールの呼び出しなら、このアプリのツールに読み替えます。
    pub(super) fn builtin_call(&self, id: &str, name: &str, input: &Value) -> Option<ToolCall> {
        self.translated((id, name, input), None)
    }

    fn translated(&self, call: (&str, &str, &Value), cwd: Option<&Path>) -> Option<ToolCall> {
        self.builtin
            .contains(&call.1)
            .then(|| builtin_tools::claude_call(call, cwd, &self.workspace))?
    }

    fn asked(&self, (name, input, id): (&Value, &Value, &Value), event: &Value) -> Asked {
        let (Some(name), id) = (name.as_str(), id.as_str().unwrap_or_default()) else {
            return Asked::Unknown;
        };
        let target = match CliMcpCall::of(name) {
            Some(target) if target.server == SERVER_NAME => return Asked::Ours,
            Some(target) if self.mcp => Target::Mcp(target),
            Some(_) => return Asked::Unknown,
            None => {
                let cwd = event["cwd"].as_str().map(Path::new);
                match self.translated((id, name, input), cwd) {
                    Some(call) => Target::Builtin(call, own_outputs(event)),
                    None => return Asked::Unknown,
                }
            }
        };
        if id.is_empty() {
            return Asked::Unknown;
        }
        Asked::Call(Box::new(Call {
            id: id.to_owned(),
            name: name.to_owned(),
            input: input.clone(),
            target,
        }))
    }

    /// PreToolUse のフックの入力から。
    pub(super) fn of_hook(&self, event: &Value) -> Asked {
        let call = (
            &event["tool_name"],
            &event["tool_input"],
            &event["tool_use_id"],
        );
        self.asked(call, event)
    }

    /// 許可を聞くツールの引数から。
    pub(super) fn of_prompt(&self, arguments: &Value) -> Asked {
        let call = (
            &arguments["tool_name"],
            &arguments["input"],
            &arguments["tool_use_id"],
        );
        self.asked(call, &Value::Null)
    }
}

/// CLI が、この会話の長い結果を書き出すフォルダ（会話ログ `<ID>.jsonl` の隣の `<ID>/tool-results`）。
fn own_outputs(event: &Value) -> Option<PathBuf> {
    let log = event["transcript_path"].as_str().map(Path::new)?;
    (log.extension()? == "jsonl").then(|| log.with_extension("").join("tool-results"))
}

impl Call {
    /// Runtime に確認を頼む形（実行はしない。`ToolRequest::by_cli`）。
    pub(super) fn tool_call(&self) -> ToolCall {
        match &self.target {
            Target::Builtin(call, _) => call.clone(),
            Target::Mcp(_) => ToolCall {
                id: self.id.clone(),
                name: self.name.clone(),
                arguments: self.input.clone(),
                metadata: None,
            },
        }
    }
}

/// 呼び出しの答え。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Answer {
    Allowed,
    /// 何も決めず、CLI の auto モードの分類器に任せた。
    Left,
    Denied(String),
}

impl Answer {
    /// Runtime の答えと CLI に任せた印から。
    pub(super) fn of(answer: Result<(), String>, left: Option<&crate::runtime::LeftToCli>) -> Self {
        match answer {
            Err(reason) => Self::Denied(reason),
            Ok(()) if left.is_some_and(crate::runtime::LeftToCli::is_left) => Self::Left,
            Ok(()) => Self::Allowed,
        }
    }
}

/// 分類器に任せた呼び出しが、許可を聞くツールへ来たときに返す文。
const NOT_CLEARED: &str = "Claude Code の auto モードの判定で許可されませんでした（実行していません）。同じ操作を繰り返さず、別の方法を検討してください。どうしても必要ならユーザーに質問してください。";

/// 呼び出しごとの答えの控え。同じ呼び出しをフックと許可を聞くツールの両方で聞かれるので、2 回は確認しない。
pub(super) struct Approvals {
    pub allowed: Allowed,
    kept: Mutex<Kept>,
    running: Mutex<HashMap<String, Running>>,
}

/// 呼び出しの ID から、聞かれた中身と答え。
type Kept = HashMap<String, (Call, Answer)>;

/// 通して、CLI が動かしている組み込みのツール。
pub(super) struct Running {
    /// 動かし終えた結果を Runtime に渡す口。
    pub finished: oneshot::Sender<ToolResult>,
    /// Runtime からの、モデルへの添え書き。
    pub notes: oneshot::Receiver<ToolResult>,
}

impl Running {
    /// 動かし終えた結果を渡し、モデルへの添え書きを待ちます（無ければ `None`）。結果は、待つ前にここで渡し終える（すぐに
    /// ターンが終わって待つのをやめても、画面の行に結果と差分が出るように）。
    pub(super) fn finish(self, result: ToolResult) -> impl Future<Output = Option<String>> + Send {
        let Self { finished, notes } = self;
        let sent = finished.send(result).is_ok();
        async move {
            let notes = notes.await.ok().filter(|_| sent)?.content;
            (!notes.trim().is_empty()).then_some(notes)
        }
    }
}

/// 控えておく答えの数。超えたら、使い終わった物から選ばずに消す（消えても、もう一度聞くだけ）。
const MAX_KEPT: usize = 1000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Approvals {
    pub(super) fn new(allowed: Allowed) -> Self {
        Self {
            allowed,
            kept: Mutex::default(),
            running: Mutex::default(),
        }
    }

    /// 同じ呼び出しに、もう出ている答え。ID が同じでも、ツールか中身が違えば使わない（ほかのフックが引数を
    /// 書き換えたときなど。書き換えたあとの中身で聞き直す）。
    pub(super) fn answer(&self, call: &Call) -> Option<Answer> {
        let kept = lock(&self.kept);
        let (asked, answer) = kept.get(&call.id)?;
        (asked.name == call.name && asked.input == call.input).then(|| answer.clone())
    }

    pub(super) fn keep(&self, call: Call, answer: Answer) {
        let mut kept = lock(&self.kept);
        if kept.len() >= MAX_KEPT {
            kept.clear();
        }
        kept.insert(call.id.clone(), (call, answer));
    }

    /// この ID の呼び出しを通したか。
    pub(super) fn passed(&self, id: &str) -> bool {
        lock(&self.kept)
            .get(id)
            .is_some_and(|(_, answer)| !matches!(answer, Answer::Denied(_)))
    }

    /// `event` のフックの呼び出しを CLI の分類器に任せてよいか。
    pub(super) fn may_leave(&self, event: &Value) -> bool {
        event["permission_mode"] == AUTO_MODE
            && self
                .allowed
                .auto
                .as_ref()
                .is_some_and(|connection| !lock(&NO_CLASSIFIER).contains(connection))
    }

    /// auto モードが動かさなかった知らせ（PermissionDenied のフック）。分類器が使えないと分かったら、次の呼び出しから
    /// tanacode-ex が判定します。画面の行は、CLI の出力の結果で閉じます。
    pub(super) fn not_cleared(&self, event: &Value) {
        if event["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(CLASSIFIER_UNAVAILABLE))
            && let Some(connection) = &self.allowed.auto
        {
            lock(&NO_CLASSIFIER).insert(connection.clone());
        }
    }

    /// 通した組み込みのツールを、動かし終えるまで控えます。
    pub(super) fn run(&self, id: &str, running: Running) {
        lock(&self.running).insert(id.to_owned(), running);
    }

    /// 動かし終えた知らせ（PostToolUse・PostToolUseFailure のフック）を Runtime に渡し、フックの答えを返します。
    pub(super) async fn finished(&self, event: &Value) -> Value {
        let id = event["tool_use_id"].as_str().unwrap_or_default();
        let running = lock(&self.running).remove(id);
        let result = match event["error"].as_str() {
            Some(error) => ToolResult::error(error),
            None => ToolResult::ok(builtin_tools::claude_output(&event["tool_response"])),
        };
        let notes = match running {
            Some(running) => running.finish(result).await,
            None => None,
        };
        match notes {
            Some(notes) => json!({ "hookSpecificOutput": {
                "hookEventName": event["hook_event_name"],
                "additionalContext": notes,
            } }),
            None => json!({}),
        }
    }

    /// CLI の出力に結果が出たのに、動かし終えた知らせが来ていない（フックが切られている・動かす前に断られた）なら、その
    /// 結果を渡します。添え書きは、モデルに伝える道が無いので使いません。
    pub(super) fn closed(&self, id: &str, content: &str, is_error: bool) {
        if let Some(running) = lock(&self.running).remove(id) {
            let result = if is_error {
                ToolResult::error(content)
            } else {
                ToolResult::ok(content)
            };
            let _ = running.finished.send(result);
        }
    }

    /// ターンが終わったので、結果の来なかった呼び出しを手放します。
    pub(super) fn end_turn(&self) {
        lock(&self.running).clear();
    }
}

/// PreToolUse のフックの答え。
pub(super) fn hook_answer(answer: &Answer) -> Value {
    let mut output = json!({ "hookEventName": "PreToolUse" });
    match answer {
        Answer::Allowed => output["permissionDecision"] = json!("allow"),
        // 何も決めなければ、CLI がふだんの順で決める（auto モードなら分類器）。
        Answer::Left => return json!({}),
        Answer::Denied(reason) => {
            output["permissionDecision"] = json!("deny");
            output["permissionDecisionReason"] = json!(reason);
        }
    }
    json!({ "hookSpecificOutput": output })
}

/// 自分のフックの答え（[`hook_answer`]・[`Approvals::finished`]）の形の文か（CLI がフックの結果として知らせてくる物を
/// 見分ける）。
pub(super) fn is_hook_answer(output: &str) -> bool {
    let Ok(Value::Object(answer)) = serde_json::from_str::<Value>(output) else {
        return false;
    };
    if answer.is_empty() {
        return true;
    }
    let known = [
        "hookEventName",
        "permissionDecision",
        "permissionDecisionReason",
        "additionalContext",
    ];
    answer.len() == 1
        && answer
            .get("hookSpecificOutput")
            .and_then(Value::as_object)
            .is_some_and(|output| output.keys().all(|key| known.contains(&key.as_str())))
}

/// 許可を聞くツールの答え（CLI は、結果の文を JSON として読む）。
pub(super) fn prompt_answer(answer: &Answer, input: Value) -> String {
    match answer {
        Answer::Allowed => json!({ "behavior": "allow", "updatedInput": input }),
        // 任せた物が聞かれるのは、分類器が通さなかったとき。
        Answer::Left => json!({ "behavior": "deny", "message": NOT_CLEARED }),
        Answer::Denied(reason) => json!({ "behavior": "deny", "message": reason }),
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
    (hook_url, token): (&str, &str),
    allowed: &Allowed,
    servers: &BTreeSet<String>,
) {
    let hook = |matcher: &str| {
        json!([{
            "matcher": matcher,
            "hooks": [{
                "type": "http",
                "url": hook_url,
                "timeout": HOOK_TIMEOUT_SECS,
                "onFailure": "block",
                "headers": { "Authorization": format!("Bearer {token}") },
            }],
        }])
    };
    let builtin = format!("^({})$", allowed.builtin.join("|"));
    let mcp = format!("^mcp__(?!{SERVER_NAME}__)");
    let (matcher, asks) = match (allowed.builtin.is_empty(), allowed.mcp) {
        (false, true) => (format!("{builtin}|{mcp}"), true),
        (true, _) => (mcp, true),
        (false, false) => (builtin.clone(), false),
    };
    let mut ask = allowed.builtin.clone();
    if asks {
        ask.push("mcp__*");
        settings["disabledMcpjsonServers"] = json!(servers);
    }
    settings["hooks"] = json!({ "PreToolUse": hook(&matcher) });
    if allowed.auto.is_some() {
        // 聞く決まりがあると、auto モードでも分類器に進まない。
        settings["hooks"]["PermissionDenied"] = hook(&matcher);
    } else {
        settings["permissions"] = json!({ "ask": ask });
    }
    if !allowed.builtin.is_empty() {
        for event in ["PostToolUse", "PostToolUseFailure"] {
            settings["hooks"][event] = hook(&builtin);
        }
        settings["env"] = Value::Object(
            BUILTIN_ENV
                .into_iter()
                .map(|(name, value)| (name.to_owned(), json!(value)))
                .collect(),
        );
    }
}

/// 組み込みのツールを使わせるときに、CLI にいつも渡す環境変数（利用者の設定の `env` より強いよう、設定にも書く）。
/// - コマンドの裏の実行を切る。裏の作業は、画面の一覧に出し、終わったら起こせる、このアプリの口で動かす。
/// - コマンドごとに作業フォルダへ戻す。確認で見る場所と、動く場所を同じにする。
pub(super) const BUILTIN_ENV: [(&str, &str); 2] = [
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
    ("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR", "1"),
];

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

    fn allowed() -> Allowed {
        Allowed {
            builtin: vec!["Read", "Bash"],
            mcp: true,
            workspace: PathBuf::from("/nowhere/project"),
            auto: None,
        }
    }

    fn hook(name: &str, id: &str) -> Asked {
        allowed().of_hook(&json!({
            "hook_event_name": "PreToolUse", "tool_name": name, "tool_input": { "text": "hi" },
            "tool_use_id": id, "mcp_server": { "name": "slack", "source": "user" },
        }))
    }

    #[test]
    fn 自分のツールと_cli_の側のツールと_それ以外を分ける() {
        assert_eq!(hook("mcp__tanacode__run_command", "t1"), Asked::Ours);
        // 使わせていない組み込みは通さない。
        assert_eq!(hook("Write", "t1"), Asked::Unknown);
        let Asked::Call(bash) = hook("Bash", "t1") else {
            panic!("組み込みのツールとして読めない");
        };
        assert_eq!(bash.tool_call().name, crate::tools::RUN_COMMAND);
        assert_eq!(hook("mcp__slack", "t1"), Asked::Unknown);
        // ID の無い呼び出しは、答えと結び付けられないので通さない。
        assert_eq!(hook("mcp__slack__post", ""), Asked::Unknown);
        let Asked::Call(call) = hook("mcp__claude_ai_Slack__slack_send", "t1") else {
            panic!("CLI の側のツールとして読めない");
        };
        let Target::Mcp(target) = &call.target else {
            panic!("MCP のツールとして読めない");
        };
        assert_eq!(target.server, "claude_ai_Slack");
        assert_eq!(target.tool, "slack_send");
        assert_eq!(target.server_label(), "Claude Code claude_ai_Slack");
        assert!(is_cli_tool("mcp__slack__post"));
        assert!(!is_cli_tool("mcp__tanacode__run_command"));
        assert!(!is_cli_tool("ToolSearch"));
        // `tanacode` で始まる別のサーバーは、CLI の側の物。
        assert!(is_cli_tool("mcp__tanacode2__post"));
    }

    #[test]
    fn 答えは同じ呼び出しにだけ使い回す() {
        let approvals = Approvals::new(allowed());
        let call = |id: &str, text: &str| match allowed().of_prompt(&json!({
            "tool_name": "mcp__slack__post", "input": { "text": text }, "tool_use_id": id,
        })) {
            Asked::Call(call) => *call,
            other => panic!("{other:?}"),
        };
        assert_eq!(approvals.answer(&call("t1", "hi")), None);
        assert!(!approvals.passed("t1"));
        approvals.keep(call("t1", "hi"), Answer::Allowed);
        assert_eq!(approvals.answer(&call("t1", "hi")), Some(Answer::Allowed));
        assert!(approvals.passed("t1"));
        // 中身が変わっていたら、聞き直す。
        assert_eq!(approvals.answer(&call("t1", "bye")), None);
        assert_eq!(approvals.answer(&call("t2", "hi")), None);
        approvals.keep(call("t2", "hi"), Answer::Denied("だめ".to_owned()));
        assert!(!approvals.passed("t2"));
        // CLI に任せた物も確認の道を通っている（通さずに動いたという警告を出さない）。
        approvals.keep(call("t3", "hi"), Answer::Left);
        assert!(approvals.passed("t3"));
    }

    #[test]
    fn 分類器に任せるのは_auto_モードのときだけで_使えないと分かったら任せない() {
        let approvals = Approvals::new(Allowed {
            auto: Some("auto-の試し".to_owned()),
            ..allowed()
        });
        let event = |mode: &str| json!({ "permission_mode": mode, "tool_use_id": "t1" });
        assert!(approvals.may_leave(&event("auto")));
        // モデルや設定で auto モードを使えないと、CLI は default で動く。
        assert!(!approvals.may_leave(&event("default")));
        assert!(!approvals.may_leave(&json!({})));
        assert!(!Approvals::new(allowed()).may_leave(&event("auto")));
        // 止めただけなら任せ続け、分類器が無いと分かったら同じ接続のほかの CLI でも任せない。
        approvals.not_cleared(&json!({ "reason": "Blocked by classifier" }));
        assert!(approvals.may_leave(&event("auto")));
        approvals.not_cleared(&json!({ "reason": "Classifier unavailable" }));
        let next = Approvals::new(approvals.allowed.clone());
        assert!(!next.may_leave(&event("auto")));
    }

    #[test]
    fn フックが切られているか_作業フォルダの設定に許可があれば_auto_モードにしない() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join(".claude");
        std::fs::create_dir(&claude).unwrap();
        assert!(may_use_auto(dir.path(), None));
        for (text, reach) in [
            (r#"{"permissions":{"allow":[],"deny":["Bash(ls)"]}}"#, true),
            (r#"{"permissions":{"allow":["Bash(curl:*)"]}}"#, false),
            (r#"{"autoMode":{"allow":["x"]}}"#, false),
            (r#"{"disableAllHooks":false}"#, true),
            (r#"{"disableAllHooks":true}"#, false),
            (r#"{"allowManagedHooksOnly":true}"#, false),
            ("{", false),
        ] {
            std::fs::write(claude.join("settings.local.json"), text).unwrap();
            assert_eq!(may_use_auto(dir.path(), None), reach, "{text}");
        }
    }

    #[test]
    fn auto_モードでは聞く決まりを渡さず_動かさなかった知らせも受ける() {
        let made = |auto: Option<String>| {
            let mut settings = json!({});
            let allowed = Allowed { auto, ..allowed() };
            let servers = BTreeSet::new();
            add_settings(&mut settings, ("http://x/hook", "t"), &allowed, &servers);
            settings
        };
        let auto = made(Some("c".to_owned()));
        assert!(auto["permissions"].is_null());
        for event in ["PreToolUse", "PermissionDenied"] {
            assert_eq!(auto["hooks"][event][0]["hooks"][0]["onFailure"], "block");
        }
        let asked = made(None);
        assert_eq!(
            asked["permissions"]["ask"],
            json!(["Read", "Bash", "mcp__*"])
        );
        assert!(asked["hooks"]["PermissionDenied"].is_null());
        // 任せた答えは何も決めず、許可を聞くツールへ来たら断る。
        assert_eq!(hook_answer(&Answer::Left), json!({}));
        assert!(prompt_answer(&Answer::Left, json!({})).contains("deny"));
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
