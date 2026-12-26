//! 作業の切れ目で依頼を届けるときの、順番待ちと会話の書き換え（どれを届けるかは `steer`）。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::steer::{self, Handing, News, Order, Place, Writer};

impl Agent {
    /// 渡している途中の依頼は、アプリが落ちても接続の側（CLI）に残っているかもしれないか。
    fn handed_to_cli(&self) -> bool {
        self.steer_on
            .as_ref()
            .is_some_and(|(_, kind, _)| crate::provider::runs_own_loop(*kind))
    }

    /// 順番待ちとして保存する依頼。
    pub(super) fn waiting_to_save(&self) -> Vec<Delivery> {
        if self.handed_to_cli() {
            self.inbox.iter().cloned().collect()
        } else {
            self.waiting().cloned().collect()
        }
    }

    /// 届いたか分からない物として保存する依頼。CLI に渡している途中の物も、そのまま落ちたら届いたか分からない。
    pub(super) fn unsure_to_save(&self) -> Vec<Delivery> {
        let handing = self.handing.iter().filter(|_| self.handed_to_cli());
        self.unsure
            .iter()
            .chain(handing.map(|handing| &handing.delivery))
            .cloned()
            .collect()
    }

    /// 順番待ちの一覧に出す依頼と、届いたか分からない物か。
    pub(super) fn queue_rows(&self) -> impl Iterator<Item = (&Delivery, bool)> {
        self.unsure
            .iter()
            .map(|delivery| (delivery, true))
            .chain(self.waiting().map(|delivery| (delivery, false)))
    }

    /// 届いたか分からない依頼 `id` を、順番待ちの先頭に入れます。無ければ何もしません。
    pub(super) fn requeue_unsure(&mut self, id: &str) -> bool {
        let found = self
            .unsure
            .iter()
            .position(|delivery| delivery.typed().is_some_and(|typed| typed.id == id));
        let Some(position) = found else {
            return false;
        };
        let delivery = self.unsure.remove(position);
        self.inbox.push_front(delivery);
        true
    }

    /// 順番を待っている依頼。渡している途中の物も、届くまではここに入ります。
    pub(super) fn waiting(&self) -> impl Iterator<Item = &Delivery> {
        self.handing
            .iter()
            .map(|handing| &handing.delivery)
            .chain(&self.inbox)
    }

    /// 渡している途中の、人が 1 対 1 で送った依頼か。
    pub(super) fn hands_over(&self, id: &str) -> bool {
        self.handing
            .as_ref()
            .and_then(|handing| handing.delivery.typed())
            .is_some_and(|typed| typed.id == id)
    }

    /// 渡している途中の依頼を、順番待ちの元の位置に戻します。
    pub(super) fn take_back_handing(&mut self) {
        if let Some(Handing { delivery, position }) = self.handing.take() {
            let position = position.min(self.inbox.len());
            self.inbox.insert(position, delivery);
        }
    }
}

impl TanacodeApp {
    /// 依頼 `delivery` で始める作業の、途中の依頼を受ける場所。人の依頼・質問への回答・ほかのエージェントの投稿で始めた
    /// 作業だけです（アプリの知らせで始めた作業には、何も届けない）。
    pub(super) fn steer_place(&self, delivery: &Delivery, task: &Task) -> Option<Place> {
        (!matches!(task, Task::App | Task::Resume | Task::OwnNote))
            .then(|| steer::place(delivery, |channel, post| self.steer_root(channel, post)))
            .flatten()
    }

    pub(super) fn steer_root(&self, channel: &str, post: &str) -> Option<String> {
        self.core
            .channels
            .iter()
            .find(|candidate| candidate.id == channel)?
            .root_of(post)
    }

    /// メンションの無い投稿 2 つを、1 つの束にしてよい場所か。チャンネルの直下に届いた物は、それぞれが別のスレッドなので
    /// 場所では分けません。
    pub(super) fn same_thread(&self, queued: &Delivery, new: &Delivery) -> bool {
        if !matches!(new.reason, DeliveryReason::Unmentioned { thread: true, .. }) {
            return true;
        }
        let place =
            |delivery| steer::place(delivery, |channel, post| self.steer_root(channel, post));
        place(queued).is_some_and(|at| Some(at) == place(new))
    }

