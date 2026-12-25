use super::{IMAGE_GENERATION, ensure_accepted, ensure_success, http, sse::parse};
use crate::runtime::UiSender;
use crate::runtime::{Handover, Message, ToolCall, Turn, UiEvent};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) async fn list_models(key: &str) -> Result<Vec<String>> {
    let response = http::client()?
        .get("https://api.openai.com/v1/models")
        .bearer_auth(key)
        .timeout(http::LOOKUP_TIMEOUT)
        .send()
        .await
        .map_err(http::failed)?;
    let body: Value = ensure_success(response).await?.json().await?;
    Ok(body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect())
}

/// OpenAI のモデルが一度に受け取れる入力の量（トークン）。OpenAI の API はこの値を返さないので、
/// 公式のモデルのページの値を表にして持ちます。表に無いモデルは `None`（接続先ごとの既定を使います）。
/// エージェントの設定で大きさを手で入れれば、そちらが優先します。
///
/// 出典（2026 年 12 月に確認）:
/// - https://developers.openai.com/api/docs/models/gpt-6.3-astra ほか、gpt-6.2-astra・gpt-6-astra・
///   gpt-5.6-sol（別名 gpt-5.6）・gpt-5.6-terra・gpt-5.6-luna の各ページ:
///   「1,050,000 context window」「Maximum input tokens: 922,000」「128,000 max output tokens」。
/// - https://developers.openai.com/api/docs/models/compare : GPT-6.2 Sol・GPT-6 Luna も 1,050,000 / 128,000。
/// - gpt-5.5・gpt-5.5-pro のページは 1,050,000 と 128,000 だけで入力の上限の記載が無いため、
///   同じ大きさの世代にならい 1,050,000 − 128,000 = 922,000 としています。
///
/// 1,050,000 はコンテキスト全体（入力と出力の合計）なので、入力の上限のほうを使います。
pub(super) fn context_length(model: &str) -> Option<usize> {
    const FAMILIES: [&str; 5] = ["gpt-6.3", "gpt-6.2", "gpt-6", "gpt-5.6", "gpt-5.5"];
    const VARIANTS: [&str; 6] = ["", "-astra", "-sol", "-terra", "-luna", "-pro"];
    const MAX_INPUT: usize = 922_000;
    let model = model.trim().to_ascii_lowercase();
    // 日付つきのスナップショット（gpt-5.6-2026-03-05 など）は、もとのモデルと同じにみる。
    let base = strip_snapshot(&model);
    FAMILIES
        .iter()
        .flat_map(|family| {
            VARIANTS
                .iter()
                .map(move |variant| format!("{family}{variant}"))
        })
        .any(|id| id == base)
        .then_some(MAX_INPUT)
}

