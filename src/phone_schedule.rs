//! スマホからの予約: チャンネルとスレッドへの予約投稿と、エージェントへの予約送信。
//!
//! - 返事を待つ依頼（`remote_app::ScheduleRequest`）です。予約の保存・時刻の見回り・送信は Mac の予約（`scheduled`）と同じです。
//! - 予約の一覧は、会話とチャンネルの頭の `scheduled` に入れて送ります。
//! - 自分の予約を取り消すと、文・添付・引用をスマホの入力欄に戻します。途中で切れても文を失わないよう、先に中身を渡し（`Take`）、
//!   スマホが受け取ってから取り消します（`Cancel`）。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{self as ra, PhonePlace, ScheduleDeed, ScheduleRequest, SendOutcome};
use crate::scheduled::State;
use serde_json::{Value, json};

/// 予約の行に出す文の長さ（字）。
const ROW_CHARS: usize = 300;

impl TanacodeApp {
    pub(super) fn answer_schedule_request(&mut self, request: &ScheduleRequest) {
        let now = store::now_secs();
        let value = match PhonePlace::parse(&request.place) {
            Some(place) => self.schedule_post_deed(&place, &request.deed, now),
            None => match self.live_agent(&request.place) {
                Some(index) => self.schedule_agent_deed(index, &request.deed, now),
                None => json!({ "state": "gone" }),
            },
        };
        request.answer.send(value);
    }

    fn schedule_result(&self, result: Result<(), String>) -> Value {
        match result {
            Ok(()) => json!({ "state": "done" }),
            Err(_) => json!({ "state": "refused", "reason": self.core.l.t("schedule_past") }),
        }
    }

    fn schedule_post_deed(&mut self, place: &PhonePlace, deed: &ScheduleDeed, now: u64) -> Value {
        let gone = json!({ "state": "gone" });
        let found = place
            .posts()
            .and_then(|(id, root)| Some((self.phone_channel(id)?, root)));
        let Some((index, root)) = found else {
            return gone;
        };
        let listed = |app: &mut Self, id: &str| {
            app.channel_scheduled_posts(index, Some(root))
                .into_iter()
                .find(|post| post.id == id && post.state != State::Sending)
        };
        match deed {
            ScheduleDeed::Add { request, at } => {
                if *at <= now {
                    return self.schedule_result(Err(String::new()));
                }
                if root.is_some_and(|root| self.core.channels[index].find_any(root).is_none()) {
                    return gone;
                }
                let (items, shown_once) = match self.phone_attachments(&request.files) {
                    Ok(found) => found,
                    Err(SendOutcome::Refused { reason, .. }) => {
                        return json!({ "state": "refused", "reason": reason });
                    }
                    Err(_) => return gone,
                };
                let Some(placed) = self.place_attachments("scheduled", &items) else {
                    let reason = self.core.l.t("post_images_failed");
                    return json!({ "state": "refused", "reason": reason });
                };
                let channel = self.core.channels[index].id.clone();
                let added = self.core.scheduled.add_post_quoting(
                    &channel,
                    root,
                    (&request.text, &placed.names, request.quote.clone()),
                    *at,
                    now,
                );
                match &added {
                    Ok(post) => {
                        self.core
                            .scheduled
                            .set_post_parts(&post.id, &request.parts());
                        shown_once.iter().for_each(|file| file.discard());
                    }
                    Err(_) => self.take_back(&placed),
                }
                self.schedule_result(added.map(|_| ()))
            }
            ScheduleDeed::Now { id } => {
                if listed(self, id).is_none() {
                    return gone;
                }
                let _ = self.command(Command::SendScheduledPost { id: id.clone() });
                json!({ "state": "done" })
            }
            ScheduleDeed::Move { id, at } => {
                if listed(self, id).is_none() {
                    return gone;
                }
                let moved = self.core.scheduled.reschedule_post(id, *at, now);
                self.schedule_result(moved)
            }
            ScheduleDeed::Take { id } => {
                let Some(post) = listed(self, id) else {
                    return gone;
                };
                let quote = post.quote.as_ref().map(|quote| {
                    let view = self.core.quote_view(index, quote, now);
                    entry_quote::for_phone(&self.core.l, (&quote.post, quote.part), &view)
                });
                let parts = self.core.scheduled.post_parts(id).inserted();
                let inserted = crate::judge::TextPart::list_value(&parts);
                let (files, lost) = self.drafts_for_phone(&post.images, &[]);
                json!({
                    "state": "ready",
                    "text": post.text,
                    "inserted": inserted,
                    "files": files,
                    "lost": lost,
                    "quote": quote,
                })
            }
            ScheduleDeed::Cancel { id } => {
                if listed(self, id).is_none() {
                    return gone;
                }
                self.core.scheduled.remove_post(id);
                json!({ "state": "done" })
            }
        }
    }

