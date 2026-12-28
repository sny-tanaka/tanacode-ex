//! Runtime から届いた出来事の反映。

use super::{
    AgentAttached, Asked, ChatItem, Core, Effect, Shown, elicitation_id, first_line, last_reply,
    late_asks::LatePlace,
};
use crate::{
    ProviderKind, channel,
    judge::Task,
    provider,
    remote_push::Waiting,
    runtime::{self, Request, UiEvent},
    store::{self, NoticeKind},
    tools::{ToolResult, truncate_chars},
};
use std::{collections::VecDeque, path::Path};

/// 会話の中身を使わずに答えられる頼み（答えの口を持ち、会話の行にも履歴にも触れない）。会話を読めない間も先に答える。
/// 途中の依頼が届いた知らせは会話に行を足すので、入らない。
pub(crate) fn answers_without_conversation(event: &UiEvent) -> bool {
    matches!(
        event,
        UiEvent::React(_)
            | UiEvent::PostsRead(_)
            | UiEvent::Undelivered(..)
            | UiEvent::Steer(
                crate::steer::News::Next(_)
                    | crate::steer::News::Returned { .. }
                    | crate::steer::News::Later
            )
            | UiEvent::Change(_)
            | UiEvent::NameThread(_)
            | UiEvent::Read(_)
            | UiEvent::Manage(_)
            | UiEvent::Configure(_)
    )
}

impl Core {
    /// エージェントに届いた出来事のうち、今反映できる物を届いた順に取り出します。外した会話に届いた出来事（ストリーミング、
    /// ツールの結果など）は、会話を読んでから反映します（取りこぼさない）。読めなければ残し、間を空けて読み直します（見出しだけの
    /// 会話に反映すると、履歴の二重やツールの結果の取りこぼしになる）。会話の中身が不要な頼み（答えの口を持つ物）は、読めなくても
    /// 先に答えます。`retry_now` なら、読み直しの時刻を待たずに会話を読みます（閉じる前の `save_all`）。
    fn take_events(&mut self, index: usize, now: f64, retry_now: bool) -> Vec<UiEvent> {
        // 毎回全員を見るので、届いた物があるときだけ書き換える（書き換えると、公開する分を比べ直す）。
        let agent = &self.agents[index];
        let arrived: Vec<UiEvent> = agent.rx.try_iter().collect();
        if arrived.is_empty() && agent.unapplied.is_empty() {
            return Vec::new();
        }
        self.agents[index].unapplied.extend(arrived);
        let ready = self.read_for_work(index, now, retry_now, Core::read_conversation);
        let agent = &mut self.agents[index];
        if ready {
            agent.unapplied.drain(..).collect()
        } else {
            let (answer, kept): (VecDeque<UiEvent>, VecDeque<UiEvent>) =
                std::mem::take(&mut agent.unapplied)
                    .into_iter()
                    .partition(answers_without_conversation);
            agent.unapplied = kept;
            answer.into_iter().collect()
        }
    }

    /// エージェントに届いた出来事を、届いた順に反映します（ファイルが変わったかもしれなければ真）。見ていたエージェントを
    /// アーカイブしたら `shown` も移した先に変え、続く出来事はそこを見ているものとして反映します。
    pub(crate) fn apply_agent_events(
        &mut self,
        index: usize,
        shown: &mut Shown,
        retry_now: bool,
    ) -> bool {
        let mut files_changed = false;
        for event in self.take_events(index, shown.now, retry_now) {
            files_changed |= self.apply_event(index, event, shown);
        }
        files_changed
    }

