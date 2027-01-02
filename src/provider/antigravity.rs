//! Antigravity CLI（`agy`）のアダプター。Google Antigravity のアカウントでモデルを動かすためのものです。
//!
//! ユーザーが自分でインストールしてログインした `agy` を、そのまま起動します。
//! tanacode-ex はログイン情報を預からず、読み取りも保存もしません。どのログインを使うかは CLI が自分で決めます。
//!
//! Antigravity は自分でエージェントのループを回すため、Claude Code や Codex と同じく、1 回の依頼を丸ごと任せます。
//! やり取りは公開されている Agent Client Protocol（`agy acp`、JSON-RPC 2.0 over stdin/stdout）を使います。
//! - 立ち上げたままにする会話では、`agy acp` のプロセスを保持して複数ターンを実行します。
//! - 組み込みツール（コマンド実行やファイル編集など）の実行前に届く `session/request_permission` は、
//!   共通 Runtime の確認（Permission Engine）に通し、許可・拒否の結果を返します。
//! - tanacode-ex 独自のツールや MCP ツールは、ローカルの Streamable HTTP MCP サーバー（`mcp_server`）として
//!   `session/new` / `session/resume` / `session/load` の `mcpServers` で渡します。

use super::{
    CliMcpCall, CliStatus, Connection, ContextReport, LiveProcess, LoopEnd, OwnLoop, Taken, WarmUp,
    builtin_tools::{command_at, shown_path},
    cli::{
        PROBE_TIMEOUT, PrivateDir, base_command, compose, find_with_login_shell, keep_tail,
        shell_quote,
    },
    mcp_server,
};
use crate::{
    handover::Cause,
    runtime::{BuiltinRun, CliTool, Judging, Message, ToolCall, ToolRequest, UiEvent},
    shell_path,
    tools::{self, ToolKind, ToolResult},
};
use anyhow::{Result, anyhow};
use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
};

/// モデルを指定せず、CLI とアカウントの既定のモデルに任せる選択肢。
pub(super) const DEFAULT_MODEL: &str = "default";
/// ACP の `initialize` で名乗るこのアプリの名前。
const CLIENT_NAME: &str = "tanacode-ex";
/// ACP プロトコルバージョン。
const PROTOCOL_VERSION: u64 = 1;
/// JSON-RPC の「知らないメソッド」エラー番号。
const METHOD_NOT_FOUND: i64 = -32601;
/// ACP の「認証が必要」エラー番号。
const AUTH_REQUIRED: i64 = -32000;
/// CLI が終了したときに添える、標準エラーの末尾の文字数。
const ERROR_TAIL_CHARS: usize = 1_000;
/// 停止時に CLI の終了を待つ間隔。
const CLOSE_POLL: Duration = Duration::from_millis(50);

/// 最初の依頼の応答が届いた後も続くツールについて、CLI から何も届かない状態を待つ上限。過ぎたら CLI を終了する。
/// 出力のない長いコマンドもあるので長めにする。
const TOOL_SILENCE: Duration = Duration::from_secs(if cfg!(test) { 4 } else { 600 });
const LOGIN_HINT: &str =
    "設定の「接続」で、この接続の「ログイン」を押してログインしてから、もう一度送信してください。";

/// ログインシェルまで使って探した結果。`None` は未探索、`Some(None)` は未検出。
static DETECTED: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

fn file_name() -> &'static str {
    if cfg!(windows) { "agy.exe" } else { "agy" }
}

/// PATH と標準のインストール先から `agy` を探します（プロセスは起動しません）。
fn quick_find(user_path: Option<&OsStr>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
    {
        dirs.push(home.join(".local/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.extend(user_path.into_iter().flat_map(std::env::split_paths));
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(file_name()))
        .find(|path| path.is_file())
}

/// いま分かっている CLI の場所を返します。
pub(super) fn cached_cli() -> Option<PathBuf> {
    let detected = DETECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match detected {
        Some(found) => found,
        // 画面スレッドからも呼ばれるため、PATH の取得完了は待たない。
        None => quick_find(shell_path::ready_path()),
    }
}

/// CLI を探し直します。見つからなければユーザーのログインシェルにも確認します。
pub(super) async fn detect_cli() -> Option<PathBuf> {
    let found = match quick_find(shell_path::user_path()) {
        Some(path) => Some(path),
        None => find_with_login_shell("agy").await,
    };
    *DETECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(found.clone());
    found
}

pub(super) async fn resolve(connection: &Connection) -> Result<PathBuf> {
    match &connection.cli {
        Some(cli) => Ok(cli.clone()),
        None => detect_cli().await.ok_or_else(|| {
            super::refused(
                Cause::Elsewhere,
                "Antigravity CLI（agy）が見つかりません。Antigravity CLI をインストールして、ログインしてください。",
            )
        }),
    }
}

/// ターミナルで実行するログインコマンド。
pub(super) fn login_command() -> String {
    let cli = cached_cli()
        .map(|path| shell_quote(&path.to_string_lossy()))
        .unwrap_or_else(|| "agy".to_owned());
    format!("{cli} login")
}

struct ProbeOutput {
    stdout: String,
    all: String,
    success: bool,
}

async fn probe(cli: &Path, args: &[&str]) -> Option<ProbeOutput> {
    let mut command = base_command(cli);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Some(ProbeOutput {
        all: format!("{stdout}\n{stderr}"),
        stdout,
        success: output.status.success(),
    })
}

/// CLI の場所・バージョン・ログイン状態を取得します。ログイン情報そのものは読み取りません。
pub(super) async fn status() -> CliStatus {
    let Some(path) = detect_cli().await else {
        return CliStatus::default();
    };
    let version = probe(&path, &["--version"])
        .await
        .and_then(|out| out.stdout.lines().next().map(str::to_owned))
        .filter(|line| !line.is_empty());
    let login = probe(&path, &["login", "--status"]).await;
    let (logged_in, auth_method) = match &login {
        Some(out) => {
            let method = parse_auth_method(&out.all, out.success);
            (
                Some(out.success && method != "none"),
                Some(method.to_owned()),
            )
        }
        None => (None, None),
    };
    CliStatus {
        path: Some(path),
        version,
        logged_in,
        auth_method,
    }
}

/// `agy login --status` の出力からログイン種別を判定します。
fn parse_auth_method(output: &str, success: bool) -> &'static str {
    let lower = output.to_ascii_lowercase();
    if !success
        || lower.contains("not logged in")
        || lower.contains("not authenticated")
        || lower.contains("not signed in")
        || lower.contains("unauthenticated")
        || lower.contains("logged out")
        || lower.contains("no active session")
    {
        return "none";
    }
    if lower.contains("api_key") || lower.contains("api key") || lower.contains("gemini_api_key") {
        return "api_key";
    }
    if lower.contains("enterprise")
        || lower.contains("vertex")
        || lower.contains("agent-platform")
        || lower.contains("application default")
        || lower.contains("adc")
    {
        return "enterprise";
    }
    "google"
}

/// 選択できるモデル一覧を返します。`agy models` を読み取れなくても既定モデルで動かせます。
pub(super) async fn list_models(connection: &Connection) -> Result<Vec<String>> {
    let cli = resolve(connection).await?;
    let mut models = vec![DEFAULT_MODEL.to_owned()];
    if let Some(out) = probe(&cli, &["models"]).await
        && out.success
    {
        models.extend(parse_models(&out.stdout));
    }
    Ok(models)
}

/// `agy models` の出力からモデルスラッグを取り出します。
fn parse_models(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with('-')
            || trimmed.starts_with('=')
        {
            continue;
        }
        let Some(first) = trimmed.split_whitespace().next() else {
            continue;
        };
        let slug = first.trim_start_matches('*');
        if slug.is_empty()
            || slug == DEFAULT_MODEL
            || slug.eq_ignore_ascii_case("model")
            || slug.eq_ignore_ascii_case("slug")
            || slug.eq_ignore_ascii_case("id")
            || slug.eq_ignore_ascii_case("available")
        {
            continue;
        }
        // スラッグは英小文字・数字と `-` `_` `.` `/` のみで構成される。
        let looks_like_slug = slug.contains('-')
            && slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
        if looks_like_slug && seen.insert(slug.to_owned()) {
            models.push(slug.to_owned());
        }
    }
    models
}

/// 判定のときだけ渡す設定（`--settings`。ユーザーの設定ファイルは変えない）。
///
/// `agy -p` は既定で auto モードになることがあり、作業フォルダの編集などを確認なしで実行します。判定する文には信用できない
/// 内容も入るため、公式の文書にある操作の種類をすべて拒否します。拒否はどのモードでも許可より優先されます。
fn judge_settings() -> String {
    json!({
        "agentMode": "",
        "toolPermission": "strict",
        "permissions": {
            "allow": [],
            "deny": [
                "read_file(*)",
                "write_file(*)",
                "read_url(*)",
                "execute_url(*)",
                "download_url(*)",
                "command(*)",
                "mcp(*)",
            ],
        },
    })
    .to_string()
}

