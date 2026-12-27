//! 受け箱と配達。届いた依頼を始めるか、受け箱に積むかを決め、手の空いたエージェントに順に渡します。

use super::{ChatItem, Core, Effect, MAX_QUOTE_CHARS, QueueEnd, Shown, Stall, WaitingSkill};
use crate::{
    channel::{self, Member, PostQuote},
    judge::{Task, UserText},
    l10n::L10n,
    runtime::{self, Request},
    scheduled::By,
    steer::{self, Place, Writer},
    store::{self, Delivery, DeliveryReason, NoticeKind},
    work_words::Starting,
};
use std::time::Duration;

/// `Core::with_files_note` の中身。
pub(crate) fn with_files_note(l: &L10n, text: &str, names: &[String]) -> String {
    match (names.is_empty(), text.is_empty()) {
        (true, _) => text.to_owned(),
        (false, true) => files_note(l, names),
        (false, false) => format!("{text}\n\n{}", files_note(l, names)),
    }
}

fn files_note(l: &L10n, names: &[String]) -> String {
    let names: Vec<&str> = names
        .iter()
        .map(|name| crate::post_file::display_name(name))
        .collect();
    l.t("attached_files_note")
        .replace("{names}", &names.join(", "))
}

impl Core {
    /// 新しく届いたメンションをセッションに届けます。動いている間と、受け箱にまだ始めていない依頼があるとき
    /// （確認の届け直しを待つ間など）は、受け箱の後ろに積みます（先に届いた依頼を追い越さない）。
    /// 始められず、受け箱にも残さなかったときだけ、その理由を返します。
    pub(crate) fn deliver(
        &mut self,
        index: usize,
        delivery: Delivery,
        shown: &Shown,
    ) -> Option<String> {
        self.works
            .log
            .reach(&delivery.post, self.agents[index].chat_place());
        let held = self.queues_delivery(index);
        self.deliver_unless(index, delivery, shown, held)
    }

    /// 新しく届いた依頼を、すぐ始めずに受け箱に積むか（`deliver` と、束の履歴を省く `publish` で同じ条件を使う）。
    pub(crate) fn queues_delivery(&mut self, index: usize) -> bool {
        self.agents[index].busy || self.inbox_held(index) || !self.agents[index].inbox.is_empty()
    }

    /// 受け箱から取り出した依頼と、マスターへの確認を始めます（受け箱に残りがあっても、この依頼は今始める）。
    /// 動いている間と止めている間（`inbox_held`）は受け箱に積みます。
    pub(crate) fn start_now(&mut self, index: usize, delivery: Delivery, shown: &Shown) {
        let held = self.inbox_held(index);
        self.deliver_unless(index, delivery, shown, held);
    }

