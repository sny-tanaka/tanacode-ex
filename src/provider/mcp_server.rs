//! Tool Registry を MCP（Streamable HTTP）で公開する、手元だけのサーバー。
//!
//! 自分でエージェントのループを回す Provider（Claude Code CLI）に、tanacode-ex のツールを使わせるためのものです。
//! ここではツールを実行しません。呼び出しを Runtime に渡して結果を待つだけなので、
//! 引数の確認・利用者への確認（Permission Engine）・実行は、ほかの Provider と同じ道を通ります。
//!
//! 127.0.0.1 の空いているポートで待ち受け、起動のたびに作る合言葉（Bearer トークン）を知らない相手には応えません。

use super::{builtin_tools, cli_mcp};
use crate::{
    runtime::{BuiltinRun, CliTool, Judging, ToolCall, ToolRequest},
    tools::{self, ToolKind, ToolResult},
};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Json, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::post,
};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};

/// Claude Code の設定に書くサーバーの名前。ツールは `mcp__tanacode__<名前>` として見えます。
pub(crate) const SERVER_NAME: &str = "tanacode";
/// 話せる MCP の版。相手がこれ以外を求めたら、先頭の版で応えます。
const PROTOCOL_VERSIONS: [&str; 4] = ["2025-06-18", "2025-11-25", "2025-03-26", "2024-11-05"];
/// 書き込むファイルの中身（最大 5 MB）が JSON で届くので、余裕を持たせる。
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
/// ツールの結果を待つ間、つながっていることを知らせる間隔。
const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// 確認待ちや長いコマンドの間、進んでいることを相手に知らせる間隔。
const PROGRESS_INTERVAL: Duration = Duration::from_secs(20);
/// 結果を丸ごと会話に載せてよい大きさとして相手に伝える値（Tool Registry が返す上限より大きい）。
const MAX_RESULT_CHARS: usize = 200_000;
/// 依頼のターンの外で来たツールの呼び出し（スマホ・claude.ai から来たターンのもの）が、引き取られるのを待つ上限。
/// ふつうは、引き取る・アーカイブした・人が止めた・CLI が閉じた、のどれかで待ちが終わる。上限は、どれも起きずに
/// 待ち続けないための歯止めで、CLI に伝えたツールの時間の上限（`claude_code::TOOL_TIMEOUT_MS`。人の確認を待つ間も
/// 打ち切らない長さ）と同じにする（CLI はそれより先には待たないので、長くしても意味が無い）。
const TOOL_ADOPT_WAIT: Duration = Duration::from_millis(super::claude_code::TOOL_TIMEOUT_MS);
/// 引き取りを待って断ったときの結果の文（エージェントが終わったのではない、と分かるように分ける）。
const ADOPT_REFUSED_PREFIX: &str =
    "スマホ・claude.ai からの依頼が tanacode-ex に引き継がれるのを待っていましたが、";
const ADOPT_REFUSED_SUFFIX: &str = "ため、このツールは実行しませんでした。";

/// CLI が自分で動かすツール（`cli_mcp`）のフックを受ける口。
const HOOK_PATH: &str = "/hook";

