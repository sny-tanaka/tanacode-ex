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
    CliStatus, Connection, ContextReport, LiveProcess, LoopEnd, OwnLoop, Taken, WarmUp,
    cli::{PROBE_TIMEOUT, base_command, compose, find_with_login_shell, keep_tail, shell_quote},
    mcp_server,
};
use crate::{
    handover::Cause,
    runtime::{BuiltinRun, CliTool, Message, ToolCall, ToolRequest, UiEvent},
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

/// 1 回きりの判定用リクエスト（`agy -p ... --output-format json`）。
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
    let mut command = base_command(&cli);
    command
        .arg("-p")
        .arg(&prompt)
        .arg("--output-format")
        .arg("json");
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
                    .await;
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
    .await;
    Ok((session_id, false))
}

/// セッションの設定オプション（モデル・推論レベル・実行モード）を反映します。
async fn apply_session_options(
    io: &mut Io,
    session_id: &str,
    config_options: &Value,
    model: &str,
    effort: Option<&str>,
) {
    // 実行モードは常に default（編集・コマンド実行前に確認を求める）にする。
    if let Some(mode_id) = find_config_id(config_options, "mode", "mode") {
        let _ = io
            .request(
                "session/set_config_option",
                json!({
                    "sessionId": session_id,
                    "configId": mode_id,
                    "value": "default",
                }),
            )
            .await;
    } else {
        let _ = io
            .request(
                "session/set_mode",
                json!({
                    "sessionId": session_id,
                    "modeId": "default",
                }),
            )
            .await;
    }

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
    let outcome = run_turn(&mut live, &session_id, blocks, &mut run).await;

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
            if let (Some(slot), Some(epoch)) = (run.live, live_epoch) {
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
    result: Result<oneshot::Sender<ToolResult>, String>,
}

async fn run_turn(
    live: &mut Live,
    session_id: &str,
    blocks: Vec<Value>,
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

    loop {
        let cancel_sleep = async {
            match cancel_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            message = live.io.next_message() => {
                let Some(message) = message? else {
                    if cancelling {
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
                                &active_tools,
                                &run.requests,
                                &mut asking,
                                &mut pending_rpc_ids,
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
                        handle_session_update(
                            &message["params"]["update"],
                            run.tx,
                            run.context,
                            &mut answer,
                            &mut active_tools,
                            &mut running_builtins,
                        );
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
                    if stop == "cancelled" || cancelling {
                        return Ok(LoopEnd::Interrupted);
                    }
                    return Ok(LoopEnd::Answered(answer));
                }
            }

            Some(decision) = asking.next(), if !asking.is_empty() => {
                pending_rpc_ids.retain(|id| id != &decision.rpc_id);
                let outcome = match decision.result {
                    Ok(finished_tx) => {
                        running_builtins.insert(decision.call_id, finished_tx);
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
                for req_id in pending_rpc_ids.drain(..) {
                    let _ = live
                        .io
                        .reply_result(&req_id, json!({ "outcome": { "outcome": "cancelled" } }))
                        .await;
                }
                let _ = live
                    .io
                    .notify("session/cancel", json!({ "sessionId": session_id }))
                    .await;
            }

            steer = super::next_steer(&mut steers), if steers.is_some() && !cancelling => {
                let steer_blocks = prompt_blocks(&steer.prompt, &steer.images, live.caps.prompt_image);
                let sent = live
                    .io
                    .start_request(
                        "session/prompt",
                        json!({
                            "sessionId": session_id,
                            "prompt": steer_blocks,
                        }),
                    )
                    .await
                    .is_ok();
                let _ = steer.answer.send(if sent { Taken::Passed } else { Taken::NotNow });
            }

            _ = cancel_sleep => {
                return Ok(LoopEnd::Interrupted);
            }
        }
    }
}

async fn watch_interrupt(rx: &mut Option<tokio::sync::watch::Receiver<u64>>) {
    if let Some(rx) = rx
        && rx.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

struct ActiveTool {
    name: String,
    kind: String,
    title: String,
    raw_input: Value,
    is_tanacode_mcp: bool,
}

fn is_tanacode_mcp_tool(name: &str, title: &str) -> bool {
    let prefix = format!("mcp__{}__", mcp_server::SERVER_NAME);
    let slash = format!("{}/", mcp_server::SERVER_NAME);
    name.starts_with(&prefix)
        || name.starts_with(&slash)
        || title.starts_with(&prefix)
        || title.starts_with(&slash)
}

fn handle_session_update(
    update: &Value,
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
        "tool_call" => {
            let Some(id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) else {
                return;
            };
            let name = update["name"].as_str().unwrap_or_default().to_owned();
            let title = update["title"].as_str().unwrap_or_default().to_owned();
            let kind = update["kind"].as_str().unwrap_or("other").to_owned();
            let raw_input = update["rawInput"].clone();
            let is_mcp = is_tanacode_mcp_tool(&name, &title);
            let display_name = if name.is_empty() {
                title.clone()
            } else {
                name.clone()
            };
            active_tools.insert(
                id.to_owned(),
                ActiveTool {
                    name: display_name.clone(),
                    kind: kind.clone(),
                    title: title.clone(),
                    raw_input: raw_input.clone(),
                    is_tanacode_mcp: is_mcp,
                },
            );
            if !is_mcp {
                let _ = tx.send(UiEvent::ToolStarted {
                    id: id.to_owned(),
                    name: display_name.clone(),
                    kind: acp_tool_kind(&kind),
                    summary: if title.is_empty() {
                        tools::summarize(&display_name, &raw_input)
                    } else {
                        title
                    },
                    file: first_location(update),
                    arguments: tools::KeptArguments::of(&display_name, &raw_input),
                });
            }
        }
        "tool_call_update" => {
            let Some(id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) else {
                return;
            };
            if let Some(entry) = active_tools.get_mut(id) {
                if let Some(name) = update["name"].as_str().filter(|s| !s.is_empty()) {
                    entry.name = name.to_owned();
                    entry.is_tanacode_mcp = is_tanacode_mcp_tool(&entry.name, &entry.title);
                }
                if !update["rawInput"].is_null() {
                    entry.raw_input = update["rawInput"].clone();
                }
            }
            let status = update["status"].as_str().unwrap_or_default();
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
                let is_mcp = active_tools
                    .remove(id)
                    .is_some_and(|entry| entry.is_tanacode_mcp);
                if !is_mcp {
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

fn first_location(update: &Value) -> Option<String> {
    update["locations"]
        .as_array()?
        .first()?
        .get("path")?
        .as_str()
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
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

fn pick_option(options: &[Value], preferred_kind: &str, fallback_kind: &str) -> Option<String> {
    options
        .iter()
        .find(|opt| opt["kind"].as_str() == Some(preferred_kind))
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt["kind"].as_str() == Some(fallback_kind))
        })
        .and_then(|opt| opt["optionId"].as_str())
        .map(str::to_owned)
}

async fn handle_permission_request(
    live: &mut Live,
    req_id: &Value,
    params: &Value,
    active_tools: &HashMap<String, ActiveTool>,
    requests: &mpsc::Sender<ToolRequest>,
    asking: &mut FuturesUnordered<BoxFuture<'static, PendingPermission>>,
    pending_rpc_ids: &mut Vec<Value>,
) -> Result<()> {
    let tool_call = &params["toolCall"];
    let call_id = tool_call["toolCallId"]
        .as_str()
        .unwrap_or("permission")
        .to_owned();
    let options = params["options"].as_array().cloned().unwrap_or_default();
    let allow_option = pick_option(&options, "allow_once", "allow_always");
    let reject_option = pick_option(&options, "reject_once", "reject_always");

    let active = active_tools.get(&call_id);
    let name = tool_call["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| active.map(|a| a.name.clone()))
        .unwrap_or_default();
    let title = tool_call["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| active.map(|a| a.title.clone()))
        .unwrap_or_default();
    let kind = tool_call["kind"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| active.map(|a| a.kind.clone()))
        .unwrap_or_else(|| "other".to_owned());
    let raw_input = if !tool_call["rawInput"].is_null() {
        tool_call["rawInput"].clone()
    } else if let Some(active) = active {
        active.raw_input.clone()
    } else {
        json!({})
    };

    // tanacode-ex の MCP サーバーのツールは mcp_server 側で必ず共通 Runtime の確認を通るため、
    // ここでは二重確認を避けて許可を返します。
    if active.is_some_and(|a| a.is_tanacode_mcp) || is_tanacode_mcp_tool(&name, &title) {
        let outcome = match allow_option {
            Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
            None => json!({ "outcome": "cancelled" }),
        };
        return live
            .io
            .reply_result(req_id, json!({ "outcome": outcome }))
            .await;
    }

    let mapped = map_acp_tool_call(&call_id, &name, &title, &kind, &raw_input, tool_call);
    let (decided, answer) = oneshot::channel();
    let (finished, wait) = oneshot::channel();
    let (reply, _notes) = oneshot::channel();
    let ask = ToolRequest {
        call: mapped,
        by_cli: Some(CliTool::Builtin(BuiltinRun {
            also: Vec::new(),
            own_outputs: Vec::new(),
            note_limit: None,
            judging: crate::runtime::Judging::Ours,
            decided,
            finished: wait,
        })),
        reply,
    };
    let requests = requests.clone();
    let rpc_id = req_id.clone();
    pending_rpc_ids.push(req_id.clone());
    asking.push(
        async move {
            let ended =
                || Err("エージェントが終了したため、ツールを実行できませんでした。".to_owned());
            let result = match requests.send(ask).await {
                Ok(()) => answer.await.unwrap_or_else(|_| ended()),
                Err(_) => ended(),
            };
            PendingPermission {
                rpc_id,
                allow_option,
                reject_option,
                call_id,
                result: result.map(|()| finished),
            }
        }
        .boxed(),
    );
    Ok(())
}

/// ACP のツール呼び出し情報を tanacode-ex の `ToolCall` に変換し、共通 Permission Engine で判定できるようにします。
fn map_acp_tool_call(
    id: &str,
    name: &str,
    title: &str,
    kind: &str,
    raw_input: &Value,
    tool_call: &Value,
) -> ToolCall {
    let path = first_location(tool_call).or_else(|| {
        ["path", "TargetFile", "AbsolutePath", "file_path"]
            .into_iter()
            .find_map(|key| raw_input[key].as_str().map(str::to_owned))
    });

    match kind {
        "execute" => {
            let command = ["command", "CommandLine", "cmd"]
                .into_iter()
                .find_map(|key| raw_input[key].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(title);
            ToolCall {
                id: id.to_owned(),
                name: tools::RUN_COMMAND.to_owned(),
                arguments: json!({ "command": command }),
                metadata: None,
            }
        }
        "edit" | "delete" | "move" => {
            let mut args = serde_json::Map::new();
            if let Some(path) = path {
                args.insert("path".to_owned(), json!(path));
            }
            if !title.is_empty() {
                args.insert("summary".to_owned(), json!(title));
            }
            ToolCall {
                id: id.to_owned(),
                name: tools::WRITE_TOOLS[0].to_owned(),
                arguments: Value::Object(args),
                metadata: None,
            }
        }
        "read" => {
            let mut args = serde_json::Map::new();
            if let Some(path) = path {
                args.insert("path".to_owned(), json!(path));
            }
            ToolCall {
                id: id.to_owned(),
                name: tools::READ_FILE.to_owned(),
                arguments: Value::Object(args),
                metadata: None,
            }
        }
        _ => ToolCall {
            id: id.to_owned(),
            name: if name.is_empty() {
                "antigravity_tool".to_owned()
            } else {
                name.to_owned()
            },
            arguments: if raw_input.is_object() {
                raw_input.clone()
            } else {
                json!({ "title": title })
            },
            metadata: None,
        },
    }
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

    #[test]
    fn acp_のツール呼び出しを確認用の形に直せる() {
        let call = map_acp_tool_call(
            "call_1",
            "run_command",
            "Run tests",
            "execute",
            &json!({ "CommandLine": "cargo test" }),
            &json!({}),
        );
        assert_eq!(call.name, tools::RUN_COMMAND);
        assert_eq!(call.arguments["command"], "cargo test");

        let edit = map_acp_tool_call(
            "call_2",
            "write_to_file",
            "Edit main.rs",
            "edit",
            &json!({}),
            &json!({ "locations": [{ "path": "/tmp/main.rs" }] }),
        );
        assert_eq!(edit.name, tools::WRITE_TOOLS[0]);
        assert_eq!(edit.arguments["path"], "/tmp/main.rs");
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
            if matches!(event, UiEvent::Delta(ref text) if text == "完了しました") {
                saw_delta = true;
            }
        }
        assert!(saw_delta);
    }
}
