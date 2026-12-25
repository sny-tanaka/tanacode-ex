//! OpenAI 互換 API（Chat Completions）のアダプター。
//!
//! 接続先の URL を変えるだけで、この形式に対応した各社のサービス（OpenRouter・xAI・Mistral・
//! DeepSeek・Groq など）や、手元のサーバー（LM Studio・llama.cpp・vLLM など）につなげます。

use super::{ensure_accepted, ensure_success, http, sse::parse};
use crate::handover::Cause;
use crate::runtime::UiSender;
use crate::runtime::{Handover, Message, ToolCall, Turn, UiEvent};
use anyhow::Result;
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

fn request(
    client: &Client,
    method: reqwest::Method,
    url: String,
    key: Option<&str>,
) -> reqwest::RequestBuilder {
    let builder = client.request(method, url);
    match key {
        Some(key) => builder.bearer_auth(key),
        None => builder,
    }
}

pub(super) async fn list_models(base_url: &str, key: Option<&str>) -> Result<Vec<String>> {
    let response = request(
        &http::client()?,
        reqwest::Method::GET,
        format!("{base_url}/models"),
        key,
    )
    .timeout(http::LOOKUP_TIMEOUT)
    .send()
    .await
    .map_err(http::failed)?;
    let body: Value = ensure_success(response).await?.json().await?;
    let mut models: Vec<String> = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["id"].as_str().map(str::to_owned))
        .collect();
    models.sort();
    Ok(models)
}

/// モデルのコンテキストの大きさ。`/models` の一覧のうち、そのモデルの項目にサーバーが書いていれば読みます
/// （OpenRouter は `context_length`、vLLM は `max_model_len`、LM Studio などは `max_context_length`）。
pub(super) async fn context_length(
    base_url: &str,
    key: Option<&str>,
    model: &str,
) -> Result<Option<usize>> {
    let response = request(
        &http::client()?,
        reqwest::Method::GET,
        format!("{base_url}/models"),
        key,
    )
    .timeout(http::LOOKUP_TIMEOUT)
    .send()
    .await
    .map_err(http::failed)?;
    let body: Value = ensure_success(response).await?.json().await?;
    Ok(context_length_of(&body, model))
}

fn context_length_of(models: &Value, model: &str) -> Option<usize> {
    let entry = models["data"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"].as_str() == Some(model))?;
    ["context_length", "max_model_len", "max_context_length"]
        .iter()
        .find_map(|field| entry[field].as_u64())
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
}

/// 共通の会話を Chat Completions の messages に直します。
fn messages(system: &str, history: &[Message]) -> Vec<Value> {
    let mut result = vec![json!({"role":"system","content":system})];
    // Chat Completions の接続が PDF を読めるかは決まっていないので、PDF はページの画像で受け取る。添えた物は、どのツールの
    // 結果にも、毎回添える。
    let accepts = super::tool_files(crate::ProviderKind::Compatible);
    // Chat Completions のツールの結果は文しか持てないので、画像はツールの結果が並び終えたあとの user の発言で見せる。
    let mut pending: Vec<Value> = Vec::new();
    let flush = |result: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if !pending.is_empty() {
            result.push(json!({"role":"user","content":std::mem::take(pending)}));
        }
    };
    for message in history {
        match message {
            // ツールの結果の画像のすぐ後ろの依頼は、画像と 1 つの発言にまとめる（user が続くのを断る接続先がある）。
            Message::User(text) | Message::Skill { prompt: text, .. } if !pending.is_empty() => {
                pending.push(json!({"type": "text", "text": text}));
                flush(&mut result, &mut pending);
            }
            Message::User(text) | Message::Skill { prompt: text, .. } => {
                result.push(json!({"role":"user","content":text}))
            }
            Message::Assistant { content, calls } => {
                flush(&mut result, &mut pending);
                let mut assistant = json!({"role":"assistant","content":content});
                if !calls.is_empty() {
                    if content.is_empty() {
                        assistant["content"] = Value::Null;
                    }
                    assistant["tool_calls"] = calls
                        .iter()
                        .map(|call| {
                            json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments.to_string()}})
                        })
                        .collect();
                }
                result.push(assistant);
            }
            Message::Tool {
                id,
                name,
                content,
                attachments,
                ..
            } => {
                result.push(json!({"role":"tool","tool_call_id":id,"content":content}));
                let images: Vec<Value> = crate::attachment::files_for(attachments, accepts)
                    .iter()
                    .filter_map(|file| match file {
                        crate::attachment::ToolFile::Image(image) => Some(
                            json!({"type": "image_url", "image_url": {"url": image.data_url()}}),
                        ),
                        crate::attachment::ToolFile::Pdf(_) => None,
                    })
                    .collect();
                if !images.is_empty() {
                    pending
                        .push(json!({"type": "text", "text": format!("（{name} の結果の画像）")}));
                    pending.extend(images);
                }
            }
        }
    }
    flush(&mut result, &mut pending);
    result
}

