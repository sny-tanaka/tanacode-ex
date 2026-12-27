//! 順番待ちの依頼への、スマホからの操作（取り消し・「始める」・「続ける」の帯の答え・中断）。
//!
//! - スマホからの操作は、返事を待つ頼み（`remote_app::QueueRequest`）です。どれも、押したときに見えていた物の ID（依頼・
//!   止めている先頭の依頼・作業）を付けて届き、今の物と違えば何もしません（二度押しや、並びが変わったあとに届いた物が、
//!   別の依頼や次の作業に効かない）。
//! - 取り消しは 2 段です。`Take` で、依頼を受け箱に残したまま、始めない印（`Typed::leaving`）を付け、文と、添付の送る前の写しを
//!   返します。スマホが受け取ったと返す `Taken` で、受け箱から外します。間でつながりが切れても、文は受け箱かスマホのどちらかに
//!   必ずあります（スマホは同じ印で頼み直す。スマホが戻らなければ、Mac でもほかのスマホでも、もう一度取り消せる）。

use crate::{
    channel::PostQuote,
    core::{ChatItem, Core, QueueEnd, for_phone, of_delivery},
    part::Fit,
    remote_app::{Pick, QueueAction, clip},
    store::DeliveryReason,
};
use serde_json::{Value, json};

impl Core {
    /// スマホからの、順番待ちの操作（と、会話の行の引用・全文のコピー）に応えます。
    pub(crate) fn answer_queue_request(&mut self, index: usize, action: &QueueAction) -> Value {
        // 待っている依頼を始める・止まった受け箱を動かすのは、次に進めるとき（`Core::receive`）。
        self.wake_after(std::time::Duration::ZERO);
        match action {
            QueueAction::Take { id, token } => return self.take_queued(index, id, token),
            QueueAction::Taken { id, token } => return self.queued_taken(index, id, token),
            QueueAction::QuoteRow { row, pick } => return self.quote_phone_row(index, row, *pick),
            QueueAction::RowText { row } => return self.phone_row_text(index, row),
            QueueAction::Start { id } => {
                if self.queue_head(index).start.as_ref() == Some(id) {
                    self.agents[index].latest += 1;
                    self.release_typed(index);
                }
            }
            QueueAction::Resend { id } => self.resend_unsure(index, id),
            QueueAction::Offer { resume } => {
                if self.agents[index].resume_offer && !self.agents[index].busy {
                    if *resume {
                        self.resume_interrupted(index);
                    } else {
                        self.release_typed(index);
                    }
                }
            }
            QueueAction::Stop { run } => {
                if self.agents[index].busy && self.agents[index].run_id == *run {
                    self.cancel_agent(index);
                }
            }
        }
        json!({})
    }

    fn queued_position(&self, index: usize, id: &str) -> Option<usize> {
        self.agents[index]
            .inbox
            .iter()
            .position(|delivery| delivery.typed().is_some_and(|typed| typed.id == id))
    }

    /// 取り消しの 1 段目。何度頼まれても、同じ依頼の文と添付を返します（あとから頼んだスマホの物になる）。
    fn take_queued(&mut self, index: usize, id: &str, token: &str) -> Value {
        // 届いたか分からない依頼も、取り消す途中の印を付けて受け箱に入れる（印がある間は始まらない）。
        self.agents[index].requeue_unsure(id);
        let Some(position) = self.queued_position(index, id) else {
            let started = self
                .queue_ends
                .iter()
                .any(|(ended, end)| ended == id && *end == QueueEnd::Started)
                || self.agents[index].hands_over(id);
            return json!({ "state": if started { "started" } else { "gone" } });
        };
        let delivery = &mut self.agents[index].inbox[position];
        let DeliveryReason::Typed(typed) = &mut delivery.reason else {
            return json!({ "state": "gone" });
        };
        typed.leaving = Some(token.to_owned());
        let (stored, names) = (delivery.images.clone(), typed.image_names.clone());
        let text = delivery.text.clone();
        // 人が打っていない部分も渡す（スマホは送り直すときに返す。分けられない文なら null）。
        let inserted = crate::judge::TextPart::list_value(&delivery.parts.inserted());
        let quote = of_delivery(delivery);
        self.save_agent(index);
        let (files, lost) = self.drafts_for_phone(&stored, &names);
        let mut value = json!({
            "state": "returning", "text": text, "inserted": inserted, "files": files, "lost": lost
        });
        // 引用は ID と、札に出す中身で渡し、送り直すときに ID が戻って来る。
        if let Some(quote) = quote {
            let view = self.entry_quote_view(index, &quote);
            value["quote"] = for_phone(&self.l, (&quote.post, quote.part), &view);
        }
        value
    }