    /// メンションをセッションに届けます。動いている間か `held` なら、あとで始めるよう受け箱に取っておきます。
    /// 始められず、受け箱にも残さなかったときだけ、その理由を返します。
    pub(crate) fn deliver_unless(
        &mut self,
        index: usize,
        delivery: Delivery,
        screen: &Shown,
        held: bool,
    ) -> Option<String> {
        let agent = &mut self.agents[index];
        if agent.busy || held {
            self.enqueue(index, delivery);
            return None;
        }
        // 受け箱を通らずに始まる依頼（手の空いたエージェントへのメンション・確認への答え）も、会話を読めなければ受け箱の先頭に
        // 残し、読めたら始める（ここへ来るのは、受け箱が空か、先に始める依頼なので、順は入れ替わらない）。
        if let Some(stall) = self.unread_stall(index, screen.now) {
            self.stall_inbox(index, 0, delivery, stall);
            return None;
        }
        // 始められなかったら、受け箱へそのまま戻す（呼んだスキルなどを取り出す前に写す）。
        let unstarted = delivery.typed().is_some().then(|| delivery.clone());
        let waiting = (delivery.channel.clone(), delivery.post.clone());
        let task = self.delivery_task(&delivery);
        self.agents[index].starting = self.starting(&delivery);
        let steer_place = self.steer_place(&delivery, &task);
        let reason = delivery.reason.clone();
        let mut delivery = delivery;
        if let DeliveryReason::Unmentioned { thread, .. } = reason {
            // メンションの無い投稿は、返すまでもなければ何もしないよう、終わりに案内を添える（まとめた分にも 1 回だけ）。
            delivery.prompt.push_str(unmentioned_note(thread));
        }
        // 引用した投稿は、ここで今の中身を文に入れる（待つ間に直した・消した分も、今の形で渡る）。
        let quoted = of_delivery(&delivery);
        let closed = (delivery.prompt.clone(), delivery.quotes.clone());
        if !delivery.quotes.is_empty() {
            let mut quotes = std::mem::take(&mut delivery.quotes);
            crate::handover::open_quotes(&mut delivery.prompt, &mut quotes, |quote| {
                self.quoted_for_agent(index, &delivery.channel, quote)
            });
            self.agents[index].reading_quotes = Some((delivery.prompt.clone(), quotes));
        }
        // `/名前` のスキルを許しのあとに始め直す依頼なら、会話にはもう打った文を出してあるので、知らせの行だけを足し、
        // スキルを Runtime へ渡す（もう一度確かめると、残した許可で通り許しを足す）。
        let skill = delivery.skill.take();
        // 人が 1 対 1 で送って待っていた依頼は、すぐ送ったときと同じ人の発言として出す（添えた画像の名前の一言も同じ）。
        let typed = delivery.typed().cloned();
        let shown = typed.as_ref().map(|typed| {
            let names: Vec<&str> = typed.image_names.iter().map(String::as_str).collect();
            crate::attachment::with_note(&delivery.text, &names)
        });
        let item = match &skill {
            Some(_) if delivery.typed_shown => ChatItem::Notice {
                text: delivery.header,
                kind: NoticeKind::Info,
            },
            _ if shown.is_some() => ChatItem::User(shown.clone().unwrap_or_default()),
            _ => ChatItem::Mention {
                header: delivery.header,
                text: delivery.text.clone(),
                post: (!delivery.channel.is_empty())
                    .then(|| (delivery.channel.clone(), delivery.post.clone())),
            },
        };
        let resumes_skill = skill.is_some();
        self.agents[index].invoked_skill = skill.clone();
        // 待つ間に積んだ `/mcp__…` の依頼は、呼んだ prompt を Runtime へ渡す（つないでから `prompts/get` で取る）。
        self.agents[index].invoked_prompt = delivery.mcp_prompt.take();
        // 待つ間に積んだ依頼で、人が入力欄で書いた `@サーバー:URI` も渡す（ほかの道の依頼は空）。
        self.agents[index].mentioned_resources = std::mem::take(&mut delivery.mcp_resources);
        let posts = std::mem::take(&mut delivery.read_posts);
        self.agents[index].reading = (!posts.is_empty()).then(|| runtime::PostsRead {
            channel: delivery.channel.clone(),
            posts,
        });
        // 人の依頼とスキルの依頼の画像は、受け箱に積むために書いた写し（投稿の物ではない）で、ほかからは指さない: 会話には名前の
        // 一言だけを出し、渡らなかったときの控えは中身を別に持って自分の名前で書く（`reading_images` に入れず、
        // `Handover::attached` の `unsaved` に数えさせる）。始めるときに役目が終わる。人が添えたファイルは、会話のカードから
        // 開くので残す。
        let copies: Vec<String> = if typed.is_some() || resumes_skill {
            delivery
                .images
                .iter()
                .filter(|name| !crate::post_file::is_file(name))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut lost = Vec::new();
        let images = match &self.post_images_dir {
            Some(dir) if !delivery.images.is_empty() => {
                let (names, mut images): (Vec<String>, Vec<_>) =
                    crate::post_image::load_named(dir, &delivery.images)
                        .into_iter()
                        .unzip();
                if let Some(typed) = &typed {
                    // 元の名前に戻す。読めなかった写しは、黙って減らさずに知らせる。
                    for (copy, original) in copies.iter().zip(&typed.image_names) {
                        match names.iter().position(|name| name == copy) {
                            Some(at) => images[at].name.clone_from(original),
                            None => lost.push(original.clone()),
                        }
                    }
                } else if !resumes_skill {
                    if matches!(task, Task::User(_)) {
                        let missing = delivery.images.iter().filter(|name| {
                            !crate::post_file::is_file(name) && !names.contains(name)
                        });
                        lost.extend(missing.cloned());
                    }
                    self.agents[index].reading_images = names;
                }
                images
            }
            _ => Vec::new(),
        };
        // スキルの依頼は、もう一度確認のカードを出すことになっても始め直せるよう、中身を持っておく（入力欄から送るときと同じ）。
        if let Some(invoked) = skill {
            self.agents[index].sent_skill = Some(WaitingSkill {
                invoked,
                shown: shown.clone().unwrap_or_else(|| delivery.text.clone()),
                parts: match &task {
                    Task::User(parts) => parts.clone(),
                    _ => UserText::Unknown,
                },
                prompt: closed.0,
                quotes: closed.1,
                images: images.clone(),
                resources: self.agents[index].mentioned_resources.clone(),
                behind: false,
                awaiting: None,
            });
        }
        let request = if images.is_empty() {
            Request::Prompt(delivery.prompt)
        } else {
            Request::WithImages {
                prompt: delivery.prompt,
                images,
            }
        };
        // 会話の題のもと（文なしで添付だけを送った依頼は、すぐ送ったときと同じく添付の名前の一言）。
        let files: Vec<String> = delivery
            .images
            .iter()
            .filter(|name| crate::post_file::is_file(name))
            .cloned()
            .collect();
        let title = match &shown {
            Some(shown) if delivery.text.trim().is_empty() => self.with_files_note(shown, &files),
            _ => delivery.text.clone(),
        };
        let started = self.start_run(index, item, request, &title, task, screen);
        if let (Err(key), Some(unstarted)) = (started, unstarted) {
            // 始められなかった人の依頼は、受け箱の先頭に戻して止める（行も写しも残る。1 対 1 の入力欄は保存されないので、
            // そこへは移さない）。
            let agent = &mut self.agents[index];
            agent.invoked_skill = None;
            agent.invoked_prompt = None;
            agent.sent_skill = None;
            let reason = self.l.t(key);
            self.stall_inbox(index, 0, unstarted, ("inbox_stalled", reason));
            return None;
        }
        self.notify_lost("attach_queued_lost", &lost);
        if let Some(typed) = typed {
            self.mark_run_quote(index, quoted);
            self.note_queue_end(typed.id, QueueEnd::Started);
        }
        if let Some(dir) = &self.post_images_dir {
            crate::post_image::remove(dir, &copies);
        }
        // 待つ間に積んだ 1 対 1 の依頼に添えたファイル（チャンネルの投稿の物は、投稿の側のカードで出す）。
        if waiting.0.is_empty() {
            self.show_attached(index, files);
        }
        if started.is_ok() {
            let agent = &mut self.agents[index];
            agent.origin_post = (!waiting.0.is_empty()).then(|| waiting.clone());
            agent.steer_place = steer_place;
            // メンションの無い投稿は、返さないのが普通なので、投稿せずに終えても印を付けない。ツールを使えないモデルの
            // 返事を自動で投稿することもしない（返すまでもないときも毎回投稿してしまうため）。
            agent.waiting_post = match reason {
                DeliveryReason::Mention
                | DeliveryReason::Allowed(_)
                | DeliveryReason::Answered(..) => Some(waiting),
                DeliveryReason::Unmentioned { posts, .. } => {
                    agent.origin_bundle = posts;
                    None
                }
                DeliveryReason::Typed(_) => None,
            };
            self.save_origin(index);
        }
        if let Err(key) = started {
            // 始められなかったことを、そのセッションの会話にも残す。
            let message = self.l.t(key);
            let agent = &mut self.agents[index];
            agent.invoked_skill = None;
            // 積んだ prompt も消す（残すと、次に始める別の依頼に付いてしまう）。
            agent.invoked_prompt = None;
            agent.sent_skill = None;
            agent.items.push(ChatItem::Notice {
                text: message.clone(),
                kind: NoticeKind::Error,
            });
            agent.unread = screen.conversation.as_ref() != Some(&agent.key);
            self.save_agent(index);
            return Some(message);
        }
        None
    }

    /// 届いた依頼の文（`Delivery::text`）を誰が書いたか。人が打った依頼は人、投稿は書いた人で決めます。確認への答え・
    /// スタンプ・マスターへの確認は、きっかけの投稿があっても本文を渡さない（`read_posts` に入らない）ので、アプリの
    /// 知らせです。公開のたびに、待っている依頼の数だけ呼ぶので、文を複製しません。
    pub(crate) fn delivery_writer(&self, delivery: &Delivery) -> Writer {
        if delivery.typed().is_some() || delivery.skill.is_some() {
            return Writer::User;
        }
        let posts = match &delivery.reason {
            DeliveryReason::Unmentioned { posts, .. } => posts.as_slice(),
            DeliveryReason::Answered(..) | DeliveryReason::Allowed(_) => return Writer::Notice,
            DeliveryReason::Mention | DeliveryReason::Typed(_) => {
                std::slice::from_ref(&delivery.post)
            }
        };
        let mut channels = self.channels.iter();
        let channel = channels.find(|channel| channel.id == delivery.channel);
        let mut writer = Writer::Notice;
        for post in posts {
            if !delivery.read_posts.contains(post) {
                continue;
            }
            let Some(post) = channel.and_then(|channel| channel.find_any(post)) else {
                return Writer::Notice;
            };
            if post.author != Member::User {
                writer = Writer::Agent;
            } else if writer == Writer::Notice {
                writer = Writer::User;
            }
        }
        writer
    }

    /// 届いた依頼を、書いた人（`delivery_writer`）で分けた形にします。
    pub(crate) fn delivery_task(&self, delivery: &Delivery) -> Task {
        match self.delivery_writer(delivery) {
            Writer::User => Task::User(delivery.parts.clone()),
            Writer::Agent => {
                let words = match &delivery.reason {
                    DeliveryReason::Mention => self.works.writer(&delivery.post),
                    _ => Default::default(),
                };
                Task::OtherAgent(Box::new(words))
            }
            Writer::Notice => match &delivery.reason {
                DeliveryReason::Answered(answers, _) => Task::Answers(answers.clone()),
                DeliveryReason::Allowed(_) => Task::Resume,
                _ => Task::App,
            },
        }
    }

    /// 動いている間に届いた依頼を受け箱に積みます。メンションの無い投稿は、受け箱の最後がメンションの無い投稿の束で、
    /// 同じチャンネルで、まとめる数と字の長さの上限（`MAX_BUNDLED_POSTS`・`MAX_BUNDLE_CHARS`）に収まるときだけ、
    /// その束に足して 1 つにまとめます（終わったら 1 回で届ける）。それ以外は後ろに新しく積み、届いた順を保ちます
    /// （「@master X をして」→「やっぱりやめて」の順を入れ替えない）。メンションの依頼はまとめません。
    /// 1 人のエージェントは 1 つのチャンネルにしか入らず、マスターを務めるのもそのチャンネルだけなので、受け箱の束は
    /// いつも同じチャンネルの物です（チャンネルの一致も念のため見る）。
    pub(crate) fn enqueue(&mut self, index: usize, delivery: Delivery) {
        let bundle_header = self.l.t("unmentioned_bundle_header");
        // スレッドの参加者に届く返信は、同じスレッドの物だけをまとめる（別のスレッドの返信が混ざると、途中で届けられない）。
        let same_place = self.agents[index]
            .inbox
            .back()
            .is_some_and(|queued| self.same_thread(queued, &delivery));
        let inbox = &mut self.agents[index].inbox;
        let target = inbox
            .back_mut()
            .filter(|queued| same_place && bundle_fits(queued, &delivery));
        match (target, delivery.reason) {
            (
                Some(queued),
                DeliveryReason::Unmentioned {
                    posts: new_posts,
                    included: new_included,
                    ..
                },
            ) => {
                if let DeliveryReason::Unmentioned {
                    posts, included, ..
                } = &mut queued.reason
                {
                    // 束の本文は、投稿ごとに場所と書いた人の見出しを付けて並べる（1 つ目は、まとめた時に見出しを足す）。
                    if posts.len() == 1 {
                        queued.text = format!("{}\n{}", queued.header, queued.text);
                        let first = std::mem::take(&mut queued.parts);
                        queued.parts = UserText::Parts(Vec::new()).join(&queued.header, first);
                    }
                    posts.extend(new_posts);
                    for id in new_included {
                        if !included.contains(&id) {
                            included.push(id);
                        }
                    }
                    queued.header = bundle_header.replace("{count}", &posts.len().to_string());
                }
                queued.text = format!("{}\n\n{}\n{}", queued.text, delivery.header, delivery.text);
                queued.parts =
                    std::mem::take(&mut queued.parts).join(&delivery.header, delivery.parts);
                let start = queued.prompt.len() + UNMENTIONED_SEPARATOR.len();
                queued
                    .quotes
                    .extend(delivery.quotes.into_iter().map(|mut quote| {
                        quote.at += start;
                        quote
                    }));
                queued.prompt = format!(
                    "{}{UNMENTIONED_SEPARATOR}{}",
                    queued.prompt, delivery.prompt
                );
                // 返す場所の既定は、いちばん新しい投稿にする（それぞれの投稿の場所は本文の見出しにある）。
                queued.post = delivery.post;
                queued.images.extend(delivery.images);
                queued.read_posts.extend(delivery.read_posts);
            }
            (_, reason) => inbox.push_back(Delivery { reason, ..delivery }),
        }
        self.save_agent(index);
    }

    /// 作業が終わったあとに始める、受け箱の次の依頼を取り出します（いつも先頭から。順を入れ替えない）。
    /// マスターへの確認（実行許可・質問）をまだ届けられていない間は、先頭がメンションの無い投稿なら
    /// 何も取り出さずに待ち（確認の届け直しを先に通す）、先頭がメンションの依頼のときだけ取り出します。
    /// 後ろのメンションの依頼を先に取り出すと「Y は不要」→「@master Y をして」の順が逆になるため、飛ばしません。
    ///
    /// 人の依頼を止めている間（`Agent::holds_typed`）は、それだけを残し、メンションなどほかの依頼を今までどおり先頭から始めます
    /// （人が答えるまで、エージェントがチャンネルに応えなくなるのを防ぐ）。返すのは、受け箱の中の位置と依頼です。
    pub(crate) fn next_delivery(&mut self, index: usize) -> Option<(usize, Delivery)> {
        let agent = &mut self.agents[index];
        let held = agent.holds_typed();
        let position = agent
            .inbox
            .iter()
            // 取り消してスマホに渡している途中の物は飛ばす。
            .position(|queued| {
                queued
                    .typed()
                    .is_none_or(|typed| !held && typed.leaving.is_none())
            })?;
        let waits = agent.desk.has_undelivered()
            && matches!(
                agent.inbox[position].reason,
                DeliveryReason::Unmentioned { .. }
            );
        if waits {
            return None;
        }
        Some((position, agent.inbox.remove(position)?))
    }

    /// 手の空いたエージェントの受け箱に残った依頼を、先頭から始めます（毎フレーム）。確認の届け直しを待つために
    /// 残したメンションの無い投稿は、確認を届け終えてから始まり（`next_delivery`）、待つ間に後ろへ積んだ依頼も順に続きます。
    /// 始められずに受け箱が残ったとき（接続が無いなど）も、新しい依頼が後ろで止まり続けないようにする。
    pub(crate) fn start_idle_inboxes(&mut self, shown: &Shown) {
        for index in 0..self.agents.len() {
            let agent = &self.agents[index];
            if agent.inbox.is_empty() {
                // 止めていた依頼が無くなった（取り消し・中断など、どの道でも）。次に止まったらまた知らせ、読み直しも待たせない。
                self.stalled_inboxes.remove(&agent.key);
                if agent.unapplied.is_empty() && agent.read_retry.is_some() {
                    self.agents[index].read_retry = None;
                }
                continue;
            }
            if agent.archived || agent.busy || self.inbox_held(index) {
                continue;
            }
            // 止めた受け箱は、毎フレーム試さず、設定が直り、会話を読めてからまた始める（読み直すのは、決めた時刻だけ）。
            if self.stalled_inboxes.contains_key(&self.agents[index].key)
                && let Some(stall) = self.inbox_stall(index, shown.now)
            {
                self.note_stall(index, stall);
                continue;
            }
            self.start_from_inbox(index, shown);
        }
    }

    /// 前に閉じたとき残っていたメンションを、エージェントごとに届いた順に始めます（1 つ目を始め、残りは終わるたびに）。
    pub(crate) fn resume_inboxes(&mut self, shown: &Shown) {
        for index in 0..self.agents.len() {
            self.settle_unsure(index);
            if self.agents[index].archived || self.agents[index].busy || self.inbox_held(index) {
                continue;
            }
            // 止めた受け箱もまた試す（同じ依頼の知らせは重ねない）。
            self.start_from_inbox(index, shown);
        }
    }

    /// 受け箱の次の依頼を取り出して始めます（`next_delivery` の順）。始めるときに、もう届ける先でなくなった
    /// メンションの無い投稿（チャンネルの「メンション以外にも反応する」が切・もうそのチャンネルのマスターでない）は、
    /// 始めずに受け箱から外し（投稿せずに終えた印も付けない）、次を見ます。設定の不足（作業フォルダ・接続・モデル）で
    /// 始められないなら、取り出した依頼を受け箱の先頭に戻し、そのエージェントの受け箱を止めます（知らせは 1 回だけ。
    /// 設定が直ったら `start_idle_inboxes` が、起動し直したら `resume_inboxes` がまた試す）。会話を読めないときも同じに止め、
    /// 読めたら（読み直しの時刻が来たか、開くなどほかの道で読めた）続きから始めます。どちらも後ろの依頼を先に始めません。
    pub(crate) fn start_from_inbox(&mut self, index: usize, shown: &Shown) {
        while let Some((position, delivery)) = self.next_delivery(index) {
            if matches!(
                delivery.reason,
                DeliveryReason::Unmentioned { thread: false, .. }
            ) && !self.still_listens(index, &delivery.channel)
            {
                self.save_agent(index);
                continue;
            }
            if !self.agents[index].busy
                && let Some(stall) = self.inbox_stall(index, shown.now)
            {
                self.stall_inbox(index, position, delivery, stall);
                return;
            }
            self.stalled_inboxes.remove(&self.agents[index].key);
            self.start_now(index, delivery, shown);
            self.save_agent(index);
            return;
        }
    }

    /// 受け箱の依頼を始められないわけ（設定の不足か、会話を読めない）。始められるなら会話を読んで `None`。読めなかったことは、
    /// どのエージェントの受け箱を止めたかと一緒に `note_stall` が知らせるので、ここでは知らせません。
    pub(crate) fn inbox_stall(&mut self, index: usize, now: f64) -> Option<Stall> {
        if let Some(block) = self.setup_block(index) {
            return Some(("inbox_stalled", self.l.t(block.key())));
        }
        self.unread_stall(index, now)
    }

    /// `inbox_stall` のうち、会話を読めないわけ。
    pub(crate) fn unread_stall(&mut self, index: usize, now: f64) -> Option<Stall> {
        let read = |core: &mut Core, index| core.load_conversation(index).is_ok();
        if self.read_for_work(index, now, false, read) {
            return None;
        }
        let reason = self.failed_reads.get(&self.agents[index].key);
        Some(("inbox_stalled_read", reason.cloned().unwrap_or_default()))
    }

    /// 始められなかった依頼を受け箱の元の位置（`position`。新しい依頼なら先頭）に戻して止めます。行も添付の写しも残ります。
    pub(crate) fn stall_inbox(
        &mut self,
        index: usize,
        position: usize,
        delivery: Delivery,
        stall: Stall,
    ) {
        self.agents[index].inbox.insert(position, delivery);
        self.save_agent(index);
        self.note_stall(index, stall);
    }

    /// 受け箱を止めた印を付けます。知らせるのは、止めたときと、わけが変わったときだけです。
    pub(crate) fn note_stall(&mut self, index: usize, stall: Stall) {
        let key = &self.agents[index].key;
        if self.stalled_inboxes.get(key) == Some(&stall) {
            return;
        }
        let text = self
            .l
            .t(stall.0)
            .replace("{name}", &self.agents[index].name)
            .replace("{reason}", &stall.1);
        self.stalled_inboxes.insert(key.clone(), stall);
        self.effects.push(Effect::Warning(text));
    }

    /// エージェントが、今もチャンネル（ID）のマスターで、そのチャンネルが「メンション以外にも反応する」か
    /// （受け箱に積んだメンションの無い投稿を、始めるときに確かめる）。
    pub(crate) fn still_listens(&self, index: usize, channel: &str) -> bool {
        self.channels.iter().any(|candidate| {
            candidate.id == channel
                && !candidate.archived
                && candidate.master_hears_all
                && candidate.master == self.agents[index].key
        })
    }

    /// 1 対 1 の依頼に添えたファイルのカードを、依頼の行のすぐ後ろに足して保存します。
    pub(crate) fn show_attached(&mut self, index: usize, names: Vec<String>) {
        if !names.is_empty() {
            self.agents[index]
                .items
                .push(ChatItem::AttachedFiles(names));
            self.save_agent(index);
        }
    }

    /// 投稿 `at`（チャンネルと投稿の ID）に、その投稿で始めた作業の終わり方を付けます（エージェントごとに最後の 1 つ）。
    /// 付けたか、既に同じ物が付いていれば、チャンネルの位置を返します。投稿が無い・読めないなら `None`。
    pub(crate) fn mark_end(
        &mut self,
        index: usize,
        at: &(String, String),
        end: channel::WorkEnd,
    ) -> Option<usize> {
        let target = self.channels.iter().position(|c| c.id == at.0)?;
        let mark = channel::EndMark {
            agent: self.agents[index].key.clone(),
            end,
        };
        let changed = self
            .change_post(target, &at.1, |post| {
                if post.deleted() {
                    return (None, false);
                }
                if post.quiet.contains(&mark) {
                    return (Some(false), false);
                }
                post.quiet.retain(|other| other.agent != mark.agent);
                post.quiet.push(mark);
                (Some(true), true)
            })
            .ok()
            .flatten()
            .flatten()?;
        if changed {
            self.save_channel(target);
        }
        Some(target)
    }

    /// 受け箱のメンションを止めておくか（アップデートの区切りを待つ間と、利用枠からの再開を待つ間と、
    /// アップデートのあとに続ける予約がまだ送られていない間。続きを先に送り、メンションはそのあと）。
    pub(crate) fn inbox_held(&mut self, index: usize) -> bool {
        self.refresh_schedule_cache();
        self.inbox_held_now(index)
    }

    /// `inbox_held` の中身。予約の控えを見るので、呼ぶ側が先に `refresh_schedule_cache` を呼ぶ。
    pub(crate) fn inbox_held_now(&self, index: usize) -> bool {
        // worktree の node_modules を用意している間も、終わるまで取っておく（tanacode と同じ）。
        self.preparing_worktrees.contains(&self.agents[index].key)
            || self.update_holds()
            || self.scheduled_ahead(&self.agents[index].key, &[By::UsageLimit, By::Update, By::Resume])
            // 前に落ちたアプリが残した CLI を止め終えるまでも始めない（続きの予約と同じ。同じ会話の CLI が 2 つ立たないように。
            // 止め終えたら `leftover::Reaping` が画面を起こす）。
            || (self.reaping)()
    }

    /// アップデートの区切りを待つ間か、閉じるのを待っている間。新しい作業（受け箱・予約）を始めません。
    pub(crate) fn update_holds(&self) -> bool {
        self.quit.leaving || self.update_wait.is_some() || !self.update_resumes.is_empty()
    }

    /// 会話の読み直しを待つ仕事（当てていない出来事・会話を読めずに止めた受け箱）があれば、いちばん早い読み直しまでの時間。
    /// ほかのわけでも止めている受け箱（アップデートの区切りを待つ間など）は、そのわけが無くなった出来事で動くので数えません。
    pub(crate) fn read_retry_in(&mut self, now: f64) -> Option<Duration> {
        let mut next: Option<f64> = None;
        for index in 0..self.agents.len() {
            let agent = &self.agents[index];
            let Some((at, _)) = agent.read_retry else {
                continue;
            };
            let events = !agent.unapplied.is_empty();
            let stalled = !agent.archived
                && !agent.busy
                && !agent.inbox.is_empty()
                && self.stalled_inboxes.contains_key(&agent.key)
                && self.setup_block(index).is_none();
            if events || (stalled && !self.inbox_held(index)) {
                next = Some(next.map_or(at, |next| next.min(at)));
            }
        }
        next.map(|at| Duration::from_secs_f64((at - now).max(0.0)))
    }

    /// 届いたか分からない依頼のうち、投稿で届いた物を外し、その投稿の下に「もう一度依頼」と一緒に出します。1 対 1 の依頼は、
    /// 順番待ちの一覧に残します。どちらも通知しません。
    pub(crate) fn settle_unsure(&mut self, index: usize) {
        let unsure = std::mem::take(&mut self.agents[index].unsure);
        if unsure.is_empty() {
            return;
        }
        let (typed, posted): (Vec<_>, Vec<_>) = unsure
            .into_iter()
            .partition(|delivery| delivery.typed().is_some());
        self.agents[index].unsure = typed;
        let end = channel::WorkEnd::Unsure {
            at: store::now_secs(),
        };
        for delivery in &posted {
            let posts = match &delivery.reason {
                DeliveryReason::Unmentioned { posts, .. } => posts.as_slice(),
                _ => std::slice::from_ref(&delivery.post),
            };
            for post in posts {
                self.mark_end(index, &(delivery.channel.clone(), post.clone()), end);
            }
        }
        if !posted.is_empty() {
            self.save_agent(index);
        }
    }

    /// 依頼 `delivery` で始める作業の、途中の依頼を受ける場所。人の依頼・質問への回答・ほかのエージェントの投稿で始めた
    /// 作業だけです（アプリの知らせで始めた作業には、何も届けない）。
    pub(crate) fn steer_place(&self, delivery: &Delivery, task: &Task) -> Option<Place> {
        (!matches!(task, Task::App | Task::Resume | Task::OwnNote))
            .then(|| steer::place(delivery, |channel, post| self.steer_root(channel, post)))
            .flatten()
    }

    pub(crate) fn steer_root(&self, channel: &str, post: &str) -> Option<String> {
        self.channels
            .iter()
            .find(|candidate| candidate.id == channel)?
            .root_of(post)
    }

    /// メンションの無い投稿 2 つを、1 つの束にしてよい場所か。チャンネルの直下に届いた物は、それぞれが別のスレッドなので
    /// 場所では分けません。
    pub(crate) fn same_thread(&self, queued: &Delivery, new: &Delivery) -> bool {
        if !matches!(new.reason, DeliveryReason::Unmentioned { thread: true, .. }) {
            return true;
        }
        let place =
            |delivery| steer::place(delivery, |channel, post| self.steer_root(channel, post));
        place(queued).is_some_and(|at| Some(at) == place(new))
    }

    pub(crate) fn thread_place(
        &self,
        channel: &str,
        post: &str,
    ) -> Option<crate::work_words::Place> {
        Some(crate::work_words::Place::Thread {
            channel: channel.to_owned(),
            root: self.steer_root(channel, post)?,
        })
    }

    /// 人の依頼の文の、記録での ID（1 対 1 の依頼か、投稿）。
    pub(crate) fn said_ids(delivery: &Delivery) -> Vec<String> {
        match &delivery.reason {
            DeliveryReason::Typed(typed) => vec![typed.id.clone()],
            DeliveryReason::Unmentioned { posts, .. } => posts.clone(),
            _ if delivery.channel.is_empty() => Vec::new(),
            _ => vec![delivery.post.clone()],
        }
    }

    /// 始める依頼の出どころ。
    pub(crate) fn starting(&self, delivery: &Delivery) -> Starting {
        let said = Self::said_ids(delivery);
        let threads = if delivery.channel.is_empty() {
            Vec::new()
        } else {
            said.iter()
                .filter_map(|post| self.thread_place(&delivery.channel, post))
                .collect()
        };
        let work = match &delivery.reason {
            DeliveryReason::Allowed(work) | DeliveryReason::Answered(_, work) => work.clone(),
            _ => String::new(),
        };
        Starting {
            said,
            threads,
            work,
        }
    }

    /// 人の依頼 `id` が受け箱から無くなったわけを覚えます。
    pub(crate) fn note_queue_end(&mut self, id: String, end: QueueEnd) {
        self.queue_ends.push_back((id, end));
        if self.queue_ends.len() > ENDS_KEPT {
            self.queue_ends.pop_front();
        }
    }

    /// 始めたばかりの依頼の発言に、引用した行を記録します（箱に出す）。
    pub(crate) fn mark_run_quote(&mut self, index: usize, quote: Option<PostQuote>) {
        let agent = &mut self.agents[index];
        if let (Some(quote), Some(at)) = (quote, agent.run_item) {
            let mark = agent.item_marks.entry(at).or_default();
            mark.quote = Some(quote.post);
            mark.part = quote.part;
            self.save_agent(index);
        }
    }

    /// 戻せなかった添付の名前を知らせます（無ければ何もしない）。
    pub(crate) fn notify_lost(&mut self, key: &str, names: &[String]) {
        if !names.is_empty() {
            let text = self.l.t(key).replace("{names}", &names.join(", "));
            self.effects.push(Effect::Warning(text));
        }
    }

    /// 文の後ろに、添えたファイルの名前の一言を足します（ファイルが無ければ文のまま）。
    pub(crate) fn with_files_note(&self, text: &str, names: &[String]) -> String {
        with_files_note(&self.l, text, names)
    }

    /// 人が「始める」を押した・次の依頼を送った。止めていた人の依頼を、待っている物から順に始められるようにします（始めるのは
    /// `start_idle_inboxes`）。途中で止まった作業の「続ける」の帯も、答えたことにして消します。
    pub(crate) fn release_typed(&mut self, index: usize) {
        let agent = &mut self.agents[index];
        if agent.holds_typed() {
            agent.mark_typed_held(false);
            agent.resume_offer = false;
            self.save_agent(index);
        }
    }
}

/// 受け箱で 1 つの束にまとめるメンションの無い投稿の数の上限。超えたら次の束にする。
pub(crate) const MAX_BUNDLED_POSTS: usize = 20;

/// 受け箱で 1 つの束にまとめる依頼の字の長さ（文字数）の上限。超えるなら次の束にする。
pub(crate) const MAX_BUNDLE_CHARS: usize = 40_000;

/// 受け箱の `queued` に、メンションの無い投稿 `new` を足してまとめられるか。どちらもメンションの無い投稿で、
/// 届くわけ（スレッドの参加者か、マスターか）とチャンネルが同じで、まとめる数と字の長さが上限に収まるときだけ。
pub(crate) fn bundle_fits(queued: &Delivery, new: &Delivery) -> bool {
    let (
        DeliveryReason::Unmentioned { posts, thread, .. },
        DeliveryReason::Unmentioned {
            posts: adding,
            thread: new_thread,
            ..
        },
    ) = (&queued.reason, &new.reason)
    else {
        return false;
    };
    // 字の長さは、束にしたときの本文（区切りと、始めるときに 1 回だけ足す案内を含む）で数える。始めるときに入れる引用は、
    // 入り得る長さで数える。
    let length = (queued.quotes.len() + new.quotes.len()) * MAX_QUOTE_CHARS
        + queued.prompt.chars().count()
        + UNMENTIONED_SEPARATOR.chars().count()
        + new.prompt.chars().count()
        + unmentioned_note(*thread).chars().count();
    queued.channel == new.channel
        && thread == new_thread
        && posts.len() + adding.len() <= MAX_BUNDLED_POSTS
        && length <= MAX_BUNDLE_CHARS
}

/// 受け箱でまとめたメンションの無い投稿の、投稿どうしの区切り。
pub(crate) const UNMENTIONED_SEPARATOR: &str = "\n\n---\n\n";

/// メンションの無い投稿をマスターに届けるとき、依頼の終わりに添える案内（モデルに向けた文なので英語）。
pub(crate) const UNMENTIONED_NOTE: &str = "\n\n[This post did not mention anyone. You receive it because this channel lets its master see every post from the user. Reply or act only when it is useful; otherwise do nothing.]";

/// メンションの無い投稿に添える案内（`thread` は、スレッドの参加者として届いたか）。
pub(crate) fn unmentioned_note(thread: bool) -> &'static str {
    if thread {
        THREAD_UNMENTIONED_NOTE
    } else {
        UNMENTIONED_NOTE
    }
}

/// 受け箱から無くなった人の依頼を覚えておく数（あとから届いた取り消しに、どうなったかを答える）。
pub(crate) const ENDS_KEPT: usize = 200;

/// 待っていた 1 対 1 の依頼の引用。
pub(crate) fn of_delivery(delivery: &Delivery) -> Option<PostQuote> {
    delivery
        .quotes
        .iter()
        .find(|quote| quote.direct)
        .map(|quote| PostQuote {
            post: quote.post.clone(),
            part: quote.part,
        })
}

/// メンションの無い投稿を、ほかの参加者もいるスレッドの参加者に届けるとき、依頼の終わりに添える案内。
pub(crate) const THREAD_UNMENTIONED_NOTE: &str = "\n\n[This post did not mention anyone. You and other agents receive it because each of you was mentioned earlier in this thread. If it is meant for you, reply or act. If it is meant for another agent, or you have nothing useful to add, do nothing.]";

/// 受け箱に積み直した `/名前` の依頼の画像の写しの頭（始めたら消す）。
pub(crate) const SKILL_HEAD: &str = "skill";
