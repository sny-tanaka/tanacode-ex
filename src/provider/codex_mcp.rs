//! Codex CLI の側に登録してある MCP サーバー（`codex mcp add` で足した物・プラグインの物・ChatGPT でつないだコネクタ）を、
//! tanacode-ex の MCP サーバーの 1 つとして使う橋渡し（`Connection::cli_mcp`。接続の設定で入れたときだけ）。
//!
//! 会話を動かす Codex とは別に、MCP のためだけの `codex app-server` を 1 本動かします。モデルの依頼（turn）は 1 度も
//! 出しません。ここから公開の頼み（`mcpServerStatus/list`・`mcpServer/tool/call`・`mcpServer/resource/read`）で一覧を
//! 読んでツールを呼び、手元の MCP サーバー（HTTP）として `McpHub` に見せます。こうすると、
//! - つなぐのもログインを持つのも Codex のまま（tanacode-ex はトークンを読まず、Codex のふりもしない）。
//! - ツールは tanacode-ex のツールとして渡るので、確認・人格の決まり・画面の行・会話の記録は、自前の MCP と同じ道を通る。
//!   Codex の会話の中で直接動かすと、resource を読む内蔵のツールを確認に回せないので、その形は採らない。
//!
//! 起動するフォルダは作業フォルダにしません（取ってきたリポジトリの `.codex` の MCP サーバーを動かさないため）。

use super::{
    cli::{base_command, create_private_dir, keep_tail},
    codex, codex_app, mcp_server,
};
use crate::tools;
use anyhow::{Context, Result, anyhow, bail};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
};

/// あいさつ・会話の始まり・一覧の答えを待つ上限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Codex の側のサーバーがつながるのを待つ上限（過ぎたら、つながった物だけで進む）。
const READY_TIMEOUT: Duration = Duration::from_secs(20);
const READY_POLL: Duration = Duration::from_millis(200);
/// これだけ使わなければ、CLI を止める（次に使うときに起こし直す）。
const IDLE: Duration = Duration::from_secs(30 * 60);
const IDLE_POLL: Duration = Duration::from_secs(60);
/// ChatGPT でつないだコネクタを、Codex がまとめて見せるサーバーの名前。
const APPS_SERVER: &str = "codex_apps";
/// ツールの引数の大きさの上限。
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Codex の側のサーバー（ChatGPT のコネクタは、コネクタごとに 1 つ）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CodexServer {
    /// tanacode-ex での名前（`Codex slack`・`ChatGPT Slack`）。自前のサーバーと取り違えないように、頭に付ける。
    pub name: String,
    /// 橋渡しの URL と合言葉。
    pub url: String,
    pub token: String,
    /// 使えない訳（つながっていない・ログインが要る）。
    pub problem: Option<String>,
}

/// 橋渡しで見せる、1 つのサーバーの中身。
#[derive(Clone, Debug, Default, PartialEq)]
struct Served {
    name: String,
    /// Codex の側での名前（呼ぶときの `server`）。
    server: String,
    tools: Vec<Value>,
    resources: Vec<Value>,
    templates: Vec<Value>,
    problem: Option<String>,
}

/// CLI（場所ごと）の橋渡し。アプリを閉じるまで残し、URL と合言葉を変えない（中の CLI だけを止めたり起こしたりする）。
static BRIDGES: LazyLock<Mutex<HashMap<PathBuf, Arc<Bridge>>>> = LazyLock::new(Mutex::default);

struct Bridge {
    cli: PathBuf,
    port: u16,
    token: String,
    host: tokio::sync::Mutex<Option<Arc<Host>>>,
    /// URL の終わりの字から、見せるサーバー。
    served: Mutex<HashMap<String, Served>>,
}

