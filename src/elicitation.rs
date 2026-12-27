//! MCP サーバーから人への質問（MCP の elicitation、`elicitation/create`）。
//!
//! tanacode の `shared/elicitation.ts` に合わせた形です。
//! - フォームの形: 入れ子の無い項目（文字・数・はい／いいえ・選択肢・複数選択）を埋めて送るか、断る。
//! - URL の形: 人がページを開いて、そこで続ける（ログインなど）。開くと同意として accept を返す。
//!
//! 項目の読み取りと入力の確かめはここで行い、カードは `app.rs` が出します。

use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

/// 選択肢。`value` は返す値、`label` は画面に出す名前。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    pub value: String,
    pub label: String,
}

/// 文字の項目の、確かめる入力の形。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Format {
    Email,
    Uri,
    Date,
    DateTime,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    Text {
        format: Option<Format>,
        min_length: Option<usize>,
        max_length: Option<usize>,
    },
    Number {
        integer: bool,
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Boolean,
    Select(Vec<Choice>),
    Multi {
        choices: Vec<Choice>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
}

/// フォームの 1 項目。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Field {
    pub key: String,
    pub title: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: Kind,
    /// 入力欄の初めの中身。
    pub default: Input,
}

/// 入力欄の中身。文字と数は打った文字、はい／いいえは真偽、選択肢は選んだ値。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Input {
    Text(String),
    Flag(bool),
    Picks(Vec<String>),
}

/// 質問の形。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Mode {
    /// `unsupported` は出せない形の項目の名前（あれば、断ることしかできません）。
    Form {
        fields: Vec<Field>,
        unsupported: Vec<String>,
    },
    /// `openable` は http・https のページで、開けるか。
    Url { url: String, openable: bool },
}

/// 人の答え。
#[derive(Debug, PartialEq)]
pub(crate) enum Reply {
    /// フォームを送る（URL の形では、ページを開くことに同意した）。
    Accept(Value),
    Decline,
    Cancel,
}

/// 画面へ送る質問。`answer` に答えを返すと、MCP サーバーに届きます。
pub(crate) struct ElicitationRequest {
    /// 質問した MCP サーバーの名前（設定の名前）。
    pub server: String,
    pub message: String,
    pub mode: Mode,
    pub answer: oneshot::Sender<Reply>,
}

/// 質問の中身（カードに出す物）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    /// 質問した MCP サーバーの名前（設定の名前）。
    pub server: String,
    pub message: String,
    pub mode: Mode,
}

/// 答えを待っている質問。中身は画面にも渡すので、`Arc` で持ちます。
pub(crate) struct Held {
    pub asked: std::sync::Arc<Asked>,
    pub answer: oneshot::Sender<Reply>,
}

impl From<ElicitationRequest> for Held {
    fn from(request: ElicitationRequest) -> Self {
        let asked = Asked {
            server: request.server,
            message: request.message,
            mode: request.mode,
        };
        Self {
            asked: std::sync::Arc::new(asked),
            answer: request.answer,
        }
    }
}

impl std::ops::Deref for Held {
    type Target = Asked;

    fn deref(&self) -> &Asked {
        &self.asked
    }
}

/// 入力の誤り。画面の文言は `app.rs` が種類から決めます。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Problem {
    Required,
    TooShort(usize),
    TooLong(usize),
    Format(Format),
    Number,
    Integer,
    TooSmall(f64),
    TooLarge(f64),
    TooFew(usize),
    TooMany(usize),
}

/// 返事の `result`（MCP の ElicitResult）。
pub(crate) fn result(reply: Reply) -> Value {
    match reply {
        // URL の形は中身を持ちません。
        Reply::Accept(Value::Null) => json!({ "action": "accept" }),
        Reply::Accept(content) => json!({ "action": "accept", "content": content }),
        Reply::Decline => json!({ "action": "decline" }),
        Reply::Cancel => json!({ "action": "cancel" }),
    }
}