    /// 送った添付の写しを、送る前の添付としてスマホに渡す形にします（渡せるもの・写せなかったものの名前）。
    /// `originals` は、貼った画像の元の名前。
    pub(super) fn drafts_for_phone(
        &self,
        stored: &[String],
        originals: &[String],
    ) -> (Vec<Value>, Vec<String>) {
        let mut originals = originals.iter();
        let (mut files, mut lost) = (Vec::new(), Vec::new());
        for stored in stored {
            let name = if crate::post_file::is_file(stored) {
                crate::post_file::display_name(stored)
            } else {
                originals.next().map_or(stored.as_str(), String::as_str)
            };
            let copy = self
                .post_images_dir
                .as_deref()
                .and_then(|dir| crate::post_file::copy_as_draft(dir, stored, name).ok());
            match copy {
                Some(file) => files.push(json!({ "file": file, "name": name })),
                None => lost.push(name.to_owned()),
            }
        }
        (files, lost)
    }

    /// 取り消しの 2 段目。スマホが文と添付を受け取ったので、受け箱から外します。`returned` なら、スマホは入力欄に戻してよく、
    /// `gone` なら、ほかの画面が先に取り消したので捨てます。Mac を起動し直して覚えていないときは、失うより 2 か所に出る方を
    /// 選び、`returned` と答えます。
    fn queued_taken(&mut self, index: usize, id: &str, token: &str) -> Value {
        let state = |mine: bool| json!({ "state": if mine { "returned" } else { "gone" } });
        let Some(position) = self.queued_position(index, id) else {
            let end = self.queue_ends.iter().rev().find(|(ended, _)| ended == id);
            return state(
                end.is_none_or(|(_, end)| matches!(end, QueueEnd::Taken(by) if by == token)),
            );
        };
        let mine = self.agents[index].inbox[position]
            .typed()
            .is_some_and(|typed| typed.leaving.as_deref() == Some(token));
        if !mine {
            return state(false);
        }
        if let Some(delivery) = self.agents[index].inbox.remove(position) {
            self.note_queue_end(id.to_owned(), QueueEnd::Taken(token.to_owned()));
            self.save_agent(index);
            // スマホには送る前の写しを別に渡してある。
            if let Some(dir) = &self.post_images_dir {
                crate::post_image::remove(dir, &delivery.images);
            }
        }
        state(true)
    }

    /// スマホの画面で行 `row` を引用した: 候補を行の ID にして保存し、札に出す中身を返します（Mac の入力欄には触らない）。
    /// Mac を起動し直した・行が無くなったあとに古い画面から届いた物は、別の行に当てずに `gone` と答えます。`pick` は、選んだ所
    /// だけの引用（今の行の文に当てられなければ、全体の引用になる）。
    fn quote_phone_row(&mut self, index: usize, row: &str, pick: Pick) -> Value {
        let named = self.read_conversation(index).then(|| {
            let agent = &self.agents[index];
            let (at, text) = agent.named_row(row)?;
            let fit = match pick {
                Pick::Whole => Fit::All,
                Pick::Spot(spot) => {
                    let plain = matches!(agent.items[at], ChatItem::User(_));
                    spot.fit(text, &clip(text), plain)
                }
                Pick::Kept(part) => Fit::Part(part),
            };
            Some((at, fit))
        });
        let Some((at, fit)) = named.flatten() else {
            return json!({ "state": "gone" });
        };
        if self.agents[index]
            .item_marks
            .get(&at)
            .is_none_or(|mark| mark.id.is_none())
        {
            self.agents[index].item_id(at);
            self.save_agent(index);
        }
        let part = fit.part();
        let quote = PostQuote {
            post: row.to_owned(),
            part,
        };
        let view = self.entry_quote_view(index, &quote);
        let quote = for_phone(&self.l, (row, part), &view);
        // `fit` は、全体の引用になったのが、選んだとおりか、当てられなかったからか（以前のバージョンの画面は読み飛ばす）。
        json!({ "state": "quoted", "quote": quote, "fit": fit.name() })
    }

    /// スマホの画面で行 `row` の全文をコピーする: 切っていない文を返します。
    fn phone_row_text(&mut self, index: usize, row: &str) -> Value {
        let text = self
            .read_conversation(index)
            .then(|| self.agents[index].named_row(row).map(|(_, text)| text));
        match text.flatten() {
            Some(text) => json!({ "state": "text", "text": text }),
            None => json!({ "state": "gone" }),
        }
    }
}