/// Codex の側の MCP サーバーの一覧を読みます（まだ動いていなければ、MCP のための CLI を起こす）。
pub(crate) async fn servers(cli: &Path) -> Result<Vec<CodexServer>> {
    let bridge = bridge(cli).await?;
    let list = bridge.read().await?;
    let mut served = lock(&bridge.served);
    Ok(list
        .into_iter()
        .map(|server| {
            let key = server.key();
            let found = CodexServer {
                name: server.name.clone(),
                url: format!("http://127.0.0.1:{}/{key}", bridge.port),
                token: bridge.token.clone(),
                problem: server.problem.clone(),
            };
            served.insert(key, server);
            found
        })
        .collect())
}

async fn bridge(cli: &Path) -> Result<Arc<Bridge>> {
    if let Some(bridge) = lock(&BRIDGES).get(cli) {
        return Ok(bridge.clone());
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("Codex の MCP サーバーを渡すためのローカルサーバーを起動できません")?;
    let bridge = Arc::new(Bridge {
        cli: cli.to_path_buf(),
        port: listener.local_addr()?.port(),
        token: format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
        host: tokio::sync::Mutex::default(),
        served: Mutex::default(),
    });
    // 待っている間に、ほかのエージェントが先に作っていたら、そちらを使う。
    let kept = lock(&BRIDGES)
        .entry(cli.to_path_buf())
        .or_insert_with(|| bridge.clone())
        .clone();
    if Arc::ptr_eq(&kept, &bridge) {
        let router = Router::new()
            .route("/{server}", post(handle))
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(bridge);
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
    }
    Ok(kept)
}

impl Bridge {
    /// 動いている CLI。止まっている・設定が変わったなら、起こし直します（呼び出しの途中の古い CLI は、終わるまで残る）。
    async fn host(&self) -> Result<Arc<Host>> {
        let mut slot = self.host.lock().await;
        let stamp = Stamp::of(&self.cli);
        if let Some(host) = slot
            .as_ref()
            .filter(|host| host.alive() && host.stamp == stamp)
        {
            host.touch();
            return Ok(host.clone());
        }
        *slot = None;
        let host = tokio::time::timeout(REQUEST_TIMEOUT, Host::start(&self.cli, stamp))
            .await
            .map_err(|_| anyhow!("Codex CLI（app-server）が応答しません"))??;
        *slot = Some(host.clone());
        drop(slot);
        self.stop_when_idle(&host);
        Ok(host)
    }

    /// 使わないまま `IDLE` たったら、CLI を手放して止めます。
    fn stop_when_idle(&self, host: &Arc<Host>) {
        let host = Arc::downgrade(host);
        let cli = self.cli.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(IDLE_POLL).await;
                let Some(current) = host.upgrade() else {
                    return;
                };
                if !current.idle() {
                    continue;
                }
                let bridge = lock(&BRIDGES).get(&cli).cloned();
                if let Some(bridge) = bridge {
                    let mut slot = bridge.host.lock().await;
                    // 待つ間に使い始めていたら、止めない。
                    if !current.idle() {
                        continue;
                    }
                    if slot
                        .as_ref()
                        .is_some_and(|kept| Arc::ptr_eq(kept, &current))
                    {
                        *slot = None;
                    }
                }
                return;
            }
        });
    }

    /// サーバーがつながるのを待って、一覧を読みます。
    async fn read(&self) -> Result<Vec<Served>> {
        let host = self.host().await?;
        let until = Instant::now() + READY_TIMEOUT;
        loop {
            let list = host.status().await?;
            let starting = list
                .iter()
                .any(|server| server["runtimeStatus"] == "starting");
            if !starting || Instant::now() >= until {
                return Ok(list.iter().flat_map(served).collect());
            }
            tokio::time::sleep(READY_POLL).await;
        }
    }
}

