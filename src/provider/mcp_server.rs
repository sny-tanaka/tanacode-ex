//! Tool Registry を MCP（Streamable HTTP）で公開する、手元だけのサーバー。
//!
//! 自分でエージェントのループを回す Provider（Claude Code CLI）に、tanacode-ex のツールを使わせるためのものです。
//! ここではツールを実行しません。呼び出しを Runtime に渡して結果を待つだけなので、
//! 引数の確認・利用者への確認（Permission Engine）・実行は、ほかの Provider と同じ道を通ります。
//!
//! 127.0.0.1 の空いているポートで待ち受け、起動のたびに作る合言葉（Bearer トークン）を知らない相手には応えません。

use crate::{
    runtime::{ToolCall, ToolRequest},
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
    "スマホ・claude.ai からの依頼が tanacode-ex に引き取られるのを待っていましたが、";
const ADOPT_REFUSED_SUFFIX: &str = "ため、このツールは実行しませんでした。";

/// 動いているサーバー。手放すと止まります。
pub(crate) struct McpServer {
    pub url: String,
    pub token: String,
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
                    "{ADOPT_REFUSED_PREFIX}待てる時間を過ぎた{ADOPT_REFUSED_SUFFIX}"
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
        Refusal::Stopped => "人がエージェントを止めた",
        Refusal::Closed => "CLI が閉じた",
        Refusal::Overflow => "引き取るまでに取っておける量を超えた",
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
}

/// サーバーを起動します。`definitions` は Tool Registry の定義、`requests` はツール呼び出しの渡し先、`accepts` は
/// つなぐ接続が受け取れるファイル（`provider::tool_files`）。
pub(crate) async fn start(
    definitions: &[Value],
    requests: mpsc::Sender<ToolRequest>,
    accepts: crate::attachment::Accepts,
) -> Result<McpServer> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("ツールを渡すための手元のサーバーを起動できません")?;
    let port = listener.local_addr()?.port();
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let shared = Arc::new(Shared {
        token: token.clone(),
        tools: mcp_tools(definitions),
        requests: std::sync::Mutex::new(requests),
        requests_changed: tokio::sync::Notify::new(),
        admit: std::sync::Mutex::new(None),
        accepts,
    });
    let router = Router::new()
        .route("/mcp", post(handle))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .with_state(shared.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(McpServer {
        url: format!("http://127.0.0.1:{port}/mcp"),
        token,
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

async fn handle(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    // ブラウザーのページからの依頼は受けない（合言葉も知らないはずだが、念のため）。
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !authorized(&headers, &shared.token) {
        return StatusCode::UNAUTHORIZED.into_response();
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

fn rpc_result(id: Value, result: Value) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Json<Value> {
    Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
}

/// ツールの呼び出しを Runtime に渡し、結果が出るまでつないだまま待ちます。
/// 利用者の確認や長いコマンドで時間がかかるので、すぐに応答を始め（SSE）、待つ間は進んでいることを知らせます。
fn call_tool(shared: Arc<Shared>, id: Value, params: &Value) -> Response {
    let call = ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name: params["name"].as_str().unwrap_or_default().to_owned(),
        arguments: match params.get("arguments") {
            Some(arguments) if arguments.is_object() => arguments.clone(),
            _ => json!({}),
        },
        metadata: None,
    };
    let progress_token = params["_meta"]["progressToken"].clone();
    let accepts = shared.accepts;
    let (events, receiver) = mpsc::channel::<Event>(8);
    tokio::spawn(async move {
        let (reply, mut wait) = oneshot::channel();
        let sent =
            match open_requests(&shared).await {
                Admitted::Refused(result) => Err(result),
                Admitted::Send(requests) => requests
                    .send(ToolRequest { call, reply })
                    .await
                    .map_err(|_| {
                        ToolResult::error("エージェントが終了したため、ツールを実行できません。")
                    }),
            };
        let result = if let Err(refused) = sent {
            refused
        } else {
            let mut ticks = 0_u64;
            let mut interval = tokio::time::interval(PROGRESS_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    result = &mut wait => {
                        break result.unwrap_or_else(|_| {
                            ToolResult::error("エージェントが終了したため、ツールを実行できませんでした。")
                        });
                    }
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
            }
        };
        let text = if result.is_error {
            format!("Tool error: {}", result.content)
        } else {
            result.content
        };
        let mut content = vec![json!({ "type": "text", "text": text })];
        // 添えたファイルは画像（MCP の `image`）で渡す。PDF は、MCP の結果の PDF を CLI がモデルに渡すかを確かめて
        // いないので、ページの画像（`Role::PdfPage`）と文字で渡す（何を受け取るかは接続の種類で決める）。
        content.extend(
            crate::attachment::images_for_mcp(&result.attachments, accepts)
                .into_iter()
                .map(|image| {
                    json!({ "type": "image", "data": image.base64(), "mimeType": image.media_type })
                }),
        );
        let response = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": content,
                "isError": result.is_error,
            },
        });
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
        assert!(text.contains("CLI が閉じた"), "{text}");
        assert!(!text.contains("エージェントが終了したため"));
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
}
