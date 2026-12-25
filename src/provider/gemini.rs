use super::{ensure_accepted, ensure_success, http, sse::parse};
use crate::attachment::ToolFile;
use crate::runtime::UiSender;
use crate::runtime::{Handover, Message, ToolCall, Turn, UiEvent};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn list_models(key: &str) -> Result<Vec<String>> {
    let response = http::client()?
        .get("https://generativelanguage.googleapis.com/v1beta/models")
        .header("x-goog-api-key", key)
        .timeout(http::LOOKUP_TIMEOUT)
        .send()
        .await
        .map_err(http::failed)?;
    let body: Value = ensure_success(response).await?.json().await?;
    Ok(body["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "generateContent"))
        })
        .filter_map(|m| m["name"].as_str().map(str::to_owned))
        .collect())
}

/// モデルの入力の上限（`models/{model}` の `inputTokenLimit`）。
pub(super) async fn context_length(key: &str, model: &str) -> Result<Option<usize>> {
    let name = if model.starts_with("models/") {
        model.to_owned()
    } else {
        format!("models/{model}")
    };
    let response = http::client()?
        .get(format!(
            "https://generativelanguage.googleapis.com/v1beta/{name}"
        ))
        .header("x-goog-api-key", key)
        .timeout(http::LOOKUP_TIMEOUT)
        .send()
        .await
        .map_err(http::failed)?;
    let body: Value = ensure_success(response).await?.json().await?;
    Ok(body["inputTokenLimit"]
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0))
}

/// 部分の文を出します。考えの要約（`thought`）は画面にだけ出し、本文（会話に残す）には入れません。
fn part_text(part: &Value, turn: &mut Turn, tx: &UiSender) {
    let Some(text) = part["text"].as_str().filter(|text| !text.is_empty()) else {
        return;
    };
    if part["thought"] == true {
        let _ = tx.send(UiEvent::Thinking(text.to_owned()));
    } else {
        turn.text.push_str(text);
        let _ = tx.send(UiEvent::Delta(text.to_owned()));
    }
}

/// エフォートがあれば `generationConfig.thinkingConfig.thinkingLevel` に入れます（無ければモデルの既定）。
fn with_thinking_level(body: &mut Value, effort: Option<&str>) {
    if let Some(effort) = effort {
        body["generationConfig"]["thinkingConfig"]["thinkingLevel"] = json!(effort);
    }
}

/// コンテキストの超過か。Gemini は超過もほかの誤りと同じ `INVALID_ARGUMENT` で返すので、文で見分ける。
fn context_full(error: &Value) -> bool {
    let text = error["message"].as_str().unwrap_or_default();
    error["status"] == "INVALID_ARGUMENT"
        && text.contains("input token count")
        && text.contains("exceeds the maximum number of tokens")
}

