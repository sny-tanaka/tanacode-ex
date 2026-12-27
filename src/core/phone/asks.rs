//! スマホに出す、エージェントが人を待っている頼みと、その答え。
//!
//! - 確認（許可・拒否）と質問、MCP サーバーの質問（elicitation）、ブラウザの操作の頼みは、スマホから答えられます。項目の値は Mac の側で確かめ、
//!   誤りがあれば項目ごとの理由を返します。
//! - MCP のログインとキーの入力は Mac だけで行います。スマホには、待っていることとサーバーの名前だけを出します。
//! - ページを開く質問は、URL に一時的な鍵が入ることがあるため、スマホにはホスト名だけを出し、開くのは Mac で行います。

use super::{PhonePermission, remote_permission_id, remote_question_id};
use crate::{
    core::{Core, PendingElicitation, elicitation_id, elicitation_problem},
    elicitation::{self, Choice, Field, Input, Kind, Mode, Reply},
    l10n::L10n,
    permission::{PermissionAnswer, PermissionDetail, PermissionEngine},
    question,
    remote_app::{self as ra, AskDeed, AskRequest, ElicitationReply},
};
use serde_json::{Value, json};

impl Core {
    pub(super) fn answer_ask_request(&mut self, request: &AskRequest) {
        let value = self
            .take_ask_answer(request)
            .unwrap_or_else(|| json!({ "state": "gone" }));
        request.answer.send(value);
    }

    /// 答えを渡します。もう待っていない（ほかで答えた・止めている）頼みなら `None`。
    fn take_ask_answer(&mut self, request: &AskRequest) -> Option<Value> {
        let index = self.agent_index(&request.agent)?;
        if self.agents[index].archived {
            return None;
        }
        // 止めている間は答えを渡さない（Mac でもボタンを押せない）。
        if self.agents[index].stopping() {
            return None;
        }
        match &request.deed {
            AskDeed::Browser { done, reason } => {
                let key = &self.agents[index].key;
                let ask = self.browsers.ask(key)?;
                if ask.id.to_string() != request.id {
                    return None;
                }
                self.browsers.answer_ask(key, ask.id, *done, reason);
            }
            AskDeed::Elicitation(reply) => {
                let pending = self.agents[index].pending_elicitation.as_ref()?;
                if elicitation_id(pending) != request.id {
                    return None;
                }
                let reply = match reply {
                    ElicitationReply::Decline => Reply::Decline,
                    ElicitationReply::Cancel => Reply::Cancel,
                    ElicitationReply::Send(values) => {
                        match form_content(&self.l, pending, values) {
                            Ok(content) => Reply::Accept(content),
                            Err(refusal) => return Some(refusal),
                        }
                    }
                };
                let card = pending.number;
                self.agents[index].answer_elicitation(card, reply)?;
            }
            AskDeed::PermissionText => {
                let pending = self.agents[index].pending_permission.as_ref()?;
                if remote_permission_id(pending) != request.id {
                    return None;
                }
                return PhonePermission::of(pending.description.as_deref(), &pending.detail)
                    .whole();
            }
            AskDeed::Permission { reply, whole } => {
                let target = &mut self.agents[index];
                let pending = target.pending_permission.as_ref()?;
                if remote_permission_id(pending) != request.id {
                    return None;
                }
                let shown = PhonePermission::of(pending.description.as_deref(), &pending.detail);
                if !shown.accepts(reply, *whole) {
                    return Some(json!({
                        "state": "refused",
                        "reason": self.l.t("remote_app_permission_unread"),
                    }));
                }
                let answer = phone_permission(&pending.detail, reply)?;
                let card = pending.number;
                target.answer_permission(card, answer);
            }
            AskDeed::Question(answers) => {
                let target = &mut self.agents[index];
                let pending = target.pending_question.as_ref()?;
                if remote_question_id(pending) != request.id {
                    return None;
                }
                let card = pending.number;
                match answers {
                    None => target.dismiss_question(card, &self.l),
                    Some(answers) => {
                        let questions = &pending.request.questions;
                        let Some(answers) = phone_answers(questions, answers) else {
                            return Some(json!({
                                "state": "refused",
                                "reason": self.l.t("remote_app_error_bad_request"),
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

/// スマホの確認への答えを、Mac の答えにします（「今後は聞かない」を出していない確認への、その答えは受けない）。
pub(super) fn phone_permission(
    detail: &PermissionDetail,
    reply: &ra::PermissionReply,
) -> Option<PermissionAnswer> {
    match reply {
        ra::PermissionReply::Allow => Some(PermissionAnswer::Allow),
        ra::PermissionReply::AllowForSession => {
            PermissionEngine::can_remember(detail).then_some(PermissionAnswer::AllowForSession)
        }
        ra::PermissionReply::Deny(reason) => Some(PermissionAnswer::Deny(reason.clone())),
    }
}

/// スマホの質問への答えを、質問ごとの答えにします。数が違う・答えていない質問があれば `None`。
pub(super) fn phone_answers(
    questions: &[question::Question],
    answers: &[ra::QuestionDraft],
) -> Option<Vec<question::Answer>> {
    if answers.len() != questions.len() {
        return None;
    }
    questions
        .iter()
        .zip(answers)
        .map(|(question, answer)| {
            let mut draft = question::Draft::default();
            for label in &answer.picked {
                if question.options.iter().any(|option| &option.label == label) {
                    draft.pick(question, label);
                }
            }
            draft.text = answer.text.clone();
            draft.answered().then(|| draft.answer(question))
        })
        .collect()
}