/// 動いているサーバー。手放すと止まります。
pub(crate) struct McpServer {
    pub url: String,
    /// CLI が自分で動かすツール（`cli_mcp`）のフックの送り先（`start_for_claude` で起動したときだけ応える）。
    pub hook_url: String,
    pub token: String,
    /// CLI が自分で動かすツールの確認の控え（`start_for_claude` で起動したときだけ）。
    pub approvals: Option<Arc<cli_mcp::Approvals>>,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl McpServer {
    /// ツール呼び出しの渡し先を差し替えます。立ち上げたままの CLI で、依頼ごとに Runtime の受け口が変わるため。
    pub(crate) fn set_requests(&self, requests: mpsc::Sender<ToolRequest>) {
        *self
            .shared
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = requests;
        self.shared.requests_changed.notify_waiters();
    }

    /// 届いたツールの呼び出しを、確認または実行している途中か。
    pub(super) fn busy(&self) -> bool {
        // 数を持っているのは、ここと途中の呼び出しだけ。
        Arc::strong_count(&self.shared.calls) > 1
    }

    /// 立ち上げたままの CLI のサーバーにします。ツールの呼び出しは、`admit`（読み手が書く扱い）が開いていて受け口も
    /// 開いているときだけ今の依頼へ渡し、依頼のターンの外（答えのあと・スマホ・claude.ai から来たターンの引き取り
    /// 待ち）は、開くか断ると決まるまで待たせる（上限 `TOOL_ADOPT_WAIT`）。断ると決まったら、理由の結果で断る。
    pub(crate) fn admit_by(&self, admit: tokio::sync::watch::Receiver<crate::provider::ToolAdmit>) {
        *self
            .shared
            .admit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(admit);
    }
}

/// ツールの呼び出しの行き先。
enum Admitted {
    /// この受け口へ渡す。
    Send(mpsc::Sender<ToolRequest>),
    /// 渡さずに、この結果で断る。
    Refused(ToolResult),
}

/// ツールの呼び出しを渡す受け口を取ります。立ち上げたままの CLI では、依頼のターンが開いて受け口も開くまで待ち、
/// 断ると決まったら（アーカイブした・人が止めた・CLI が閉じた・取っておける量を超えた）、理由の結果を返す。
/// 待つ間は、この呼び出しの見張り（受け口の写し）の見た版を進めながら待つ（変わるまで眠る）。
async fn open_requests(shared: &Shared) -> Admitted {
    use crate::provider::ToolAdmit;
    let until = tokio::time::Instant::now() + TOOL_ADOPT_WAIT;
    let watched = shared
        .admit
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let requests = || {
        shared
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    };
    // 依頼ごとに起こす CLI は、いつも依頼の間（受け口のまま渡す）。
    let Some(mut admit) = watched else {
        return Admitted::Send(requests());
    };
    loop {
        let changed = shared.requests_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let now = *admit.borrow_and_update();
        match now {
            ToolAdmit::Refuse(reason) => return Admitted::Refused(adopt_refused(reason)),
            ToolAdmit::Open => {
                let requests = requests();
                if !requests.is_closed() {
                    return Admitted::Send(requests);
                }
            }
            ToolAdmit::Hold => {}
        }
        tokio::select! {
            () = &mut changed => {}
            changed = admit.changed() => {
                // 見張りの元（CLI の様子）が無くなった。もう引き取られない。
                if changed.is_err() {
                    return Admitted::Refused(adopt_refused(crate::provider::Refusal::Closed));
                }
            }
            () = tokio::time::sleep_until(until) => {
                return Admitted::Refused(ToolResult::error(format!(
                    "{ADOPT_REFUSED_PREFIX}待機時間を過ぎた{ADOPT_REFUSED_SUFFIX}"
                )));
            }
        }
    }
}

/// 引き取りを待って断ったときの結果（理由ごとの文）。
fn adopt_refused(reason: crate::provider::Refusal) -> ToolResult {
    use crate::provider::Refusal;
    let why = match reason {
        Refusal::Archived => "エージェントがアーカイブされた",
        Refusal::Stopped => "エージェントが停止された",
        Refusal::Closed => "CLI が終了した",
        Refusal::Overflow => "引き継ぐまでに保持できる量を超えた",
    };
    ToolResult::error(format!("{ADOPT_REFUSED_PREFIX}{why}{ADOPT_REFUSED_SUFFIX}"))
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Shared {
    token: String,
    tools: Vec<Value>,
    /// 今の依頼の受け口（`set_requests` で差し替える）。
    requests: std::sync::Mutex<mpsc::Sender<ToolRequest>>,
    /// 受け口を差し替えた知らせ（引き取りを待つツールの呼び出しを起こす）。
    requests_changed: tokio::sync::Notify,
    /// 立ち上げたままの CLI の、ツールの呼び出しの扱いの見張り（`admit_by`。無ければ依頼ごとに起こす CLI）。
    admit: std::sync::Mutex<Option<tokio::sync::watch::Receiver<crate::provider::ToolAdmit>>>,
    /// つなぐ接続が、ツールの結果の中で受け取れるファイル（`provider::tool_files` で引いた物）。
    accepts: crate::attachment::Accepts,
    /// CLI が自分で動かすツールの、呼び出しごとの確認の控え（`start_for_claude` で起動したときだけ）。
    approvals: Option<Arc<cli_mcp::Approvals>>,
    /// 途中のツールの呼び出しの印。呼び出しごとに 1 つ複製して持ち、終わると手放す（`McpServer::busy`）。
    calls: Arc<()>,
}

/// サーバーを起動します。`definitions` は Tool Registry の定義、`requests` はツール呼び出しの渡し先、`accepts` は
/// つなぐ接続が受け取れるファイル（`provider::tool_files`）。
pub(crate) async fn start(
    definitions: &[Value],
    requests: mpsc::Sender<ToolRequest>,
    accepts: crate::attachment::Accepts,
) -> Result<McpServer> {
    start_with(definitions, requests, accepts, None).await
}

/// [`start`] と同じサーバーに、Claude Code が自分で動かすツールの確認を受ける口も付けて起動します（`cli_mcp`。フックの口
/// [`HOOK_PATH`] と、許可を聞くツール `cli_mcp::PROMPT_TOOL`）。`allowed` は、確認を通せば使わせるツールです。
pub(crate) async fn start_for_claude(
    definitions: &[Value],
    requests: mpsc::Sender<ToolRequest>,
    accepts: crate::attachment::Accepts,
    allowed: cli_mcp::Allowed,
) -> Result<McpServer> {
    let approvals = Some(Arc::new(cli_mcp::Approvals::new(allowed)));
    start_with(definitions, requests, accepts, approvals).await
}

async fn start_with(
    definitions: &[Value],
    requests: mpsc::Sender<ToolRequest>,
    accepts: crate::attachment::Accepts,
    approvals: Option<Arc<cli_mcp::Approvals>>,
) -> Result<McpServer> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("ツールを渡すためのローカルサーバーを起動できません")?;
    let port = listener.local_addr()?.port();
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut tools = mcp_tools(definitions);
    if approvals.is_some() {
        tools.push(cli_mcp::prompt_tool());
    }
    let shared = Arc::new(Shared {
        token: token.clone(),
        tools,
        requests: std::sync::Mutex::new(requests),
        requests_changed: tokio::sync::Notify::new(),
        admit: std::sync::Mutex::new(None),
        accepts,
        approvals,
        calls: Arc::new(()),
    });
    let router = Router::new()
        .route("/mcp", post(handle))
        .route(HOOK_PATH, post(hook))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .with_state(shared.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(McpServer {
        url: format!("http://127.0.0.1:{port}/mcp"),
        hook_url: format!("http://127.0.0.1:{port}{HOOK_PATH}"),
        token,
        approvals: shared.approvals.clone(),
        shared,
        task,
    })
}

/// Tool Registry の定義（OpenAI の function 形式）を、MCP のツールの形にします。
fn mcp_tools(definitions: &[Value]) -> Vec<Value> {
    definitions
        .iter()
        .filter_map(|definition| {
            let function = &definition["function"];
            let name = function["name"].as_str()?;
            let mut tool = json!({
                "name": name,
                "description": function["description"],
                "inputSchema": function["parameters"],
                "_meta": { "anthropic/maxResultSizeChars": MAX_RESULT_CHARS },
            });
            if matches!(tools::kind_of(name), ToolKind::Read | ToolKind::Search) {
                tool["annotations"] = json!({ "readOnlyHint": true });
            }
            Some(tool)
        })
        .collect()
}

/// 受けない依頼か（ブラウザーのページからの物と、合言葉を知らない物）。
pub(super) fn refused(headers: &HeaderMap, token: &str) -> Option<Response> {
    // ブラウザーのページからの依頼は受けない（合言葉も知らないはずだが、念のため）。
    if headers.contains_key(header::ORIGIN) {
        return Some(StatusCode::FORBIDDEN.into_response());
    }
    (!authorized(headers, token)).then(|| StatusCode::UNAUTHORIZED.into_response())
}

async fn handle(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(refused) = refused(&headers, &shared.token) {
        return refused;
    }
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            rpc_error(Value::Null, -32700, "Parse error"),
        )
            .into_response();
    };
    if !message.is_object() {
        return (
            StatusCode::BAD_REQUEST,
            rpc_error(Value::Null, -32600, "Batch requests are not supported"),
        )
            .into_response();
    }
    let id = message.get("id").filter(|id| !id.is_null()).cloned();
    let (Some(method), Some(id)) = (message["method"].as_str(), id) else {
        // 通知と、こちらへの応答。返すものは無い。
        return StatusCode::ACCEPTED.into_response();
    };
    match method {
        "initialize" => {
            let requested = message["params"]["protocolVersion"].as_str();
            let version = PROTOCOL_VERSIONS
                .into_iter()
                .find(|version| Some(*version) == requested)
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "tanacode-ex", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": shared.tools })),
        "tools/call" if message["params"]["name"] == cli_mcp::PROMPT_TOOL => {
            let Some(approvals) = shared.approvals.clone() else {
                return rpc_error(id, -32602, "Unknown tool").into_response();
            };
            let progress = message["params"]["_meta"]["progressToken"].clone();
            let decided = async move {
                let call = approvals.allowed.of_prompt(&message["params"]["arguments"]);
                let input = message["params"]["arguments"]["input"].clone();
                let answer = match call {
                    cli_mcp::Asked::Ours => cli_mcp::Answer::Allowed,
                    cli_mcp::Asked::Call(call) => {
                        approve(&shared, &approvals, *call, Asking::Prompt).await
                    }
                    cli_mcp::Asked::Unknown => {
                        cli_mcp::Answer::Denied(cli_mcp::NOT_OFFERED.to_owned())
                    }
                };
                json!({
                    "content": [{ "type": "text", "text": cli_mcp::prompt_answer(&answer, input) }],
                    "isError": false,
                })
            };
            answer_later(id, progress, decided)
        }
        "tools/call" => call_tool(shared.clone(), id, &message["params"]),
        _ => rpc_error(id, -32601, "Method not found").into_response(),
    }
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    let Some(given) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return false;
    };
    // 合っている文字数が応答の速さに出ないよう、最後まで比べる。
    given.len() == token.len()
        && given
            .bytes()
            .zip(token.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

pub(super) fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

pub(super) fn rpc_error(id: Value, code: i64, message: &str) -> Json<Value> {
    Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
}

/// 依頼を Runtime に渡します。渡せなければ、断る結果を返します。
async fn send_request(shared: &Shared, request: ToolRequest) -> Result<(), ToolResult> {
    match open_requests(shared).await {
        Admitted::Refused(result) => Err(result),
        Admitted::Send(requests) => requests
            .send(request)
            .await
            .map_err(|_| ToolResult::error("エージェントが終了したため、ツールを実行できません。")),
    }
}

/// Runtime から答えが来ないまま、エージェントが終わったときの結果。
fn ended() -> ToolResult {
    ToolResult::error("エージェントが終了したため、ツールを実行できませんでした。")
}

/// 依頼を Runtime に渡し、結果を待ちます。
async fn ask_runtime(shared: &Shared, call: ToolCall, by_cli: Option<CliTool>) -> ToolResult {
    let _call = shared.calls.clone();
    let (reply, wait) = oneshot::channel();
    let request = ToolRequest {
        call,
        by_cli,
        reply,
    };
    match send_request(shared, request).await {
        Ok(()) => wait.await.unwrap_or_else(|_| ended()),
        Err(refused) => refused,
    }
}

/// CLI がどこから聞いてきたか。
#[derive(Clone, Copy)]
enum Asking {
    /// PreToolUse のフック。`true` なら、表で決まらない物を CLI の分類器に任せてよい。
    Hook(bool),
    /// 許可を聞くツール。
    Prompt,
}

/// CLI の組み込みのツールの呼び出しを、動かしてよいか Runtime に聞きます。通したら、動かし終えるまで控えます。
async fn approve_builtin(
    shared: &Shared,
    approvals: &cli_mcp::Approvals,
    call: ToolCall,
    own_outputs: Vec<std::path::PathBuf>,
    judging: Judging,
) -> Result<(), String> {
    // 任せた物の判定し直しなら、動かし終えるのを待つ口は、任せたときの物をそのまま使う。
    let returned = judging.is_returned();
    let id = call.id.clone();
    let (decided, answer) = oneshot::channel();
    let (finished, wait) = oneshot::channel();
    let (reply, notes) = oneshot::channel();
    let request = ToolRequest {
        call,
        by_cli: Some(CliTool::Builtin(BuiltinRun {
            also: Vec::new(),
            own_outputs,
            note_limit: Some(cli_mcp::MAX_NOTE),
            judging,
            decided,
            finished: wait,
        })),
        reply,
    };
    send_request(shared, request)
        .await
        .map_err(|refused| refused.content)?;
    answer.await.unwrap_or_else(|_| Err(ended().content))?;
    if !returned {
        approvals.run(&id, cli_mcp::Running { finished, notes });
    }
    Ok(())
}

/// CLI が自分で動かすツールの呼び出しを、通してよいか Runtime に聞きます。同じ呼び出し（ID も中身も同じ）を
/// もう聞いていれば、その答えを使います（CLI は、フックと許可を聞くツールの両方で同じ呼び出しを聞いてくる）。
/// CLI の分類器に任せた物が許可を聞くツールへ来たら、判定し直します。分類器が止めた物のほかに、ユーザーの設定の聞く
/// 決まりに当たった物や、続けて止まって聞くことにした物も来るためです。
async fn approve(
    shared: &Shared,
    approvals: &cli_mcp::Approvals,
    call: cli_mcp::Call,
    asking: Asking,
) -> cli_mcp::Answer {
    let judging = match (approvals.answer(&call), asking) {
        (Some(cli_mcp::Answer::Left), Asking::Prompt) => Judging::Returned,
        (Some(answer), _) => return answer,
        (None, Asking::Hook(true)) => Judging::MayLeave(Default::default()),
        (None, _) => Judging::Ours,
    };
    let answer = match call.target.clone() {
        cli_mcp::Target::Builtin(call, own_outputs) => {
            let own_outputs = approvals.outputs(own_outputs);
            approve_builtin(shared, approvals, call, own_outputs, judging.clone()).await
        }
        cli_mcp::Target::Mcp(target) => {
            let asked = Some(CliTool::Mcp(target, judging.clone()));
            let result = ask_runtime(shared, call.tool_call(), asked).await;
            if result.is_error {
                Err(result.content)
            } else {
                Ok(())
            }
        }
    };
    let answer = cli_mcp::Answer::of(answer, &judging);
    let id = call.id.clone();
    approvals.keep(call, answer.clone());
    if let Judging::MayLeave(left) = judging {
        approvals.left(&id, left);
    }
    answer
}

/// Claude Code のフック。使う前（PreToolUse）は、CLI が自分で動かすツールを確認へ回します。ここで答えを返せないとき
/// （HTTP の失敗）は、CLI の側の設定（`onFailure: block`）でツールが止まります。動かし終えた知らせ（PostToolUse・
/// PostToolUseFailure）は Runtime に渡し、添え書きがあれば返します。
async fn hook(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(refused) = refused(&headers, &shared.token) {
        return refused;
    }
    let Some(approvals) = shared.approvals.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(event) = serde_json::from_slice::<Value>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let (sender, receiver) = mpsc::channel::<Bytes>(4);
    tokio::spawn(async move {
        let decided = async {
            match event["hook_event_name"].as_str() {
                Some("PreToolUse") => {}
                Some("PermissionDenied") => return approvals.not_cleared(&event),
                Some("ConfigChange") => return approvals.config_changed(),
                _ => return approvals.finished(&event).await,
            }
            match approvals.allowed.of_hook(&event) {
                // tanacode-ex のツールの確認は、呼び出しを受けたときに Runtime がする。ここでは何も決めない。
                cli_mcp::Asked::Ours => json!({}),
                cli_mcp::Asked::Call(call) => {
                    let asking = Asking::Hook(approvals.may_leave(&event));
                    cli_mcp::hook_answer(&approve(&shared, &approvals, *call, asking).await)
                }
                cli_mcp::Asked::Unknown => {
                    cli_mcp::hook_answer(&cli_mcp::Answer::Denied(cli_mcp::NOT_OFFERED.to_owned()))
                }
            }
        };
        tokio::pin!(decided);
        let mut interval = tokio::time::interval(KEEP_ALIVE);
        interval.tick().await;
        // 人の確認を待つ間は、答えの JSON の前に空白を送ってつないでおく（JSON の頭の空白は読み飛ばされる）。
        let answer = loop {
            tokio::select! {
                answer = &mut decided => break answer,
                _ = interval.tick() => {
                    if sender.send(Bytes::from_static(b" ")).await.is_err() {
                        return;
                    }
                }
            }
        };
        let _ = sender.send(Bytes::from(answer.to_string())).await;
    });
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .map(|bytes| (Ok::<_, Infallible>(bytes), receiver))
    });
    (
        [(header::CONTENT_TYPE, "application/json")],
        axum::body::Body::from_stream(stream),
    )
        .into_response()
}