/// `mcpServerStatus/list` の 1 件を、見せるサーバーにします（ChatGPT のコネクタは、コネクタごとに分ける）。
fn served(status: &Value) -> Vec<Served> {
    let server = status["name"].as_str().unwrap_or_default().to_owned();
    let mut tools: Vec<Value> = status["tools"]
        .as_object()
        .map(|tools| tools.values().cloned().collect())
        .unwrap_or_default();
    tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let list = |field: &str| status[field].as_array().cloned().unwrap_or_default();
    if server == APPS_SERVER {
        // コネクタを 1 つもつないでいない（ChatGPT でログインしていない）なら、出さない。
        let mut apps: Vec<Served> = Vec::new();
        for tool in tools {
            let connector = tool["_meta"]["connector_name"].as_str().unwrap_or("Apps");
            let name = format!("ChatGPT {connector}");
            match apps.iter_mut().find(|app| app.name == name) {
                Some(app) => app.tools.push(tool),
                None => apps.push(Served {
                    name,
                    server: server.clone(),
                    tools: vec![tool],
                    ..Served::default()
                }),
            }
        }
        return apps;
    }
    let problem = match status["runtimeStatus"].as_str() {
        Some("connected") => None,
        _ if status["authStatus"] == "notLoggedIn" => {
            Some(crate::locale::text("codex_mcp_needs_login").replace("{server}", &server))
        }
        _ => Some(
            status["toolsError"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| crate::locale::text("codex_mcp_not_connected")),
        ),
    };
    vec![Served {
        name: format!("Codex {server}"),
        server,
        tools,
        resources: list("resources"),
        templates: list("resourceTemplates"),
        problem,
    }]
}

impl Served {
    /// URL の終わりの字。中身が変わったら変わる（`McpHub` が別のサーバーと見て、つなぎ直して一覧を読み直す）。
    fn key(&self) -> String {
        let text = json!([
            self.name,
            self.server,
            self.tools,
            self.resources,
            self.templates
        ]);
        crate::mcp::fingerprint(&text)[..32].to_owned()
    }
}

async fn handle(
    State(bridge): State<Arc<Bridge>>,
    RoutePath(key): RoutePath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(refused) = mcp_server::refused(&headers, &bridge.token) {
        return refused;
    }
    let Some(served) = lock(&bridge.served).get(&key).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = message.get("id").filter(|id| !id.is_null()).cloned();
    let (Some(method), Some(id)) = (message["method"].as_str(), id) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = &message["params"];
    match method {
        "initialize" => {
            let mut capabilities = json!({ "tools": {} });
            if !(served.resources.is_empty() && served.templates.is_empty()) {
                capabilities["resources"] = json!({});
            }
            mcp_server::rpc_result(
                id,
                json!({
                    "protocolVersion": params["protocolVersion"],
                    "capabilities": capabilities,
                    "serverInfo": { "name": served.name, "version": env!("CARGO_PKG_VERSION") },
                }),
            )
        }
        "ping" => mcp_server::rpc_result(id, json!({})),
        "tools/list" => mcp_server::rpc_result(id, json!({ "tools": served.tools })),
        "resources/list" => mcp_server::rpc_result(id, json!({ "resources": served.resources })),
        "resources/templates/list" => {
            mcp_server::rpc_result(id, json!({ "resourceTemplates": served.templates }))
        }
        "tools/call" => {
            // 一覧に無いツールは呼ばせない（一覧に出していない物を、名前だけで動かさない）。
            if !served
                .tools
                .iter()
                .any(|tool| tool["name"] == params["name"])
            {
                return mcp_server::rpc_error(id, -32602, "Unknown tool").into_response();
            }
            let arguments = match &params["arguments"] {
                Value::Null => json!({}),
                arguments => arguments.clone(),
            };
            let call = json!({
                "server": served.server, "tool": params["name"], "arguments": arguments,
            });
            let progress = params["_meta"]["progressToken"].clone();
            mcp_server::answer_later(id, progress, async move {
                bridge
                    .ask("mcpServer/tool/call", call)
                    .await
                    .unwrap_or_else(|error| {
                        json!({
                            "content": [{ "type": "text", "text": format!("{error:#}") }],
                            "isError": true,
                        })
                    })
            })
        }
        "resources/read" => {
            let read = json!({ "server": served.server, "uri": params["uri"] });
            match bridge.ask("mcpServer/resource/read", read).await {
                Ok(result) => mcp_server::rpc_result(id, result),
                Err(error) => {
                    mcp_server::rpc_error(id, -32000, &format!("{error:#}")).into_response()
                }
            }
        }
        _ => mcp_server::rpc_error(id, -32601, "Method not found").into_response(),
    }
}

