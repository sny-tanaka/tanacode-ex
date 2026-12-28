//! 確認と質問への、人の回答。投稿か会話のカードに記録し、エージェントに新しい依頼として届けます。

use super::{
    Answered, CardRef, ChatItem, Core, Effect, PendingPermission, SKILL_HEAD, Shown, WaitingSkill,
    permission_plain, permission_summary,
};
use crate::{
    handover::Quoted,
    judge::{Task, UserText},
    mcp,
    permission::{PermissionAnswer, PermissionDetail},
    question,
    runtime::Request,
    scheduled::By,
    store::{self, Delivery, DeliveryReason, NoticeKind},
    tools::truncate_chars,
    work_words::{Place, Said},
};

impl Core {
    /// カードで出た人の答えを、エージェントへ新しい依頼として届けます。実行許可なら、許した中身に 1 回だけ
    /// 使える許可を残します。
    pub(crate) fn deliver_answers(&mut self, shown: &Shown) {
        for index in 0..self.agents.len() {
            let answered = if self.agents[index].answered.is_empty() {
                Vec::new()
            } else {
                std::mem::take(&mut self.agents[index].answered)
            };
            for answer in answered {
                // `/名前` で呼んだスキルの確認への答えなら、待っていた依頼を始め直すか、始めずに知らせる。
                let answer = match self.answer_waiting_skill(index, answer, shown) {
                    Some(answer) => answer,
                    None => continue,
                };
                let delivery = self.answer_delivery(index, answer);
                self.deliver_first(index, delivery, shown);
            }
            self.retry_skill_behind(index, shown);
        }
    }

    /// ほかの確認のカードの答えを待っていた `/名前` の依頼を、そのカードが片付いたら、同じ依頼としてもう一度始めます
    /// （Runtime がもう一度確かめ、今度はスキルの確認のカードを出す）。動いている間は受け箱の先頭に積む。
    pub(crate) fn retry_skill_behind(&mut self, index: usize, shown: &Shown) {
        let agent = &self.agents[index];
        if agent.pending_permission.is_some()
            || agent
                .waiting_skill
                .as_ref()
                .is_none_or(|waiting| !waiting.behind)
        {
            return;
        }
        let Some(waiting) = self.agents[index].waiting_skill.take() else {
            return;
        };
        let mut delivery = self.skill_delivery(&waiting);
        delivery.header = self
            .l
            .t("skill_behind_resume")
            .replace("{name}", &waiting.invoked.name);
        self.deliver_first(index, delivery, shown);
    }