/// 末尾の日付（`-YYYY-MM-DD`）を外します。
fn strip_snapshot(model: &str) -> &str {
    const SUFFIX: usize = "-YYYY-MM-DD".len();
    let Some(tail) = model
        .len()
        .checked_sub(SUFFIX)
        .and_then(|start| model.get(start..))
    else {
        return model;
    };
    let snapshot = tail.bytes().enumerate().all(|(index, byte)| match index {
        0 | 5 | 8 => byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    if snapshot {
        &model[..model.len() - SUFFIX]
    } else {
        model
    }
}

fn history_openai(history: &[Message]) -> Vec<Value> {
    let mut result = Vec::new();
    // Responses API は PDF を読めるので、PDF はそのまま（選んだページだけの PDF で）受け取る。添えた物は、どのツールの
    // 結果にも、その場所で毎回添える。
    let accepts = super::tool_files(crate::ProviderKind::OpenAI);
    for message in history {
        match message {
            Message::User(text) | Message::Skill { prompt: text, .. } => {
                result.push(json!({"role":"user","content":text}))
            }
            Message::Assistant { content, calls } => {
                if !content.is_empty() {
                    result.push(json!({"role":"assistant","content":content}));
                }
                for call in calls {
                    result.push(json!({"type":"function_call","call_id":call.id,"name":call.name,"arguments":call.arguments.to_string()}));
                }
            }
            Message::Tool {
                id,
                content,
                attachments,
                ..
            } => {
                // 添えたファイルは、画像も PDF も中身ごと渡す（Responses API は PDF を `input_file` で読める）。
                let files = crate::attachment::files_for(attachments, accepts);
                let output = if files.is_empty() {
                    json!(content)
                } else {
                    let mut parts = vec![json!({"type": "input_text", "text": content})];
                    parts.extend(files.iter().map(|file| match file {
                        crate::attachment::ToolFile::Image(image) => {
                            json!({"type": "input_image", "image_url": image.data_url()})
                        }
                        crate::attachment::ToolFile::Pdf(pdf) => json!({
                            "type": "input_file",
                            "filename": pdf.name,
                            "file_data": pdf.data_url()
                        }),
                    }));
                    Value::Array(parts)
                };
                result.push(json!({"type":"function_call_output","call_id":id,"output":output}));
            }
        }
    }
    result
}
/// 画像の生成を足したせいで断られたか（モデルが受け付けない、組織の確認が済んでいない、など）。
fn rejects_image(message: &str) -> bool {
    message.contains("image_generation") || message.contains("gpt-image")
}

/// 頼みに渡すツールの一覧。OpenAI の Web 検索を足さないときだけ、Runtime が渡してよいとした共通の Web 検索
/// （`search_fallback`）を足します。
fn tool_list(
    tools: &[Value],
    search: bool,
    image: bool,
    search_fallback: Option<&Value>,
) -> Vec<Value> {
    let mut list = openai_tools(tools);
    if search {
        list.push(json!({"type":"web_search"}));
    } else if let Some(fallback) = search_fallback {
        list.extend(openai_tools(std::slice::from_ref(fallback)));
    }
    if image {
        list.push(json!({"type":"image_generation"}));
    }
    list
}

/// 頼みに足した OpenAI の側のツール。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Builtin {
    WebSearch,
    ImageGeneration,
}

/// 失敗の返事が、足したツール（`search`・`image` が足したか）のどれを断ったものか。
fn refused_builtin(message: &str, search: bool, image: bool) -> Option<Builtin> {
    if search && message.contains("web_search") {
        Some(Builtin::WebSearch)
    } else if image && rejects_image(message) {
        Some(Builtin::ImageGeneration)
    } else {
        None
    }
}

/// 画像の生成の結果（`image_generation_call` の `result` の base64）を画像に直します。
/// 名前は画面の行の ID（項目の ID）。
fn generated_image(item: &Value) -> Option<crate::attachment::Image> {
    let data = crate::attachment::decode_base64(item["result"].as_str()?)?;
    let media_type = crate::attachment::media_type(&data)?;
    Some(crate::attachment::Image {
        name: item["id"].as_str().unwrap_or(IMAGE_GENERATION).to_owned(),
        media_type,
        data,
    })
}

/// OpenAI の Web 検索（`web_search_call`）を、ツールの行として画面に出します。
/// `store:false` で頼んでいるので、この項目は次の頼みには入れません。
fn show_web_search(tx: &UiSender, item: &Value) {
    let id = item["id"].as_str().unwrap_or("web_search");
    let action = &item["action"];
    let query = action["query"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            action["queries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" / ")
        });
    let query = if query.is_empty() {
        action["url"].as_str().unwrap_or_default().to_owned()
    } else {
        query
    };
    let sources = action["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| source["url"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    super::show_web_search_started(tx, id, &query);
    super::show_builtin_finished(tx, id, &sources, item["status"] == "failed");
}

fn openai_tools(tools: &[Value]) -> Vec<Value> {
    tools.iter().map(|t| json!({"type":"function","name":t["function"]["name"],"description":t["function"]["description"],"parameters":t["function"]["parameters"],"strict":false})).collect()
}

/// コンテキストの超過か（公式の API は決まった `code` で知らせる）。
fn context_full(error: &Value) -> bool {
    error["code"] == "context_length_exceeded"
}

/// 応答の途中の失敗（`response.failed` は `response.error`、`error` は `error` の欄か出来事そのものに中身が載る）。
fn failure(event: &Value) -> anyhow::Error {
    let error = [&event["response"]["error"], &event["error"]]
        .into_iter()
        .find(|error| error.is_object())
        .unwrap_or(event);
    let message = error["message"]
        .as_str()
        .unwrap_or("OpenAI API が応答を完了できませんでした。");
    super::failed_midway(error, context_full(error), message)
}

/// 頼みの本文。エフォートがあれば `reasoning.effort` に入れます（無ければモデルの既定）。
fn request_body(
    (model, effort): (&str, Option<&str>),
    system: &str,
    input: &[Value],
    tools: &[Value],
) -> Value {
    let mut body = json!({"model":model,"instructions":system,"input":input,"tools":tools,"stream":true,"store":false});
    if let Some(effort) = effort {
        body["reasoning"] = json!({ "effort": effort });
    }
    body
}

pub(super) async fn stream(
    (model, effort): (&str, Option<&str>),
    (key, builtins): (&str, super::Builtins),
    system: &str,
    history: &[Message],
    images: &crate::attachment::RequestImages,
    (tools, search_fallback): (&[Value], Option<&Value>),
    (tx, handover): (&UiSender, &Handover),
) -> Result<Turn> {
    let client = http::client()?;
    let mut input = history_openai(history);
    let placed = images.placed(history, |upto| history_openai(upto).len());
    for (at, images) in placed {
        crate::attachment::attach_openai_responses(&mut input, Some(at), images);
    }
    // OpenAI の Web 検索と画像の生成を足して頼みます。モデルが受け付けないときは、そのツールを外して頼み直します。
    // Web 検索を断ったモデルは覚え（`mark_native_search_refused`）、Runtime が渡してよいとした共通の Web 検索
    // （`search_fallback`）があれば、代わりに足します（検索が無くならないように。Runtime も、断ったモデルには
    // 共通の検索を渡し、呼べるようにする）。
    let mut search = builtins.web_search
        && super::native_search(crate::ProviderKind::OpenAI, model)
            == super::NativeSearch::Available;
    let mut image = builtins.image_generation;
    let response = loop {
        let tool_list = tool_list(tools, search, image, search_fallback);
        let response = client
            .post("https://api.openai.com/v1/responses")
            .bearer_auth(key)
            .json(&request_body((model, effort), system, &input, &tool_list))
            .send()
            .await
            .map_err(http::failed)?;
        match ensure_accepted(response, context_full).await {
            Ok(response) => break response,
            Err(error) => match refused_builtin(&error.to_string(), search, image) {
                Some(Builtin::WebSearch) => {
                    search = false;
                    super::mark_native_search_refused(crate::ProviderKind::OpenAI, model);
                }
                Some(Builtin::ImageGeneration) => image = false,
                None => return Err(error),
            },
        }
    };
    handover.accepted(history);
    let mut call_ids = HashMap::<String, String>::new();
    parse(response, |event| {
        let mut t = Turn {
            text: String::new(),
            calls: Vec::new(),
            images: Vec::new(),
        };
        let kind = event["type"].as_str().unwrap_or("");
        if kind == "response.output_item.added" {
            let item = &event["item"];
            if item["type"] == "function_call"
                && let (Some(item_id), Some(call_id)) =
                    (item["id"].as_str(), item["call_id"].as_str())
            {
                call_ids.insert(item_id.to_owned(), call_id.to_owned());
            }
        }
        if kind == "response.output_item.done" && event["item"]["type"] == "web_search_call" {
            show_web_search(tx, &event["item"]);
        }
        if event["item"]["type"] == "image_generation_call" {
            let item = &event["item"];
            let id = item["id"].as_str().unwrap_or("image_generation");
            if kind == "response.output_item.added" {
                let _ = tx.send(UiEvent::ToolStarted {
                    id: id.to_owned(),
                    name: IMAGE_GENERATION.to_owned(),
                    kind: crate::tools::ToolKind::Other,
                    summary: String::new(),
                    file: None,
                    arguments: Default::default(),
                });
            }
            if kind == "response.output_item.done" {
                t.images.extend(generated_image(item));
                // 作れなかったときは、ここで行を終える（作れたときは保存のあとに Runtime が終える）。
                if t.images.is_empty() {
                    super::show_builtin_finished(tx, id, "", true);
                }
            }
        }
        if kind == "response.failed" || kind == "error" {
            return Err(failure(&event));
        }
        if kind == "response.output_text.delta"
            && let Some(d) = event["delta"].as_str()
        {
            t.text.push_str(d);
            let _ = tx.send(UiEvent::Delta(d.to_owned()));
        }
        if kind == "response.function_call_arguments.done" {
            let args: Value = serde_json::from_str(event["arguments"].as_str().unwrap_or("{}"))?;
            if let Some(name) = event["name"].as_str() {
                t.calls.push(ToolCall {
                    id: event["call_id"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| {
                            event["item_id"]
                                .as_str()
                                .and_then(|id| call_ids.get(id).cloned())
                        })
                        .unwrap_or_else(|| "call".to_owned()),
                    name: name.to_owned(),
                    arguments: args,
                    metadata: None,
                });
            }
        }
        Ok(t)
    })
    .await
}

#[cfg(test)]
mod web_search_tests {
    use super::*;

    #[test]
    fn 添えた_pdf_は_input_file_で_pdf_のまま渡し_ページの画像は渡さない() {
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
        let input = history_openai(&history);
        let output = &input.last().unwrap()["output"];
        assert_eq!(
            output,
            &json!([
                {"type": "input_text", "text": "PDF file doc.pdf"},
                {
                    "type": "input_file",
                    "filename": "pages.pdf",
                    "file_data": format!(
                        "data:application/pdf;base64,{}",
                        crate::attachment::base64(b"%PDF-1.4\n%%EOF\n")
                    )
                }
            ])
        );
    }

    #[test]
    fn 応答の途中の失敗は_どの形でも文と超過の印を読む() {
        use crate::handover::Cause;
        let error = json!({ "code": "context_length_exceeded", "message": "too long" });
        let mut flat = error.clone();
        flat["type"] = json!("error");
        for event in [
            json!({ "type": "response.failed", "response": { "error": error } }),
            json!({ "type": "error", "error": error }),
            flat,
        ] {
            let failed = failure(&event);
            assert_eq!(failed.to_string(), "too long");
            assert_eq!(crate::provider::cause_of(&failed), Cause::ContextFull);
        }
        // `code` がほかの物なら、文が似ていても超過としない。
        let other = json!({ "type": "error", "code": "rate_limit_exceeded",
            "message": "Your input exceeds the context window of this model." });
        assert_eq!(
            crate::provider::cause_of(&failure(&other)),
            Cause::LikelyElsewhere
        );
    }

    #[test]
    fn 断られたツールは足したものの中から見分ける() {
        let search = "Tool 'web_search' is not supported with this model.";
        assert_eq!(
            refused_builtin(search, true, true),
            Some(Builtin::WebSearch)
        );
        // 足していないツールの名前が出ても、断られたとはしない。
        assert_eq!(refused_builtin(search, false, true), None);
        assert_eq!(
            refused_builtin("image_generation is not allowed", true, true),
            Some(Builtin::ImageGeneration)
        );
        assert_eq!(refused_builtin("rate limit", true, true), None);
    }

    #[test]
    fn 自前の検索を外したときだけ_runtime_が渡した共通の検索を足す() {
        let fallback = crate::web_search::definition();
        // OpenAI の検索を足す間は、共通の検索は足さない。
        let before = tool_list(&[], true, false, Some(&fallback));
        assert_eq!(before.len(), 1);
        assert_eq!(before[0]["type"], "web_search");
        // 断られたあと: Runtime が渡してよいとしたときだけ、共通の検索（function）を足す。
        let after = tool_list(&[], false, false, Some(&fallback));
        assert_eq!(after.len(), 1);
        assert_eq!(after[0]["type"], "function");
        assert_eq!(after[0]["name"], crate::provider::WEB_SEARCH);
        // 人格で外したエージェント（Runtime が渡さない）には、断られても足さない。
        assert!(tool_list(&[], false, false, None).is_empty());
    }

    #[test]
    fn web_検索を断ったモデルには共通の検索を渡す() {
        let mut connection = super::super::Connection::of_kind(crate::ProviderKind::OpenAI);
        connection.builtins.web_search = true;
        let model = "gpt-test-refuses-search";
        assert!(!super::super::needs_common_web_search(&connection, model));
        super::super::mark_native_search_refused(crate::ProviderKind::OpenAI, model);
        assert!(super::super::needs_common_web_search(&connection, model));
        // ほかのモデルは今のまま。
        assert!(!super::super::needs_common_web_search(
            &connection,
            "gpt-test-other"
        ));
    }

    #[test]
    fn エフォートを選んだときだけ_reasoning_effort_を送る() {
        let body = request_body(("gpt-x", Some("xhigh")), "sys", &[], &[]);
        assert_eq!(body["reasoning"], json!({"effort": "xhigh"}));
        let body = request_body(("gpt-x", None), "sys", &[], &[]);
        assert!(body.get("reasoning").is_none());
        assert_eq!(body["model"], "gpt-x");
    }

    #[test]
    fn 画像の生成の結果を画像に直す() {
        let data = b"\x89PNG\r\n\x1a\nxx";
        let item = json!({"type":"image_generation_call","id":"ig_1","status":"completed",
            "result": crate::attachment::base64(data)});
        let image = generated_image(&item).unwrap();
        assert_eq!(image.name, "ig_1");
        assert_eq!(image.media_type, "image/png");
        assert_eq!(image.data, data);
        assert!(generated_image(&json!({"type":"image_generation_call","id":"ig_2"})).is_none());
        assert!(rejects_image(
            "Your organization must be verified to use the model `gpt-image-2`"
        ));
        assert!(!rejects_image("Invalid API key"));
    }

    #[test]
    fn web_検索の項目をツールの行として出す() {
        let (tx, rx) = crate::wake::channel();
        show_web_search(
            &tx,
            &json!({"type":"web_search_call","id":"ws_1","status":"completed",
                "action":{"type":"search","query":"東京 天気","sources":[{"type":"url","url":"https://example.com"}]}}),
        );
        drop(tx);
        let events: Vec<UiEvent> = rx.into_iter().collect();
        assert!(
            matches!(&events[0], UiEvent::ToolStarted { id, name, summary, .. }
            if id == "ws_1" && name == "web_search" && summary == "東京 天気")
        );
        assert!(
            matches!(&events[1], UiEvent::ToolFinished { output, is_error: false, .. }
            if output == "https://example.com")
        );
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn 表にある_openai_のモデルは入力の上限を返す() {
        assert_eq!(context_length("gpt-5.6"), Some(922_000));
        assert_eq!(context_length("gpt-5.6-sol"), Some(922_000));
        assert_eq!(context_length("GPT-6.3-astra"), Some(922_000));
        assert_eq!(context_length("gpt-5.5-pro"), Some(922_000));
        assert_eq!(context_length("gpt-5.6-terra-2026-03-05"), Some(922_000));
        assert_eq!(context_length("gpt-6-mini"), None);
        assert_eq!(context_length("gpt-4o"), None);
        assert_eq!(context_length("gpt-5.60"), None);
    }
}