/// ツールの結果のすぐ後ろの依頼を断った接続先（URL とモデル）。
static BRIDGED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
/// ツールの結果と依頼の間に挟む応答。
const BRIDGE: &str = "OK.";

fn needs_bridge(base_url: &str, model: &str) -> bool {
    BRIDGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|(url, name)| url == base_url && name == model)
}

fn remember_bridge(base_url: &str, model: &str) {
    if !needs_bridge(base_url, model)
        && let Ok(mut bridged) = BRIDGED.lock()
    {
        bridged.push((base_url.to_owned(), model.to_owned()));
    }
}

/// `messages` の、ツールの結果のすぐ後ろに依頼がある所すべてに、短い応答を挟みます。挟んだかを返します。
fn bridge(messages: &mut Value) -> bool {
    let Some(list) = messages.as_array_mut() else {
        return false;
    };
    let before = list.len();
    let mut last_was_tool = false;
    for message in std::mem::take(list) {
        if last_was_tool && message["role"] == "user" {
            list.push(json!({"role":"assistant","content":BRIDGE}));
        }
        last_was_tool = message["role"] == "tool";
        list.push(message);
    }
    list.len() > before
}

/// コンテキストの超過か。接続先によって知らせ方が違うので、`code`・`type` の決まった値を先に見る。どちらも理由を
/// 表さない接続先（vLLM・OpenRouter・DeepSeek など）だけ、文で見分ける。
fn context_full(error: &Value) -> bool {
    // `metadata.error_type` は OpenRouter（公式の文書の「Errors and Debugging」）。
    let kinds = [
        &error["code"],
        &error["type"],
        &error["metadata"]["error_type"],
    ];
    // `exceed_context_size_error` は llama.cpp のサーバー。
    if kinds
        .iter()
        .any(|kind| **kind == "context_length_exceeded" || **kind == "exceed_context_size_error")
    {
        return true;
    }
    // 応答の途中の失敗では、`code` に HTTP の番号が載ることがある。
    if let Some(status) = error["code"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        && super::cause_of_status(status) == Cause::Elsewhere
    {
        return false;
    }
    let says_nothing = |kind: &Value| match kind.as_str() {
        None => true,
        Some(kind) => ["", "400", "invalid_request_error", "BadRequestError"].contains(&kind),
    };
    if !kinds.into_iter().all(says_nothing) {
        return false;
    }
    let text = error["message"]
        .as_str()
        .or_else(|| error.as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    text.contains("maximum context length") || text.contains("exceeds the available context size")
}

#[derive(Default)]
struct CallParts {
    id: String,
    name: String,
    arguments: String,
}

/// ストリーミングで少しずつ届くツール呼び出しを、番号ごとに組み立てます。
#[derive(Default)]
struct Accumulator {
    calls: BTreeMap<u64, CallParts>,
}

impl Accumulator {
    /// イベントを 1 つ取り込み、文の続きがあれば返します。
    fn push(&mut self, event: &Value) -> Result<Option<String>> {
        let error = &event["error"];
        if let Some(message) = error["message"].as_str().or_else(|| error.as_str()) {
            return Err(super::failed_midway(error, context_full(error), message));
        }
        let delta = &event["choices"][0]["delta"];
        if let Some(calls) = delta["tool_calls"].as_array() {
            for (position, call) in calls.iter().enumerate() {
                let index = call["index"].as_u64().unwrap_or(position as u64);
                let parts = self.calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str().filter(|id| !id.is_empty()) {
                    parts.id = id.to_owned();
                }
                let function = &call["function"];
                if let Some(name) = function["name"].as_str() {
                    parts.name.push_str(name);
                }
                if let Some(arguments) = function["arguments"].as_str() {
                    parts.arguments.push_str(arguments);
                }
            }
        }
        Ok(delta["content"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned))
    }

    fn finish(self) -> Vec<ToolCall> {
        self.calls
            .into_values()
            .filter(|parts| !parts.name.is_empty())
            .map(|parts| ToolCall {
                id: if parts.id.is_empty() {
                    format!("call-{}", Uuid::new_v4())
                } else {
                    parts.id
                },
                name: parts.name,
                // 引数が壊れているときは空にして、ツールの側のエラーとしてモデルに返す。
                arguments: serde_json::from_str(&parts.arguments).unwrap_or_else(|_| json!({})),
                metadata: None,
            })
            .collect()
    }
}

pub(super) async fn stream(
    (base_url, key): (&str, Option<&str>),
    (model, effort): (&str, Option<&str>),
    system: &str,
    history: &[Message],
    images: &crate::attachment::RequestImages,
    tools: &[Value],
    (tx, handover): (&UiSender, &Handover),
) -> Result<Turn> {
    let placed = images.placed(history, |upto| messages(system, upto).len());
    let mut messages = messages(system, history);
    for (at, images) in placed {
        crate::attachment::attach_chat(&mut messages, Some(at), images);
    }
    let mut body = json!({"model":model,"messages":messages,"stream":true});
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    // Chat Completions のエフォート。受け付けない接続先はエラーで返す。
    if let Some(effort) = effort {
        body["reasoning_effort"] = json!(effort);
    }
    // ツールの結果のすぐ後ろの依頼を断る接続先（Mistral の API など）には、間に短い応答を挟んで送る。断られて初めて分かるので、
    // 1 回だけやり直し、通ったらアプリを閉じるまで覚える。
    let mut bridged = needs_bridge(base_url, model);
    if bridged {
        bridge(&mut body["messages"]);
    }
    let response = loop {
        let response = request(
            &http::client()?,
            reqwest::Method::POST,
            format!("{base_url}/chat/completions"),
            key,
        )
        .json(&body)
        .send()
        .await
        .map_err(http::failed)?;
        match ensure_accepted(response, context_full).await {
            Ok(response) => {
                if bridged {
                    remember_bridge(base_url, model);
                }
                break response;
            }
            Err(error) => {
                if bridged
                    || super::cause_of(&error) != Cause::Content
                    || !bridge(&mut body["messages"])
                {
                    return Err(error);
                }
                bridged = true;
            }
        }
    };
    handover.accepted(history);
    let mut accumulator = Accumulator::default();
    let mut turn = parse(response, |event| {
        let mut piece = Turn {
            text: String::new(),
            calls: Vec::new(),
            images: Vec::new(),
        };
        // 考える型のモデルの考え（`reasoning_content`・`reasoning`。接続先しだい）は画面にだけ出す。
        if let Some(text) = reasoning_delta(&event) {
            let _ = tx.send(UiEvent::Thinking(text.to_owned()));
        }
        if let Some(text) = accumulator.push(&event)? {
            let _ = tx.send(UiEvent::Delta(text.clone()));
            piece.text = text;
        }
        Ok(piece)
    })
    .await?;
    turn.calls = accumulator.finish();
    Ok(turn)
}

/// Chat Completions の 1 つの出来事に入っている考えの続き。接続先によって欄の名前が違います。
fn reasoning_delta(event: &Value) -> Option<&str> {
    let delta = &event["choices"][0]["delta"];
    delta["reasoning_content"]
        .as_str()
        .or_else(|| delta["reasoning"].as_str())
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn モデルの大きさは一覧の項目から読む() {
        let models = json!({"data":[
            {"id":"a","context_length":131072},
            {"id":"b","max_model_len":32768},
            {"id":"c","max_context_length":8192},
            {"id":"d"}
        ]});
        assert_eq!(context_length_of(&models, "a"), Some(131_072));
        assert_eq!(context_length_of(&models, "b"), Some(32_768));
        assert_eq!(context_length_of(&models, "c"), Some(8_192));
        assert_eq!(context_length_of(&models, "d"), None);
        assert_eq!(context_length_of(&models, "missing"), None);
    }

    #[test]
    fn ツールの結果の画像は_結果が並び終えたあとの_user_の発言で見せる() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nxx").unwrap();
        let call = |id: &str| ToolCall {
            id: id.to_owned(),
            name: "browser_screenshot".to_owned(),
            arguments: json!({}),
            metadata: None,
        };
        let mut history = vec![
            Message::User("撮って".to_owned()),
            Message::Assistant {
                content: String::new(),
                calls: vec![call("1"), call("2")],
            },
            Message::Tool {
                id: "1".to_owned(),
                name: "browser_screenshot".to_owned(),
                content: "撮りました".to_owned(),
                is_error: false,
                attachments: vec![crate::attachment::Attached::new(
                    path,
                    crate::attachment::Role::Image,
                )],
            },
            Message::Tool {
                id: "2".to_owned(),
                name: "browser_get_text".to_owned(),
                content: "本文".to_owned(),
                is_error: false,
                attachments: Vec::new(),
            },
        ];
        let shape = |history: &[Message]| super::messages("sys", history);
        let messages = shape(&history);
        let roles: Vec<_> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(
            roles,
            ["system", "user", "assistant", "tool", "tool", "user"]
        );
        assert_eq!(messages[5]["content"][1]["type"], "image_url");
        assert!(
            messages[5]["content"][1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        // すぐ後ろに依頼が続けば、user を 2 つ並べず 1 つの発言にまとめる。その依頼に添えた画像も同じ発言に付ける。
        history.push(Message::User("途中の追加".to_owned()));
        let image = crate::attachment::Image {
            name: "b.png".to_owned(),
            media_type: "image/png",
            data: b"\x89PNG\r\n\x1a\n".to_vec(),
        };
        let images = crate::attachment::RequestImages::new(history.len() - 1, vec![image]);
        let mut joined = shape(&history);
        assert_eq!(joined.len(), 6);
        for (at, images) in images.placed(&history, |upto| shape(upto).len()) {
            crate::attachment::attach_chat(&mut joined, Some(at), images);
        }
        let parts = joined[5]["content"].as_array().unwrap();
        let kinds: Vec<_> = parts
            .iter()
            .map(|part| part["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["text", "image_url", "text", "image_url"]);
        assert_eq!(parts[2]["text"], "途中の追加");
    }

    #[test]
    fn 会話を_chat_completions_の形に直す() {
        let history = vec![
            Message::User("一覧を見て".to_owned()),
            Message::Assistant {
                content: String::new(),
                calls: vec![ToolCall {
                    id: "call_1".to_owned(),
                    name: "list_workspace_files".to_owned(),
                    arguments: json!({"path": ""}),
                    metadata: None,
                }],
            },
            Message::Tool {
                id: "call_1".to_owned(),
                name: "list_workspace_files".to_owned(),
                content: "src/".to_owned(),
                is_error: false,
                attachments: Vec::new(),
            },
            Message::Assistant {
                content: "src があります。".to_owned(),
                calls: Vec::new(),
            },
        ];
        let result = messages("system", &history);
        assert_eq!(result.len(), 5);
        assert_eq!(result[0], json!({"role":"system","content":"system"}));
        assert_eq!(result[1], json!({"role":"user","content":"一覧を見て"}));
        assert_eq!(result[2]["content"], Value::Null);
        assert_eq!(result[2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(result[2]["tool_calls"][0]["type"], "function");
        assert_eq!(
            result[2]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":""}"#
        );
        assert_eq!(
            result[3],
            json!({"role":"tool","tool_call_id":"call_1","content":"src/"})
        );
        assert_eq!(
            result[4],
            json!({"role":"assistant","content":"src があります。"})
        );
    }

    #[test]
    fn 超過は_code_と_type_を先に見て_理由の無い接続先だけ文で見分ける() {
        const FULL: &str = "This model's maximum context length is 8192 tokens.";
        for error in [
            json!({ "message": "x", "code": "context_length_exceeded" }),
            json!({ "message": "x", "code": 400, "type": "exceed_context_size_error" }),
            json!({ "message": "x", "code": 400,
                "metadata": { "error_type": "context_length_exceeded" } }),
            json!({ "message": FULL, "code": 400, "type": "BadRequestError" }),
            json!({ "message": FULL, "code": "invalid_request_error", "type": "invalid_request_error" }),
            json!(FULL),
        ] {
            assert!(context_full(&error), "{error}");
        }
        for error in [
            json!({ "message": "bad reasoning_effort", "code": 400 }),
            json!({ "message": FULL, "code": 429 }),
            json!({ "message": FULL, "code": 400,
                "metadata": { "error_type": "max_tokens_exceeded" } }),
            json!({ "message": FULL, "code": "rate_limit_exceeded" }),
            json!({ "message": FULL, "type": "authentication_error" }),
            Value::Null,
        ] {
            assert!(!context_full(&error), "{error}");
        }
        // 応答の途中で届いた失敗でも、型で知らせる。
        let event = json!({ "error": { "message": "x", "code": "context_length_exceeded" } });
        let failed = Accumulator::default().push(&event).unwrap_err();
        assert_eq!(crate::provider::cause_of(&failed), Cause::ContextFull);
        assert_eq!(failed.to_string(), "x");
    }

    #[test]
    fn 分かれて届くツール呼び出しを組み立てる() {
        let mut accumulator = Accumulator::default();
        let events = [
            json!({"choices":[{"delta":{"role":"assistant","content":"見ます"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read_workspace_file","arguments":""}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","function":{"name":"run_command","arguments":"{\"command\":\"ls\"}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"total_tokens":10}}),
        ];
        let mut text = String::new();
        for event in &events {
            if let Some(delta) = accumulator.push(event).unwrap() {
                text.push_str(&delta);
            }
        }
        assert_eq!(text, "見ます");
        let calls = accumulator.finish();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call_a");
        assert_eq!(calls[0].name, "read_workspace_file");
        assert_eq!(calls[0].arguments, json!({"path": "a.rs"}));
        assert_eq!(calls[1].id, "call_b");
        assert_eq!(calls[1].arguments, json!({"command": "ls"}));
    }

    #[test]
    fn 壊れた引数と無い識別子を補う() {
        let mut accumulator = Accumulator::default();
        accumulator
            .push(&json!({"choices":[{"delta":{"tool_calls":[{"function":{"name":"run_command","arguments":"{\"command\":"}}]}}]}))
            .unwrap();
        let calls = accumulator.finish();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].id.starts_with("call-"));
        assert_eq!(calls[0].arguments, json!({}));
    }

    #[test]
    fn ストリームの途中のエラーを返す() {
        let mut accumulator = Accumulator::default();
        let error = accumulator
            .push(&json!({"error":{"message":"rate limit exceeded"}}))
            .unwrap_err();
        assert_eq!(error.to_string(), "rate limit exceeded");
    }

    #[test]
    fn 考えの続きは接続先ごとの欄から読む() {
        let chunk = |key: &str| json!({"choices":[{"delta":{key: "考え"}}]});
        assert_eq!(reasoning_delta(&chunk("reasoning_content")), Some("考え"));
        assert_eq!(reasoning_delta(&chunk("reasoning")), Some("考え"));
        assert_eq!(reasoning_delta(&chunk("content")), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 流れてきた考えは本文に混ぜず_画面にだけ出す() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            // 依頼の頭と本文を読み終えてから答える。
            let mut buffer = Vec::new();
            loop {
                let mut chunk = [0_u8; 4096];
                let read = socket.read(&mut chunk).await.unwrap();
                buffer.extend_from_slice(&chunk[..read]);
                let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buffer[..end]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map(|value| value.trim().parse().unwrap())
                    .unwrap_or(0);
                if buffer.len() >= end + 4 + length {
                    break;
                }
            }
            let mut payload = String::new();
            for event in [
                json!({"choices":[{"delta":{"reasoning_content":"まず考える。"}}]}),
                json!({"choices":[{"delta":{"reasoning":"続けて考える。"}}]}),
                json!({"choices":[{"delta":{"content":"答え"}}]}),
            ] {
                payload.push_str(&format!("data: {event}\n\n"));
            }
            payload.push_str("data: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        });
        let (tx, rx) = crate::wake::channel();
        let turn = stream(
            (&base_url, None),
            ("model", None),
            "system",
            &[Message::User("こんにちは".to_owned())],
            &Default::default(),
            &[],
            (&tx, &Handover::default()),
        )
        .await
        .unwrap();
        drop(tx);
        assert_eq!(turn.text, "答え");
        let thinking: String = rx
            .into_iter()
            .filter_map(|event| match event {
                UiEvent::Thinking(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(thinking, "まず考える。続けて考える。");
    }
}