    /// `/名前` で呼んだスキルの確認（`PermissionDetail::Skill`）への答えを受けます。待っていた依頼が
    /// あれば、許されたら同じ依頼（スキルの本文）を始め直し（Runtime がもう一度確かめると、残した 1 回だけの許可か
    /// 「今後は聞かない」で通り、許しを足す）、断られたら依頼を始めずに理由を出します。ほかの答えはそのまま返します。
    pub(crate) fn answer_waiting_skill(
        &mut self,
        index: usize,
        answered: Answered,
        shown: &Shown,
    ) -> Option<Answered> {
        let Answered::Permission(pending, answer) = &answered else {
            return Some(answered);
        };
        // 待っている確認への答えだけを受ける（スキルの確認か、本文の中のコマンドの確認）。中身に加えて、カードを出した
        // 呼び出しでも当てる（前のターンから残った同じ中身のカードで始め直さない。カードで振り分けるのとそろえる）。
        let agent = &mut self.agents[index];
        if agent.waiting_skill.as_ref().is_none_or(|waiting| {
            waiting.awaiting.as_ref() != Some(&pending.detail)
                || pending.skill_call != Some(waiting.invoked.skill_call())
        }) {
            return Some(answered);
        }
        let waiting = agent.waiting_skill.take()?;
        let name = &waiting.invoked.name;
        {
            let mut engine = agent
                .permissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // 1 回だけの許しは、この呼び出しの前処理にだけ結ぶ（モデルの `run_command` では使えない）。
            // 「今後は聞かない」は決まりとして覚え、この呼び出しにも 1 回の許しを結ぶ（始め直したら、そのスキルが始まる）。
            let call = waiting.invoked.skill_call();
            match answer {
                PermissionAnswer::Allow | PermissionAnswer::ByMaster { allowed: true, .. } => {
                    engine.grant_for_skill(&call, pending.detail.clone());
                }
                PermissionAnswer::AllowForSession => {
                    engine.remember(&pending.detail);
                    engine.grant_for_skill(&call, pending.detail.clone());
                }
                _ => engine.drop_skill_call(&call),
            }
        }
        let allowed = answer.allows();
        let text = if allowed {
            self.l.t("card_sent")
        } else {
            let declined = self.l.t("skill_declined").replace("{name}", name);
            match answer {
                PermissionAnswer::Deny(Some(reason))
                | PermissionAnswer::ByMaster { reason, .. } => format!("{declined} {reason}"),
                PermissionAnswer::Withdrawn { reason } => {
                    let text = self.l.t("permission_withdrawn");
                    format!("{} ({reason})", text.replace("{detail}", name))
                }
                _ => declined,
            }
        };
        if let Some(card) = &pending.card {
            self.mark_card(card, &text);
        }
        if !allowed {
            self.agents[index].items.push(ChatItem::Notice {
                text,
                kind: NoticeKind::Error,
            });
            self.agents[index].news += 1;
            return None;
        }
        // 動いている間と止めている間（利用枠の待ちなど。`deliver_first` と同じ条件）は、始め直す依頼を受け箱の先頭に
        // 積み、今の作業が終わってから始める（2 つめの依頼を同時に始めない）。会話を読めないときも受け箱に残す。
        if self.agents[index].busy
            || self.usage_held(index)
            || self.unread_stall(index, shown.now).is_some()
        {
            let delivery = self.skill_delivery(&waiting);
            self.deliver_first(index, delivery, shown);
            return None;
        }
        // 許された: 同じ依頼を始め直す（会話にはもう打った文を出してあるので、知らせの行だけを足す）。
        let mut request = if waiting.images.is_empty() {
            Request::Prompt(waiting.prompt.clone())
        } else {
            Request::WithImages {
                prompt: waiting.prompt.clone(),
                images: waiting.images.clone(),
            }
        };
        self.open_request(index, &mut request, waiting.quotes.clone());
        self.agents[index].invoked_skill = Some(waiting.invoked.clone());
        // 人が `@` で添えた resources も、始め直す依頼に渡す。
        self.agents[index].mentioned_resources = waiting.resources.clone();
        self.agents[index].sent_skill = Some(waiting.clone());
        let item = ChatItem::Notice {
            text: self
                .l
                .t("permission_allowed_resume")
                .replace("{name}", name),
            kind: NoticeKind::Info,
        };
        if let Err(key) = self.start_run(
            index,
            item,
            request,
            &waiting.shown,
            Task::User(waiting.parts.clone()),
            shown,
        ) {
            self.agents[index].invoked_skill = None;
            self.agents[index].sent_skill = None;
            self.effects.push(Effect::Error(self.l.t(key)));
        }
        None
    }