impl Bridge {
    /// Codex の側のサーバーへの頼みを 1 つ出します。
    async fn ask(&self, method: &str, mut params: Value) -> Result<Value> {
        let host = self.host().await?;
        let _busy = host.busy();
        params["threadId"] = json!(host.thread);
        host.request(method, params).await
    }
}

/// CLI の起動の中身の見分け（CLI の版と、Codex の設定ファイル）。変わったら起こし直す。
#[derive(Debug, PartialEq)]
struct Stamp {
    cli: Option<SystemTime>,
    config: Option<SystemTime>,
}

impl Stamp {
    fn of(cli: &Path) -> Self {
        let modified = |path: &Path| {
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok()
        };
        // テストでは、利用者の `~/.codex` を見ない。
        let home = (!cfg!(test)).then(codex::codex_home).flatten();
        Self {
            cli: modified(cli),
            config: home.and_then(|home| modified(&home.join("config.toml"))),
        }
    }
}

type Answers = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>>;

/// MCP のためだけの `codex app-server`。手放すと、CLI の起こした MCP サーバーごと止まります。
struct Host {
    _group: tools::ProcessGroupGuard,
    _child: tokio::process::Child,
    input: mpsc::UnboundedSender<Value>,
    /// 答えを待っている頼み。CLI が終わったら `None`。
    answers: Answers,
    next_id: AtomicU64,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// 頼みに添える会話（モデルの依頼は出さず、記録も残さない）。
    thread: String,
    stamp: Stamp,
    used: Mutex<Instant>,
    calls: AtomicU64,
}