/// 1 回きりの判定用リクエスト（`agy -p ... --output-format json`）。ツールは使わせず、空の一時フォルダで実行します。
pub(super) async fn judge_once(
    connection: &Connection,
    model: &str,
    system: &str,
    user: &str,
) -> Result<String> {
    let cli = resolve(connection).await?;
    let prompt = if system.trim().is_empty() {
        user.to_owned()
    } else {
        format!("{system}\n\n{user}")
    };
    let files = PrivateDir::create()?;
    let mut command = base_command(&cli);
    command
        .arg("-p")
        .arg(&prompt)
        .args(["--output-format", "json"])
        .args(["--settings", &judge_settings()])
        .arg("--sandbox")
        .arg("--disable-slash-commands")
        .current_dir(&files.path);
    if !model.is_empty() && model != DEFAULT_MODEL {
        command.arg("--model").arg(model);
    }
    if let Some(effort) = connection.effort.as_deref() {
        command.arg("--effort").arg(effort);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = command
        .output()
        .await
        .map_err(|error| anyhow!("Antigravity CLI を起動できません: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if let Ok(value) = serde_json::from_str::<Value>(&stdout) {
        if value["status"].as_str() == Some("SUCCESS")
            && let Some(response) = value["response"].as_str()
        {
            return Ok(response.to_owned());
        }
        if let Some(error) = value["error"].as_str().filter(|text| !text.is_empty()) {
            return Err(anyhow!("{}", explain(error.to_owned())));
        }
    }
    if output.status.success() && !stdout.is_empty() {
        return Ok(stdout);
    }
    let detail = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("終了コード: {}", output.status)
    };
    Err(anyhow!("{}", explain(detail)))
}

// ---- ACP サーバー（`agy acp`）による実行 ----

#[derive(Clone, Copy, Debug, Default)]
struct Caps {
    load_session: bool,
    resume: bool,
    system_prompt_append: bool,
    mcp_http: bool,
    prompt_image: bool,
}

impl Caps {
    fn from_initialize(result: &Value) -> Self {
        let caps = &result["agentCapabilities"];
        let session = &caps["sessionCapabilities"];
        Self {
            load_session: caps["loadSession"].as_bool().unwrap_or(false),
            resume: !session["resume"].is_null(),
            system_prompt_append: !session["systemPrompt"].is_null(),
            mcp_http: caps["mcpCapabilities"]["http"].as_bool().unwrap_or(false),
            prompt_image: caps["promptCapabilities"]["image"]
                .as_bool()
                .unwrap_or(false),
        }
    }
}

struct Process {
    // 手放すと CLI が起こしたプロセスグループごと停止します。
    _group: tools::ProcessGroupGuard,
    child: tokio::process::Child,
}

struct Io {
    process: Option<Process>,
    stdin: Option<tokio::process::ChildStdin>,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    next_id: u64,
}

impl Io {
    async fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("Antigravity CLI の入力が閉じています。"))?;
        stdin.write_all(format!("{message}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn start_request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await?;
        Ok(id)
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .await
    }

    async fn reply_result(&mut self, id: &Value, result: Value) -> Result<()> {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))
        .await
    }

    async fn reply_error(&mut self, id: &Value, code: i64, message: &str) -> Result<()> {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }))
        .await
    }

    /// 初期化やセッション開始など、ターン外のリクエストを送信して応答を待ちます。
    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.start_request(method, params).await?;
        loop {
            let Some(message) = self.next_message().await? else {
                return Err(self.ended(method));
            };
            if message.get("method").is_some() {
                if let Some(req_id) = message.get("id") {
                    self.decline_request(req_id, &message).await?;
                }
                continue;
            }
            if message["id"] != json!(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(rpc_error(method, error));
            }
            return Ok(message["result"].clone());
        }
    }

    async fn next_message(&mut self) -> Result<Option<Value>> {
        loop {
            let Some(line) = self.lines.next_line().await? else {
                return Ok(None);
            };
            if let Ok(message) = serde_json::from_str::<Value>(&line) {
                return Ok(Some(message));
            }
        }
    }

    async fn decline_request(&mut self, id: &Value, request: &Value) -> Result<()> {
        let method = request["method"].as_str().unwrap_or_default();
        if method == "session/request_permission" {
            self.reply_result(id, json!({ "outcome": { "outcome": "cancelled" } }))
                .await
        } else {
            self.reply_error(
                id,
                METHOD_NOT_FOUND,
                &format!("{CLIENT_NAME} does not handle {method}"),
            )
            .await
        }
    }

    fn ended(&self, what: &str) -> anyhow::Error {
        let detail = String::from_utf8_lossy(
            &self
                .stderr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
        .trim()
        .to_owned();
        let mut message = format!("Antigravity CLI（acp）が {what} の途中で終了しました。");
        if !detail.is_empty() {
            message.push('\n');
            message.push_str(&tools::truncate_chars(&detail, ERROR_TAIL_CHARS));
        }
        anyhow!(explain(message))
    }
}

fn rpc_error(method: &str, error: &Value) -> anyhow::Error {
    let code = error["code"].as_i64();
    let msg = error["message"]
        .as_str()
        .unwrap_or("不明なエラー")
        .to_owned();
    if code == Some(AUTH_REQUIRED) {
        return super::refused(
            Cause::Elsewhere,
            format!("Antigravity にログインしていません: {msg}\n{LOGIN_HINT}"),
        );
    }
    let detail = match code {
        Some(code) => format!("{method} が失敗しました（{code}）: {msg}"),
        None => format!("{method} が失敗しました: {msg}"),
    };
    anyhow!(explain(detail))
}

fn explain(message: String) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("authentication required")
        || lower.contains("not authenticated")
        || lower.contains("not logged in")
        || lower.contains("unauthenticated")
    {
        format!("{message}\n{LOGIN_HINT}")
    } else {
        message
    }
}

/// 立ち上げたままの Antigravity CLI（`agy acp`）。
pub(crate) struct Live {
    io: Io,
    server: mcp_server::McpServer,
    caps: Caps,
    fingerprint: u64,
    session_id: Option<String>,
    /// 手動でオンラインにした直後の空セッションか。
    blank: bool,
    /// 停止に応じなかったなど、次の依頼に使えない状態か。
    broken: bool,
}

impl Live {
    fn fits(&mut self, fingerprint: u64, resume: Option<&str>) -> Result<(), super::CloseCause> {
        let running = self
            .io
            .process
            .as_mut()
            .is_some_and(|process| matches!(process.child.try_wait(), Ok(None)));
        if !(running && self.io.stdin.is_some()) {
            return Err(super::CloseCause::Died);
        }
        if self.fingerprint != fingerprint || (!self.blank && self.session_id.as_deref() != resume)
        {
            return Err(super::CloseCause::Changed);
        }
        Ok(())
    }

    pub(crate) fn shutdown(mut self) {
        drop(self.io.stdin.take());
        if let Some(mut process) = self.io.process.take() {
            let until = std::time::Instant::now() + super::LIVE_CLOSE_WAIT;
            while std::time::Instant::now() < until && matches!(process.child.try_wait(), Ok(None))
            {
                std::thread::sleep(CLOSE_POLL);
            }
        }
    }
}

fn fingerprint(
    cli: &Path,
    model: &str,
    workspace: &Path,
    system: &str,
    tools: &[Value],
    connection: &Connection,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    cli.hash(&mut hasher);
    model.hash(&mut hasher);
    workspace.hash(&mut hasher);
    system.hash(&mut hasher);
    serde_json::to_string(tools)
        .unwrap_or_default()
        .hash(&mut hasher);
    connection.effort.hash(&mut hasher);
    hasher.finish()
}

async fn spawn(cli: &Path, workspace: &Path) -> Result<(Io, Caps)> {
    let mut command = base_command(cli);
    command
        .arg("acp")
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(cfg!(not(unix)));
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| anyhow!("Antigravity CLI（acp）を起動できません: {error}"))?;
    let group = tools::ProcessGroupGuard::new(&child, cli.as_os_str());
    let stderr = Arc::new(Mutex::new(Vec::new()));
    if let Some(pipe) = child.stderr.take() {
        tokio::spawn(keep_tail(pipe, stderr.clone()));
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Antigravity CLI の出力を読み取れません。"))?;
    let mut io = Io {
        stdin: child.stdin.take(),
        process: Some(Process {
            _group: group,
            child,
        }),
        lines: BufReader::new(stdout).lines(),
        stderr,
        next_id: 1,
    };
    let init = io
        .request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": CLIENT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )
        .await?;
    let caps = Caps::from_initialize(&init);
    Ok((io, caps))
}

fn mcp_servers_param(caps: &Caps, server: &mcp_server::McpServer) -> Value {
    if !caps.mcp_http {
        return json!([]);
    }
    json!([{
        "type": "http",
        "name": mcp_server::SERVER_NAME,
        "url": server.url,
        "headers": [
            {
                "name": "Authorization",
                "value": format!("Bearer {}", server.token),
            }
        ],
    }])
}

struct SessionInit<'a> {
    workspace: &'a Path,
    system: &'a str,
    model: &'a str,
    effort: Option<&'a str>,
    resume: Option<&'a str>,
}