    /// 答え 1 つを反映し、届ける依頼を作ります。
    pub(crate) fn answer_delivery(&mut self, index: usize, answered: Answered) -> Delivery {
        let is_question = matches!(answered, Answered::Question { .. });
        let work = self.answered_work(index, &answered);
        let reason = match &answered {
            Answered::Question { answers, .. } => DeliveryReason::Answered(answers.clone(), work),
            // マスターが断ったか取り下げても、人の依頼は続いている（元の作業を引き継ぐ）。
            Answered::Permission(_, answer)
                if answer.allows()
                    || matches!(
                        answer,
                        PermissionAnswer::ByMaster { .. } | PermissionAnswer::Withdrawn { .. }
                    ) =>
            {
                DeliveryReason::Allowed(work)
            }
            Answered::Permission(..) => DeliveryReason::Mention,
        };
        let mut grant = None;
        let (card, (header, text, prompt, origin)) = match answered {
            Answered::Question {
                origin,
                card,
                answers,
            } => {
                let header = self.l.t("answer_question_header");
                let reply = question::reply_text(&answers);
                let prompt = crate::ask::answered_question(&header, &reply);
                (card, (header, reply, prompt, origin))
            }
            Answered::Permission(pending, answer) => {
                let card = pending.card.clone();
                // 1 回だけの許可を残す答え。どの許可の知らせかを、型で持たせる。
                // マスターが許した MCP の起動は `McpHub::answered_by_master` が覚える（人の許しにしない）。
                let once = matches!(answer, PermissionAnswer::Allow)
                    || (matches!(answer, PermissionAnswer::ByMaster { allowed: true, .. })
                        && !matches!(pending.detail, PermissionDetail::McpServer { .. }));
                if once && !pending.detail.needs_another_look() {
                    grant = Some(pending.detail.clone());
                }
                (card, self.permission_answer(index, &pending, answer))
            }
        };
        // 投稿から答えたなら、その投稿のカードに答えの中身を記録する（質問は、答えたときに質問ごとの答えを
        // 残しているので、モデルに渡す英語の文では書き換えない）。
        if let Some(card) = &card
            && !is_question
        {
            self.mark_card(card, &text);
        }
        let mut prompt = prompt;
        if let Some((channel, post)) = &origin
            && let Some(target) = self.channels.iter().find(|c| &c.id == channel)
        {
            let thread = target
                .find_any(post)
                .map(|found| found.parent.clone().unwrap_or_else(|| found.id.clone()))
                .unwrap_or_else(|| post.clone());
            prompt.push_str(&crate::ask::place_hint(&target.name, &thread));
        }
        let (channel, post) = origin.unwrap_or_default();
        Delivery {
            // 回答は `reason` に質問ごとに持つ。
            parts: UserText::Unknown,
            header,
            text,
            prompt,
            channel,
            post,
            images: Vec::new(),
            after_update: false,
            grant,
            skill: None,
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: Vec::new(),
            quotes: Vec::new(),
            reason,
        }
    }