    /// 次の切れ目で届ける依頼の、順番待ちの中の位置。
    fn steer_pick(&self, index: usize) -> Option<usize> {
        let agent = &self.agents[index];
        let work = agent.steer_place.as_ref().filter(|_| {
            agent.busy
                && agent.turn == TurnKind::Work
                && agent.handing.is_none()
                && !agent.stopping()
                && !agent.resume_offer
                && !self.update_holds()
                && !agent.inbox.is_empty()
        })?;
        let (connection, kind, model) = agent.steer_on.as_ref()?;
        if !crate::provider::steers(connection, *kind, model) {
            return None;
        }
        let position = steer::pick(
            work,
            &agent.inbox,
            |delivery| Writer::of(&self.delivery_task(delivery)),
            |channel, post| self.steer_root(channel, post),
            crate::provider::steers_images(connection, model),
        )?;
        // 途中では渡せなかった依頼が先頭にある間は、後ろの依頼も追い越さないよう待つ。
        (agent.inbox.get(position) != agent.steer_later.as_ref()).then_some(position)
    }

    /// 1 対 1 の会話の順番待ち（`root` があれば、そのスレッドの順番待ち）の先頭が、次の切れ目で届くか。
    pub(super) fn steers_next(&self, index: usize, root: Option<&str>) -> bool {
        let agent = &self.agents[index];
        let next = match &agent.handing {
            Some(handing) => Some(&handing.delivery),
            None => self
                .steer_pick(index)
                .and_then(|position| agent.inbox.get(position)),
        };
        next.is_some_and(|delivery| match root {
            None => delivery.typed().is_some(),
            Some(root) => {
                delivery.typed().is_none()
                    && self
                        .steer_root(&delivery.channel, &delivery.post)
                        .as_deref()
                        == Some(root)
            }
        })
    }

    /// 動いている作業に、途中で届ける依頼があるかを伝えます（毎フレーム）。
    pub(super) fn sync_steering(&self) {
        for (index, agent) in self.agents.iter().enumerate() {
            if agent.busy {
                agent.steer_waiting.set(self.steer_pick(index).is_some());
            }
        }
    }

    /// Runtime からの、途中で届ける依頼の知らせを反映します。
    pub(super) fn steer_news(&mut self, index: usize, news: News) {
        match news {
            News::Next(answer) => self.hand_over(index, answer),
            News::Arrived => self.steer_arrived(index),
            News::Unknown => {
                let agent = &mut self.agents[index];
                let lost = agent.handing.take().map(|handing| handing.delivery);
                agent.unsure.extend(lost);
                self.settle_unsure(index);
                self.save_agent(index);
            }
            News::Later => {
                let agent = &mut self.agents[index];
                agent.steer_later = agent.handing.as_ref().map(|held| held.delivery.clone());
                agent.take_back_handing();
                self.save_agent(index);
            }
            News::Returned { refused } => {
                let agent = &mut self.agents[index];
                agent.take_back_handing();
                if refused {
                    agent.steer_place = None;
                }
                self.save_agent(index);
            }
        }
    }