pub(super) async fn stream(
    (model, effort): (&str, Option<&str>),
    (key, builtins): (&str, super::Builtins),
    system: &str,
    history: &[Message],
    images: &crate::attachment::RequestImages,
    tools: &[Value],
    (tx, handover): (&UiSender, &Handover),
) -> Result<Turn> {
    let model = model.strip_prefix("models/").unwrap_or(model);
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent?alt=sse",
        model
    );
    let gemini_tools: Vec<Value> = tools
        .iter()
        .map(|t| json!({"name":t["function"]["name"],"description":t["function"]["description"],"parameters":gemini_schema(&t["function"]["parameters"])}))
        .collect();
    let placed = images.placed(history, |upto| contents(upto).len());
    let mut contents = contents(history);
    for (at, images) in placed {
        crate::attachment::attach_gemini(&mut contents, Some(at), images);
    }
    // Google 検索を足して頼みます（関数と一緒に使えるモデルだけ）。受け付けられないときは、足さずに頼み直します。
    let image = image_model(model);
    let mut search = builtins.web_search && !image && search_supported(model);
    let response = loop {
        let mut body = json!({"systemInstruction":{"parts":[{"text":system}]},"contents":contents,"tools":[{"functionDeclarations":gemini_tools}]});
        // 画像のモデルはツールを使えないので、ツールを渡さず、文と画像で答えてもらう。
        if image {
            body = json!({"systemInstruction":{"parts":[{"text":system}]},"contents":contents,
                "generationConfig":{"responseModalities":["TEXT","IMAGE"]}});
        }
        if search {
            with_google_search(&mut body);
        }
        with_thinking_level(&mut body, effort);
        let response = http::client()?
            .post(&url)
            .header("x-goog-api-key", key)
            .json(&body)
            .send()
            .await
            .map_err(http::failed)?;
        match ensure_accepted(response, context_full).await {
            Ok(response) => break response,
            Err(error) if search && rejects_search(&error.to_string()) => search = false,
            Err(error) => return Err(error),
        }
    };
    handover.accepted(history);
    // Google 検索を使った発言は、部分（parts）をそのまま次の頼みに返す必要があるので、全部取っておく。
    let mut raw_parts: Vec<Value> = Vec::new();
    let mut builtin = false;
    let mut searches = Searches::default();
    let mut turn = parse(response, |event| {
        let mut turn = Turn {
            text: String::new(),
            calls: Vec::new(),
            images: Vec::new(),
        };
        if let Some(message) = event["error"]["message"].as_str() {
            return Err(super::failed_midway(
                &event["error"],
                context_full(&event["error"]),
                message,
            ));
        }
        let finish_reason = event["candidates"][0]["finishReason"]
            .as_str()
            .unwrap_or("");
        if finish_reason == "MALFORMED_FUNCTION_CALL"
            || finish_reason == "MISSING_THOUGHT_SIGNATURE"
            || finish_reason == "SAFETY"
            || finish_reason == "BLOCKLIST"
        {
            return Err(anyhow!(format!(
                "Gemini が応答を完了できませんでした ({finish_reason})"
            )));
        }
        if let Some(parts) = event["candidates"][0]["content"]["parts"].as_array() {
            for p in parts {
                raw_parts.push(p.clone());
                if p.get("toolCall").is_some() || p.get("toolResponse").is_some() {
                    builtin = true;
                    searches.part(tx, p);
                }
                if p["thought"] != true
                    && let Some(image) = inline_image(tx, p)
                {
                    turn.images.push(image);
                }
                part_text(p, &mut turn, tx);
                let f = &p["functionCall"];
                if let Some(name) = f["name"].as_str() {
                    turn.calls.push(ToolCall {
                        id: f["id"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("gemini-{}", Uuid::new_v4())),
                        name: name.to_owned(),
                        arguments: f["args"].clone(),
                        metadata: p.get("thoughtSignature").cloned(),
                    });
                }
            }
        }
        searches.grounding(tx, &event["candidates"][0]["groundingMetadata"]);
        Ok(turn)
    })
    .await?;
    searches.finish(tx);
    // 組み込みのツールを挟んだ発言で、関数も呼んだときは、部分をそのまま返せるように残す。
    if builtin && let Some(first) = turn.calls.first_mut() {
        first.metadata = Some(json!({ RAW_PARTS: raw_parts }));
    }
    Ok(turn)
}

/// ツールを使えない、画像を作るモデル（`gemini-3-pro-image`、Nano Banana など）か。
/// こうしたモデルのエージェントにはツールを渡さず、返事と画像をそのまま投稿します。
pub(super) fn image_model(model: &str) -> bool {
    let model = model.strip_prefix("models/").unwrap_or(model);
    model.contains("-image") || model.contains("nano-banana")
}

/// 画像のモデルが返した画像（`inlineData`）を画像に直し、画面に行を出します。
/// 名前は画面の行の ID（保存のあとに Runtime が行を終えます）。
fn inline_image(tx: &UiSender, part: &Value) -> Option<crate::attachment::Image> {
    let inline = part.get("inlineData").or_else(|| part.get("inline_data"))?;
    let data = crate::attachment::decode_base64(inline["data"].as_str()?)?;
    let media_type = crate::attachment::media_type(&data)?;
    let id = format!("gemini-image-{}", Uuid::new_v4());
    let _ = tx.send(UiEvent::ToolStarted {
        id: id.clone(),
        name: "image_generation".to_owned(),
        kind: crate::tools::ToolKind::Other,
        summary: String::new(),
        file: None,
        arguments: Default::default(),
    });
    Some(crate::attachment::Image {
        name: id,
        media_type,
        data,
    })
}