/// ツールの呼び出しを Runtime に渡し、結果が出るまでつないだまま待ちます。
fn call_tool(shared: Arc<Shared>, id: Value, params: &Value) -> Response {
    let call = builtin_tools::plain(ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: params["name"].as_str().unwrap_or_default().to_owned(),
        arguments: match params.get("arguments") {
            Some(arguments) if arguments.is_object() => arguments.clone(),
            _ => json!({}),
        },
        metadata: None,
    });
    let progress = params["_meta"]["progressToken"].clone();
    answer_later(id, progress, async move {
        let result = ask_runtime(&shared, call, None).await;
        let text = if result.is_error {
            format!("Tool error: {}", result.content)
        } else {
            result.content
        };
        if let Some(approvals) = &shared.approvals {
            approvals.returned(&text);
        }
        let mut content = vec![json!({ "type": "text", "text": text })];
        // 添えたファイルは画像（MCP の `image`）で渡す。PDF は、MCP の結果の PDF を CLI がモデルに渡すかを確かめて
        // いないので、ページの画像（`Role::PdfPage`）と文字で渡す（何を受け取るかは接続の種類で決める）。
        content.extend(
            crate::attachment::images_for_mcp(&result.attachments, shared.accepts)
                .into_iter()
                .map(|image| {
                    json!({ "type": "image", "data": image.base64(), "mimeType": image.media_type })
                }),
        );
        json!({ "content": content, "isError": result.is_error })
    })
}

