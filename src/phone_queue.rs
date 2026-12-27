//! 順番待ちの依頼の見出しと、スマホからの操作（取り消し・「始める」・「続ける」の帯の答え・中断）。
//!
//! - 見出し（[`QueueHead`]）は、Mac の入力欄の上の一覧とスマホの会話の下の一覧で同じ物を使います。
//! - スマホからの操作は、返事を待つ頼み（`remote_app::QueueRequest`）です。どれも、押したときに見えていた物の ID（依頼・
//!   止めている先頭の依頼・作業）を付けて届き、今の物と違えば何もしません（二度押しや、並びが変わったあとに届いた物が、
//!   別の依頼や次の作業に効かない）。
//! - 取り消しは 2 段です。`Take` で、依頼を受け箱に残したまま、始めない印（`Typed::leaving`）を付け、文と、添付の送る前の写しを
//!   返します。スマホが受け取ったと返す `Taken` で、受け箱から外します。間でつながりが切れても、文は受け箱かスマホのどちらかに
//!   必ずあります（スマホは同じ印で頼み直す。スマホが戻らなければ、Mac でもほかのスマホでも、もう一度取り消せる）。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::QueueAction;
use serde_json::{Value, json};

impl TanacodeApp {
    /// スマホの会話に出す、順番待ちまわりの欄（`head` に足す物）。
    pub(super) fn queue_for_phone(&self, index: usize) -> Value {
        let agent = &self.core.agents[index];
        let rows: Vec<Value> = agent
            .queue_rows()
            .filter_map(|(delivery, unsure)| {
                let typed = delivery.typed()?;
                let quote = entry_quote::of_delivery(delivery)
                    .map(|quote| self.core.entry_quote_view(index, &quote));
                let label = |view: &QuoteView| view.boxed_label(&self.core.l);
                Some(json!({
                    // 付いている引用の、読み上げの 1 行（無ければ null）と、一部だけの引用なら「一部」。
                    "quote": quote.as_ref().map(|view| truncate_chars(&label(view), 200)),
                    "quote_tag": quote.as_ref().and_then(|view| view.tag.as_ref()),
                    "id": typed.id,
                    "text": truncate_chars(first_line(&self.core.queued_text(delivery)), 200),
                    "attached": !delivery.images.is_empty(),
                    "leaving": typed.leaving.is_some(),
                    // 接続に渡したので、もう取り消せない。
                    "handing": agent.hands_over(&typed.id),
                    // 届いたか分からない。もう一度送るか取り消すかを人が選ぶ。
                    "unsure": unsure,
                }))
            })
            .collect();
        let queue = (!rows.is_empty()).then(|| {
            let head = self.core.queue_head(index);
            json!({
                "title": head.title,
                "note": head.note,
                "start": head.start,
                "rows": rows,
            })
        });
        json!({
            // 今の作業の印（中断が、押したときに見えていた作業だけに効くように）。
            "run": agent.busy.then_some(&agent.run_id),
            "stopping": agent.stopping(),
            "next_waits": agent.busy && self.core.next_waits(index),
            "offer": agent.resume_offer && !agent.busy,
            "queue": queue,
            "queue_seq": agent.queue_seq,
        })
    }

    /// スマホからの、順番待ちの操作（と、会話の行の引用・全文のコピー。`entry_quote`）に応えます。
    pub(super) fn answer_queue_request(&mut self, index: usize, action: &QueueAction) -> Value {
        // 待っている依頼を始める・止まった受け箱を動かすのは、次のフレームの `handle_events`。
        self.ctx.request_repaint();
        match action {
            QueueAction::Take { id, token } => return self.take_queued(index, id, token),
            QueueAction::Taken { id, token } => return self.queued_taken(index, id, token),
            QueueAction::QuoteRow { row, pick } => return self.quote_phone_row(index, row, *pick),
            QueueAction::RowText { row } => return self.phone_row_text(index, row),
            QueueAction::Start { id } => {
                if self.core.queue_head(index).start.as_ref() == Some(id) {
                    self.core.agents[index].latest += 1;
                    self.release_typed(index);
                }
            }
            QueueAction::Resend { id } => self.resend_unsure(index, id),
            QueueAction::Offer { resume } => {
                if self.core.agents[index].resume_offer && !self.core.agents[index].busy {
                    if *resume {
                        self.resume_interrupted(index);
                    } else {
                        self.release_typed(index);
                    }
                }
            }
            QueueAction::Stop { run } => {
                if self.core.agents[index].busy && self.core.agents[index].run_id == *run {
                    self.cancel_agent(index);
                }
            }
        }
        json!({})
    }

    fn queued_position(&self, index: usize, id: &str) -> Option<usize> {
        self.core.agents[index]
            .inbox
            .iter()
            .position(|delivery| delivery.typed().is_some_and(|typed| typed.id == id))
    }

    /// 取り消しの 1 段目。何度頼まれても、同じ依頼の文と添付を返します（あとから頼んだスマホの物になる）。
    fn take_queued(&mut self, index: usize, id: &str, token: &str) -> Value {
        // 届いたか分からない依頼も、取り消す途中の印を付けて受け箱に入れる（印がある間は始まらない）。
        self.core.agents[index].requeue_unsure(id);
        let Some(position) = self.queued_position(index, id) else {
            let started = self
                .core
                .queue_ends
                .iter()
                .any(|(ended, end)| ended == id && *end == QueueEnd::Started)
                || self.core.agents[index].hands_over(id);
            return json!({ "state": if started { "started" } else { "gone" } });
        };
        let delivery = &mut self.core.agents[index].inbox[position];
        let DeliveryReason::Typed(typed) = &mut delivery.reason else {
            return json!({ "state": "gone" });
        };
        typed.leaving = Some(token.to_owned());
        let (stored, names) = (delivery.images.clone(), typed.image_names.clone());
        let text = delivery.text.clone();
        // 人が打っていない部分も渡す（スマホは送り直すときに返す。分けられない文なら null）。
        let inserted = crate::judge::TextPart::list_value(&delivery.parts.inserted());
        let quote = entry_quote::of_delivery(delivery);
        self.save_agent(index);
        let (files, lost) = self.drafts_for_phone(&stored, &names);
        let mut value = json!({
            "state": "returning", "text": text, "inserted": inserted, "files": files, "lost": lost
        });
        // 引用は ID と、札に出す中身で渡し、送り直すときに ID が戻って来る。
        if let Some(quote) = quote {
            let view = self.core.entry_quote_view(index, &quote);
            value["quote"] = entry_quote::for_phone(&self.core.l, (&quote.post, quote.part), &view);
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
                .core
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
            let end = self
                .core
                .queue_ends
                .iter()
                .rev()
                .find(|(ended, _)| ended == id);
            return state(
                end.is_none_or(|(_, end)| matches!(end, QueueEnd::Taken(by) if by == token)),
            );
        };
        let mine = self.core.agents[index].inbox[position]
            .typed()
            .is_some_and(|typed| typed.leaving.as_deref() == Some(token));
        if !mine {
            return state(false);
        }
        if let Some(delivery) = self.core.agents[index].inbox.remove(position) {
            self.core
                .note_queue_end(id.to_owned(), QueueEnd::Taken(token.to_owned()));
            self.save_agent(index);
            // スマホには送る前の写しを別に渡してある。
            if let Some(dir) = &self.core.post_images_dir {
                crate::post_image::remove(dir, &delivery.images);
            }
        }
        state(true)
    }
}