    /// `take_events` で取り出した出来事を 1 つ反映します。ツールへの返事もここで送ります。画面側の後始末（`Effect`）は、この後に
    /// 続けて行われます。
    pub(crate) fn apply_event(&mut self, index: usize, event: UiEvent, shown: &mut Shown) -> bool {
        let mut requeued_images = Vec::new();
        // `Agent::apply` だけでは答えられない物を、先に処理する。
        let event = match event {
            // 区切りで受け箱に積み直す `/名前` の依頼に、送ったときの画像も持たせる（`apply` が `sent_skill` を消す前に
            // 置き場に書く）。
            UiEvent::SkillRequeue {
                invoked,
                prompt,
                resources,
            } => {
                let images = self.agents[index]
                    .sent_skill
                    .as_ref()
                    .filter(|sent| sent.invoked == invoked)
                    .map(|sent| sent.images.clone())
                    .unwrap_or_default();
                requeued_images = self.keep_skill_images(&images);
                UiEvent::SkillRequeue {
                    invoked,
                    prompt,
                    resources,
                }
            }
            UiEvent::Post(request) => {
                let result = self.agent_post_quoting(
                    index,
                    &request.channel,
                    (request.thread, request.quote),
                    request.text,
                    AgentAttached {
                        images: request.images,
                        files: request.files,
                    },
                    shown,
                );
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::React(request) => {
                let result = self.agent_react(index, &request, shown);
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::PostsRead(read) => {
                let key = self.agents[index].key.clone();
                self.mark_posts_read(&key, &read);
                return false;
            }
            UiEvent::Undelivered(left) => {
                self.keep_undelivered(index, left);
                return false;
            }
            UiEvent::Steer(news) => {
                self.steer_news(index, news);
                return false;
            }
            UiEvent::Change(request) => {
                let result = self.agent_change(index, &request);
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::NameThread(request) => {
                let result = self.agent_name_thread(index, &request);
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::Read(request) => {
                // 変更（git）を読むのは時間がかかることがあるので、画面を止めないよう別のスレッドで。
                if let runtime::ReadKind::AgentDiff { name, path } = &request.kind {
                    match self.visible_agent(index, name) {
                        Ok(peer) => {
                            let folder = self.agents[peer].workspace.clone();
                            let work = &self.agents[peer].work_folders;
                            let others = crate::work_folder::reachable(work, &[]);
                            let path = path.clone();
                            let answer = request.answer;
                            std::thread::spawn(move || {
                                let result = match folder {
                                    Some(folder) => {
                                        match crate::peers::diff_all(
                                            &folder,
                                            &others,
                                            path.as_deref(),
                                        ) {
                                            Ok(text) => ToolResult::ok(text),
                                            Err(error) => ToolResult::error(error),
                                        }
                                    }
                                    None => ToolResult::error(
                                        "このエージェントはフォルダを開いていません。",
                                    ),
                                };
                                let _ = answer.send(result);
                            });
                        }
                        Err(error) => {
                            let _ = request.answer.send(error);
                        }
                    }
                    return false;
                }
                // ほかのエージェントの会話を読むツールは、その会話を先に読んでおく。読めなければ、
                // 「最近の会話なし」と取り違えないよう、読めなかったことを返す。
                if let runtime::ReadKind::Agent { name, .. } = &request.kind
                    && let Ok(peer) = self.visible_agent(index, name)
                    && !self.read_conversation(peer)
                {
                    let _ = request.answer.send(ToolResult::error(format!(
                        "@{name} の会話を読み込めませんでした。"
                    )));
                    return false;
                }
                // 投稿の履歴は DB から読むので、読むチャンネルの、まだ書いていない投稿の変更を先に書く。
                // 書けなかったチャンネルは手元から読む（書けなかった変更を抜かした答えを返さない）。
                let targets = self.read_targets(index, &request.kind);
                let unwritten = self.flush_posts(&targets);
                let sources = self.post_sources(unwritten);
                let result = self.agent_read_from(index, &request.kind, &sources);
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::Manage(request) => {
                let result = self.agent_manage(index, &request.kind, shown);
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::AskMaster(request) => {
                let result = self.deliver_master_ask(
                    index,
                    &request.desk,
                    &request.id,
                    request.prompt,
                    shown,
                );
                let _ = request.answer.send(result);
                return false;
            }
            UiEvent::Configure(request) => {
                let result = self.agent_configure(index, &request, shown);
                let _ = request.answer.send(result);
                return false;
            }
            // 質問と確認はすぐ返す。チャンネルで頼まれた作業なら、きっかけの投稿のスレッドに
            // カードを付けた投稿として出し、そうでなければセッションの画面のカードに出す。
            UiEvent::Permission(request) => {
                let Some(request) = self.post_permission_card(index, request, shown) else {
                    return false;
                };
                // 会話のカードがマスターの答える物かは、`late` があるかで決まる。
                let late = request.late.clone();
                let call = request.skill_call.clone();
                let agent = &mut self.agents[index];
                if agent.offer_permission(request, &self.l)
                    && let (Some(card), Some(late)) = (&agent.pending_permission, late)
                {
                    let place = LatePlace::Chat(card.number);
                    self.ask_master_later(index, place, *late, call);
                }
                return false;
            }
            UiEvent::UsageLimit(hit) => {
                self.usage_limit_hit(index, &hit, store::now_secs());
                return false;
            }
            UiEvent::McpConnected => {
                let agent = &mut self.agents[index];
                agent.mcp_connecting = false;
                // 待っていた文は、閉じるかを決める前に送り直す（`Core::step`）。
                let agent = agent.key.clone();
                self.mcp_connected.push(agent);
                return false;
            }
            // `@` で添えたつもりの resource を読めなかった。依頼はそのまま送ったので、会話と知らせに出す。
            UiEvent::McpResourcesUnread(mentions) => {
                self.notify_unattached(index, "mcp_resources_unread", &mentions);
                return false;
            }
            // 積んでから始めるまでに人格を替えて、Runtime が外した物。
            UiEvent::McpResourcesDenied(mentions) => {
                self.notify_unattached(index, "mcp_resource_persona_denied", &mentions);
                return false;
            }
            UiEvent::WarmUpFailed(reason) => {
                let text = self
                    .l
                    .t("agent_go_online_failed")
                    .replace("{reason}", &reason);
                self.agents[index].items.push(ChatItem::Notice {
                    text: text.clone(),
                    kind: NoticeKind::Error,
                });
                self.effects.push(Effect::Error(text));
                return false;
            }
            // Remote Control のセッションの ID は、エージェントごとに保存する（アプリを起こし直しても付け直す）。
            UiEvent::RemoteSession(id) => {
                self.save_remote_session(index, id.as_deref());
                return false;
            }
            UiEvent::RemoteEnded(end) => {
                self.remote_ended(index, end, shown);
                return false;
            }
            // スマホ・claude.ai から使ったのも「使った」に数える（使わない時間で閉じるまでを数え直す）。
            UiEvent::RemoteTurnEnded => {
                self.agents[index].last_active = store::now_secs();
                return false;
            }
            // スマホ・claude.ai から依頼が来た。手が空いていれば、この会話の依頼として引き取る（作業中なら、
            // 作業が終わったときに引き取る）。
            UiEvent::RemoteRequest => {
                if self.agents[index].busy
                    && let Some(prompt) = self.agents[index].live.waiting_remote()
                {
                    self.log_remote(index, &prompt);
                }
                self.adopt_remote_request(index, shown);
                return false;
            }
            UiEvent::RemoteSection(prompt) => {
                self.log_remote(index, &prompt);
                UiEvent::RemoteSection(prompt)
            }
            UiEvent::Finished => {
                self.agents[index].requeued_skill = false;
                // 止まらずに終わったので、待っている再開の予約は不要。
                self.cancel_agent_resumes(index);
                self.agents[index].limit_retries = 0;
                self.note_update_end(index, false);
                self.rewake_held_news(index);
                UiEvent::Finished
            }
            // `/名前` を受け箱に積み直しただけで止まった依頼は、何も始めていないので続きの予約を入れない
            // （起動し直したあと、積み直した `/名前` を新しい依頼として 1 回だけ始める）。
            UiEvent::Paused if self.agents[index].requeued_skill => {
                self.agents[index].requeued_skill = false;
                self.note_update_end(index, false);
                // 積み直した `/名前` を受け箱ごと残す（閉じる途中で落ちても、起動し直したあとに始める）。
                self.save_agent(index);
                UiEvent::Paused
            }
            stopped @ (UiEvent::Paused | UiEvent::Cancelled) => {
                self.agents[index].requeued_skill = false;
                self.note_update_end(index, true);
                self.rewake_held_news(index);
                stopped
            }
            UiEvent::Failed(message) => {
                self.note_update_end(index, false);
                self.rewake_held_news(index);
                UiEvent::Failed(message)
            }
            UiEvent::Question(request) => {
                let Some(request) = self.post_question_card(index, request, shown) else {
                    return false;
                };
                self.agents[index].offer_question(request, &self.l);
                return false;
            }
            UiEvent::OutsideFile {
                path,
                access,
                refused,
            } => {
                self.note_outside_file(index, &path, access, refused);
                return false;
            }
            UiEvent::UnservedFile { path } => {
                self.consider_lsp_recommendation(index, &path);
                return false;
            }
            UiEvent::ProviderConversation { kind, id } => {
                self.record_provider_conversation(kind, &id);
                return false;
            }
            other => other,
        };
        let asks = matches!(event, UiEvent::Elicitation(_));
        let ended = match &event {
            UiEvent::Finished => Some(true),
            UiEvent::Failed(_) => Some(false),
            _ => None,
        };
        let agent = &mut self.agents[index];
        let was_busy = agent.busy;
        let mut files_changed = agent.apply(event, shown.now, &self.l);
        if !requeued_images.is_empty()
            && let Some(requeued) = agent.inbox.front_mut()
        {
            requeued.images = requeued_images;
        }
        if asks {
            let agent = &self.agents[index];
            let message = agent
                .pending_elicitation
                .as_ref()
                .map(|pending| truncate_chars(first_line(&pending.request.message), 200))
                .unwrap_or_default();
            let origin = agent.origin_post.clone();
            let text = format!("{}: {message}", self.l.t("card_elicitation"));
            let waits = agent
                .pending_elicitation
                .as_ref()
                .map(|pending| Waiting::Elicitation {
                    agent: agent.key.clone(),
                    id: elicitation_id(pending),
                });
            let card = waits.and_then(|waits| {
                self.post_card(index, origin, &text, Asked::Open(waits), shown)
                    .map(|(card, _)| card)
            });
            self.agents[index].elicitation_post = card;
        }
        if ended == Some(false) {
            let at = store::now_secs();
            let limit = self.agents[index].limit_resume.take();
            self.fail_in_thread(index, limit.unwrap_or(channel::WorkEnd::Failed { at }));
        }
        let agent = &mut self.agents[index];
        if was_busy && !agent.busy {
            files_changed = true;
            // 行方の知らせが無いまま終わったので、順番待ちに戻す。
            agent.take_back_handing();
            // チャンネルの作業の結果はスレッドに出るので、会話を読む必要があるのは、1 対 1 の作業と失敗だけ。
            agent.unread = shown.conversation.as_ref() != Some(&agent.key)
                && (agent.unread
                    || agent.ends_for_user()
                    || agent.compact_failed
                    || ended == Some(false));
            agent.updated_at = store::now_secs();
            self.save_agent(index);
            if self.agents[index].replies_as_post {
                self.post_reply(index, shown);
            }
            self.mark_quiet(index);
            if ended == Some(false) {
                self.hold_typed_after_failure(index);
            }
            // 終了の途中に読み直した出来事では、次の作業を始めない。
            if self.quit.leaving {
                return files_changed;
            }
            // 作業中に届いたスマホ・claude.ai からの依頼を、報告・受け箱より先に引き取る（CLI はもうその
            // ターンを進めている）。報告と受け箱は、その依頼が終わったときに進める。
            if self.adopt_remote_request(index, shown) {
                return files_changed;
            }
            // 動いている間に人がアクティブに戻っていたら、その間のことを報告させる。
            if std::mem::take(&mut self.agents[index].report_pending) {
                self.report_back(index, shown);
            // 動いている間に届いたメンションを始める（利用枠からの再開を待っている間は止めておく）。
            } else if !self.inbox_held(index) {
                self.drop_used_grant_answers(index);
                self.start_from_inbox(index, shown);
            }
        }
        files_changed
    }

    /// モデルに渡らないまま終わった依頼を控えます（アプリを開き直しても次の依頼で渡すよう、DB にも書く）。
    /// 最後の依頼の画像のうち、どこにも保存されていない物（`unsaved`。入力欄で添えた物など）は、1 対 1 の依頼に添えた
    /// ファイルとして会話に置き、控えはその名前を指します（読める範囲も片付けも、添えたファイルの決まりのまま）。
    /// 渡すのをやめた依頼は、エージェントの会話に 1 度だけ知らせる（控えから外れるので、次からは出ない）。
    pub(crate) fn keep_undelivered(&mut self, index: usize, left: runtime::Left) {
        let runtime::Left {
            mut items,
            unsaved,
            dropped,
            overflowed,
            forgotten,
        } = left;
        // 受け箱で待つ依頼が「もう会話にある」と省いた投稿も、外したので読まれない（受け箱は、ターンの終わりに保存する）。
        let agent = &mut self.agents[index];
        let handing = agent
            .handing
            .iter_mut()
            .map(|handing| &mut handing.delivery);
        for delivery in handing.chain(&mut agent.unsure).chain(&mut agent.inbox) {
            crate::handover::unread(&mut delivery.read_posts, &delivery.prompt, &forgotten);
        }
        for (key, labels) in [
            ("undelivered_dropped", dropped),
            ("undelivered_overflowed", overflowed),
        ] {
            if labels.is_empty() {
                continue;
            }
            let list: Vec<String> = labels
                .iter()
                .map(|label| {
                    self.l
                        .t("undelivered_dropped_item")
                        .replace("{text}", label)
                })
                .collect();
            let text = self.l.t(key).replace("{list}", &list.join("\n"));
            self.agents[index].items.push(ChatItem::Notice {
                text,
                kind: NoticeKind::Error,
            });
        }
        if let Some(last) = items.last_mut().filter(|_| !unsaved.is_empty()) {
            let mut placed = Vec::new();
            for image in &unsaved {
                let (name, written) =
                    crate::post_file::keep_image(self.post_images_dir.as_deref(), image);
                match written {
                    Ok(()) => placed.push(name.clone()),
                    Err(error) => {
                        self.fail("save_failed", error);
                    }
                }
                // 書けなかった画像も数だけは控え、次の依頼で「無くなった」と文で伝える。
                last.images.push(name);
            }
            self.show_attached(index, placed);
        }
        self.settle_quotes(items.iter_mut().flat_map(|item| &mut item.quotes));
        let agent = &mut self.agents[index];
        if agent.undelivered == items {
            return;
        }
        let value = crate::handover::undelivered_to_value(&items);
        agent.undelivered = items;
        let key = agent.key.clone();
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_undelivered(&key, &value)
        {
            self.fail("save_failed", error);
        }
    }

    /// エージェントがファイルのツールで、フォルダの外を読み書きしようとした（`UiEvent::OutsideFile`）。一覧に足して保存します。
    pub(crate) fn note_outside_file(
        &mut self,
        index: usize,
        path: &Path,
        access: crate::outside_reads::Access,
        refused: bool,
    ) {
        let Some(rules) = self.outside_rules(index) else {
            return;
        };
        if crate::outside_reads::record(
            &mut self.agents[index].outside_files,
            &rules,
            path,
            access,
            refused,
        ) {
            self.save_outside_files(index);
        }
    }

    pub(crate) fn save_outside_files(&mut self, index: usize) {
        let write = |core: &mut Self| -> Option<rusqlite::Result<bool>> {
            let agent = &core.agents[index];
            let db = core.db.as_mut()?;
            Some(db.save_outside_files(&agent.key, &agent.outside_files))
        };
        // まだ行の無いエージェント（保存する前）なら、先にエージェントを保存してから書く（黙って捨てない）。
        let result = match write(self) {
            Some(Ok(false)) => {
                self.save_agent(index);
                write(self)
            }
            other => other,
        };
        if let Some(Err(error)) = result {
            self.fail("save_failed", error);
        }
    }

    /// エージェント `index` の「フォルダの外」の一覧に載せるかを決める場所（作業フォルダ・ホーム・除く場所）。
    pub(crate) fn outside_rules(&self, index: usize) -> Option<crate::outside_reads::Rules> {
        let workspace = self.agents[index].workspace.clone()?;
        // 除く Claude の設定フォルダは、この接続のものだけ（tanacode と同じ。接続の設定・`CLAUDE_CONFIG_DIR`・
        // `~/.claude` の順）。Claude の接続でなければ除かない。
        let claude_dir = self
            .agent_connection(index)
            .filter(|(profile, _)| profile.kind == ProviderKind::Claude)
            .and_then(|(profile, _)| self.claude_settings_roots.user_dir(&profile.claude_dir));
        Some(crate::outside_reads::Rules::new(
            workspace,
            self.claude_settings_roots.home.clone(),
            claude_dir,
            self.outside_temp_dirs.clone(),
        ))
    }

    /// 人が `@` で添えたつもりの resource を添えずに送ったことを、会話と知らせに出します（`key` は文言の鍵）。
    pub(crate) fn notify_unattached(&mut self, index: usize, key: &str, mentions: &[String]) {
        let text = self.l.t(key).replace("{mentions}", &mentions.join(", "));
        self.agents[index].items.push(ChatItem::Notice {
            text: text.clone(),
            kind: NoticeKind::Error,
        });
        self.effects.push(Effect::Error(text));
    }

    /// Provider 側の会話の ID が分かった。取り込める種類の会話（`ConversationSource::importable`）なら、中止・失敗で
    /// 再開できなくなった物や、1 回の依頼の途中で変わった物も含めて控えます（取り込みの候補から外すため）。
    pub(crate) fn record_provider_conversation(&mut self, kind: ProviderKind, id: &str) {
        if !provider::ConversationSource::importable(kind) {
            return;
        }
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.record_claude_session(id)
        {
            self.fail("save_failed", error);
        }
    }

    /// ツールを使えないエージェント（Gemini の画像のモデルなど）の返事と作った画像を、
    /// メンションした投稿のスレッドに投稿します。メンションで始めた依頼でなければ何もしません。
    pub(crate) fn post_reply(&mut self, index: usize, shown: &Shown) {
        let Some((channel_id, post)) = self.agents[index].waiting_post.clone() else {
            return;
        };
        let Some(channel) = self
            .channels
            .iter()
            .find(|channel| channel.id == channel_id)
            .map(|channel| channel.name.clone())
        else {
            return;
        };
        let (text, images) = last_reply(&self.agents[index].items);
        if text.trim().is_empty() && images.is_empty() {
            return;
        }
        let result = self.agent_post(index, &channel, Some(post.clone()), text, images, shown);
        if result.is_error {
            self.effects.push(Effect::Error(result.content));
        }
    }

    /// メンションで始めた依頼を、どこにも投稿せずに終えたら、メンションした投稿に印を付けます。
    pub(crate) fn mark_quiet(&mut self, index: usize) {
        if let Some(at) = self.agents[index].waiting_post.take() {
            self.mark_end(index, &at, channel::WorkEnd::Quiet);
        }
    }

    /// チャンネルで始まった作業の失敗を、きっかけの投稿の下に残します（通知は出さない）。チャンネルで始まっていないか、
    /// 投稿がもう無ければ何もしません。
    pub(crate) fn fail_in_thread(&mut self, index: usize, end: channel::WorkEnd) {
        let Some(at) = self.agents[index].origin_post.clone() else {
            return;
        };
        if self.mark_end(index, &at, end).is_some() {
            // 「投稿せずに作業を終えました」を重ねて付けない。
            self.agents[index].waiting_post = None;
        }
    }

    /// 前の作業が失敗で終わった。次が人の依頼なら、続けて失敗して空にならないよう、待っている人の依頼を止めます（利用枠からの
    /// 再開など、続きの予約があるときは、それが先に送られるので止めない）。
    pub(crate) fn hold_typed_after_failure(&mut self, index: usize) {
        let next = self.agents[index]
            .inbox
            .iter()
            .find(|queued| queued.typed().is_none_or(|typed| typed.leaving.is_none()));
        if next.is_none_or(|next| next.typed().is_none())
            // 「続ける」の帯の答えを待っている間は、もう止めている（帯に答えたら始められるよう、わけを重ねない）。
            || self.agents[index].resume_offer
            || self.usage_held(index)
            || self.update_resume_pending(index)
        {
            return;
        }
        self.agents[index].mark_typed_held(true);
        self.save_agent(index);
    }

    /// アクティブでない間のことを報告させます。
    pub(crate) fn report_back(&mut self, index: usize, shown: &Shown) {
        let item = ChatItem::Mention {
            header: self.l.t("status_back_header"),
            text: self.l.t("status_back_text"),
            post: None,
        };
        let prompt = crate::status::ENDED.to_owned();
        if let Err(key) = self.start_run(index, item, Request::Prompt(prompt), "", Task::App, shown)
        {
            self.effects.push(Effect::Error(self.l.t(key)));
        }
        self.save_agent(index);
    }
}