/// 時間のかかる結果（`result`）を、出るまでつないだまま待って返します。
/// 利用者の確認や長いコマンドで時間がかかるので、すぐに応答を始め（SSE）、待つ間は進んでいることを知らせます。
pub(super) fn answer_later(
    id: Value,
    progress_token: Value,
    result: impl Future<Output = Value> + Send + 'static,
) -> Response {
    let (events, receiver) = mpsc::channel::<Event>(8);
    tokio::spawn(async move {
        tokio::pin!(result);
        let mut ticks = 0_u64;
        let mut interval = tokio::time::interval(PROGRESS_INTERVAL);
        interval.tick().await;
        let result = loop {
            tokio::select! {
                result = &mut result => break result,
                _ = interval.tick() => {
                    if progress_token.is_null() {
                        continue;
                    }
                    ticks += 1;
                    let note = json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/progress",
                        "params": { "progressToken": progress_token, "progress": ticks },
                    });
                    if events.send(message_event(&note)).await.is_err() {
                        // 相手がいなくなった。結果を届ける先も無い。
                        return;
                    }
                }
            }
        };
        let response = json!({ "jsonrpc": "2.0", "id": id, "result": result });
        let _ = events.send(message_event(&response)).await;
    });
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .map(|event| (Ok::<_, Infallible>(event), receiver))
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response()
}