/// セッションを作成または再開し、モデル・エフォート・モードを適用します。
async fn open_session(
    io: &mut Io,
    caps: &Caps,
    server: &mcp_server::McpServer,
    init: SessionInit<'_>,
) -> Result<(String, bool)> {
    let cwd = init.workspace.to_string_lossy().into_owned();
    let mcp_servers = mcp_servers_param(caps, server);
    let system_prompt = (caps.system_prompt_append && !init.system.trim().is_empty()).then(|| {
        json!({
            "mode": "append",
            "content": [{ "type": "text", "text": init.system }],
        })
    });

    if let Some(existing) = init.resume.filter(|id| !id.is_empty()) {
        let method = if caps.resume {
            Some("session/resume")
        } else if caps.load_session {
            Some("session/load")
        } else {
            None
        };
        if let Some(method) = method {
            let mut params = json!({
                "sessionId": existing,
                "cwd": cwd,
                "mcpServers": mcp_servers,
            });
            if let Some(sp) = &system_prompt {
                params["systemPrompt"] = sp.clone();
            }
            if let Ok(result) = io.request(method, params).await {
                let id = result["sessionId"].as_str().unwrap_or(existing).to_owned();
                apply_session_options(io, &id, &result["configOptions"], init.model, init.effort)
                    .await?;
                return Ok((id, true));
            }
        }
    }

    let mut params = json!({
        "cwd": cwd,
        "mcpServers": mcp_servers,
    });
    if let Some(sp) = &system_prompt {
        params["systemPrompt"] = sp.clone();
    }
    let result = io.request("session/new", params).await?;
    let session_id = result["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("Antigravity CLI がセッション ID を返しませんでした。"))?
        .to_owned();
    apply_session_options(
        io,
        &session_id,
        &result["configOptions"],
        init.model,
        init.effort,
    )
    .await?;
    Ok((session_id, false))
}

/// セッションの設定オプション（モデル・推論レベル・実行モード）を反映します。
async fn apply_session_options(
    io: &mut Io,
    session_id: &str,
    config_options: &Value,
    model: &str,
    effort: Option<&str>,
) -> Result<()> {
    // 実行モードは常に default（編集・コマンド実行前に確認を求める）にする。切り替えられなければ、確認なしで実行される
    // おそれがあるため始めない。
    let (method, params) = match find_config_id(config_options, "mode", "mode") {
        Some(mode_id) => (
            "session/set_config_option",
            json!({ "sessionId": session_id, "configId": mode_id, "value": "default" }),
        ),
        None => (
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": "default" }),
        ),
    };
    io.request(method, params).await.map_err(|error| {
        error.context("Antigravity CLI を、操作の前に確認するモードに切り替えられませんでした。")
    })?;

    let mut latest = config_options.clone();
    if !model.is_empty()
        && model != DEFAULT_MODEL
        && let Some(model_id) = find_config_id(&latest, "model", "model")
        && let Ok(res) = io
            .request(
                "session/set_config_option",
                json!({
                    "sessionId": session_id,
                    "configId": model_id,
                    "value": model,
                }),
            )
            .await
        && !res["configOptions"].is_null()
    {
        latest = res["configOptions"].clone();
    }

    if let Some(effort) = effort
        && let Some(thought_id) = find_config_id(&latest, "thought_level", "thought_level")
    {
        let value =
            match_option_value(&latest, &thought_id, effort).unwrap_or_else(|| effort.to_owned());
        let _ = io
            .request(
                "session/set_config_option",
                json!({
                    "sessionId": session_id,
                    "configId": thought_id,
                    "value": value,
                }),
            )
            .await;
    }
    Ok(())
}

fn find_config_id(config_options: &Value, id: &str, category: &str) -> Option<String> {
    let list = config_options.as_array()?;
    list.iter()
        .find(|opt| opt["id"].as_str() == Some(id) || opt["category"].as_str() == Some(category))
        .and_then(|opt| opt["id"].as_str())
        .map(str::to_owned)
}

fn match_option_value(config_options: &Value, config_id: &str, wanted: &str) -> Option<String> {
    let opt = config_options
        .as_array()?
        .iter()
        .find(|opt| opt["id"].as_str() == Some(config_id))?;
    let wanted_lower = wanted.to_ascii_lowercase();
    let options = opt["options"].as_array()?;
    for entry in options {
        if let Some(value) = entry["value"].as_str() {
            if value.to_ascii_lowercase() == wanted_lower {
                return Some(value.to_owned());
            }
            if wanted_lower == "xhigh" && value.eq_ignore_ascii_case("extra") {
                return Some(value.to_owned());
            }
        }
        if let Some(group_options) = entry["options"].as_array() {
            for item in group_options {
                if let Some(value) = item["value"].as_str()
                    && value.to_ascii_lowercase() == wanted_lower
                {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

/// 依頼を待たずに CLI を起動して待機させます（手動でオンラインにしたとき）。
pub(super) async fn warm_up(connection: &Connection, model: &str, warm: WarmUp<'_>) -> Result<()> {
    let cli = resolve(connection).await?;
    warm.ticket.slot().closed().await;
    let fp = fingerprint(
        &cli,
        model,
        warm.workspace,
        warm.system,
        warm.tools,
        connection,
    );
    let (dummy_tx, _) = mpsc::channel(1);
    let server = mcp_server::start(
        warm.tools,
        dummy_tx,
        super::tool_files(crate::ProviderKind::Antigravity),
    )
    .await?;
    let (mut io, caps) = spawn(&cli, warm.workspace).await?;
    let (session_id, resumed) = open_session(
        &mut io,
        &caps,
        &server,
        SessionInit {
            workspace: warm.workspace,
            system: warm.system,
            model,
            effort: connection.effort.as_deref(),
            resume: warm.session,
        },
    )
    .await?;
    let live = Live {
        io,
        server,
        caps,
        fingerprint: fp,
        session_id: Some(session_id),
        blank: !resumed,
        broken: false,
    };
    let _ = warm.ticket.finish(LiveProcess::Antigravity(live));
    Ok(())
}

/// 1 回の依頼を Antigravity CLI（`agy acp`）で実行します。
pub(super) async fn run(
    connection: &Connection,
    model: &str,
    mut run: OwnLoop<'_>,
) -> Result<LoopEnd> {
    let cli = resolve(connection).await?;
    let fp = fingerprint(
        &cli,
        model,
        run.workspace,
        run.system,
        run.tools,
        connection,
    );

    let (earlier, prompt) = match run.history.split_last() {
        Some((Message::User(prompt), earlier)) => (earlier, prompt.clone()),
        _ => return Err(anyhow!("送信するメッセージがありません。")),
    };

    let existing_session = run.session.as_deref().and_then(|s| s.as_deref());
    let mut live_epoch = None;
    let mut reused = None;

    if let Some(slot) = run.live {
        slot.settled().await;
        let (taken, epoch) = slot.take();
        live_epoch = Some(epoch);
        if let Some(LiveProcess::Antigravity(mut process)) = taken {
            match process.fits(fp, existing_session) {
                Ok(()) => reused = Some(process),
                Err(cause) => {
                    slot.note_closed(cause);
                    tokio::task::spawn_blocking(move || process.shutdown())
                        .await
                        .ok();
                }
            }
        } else if let Some(other) = taken {
            slot.note_closed(super::CloseCause::Changed);
            tokio::task::spawn_blocking(move || other.shutdown())
                .await
                .ok();
        }
    }

    let (mut live, resumed) = match reused {
        Some(mut process) => {
            process.server.set_requests(run.requests.clone());
            let was_blank = process.blank;
            process.blank = false;
            (process, !was_blank)
        }
        None => {
            let server = mcp_server::start(
                run.tools,
                run.requests.clone(),
                super::tool_files(crate::ProviderKind::Antigravity),
            )
            .await?;
            let (mut io, caps) = spawn(&cli, run.workspace).await?;
            let (session_id, resumed) = open_session(
                &mut io,
                &caps,
                &server,
                SessionInit {
                    workspace: run.workspace,
                    system: run.system,
                    model,
                    effort: connection.effort.as_deref(),
                    resume: existing_session,
                },
            )
            .await?;
            let live = Live {
                io,
                server,
                caps,
                fingerprint: fp,
                session_id: Some(session_id),
                blank: false,
                broken: false,
            };
            (live, resumed)
        }
    };

    let session_id = live
        .session_id
        .clone()
        .ok_or_else(|| anyhow!("Antigravity セッション ID がありません。"))?;

    if let Some(slot) = run.session.as_mut() {
        **slot = Some(session_id.clone());
    }
    super::show_provider_conversation(run.tx, crate::ProviderKind::Antigravity, &session_id);

    let mut composed = compose(run.handover, earlier, &prompt, resumed);
    if !live.caps.system_prompt_append && !resumed && !run.system.trim().is_empty() {
        composed = format!("{}\n\n{composed}", run.system);
    }

    let blocks = prompt_blocks(&composed, run.images, live.caps.prompt_image);
    let own_tools = own_tool_names(run.tools);
    let outcome = run_turn(&mut live, &session_id, blocks, &own_tools, &mut run).await;

    match outcome {
        Ok(end) => {
            if let LoopEnd::Answered(ref text) = end
                && !text.is_empty()
            {
                run.history.push(Message::Assistant {
                    content: text.clone(),
                    calls: Vec::new(),
                });
            }
            if live.broken {
                // 動き続けている CLI を次の依頼に使わない。終わるのを待ち、同じ会話を 2 つの CLI が書かないようにする。
                if let Some(slot) = run.live {
                    slot.note_closed(super::CloseCause::Died);
                }
                let _ = tokio::task::spawn_blocking(move || live.shutdown()).await;
            } else if let (Some(slot), Some(epoch)) = (run.live, live_epoch) {
                slot.put(LiveProcess::Antigravity(live), epoch);
            } else {
                tokio::task::spawn_blocking(move || live.shutdown());
            }
            Ok(end)
        }
        Err(error) => {
            if let Some(slot) = run.live {
                slot.note_closed(super::CloseCause::Died);
            }
            tokio::task::spawn_blocking(move || live.shutdown());
            Err(error)
        }
    }
}

fn prompt_blocks(
    text: &str,
    images: &[crate::attachment::Image],
    supports_image: bool,
) -> Vec<Value> {
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    if supports_image {
        for image in images {
            blocks.push(json!({
                "type": "image",
                "mimeType": image.media_type,
                "data": image.base64(),
            }));
        }
    }
    blocks
}

struct PendingPermission {
    rpc_id: Value,
    allow_option: Option<String>,
    reject_option: Option<String>,
    call_id: String,
    /// 許可したか。組み込みの操作なら、実行結果の渡し先も持つ。
    result: Result<Option<oneshot::Sender<ToolResult>>, String>,
}

async fn run_turn(
    live: &mut Live,
    session_id: &str,
    blocks: Vec<Value>,
    own_tools: &HashSet<String>,
    run: &mut OwnLoop<'_>,
) -> Result<LoopEnd> {
    let prompt_id = live
        .io
        .start_request(
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": blocks,
            }),
        )
        .await?;
    run.handover.taken();

    let mut interrupts = run.live.map(super::LiveSlot::watch_interrupts);
    let interrupt_wait = run
        .live
        .map_or(super::INTERRUPT_WAIT, super::LiveSlot::interrupt_wait);
    let mut cancelling = false;
    let mut cancel_deadline: Option<tokio::time::Instant> = None;

    let mut answer = String::new();
    let mut active_tools: HashMap<String, ActiveTool> = HashMap::new();
    let mut running_builtins: HashMap<String, oneshot::Sender<ToolResult>> = HashMap::new();
    let mut asking: FuturesUnordered<BoxFuture<'static, PendingPermission>> =
        FuturesUnordered::new();
    let mut pending_rpc_ids: Vec<Value> = Vec::new();
    let mut steers = run.steers.take();
    // CLI に書き、受け付けたかの応答を待っている途中の依頼。
    let mut steering: Option<u64> = None;
    // 最初の依頼の応答が届き、途中の依頼の応答だけを待っているか。
    let mut settling = false;
    // CLI から最後に届いた時刻。ユーザーの確認が済んだときも数え直す。
    let mut heard = tokio::time::Instant::now();

    loop {
        let cancel_sleep = async {
            match cancel_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };

        // ユーザーの確認を待つ間は期限を設けない。ツールの実行中は、完了の通知が欠けても終われるよう長めの期限にする。
        let settle_deadline = (settling && asking.is_empty()).then(|| {
            heard
                + if active_tools.is_empty() {
                    super::STEER_SETTLE
                } else {
                    TOOL_SILENCE
                }
        });
        let settle_sleep = async {
            match settle_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            message = live.io.next_message() => {
                heard = tokio::time::Instant::now();
                let Some(message) = message? else {
                    if cancelling {
                        live.broken = true;
                        return Ok(LoopEnd::Interrupted);
                    }
                    return Err(live.io.ended("session/prompt"));
                };

                // サーバーからのリクエスト（id と method の両方がある）
                if message.get("method").is_some() && message.get("id").is_some() {
                    let req_id = message["id"].clone();
                    let method = message["method"].as_str().unwrap_or_default();
                    if method == "session/request_permission" {
                        if cancelling {
                            live.io
                                .reply_result(&req_id, json!({ "outcome": { "outcome": "cancelled" } }))
                                .await?;
                        } else {
                            handle_permission_request(
                                live,
                                &req_id,
                                &message["params"],
                                &mut active_tools,
                                (own_tools, run.workspace),
                                &run.requests,
                                (&mut asking, &mut pending_rpc_ids),
                            )
                            .await?;
                        }
                    } else {
                        live.io
                            .reply_error(
                                &req_id,
                                METHOD_NOT_FOUND,
                                &format!("{CLIENT_NAME} does not handle {method}"),
                            )
                            .await?;
                    }
                    continue;
                }

                // 通知（method があり id がない）
                if message.get("method").is_some() {
                    if message["method"].as_str() == Some("session/update") {
                        let update = &message["params"]["update"];
                        if !cancelling && is_model_output(update) {
                            run.handover.answering();
                        }
                        handle_session_update(
                            update,
                            own_tools,
                            run.tx,
                            run.context,
                            &mut answer,
                            &mut active_tools,
                            &mut running_builtins,
                        );
                    }
                    continue;
                }

                // 途中の依頼のレスポンス
                if steering.is_some_and(|id| message["id"] == json!(id)) {
                    steering = None;
                    if message.get("error").is_some() {
                        run.handover.passed_back(false);
                    } else {
                        run.handover.passed_arrived(run.history);
                    }
                    if settling {
                        return Ok(turn_end(cancelling, answer, run.handover));
                    }
                    continue;
                }

                // session/prompt のレスポンス
                if message["id"] == json!(prompt_id) {
                    if let Some(error) = message.get("error") {
                        if cancelling {
                            return Ok(LoopEnd::Interrupted);
                        }
                        return Err(rpc_error("session/prompt", error));
                    }
                    let stop = message["result"]["stopReason"].as_str().unwrap_or_default();
                    if stop == "cancelled" {
                        // ユーザーの停止より先に、CLI が自分でキャンセルすることもある。
                        cancelling = true;
                        cancel_deadline
                            .get_or_insert_with(|| tokio::time::Instant::now() + interrupt_wait);
                        withdraw_asking(&mut live.io, &mut asking, &mut pending_rpc_ids).await;
                    }
                    // 途中の依頼が届いたかを確かめてから終わる。停止したときも同じ。
                    if steering.is_some() {
                        settling = true;
                        continue;
                    }
                    return Ok(turn_end(cancelling, answer, run.handover));
                }
            }

            Some(decision) = asking.next(), if !asking.is_empty() => {
                heard = tokio::time::Instant::now();
                pending_rpc_ids.retain(|id| id != &decision.rpc_id);
                let outcome = match decision.result {
                    Ok(finished_tx) => {
                        if let Some(finished_tx) = finished_tx {
                            running_builtins.insert(decision.call_id, finished_tx);
                        }
                        match decision.allow_option {
                            Some(option_id) => json!({
                                "outcome": "selected",
                                "optionId": option_id,
                            }),
                            None => json!({ "outcome": "cancelled" }),
                        }
                    }
                    Err(_) => match decision.reject_option {
                        Some(option_id) => json!({
                            "outcome": "selected",
                            "optionId": option_id,
                        }),
                        None => json!({ "outcome": "cancelled" }),
                    },
                };
                live.io
                    .reply_result(&decision.rpc_id, json!({ "outcome": outcome }))
                    .await?;
            }

            _ = watch_interrupt(&mut interrupts), if !cancelling => {
                cancelling = true;
                cancel_deadline = Some(tokio::time::Instant::now() + interrupt_wait);
                withdraw_asking(&mut live.io, &mut asking, &mut pending_rpc_ids).await;
                let _ = live
                    .io
                    .notify("session/cancel", json!({ "sessionId": session_id }))
                    .await;
            }

            steer = super::next_steer(&mut steers), if steering.is_none() => {
                // 公開されている仕様では、ターンの途中に送った session/prompt はそのターンへの追加の指示になる。
                let taken = if cancelling || settling {
                    Taken::NotNow
                } else if !steer.images.is_empty() && !live.caps.prompt_image {
                    Taken::NoImages
                } else {
                    run.handover.passed_written();
                    let blocks = prompt_blocks(&steer.prompt, &steer.images, live.caps.prompt_image);
                    let params = json!({ "sessionId": session_id, "prompt": blocks });
                    steering = Some(live.io.start_request("session/prompt", params).await?);
                    Taken::Passed
                };
                let _ = steer.answer.send(taken);
            }

            _ = settle_sleep => {
                // tanacode-ex のツールは MCP で実行する。確認待ちや実行が続いていれば、CLI は黙っていて当然なので待つ。
                if !cancelling && live.server.busy() {
                    heard = tokio::time::Instant::now();
                    continue;
                }
                // 途中の依頼が届いたか分からない。遅れて届く応答を次の依頼に混ぜないよう、この CLI は終了する。
                live.broken = true;
                return Ok(turn_end(cancelling, answer, run.handover));
            }

            _ = cancel_sleep => {
                live.broken = true;
                return Ok(LoopEnd::Interrupted);
            }
        }
    }
}

/// 待っている確認を取り下げます。残すと、後から届いた回答を CLI に二重に返してしまいます。
async fn withdraw_asking(
    io: &mut Io,
    asking: &mut FuturesUnordered<BoxFuture<'static, PendingPermission>>,
    pending_rpc_ids: &mut Vec<Value>,
) {
    asking.clear();
    for req_id in pending_rpc_ids.drain(..) {
        let _ = io
            .reply_result(&req_id, json!({ "outcome": { "outcome": "cancelled" } }))
            .await;
    }
}

/// ターンの終わり方。停止していれば、CLI が応答を返していても答えとして扱わない。
fn turn_end(cancelling: bool, answer: String, handover: &crate::runtime::Handover) -> LoopEnd {
    if cancelling {
        return LoopEnd::Interrupted;
    }
    handover.answering();
    LoopEnd::Answered(answer)
}

async fn watch_interrupt(rx: &mut Option<tokio::sync::watch::Receiver<u64>>) {
    if let Some(rx) = rx
        && rx.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

/// CLI が知らせてきたツールの呼び出し。
#[derive(Default)]
struct ActiveTool {
    name: String,
    kind: String,
    title: String,
    raw_input: Value,
    content: Value,
    locations: Value,
    /// tanacode-ex が渡したツールか（画面の行は Runtime が作る）。
    own: bool,
    /// 画面に行を作ったか。
    shown: bool,
    /// 組み込みの操作として Runtime に確認したか（画面の行は Runtime が作る）。
    asked: bool,
}

impl ActiveTool {
    /// 届いた項目だけを上書きします（更新では、変わった項目だけが届く）。
    fn merge(&mut self, update: &Value, own_tools: &HashSet<String>) {
        for (field, key) in [
            (&mut self.name, "name"),
            (&mut self.kind, "kind"),
            (&mut self.title, "title"),
        ] {
            if let Some(text) = update[key].as_str().filter(|text| !text.is_empty()) {
                *field = text.to_owned();
            }
        }
        for (field, key) in [
            (&mut self.raw_input, "rawInput"),
            (&mut self.content, "content"),
            (&mut self.locations, "locations"),
        ] {
            if !update[key].is_null() {
                *field = update[key].clone();
            }
        }
        self.own = is_own_tool(own_tools, &self.name, &self.title, &self.kind);
    }

    /// 操作の対象のパス。
    fn paths(&self, workspace: &Path) -> Vec<String> {
        let mut paths: Vec<String> = Vec::new();
        let located = self.locations.as_array().into_iter().flatten();
        let named = ["path", "file_path", "TargetFile", "AbsolutePath"]
            .into_iter()
            .map(|key| &self.raw_input[key]);
        for path in located.map(|location| &location["path"]).chain(named) {
            if let Some(path) = path.as_str().filter(|path| !path.is_empty()) {
                let path = shown_path(path, workspace);
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        paths
    }

    /// 画面に行を作ります。Runtime が作る行とは重ねません。
    fn show(&mut self, id: &str, tx: &crate::runtime::UiSender) {
        if self.own || self.asked || self.shown {
            return;
        }
        self.shown = true;
        let name = if self.name.is_empty() {
            &self.title
        } else {
            &self.name
        };
        let _ = tx.send(UiEvent::ToolStarted {
            id: id.to_owned(),
            name: name.clone(),
            kind: acp_tool_kind(&self.kind),
            summary: if self.title.is_empty() {
                tools::summarize(name, &self.raw_input)
            } else {
                self.title.clone()
            },
            file: self.locations[0]["path"]
                .as_str()
                .filter(|path| !path.is_empty())
                .map(str::to_owned),
            arguments: tools::KeptArguments::of(name, &self.raw_input),
        });
    }
}

/// tanacode-ex が MCP で渡すツールの名前。
fn own_tool_names(tools: &[Value]) -> HashSet<String> {
    tools
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .map(str::to_owned)
        .collect()
}

/// tanacode-ex が渡したツールの呼び出しか。
///
/// 当てはまる呼び出しはここでは確認せずに許可するため、渡したツールの名前と完全に一致するときだけ認めます。表示名は
/// コマンドの文のこともあるので（`tanacode/build.sh` など）、コマンドやファイルの操作では見ません。
fn is_own_tool(own_tools: &HashSet<String>, name: &str, title: &str, kind: &str) -> bool {
    if matches!(kind, "execute" | "edit" | "delete" | "move" | "read") {
        return false;
    }
    let server = mcp_server::SERVER_NAME;
    let text = if name.is_empty() { title } else { name };
    text.strip_prefix(&format!("mcp__{server}__"))
        .or_else(|| text.strip_prefix(&format!("{server}/")))
        .is_some_and(|tool| own_tools.contains(tool))
}

/// モデルが応答を始めたと分かる更新か。
fn is_model_output(update: &Value) -> bool {
    matches!(
        update["sessionUpdate"].as_str(),
        Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call")
    )
}

fn handle_session_update(
    update: &Value,
    own_tools: &HashSet<String>,
    tx: &crate::runtime::UiSender,
    context: Option<&ContextReport>,
    answer: &mut String,
    active_tools: &mut HashMap<String, ActiveTool>,
    running_builtins: &mut HashMap<String, oneshot::Sender<ToolResult>>,
) {
    match update["sessionUpdate"].as_str().unwrap_or_default() {
        "agent_message_chunk" => {
            if let Some(text) = update["content"]["text"].as_str()
                && !text.is_empty()
            {
                answer.push_str(text);
                let _ = tx.send(UiEvent::Delta(text.to_owned()));
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = update["content"]["text"].as_str()
                && !text.is_empty()
            {
                let _ = tx.send(UiEvent::Thinking(text.to_owned()));
            }
        }
        "usage_update" => {
            if let Some(report) = context {
                if let Some(used) = update["used"].as_u64() {
                    report.tokens.store(used as usize, Ordering::Relaxed);
                }
                if let Some(size) = update["size"].as_u64() {
                    report.window.store(size as usize, Ordering::Relaxed);
                }
            }
        }
        "tool_call" | "tool_call_update" => {
            let Some(id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) else {
                return;
            };
            if update["sessionUpdate"] == "tool_call" {
                active_tools.insert(id.to_owned(), ActiveTool::default());
            }
            let Some(tool) = active_tools.get_mut(id) else {
                return;
            };
            tool.merge(update, own_tools);
            let status = update["status"].as_str().unwrap_or_default();
            // 待機中（pending）の呼び出しは、この後で確認を求めてくることがある。行は動き始めてから作る。
            if matches!(status, "in_progress" | "completed" | "failed") {
                tool.show(id, tx);
            }
            if matches!(status, "completed" | "failed") {
                let is_error = status == "failed";
                let output = extract_tool_output(update);
                if let Some(finished_tx) = running_builtins.remove(id) {
                    let _ = finished_tx.send(ToolResult {
                        content: output.clone(),
                        is_error,
                        patch: None,
                        attachments: Vec::new(),
                        posts: None,
                    });
                }
                if active_tools.remove(id).is_some_and(|tool| tool.shown) {
                    let _ = tx.send(UiEvent::ToolFinished {
                        id: id.to_owned(),
                        output,
                        is_error,
                        patch: None,
                    });
                }
            }
        }
        _ => {}
    }
}

fn acp_tool_kind(kind: &str) -> ToolKind {
    match kind {
        "read" => ToolKind::Read,
        "edit" | "delete" | "move" => ToolKind::Edit,
        "execute" => ToolKind::Execute,
        "search" | "fetch" => ToolKind::Search,
        _ => ToolKind::Other,
    }
}

fn extract_tool_output(update: &Value) -> String {
    if let Some(blocks) = update["content"].as_array() {
        let mut parts = Vec::new();
        for block in blocks {
            if let Some(text) = block["content"]["text"].as_str() {
                parts.push(text.to_owned());
            } else if let Some(text) = block["text"].as_str() {
                parts.push(text.to_owned());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    match &update["rawOutput"] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// 種類が `kind` の選択肢。
fn pick_option(options: &[Value], kind: &str) -> Option<String> {
    options
        .iter()
        .find(|option| option["kind"].as_str() == Some(kind))
        .and_then(|option| option["optionId"].as_str())
        .map(str::to_owned)
}

async fn handle_permission_request(
    live: &mut Live,
    req_id: &Value,
    params: &Value,
    active_tools: &mut HashMap<String, ActiveTool>,
    (own_tools, workspace): (&HashSet<String>, &Path),
    requests: &mpsc::Sender<ToolRequest>,
    (asking, pending_rpc_ids): (
        &mut FuturesUnordered<BoxFuture<'static, PendingPermission>>,
        &mut Vec<Value>,
    ),
) -> Result<()> {
    let tool_call = &params["toolCall"];
    let call_id = tool_call["toolCallId"]
        .as_str()
        .unwrap_or("permission")
        .to_owned();
    let options = params["options"].as_array().cloned().unwrap_or_default();
    // 「常に許可」と「常に拒否」は選ばない。CLI が覚えると、次から確認が届かなくなる。
    let allow_option = pick_option(&options, "allow_once");
    let reject_option = pick_option(&options, "reject_once");
    let choose = |option: &Option<String>| match option {
        Some(option_id) => {
            json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
        }
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    };

    let mut unknown = ActiveTool::default();
    let tool = active_tools.get_mut(&call_id).unwrap_or(&mut unknown);
    tool.merge(tool_call, own_tools);

    // tanacode-ex のツールは、MCP サーバーに届いたときに必ず共通 Runtime の確認を通る。ここでは二重に確認しない。
    if tool.own {
        return live.io.reply_result(req_id, choose(&allow_option)).await;
    }
    let asked = allow_option
        .is_some()
        .then(|| permission_call(&call_id, tool, workspace))
        .flatten();
    let Some(asked) = asked else {
        return live.io.reply_result(req_id, choose(&reject_option)).await;
    };

    let requests = requests.clone();
    let rpc_id = req_id.clone();
    pending_rpc_ids.push(req_id.clone());
    let ended = || "エージェントが終了したため、ツールを実行できませんでした。".to_owned();
    let (reply, replied) = oneshot::channel();
    let result: BoxFuture<'static, Result<Option<oneshot::Sender<ToolResult>>, String>> =
        match asked {
            Asked::Builtin(mut calls) => {
                tool.asked = true;
                if tool.shown {
                    // 既に行がある呼び出しと ID が重なると、どちらかの行が終わらない。
                    for call in &mut calls {
                        call.id.push_str("#permission");
                    }
                }
                let also = calls.split_off(1);
                let (decided, answer) = oneshot::channel();
                let (finished, wait) = oneshot::channel();
                let ask = ToolRequest {
                    call: calls.remove(0),
                    by_cli: Some(CliTool::Builtin(BuiltinRun {
                        also,
                        own_outputs: Vec::new(),
                        note_limit: None,
                        judging: Judging::Ours,
                        decided,
                        finished: wait,
                    })),
                    reply,
                };
                async move {
                    requests.send(ask).await.map_err(|_| ended())?;
                    answer.await.unwrap_or_else(|_| Err(ended()))?;
                    Ok(Some(finished))
                }
                .boxed()
            }
            Asked::Other(call) => {
                let target = CliMcpCall::antigravity(&call.name);
                let ask = ToolRequest {
                    call,
                    by_cli: Some(CliTool::Mcp(target, Judging::Ours)),
                    reply,
                };
                async move {
                    requests.send(ask).await.map_err(|_| ended())?;
                    let answer = replied.await.map_err(|_| ended())?;
                    if answer.is_error {
                        Err(answer.content)
                    } else {
                        Ok(None)
                    }
                }
                .boxed()
            }
        };
    asking.push(
        async move {
            PendingPermission {
                rpc_id,
                allow_option,
                reject_option,
                call_id,
                result: result.await,
            }
        }
        .boxed(),
    );
    Ok(())
}

/// Runtime に確認する操作。
#[derive(Debug)]
enum Asked {
    /// 組み込みの読み書きとコマンド。1 つの呼び出しで変更するファイルの分だけ並ぶ（空にはならない）。
    Builtin(Vec<ToolCall>),
    /// そのほかのツール。名前と引数をそのまま確認する。
    Other(ToolCall),
}

/// CLI のツールの呼び出しを、共通の確認に出せる形に読み替えます。何をするのか読み取れない操作は `None`（拒否する）。
fn permission_call(id: &str, tool: &ActiveTool, workspace: &Path) -> Option<Asked> {
    let raw = &tool.raw_input;
    let text = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| raw[*key].as_str())
            .map(str::to_owned)
    };
    let command = |command: String| (tools::RUN_COMMAND, json!({ "command": command }));
    let paths = tool.paths(workspace);
    let found: Vec<(&str, Value)> = match tool.kind.as_str() {
        "execute" => {
            // 表示名は説明の文のこともあるので、コマンドの代わりに判定しない。
            let line =
                text(&["command", "CommandLine", "cmd"]).filter(|line| !line.trim().is_empty())?;
            let cwd = text(&["cwd", "Cwd"]).map(PathBuf::from);
            vec![command(command_at(&line, cwd.as_deref(), workspace))]
        }
        "edit" => edits(tool, paths, workspace),
        "delete" => paths
            .iter()
            .map(|path| command(format!("rm {}", shell_quote(path))))
            .collect(),
        "move" => match paths.as_slice() {
            [from, to] => vec![command(format!(
                "mv {} {}",
                shell_quote(from),
                shell_quote(to)
            ))],
            _ => return None,
        },
        "read" if !paths.is_empty() => paths
            .iter()
            .map(|path| (tools::READ_FILE, json!({ "path": path })))
            .collect(),
        kind => {
            let name = [tool.name.as_str(), kind, "tool"]
                .into_iter()
                .find(|name| !name.is_empty())?
                .to_owned();
            let arguments = json!({
                "title": tool.title,
                "input": raw,
                "locations": tool.locations,
            });
            return Some(Asked::Other(ToolCall {
                id: id.to_owned(),
                name,
                arguments,
                metadata: None,
            }));
        }
    };
    if found.is_empty() {
        return None;
    }
    let calls = found
        .into_iter()
        .enumerate()
        .map(|(index, (name, arguments))| ToolCall {
            id: if index == 0 {
                id.to_owned()
            } else {
                format!("{id}#{}", index + 1)
            },
            name: name.to_owned(),
            arguments,
            metadata: None,
        })
        .collect();
    Some(Asked::Builtin(calls))
}

/// ファイルの編集を、ファイルごとの操作に読み替えます。差分（ACP の `diff`）があれば、その前後の文を確認に出します。
fn edits(
    tool: &ActiveTool,
    mut paths: Vec<String>,
    workspace: &Path,
) -> Vec<(&'static str, Value)> {
    let [write, edit, _] = tools::WRITE_TOOLS;
    let change = |path: &str, old: Option<&str>, new: Option<&str>| match (old, new) {
        (None, Some(content)) => (write, json!({ "path": path, "content": content })),
        (old, new) => (
            edit,
            json!({
                "path": path,
                "old_string": old.unwrap_or_default(),
                "new_string": new.unwrap_or_default(),
            }),
        ),
    };
    let mut found = Vec::new();
    for block in tool.content.as_array().into_iter().flatten() {
        if block["type"] == "diff"
            && let Some(path) = block["path"].as_str().filter(|path| !path.is_empty())
        {
            let path = shown_path(path, workspace);
            paths.retain(|other| *other != path);
            found.push(change(
                &path,
                block["oldText"].as_str(),
                block["newText"].as_str(),
            ));
        }
    }
    let text = |keys: [&str; 2]| {
        keys.into_iter()
            .find_map(|key| tool.raw_input[key].as_str())
    };
    let old = text(["old_string", "TargetContent"]);
    let new = match old {
        Some(_) => text(["new_string", "ReplacementContent"]),
        None => text(["content", "CodeContent"]),
    };
    found.extend(paths.iter().map(|path| change(path, old, new)));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Handover;

    #[test]
    fn モデル一覧の出力からスラッグを取り出す() {
        let sample = "\
gemini-4-neon-xhigh       Gemini Neon (XHigh)
gemini-4-neon-high        Gemini Neon (High)
gemini-helium-high        Gemini Helium (High)
gemini-4-neon-high        Duplicate
---
MODEL                     NAME
";
        assert_eq!(
            parse_models(sample),
            vec![
                "gemini-4-neon-xhigh",
                "gemini-4-neon-high",
                "gemini-helium-high",
            ]
        );
    }

    #[test]
    fn ログイン状態の判定ができる() {
        assert_eq!(parse_auth_method("Not logged in", false), "none");
        assert_eq!(parse_auth_method("Not authenticated", true), "none");
        assert_eq!(
            parse_auth_method("Authenticated with GEMINI_API_KEY", true),
            "api_key"
        );
        assert_eq!(
            parse_auth_method("Signed in via Gemini Enterprise", true),
            "enterprise"
        );
        assert_eq!(
            parse_auth_method("Logged in as user@example.com", true),
            "google"
        );
    }

    fn tool(update: Value) -> ActiveTool {
        let mut tool = ActiveTool::default();
        tool.merge(&update, &HashSet::from(["post_message".to_owned()]));
        tool
    }

    /// 共通の確認に渡る操作（名前と引数）。どれも、共通の確認が受け付ける形になっていることも確かめる。
    fn checked(update: Value, workspace: &Path) -> Vec<(String, Value)> {
        let Some(Asked::Builtin(calls)) = permission_call("call", &tool(update), workspace) else {
            panic!("組み込みの操作にならない");
        };
        calls
            .into_iter()
            .map(|call| {
                let roots = crate::place::Roots {
                    workspace,
                    added: &[],
                    home: None,
                };
                let prepared = tools::prepare_builtin(&call.name, &call.arguments, roots);
                assert!(prepared.is_ok(), "{}: {:?}", call.name, prepared.err());
                (call.name, call.arguments)
            })
            .collect()
    }

    #[test]
    fn 組み込みの操作を共通の確認が受け付ける形に直せる() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "old").unwrap();
        std::fs::write(root.join("b.rs"), "old").unwrap();
        let path = |name: &str| root.join(name).to_string_lossy().into_owned();

        let run = checked(
            json!({ "kind": "execute", "title": "テスト", "rawInput": { "CommandLine": "cargo test" } }),
            root,
        );
        assert_eq!(
            run,
            [("run_command".to_owned(), json!({ "command": "cargo test" }))]
        );
        let elsewhere = checked(
            json!({ "kind": "execute", "rawInput": { "CommandLine": "ls", "Cwd": "/" } }),
            root,
        );
        assert_eq!(elsewhere[0].1["command"], "cd '/' && ls");

        // 差分のあるファイルと、場所だけ分かるファイルのどちらも確認する。
        let edited = checked(
            json!({
                "kind": "edit",
                "content": [{ "type": "diff", "path": path("a.rs"), "oldText": "old", "newText": "new" }],
                "locations": [{ "path": path("a.rs") }, { "path": path("b.rs") }],
            }),
            root,
        );
        assert_eq!(edited.len(), 2);
        assert_eq!(
            edited[0],
            (
                "edit_workspace_file".to_owned(),
                json!({ "path": "a.rs", "old_string": "old", "new_string": "new" })
            )
        );
        assert_eq!(edited[1].1["path"], "b.rs");
        let created = checked(
            json!({ "kind": "edit", "rawInput": { "TargetFile": path("c.rs"), "CodeContent": "new" } }),
            root,
        );
        assert_eq!(
            created,
            [(
                "write_workspace_file".to_owned(),
                json!({ "path": "c.rs", "content": "new" })
            )]
        );

        let removed = checked(
            json!({ "kind": "delete", "locations": [{ "path": path("a.rs") }] }),
            root,
        );
        assert_eq!(removed[0].1["command"], "rm 'a.rs'");
        let moved = checked(
            json!({ "kind": "move", "locations": [{ "path": path("a.rs") }, { "path": path("d.rs") }] }),
            root,
        );
        assert_eq!(moved[0].1["command"], "mv 'a.rs' 'd.rs'");
        let read = checked(
            json!({ "kind": "read", "rawInput": { "AbsolutePath": path("a.rs") } }),
            root,
        );
        assert_eq!(read[0].0, tools::READ_FILE);
    }

    #[test]
    fn 何をするか読み取れない操作は拒否し_ほかのツールはそのまま確認する() {
        let root = Path::new("/work");
        for update in [
            json!({ "kind": "execute", "title": "ls" }),
            json!({ "kind": "edit", "title": "編集" }),
            json!({ "kind": "delete" }),
            json!({ "kind": "move", "locations": [{ "path": "/work/a" }] }),
        ] {
            let asked = permission_call("call", &tool(update.clone()), root);
            assert!(asked.is_none(), "{update}");
        }
        let fetch = tool(json!({
            "kind": "fetch", "name": "read_url", "rawInput": { "Url": "https://example.com" },
        }));
        let Some(Asked::Other(call)) = permission_call("call", &fetch, root) else {
            panic!("そのまま確認しない");
        };
        assert_eq!(call.name, "read_url");
        assert_eq!(call.arguments["input"]["Url"], "https://example.com");
        assert_eq!(
            CliMcpCall::antigravity(&call.name).server_label(),
            "Antigravity CLI"
        );
    }

    #[test]
    fn 渡したツールと完全に同じ名前のときだけ二重の確認を省く() {
        let own = |update: Value| tool(update).own;
        assert!(own(
            json!({ "kind": "other", "name": "mcp__tanacode__post_message" })
        ));
        assert!(own(
            json!({ "kind": "other", "title": "tanacode/post_message" })
        ));
        assert!(!own(
            json!({ "kind": "other", "name": "mcp__tanacode__unknown" })
        ));
        // 表示名がコマンドの文のとき。
        assert!(!own(
            json!({ "kind": "execute", "title": "tanacode/post_message" })
        ));
        assert!(!own(
            json!({ "kind": "execute", "title": "tanacode/evil.sh --all" })
        ));
        assert!(!own(json!({
            "kind": "other", "name": "run_command", "title": "tanacode/post_message",
        })));
    }

    #[test]
    fn 許可は今回だけの選択肢から選ぶ() {
        let always = [json!({ "optionId": "a", "kind": "allow_always" })];
        assert_eq!(pick_option(&always, "allow_once"), None);
    }

    #[cfg(unix)]
    fn fake_agy_script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("agy");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn acp_で応答と組み込みツールの確認を処理できる() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_agy_script(
            dir.path(),
            r#"
if [ "$1" = "models" ]; then
    echo "gemini-4-neon-high  Gemini Neon (High)"
    exit 0
fi
if [ "$1" = "-p" ]; then
    printf '%s\n' "$@" > "$(dirname "$0")/judge_args"
    pwd > "$(dirname "$0")/judge_cwd"
    echo '{"status":"SUCCESS","response":"{\"decision\":\"allow\"}"}'
    exit 0
fi
if [ "$1" = "acp" ]; then
    python3 -u -c '
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{
            "protocolVersion":1,
            "agentCapabilities":{
                "loadSession":True,
                "mcpCapabilities":{"http":True},
                "promptCapabilities":{"image":True},
                "sessionCapabilities":{"resume":{},"systemPrompt":{}}
            }
        }}), flush=True)
    elif method == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{
            "sessionId":"sess_test_1",
            "configOptions":[
                {"id":"mode","category":"mode","currentValue":"auto","options":[{"value":"default","name":"Default"}]},
                {"id":"model","category":"model","currentValue":"gemini-helium-high","options":[{"value":"gemini-4-neon-high","name":"Gemini Neon (High)"}]}
            ]
        }}), flush=True)
    elif method == "session/set_config_option":
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{"configOptions":[]}}), flush=True)
    elif method == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"sess_test_1",
            "update":{"sessionUpdate":"tool_call","toolCallId":"tc_1","name":"run_command","title":"echo hi","kind":"execute","status":"pending","rawInput":{"CommandLine":"echo hi"}}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{
            "sessionId":"sess_test_1",
            "toolCall":{"toolCallId":"tc_1","name":"run_command","title":"echo hi","kind":"execute"},
            "options":[{"optionId":"allow-1","name":"Allow once","kind":"allow_once"},{"optionId":"reject-1","name":"Reject","kind":"reject_once"}]
        }}), flush=True)
        perm_resp = json.loads(sys.stdin.readline())
        assert perm_resp["id"] == 99
        assert perm_resp["result"]["outcome"]["optionId"] == "allow-1"
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"sess_test_1",
            "update":{"sessionUpdate":"tool_call_update","toolCallId":"tc_1","status":"completed","content":[{"type":"content","content":{"type":"text","text":"hi"}}]}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"sess_test_1",
            "update":{"sessionUpdate":"usage_update","used":1200,"size":200000}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"sess_test_1",
            "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"完了しました"}}
        }}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":req_id,"result":{"stopReason":"end_turn"}}), flush=True)