/// 発言の部分（parts）をそのまま取っておくときの、メタデータの鍵。
const RAW_PARTS: &str = "parts";

/// Google 検索を、関数（tanacode-ex のツール）と一緒に頼めるモデルか。
/// 一緒に使えるのは Gemini 3 以降だけ。画像や音声のモデルは関数を使えないので除く。
pub(super) fn search_supported(model: &str) -> bool {
    let model = model.strip_prefix("models/").unwrap_or(model);
    (model.starts_with("gemini-3") || model.starts_with("gemini-4"))
        && !["image", "tts", "audio", "live", "embedding"]
            .iter()
            .any(|word| model.contains(word))
}

/// 頼みに Google 検索を足します。関数と一緒に使うには、組み込みのツールの呼び出しを返してもらい、
/// 関数の呼び出しを VALIDATED にする必要がある。
fn with_google_search(body: &mut Value) {
    if let Some(tools) = body["tools"].as_array_mut() {
        tools.push(json!({"googleSearch":{}}));
    }
    body["toolConfig"] = json!({
        "includeServerSideToolInvocations": true,
        "functionCallingConfig": {"mode": "VALIDATED"}
    });
}

/// Google 検索を足したせいで断られたか。
fn rejects_search(message: &str) -> bool {
    [
        "google_search",
        "googleSearch",
        "include_server_side_tool_invocations",
        "includeServerSideToolInvocations",
        "VALIDATED",
        "Search Grounding",
        "search grounding",
    ]
    .iter()
    .any(|word| message.contains(word))
}

/// Google 検索を、ツールの行として画面に出すための記録。
#[derive(Default)]
struct Searches {
    /// 行を出し、まだ終えていない検索の ID。
    open: Vec<String>,
    /// 組み込みのツールの呼び出しとして届いたか。届いたら、まとめの情報（groundingMetadata）からは出さない。
    from_parts: bool,
    /// まとめの情報から出した検索語。
    queries: Vec<String>,
    /// まとめの情報にあった出典。
    sources: Vec<String>,
}