    /// 実行許可の答えを反映します。許されたら、その中身に 1 回だけ使える許可を残します（実行はエージェントが
    /// 同じ呼び出しをし直したとき）。「このセッションでは聞かない」なら、今までどおり覚えます。
    pub(crate) fn permission_answer(
        &mut self,
        index: usize,
        pending: &PendingPermission,
        answer: PermissionAnswer,
    ) -> (String, String, String, Option<(String, String)>) {
        let header = self.l.t("answer_permission_header");
        let summary = permission_summary(&pending.detail, &self.l);
        // 頼んだエージェント（モデル）に渡す文なので、秘密らしい値は伏せる。
        let plain = truncate_chars(&permission_plain(&pending.detail.redacted()), 800);
        // MCP の起動は、答えを受けた次の依頼（この答えを届ける依頼）の頭で起こす。断ったら、次から起こさない。
        let by_master = matches!(answer, PermissionAnswer::ByMaster { .. });
        let launch = match &pending.detail {
            // マスターの答えは、このエージェントの起動にだけ効かせる（人の答えとしては覚えない）。
            PermissionDetail::McpServer { fingerprint, .. } if by_master => {
                if let Some(fingerprint) = fingerprint {
                    self.agents[index]
                        .mcp
                        .answered_by_master(fingerprint, answer.allows());
                }
                true
            }
            // 取り下げただけなら、許しも断りも覚えない（次につなぐときにまた聞く）。
            PermissionDetail::McpServer { fingerprint, .. }
                if matches!(answer, PermissionAnswer::Withdrawn { .. }) =>
            {
                if let Some(fingerprint) = fingerprint {
                    self.agents[index].mcp.withdraw_card(fingerprint);
                }
                true
            }
            PermissionDetail::McpServer { fingerprint, .. } => {
                let allowed = matches!(answer, PermissionAnswer::Allow);
                if let Some(fingerprint) = fingerprint {
                    self.agents[index].mcp.answered(fingerprint, allowed);
                    // 同じチャンネルと作業フォルダでは、いちばん新しい答えが勝つ（断れば、ほかのカードへの前の許しも
                    // 忘れる）。値を見ずに許したカードは、許しとして覚えない。
                    if let Some(folder) = &self.agents[index].workspace
                        && !(allowed && pending.detail.needs_another_look())
                    {
                        let channel = self.channel_memo_env(index);
                        mcp::AnsweredLaunch::of(channel.as_ref(), folder, fingerprint)
                            .answer(allowed, std::time::Instant::now());
                    }
                }
                true
            }
            _ => false,
        };
        let outcome = {
            let mut engine = self.agents[index]
                .permissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match &answer {
                // 1 回だけの許しは、カードを出した呼び出しに入れる（スキルの呼び出しのカードなら、その呼び出しに結ぶ）。
                // 人が許したら、判定が続けて断った数を 0 に戻す。
                PermissionAnswer::Allow => {
                    // 保存で伏せた値を見ずに許したカードは、許しを残さない（し直した呼び出しで、値を見せて聞き直す）。
                    if !pending.detail.needs_another_look() {
                        engine.grant_answered(pending.skill_call.as_ref(), pending.detail.clone());
                    }
                    if launch {
                        crate::ask::PermissionOutcome::AllowLaunch
                    } else {
                        crate::ask::PermissionOutcome::Allow
                    }
                }
                // 「今後は聞かない」は決まりとして覚え、スキルの呼び出しのカードなら、その呼び出しにも 1 回の許しを結ぶ
                // （覚えた決まりを見ない道でも、答えが効くように）。
                PermissionAnswer::AllowForSession => {
                    engine.remember(&pending.detail);
                    if let Some(call) = &pending.skill_call {
                        engine.grant_for_skill(call, pending.detail.clone());
                    }
                    crate::ask::PermissionOutcome::AllowForSession
                }
                PermissionAnswer::ByMaster { allowed: true, .. } => {
                    if launch {
                        crate::ask::PermissionOutcome::AllowLaunch
                    } else {
                        engine.grant_answered(pending.skill_call.as_ref(), pending.detail.clone());
                        crate::ask::PermissionOutcome::Allow
                    }
                }
                PermissionAnswer::ByMaster { reason, .. } => {
                    crate::ask::PermissionOutcome::Deny(Some(reason))
                }
                PermissionAnswer::Deny(reason) => {
                    crate::ask::PermissionOutcome::Deny(reason.as_deref())
                }
                PermissionAnswer::Withdrawn { reason } => {
                    crate::ask::PermissionOutcome::Withdrawn(reason)
                }
                // カードの答えには来ない。来ても許さない。
                PermissionAnswer::Pending | PermissionAnswer::Busy => {
                    crate::ask::PermissionOutcome::Deny(None)
                }
            }
        };
        let key = match &answer {
            PermissionAnswer::ByMaster { allowed: true, .. } => "permission_allowed_by_master",
            PermissionAnswer::ByMaster { .. } => "permission_denied_by_master",
            PermissionAnswer::Withdrawn { .. } => "permission_withdrawn",
            PermissionAnswer::Allow | PermissionAnswer::AllowForSession => "permission_allowed",
            _ => "permission_denied",
        };
        let mut text = self.l.t(key).replace("{detail}", &summary);
        if let PermissionAnswer::Deny(Some(reason))
        | PermissionAnswer::ByMaster { reason, .. }
        | PermissionAnswer::Withdrawn { reason } = &answer
        {
            text.push_str(&format!(" ({reason})"));
        }
        let prompt =
            crate::ask::answered_permission(&header, &pending.agent, &plain, outcome, by_master);
        (header, text, prompt, pending.origin.clone())
    }