    /// 届いたか分からない依頼のうち、投稿で届いた物を外し、その投稿の下に「もう一度依頼」と一緒に出します。1 対 1 の依頼は、
    /// 順番待ちの一覧に残します。どちらも通知しません。
    pub(super) fn settle_unsure(&mut self, index: usize) {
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

    /// 届いたか分からない依頼 `id` を、人がもう一度送った。作業中なら次の切れ目か作業の後に、手が空いていればすぐ始めます。
    pub(super) fn resend_unsure(&mut self, index: usize, id: &str) {
        if !self.agents[index].requeue_unsure(id) {
            return;
        }
        self.agents[index].to_latest = true;
        // 次の依頼を送ったときと同じく、止めていた依頼も始められるようにする。
        self.release_typed(index);
        self.save_agent(index);
    }

    /// 切れ目に来たので、届ける依頼を 1 件渡します。届いたと分かるまでは、順番待ちとして保存します。
    fn hand_over(&mut self, index: usize, answer: tokio::sync::oneshot::Sender<Order>) {
        let Some(position) = self.steer_pick(index) else {
            return;
        };
        let Some(delivery) = self.agents[index].inbox.remove(position) else {
            return;
        };
        let Some(order) = self.steer_order(index, &delivery) else {
            // 画像を読み込めない。文だけを渡さず、作業の後に始める（読み込めなかったことは、始めるときに知らせる）。
            let agent = &mut self.agents[index];
            agent.steer_later = Some(delivery.clone());
            agent.inbox.insert(position, delivery);
            return;
        };
        self.agents[index].handing = Some(Handing { delivery, position });
        self.save_agent(index);
        if answer.send(order).is_err() {
            // 待たずに終わった（止めた・時間切れ）。
            self.agents[index].take_back_handing();
            self.save_agent(index);
        }
    }

    /// 途中で渡す依頼の画像を、送ったときの名前で読みます。1 枚でも読み込めなければ `None`。
    fn steer_images(&self, delivery: &Delivery) -> Option<Vec<crate::attachment::Image>> {
        let names: Vec<String> = steer::shown_images(delivery).cloned().collect();
        if names.is_empty() {
            return Some(Vec::new());
        }
        let mut images =
            crate::post_image::load_saved(self.core.post_images_dir.as_deref()?, &names);
        if images.len() != names.len() {
            return None;
        }
        if let Some(typed) = delivery.typed() {
            for (image, name) in images.iter_mut().zip(&typed.image_names) {
                image.name.clone_from(name);
            }
        }
        Some(images)
    }

    /// 切れ目で会話に足す文を作ります（引用は、始めるときと同じく今の中身を入れる）。添えた画像を読み込めなければ `None`。
    fn steer_order(&self, index: usize, delivery: &Delivery) -> Option<Order> {
        let images = self.steer_images(delivery)?;
        let mut prompt = delivery.prompt.clone();
        if let DeliveryReason::Unmentioned { thread, .. } = delivery.reason {
            prompt.push_str(unmentioned_note(thread));
        }
        if !images.is_empty() {
            // 画像は会話の記録に残らないので、始めた依頼と同じく名前の一言を残す。
            prompt = format!("{prompt}\n\n{}", crate::attachment::note(&images));
        }
        let mut quotes = delivery.quotes.clone();
        crate::handover::open_quotes(&mut prompt, &mut quotes, |quote| {
            self.quoted_for_agent(index, &delivery.channel, quote)
        });
        let mut request = runtime::Undelivered {
            prompt: match &self.agents[index].steer_on {
                Some((_, kind, _)) => crate::provider::steer_prompt(*kind, &prompt),
                None => steer::message(&prompt),
            },
            posts: (!delivery.read_posts.is_empty()).then(|| runtime::PostsRead {
                channel: delivery.channel.clone(),
                posts: delivery.read_posts.clone(),
            }),
            ..runtime::Undelivered::default()
        };
        request.place_quotes(&prompt, quotes);
        let names: Vec<&str> = images.iter().map(|image| image.name.as_str()).collect();
        let text = crate::attachment::with_note(&delivery.text, &names)
            + &self.files_for_agent(&delivery.images);
        let files = match delivery.typed() {
            Some(_) => delivery
                .images
                .iter()
                .filter(|name| crate::post_file::is_file(name))
                .cloned()
                .collect(),
            // 投稿の添付は、投稿の記録で読める。
            None => Vec::new(),
        };
        Some(Order {
            request,
            images,
            files,
            added: self.added_of(delivery),
            text,
        })
    }

    /// 渡した依頼が届いた。順番待ちから外し、会話のその位置に出します（1 回の保存で行う）。
    fn steer_arrived(&mut self, index: usize) {
        let Some(Handing { delivery, .. }) = self.agents[index].handing.take() else {
            return;
        };
        let added = self.added_of(&delivery);
        let agent = &mut self.agents[index];
        self.works.add(&agent.work, added.clone());
        agent.user_words.add(added);
        let typed = delivery
            .typed()
            .map(|typed| (typed.id.clone(), typed.image_names.clone()));
        // 1 対 1 の依頼の画像は、順番待ちのための写しなので役目が終わる。ファイルは会話のカードから開くので残す。
        let (files, copies): (Vec<_>, Vec<_>) = delivery
            .images
            .iter()
            .cloned()
            .partition(|name| crate::post_file::is_file(name));
        let quote = entry_quote::of_delivery(&delivery);
        let at = (delivery.channel, delivery.post);
        if delivery.reason == DeliveryReason::Mention {
            // 返信しないまま終わったら、最後に届いた投稿に印を付ける。
            agent.waiting_post = Some(at.clone());
        }
        agent.items.push(match &typed {
            Some((_, names)) => {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                ChatItem::User(crate::attachment::with_note(&delivery.text, &names))
            }
            None => ChatItem::Mention {
                header: delivery.header,
                text: delivery.text,
                post: Some(at),
            },
        });
        if let Some(quote) = quote.filter(|_| typed.is_some()) {
            let mark = agent.item_marks.entry(agent.items.len() - 1).or_default();
            mark.quote = Some(quote.post);
            mark.part = quote.part;
        }
        agent.scroll_to_bottom = true;
        if typed.is_some() && !files.is_empty() {
            agent.items.push(ChatItem::AttachedFiles(files));
        }
        self.save_agent(index);
        if let Some((id, _)) = typed {
            self.note_queue_end(id, phone_queue::QueueEnd::Started);
            if let Some(dir) = &self.core.post_images_dir {
                crate::post_image::remove(dir, &copies);
            }
        }
    }
}