fn message_event(message: &Value) -> Event {
    Event::default().event("message").data(message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 届いた呼び出しに、決めた結果を返す Runtime の代わり。
    fn answer_with(
        result: fn(&ToolCall) -> ToolResult,
    ) -> (mpsc::Sender<ToolRequest>, tokio::task::JoinHandle<()>) {
        let (sender, mut receiver) = mpsc::channel::<ToolRequest>(4);
        let task = tokio::spawn(async move {
            while let Some(request) = receiver.recv().await {
                let _ = request.reply.send(result(&request.call));
            }
        });
        (sender, task)
    }

    async fn post(server: &McpServer, token: &str, body: Value) -> reqwest::Response {
        reqwest::Client::new()
            .post(&server.url)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// SSE の応答から、JSON-RPC の応答（id のあるもの）を取り出す。
    fn rpc_response(sse: &str) -> Value {
        sse.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message.get("id").is_some())
            .expect("応答がありません")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 初期化してツールの一覧を返す() {
        let (requests, _runtime) = answer_with(|_| ToolResult::ok(""));
        let server = start(
            &tools::definitions(&[]),
            requests,
            crate::attachment::Accepts::Images,
        )
        .await
        .unwrap();
        let initialized: Value = post(
            &server,
            &server.token,
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
                "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}
            }}),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(initialized["result"]["protocolVersion"], "2025-03-26");
        assert!(initialized["result"]["capabilities"]["tools"].is_object());

        let notified = post(
            &server,
            &server.token,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await;
        assert_eq!(notified.status(), 202);

        let listed: Value = post(
            &server,
            &server.token,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .await
        .json()
        .await
        .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"read_workspace_file"));
        assert!(names.contains(&"run_command"));
        assert!(!names.contains(&crate::tools::DELEGATE_TOOL));
        let read = &tools[names
            .iter()
            .position(|name| *name == "read_workspace_file")
            .unwrap()];
        assert_eq!(read["inputSchema"]["type"], "object");
        assert_eq!(read["inputSchema"]["required"], json!(["path"]));
        assert_eq!(read["annotations"]["readOnlyHint"], true);
        let run = &tools[names
            .iter()
            .position(|name| *name == "run_command")
            .unwrap()];
        assert!(run.get("annotations").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ツールの呼び出しを_runtime_に渡して結果を返す() {
        let (requests, _runtime) = answer_with(|call| {
            if call.name == "read_workspace_file" {
                ToolResult::ok(format!("中身: {}", call.arguments["path"]))
            } else {
                ToolResult::error("利用者が許可しませんでした。")
            }
        });
        let server = start(
            &tools::definitions(&[]),
            requests,
            crate::attachment::Accepts::Images,
        )
        .await
        .unwrap();
        let read = post(
            &server,
            &server.token,
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
                "name":"read_workspace_file","arguments":{"path":"a.txt"}
            }}),
        )
        .await;
        assert!(
            read.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/event-stream")
        );
        let read = rpc_response(&read.text().await.unwrap());
        assert_eq!(read["id"], 7);
        assert_eq!(read["result"]["isError"], false);
        assert_eq!(read["result"]["content"][0]["text"], "中身: \"a.txt\"");

        let denied = post(
            &server,
            &server.token,
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{
                "name":"run_command","arguments":{"command":"ls"}
            }}),
        )
        .await;
        let denied = rpc_response(&denied.text().await.unwrap());
        assert_eq!(denied["result"]["isError"], true);
        assert_eq!(
            denied["result"]["content"][0]["text"],
            "Tool error: 利用者が許可しませんでした。"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 引き取りを待つ呼び出しは_開けば渡し_前の_cli_の扱いが無くなれば閉じた理由で断り_新しい_cli_の扱いに左右されない()
     {
        use crate::provider::{Admit, ToolAdmit};
        let (requests, _runtime) = answer_with(|_| ToolResult::ok("動いた"));
        let server = start(
            &tools::definitions(&[]),
            requests,
            crate::attachment::Accepts::Images,
        )
        .await
        .unwrap();
        let old = Admit::default();
        server.admit_by(old.watch());
        let call = |id: u64| {
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":"read_workspace_file","arguments":{"path":"a.txt"}
            }})
        };
        // 待たせる間（引き取り待ち）に来た呼び出しは、扱いが開いたら渡す。
        let waiting = tokio::spawn({
            let url = server.url.clone();
            let token = server.token.clone();
            let body = call(1);
            async move {
                reqwest::Client::new()
                    .post(url)
                    .bearer_auth(token)
                    .header("accept", "application/json, text/event-stream")
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap()
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        old.set(ToolAdmit::Open);
        let opened = rpc_response(&waiting.await.unwrap());
        assert_eq!(opened["result"]["content"][0]["text"], "動いた");
        // 前の CLI の扱いのまま待っている呼び出しは、新しい CLI の扱い（別の口）が開いても渡らず、前の CLI の扱いが
        // 無くなったら「CLI が閉じた」で断られる（残らない）。
        old.set(ToolAdmit::Hold);
        let stale = tokio::spawn({
            let url = server.url.clone();
            let token = server.token.clone();
            let body = call(2);
            async move {
                reqwest::Client::new()
                    .post(url)
                    .bearer_auth(token)
                    .header("accept", "application/json, text/event-stream")
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap()
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let new = Admit::default();
        new.set(ToolAdmit::Open);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!stale.is_finished());
        // 前の CLI の扱いの持ち主（読み手とサーバーの見張り）が皆いなくなる。
        drop(old);
        server.admit_by(new.watch());
        let refused = rpc_response(&stale.await.unwrap());
        assert_eq!(refused["result"]["isError"], true);
        let text = refused["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("CLI が終了した"), "{text}");
        assert!(!text.contains("エージェントが終了したため"));
    }

    /// CLI の側のツールの確認で、受け口に届いた物（サーバー・ツール・引数）。届いた順に `answers` で答えます。
    async fn cli_mcp_server(
        answers: Vec<ToolResult>,
    ) -> (
        McpServer,
        Arc<std::sync::Mutex<Vec<(cli_mcp::CliMcpCall, Value)>>>,
    ) {
        let (sender, mut receiver) = mpsc::channel::<ToolRequest>(4);
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = asked.clone();
        tokio::spawn(async move {
            let mut answers = answers.into_iter();
            while let Some(request) = receiver.recv().await {
                let Some(CliTool::Mcp(target, _)) = request.by_cli else {
                    panic!("実行ではなく、確認だけを頼む");
                };
                seen.lock().unwrap().push((target, request.call.arguments));
                let _ = request.reply.send(answers.next().expect("確認が多すぎる"));
            }
        });
        let accepts = crate::provider::tool_files(crate::ProviderKind::Claude);
        let allowed = cli_mcp::Allowed {
            mcp: true,
            ..Default::default()
        };
        let server = start_for_claude(&[], sender, accepts, allowed)
            .await
            .unwrap();
        (server, asked)
    }

    async fn post_hook(server: &McpServer, token: &str, name: &str, id: &str) -> reqwest::Response {
        reqwest::Client::new()
            .post(&server.hook_url)
            .bearer_auth(token)
            .json(&json!({
                "hook_event_name": "PreToolUse", "tool_name": name, "tool_use_id": id,
                "tool_input": { "text": "hi" },
            }))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 組み込みのツールは_確認の答えを待ってから通し_終わりの知らせに添え書きを返す() {
        let (sender, mut receiver) = mpsc::channel::<ToolRequest>(4);
        let runtime = tokio::spawn(async move {
            // 1 回目は通し、結果を受け取ってから添え書きを返す。
            let request = receiver.recv().await.unwrap();
            assert_eq!(request.call.name, "run_command");
            assert_eq!(request.call.arguments["command"], "ls");
            let Some(CliTool::Builtin(run)) = request.by_cli else {
                panic!("組み込みの確認として届く");
            };
            run.decided.send(Ok(())).unwrap();
            let done = run.finished.await.unwrap();
            assert_eq!((done.content.as_str(), done.is_error), ("a.txt", false));
            let _ = request.reply.send(ToolResult::ok("診断が 1 件あります"));
            // 2 回目は断る。
            let request = receiver.recv().await.unwrap();
            let Some(CliTool::Builtin(run)) = request.by_cli else {
                panic!("組み込みの確認として届く");
            };
            run.decided
                .send(Err("人が断りました。".to_owned()))
                .unwrap();
            // 3 回目は通すが、終わりの知らせが来ない。
            let request = receiver.recv().await.unwrap();
            let Some(CliTool::Builtin(run)) = request.by_cli else {
                panic!("組み込みの確認として届く");
            };
            run.decided.send(Ok(())).unwrap();
            run.finished.await.unwrap()
        });
        let allowed = cli_mcp::Allowed {
            builtin: vec!["Bash"],
            mcp: false,
            workspace: "/nowhere".into(),
            config_dir: None,
            auto: None,
        };
        let accepts = crate::provider::tool_files(crate::ProviderKind::Claude);
        let server = start_for_claude(&[], sender, accepts, allowed)
            .await
            .unwrap();
        let hook = async |event: Value| -> Value {
            let sent = reqwest::Client::new()
                .post(&server.hook_url)
                .bearer_auth(&server.token)
                .json(&event);
            sent.send().await.unwrap().json().await.unwrap()
        };
        let event = |kind: &str, id: &str| {
            json!({
                "hook_event_name": kind, "tool_name": "Bash", "tool_use_id": id,
                "tool_input": { "command": "ls" }, "tool_response": { "stdout": "a.txt\n", "stderr": "" },
            })
        };
        let allowed = hook(event("PreToolUse", "t1")).await;
        assert_eq!(allowed["hookSpecificOutput"]["permissionDecision"], "allow");
        let done = hook(event("PostToolUse", "t1")).await;
        assert_eq!(
            done["hookSpecificOutput"],
            json!({ "hookEventName": "PostToolUse", "additionalContext": "診断が 1 件あります" })
        );
        let denied = hook(event("PreToolUse", "t2")).await;
        assert_eq!(
            denied["hookSpecificOutput"]["permissionDecisionReason"],
            "人が断りました。"
        );
        // 使わせていない組み込みと、CLI の側の MCP のツール（使わない接続）は、聞かずに断る。
        for name in ["Write", "mcp__slack__post"] {
            let answer = post_hook(&server, &server.token, name, "t9").await;
            let answer: Value = answer.json().await.unwrap();
            assert_eq!(answer["hookSpecificOutput"]["permissionDecision"], "deny");
        }
        // 終わりの知らせが無くても、CLI の出力の結果で行を閉じる。
        hook(event("PreToolUse", "t3")).await;
        let approvals = server.approvals.as_ref().unwrap();
        approvals.closed("t3", "失敗", true);
        let last = runtime.await.unwrap();
        assert_eq!((last.content.as_str(), last.is_error), ("失敗", true));
    }

    /// 許可を聞くツールに聞いた答え（結果の文を JSON として読んだ物）。
    async fn prompt(server: &McpServer, name: &str, id: &str, text: &str) -> Value {
        let body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": cli_mcp::PROMPT_TOOL, "arguments": {
                "tool_name": name, "tool_use_id": id, "input": { "text": text },
            }},
        });
        let answer = post(server, &server.token, body)
            .await
            .text()
            .await
            .unwrap();
        let text = rpc_response(&answer)["result"]["content"][0]["text"].clone();
        serde_json::from_str(text.as_str().unwrap()).unwrap()
    }

    /// 分類器に任せた物が許可を聞くツールへ来たら、断らずに判定し直す。
    #[tokio::test(flavor = "multi_thread")]
    async fn 任せた_mcp_のツールが許可を聞くツールへ来たら_判定し直す() {
        let (sender, mut receiver) = mpsc::channel::<ToolRequest>(4);
        let runtime = tokio::spawn(async move {
            let mut seen = Vec::new();
            // 任せる → 判定し直して通す → 任せる → 判定し直して断る → フックが来ないまま聞かれた物。
            for answer in [Ok(()), Ok(()), Ok(()), Err("だめ"), Ok(())] {
                let request = receiver.recv().await.unwrap();
                let Some(CliTool::Mcp(_, judging)) = request.by_cli else {
                    panic!("確認だけを頼む");
                };
                seen.push(match &judging {
                    Judging::MayLeave(left) => {
                        left.mark();
                        "任せる"
                    }
                    Judging::Returned => "戻った",
                    Judging::Ours => "自前",
                });
                let _ = request.reply.send(match answer {
                    Ok(()) => ToolResult::ok(""),
                    Err(reason) => ToolResult::error(reason),
                });
            }
            seen
        });
        let allowed = cli_mcp::Allowed {
            mcp: true,
            workspace: "/nowhere".into(),
            auto: Some("任せる MCP の試し".to_owned()),
            ..Default::default()
        };
        let accepts = crate::provider::tool_files(crate::ProviderKind::Claude);
        let server = start_for_claude(&[], sender, accepts, allowed)
            .await
            .unwrap();
        let hook = async |id: &str| -> Value {
            let event = json!({
                "hook_event_name": "PreToolUse", "tool_name": "mcp__slack__post", "tool_use_id": id,
                "tool_input": { "text": "hi" }, "permission_mode": "auto",
            });
            let sent = reqwest::Client::new()
                .post(&server.hook_url)
                .bearer_auth(&server.token)
                .json(&event);
            sent.send().await.unwrap().json().await.unwrap()
        };
        for (id, behavior) in [("t1", "allow"), ("t2", "deny")] {
            // 何も決めずに返すので、CLI の分類器へ進む。
            assert_eq!(hook(id).await, json!({}));
            // 出た答えは覚え、聞かれるたびに判定し直しはしない。
            for _ in 0..2 {
                let answer = prompt(&server, "mcp__slack__post", id, "hi").await;
                assert_eq!(answer["behavior"], behavior);
            }
        }
        let answer = prompt(&server, "mcp__slack__post", "t3", "hi").await;
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(
            runtime.await.unwrap(),
            ["任せる", "戻った", "任せる", "戻った", "自前"]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cli_の側の_mcp_のツールは_フックと許可のツールのどちらから来ても_1_回だけ確認する() {
        let (server, asked) = cli_mcp_server(vec![
            ToolResult::ok(""),
            ToolResult::error("人が断りました。"),
            ToolResult::ok(""),
        ])
        .await;
        let hook = async |name: &str, id: &str| -> Value {
            let answer = post_hook(&server, &server.token, name, id).await;
            assert_eq!(answer.status(), 200);
            answer.json().await.unwrap()
        };
        let allowed = hook("mcp__slack__post", "t1").await;
        assert_eq!(allowed["hookSpecificOutput"]["permissionDecision"], "allow");
        // 同じ呼び出しを許可のツールでも聞かれたら、もう出た答えを返す（確認は 1 回）。
        let same = prompt(&server, "mcp__slack__post", "t1", "hi").await;
        assert_eq!(
            same,
            json!({ "behavior": "allow", "updatedInput": { "text": "hi" } })
        );
        assert_eq!(asked.lock().unwrap().len(), 1);
        assert_eq!(asked.lock().unwrap()[0].0.server, "slack");
        assert_eq!(asked.lock().unwrap()[0].1, json!({ "text": "hi" }));
        assert!(server.approvals.as_ref().unwrap().passed("t1"));
        // 断ったら、訳を添えて止める。
        let denied = hook("mcp__slack__post", "t2").await;
        assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            denied["hookSpecificOutput"]["permissionDecisionReason"],
            "人が断りました。"
        );
        let same = prompt(&server, "mcp__slack__post", "t2", "hi").await;
        assert_eq!(same["behavior"], "deny");
        // 引数が変わっていたら（ほかのフックが書き換えたなど）、変わったあとの中身で聞き直す。
        prompt(&server, "mcp__slack__post", "t1", "bye").await;
        assert_eq!(asked.lock().unwrap().len(), 3);
        assert_eq!(asked.lock().unwrap()[2].1, json!({ "text": "bye" }));
        // tanacode-ex のツールは、呼び出しを受けたときに確認するので、ここでは止めない。
        assert_eq!(hook("mcp__tanacode__run_command", "t3").await, json!({}));
        let ours = prompt(&server, "mcp__tanacode__run_command", "t3", "hi").await;
        assert_eq!(ours["behavior"], "allow");
        // MCP でないツールは、聞かずに断る。
        let other = prompt(&server, "Bash", "t4", "hi").await;
        assert_eq!(other["behavior"], "deny");
        assert_eq!(asked.lock().unwrap().len(), 3);
        // 合言葉の無いフックは受けない。
        let refused = post_hook(&server, "wrong", "mcp__slack__post", "t5").await;
        assert_eq!(refused.status(), 401);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cli_の側の_mcp_を使わないサーバーは_確認の口を持たない() {
        let (sender, _task) = answer_with(|_| ToolResult::ok(""));
        let accepts = crate::provider::tool_files(crate::ProviderKind::Claude);
        let server = start(&[], sender, accepts).await.unwrap();
        assert!(server.approvals.is_none());
        let answer = post_hook(&server, &server.token, "mcp__slack__post", "t1").await;
        assert_eq!(answer.status(), 404);
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let list: Value = post(&server, &server.token, body)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"], json!([]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 合言葉の無い依頼とブラウザーからの依頼は断る() {
        let (requests, _runtime) = answer_with(|_| ToolResult::ok(""));
        let server = start(
            &tools::definitions(&[]),
            requests,
            crate::attachment::Accepts::Images,
        )
        .await
        .unwrap();
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert_eq!(post(&server, "wrong", list.clone()).await.status(), 401);
        let no_token = reqwest::Client::new()
            .post(&server.url)
            .json(&list)
            .send()
            .await
            .unwrap();
        assert_eq!(no_token.status(), 401);
        let from_page = reqwest::Client::new()
            .post(&server.url)
            .bearer_auth(&server.token)
            .header("origin", "https://example.com")
            .json(&list)
            .send()
            .await
            .unwrap();
        assert_eq!(from_page.status(), 403);
        // 待ち受けの GET（サーバーからの通知用）は用意していない。
        let get = reqwest::Client::new()
            .get(&server.url)
            .bearer_auth(&server.token)
            .send()
            .await
            .unwrap();
        assert_eq!(get.status(), 405);
        let unknown: Value = post(
            &server,
            &server.token,
            json!({"jsonrpc":"2.0","id":2,"method":"resources/list"}),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 手放したサーバーは応えない() {
        let (requests, _runtime) = answer_with(|_| ToolResult::ok(""));
        let server = start(
            &tools::definitions(&[]),
            requests,
            crate::attachment::Accepts::Images,
        )
        .await
        .unwrap();
        let url = server.url.clone();
        let token = server.token.clone();
        drop(server);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let result = reqwest::Client::new()
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn 呼び出しの結果を返すまで実行中とみなす() {
        let (requests, mut asked) = mpsc::channel(1);
        let accepts = crate::attachment::Accepts::Images;
        let server = start(&[], requests, accepts).await.unwrap();
        assert!(!server.busy());
        let shared = server.shared.clone();
        let call = ToolCall {
            id: "1".to_owned(),
            name: "post_message".to_owned(),
            arguments: json!({}),
            metadata: None,
        };
        let calling = tokio::spawn(async move { ask_runtime(&shared, call, None).await });
        let request = asked.recv().await.unwrap();
        assert!(server.busy());
        request.reply.send(ToolResult::ok("")).ok().unwrap();
        calling.await.unwrap();
        assert!(!server.busy());
    }
}
