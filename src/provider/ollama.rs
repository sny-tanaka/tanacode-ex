use super::{ensure_accepted, ensure_success, http};
use crate::runtime::UiSender;
use crate::runtime::{Handover, Message, ToolCall, Turn, UiEvent};
use anyhow::Result;
use futures_util::StreamExt;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const OLLAMA_URL: &str = "http://127.0.0.1:11434";

pub(super) async fn list_models() -> Result<Vec<String>> {
    let response = http::client()?
        .get(format!("{OLLAMA_URL}/api/tags"))
        .timeout(http::LOOKUP_TIMEOUT)
        .send()
        .await
        .map_err(http::failed)?;
    let body: Value = ensure_success(response).await?.json().await?;
    Ok(body["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["name"].as_str().map(str::to_owned))
        .collect())
}

/// モデルのコンテキストの大きさ（`/api/show` の `model_info` の `<アーキテクチャ>.context_length`）。
pub(super) async fn context_length(model: &str) -> Result<Option<usize>> {
    Ok(context_length_of(&show(model).await?))
}

/// 画像を読めるモデルか。答えが無ければ `None`。
pub(super) async fn reads_images(model: &str) -> Option<bool> {
    let show = tokio::time::timeout(super::IMAGE_CHECK_WAIT, show(model)).await;
    show.ok()?.ok().map(|show| !lacks_vision(&show))
}

/// Ollama のふりをするサーバーの URL（モデルの名前ごと）。
#[cfg(test)]
pub(super) static FAKES: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// `/api/show` を聞く先。
fn show_url(_model: &str) -> String {
    #[cfg(test)]
    if let Some((_, url)) = FAKES
        .lock()
        .unwrap()
        .iter()
        .find(|(model, _)| model == _model)
    {
        return format!("{url}/api/show");
    }
    format!("{OLLAMA_URL}/api/show")
}

/// `/api/show` の `capabilities` に、画像（`vision`）が無いか。
fn lacks_vision(show: &Value) -> bool {
    show["capabilities"]
        .as_array()
        .is_some_and(|known| known.iter().all(|name| name != "vision"))
}

/// モデルの説明（`/api/show`）。
async fn show(model: &str) -> Result<Value> {
    let response = http::client()?
        .post(show_url(model))
        .json(&json!({"model": model}))
        .timeout(http::LOOKUP_TIMEOUT)
        .send()
        .await
        .map_err(http::failed)?;
    Ok(ensure_success(response).await?.json().await?)
}

fn context_length_of(show: &Value) -> Option<usize> {
    show["model_info"]
        .as_object()?
        .iter()
        .find(|(key, _)| key.ends_with(".context_length"))
        .and_then(|(_, value)| value.as_u64())
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
}

/// エフォートを `think` の値にします。off は考えさせない（false）、ほかは段階の名前のまま。
fn think(effort: &str) -> Value {
    if effort == super::OLLAMA_THINK_OFF {
        json!(false)
    } else {
        json!(effort)
    }
}

/// `num_ctx` は使うコンテキストの大きさ。送らないと Ollama は小さい既定（数千トークン）で切ってしまいます。
pub(super) async fn stream(
    (model, effort, num_ctx): (&str, Option<&str>, Option<usize>),
    system: &str,
    history: &[Message],
    images: &crate::attachment::RequestImages,
    tools: &[Value],
    (tx, handover): (&UiSender, &Handover),
) -> Result<Turn> {
    let client = http::client()?;
    let mut messages = vec![json!({"role":"system","content":system})];
    // Ollama は PDF を読めないので、PDF はページの画像で受け取る。添えた物は、どのツールの結果にも、その場所で毎回添える。
    let accepts = super::tool_files(crate::ProviderKind::Ollama);
    for m in history {
        match m {
        Message::User(text) | Message::Skill { prompt: text, .. } => messages.push(json!({"role":"user","content":text})),
        Message::Assistant { content, calls } => messages.push(json!({"role":"assistant","content":content,"tool_calls":calls.iter().map(|c|json!({"function":{"name":c.name,"arguments":c.arguments}})).collect::<Vec<_>>()})),
        Message::Tool { name, content, attachments, .. } => {
            let mut tool = json!({"role":"tool","tool_name":name,"content":content});
            let images: Vec<Value> = crate::attachment::files_for(attachments, accepts)
                .iter()
                .filter_map(|file| match file {
                    crate::attachment::ToolFile::Image(image) => Some(json!(image.base64())),
                    crate::attachment::ToolFile::Pdf(_) => None,
                })
                .collect();
            if !images.is_empty() {
                tool["images"] = Value::Array(images);
            }
            messages.push(tool);
        }
    }
    }
    // 1 つの `Message` が 1 つの発言になり、頭に system が付く。
    let placed = images.placed(history, |upto| upto.len() + 1);
    for (at, images) in placed {
        crate::attachment::attach_ollama(&mut messages, Some(at), images);
    }
    let mut body = json!({"model":model,"messages":messages,"tools":tools,"stream":true});
    if let Some(effort) = effort {
        body["think"] = think(effort);
    }
    if let Some(num_ctx) = num_ctx {
        body["options"] = json!({"num_ctx": num_ctx});
    }
    let response = client
        .post(format!("{OLLAMA_URL}/api/chat"))
        .json(&body)
        .send()
        .await
        .map_err(http::failed)?;
    let mut stream = ensure_accepted(response, context_full)
        .await?
        .bytes_stream();
    handover.accepted(history);
    let mut pending = Vec::<u8>::new();
    let mut turn = Turn {
        text: String::new(),
        calls: Vec::new(),
        images: Vec::new(),
    };
    while let Some(bytes) = stream.next().await {
        pending.extend_from_slice(&bytes.map_err(http::failed)?);
        while let Some(pos) = pending.iter().position(|byte| *byte == b'\n') {
            let line = String::from_utf8(pending[..pos].to_vec())?;
            pending.drain(..=pos);
            parse_chunk(line.trim(), &mut turn, tx)?;
        }
    }
    if !pending.is_empty() {
        parse_chunk(String::from_utf8(pending)?.trim(), &mut turn, tx)?;
    }
    Ok(turn)
}

/// コンテキストの超過か。Ollama の失敗は文だけなので、文で見分ける。
fn context_full(error: &Value) -> bool {
    let text = error.as_str().unwrap_or_default().to_ascii_lowercase();
    text.contains("exceed")
        && ["context length", "context size"]
            .iter()
            .any(|size| text.contains(size))
}

fn parse_chunk(line: &str, turn: &mut Turn, tx: &UiSender) -> Result<()> {
    if line.is_empty() {
        return Ok(());
    }
    let value: Value = serde_json::from_str(line)?;
    if let Some(error) = value["error"].as_str() {
        return Err(super::failed_midway(
            &value["error"],
            context_full(&value["error"]),
            error,
        ));
    }
    let message = &value["message"];
    // 考える型のモデルの考え（`message.thinking`）は画面にだけ出す（会話には残さない）。
    if let Some(text) = message["thinking"].as_str().filter(|text| !text.is_empty()) {
        let _ = tx.send(UiEvent::Thinking(text.to_owned()));
    }
    if let Some(text) = message["content"].as_str().filter(|text| !text.is_empty()) {
        turn.text.push_str(text);
        let _ = tx.send(UiEvent::Delta(text.to_owned()));
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        for call in calls {
            let function = &call["function"];
            if let Some(name) = function["name"].as_str() {
                turn.calls.push(ToolCall {
                    id: format!("ollama-{}", Uuid::new_v4()),
                    name: name.to_owned(),
                    arguments: function["arguments"].clone(),
                    metadata: None,
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn モデルの大きさは_model_info_の_context_length_から読む() {
        let show = json!({"model_info":{"general.architecture":"qwen3","qwen3.context_length":40960,"qwen3.block_count":36}});
        assert_eq!(context_length_of(&show), Some(40_960));
        assert_eq!(context_length_of(&json!({"model_info":{}})), None);
        assert_eq!(context_length_of(&json!({})), None);
    }

    #[test]
    fn 画像を読めないモデルは_capabilities_で見分け_無ければ読めるとみなす() {
        assert!(lacks_vision(
            &json!({"capabilities": ["completion", "tools"]})
        ));
        assert!(!lacks_vision(
            &json!({"capabilities": ["completion", "vision"]})
        ));
        assert!(!lacks_vision(&json!({})));
    }

    #[test]
    fn 超過は文で見分ける() {
        assert!(context_full(&json!(
            "the request exceeds the available context size, try increasing it"
        )));
        assert!(!context_full(&json!("model \"x\" not found")));
    }

    #[test]
    fn エフォートは_think_の値にする() {
        assert_eq!(think("off"), json!(false));
        assert_eq!(think("high"), json!("high"));
    }

    #[test]
    fn 考える型のモデルの考えは画面にだけ出す() {
        let (tx, rx) = crate::wake::channel();
        let mut turn = Turn {
            text: String::new(),
            calls: Vec::new(),
            images: Vec::new(),
        };
        parse_chunk(
            r#"{"message":{"role":"assistant","content":"","thinking":"考え"}}"#,
            &mut turn,
            &tx,
        )
        .unwrap();
        drop(tx);
        assert!(turn.text.is_empty());
        assert!(
            matches!(&rx.into_iter().collect::<Vec<_>>()[..], [UiEvent::Thinking(text)] if text == "考え")
        );
    }
}