/// `elicitation/create` の params を読みます。`mode` が無ければフォームの形です。
pub(crate) fn parse(params: &Value) -> (String, Mode) {
    let message = params["message"].as_str().unwrap_or_default().to_owned();
    if params["mode"] == "url" {
        let url = params["url"].as_str().unwrap_or_default().to_owned();
        let openable = openable(&url);
        return (message, Mode::Url { url, openable });
    }
    let (fields, unsupported) = fields_of(params.get("requestedSchema"));
    (
        message,
        Mode::Form {
            fields,
            unsupported,
        },
    )
}

/// http・https のページか（開けるのはこれだけ）。
pub(crate) fn openable(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["http://", "https://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme) && lower.len() > scheme.len())
        && !url.chars().any(char::is_whitespace)
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn count(value: &Value) -> Option<usize> {
    value.as_u64().map(|n| n as usize)
}

/// `{ const, title }` の並び（oneOf・anyOf）。形が違えば `None`。
fn titled(value: &Value) -> Option<Vec<Choice>> {
    let list = value.as_array().filter(|list| !list.is_empty())?;
    list.iter()
        .map(|item| {
            let value = item["const"].as_str()?.to_owned();
            let label = text(&item["title"]).unwrap_or_else(|| value.clone());
            Some(Choice { value, label })
        })
        .collect()
}

/// 値の並び（enum）。`labels` は前の書き方の表示名（enumNames）。形が違えば `None`。
fn plain(value: &Value, labels: &Value) -> Option<Vec<Choice>> {
    let list = value.as_array().filter(|list| !list.is_empty())?;
    let values: Vec<String> = list
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect::<Option<_>>()?;
    let names: Option<Vec<String>> = labels
        .as_array()
        .filter(|names| names.len() == values.len())
        .and_then(|names| {
            names
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect()
        });
    Some(
        values
            .into_iter()
            .enumerate()
            .map(|(index, value)| Choice {
                label: names
                    .as_ref()
                    .map_or_else(|| value.clone(), |names| names[index].clone()),
                value,
            })
            .collect(),
    )
}

/// 1 項目を読みます。出せない形なら `None`。
fn field_of(key: &str, raw: &Value, required: bool) -> Option<Field> {
    if !raw.is_object() {
        return None;
    }
    let base = |kind: Kind, default: Input| Field {
        key: key.to_owned(),
        title: text(&raw["title"]).unwrap_or_else(|| key.to_owned()),
        description: text(&raw["description"]),
        required,
        kind,
        default,
    };
    match raw["type"].as_str()? {
        "string" => {
            if let Some(choices) =
                plain(&raw["enum"], &raw["enumNames"]).or_else(|| titled(&raw["oneOf"]))
            {
                let default = raw["default"]
                    .as_str()
                    .filter(|value| choices.iter().any(|choice| choice.value == *value))
                    .map(|value| vec![value.to_owned()])
                    .unwrap_or_default();
                return Some(base(Kind::Select(choices), Input::Picks(default)));
            }
            // 選択肢の形に見えるのに読めないものは、ふつうの文字にしない。
            if raw.get("enum").is_some() || raw.get("oneOf").is_some() {
                return None;
            }
            let format = match raw["format"].as_str() {
                Some("email") => Some(Format::Email),
                Some("uri") => Some(Format::Uri),
                Some("date") => Some(Format::Date),
                Some("date-time") => Some(Format::DateTime),
                _ => None,
            };
            let default = raw["default"].as_str().unwrap_or_default().to_owned();
            Some(base(
                Kind::Text {
                    format,
                    min_length: count(&raw["minLength"]),
                    max_length: count(&raw["maxLength"]),
                },
                Input::Text(default),
            ))
        }
        kind @ ("number" | "integer") => {
            let default = raw["default"].as_f64().map(number_text).unwrap_or_default();
            Some(base(
                Kind::Number {
                    integer: kind == "integer",
                    minimum: raw["minimum"].as_f64(),
                    maximum: raw["maximum"].as_f64(),
                },
                Input::Text(default),
            ))
        }
        "boolean" => Some(base(
            Kind::Boolean,
            Input::Flag(raw["default"].as_bool().unwrap_or(false)),
        )),
        "array" => {
            let items = &raw["items"];
            let choices = plain(&items["enum"], &Value::Null)
                .or_else(|| titled(&items["anyOf"]))
                .or_else(|| titled(&items["oneOf"]))?;
            let default = raw["default"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .filter(|value| choices.iter().any(|choice| choice.value == *value))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            Some(base(
                Kind::Multi {
                    choices,
                    min_items: count(&raw["minItems"]),
                    max_items: count(&raw["maxItems"]),
                },
                Input::Picks(default),
            ))
        }
        _ => None,
    }
}

fn number_text(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        number.to_string()
    }
}

/// 要求の項目の形（requestedSchema）を、カードの項目にします。項目の無い形は、確かめるだけの質問です。
pub(crate) fn fields_of(schema: Option<&Value>) -> (Vec<Field>, Vec<String>) {
    let Some(schema) = schema.filter(|schema| !schema.is_null()) else {
        return (Vec::new(), Vec::new());
    };
    let Some(schema) = schema.as_object() else {
        return (Vec::new(), vec!["(schema)".to_owned()]);
    };
    let Some(properties) = schema.get("properties") else {
        return (Vec::new(), Vec::new());
    };
    let Some(properties) = properties.as_object() else {
        return (Vec::new(), vec!["(properties)".to_owned()]);
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut fields = Vec::new();
    let mut unsupported = Vec::new();
    for (key, raw) in properties {
        match field_of(key, raw, required.contains(&key.as_str())) {
            Some(field) => fields.push(field),
            None => unsupported.push(key.clone()),
        }
    }
    (fields, unsupported)
}

fn valid_format(format: Format, text: &str) -> bool {
    let digits =
        |part: &str, len: usize| part.len() == len && part.chars().all(|c| c.is_ascii_digit());
    let date = |text: &str| {
        let parts: Vec<&str> = text.split('-').collect();
        parts.len() == 3 && digits(parts[0], 4) && digits(parts[1], 2) && digits(parts[2], 2)
    };
    match format {
        Format::Email => text.split_once('@').is_some_and(|(name, host)| {
            !name.is_empty() && host.contains('.') && !text.contains(' ')
        }),
        Format::Uri => {
            text.split_once(':').is_some_and(|(scheme, rest)| {
                !scheme.is_empty()
                    && scheme
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
                    && !rest.is_empty()
            }) && !text.contains(' ')
        }
        Format::Date => date(text),
        Format::DateTime => text.split_once(['T', 't']).is_some_and(|(day, time)| {
            date(day)
                && time.len() >= 5
                && digits(&time[..2], 2)
                && &time[2..3] == ":"
                && digits(&time[3..5], 2)
        }),
    }
}

/// 1 項目の入力を確かめ、返す値にします。空の任意項目は `Ok(None)`（返しません）。
pub(crate) fn value_of(field: &Field, input: &Input) -> Result<Option<Value>, Problem> {
    match (&field.kind, input) {
        (
            Kind::Text {
                format,
                min_length,
                max_length,
            },
            Input::Text(text),
        ) => {
            if text.is_empty() {
                return if field.required {
                    Err(Problem::Required)
                } else {
                    Ok(None)
                };
            }
            let length = text.chars().count();
            if let Some(min) = min_length.filter(|min| length < *min) {
                return Err(Problem::TooShort(min));
            }
            if let Some(max) = max_length.filter(|max| length > *max) {
                return Err(Problem::TooLong(max));
            }
            if let Some(format) = format.filter(|format| !valid_format(*format, text)) {
                return Err(Problem::Format(format));
            }
            Ok(Some(Value::String(text.clone())))
        }
        (
            Kind::Number {
                integer,
                minimum,
                maximum,
            },
            Input::Text(text),
        ) => {
            let text = text.trim();
            if text.is_empty() {
                return if field.required {
                    Err(Problem::Required)
                } else {
                    Ok(None)
                };
            }
            let number: f64 = text.parse().map_err(|_| Problem::Number)?;
            if !number.is_finite() {
                return Err(Problem::Number);
            }
            if *integer && number.fract() != 0.0 {
                return Err(Problem::Integer);
            }
            if let Some(min) = minimum.filter(|min| number < *min) {
                return Err(Problem::TooSmall(min));
            }
            if let Some(max) = maximum.filter(|max| number > *max) {
                return Err(Problem::TooLarge(max));
            }
            Ok(Some(if *integer {
                json!(number as i64)
            } else {
                json!(number)
            }))
        }
        (Kind::Boolean, Input::Flag(flag)) => Ok(Some(Value::Bool(*flag))),
        (Kind::Select(_), Input::Picks(picks)) => match picks.first() {
            Some(pick) => Ok(Some(Value::String(pick.clone()))),
            None if field.required => Err(Problem::Required),
            None => Ok(None),
        },
        (
            Kind::Multi {
                min_items,
                max_items,
                ..
            },
            Input::Picks(picks),
        ) => {
            if picks.is_empty() && !field.required && min_items.is_none_or(|min| min == 0) {
                return Ok(None);
            }
            if picks.is_empty() && field.required && min_items.is_none() {
                return Err(Problem::Required);
            }
            if let Some(min) = min_items.filter(|min| picks.len() < *min) {
                return Err(Problem::TooFew(min));
            }
            if let Some(max) = max_items.filter(|max| picks.len() > *max) {
                return Err(Problem::TooMany(max));
            }
            Ok(Some(json!(picks)))
        }
        _ => Err(Problem::Required),
    }
}

/// すべての項目を確かめ、送る中身にします。誤りがあれば、項目ごとの誤りを返します。
pub(crate) fn content(fields: &[Field], inputs: &[Input]) -> Result<Value, Vec<Option<Problem>>> {
    let mut content = Map::new();
    let mut problems = Vec::new();
    for (field, input) in fields.iter().zip(inputs) {
        match value_of(field, input) {
            Ok(Some(value)) => {
                content.insert(field.key.clone(), value);
                problems.push(None);
            }
            Ok(None) => problems.push(None),
            Err(problem) => problems.push(Some(problem)),
        }
    }
    if problems.iter().any(Option::is_some) {
        Err(problems)
    } else {
        Ok(Value::Object(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn フォームの形を読み_出せない項目は名前だけ残す() {
        let params = json!({
            "message": "接続先を選んでください",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "title": "名前", "minLength": 2},
                    "mail": {"type": "string", "format": "email"},
                    "age": {"type": "integer", "minimum": 0, "default": 20},
                    "ok": {"type": "boolean", "default": true},
                    "env": {"type": "string", "enum": ["dev", "prod"], "enumNames": ["開発", "本番"]},
                    "tags": {"type": "array", "items": {"anyOf": [{"const": "a", "title": "A"}, {"const": "b"}]}, "maxItems": 1},
                    "deep": {"type": "object"}
                },
                "required": ["name", "env"]
            }
        });
        let (message, mode) = parse(&params);
        assert_eq!(message, "接続先を選んでください");
        let Mode::Form {
            fields,
            unsupported,
        } = mode
        else {
            panic!()
        };
        assert_eq!(unsupported, vec!["deep".to_owned()]);
        assert_eq!(fields.len(), 6);
        let field = |key: &str| fields.iter().find(|field| field.key == key).unwrap();
        assert_eq!(field("name").title, "名前");
        assert!(field("name").required);
        assert_eq!(field("age").default, Input::Text("20".to_owned()));
        assert_eq!(field("ok").default, Input::Flag(true));
        assert_eq!(
            field("env").kind,
            Kind::Select(vec![
                Choice {
                    value: "dev".to_owned(),
                    label: "開発".to_owned()
                },
                Choice {
                    value: "prod".to_owned(),
                    label: "本番".to_owned()
                },
            ])
        );
        let Kind::Multi {
            choices, max_items, ..
        } = &field("tags").kind
        else {
            panic!()
        };
        assert_eq!(choices[0].label, "A");
        assert_eq!(choices[1].label, "b");
        assert_eq!(*max_items, Some(1));
    }

    #[test]
    fn 入力を確かめて送る中身にする() {
        let (fields, _) = fields_of(Some(&json!({
            "properties": {
                "name": {"type": "string", "minLength": 2},
                "mail": {"type": "string", "format": "email"},
                "age": {"type": "integer", "minimum": 0},
                "env": {"type": "string", "enum": ["dev", "prod"]},
                "tags": {"type": "array", "items": {"enum": ["a", "b"]}, "maxItems": 1}
            },
            "required": ["name", "env"]
        })));
        let index = |key: &str| fields.iter().position(|field| field.key == key).unwrap();
        let mut inputs: Vec<Input> = fields.iter().map(|field| field.default.clone()).collect();
        let problems = content(&fields, &inputs).unwrap_err();
        assert_eq!(problems[index("name")], Some(Problem::Required));
        assert_eq!(problems[index("env")], Some(Problem::Required));
        assert_eq!(problems[index("mail")], None);
        inputs[index("name")] = Input::Text("a".to_owned());
        inputs[index("mail")] = Input::Text("no-at".to_owned());
        inputs[index("age")] = Input::Text("1.5".to_owned());
        inputs[index("env")] = Input::Picks(vec!["prod".to_owned()]);
        inputs[index("tags")] = Input::Picks(vec!["a".to_owned(), "b".to_owned()]);
        let problems = content(&fields, &inputs).unwrap_err();
        assert_eq!(problems[index("name")], Some(Problem::TooShort(2)));
        assert_eq!(
            problems[index("mail")],
            Some(Problem::Format(Format::Email))
        );
        assert_eq!(problems[index("age")], Some(Problem::Integer));
        assert_eq!(problems[index("tags")], Some(Problem::TooMany(1)));
        inputs[index("name")] = Input::Text("hoge".to_owned());
        inputs[index("mail")] = Input::Text("a@example.com".to_owned());
        inputs[index("age")] = Input::Text("30".to_owned());
        inputs[index("tags")] = Input::Picks(vec!["b".to_owned()]);
        assert_eq!(
            content(&fields, &inputs).unwrap(),
            json!({"name": "hoge", "mail": "a@example.com", "age": 30, "env": "prod", "tags": ["b"]})
        );
    }

    #[test]
    fn url_の形は_http_と_https_だけ開ける() {
        let (_, mode) = parse(
            &json!({"mode": "url", "message": "ログイン", "url": "https://example.com/login", "elicitationId": "x"}),
        );
        assert_eq!(
            mode,
            Mode::Url {
                url: "https://example.com/login".to_owned(),
                openable: true
            }
        );
        assert!(!openable("javascript:alert(1)"));
        assert!(!openable("file:///etc/passwd"));
        assert_eq!(result(Reply::Decline), json!({"action": "decline"}));
        assert_eq!(
            result(Reply::Accept(json!({}))),
            json!({"action": "accept", "content": {}})
        );
    }

    #[test]
    fn 日付と日時と_uri_の形を確かめる() {
        assert!(valid_format(Format::Date, "2026-12-13"));
        assert!(!valid_format(Format::Date, "2026/12/13"));
        assert!(valid_format(Format::DateTime, "2026-12-13T09:30:00+09:00"));
        assert!(!valid_format(Format::DateTime, "2026-12-13"));
        assert!(valid_format(Format::Uri, "https://example.com"));
        assert!(!valid_format(Format::Uri, "example dot com"));
    }
}