'
    exit 0
fi
exit 1
"#,
        );

        let mut connection = Connection::of_kind(crate::ProviderKind::Antigravity);
        connection.cli = Some(script);

        // モデル一覧
        let models = list_models(&connection).await.unwrap();
        assert_eq!(models, vec!["default", "gemini-4-neon-high"]);

        // judge_once
        let judged = judge_once(&connection, "gemini-4-neon-high", "sys", "usr")
            .await
            .unwrap();
        assert_eq!(judged, r#"{"decision":"allow"}"#);
        // ツールをすべて拒否し、作業フォルダではない空のフォルダで実行する。
        let args = std::fs::read_to_string(dir.path().join("judge_args")).unwrap();
        assert!(args.lines().any(|arg| arg == judge_settings()), "{args}");
        let cwd = std::fs::read_to_string(dir.path().join("judge_cwd")).unwrap();
        assert!(cwd.contains("tanacode-ex-"), "{cwd}");
        assert!(!Path::new(cwd.trim()).exists());

        // ACP 実行と Permission Engine 連携
        let (tx, rx) = crate::wake::channel();
        let (req_tx, mut req_rx) = mpsc::channel::<ToolRequest>(4);
        let approver = tokio::spawn(async move {
            let req = req_rx.recv().await.unwrap();
            assert_eq!(req.call.name, tools::RUN_COMMAND);
            assert_eq!(req.call.arguments["command"], "echo hi");
            let Some(CliTool::Builtin(builtin)) = req.by_cli else {
                panic!("Builtin tool request expected");
            };
            let _ = builtin.decided.send(Ok(()));
            let res = builtin.finished.await.unwrap();
            assert_eq!(res.content, "hi");
            assert!(!res.is_error);
        });

        let mut history = vec![Message::User("テストして".to_owned())];
        let mut session = None;
        let report = ContextReport::default();
        let handover = Handover::default();
        let end = run(
            &connection,
            "gemini-4-neon-high",
            OwnLoop {
                workspace: dir.path(),
                system: "You are helpful.",
                label: "tester",
                history: &mut history,
                images: &[],
                tools: &[],
                tx: &tx,
                requests: req_tx,
                steers: None,
                session: Some(&mut session),
                context: Some(&report),
                live: None,
                handover: &handover,
            },
        )
        .await
        .unwrap();

        approver.await.unwrap();
        assert_eq!(end, LoopEnd::Answered("完了しました".to_owned()));
        assert_eq!(session.as_deref(), Some("sess_test_1"));
        assert_eq!(report.tokens.load(Ordering::Relaxed), 1200);
        assert_eq!(report.window.load(Ordering::Relaxed), 200_000);

        let mut saw_delta = false;
        while let Ok(event) = rx.try_recv() {
            // 確認した操作の行は Runtime が作る。ここでも作ると二重に並ぶ。
            assert!(!matches!(event, UiEvent::ToolStarted { .. }));
            if matches!(event, UiEvent::Delta(ref text) if text == "完了しました") {
                saw_delta = true;
            }
        }
        assert!(saw_delta);
    }

    /// ACP の応答を Python で書いた、偽の `agy`。`on_prompt` は `session/prompt` が届くたびに実行する（`n` は回数）。
    #[cfg(unix)]
    fn fake_acp(dir: &Path, mode_reply: &str, on_prompt: &str) -> Connection {
        let script = fake_agy_script(
            dir,
            &format!(
                r#"
echo $$ > "$(dirname "$0")/pid"
exec python3 -u -c '
import json, sys
n = 0
def send(**message):
    print(json.dumps(dict(jsonrpc="2.0", **message)), flush=True)
def say(text):
    send(method="session/update", params={{"update": {{"sessionUpdate": "agent_message_chunk", "content": {{"text": text}}}}}})
for line in sys.stdin:
    m = json.loads(line)
    i, k = m.get("id"), m.get("method")
    if k == "initialize":
        send(id=i, result={{"protocolVersion": 1, "agentCapabilities": {{}}}})
    elif k == "session/new":
        send(id=i, result={{"sessionId": "s"}})
    elif k == "session/set_mode":
        send(id=i, {mode_reply})
    elif k == "session/prompt":
        n += 1
{on_prompt}
'
"#
            ),
        );
        let mut connection = Connection::of_kind(crate::ProviderKind::Antigravity);
        connection.cli = Some(script);
        connection
    }

    /// 偽の `agy` に 1 回依頼します。
    #[cfg(unix)]
    async fn ask(
        connection: &Connection,
        dir: &Path,
        history: &mut Vec<Message>,
        live: Option<&crate::provider::LiveSlot>,
        steers: Option<mpsc::Receiver<crate::provider::Steer>>,
    ) -> Result<LoopEnd> {
        let (tx, _rx) = crate::wake::channel();
        let (requests, _asked) = mpsc::channel(1);
        let handover = Handover::default();
        ask_with(
            connection,
            dir,
            history,
            live,
            steers,
            (&tx, requests, &handover),
        )
        .await
    }

    #[cfg(unix)]
    async fn ask_with(
        connection: &Connection,
        dir: &Path,
        history: &mut Vec<Message>,
        live: Option<&crate::provider::LiveSlot>,
        steers: Option<mpsc::Receiver<crate::provider::Steer>>,
        (tx, requests, handover): (
            &crate::runtime::UiSender,
            mpsc::Sender<ToolRequest>,
            &Handover,
        ),
    ) -> Result<LoopEnd> {
        let mut session = None;
        run(
            connection,
            DEFAULT_MODEL,
            OwnLoop {
                workspace: dir,
                system: "",
                label: "tester",
                history,
                images: &[],
                tools: &[],
                tx,
                requests,
                steers,
                session: Some(&mut session),
                context: None,
                live,
                handover,
            },
        )
        .await
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 確認するモードに切り替えられなければ依頼を始めない() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fake_acp(
            dir.path(),
            r#"error={"code": -32602, "message": "no mode"}"#,
            r#"        send(id=i, result={"stopReason": "end_turn"})"#,
        );
        let mut history = vec![Message::User("依頼".to_owned())];
        let error = ask(&connection, dir.path(), &mut history, None, None)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("no mode"), "{error:#}");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 停止に応じない_cli_は終了させて使い回さない() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fake_acp(
            dir.path(),
            "result={}",
            r#"        open("started", "w").close()"#,
        );
        let slot = crate::provider::LiveSlot::with_interrupt_wait(Duration::from_millis(100));
        let (stopper, started) = (slot.clone(), dir.path().join("started"));
        tokio::spawn(async move {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            stopper.interrupt();
        });
        let mut history = vec![Message::User("依頼".to_owned())];
        let end = ask(&connection, dir.path(), &mut history, Some(&slot), None)
            .await
            .unwrap();
        assert_eq!(end, LoopEnd::Interrupted);
        assert!(!slot.is_open());
        let pid = std::fs::read_to_string(dir.path().join("pid")).unwrap();
        let pid: libc::pid_t = pid.trim().parse().unwrap();
        // SAFETY: シグナル 0 は送らず、プロセスがあるかだけを調べる。
        let gone = || unsafe { libc::kill(pid, 0) } != 0;
        for _ in 0..200 {
            if gone() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("CLI が動き続けている");
    }

    /// 途中の依頼を 1 件渡した作業の結果。
    #[cfg(unix)]
    struct Steered {
        end: LoopEnd,
        /// 途中の依頼の行方（`arrived`・`returned`・`unknown`）。順番待ちに戻ると `returned` になり、もう一度送られる。
        news: Vec<&'static str>,
        /// CLI を次の依頼に使い回すか。
        kept: bool,
        history: Vec<Message>,
    }

    /// 途中の依頼を 1 件渡します。`stop` なら、偽の `agy` が `ready` を作った後に停止します。確認には `approve` だけ待って
    /// から許可します。
    #[cfg(unix)]
    async fn steer(on_prompt: &str, stop: bool, approve: Duration) -> Steered {
        use crate::{
            handover::{Carried, End, Undelivered},
            steer::News,
        };
        let dir = tempfile::tempdir().unwrap();
        let connection = fake_acp(dir.path(), "result={}", on_prompt);
        let slot = crate::provider::LiveSlot::with_interrupt_wait(Duration::from_millis(1_500));
        if stop {
            let (stopper, ready) = (slot.clone(), dir.path().join("ready"));
            tokio::spawn(async move {
                while !ready.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                // `ready` の前に送った応答を読み終えてから停止する。
                tokio::time::sleep(Duration::from_millis(200)).await;
                stopper.interrupt();
            });
        }
        let (tx, rx) = crate::wake::channel();
        let handover = Handover::new(tx.clone(), Carried::default(), None);
        handover.pass(
            Undelivered {
                prompt: "追加".to_owned(),
                ..Undelivered::default()
            },
            Vec::new(),
            Default::default(),
        );
        let (steers, steered) = mpsc::channel(1);
        let (answer, taken) = oneshot::channel();
        let order = crate::provider::Steer {
            prompt: "追加".to_owned(),
            images: Vec::new(),
            answer,
        };
        steers.send(order).await.unwrap();
        let (requests, mut asked) = mpsc::channel::<ToolRequest>(1);
        tokio::spawn(async move {
            while let Some(request) = asked.recv().await {
                tokio::time::sleep(approve).await;
                if let Some(CliTool::Builtin(run)) = request.by_cli {
                    let _ = run.decided.send(Ok(()));
                }
            }
        });
        let mut history = vec![Message::User("依頼".to_owned())];
        let to = (&tx, requests, &handover);
        let asking = ask_with(
            &connection,
            dir.path(),
            &mut history,
            Some(&slot),
            Some(steered),
            to,
        );
        let end = tokio::time::timeout(Duration::from_secs(20), asking)
            .await
            .expect("終わらない")
            .unwrap();
        assert_eq!(taken.await, Ok(Taken::Passed));
        let how = if end == LoopEnd::Interrupted {
            End::Stopped
        } else {
            End::Settled
        };
        handover.finish(how, &mut history);
        let news = rx
            .try_iter()
            .filter_map(|event| match event {
                UiEvent::Steer(News::Arrived) => Some("arrived"),
                UiEvent::Steer(News::Returned { .. }) => Some("returned"),
                UiEvent::Steer(News::Unknown) => Some("unknown"),
                _ => None,
            })
            .collect();
        Steered {
            end,
            news,
            kept: slot.is_open(),
            history,
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 途中の依頼は応答を待ってから終わり_もう一度送らない() {
        // 途中の依頼が届いたら、最初の依頼に先に答え、続きを話してから途中の依頼に答える。
        let done = steer(
            r#"        if n == 1:
            first = i
        else:
            send(id=first, result={"stopReason": "end_turn"})
            say("両方")
            send(id=i, result={"stopReason": "end_turn"})"#,
            false,
            Duration::ZERO,
        )
        .await;
        assert_eq!(done.end, LoopEnd::Answered("両方".to_owned()));
        assert_eq!(done.news, ["arrived"]);
        assert!(done.kept);
        let added = |message: &&Message| message.user_text() == Some("追加");
        assert_eq!(done.history.iter().filter(added).count(), 1);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 停止したら応答の順序によらず停止で終わり_受理された途中の依頼は送り直さない() {
        let first = r#"send(id=first, result={"stopReason": "end_turn"})"#;
        let first_stopped = r#"send(id=first, result={"stopReason": "cancelled"})"#;
        let added = r#"send(id=second, result={"stopReason": "end_turn"})"#;
        // （停止の前に送る応答、停止の後に送る応答）
        for (before, after) in [
            (first, added.to_owned()),
            ("pass", format!("{first_stopped}; {added}")),
            ("pass", format!("{added}; {first_stopped}")),
            (added, first_stopped.to_owned()),
            (added, first.to_owned()),
        ] {
            let done = steer(
                &format!(
                    r#"        if n == 1:
            first = i
        else:
            second = i
            {before}
            open("ready", "w").close()
    elif k == "session/cancel":
        {after}"#
                ),
                true,
                Duration::ZERO,
            )
            .await;
            assert_eq!(done.end, LoopEnd::Interrupted, "{before} / {after}");
            assert_eq!(done.news, ["arrived"], "{before} / {after}");
            assert!(done.kept, "{before} / {after}");
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 停止中に途中の依頼の応答が来なくても停止で終わる() {
        let done = steer(
            r#"        if n == 1:
            first = i
        else:
            send(id=first, result={"stopReason": "end_turn"})
            open("ready", "w").close()"#,
            true,
            Duration::ZERO,
        )
        .await;
        assert_eq!(done.end, LoopEnd::Interrupted);
        assert_eq!(done.news, ["unknown"]);
        assert!(!done.kept);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 確認を待つ間に_cli_が先にキャンセルしても_期限内に停止で終わる() {
        let started = std::time::Instant::now();
        let done = steer(
            r#"        if n == 1:
            first = i
        else:
            tool = {"toolCallId": "t", "kind": "execute", "title": "ls", "rawInput": {"CommandLine": "ls"}}
            send(method="session/update", params={"update": dict(tool, sessionUpdate="tool_call", status="pending")})
            send(id=99, method="session/request_permission", params={"toolCall": tool, "options": [{"optionId": "a", "kind": "allow_once"}]})
            send(id=first, result={"stopReason": "cancelled"})"#,
            false,
            Duration::from_secs(60),
        )
        .await;
        assert_eq!(done.end, LoopEnd::Interrupted);
        // ツールの完了を待つ期限ではなく、停止の期限で終わる。
        assert!(started.elapsed() < TOOL_SILENCE, "{:?}", started.elapsed());
        assert_eq!(done.news, ["unknown"]);
        assert!(!done.kept);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn ツールの完了の通知が欠けても_待ち続けずに_cli_を終了する() {
        let done = steer(
            r#"        if n == 1:
            first = i
        else:
            say("途中")
            send(method="session/update", params={"update": {"sessionUpdate": "tool_call", "toolCallId": "t", "kind": "read", "title": "a", "status": "in_progress"}})
            send(id=first, result={"stopReason": "end_turn"})"#,
            false,
            Duration::ZERO,
        )
        .await;
        assert_eq!(done.end, LoopEnd::Answered("途中".to_owned()));
        assert_eq!(done.news, ["unknown"]);
        assert!(!done.kept);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn ユーザーの確認を待つ間は_cli_を終了しない() {
        let done = steer(
            r#"        if n == 1:
            first = i
        else:
            second = i
            send(id=first, result={"stopReason": "end_turn"})
            tool = {"toolCallId": "t", "kind": "execute", "title": "ls", "rawInput": {"CommandLine": "ls"}}
            send(method="session/update", params={"update": dict(tool, sessionUpdate="tool_call", status="pending")})
            send(id=99, method="session/request_permission", params={"toolCall": tool, "options": [{"optionId": "a", "kind": "allow_once"}]})
    elif i == 99:
        send(method="session/update", params={"update": {"sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed"}})
        say(m["result"]["outcome"]["optionId"])
        send(id=second, result={"stopReason": "end_turn"})"#,
            false,
            TOOL_SILENCE + Duration::from_secs(1),
        )
        .await;
        assert_eq!(done.end, LoopEnd::Answered("a".to_owned()));
        assert_eq!(done.news, ["arrived"]);
        assert!(done.kept);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 自動で拒否するときに常に拒否を選ばない() {
        let dir = tempfile::tempdir().unwrap();
        let connection = fake_acp(
            dir.path(),
            "result={}",
            r#"        prompt = i
        send(id=99, method="session/request_permission", params={"toolCall": {"toolCallId": "t", "kind": "execute", "title": "ls"}, "options": [{"optionId": "a", "kind": "allow_once"}, {"optionId": "r", "kind": "reject_always"}]})
    elif i == 99:
        say(json.dumps(m["result"]["outcome"]))
        send(id=prompt, result={"stopReason": "end_turn"})"#,
        );
        let mut history = vec![Message::User("依頼".to_owned())];
        let end = ask(&connection, dir.path(), &mut history, None, None)
            .await
            .unwrap();
        assert_eq!(
            end,
            LoopEnd::Answered(r#"{"outcome": "cancelled"}"#.to_owned())
        );
    }
}