impl Searches {
    /// 組み込みのツールの呼び出し（toolCall）と結果（toolResponse）。
    fn part(&mut self, tx: &UiSender, part: &Value) {
        self.from_parts = true;
        if let Some(call) = part.get("toolCall") {
            let id = call["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("gemini-search-{}", Uuid::new_v4()));
            let args = &call["args"];
            let query = args["queries"]
                .as_array()
                .map(|queries| {
                    queries
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .or_else(|| args["query"].as_str().map(str::to_owned))
                .unwrap_or_default();
            super::show_web_search_started(tx, &id, &query);
            self.open.push(id);
        }
        if let Some(response) = part.get("toolResponse") {
            let id = response["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| self.open.first().cloned());
            if let Some(id) = id {
                self.open.retain(|open| *open != id);
                super::show_builtin_finished(tx, &id, "", false);
            }
        }
    }

    /// まとめの情報（groundingMetadata）にある検索語と出典。
    fn grounding(&mut self, tx: &UiSender, metadata: &Value) {
        if self.from_parts {
            return;
        }
        for query in metadata["webSearchQueries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !self.queries.iter().any(|known| known == query) {
                let id = format!("gemini-search-{}", Uuid::new_v4());
                super::show_web_search_started(tx, &id, query);
                self.open.push(id);
                self.queries.push(query.to_owned());
            }
        }
        for chunk in metadata["groundingChunks"].as_array().into_iter().flatten() {
            if let Some(uri) = chunk["web"]["uri"].as_str() {
                let title = chunk["web"]["title"].as_str().unwrap_or_default();
                let source = if title.is_empty() {
                    uri.to_owned()
                } else {
                    format!("{title} {uri}")
                };
                if !self.sources.contains(&source) {
                    self.sources.push(source);
                }
            }
        }
    }

    /// 応答が終わったら、開いたままの行を終えます。
    fn finish(self, tx: &UiSender) {
        let sources = self.sources.join("\n");
        for id in &self.open {
            super::show_builtin_finished(tx, id, &sources, false);
        }
    }
}

/// 共通の会話を Gemini の contents に直します。
/// 1 回の応答で求められた複数のツールの結果は、1 つの user の発言にまとめて返します。
fn contents(history: &[Message]) -> Vec<Value> {
    let mut contents: Vec<Value> = Vec::new();
    let mut last_was_tool = false;
    // Gemini は PDF を読めるので、PDF はそのまま（選んだページだけの PDF で）受け取る。添えた物は、どのツールの結果にも、
    // その場所で毎回添える。
    let accepts = super::tool_files(crate::ProviderKind::Gemini);
    for message in history {
        match message {
            Message::User(text) | Message::Skill { prompt: text, .. } => {
                contents.push(json!({"role":"user","parts":[{"text":text}]}));
                last_was_tool = false;
            }
            Message::Assistant { content, calls } => {
                // 組み込みのツールを挟んだ発言は、届いた部分をそのまま返す。
                if let Some(raw) = calls
                    .first()
                    .and_then(|call| call.metadata.as_ref())
                    .and_then(|metadata| metadata[RAW_PARTS].as_array())
                {
                    contents.push(json!({"role":"model","parts":raw}));
                    last_was_tool = false;
                    continue;
                }
                let mut parts = Vec::new();
                if !content.is_empty() {
                    parts.push(json!({"text":content}));
                }
                for c in calls {
                    let mut call = json!({"name":c.name,"args":c.arguments});
                    if !c.id.starts_with("gemini-") {
                        call["id"] = json!(c.id);
                    }
                    let mut part = json!({"functionCall":call});
                    if let Some(signature) = c.metadata.as_ref().and_then(Value::as_str) {
                        part["thoughtSignature"] = json!(signature);
                    }
                    parts.push(part);
                }
                contents.push(json!({"role":"model","parts":parts}));
                last_was_tool = false;
            }
            Message::Tool {
                name,
                content,
                attachments,
                ..
            } => {
                let mut new_parts =
                    vec![json!({"functionResponse":{"name":name,"response":{"content":content}}})];
                // 添えたファイルは、画像も PDF も中身ごと渡す（Gemini は PDF をそのまま読める）。
                new_parts.extend(
                    crate::attachment::files_for(attachments, accepts)
                        .iter()
                        .map(|file| match file {
                            ToolFile::Image(image) => json!({"inline_data": {"mime_type": image.media_type, "data": image.base64()}}),
                            ToolFile::Pdf(pdf) => json!({"inline_data": {"mime_type": crate::attachment::PDF_MEDIA_TYPE, "data": pdf.base64()}}),
                        }),
                );
                match contents
                    .last_mut()
                    .and_then(|last| last["parts"].as_array_mut())
                {
                    Some(parts) if last_was_tool => parts.extend(new_parts),
                    _ => contents.push(json!({"role":"user","parts":new_parts})),
                }
                last_was_tool = true;
            }
        }
    }
    contents
}

/// ツールの引数の定義（JSON Schema）を、Gemini の受け付ける形（OpenAPI の一部）にします。
/// - `additionalProperties` は受け付けないので外す。
/// - 型の配列（`"type": ["string", "null"]`）は受け付けないので、1 つなら `type` と `nullable`、
///   2 つ以上なら型ごとの `anyOf` にする。
/// - `enum` は文字の選択肢だけなので、数などの選択肢は外して説明に添える。
fn gemini_schema(value: &Value) -> Value {
    let Value::Object(object) = value else {
        return value.clone();
    };
    let mut result = serde_json::Map::new();
    for (key, child) in object {
        match key.as_str() {
            "additionalProperties" => {}
            "properties" if child.is_object() => {
                let mapped = child
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, schema)| (name.clone(), gemini_schema(schema)))
                    .collect();
                result.insert(key.clone(), Value::Object(mapped));
            }
            "items" => {
                result.insert(key.clone(), gemini_schema(child));
            }
            "anyOf" | "oneOf" if child.is_array() => {
                let mapped = child
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(gemini_schema)
                    .collect();
                result.insert("anyOf".to_owned(), Value::Array(mapped));
            }
            "type" if child.is_array() => {
                let types: Vec<&str> = child
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if types.contains(&"null") {
                    result.insert("nullable".to_owned(), Value::Bool(true));
                }
                let types: Vec<&str> = types.into_iter().filter(|kind| *kind != "null").collect();
                match types.as_slice() {
                    [] => {}
                    [kind] => {
                        result.insert(key.clone(), json!(kind));
                    }
                    kinds => {
                        let choices = kinds
                            .iter()
                            .map(|kind| match *kind {
                                // 配列は中身の型が要るので、何でも入る形にしておく。
                                "array" => json!({"type":"array","items":{"type":"string"}}),
                                kind => json!({"type": kind}),
                            })
                            .collect();
                        result.insert("anyOf".to_owned(), Value::Array(choices));
                    }
                }
            }
            "enum"
                if child
                    .as_array()
                    .is_some_and(|values| values.iter().any(|value| !value.is_string())) =>
            {
                let values: Vec<String> = child
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|value| match value {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                let note = format!("One of: {}.", values.join(", "));
                let description = match object.get("description").and_then(Value::as_str) {
                    Some(text) => format!("{text} {note}"),
                    None => note,
                };
                result.insert("description".to_owned(), json!(description));
            }
            // 説明は、数の選択肢を添えたものを先に入れていれば、そちらを残す。
            "description" if result.contains_key("description") => {}
            _ => {
                result.insert(key.clone(), child.clone());
            }
        }
    }
    Value::Object(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 添えた_pdf_は_inline_data_で_pdf_のまま渡し_ページの画像は渡さない() {
        use crate::attachment::{Attached, Role};
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("pages.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();
        let page = dir.path().join("p1.png");
        std::fs::write(&page, b"\x89PNG\r\n\x1a\nxx").unwrap();
        let history = vec![
            Message::User("読んで".to_owned()),
            Message::Assistant {
                content: String::new(),
                calls: vec![ToolCall {
                    id: "c1".to_owned(),
                    name: "read_workspace_file".to_owned(),
                    arguments: json!({"path": "doc.pdf"}),
                    metadata: None,
                }],
            },
            Message::Tool {
                id: "c1".to_owned(),
                name: "read_workspace_file".to_owned(),
                content: "PDF file doc.pdf".to_owned(),
                is_error: false,
                attachments: vec![
                    Attached::new(pdf, Role::Pdf),
                    Attached::new(page, Role::PdfPage),
                ],
            },
        ];
        let contents = contents(&history);
        let parts = contents.last().unwrap()["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert_eq!(
            parts[0]["functionResponse"]["response"]["content"],
            "PDF file doc.pdf"
        );
        assert_eq!(parts[1]["inline_data"]["mime_type"], "application/pdf");
        assert_eq!(
            parts[1]["inline_data"]["data"],
            crate::attachment::base64(b"%PDF-1.4\n%%EOF\n")
        );
    }

    #[test]
    fn ツールの定義を_gemini_の受け付ける形にする() {
        let schema = json!({
            "type":"object",
            "additionalProperties":false,
            "properties":{
                "args":{"type":["object","array","string","null"],"description":"値"},
                "name":{"type":["string","null"]},
                "percent":{"type":"integer","enum":[0,40,60,80],"description":"割合。"},
                "mode":{"type":"string","enum":["a","b"]}
            }
        });
        assert_eq!(
            gemini_schema(&schema),
            json!({
                "type":"object",
                "properties":{
                    "args":{"nullable":true,"anyOf":[{"type":"object"},{"type":"array","items":{"type":"string"}},{"type":"string"}],"description":"値"},
                    "name":{"type":"string","nullable":true},
                    "percent":{"type":"integer","description":"割合。 One of: 0, 40, 60, 80."},
                    "mode":{"type":"string","enum":["a","b"]}
                }
            })
        );
    }

    #[test]
    fn エフォートを選んだときだけ思考の段階を送り_ほかの生成の設定は残す() {
        let mut body = json!({"generationConfig":{"responseModalities":["TEXT","IMAGE"]}});
        with_thinking_level(&mut body, Some("low"));
        assert_eq!(
            body["generationConfig"],
            json!({"responseModalities":["TEXT","IMAGE"],"thinkingConfig":{"thinkingLevel":"low"}})
        );
        let mut body = json!({"contents":[]});
        with_thinking_level(&mut body, None);
        assert_eq!(body, json!({"contents":[]}));
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: json!({"path": "a"}),
            metadata: Some(json!("signature")),
        }
    }

    fn tool(id: &str, name: &str) -> Message {
        Message::Tool {
            id: id.to_owned(),
            name: name.to_owned(),
            content: "結果".to_owned(),
            is_error: false,
            attachments: Vec::new(),
        }
    }

    #[test]
    fn 複数のツールの結果を一つの発言にまとめる() {
        let history = vec![
            Message::User("見て".to_owned()),
            Message::Assistant {
                content: "見ます".to_owned(),
                calls: vec![
                    call("gemini-1", "read_workspace_file"),
                    call("id-2", "list_workspace_files"),
                ],
            },
            tool("gemini-1", "read_workspace_file"),
            tool("id-2", "list_workspace_files"),
            Message::Assistant {
                content: "ありました".to_owned(),
                calls: Vec::new(),
            },
            Message::User("次も".to_owned()),
        ];
        let result = contents(&history);
        assert_eq!(result.len(), 5);
        assert_eq!(result[1]["role"], "model");
        let parts = result[1]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        // アプリが付けた識別子は送らず、Gemini が付けた識別子と署名は返す。
        assert!(parts[1]["functionCall"].get("id").is_none());
        assert_eq!(parts[2]["functionCall"]["id"], "id-2");
        assert_eq!(parts[1]["thoughtSignature"], "signature");
        assert_eq!(result[2]["role"], "user");
        let responses = result[2]["parts"].as_array().unwrap();
        assert_eq!(responses.len(), 2);
        assert_eq!(
            responses[0]["functionResponse"]["name"],
            "read_workspace_file"
        );
        assert_eq!(
            responses[1]["functionResponse"]["name"],
            "list_workspace_files"
        );
        assert_eq!(result[3]["role"], "model");
        assert_eq!(result[4], json!({"role":"user","parts":[{"text":"次も"}]}));
    }

    #[test]
    fn スキーマから_gemini_が受け付けない指定を除く() {
        let schema = json!({"type":"object","properties":{"path":{"type":"string"},"items":{"type":"array","items":{"type":"object","additionalProperties":false}}},"required":["path"],"additionalProperties":false});
        let result = gemini_schema(&schema);
        assert!(result.get("additionalProperties").is_none());
        assert!(
            result["properties"]["items"]["items"]
                .get("additionalProperties")
                .is_none()
        );
        assert_eq!(result["required"], json!(["path"]));
    }

    #[test]
    fn 組み込みのツールを挟んだ発言は届いた部分をそのまま返す() {
        let raw = json!([
            {"toolCall":{"id":"s1","toolType":"GOOGLE_SEARCH_WEB","args":{"queries":["天気"]}},"thoughtSignature":"a"},
            {"toolResponse":{"id":"s1","toolType":"GOOGLE_SEARCH_WEB","response":{}}},
            {"functionCall":{"id":"f1","name":"post_message","args":{}},"thoughtSignature":"b"}
        ]);
        let history = vec![
            Message::User("調べて".to_owned()),
            Message::Assistant {
                content: String::new(),
                calls: vec![ToolCall {
                    id: "f1".to_owned(),
                    name: "post_message".to_owned(),
                    arguments: json!({}),
                    metadata: Some(json!({ RAW_PARTS: raw.clone() })),
                }],
            },
            tool("f1", "post_message"),
        ];
        let result = contents(&history);
        assert_eq!(result[1], json!({"role":"model","parts":raw}));
        assert_eq!(
            result[2]["parts"][0]["functionResponse"]["name"],
            "post_message"
        );
    }

    #[test]
    fn google_検索は関数と一緒に使える_gemini_3_以降だけに足す() {
        assert!(search_supported("models/gemini-3-pro-preview"));
        assert!(search_supported("gemini-3.1-flash"));
        assert!(!search_supported("gemini-2.5-pro"));
        assert!(!search_supported("gemini-3-pro-image-preview"));
        let mut body = json!({"tools":[{"functionDeclarations":[]}]});
        with_google_search(&mut body);
        assert_eq!(body["tools"][1], json!({"googleSearch":{}}));
        assert_eq!(body["toolConfig"]["includeServerSideToolInvocations"], true);
        assert_eq!(
            body["toolConfig"]["functionCallingConfig"]["mode"],
            "VALIDATED"
        );
    }

    #[test]
    fn google_検索をツールの行として出す() {
        let (tx, rx) = crate::wake::channel();
        let mut searches = Searches::default();
        searches.part(
            &tx,
            &json!({"toolCall":{"id":"s1","args":{"queries":["東京 天気"]}}}),
        );
        searches.part(&tx, &json!({"toolResponse":{"id":"s1"}}));
        searches.grounding(&tx, &json!({"webSearchQueries":["無視される"]}));
        searches.finish(&tx);
        let mut grounded = Searches::default();
        grounded.grounding(&tx, &json!({"webSearchQueries":["大阪 天気"],"groundingChunks":[{"web":{"uri":"https://example.com","title":"例"}}]}));
        grounded.finish(&tx);
        drop(tx);
        let events: Vec<UiEvent> = rx.into_iter().collect();
        assert_eq!(events.len(), 4);
        assert!(
            matches!(&events[0], UiEvent::ToolStarted { id, name, summary, .. }
            if id == "s1" && name == "web_search" && summary == "東京 天気")
        );
        assert!(
            matches!(&events[1], UiEvent::ToolFinished { id, is_error: false, .. } if id == "s1")
        );
        assert!(
            matches!(&events[2], UiEvent::ToolStarted { summary, .. } if summary == "大阪 天気")
        );
        assert!(
            matches!(&events[3], UiEvent::ToolFinished { output, .. } if output == "例 https://example.com")
        );
    }

    #[test]
    fn 画像のモデルを見分け_返った画像を行に出して取り出す() {
        assert!(image_model("models/gemini-3-pro-image-preview"));
        assert!(image_model("gemini-nano-banana-2.1"));
        assert!(!image_model("gemini-3-pro-preview"));
        assert!(!crate::provider::accepts_tools(
            crate::ProviderKind::Gemini,
            "gemini-3.1-flash-image"
        ));
        assert!(crate::provider::accepts_tools(
            crate::ProviderKind::OpenAI,
            "gpt-image-x"
        ));
        let (tx, rx) = crate::wake::channel();
        let data = b"\x89PNG\r\n\x1a\nxx";
        let part =
            json!({"inlineData":{"mimeType":"image/png","data":crate::attachment::base64(data)}});
        let image = inline_image(&tx, &part).unwrap();
        assert_eq!(image.data, data);
        assert!(inline_image(&tx, &json!({"text":"x"})).is_none());
        drop(tx);
        let events: Vec<UiEvent> = rx.into_iter().collect();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], UiEvent::ToolStarted { id, name, .. }
            if *id == image.name && name == "image_generation"));
    }

    #[test]
    fn 考えの要約は画面にだけ出し_本文に混ぜない() {
        let (tx, rx) = crate::wake::channel();
        let mut turn = Turn {
            text: String::new(),
            calls: Vec::new(),
            images: Vec::new(),
        };
        part_text(&json!({"text":"考え","thought":true}), &mut turn, &tx);
        part_text(&json!({"text":"答え"}), &mut turn, &tx);
        drop(tx);
        assert_eq!(turn.text, "答え");
        let events: Vec<UiEvent> = rx.into_iter().collect();
        assert!(
            matches!(&events[..], [UiEvent::Thinking(a), UiEvent::Delta(b)] if a == "考え" && b == "答え")
        );
    }

    #[test]
    fn 超過は_invalid_argument_の入力の量の文だけで見分ける() {
        let error = |status: &str, message: &str| json!({ "status": status, "message": message });
        let full = "The input token count (1200000) exceeds the maximum number of tokens allowed (1048576).";
        assert!(context_full(&error("INVALID_ARGUMENT", full)));
        assert!(!context_full(&error("RESOURCE_EXHAUSTED", full)));
        assert!(!context_full(&error(
            "INVALID_ARGUMENT",
            "Unknown name \"thinkingLevel\""
        )));
    }
}