    /// 投稿のカードに、届けた答えの中身を記録します。
    pub(crate) fn mark_card(&mut self, card: &CardRef, text: &str) {
        let Some(target) = self.channels.iter().position(|c| c.id == card.channel) else {
            return;
        };
        // エージェントの画面から答えたカードは、メモリに持つ範囲の外の古い投稿のこともある。
        let marked = self.change_post(target, &card.post, |found| {
            match found.card.as_mut().and_then(|card| card.answered.as_mut()) {
                Some(answered) if answered.text != text => {
                    answered.text = text.to_owned();
                    (true, true)
                }
                _ => (false, false),
            }
        });
        if marked == Ok(Some(true)) {
            self.save_channel(target);
        }
    }

    /// 質問や確認の答えを、ほかのメンションより先に届けます（動いている間は受け箱の先頭に入れる）。
    /// アップデートの区切りを待つ間も、手の空いたエージェントにはすぐ届ける（受け箱に積むと、起動し直したあとに
    /// 続きの予約のあとで届き、モデルが同じ確認をもう一度出しかねない）。届いたエージェントは、合図が出ているので
    /// 新しいツールを始めずに区切りで止まる。
    pub(crate) fn deliver_first(&mut self, index: usize, delivery: Delivery, shown: &Shown) {
        let held = self.usage_held(index);
        if self.agents[index].busy || held {
            self.agents[index].inbox.push_front(delivery);
            self.save_agent(index);
            return;
        }
        self.deliver_unless(index, delivery, shown, held);
    }

    /// `/名前` のスキルの確認を待っていた依頼と、許しのあとに受け箱に積んだスキルの依頼を捨て、会話の補足の行に
    /// 捨てたと出します（止めたとき・アーカイブしたとき）。まだ始めていない、人が送って順番を待つ `/名前` の依頼は、
    /// ほかの順番待ちと同じく残します。
    pub(crate) fn drop_waiting_skills(&mut self, index: usize) {
        let agent = &mut self.agents[index];
        agent.sent_skill = None;
        // スキルの本文の中のコマンドのために残した 1 回だけの許しも捨てる。
        agent
            .permissions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drop_skill_calls();
        let mut dropped: Vec<String> = agent
            .waiting_skill
            .take()
            .map(|waiting| waiting.invoked.name)
            .into_iter()
            .collect();
        let mut images = Vec::new();
        agent.inbox.retain(|delivery| match &delivery.skill {
            Some(skill) if delivery.typed().is_none() => {
                dropped.push(skill.name.clone());
                images.extend(delivery.images.iter().cloned());
                false
            }
            _ => true,
        });
        if dropped.is_empty() {
            return;
        }
        if let Some(dir) = &self.post_images_dir {
            crate::post_image::remove(dir, &images);
        }
        for name in dropped {
            let text = self.l.t("skill_waiting_dropped").replace("{name}", &name);
            self.agents[index]
                .items
                .push(ChatItem::Aside(crate::aside::Aside::new(
                    crate::aside::AsideKind::SkillDropped,
                    &name,
                    &text,
                )));
        }
        self.agents[index].news += 1;
        self.save_agent(index);
    }

    /// 受け箱に積み直す `/名前` の依頼の画像を、投稿の画像の置き場に書き、その名前を返します（始めたら消す）。置き場が無いときは
    /// 画像を添えずに始め、書けなかったときは知らせます。
    pub(crate) fn keep_skill_images(&mut self, images: &[crate::attachment::Image]) -> Vec<String> {
        let Some(dir) = self
            .post_images_dir
            .as_deref()
            .filter(|_| !images.is_empty())
        else {
            return Vec::new();
        };
        let stem = format!("{}-{}", SKILL_HEAD, crate::store::new_id());
        crate::post_image::save(dir, &stem, images).unwrap_or_else(|error| {
            self.fail("save_failed", error);
            Vec::new()
        })
    }

