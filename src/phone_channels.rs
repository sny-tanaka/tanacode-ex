//! スマホからの投稿と、投稿への操作。スマホに出す中身は `core/phone/places.rs` で作ります。
//!
//! - 投稿は、Mac の入力欄と同じ `publish_with_images` を通ります（メンションした相手に届く決まりも同じ）。
//! - 編集と削除は、自分の投稿だけです（`channel::edit_post`・`delete_post` が書き手を確かめる）。カードの答えは、
//!   スマホに出していたカードの印が今のカードと同じときだけ受けます。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{self as ra, PhonePlace, PhoneRequest, PostDeed, PostRequest, SendOutcome};
use serde_json::{Value, json};

impl TanacodeApp {
    /// スマホからの投稿。Mac の入力欄と同じ道で投稿し、メンションした相手に届けます。始められなければ、写しを送る前の形に
    /// 残してわけを返します（スマホは文と添付を入力欄に残す）。
    pub(super) fn post_from_phone(
        &mut self,
        place: &PhonePlace,
        request: &PhoneRequest,
        now: f64,
    ) -> SendOutcome {
        let found = place
            .posts()
            .and_then(|(channel, root)| Some((self.core.phone_channel(channel)?, root)));
        let Some((index, root)) = found else {
            return SendOutcome::refused(self.core.l.t("remote_app_not_found"));
        };
        let gone = |root: &str| {
            self.core.channels[index]
                .find_any(root)
                .is_none_or(|post| post.parent.is_some())
        };
        if root.is_some_and(gone) {
            return SendOutcome::refused(self.core.l.t("remote_app_not_found"));
        }
        let (items, shown_once) = match self.phone_attachments(&request.files) {
            Ok(found) => found,
            Err(refused) => return refused,
        };
        let Some(placed) = self.place_attachments("post", &items) else {
            return SendOutcome::refused(self.core.l.t("post_images_failed"));
        };
        self.publish_with_images(
            index,
            Member::User,
            NewPost {
                text: request.text.clone(),
                parts: request.parts(),
                parent: root.map(str::to_owned),
                images: PostImages::Saved(placed.names),
                files: Vec::new(),
                quote: request.quote.clone(),
            },
            now,
        );
        shown_once.iter().for_each(|file| file.discard());
        SendOutcome::Started
    }

    /// 投稿への操作をして、返事をします。返事の `state` は、済んだ（`done`）・断った（`refused` とわけ）・もう無い
    /// （`gone`）・全文（`text`）のどれか。
    pub(super) fn answer_post_request(&mut self, request: &PostRequest, now: f64) {
        let value = match self.core.phone_channel(&request.channel) {
            Some(index) => self.do_post_deed(index, &request.post, &request.deed, now),
            None => json!({ "state": "gone" }),
        };
        request.answer.send(value);
    }