/// 呼び出しの間の札（この間は、使っていないと見なさない）。
struct Busy<'a>(&'a Host);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.touch();
        self.0.calls.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Host {
    async fn start(cli: &Path, stamp: Stamp) -> Result<Arc<Self>> {
        let dir = work_dir()?;
        let mut command = base_command(cli);
        command
            .arg("app-server")
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(cfg!(not(unix)));
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| anyhow!("Codex CLI（app-server）を起動できません: {error}"))?;
        let group = tools::ProcessGroupGuard::new(&child, cli.as_os_str());
        let stderr = Arc::new(Mutex::new(Vec::new()));
        if let Some(pipe) = child.stderr.take() {
            tokio::spawn(keep_tail(pipe, stderr.clone()));
        }
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            bail!("Codex CLI の入出力を開けません");
        };
        let (input, mut lines) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(message) = lines.recv().await {
                let line = format!("{message}\n");
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    return;
                }
            }
        });
        let answers: Answers = Arc::new(Mutex::new(Some(HashMap::new())));
        tokio::spawn(read_answers(stdout, answers.clone(), input.downgrade()));
        let mut host = Self {
            _group: group,
            _child: child,
            input,
            answers,
            next_id: AtomicU64::new(0),
            stderr,
            thread: String::new(),
            stamp,
            used: Mutex::new(Instant::now()),
            calls: AtomicU64::new(0),
        };
        host.request("initialize", codex_app::client_info()).await?;
        let _ = host
            .input
            .send(json!({ "method": "initialized", "params": {} }));
        let started = host
            .request(
                "thread/start",
                json!({
                    "cwd": dir,
                    // この会話ではモデルを動かさないが、動いても何もできない形にしておく。
                    "sandbox": "read-only",
                    "approvalPolicy": "never",
                    "ephemeral": true,
                    // 利用者の hooks は、利用者の会話のための物なので動かさない。
                    "config": { "features.hooks": false },
                }),
            )
            .await?;
        host.thread = started["thread"]["id"]
            .as_str()
            .context("Codex CLI が会話を開始しませんでした")?
            .to_owned();
        Ok(Arc::new(host))
    }

    fn alive(&self) -> bool {
        lock(&self.answers).is_some() && !self.input.is_closed()
    }

    fn touch(&self) {
        *lock(&self.used) = Instant::now();
    }

    fn busy(&self) -> Busy<'_> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Busy(self)
    }

    fn idle(&self) -> bool {
        self.calls.load(Ordering::Relaxed) == 0 && lock(&self.used).elapsed() >= IDLE
    }

    /// 頼みを出して、答えを待ちます（時間の上限は、呼ぶ側か、Codex の側のサーバーの設定が決める）。
    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, wait) = oneshot::channel();
        match lock(&self.answers).as_mut() {
            Some(answers) => answers.insert(id, answer),
            None => return Err(self.ended()),
        };
        let _ = self
            .input
            .send(json!({ "id": id, "method": method, "params": params }));
        match wait.await {
            Ok(result) => result.map_err(|error| anyhow!("{error}")),
            Err(_) => Err(self.ended()),
        }
    }

    fn ended(&self) -> anyhow::Error {
        let tail = String::from_utf8_lossy(&lock(&self.stderr)).into_owned();
        let tail = tail.trim();
        if tail.is_empty() {
            anyhow!("Codex CLI（app-server）が終了しました")
        } else {
            anyhow!("Codex CLI（app-server）が終了しました: {tail}")
        }
    }

    /// サーバーの一覧（ツール・resources・つながりの様子）。
    async fn status(&self) -> Result<Vec<Value>> {
        let mut list = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let params = json!({ "threadId": self.thread, "detail": "full", "cursor": cursor });
            let page = self.request("mcpServerStatus/list", params);
            let page = tokio::time::timeout(REQUEST_TIMEOUT, page)
                .await
                .map_err(|_| anyhow!("Codex CLI（app-server）が応答しません"))??;
            list.extend(page["data"].as_array().cloned().unwrap_or_default());
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                return Ok(list);
            }
        }
    }
}

/// CLI の出力を読み、答えを待っている頼みに渡します。CLI からの頼み（確認・質問）は断る（確認は tanacode-ex が、ツールを
/// 呼ぶ前に済ませている）。
async fn read_answers(
    stdout: tokio::process::ChildStdout,
    answers: Answers,
    input: mpsc::WeakUnboundedSender<Value>,
) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").is_some() {
            if message.get("id").is_some()
                && let Some(input) = input.upgrade()
            {
                let _ = input.send(codex_app::decline_reply(&message));
            }
            continue;
        }
        let Some(id) = message["id"].as_u64() else {
            continue;
        };
        let waiting = lock(&answers).as_mut().and_then(|list| list.remove(&id));
        if let Some(waiting) = waiting {
            let _ = waiting.send(match message.get("error") {
                Some(error) => Err(error["message"].as_str().unwrap_or_default().to_owned()),
                None => Ok(message["result"].clone()),
            });
        }
    }
    // CLI が終わった。待っている頼みは、口を落として終わらせる。
    *lock(&answers) = None;
}

/// CLI を起こすフォルダ（空のまま使う。作業フォルダの設定を読ませない）。
fn work_dir() -> Result<PathBuf> {
    let base = if cfg!(test) {
        None
    } else {
        crate::settings::data_dir()
    };
    let dir = base
        .unwrap_or_else(std::env::temp_dir)
        .join("tanacode-ex-codex-mcp");
    create_private_dir(&dir).context("Codex の MCP 用のフォルダを作成できません")?;
    Ok(dir)
}