    /// 許しの届いた `/名前` の依頼を、受け箱に積む形にします。添えた画像は、置き場に書いて名前で持ちます
    /// （`keep_skill_images`）。
    pub(crate) fn skill_delivery(&mut self, waiting: &WaitingSkill) -> Delivery {
        let images = self.keep_skill_images(&waiting.images);
        Delivery {
            parts: waiting.parts.clone(),
            header: self
                .l
                .t("permission_allowed_resume")
                .replace("{name}", &waiting.invoked.name),
            text: waiting.shown.clone(),
            prompt: waiting.prompt.clone(),
            channel: String::new(),
            post: String::new(),
            images,
            after_update: false,
            grant: None,
            skill: Some(waiting.invoked.clone()),
            typed_shown: true,
            mcp_prompt: None,
            // 人が `@` で添えた resources も持たせ、始め直すときに渡す。
            mcp_resources: waiting.resources.clone(),
            read_posts: Vec::new(),
            quotes: waiting.quotes.clone(),
            reason: DeliveryReason::Mention,
        }
    }

    /// 利用枠からの再開を待っているか。待っている間は受け箱のメンションを送り出しません
    /// （送ると、また上限に当たって待ちが延びるため）。時刻を過ぎていた（人に任せた）予約は待っているに数えません。
    pub(crate) fn usage_held(&mut self, index: usize) -> bool {
        self.refresh_schedule_cache();
        self.scheduled_ahead(&self.agents[index].key, &[By::UsageLimit])
    }

    /// 人が答えたカードを出した作業の ID。質問への回答は、その作業に足します。断った確認は、前の依頼の取り消しかも
    /// しれないので記録し、作業は続けません（空を返す）。マスターが答えた確認は、断っても人の取り消しではないので、
    /// 作業を続けます。
    pub(crate) fn answered_work(&mut self, index: usize, answered: &Answered) -> String {
        let agent = &self.agents[index];
        let (origin, card, in_chat) = match answered {
            Answered::Question { origin, card, .. } => (origin, card, &agent.question_work),
            Answered::Permission(pending, _) => {
                (&pending.origin, &pending.card, &agent.permission_work)
            }
        };
        let work = match card {
            Some(card) => self.works.asker(&card.post),
            None => in_chat.clone(),
        };
        let thread = origin
            .as_ref()
            .and_then(|(channel, post)| self.thread_place(channel, post));
        let places: Vec<Place> = std::iter::once(agent.chat_place()).chain(thread).collect();
        match answered {
            Answered::Question { answers, .. } => {
                self.works.answered(&work, places, answers.clone())
            }
            Answered::Permission(
                _,
                PermissionAnswer::Allow
                | PermissionAnswer::AllowForSession
                | PermissionAnswer::ByMaster { .. }
                | PermissionAnswer::Withdrawn { .. },
            ) => work,
            Answered::Permission(pending, answer) => {
                let action = permission_plain(&pending.detail.redacted());
                let reason = match answer {
                    PermissionAnswer::Deny(Some(reason)) => reason.as_str(),
                    _ => "",
                };
                let said = Said::Denied(format!("{action}\n{reason}"));
                self.works.log.say(None, places, said);
                String::new()
            }
        }
    }

    /// これから始める依頼の文に、引用の中身を入れます（待つ間に変わった分も、今の形で渡る）。渡らなかったときに ID だけの形へ
    /// 戻せるよう、入れた場所を `start_run` に渡します。
    pub(crate) fn open_request(
        &mut self,
        index: usize,
        request: &mut Request,
        mut quotes: Vec<Quoted>,
    ) {
        let (Request::Prompt(prompt) | Request::WithImages { prompt, .. }) = request else {
            return;
        };
        // 会話を読めなければ依頼も始まらない（`start_run` が同じわけで断る）。
        if quotes.is_empty() || !self.read_conversation(index) {
            return;
        }
        crate::handover::open_quotes(prompt, &mut quotes, |quote| {
            self.quoted_for_agent(index, "", quote)
        });
        self.agents[index].reading_quotes = Some((prompt.clone(), quotes));
    }

