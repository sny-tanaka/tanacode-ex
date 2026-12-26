//! スマホに出す、エージェントが人を待っている頼みと、その答え。
//!
//! - 確認（許可・拒否）と質問、MCP サーバーの質問（elicitation）、ブラウザの操作の頼みは、スマホから答えられます。項目の値は Mac の側で確かめ、
//!   誤りがあれば項目ごとの理由を返します。
//! - MCP のログインとキーの入力は Mac だけで行います。スマホには、待っていることとサーバーの名前だけを出します。
//! - ページを開く質問は、URL に一時的な鍵が入ることがあるため、スマホにはホスト名だけを出し、開くのは Mac で行います。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::elicitation::{Choice, Field, Format, Input, Kind, Mode, Reply};
use crate::remote_app::{self as ra, AskDeed, AskRequest, ElicitationReply};
use serde_json::{Value, json};

impl TanacodeApp {
    /// エージェントの会話に出す頼み（Mac のセッション画面と同じ）。
    pub(super) fn phone_asks(&self, agent: &Agent) -> Vec<Value> {
        let mut asks = Vec::new();
        asks.extend(agent.pending_elicitation.as_ref().map(elicitation_ask));
        asks.extend(agent.browser_ask.and_then(|_| self.browser_ask(agent)));
        for server in &agent.login_cards {
            asks.push(json!({ "kind": "login", "server": server }));
        }
        for card in &agent.secret_cards {
            asks.push(json!({ "kind": "secret", "server": card.server }));
        }
        for ask in &mut asks {
            ask["agent"] = json!(agent.key);
        }
        asks
    }

    /// スレッドに出す頼み（Mac のスレッドの入力欄の上と同じ）。誰からの頼みかの名前を付ける。
    pub(super) fn phone_thread_asks(&self, here: &CardPost) -> Vec<Value> {
        let mut asks = Vec::new();
        for agent in &self.core.agents {
            let elicitation = agent
                .pending_elicitation
                .as_ref()
                .filter(|_| agent.elicitation_post.as_ref() == Some(here))
                .map(elicitation_ask);
            let browser = agent
                .browser_post
                .as_ref()
                .filter(|(id, card)| agent.browser_ask == Some(*id) && card == here)
                .and_then(|_| self.browser_ask(agent));
            for mut ask in elicitation.into_iter().chain(browser) {
                ask["agent"] = json!(agent.key);
                ask["name"] = json!(agent.name);
                asks.push(ask);
            }
        }
        asks
    }

    fn browser_ask(&self, agent: &Agent) -> Option<Value> {
        let ask = self.core.browsers.ask(&agent.key)?;
        Some(json!({
            "kind": "browser",
            "id": ask.id.to_string(),
            "message": ask.message,
        }))
    }

    pub(super) fn answer_ask_request(&mut self, request: &AskRequest) {
        let value = self
            .take_ask_answer(request)
            .unwrap_or_else(|| json!({ "state": "gone" }));
        request.answer.send(value);
    }

    /// 答えを渡します。もう待っていない（ほかで答えた・止めている）頼みなら `None`。
    fn take_ask_answer(&mut self, request: &AskRequest) -> Option<Value> {
        let index = self.core.agent_index(&request.agent)?;
        if self.core.agents[index].archived {
            return None;
        }
        // 止めている間は答えを渡さない（Mac でもボタンを押せない）。
        if self.core.agents[index].stopping() {
            return None;
        }
        match &request.deed {
            AskDeed::Browser { done, reason } => {
                let key = &self.core.agents[index].key;
                let ask = self.core.browsers.ask(key)?;
                if ask.id.to_string() != request.id {
                    return None;
                }
                self.core.browsers.answer_ask(key, ask.id, *done, reason);
            }
            AskDeed::Elicitation(reply) => {
                let pending = self.core.agents[index].pending_elicitation.as_ref()?;
                if elicitation_id(pending) != request.id {
                    return None;
                }
                let reply = match reply {
                    ElicitationReply::Decline => Reply::Decline,
                    ElicitationReply::Cancel => Reply::Cancel,
                    ElicitationReply::Send(values) => {
                        match form_content(&self.core.l, pending, values) {
                            Ok(content) => Reply::Accept(content),
                            Err(refusal) => return Some(refusal),
                        }
                    }
                };
                let card = pending.number;
                self.core.agents[index].answer_elicitation(card, reply)?;
            }
            AskDeed::PermissionText => {
                let pending = self.core.agents[index].pending_permission.as_ref()?;
                if remote_permission_id(pending) != request.id {
                    return None;
                }
                return phone_channels::PhonePermission::of(
                    pending.description.as_deref(),
                    &pending.detail,
                )
                .whole();
            }
            AskDeed::Permission { reply, whole } => {
                let target = &mut self.core.agents[index];
                let pending = target.pending_permission.as_ref()?;
                if remote_permission_id(pending) != request.id {
                    return None;
                }
                let shown = phone_channels::PhonePermission::of(
                    pending.description.as_deref(),
                    &pending.detail,
                );
                if !shown.accepts(reply, *whole) {
                    return Some(json!({
                        "state": "refused",
                        "reason": self.core.l.t("remote_app_permission_unread"),
                    }));
                }
                let answer = phone_channels::phone_permission(&pending.detail, reply)?;
                let card = pending.number;
                target.answer_permission(card, answer);
            }
            AskDeed::Question(answers) => {
                let target = &mut self.core.agents[index];
                let pending = target.pending_question.as_ref()?;
                if remote_question_id(pending) != request.id {
                    return None;
                }
                let card = pending.number;
                match answers {
                    None => target.dismiss_question(card, &self.core.l),
                    Some(answers) => {
                        let questions = &pending.request.questions;
                        let Some(answers) = phone_channels::phone_answers(questions, answers)
                        else {
                            return Some(json!({
                                "state": "refused",
                                "reason": self.core.l.t("remote_app_error_bad_request"),
                            }));
                        };
                        target.answer_question(card, answers);
                    }
                }
            }
        }
        Some(json!({ "state": "done" }))
    }
}