    fn do_post_deed(&mut self, index: usize, post: &str, deed: &PostDeed, now: f64) -> Value {
        let done = || json!({ "state": "done" });
        let gone = || json!({ "state": "gone" });
        let refused = |reason: String| json!({ "state": "refused", "reason": reason });
        let live = self.core.channels[index]
            .find_any(post)
            .filter(|post| !post.deleted())
            .map(|post| (post.parent.clone(), post.author.clone(), post.text.clone()));
        let Some((root, author, text)) = live else {
            return gone();
        };
        match deed {
            PostDeed::React { stamp, on } => {
                match self.react(index, post, stamp, Member::User, *on, now) {
                    Ok(_) => done(),
                    Err(reason) => refused(reason),
                }
            }
            PostDeed::Edit { text: new } => {
                if author != Member::User {
                    return refused(self.core.l.t("remote_app_not_own"));
                }
                match self.on_core(|core| core.edit_own_post(index, post, new.clone())) {
                    Ok(Some(Ok(_))) => done(),
                    Ok(Some(Err(reason))) => refused(reason),
                    Ok(None) => gone(),
                    Err(_) => refused(self.core.l.t("remote_app_error_failed")),
                }
            }
            PostDeed::Delete => {
                if author != Member::User {
                    return refused(self.core.l.t("remote_app_not_own"));
                }
                match self.delete_post(index, post, &Member::User) {
                    Ok(Ok(())) => done(),
                    Ok(Err(reason)) => refused(reason),
                    Err(_) => refused(self.core.l.t("remote_app_error_failed")),
                }
            }
            PostDeed::Read => {
                // スマホに出ていた最後の投稿のあとに、もう次が来ていれば進めない（それも出てから、また頼まれる）。
                // 根の投稿だけを読んだとき（スレッドの画面の一番上）は、返信の既読は動かさない。
                let place = root.as_deref();
                let last = self.core.channels[index]
                    .posts
                    .iter()
                    .rev()
                    .find(|other| other.parent.as_deref() == place && !other.deleted());
                if last.is_some_and(|last| last.id == post) {
                    self.on_core(|core| core.read_to_end(index, place));
                    let id = self.core.channels[index].id.clone();
                    self.core
                        .notices
                        .retain(|notice| notice.channel != id || notice.root.as_deref() != place);
                }
                done()
            }
            PostDeed::Save { on } => {
                let channel = self.core.channels[index].id.clone();
                if *on {
                    self.core.saved.save(post, &channel, store::now_secs());
                } else {
                    self.core.saved.remove(post);
                }
                self.save_saved();
                done()
            }
            PostDeed::Text => json!({ "state": "text", "text": text }),
            PostDeed::Quote { pick } => self.quote_post_for_phone(index, post, *pick),
            PostDeed::Remind { at } => {
                let now = store::now_secs();
                if at.is_some_and(|at| at <= now) {
                    return refused(self.core.l.t("schedule_past"));
                }
                let channel = self.core.channels[index].id.clone();
                match at {
                    Some(at) => self.core.saved.remind(post, &channel, *at, now),
                    None => self.core.saved.cancel_remind(post),
                }
                self.save_saved();
                done()
            }
            PostDeed::Done { on } => {
                if self.core.saved.get(post).is_none() {
                    return gone();
                }
                let (channel, now) = (self.core.channels[index].id.clone(), store::now_secs());
                if *on {
                    self.core.saved.done(post, now);
                } else {
                    // 完了を外して戻す（知らせる時刻は残る）。
                    self.core.saved.save(post, &channel, now);
                }
                self.save_saved();
                done()
            }
            PostDeed::ThreadName { name } => {
                if root.is_some() {
                    return gone();
                }
                if self.name_thread(index, post, name) {
                    done()
                } else {
                    refused(self.core.l.t("save_failed"))
                }
            }
            PostDeed::CardText { id } => {
                let Some(card) = self.waiting_card(index, post, id) else {
                    return gone();
                };
                let crate::card::CardKind::Permission {
                    description,
                    detail,
                    ..
                } = &card.kind
                else {
                    return gone();
                };
                PhonePermission::of(description.as_deref(), detail)
                    .whole()
                    .unwrap_or_else(gone)
            }
            PostDeed::Permission { id, reply, whole } => {
                let Some(card) = self.waiting_card(index, post, id) else {
                    return gone();
                };
                let crate::card::CardKind::Permission {
                    description,
                    detail,
                    ..
                } = &card.kind
                else {
                    return gone();
                };
                if !PhonePermission::of(description.as_deref(), detail).accepts(reply, *whole) {
                    return refused(self.core.l.t("remote_app_permission_unread"));
                }
                let Some(answer) = phone_permission(detail, reply) else {
                    return gone();
                };
                self.answer_card(index, post, CardReply::Permission(answer));
                done()
            }
            PostDeed::Question { id, answers } => {
                let Some(card) = self.waiting_card(index, post, id) else {
                    return gone();
                };
                let crate::card::CardKind::Question { questions } = &card.kind else {
                    return gone();
                };
                let reply = match answers {
                    None => CardReply::Dismiss,
                    Some(answers) => match phone_answers(questions, answers) {
                        Some(answers) => CardReply::Question(answers),
                        None => return refused(self.core.l.t("remote_app_error_bad_request")),
                    },
                };
                self.answer_card(index, post, reply);
                done()
            }
        }
    }

    /// 答えを待っているカードのうち、スマホに出していた物（印 `id`）と同じ物。
    fn waiting_card(&self, index: usize, post: &str, id: &str) -> Option<crate::card::Card> {
        let post = self.core.channels[index].find(post)?;
        let card = post.card.as_ref().filter(|card| card.waiting())?;
        (card_id(post, card) == id).then(|| card.clone())
    }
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