    /// 投稿のカードに答えます。答えたことをすぐ投稿に記録し（二度は答えられない）、頼んだエージェントへ
    /// 答えを届けます（中身の記録は届けるときに書き直す）。答えを待つカードがあり、記録したら真を返します。
    pub(crate) fn answer_card(&mut self, index: usize, post: &str, reply: CardReply) -> bool {
        let channel_id = self.channels[index].id.clone();
        // 答えを待っているカードのときだけ書き換える（触れただけで投稿の並びの番号を進めない）。
        let Some(at_post) = self.channels[index]
            .posts
            .iter()
            .position(|p| p.id == post && p.card.as_ref().is_some_and(|card| card.waiting()))
        else {
            return false;
        };
        let Some(card) = self.channels[index].posts[at_post].card.as_mut() else {
            return false;
        };
        let at = store::now_secs();
        let agent = self.agents.iter().position(|agent| agent.key == card.agent);
        let text = match (&reply, agent) {
            (CardReply::Dismiss, _) => self.l.t("question_dismissed"),
            (_, None) => self.l.t("card_agent_gone"),
            _ => self.l.t("card_sent"),
        };
        // 質問なら、質問ごとの答えを残し、カードに「質問・答え」を並べて出す。
        let answers = match &reply {
            CardReply::Question(answers) => answers.clone(),
            _ => Vec::new(),
        };
        // 断った・取り下げたかは、答えの種類から決める（畳んだカードの印の色）。
        let declined = declines(&reply);
        // 取り下げは届ける物が無いので、エージェントがいなくても「届かなかった」とはしない。
        let delivered = agent.is_some() || matches!(reply, CardReply::Dismiss);
        let reason = match &reply {
            CardReply::Permission(PermissionAnswer::Deny(reason)) => reason.clone(),
            CardReply::Permission(
                PermissionAnswer::ByMaster { reason, .. } | PermissionAnswer::Withdrawn { reason },
            ) => Some(reason.clone()),
            _ => None,
        };
        let by_master = matches!(
            reply,
            CardReply::Permission(PermissionAnswer::ByMaster { .. })
        );
        card.answered = Some(crate::card::CardAnswer {
            at,
            text,
            answers,
            declined,
            closed: false,
            delivered: Some(delivered),
            reason,
            by_master,
        });
        let card = card.clone();
        self.save_channel(index);
        self.effects
            .push(super::Effect::Talk(super::TalkEffect::CardAnswered(
                post.to_owned(),
            )));
        let Some(agent) = agent else {
            return true;
        };
        let origin = card.origin.map(|origin| (channel_id.clone(), origin));
        let card_ref = Some(CardRef {
            channel: channel_id,
            post: post.to_owned(),
        });
        let answered = match (reply, card.kind) {
            (
                CardReply::Permission(answer),
                crate::card::CardKind::Permission {
                    description,
                    detail,
                    skill_call,
                },
            ) => Answered::Permission(
                std::sync::Arc::new(PendingPermission {
                    // 投稿のカードから答えるので、会話のカードの番号とは照合しない。
                    number: 0,
                    agent: card.label,
                    description,
                    detail,
                    origin,
                    card: card_ref,
                    skill_call,
                    to_master: card.to_master,
                }),
                answer,
            ),
            (CardReply::Question(answers), crate::card::CardKind::Question { .. }) => {
                Answered::Question {
                    origin,
                    card: card_ref,
                    answers,
                }
            }
            _ => return true,
        };
        self.agents[agent].answered.push(answered);
        true
    }
}

/// 投稿のカードで押されたもの。
#[derive(Debug)]
pub(crate) enum CardReply {
    Permission(PermissionAnswer),
    Question(Vec<question::Answer>),
    /// 質問を答えずに取り下げる。
    Dismiss,
}

/// 回答が拒否か（実行許可を拒否した・質問を取り下げた）。畳んだカードの印の色に使います。
pub(crate) fn declines(reply: &CardReply) -> bool {
    matches!(
        reply,
        CardReply::Dismiss
            | CardReply::Permission(
                PermissionAnswer::Deny(_)
                    | PermissionAnswer::ByMaster { allowed: false, .. }
                    | PermissionAnswer::Withdrawn { .. }
            )
    )
}