/// スマホで MCP サーバーの質問に答えるときの印。
pub(super) fn elicitation_id(pending: &PendingElicitation) -> String {
    let request = &pending.request;
    let content = [
        request.server.as_str(),
        &request.message,
        &format!("{:?}", request.mode),
    ];
    remote_card_id(this_run(), pending.number, &content)
}

fn elicitation_ask(pending: &PendingElicitation) -> Value {
    let request = &pending.request;
    let mut ask = json!({
        "kind": "elicitation",
        "id": elicitation_id(pending),
        "server": request.server,
        "message": ra::clip(&request.message),
    });
    match &request.mode {
        Mode::Form {
            fields,
            unsupported,
        } => {
            ask["fields"] = fields.iter().map(phone_field).collect();
            ask["unsupported"] = json!(unsupported);
        }
        Mode::Url { url, .. } => ask["host"] = json!(host_of(url)),
    }
    ask
}

/// URL のホスト名。パスやクエリは、一時的な鍵が入ることがあるので出さない。
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.rsplit('@').next().unwrap_or_default()
}

fn phone_field(field: &Field) -> Value {
    let choices = |choices: &[Choice]| -> Value {
        choices
            .iter()
            .map(|choice| json!({ "id": choice.value, "label": choice.label }))
            .collect()
    };
    let mut value = json!({
        "title": field.title,
        "description": field.description,
        "required": field.required,
        "value": match &field.default {
            Input::Text(text) => json!(text),
            Input::Flag(flag) => json!(flag),
            Input::Picks(picks) => json!(picks),
        },
    });
    value["kind"] = json!(match &field.kind {
        Kind::Text { format, .. } => match format {
            None => "text",
            Some(Format::Email) => "email",
            Some(Format::Uri) => "url",
            Some(Format::Date) => "date",
            Some(Format::DateTime) => "datetime-local",
        },
        Kind::Number { .. } => "number",
        Kind::Boolean => "boolean",
        Kind::Select(list) => {
            value["choices"] = choices(list);
            "select"
        }
        Kind::Multi { choices: list, .. } => {
            value["choices"] = choices(list);
            "multi"
        }
    });
    value
}

/// スマホの値を、項目の形に直します（形が違う・選択肢に無い値なら `None`）。
fn phone_input(field: &Field, value: &Value) -> Option<Input> {
    let picks = |choices: &[Choice]| {
        value
            .as_array()?
            .iter()
            .map(|pick| {
                let pick = pick.as_str()?;
                choices
                    .iter()
                    .any(|choice| choice.value == pick)
                    .then(|| pick.to_owned())
            })
            .collect::<Option<Vec<_>>>()
            .map(Input::Picks)
    };
    match &field.kind {
        Kind::Text { .. } | Kind::Number { .. } => {
            value.as_str().map(|text| Input::Text(text.to_owned()))
        }
        Kind::Boolean => value.as_bool().map(Input::Flag),
        Kind::Select(choices) | Kind::Multi { choices, .. } => picks(choices),
    }
}

/// フォームの値を確かめ、サーバーに送る中身にします。送れないときは、スマホへの返事（項目ごとの理由など）を返します。
fn form_content(l: &L10n, pending: &PendingElicitation, values: &[Value]) -> Result<Value, Value> {
    let refused = || json!({ "state": "refused", "reason": l.t("remote_app_error_bad_request") });
    let Mode::Form {
        fields,
        unsupported,
    } = &pending.request.mode
    else {
        // ページを開くのは Mac だけ。
        return Err(refused());
    };
    if !unsupported.is_empty() || values.len() != fields.len() {
        return Err(refused());
    }
    let inputs: Vec<Input> = fields
        .iter()
        .zip(values)
        .map(|(field, value)| phone_input(field, value))
        .collect::<Option<_>>()
        .ok_or_else(refused)?;
    elicitation::content(fields, &inputs).map_err(|problems| {
        json!({
            "state": "invalid",
            "problems": problems
                .iter()
                .map(|problem| problem.as_ref().map(|problem| elicitation_problem(l, problem)))
                .collect::<Vec<_>>(),
        })
    })
}
