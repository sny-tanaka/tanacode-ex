//! スマホからの投稿と、投稿への操作。スマホに出す中身は `core/phone/places.rs` で作ります。
//!
//! - 投稿は、Mac の入力欄と同じ `publish_with_images` を通ります（メンションした相手に届く決まりも同じ）。
//! - 編集と削除は、自分の投稿だけです（`channel::edit_post`・`delete_post` が書き手を確かめる）。カードの答えは、
//!   スマホに出していたカードの印が今のカードと同じときだけ受けます。

use crate::{
    channel::Member,
    core::{CardReply, Core, PhonePermission, Shown, card_id},
    remote_app::{PostDeed, PostRequest},
    store,
};
use serde_json::{Value, json};

impl Core {
    /// 投稿への操作をして、返事をします。返事の `state` は、済んだ（`done`）・断った（`refused` とわけ）・もう無い
    /// （`gone`）・全文（`text`）のどれか。
    pub(super) fn answer_post_request(&mut self, request: &PostRequest, shown: &Shown) {
        let value = match self.phone_channel(&request.channel) {
            Some(index) => self.do_post_deed(index, &request.post, &request.deed, shown),
            None => json!({ "state": "gone" }),
        };
        request.answer.send(value);
    }

    fn do_post_deed(&mut self, index: usize, post: &str, deed: &PostDeed, shown: &Shown) -> Value {
        let done = || json!({ "state": "done" });
        let gone = || json!({ "state": "gone" });
        let refused = |reason: String| json!({ "state": "refused", "reason": reason });
        let live = self.channels[index]
            .find_any(post)
            .filter(|post| !post.deleted())
            .map(|post| (post.parent.clone(), post.author.clone(), post.text.clone()));
        let Some((root, author, text)) = live else {
            return gone();
        };
        match deed {
            PostDeed::React { stamp, on } => {
                match self.react(index, post, stamp, Member::User, *on, shown) {
                    Ok(_) => done(),
                    Err(reason) => refused(reason),
                }
            }
            PostDeed::Edit { text: new } => {
                if author != Member::User {
                    return refused(self.l.t("remote_app_not_own"));
                }
                match self.edit_own_post(index, post, new.clone()) {
                    Ok(Some(Ok(_))) => done(),
                    Ok(Some(Err(reason))) => refused(reason),
                    Ok(None) => gone(),
                    Err(_) => refused(self.l.t("remote_app_error_failed")),
                }
            }
            PostDeed::Delete => {
                if author != Member::User {
                    return refused(self.l.t("remote_app_not_own"));
                }
                match self.delete_post(index, post, &Member::User) {
                    Ok(Ok(())) => done(),
                    Ok(Err(reason)) => refused(reason),
                    Err(_) => refused(self.l.t("remote_app_error_failed")),
                }
            }
            PostDeed::Read => {
                // スマホに出ていた最後の投稿のあとに、もう次が来ていれば進めない（それも出てから、また頼まれる）。
                // 根の投稿だけを読んだとき（スレッドの画面の一番上）は、返信の既読は動かさない。
                let place = root.as_deref();
                let last = self.channels[index]
                    .posts
                    .iter()
                    .rev()
                    .find(|other| other.parent.as_deref() == place && !other.deleted());
                if last.is_some_and(|last| last.id == post) {
                    self.read_to_end(index, place);
                    let id = self.channels[index].id.clone();
                    self.notices
                        .retain(|notice| notice.channel != id || notice.root.as_deref() != place);
                }
                done()
            }
            PostDeed::Save { on } => {
                let channel = self.channels[index].id.clone();
                if *on {
                    self.saved.save(post, &channel, store::now_secs());
                } else {
                    self.saved.remove(post);
                }
                self.save_saved();
                done()
            }
            PostDeed::Text => json!({ "state": "text", "text": text }),
            PostDeed::Quote { pick } => self.quote_post_for_phone(index, post, *pick),
            PostDeed::Remind { at } => {
                let now = store::now_secs();
                if at.is_some_and(|at| at <= now) {
                    return refused(self.l.t("schedule_past"));
                }
                let channel = self.channels[index].id.clone();
                match at {
                    Some(at) => self.saved.remind(post, &channel, *at, now),
                    None => self.saved.cancel_remind(post),
                }
                self.save_saved();
                done()
            }
            PostDeed::Done { on } => {
                if self.saved.get(post).is_none() {
                    return gone();
                }
                let (channel, now) = (self.channels[index].id.clone(), store::now_secs());
                if *on {
                    self.saved.done(post, now);
                } else {
                    // 完了を外して戻す（知らせる時刻は残る）。
                    self.saved.save(post, &channel, now);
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
                    refused(self.l.t("save_failed"))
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
                    return refused(self.l.t("remote_app_permission_unread"));
                }
                let Some(answer) = super::asks::phone_permission(detail, reply) else {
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
                    Some(answers) => match super::asks::phone_answers(questions, answers) {
                        Some(answers) => CardReply::Question(answers),
                        None => return refused(self.l.t("remote_app_error_bad_request")),
                    },
                };
                self.answer_card(index, post, reply);
                done()
            }
        }
    }

    /// 答えを待っているカードのうち、スマホに出していた物（印 `id`）と同じ物。
    fn waiting_card(&self, index: usize, post: &str, id: &str) -> Option<crate::card::Card> {
        let post = self.channels[index].find(post)?;
        let card = post.card.as_ref().filter(|card| card.waiting())?;
        (card_id(post, card) == id).then(|| card.clone())
    }
}