    fn schedule_agent_deed(&mut self, index: usize, deed: &ScheduleDeed, now: u64) -> Value {
        let gone = json!({ "state": "gone" });
        let key = self.core.agents[index].key.clone();
        let mine = |app: &Self, id: &str| {
            app.core
                .scheduled
                .list(Some(&key))
                .into_iter()
                .find(|message| message.id == id)
        };
        match deed {
            ScheduleDeed::Add { request, at } => {
                // Mac と同じく、エージェントへの予約には添付を付けられない。
                if !request.files.is_empty() {
                    let reason = self.core.l.t("remote_app_schedule_no_files");
                    return json!({ "state": "refused", "reason": reason });
                }
                let resources = self.typed_resource_mentions(index, &request.text);
                match self
                    .core
                    .scheduled
                    .add(&key, &request.text, *at, By::User, now)
                {
                    Ok(message) => {
                        self.core.scheduled.set_parts(&message.id, &request.parts());
                        if !resources.is_empty() {
                            self.core.scheduled.set_resources(&message.id, &resources);
                        }
                        if let Some(quote) = &request.quote {
                            self.core.scheduled.set_quote(&message.id, quote);
                        }
                        json!({ "state": "done" })
                    }
                    Err(error) => self.schedule_result(Err(error)),
                }
            }
            ScheduleDeed::Now { id } => {
                if mine(self, id).is_none() {
                    return gone;
                }
                let _ = self.command(Command::SendScheduled { id: id.clone() });
                json!({ "state": "done" })
            }
            ScheduleDeed::Move { id, at } => {
                if mine(self, id).is_none() {
                    return gone;
                }
                let moved = self.core.scheduled.reschedule(id, *at, now);
                self.schedule_result(moved)
            }
            // 自分の予約だけ、入力欄に戻せる（ほかは、取り消すだけ）。
            ScheduleDeed::Take { id } => {
                let Some(message) = mine(self, id).filter(|message| message.by == By::User) else {
                    return gone;
                };
                let parts = self.core.scheduled.parts(id).inserted();
                let inserted = crate::judge::TextPart::list_value(&parts);
                let quote = message.quote.as_ref().map(|quote| {
                    let view = self.core.entry_quote_view(index, quote);
                    entry_quote::for_phone(&self.core.l, (&quote.post, quote.part), &view)
                });
                json!({
                    "state": "ready",
                    "text": message.text,
                    // 人が打っていない部分（スマホは送り直すときに返す。分けられない文なら null）。
                    "inserted": inserted,
                    "files": [],
                    "lost": [],
                    "quote": quote,
                })
            }
            ScheduleDeed::Cancel { id } => {
                if mine(self, id).is_none() {
                    return gone;
                }
                let Some(message) = self.core.scheduled.remove(id) else {
                    return gone;
                };
                if matches!(message.by, By::UsageLimit | By::Update | By::Resume) {
                    // 再開を待って止めていた受け箱を動かす。
                    self.core.resume_inbox = true;
                }
                json!({ "state": "done" })
            }
        }
    }

    /// チャンネル（`root` があればそのスレッド）の予約した投稿の行。
    pub(super) fn phone_scheduled_posts(&self, index: usize, root: Option<&str>) -> Vec<Value> {
        let channel = &self.core.channels[index].id;
        self.core
            .schedule_post_cache
            .1
            .iter()
            .filter(|post| {
                &post.channel == channel
                    && self.core.scheduled_post_root(index, post).as_deref() == root
            })
            .map(|post| {
                json!({
                    "id": post.id,
                    "at": post.at,
                    "text": truncate_chars(&post.text, ROW_CHARS),
                    "files": post.images.len(),
                    "quote": post.quote.is_some(),
                    "missed": post.state == State::Missed,
                    "mine": true,
                    "status": (post.state == State::Sending)
                        .then(|| self.core.l.t("schedule_post_sending")),
                })
            })
            .collect()
    }

    /// エージェントの予約の行（Mac の入力欄の上の一覧と同じ）。
    pub(super) fn phone_scheduled_messages(&self, key: &str) -> Vec<Value> {
        self.core
            .schedule_cache
            .1
            .iter()
            .filter(|message| message.agent == key)
            .map(|message| {
                let by = match message.by {
                    By::Agent => Some("schedule_by_agent"),
                    By::UsageLimit => Some("schedule_by_usage_limit"),
                    By::Update => Some("schedule_by_update"),
                    By::Resume => Some("schedule_by_resume"),
                    By::Background => Some("schedule_by_background"),
                    By::User => None,
                };
                let text = match message.by {
                    By::Background => first_line(&background_news_text(
                        &self.core.l,
                        &[crate::background::Stored::decode(&message.text)],
                    ))
                    .to_owned(),
                    _ => message.text.clone(),
                };
                json!({
                    "id": message.id,
                    "at": message.at,
                    "by": by.map(|key| self.core.l.t(key)),
                    "text": truncate_chars(&text, ROW_CHARS),
                    "files": 0,
                    "quote": message.quote.is_some(),
                    "missed": message.state == State::Missed,
                    "mine": message.by == By::User,
                    "status": (message.state == State::Sending)
                        .then(|| self.core.l.t("schedule_sending")),
                    // 裏のコマンドの知らせは、Mac でも時刻を変えられない。
                    "fixed": message.by == By::Background,
                })
            })
            .collect()
    }

    /// 一覧に出す予約を、最新にしておく（`remote_snapshot` は読むだけなので、送る前に呼ぶ）。
    pub(super) fn refresh_phone_schedules(&mut self) {
        self.refresh_schedule_cache();
        self.core.refresh_schedule_post_cache();
    }

    /// 投稿を引用する前に確かめ、入力欄の上に出す形にします。
    pub(super) fn quote_post_for_phone(&self, index: usize, post: &str, pick: ra::Pick) -> Value {
        // 投稿は Markdown を解いて出しているので、選んだ所だけの引用は無い（Mac が前に渡した所だけを受ける）。
        let part = match pick {
            ra::Pick::Kept(part) => Some(part),
            ra::Pick::Whole | ra::Pick::Spot(_) => None,
        };
        let quote = PostQuote {
            post: post.to_owned(),
            part,
        };
        let view = self.core.quote_view(index, &quote, store::now_secs());
        json!({
            "state": "quoted",
            "quote": entry_quote::for_phone(&self.core.l, (post, part), &view),
        })
    }
}
