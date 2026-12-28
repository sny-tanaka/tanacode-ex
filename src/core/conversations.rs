//! 会話の読み書き。保存と、読み込み、使わない会話をメモリから外す処理。

use super::{ChatItem, Core, Failure, OpenConversations, ToolState, WorkflowView};
use crate::{
    compact,
    store::{self, StoredAgent},
};
use std::{sync::Arc, time::Duration};

impl Core {
    /// セッションを保存します。まだ何も頼んでいないセッションは、チャンネルに参加しているものを除いて保存しません。
    pub(crate) fn save_agent(&mut self, index: usize) {
        self.store_agent(index);
    }

    /// `save_agent` と同じ。保存できた（か、保存しなくてよかった）なら真を返します。
    pub(crate) fn store_agent(&mut self, index: usize) -> bool {
        self.try_store_agent(index).unwrap_or(false)
    }

    /// `store_agent` と同じ。書くのを後にしたときは `Ok(false)`、書き込みに失敗したときは知らせた内容を返します。
    pub(crate) fn try_store_agent(&mut self, index: usize) -> Result<bool, Failure> {
        self.write_agent(index)
            .map_err(|error| self.save_failed(error))
    }

    /// `try_store_agent` と同じ。書き込みに失敗しても知らせずに返します。
    pub(in crate::core) fn write_agent(&mut self, index: usize) -> rusqlite::Result<bool> {
        if self.db.is_none() {
            return Ok(true);
        }
        // 足した行の時刻は、DB に書く時刻とそろえる。
        self.agents[index].stamp_items();
        let agent = &self.agents[index];
        // まだ当てていない出来事がある間は、追記を待つ（先に当ててから書く。足した行と出来事の順を入れ替えない）。
        if agent.held == store::Held::Header && !agent.unapplied.is_empty() {
            return Ok(false);
        }
        if agent.held == store::Held::Full
            && agent.items.is_empty()
            && !agent.archived
            && !self.is_member(&agent.key)
        {
            return Ok(true);
        }
        let stored = agent.to_saved();
        // 見出しだけの会話は、足した行（保存した行の後ろに足す）が無く、見出しも変わっていなければ書かない。
        let header = (agent.held == store::Held::Header).then(|| StoredAgent {
            entries: Vec::new(),
            marks: store::EntryMarks::new(),
            history: Vec::new(),
            ..stored.clone()
        });
        if header.is_some()
            && stored.entries.is_empty()
            && stored.history.is_empty()
            && agent.saved_header == header
        {
            return Ok(true);
        }
        if let Some(db) = self.db.as_mut() {
            db.save_agent(&stored)?;
        }
        // 見出しだけの会話に足した行は DB に書いたので、手元からは外す（次に読むと DB から来る）。
        if let Some(header) = header {
            let agent = &mut self.agents[index];
            agent.items.clear();
            agent.item_times.clear();
            agent.item_marks.clear();
            agent.set_history(Vec::new());
            agent.saved_header = Some(header);
        }
        self.db_written();
        Ok(true)
    }

    /// エージェントの会話を DB から読みます（読んであれば何もしない）。読めたら真。読めなかったら見出しだけのままにする
    /// （読めない会話を空で上書きしないため）。
    pub(crate) fn read_conversation(&mut self, index: usize) -> bool {
        match self.load_conversation(index) {
            Ok(()) => true,
            Err(error) => {
                // 同じ会話の知らせは 1 度だけ（見回り・出来事・スマホのたびに重ねない）。
                if let Some(error) = error {
                    self.fail("conversation_load_failed", error);
                }
                false
            }
        }
    }

    /// `read_conversation` の中身。読めなくても知らせず、わけを返します（同じ会話で前にも読めなかったなら `None`）。
    pub(crate) fn load_conversation(
        &mut self,
        index: usize,
    ) -> Result<(), Option<rusqlite::Error>> {
        let Some(agent) = self.agents.get(index) else {
            return Err(None);
        };
        if agent.held == store::Held::Full {
            return Ok(());
        }
        let read = match self.db.as_ref() {
            Some(db) => db.agent_conversation(&agent.key),
            None => Ok(crate::db::Conversation::default()),
        };
        match read {
            Ok(read) => {
                let key = self.agents[index].key.clone();
                let failed_before = self.failed_reads.remove(&key).is_some();
                self.agents[index].adopt_conversation(read);
                self.conversations_needed.remove(&self.agents[index].id);
                // 前に読めなかった会話が読めた（`read_retry` の読み直しなど）。会話を読めずに始められなかった予約を、
                // すぐ見回り直す（予約は毎秒は見回らない）。
                if failed_before {
                    self.rewake_held_news(index);
                }
                Ok(())
            }
            Err(error) => {
                // わけを覚え、スマホにも返す。
                let key = self.agents[index].key.clone();
                let std::collections::hash_map::Entry::Vacant(slot) = self.failed_reads.entry(key)
                else {
                    return Err(None);
                };
                slot.insert(error.to_string());
                Err(Some(error))
            }
        }
    }

    /// 会話が必要な仕事（届いた出来事を当てる・受け箱の依頼を始める）の前に、会話を読みます。読めなければ、次に読み直す時刻を
    /// 決め（だんだん間を空ける。諦めない）、その時刻までは DB を見ずに偽を返します。ほかの道（開いたときなど）で読めていれば、
    /// 時刻を待たずに真です。その時刻の描き直しは、描くたびに頼みます（`read_retry_in`）。`read` は会話の読み方です（知らせるか）。
    pub(crate) fn read_for_work(
        &mut self,
        index: usize,
        now: f64,
        retry_now: bool,
        read: impl FnOnce(&mut Self, usize) -> bool,
    ) -> bool {
        let agent = &self.agents[index];
        let due = retry_now || agent.read_retry.is_none_or(|(at, _)| now >= at);
        if agent.held == store::Held::Full || (due && read(self, index)) {
            self.agents[index].read_retry = None;
            return true;
        }
        if due {
            let tries = self.agents[index].read_retry.map_or(0, |(_, tries)| tries);
            self.agents[index].read_retry = Some((now + read_retry_wait(tries), tries + 1));
        }
        false
    }

    /// 会話が必要なエージェントか（開いている・作業台が見ている・作業中・確認待ち・スマホが開いている）。不要な間が
    /// `RELEASE_CONVERSATION_AFTER` 続いたら、メモリから外す。
    pub(crate) fn needs_conversation(&self, index: usize, open: &OpenConversations) -> bool {
        let agent = &self.agents[index];
        open.shows(&agent.key)
            || open.used.contains(&agent.key)
            || agent.busy
            || agent.compacting
            || agent.run_item.is_some()
            || agent.lowered_item.is_some()
            || agent.pending_permission.is_some()
            || agent.pending_question.is_some()
            || agent.pending_elicitation.is_some()
            || agent.browser_ask.is_some()
            || agent.waits_for_answer()
            // Remote Control の依頼（Mac の外から来たターン）の間も、出来事が届くので外さない。
            || agent.live.in_foreign_turn()
    }

    /// 画面に出している会話を、公開する会話にします（順番は `shown` のとおり。重なりは除く）。加えた行の時刻も、ここで付けます。
    fn set_shown_talks(&mut self, shown: &[String]) {
        let mut keys: Vec<&String> = Vec::with_capacity(shown.len());
        for key in shown {
            // 無くなったエージェントは除く。
            if !keys.contains(&key) && self.agent_index(key).is_some() {
                keys.push(key);
            }
        }
        if !self.shown_talks.iter().eq(keys.iter().copied()) {
            self.shown_talks = keys.into_iter().cloned().collect();
        }
        for at in 0..self.agents.len() {
            let agent = &self.agents[at];
            // 毎回通るので、付ける物があるときだけ借りる。
            if agent.item_times.len() != agent.items.len() && self.shown_talks.contains(&agent.key)
            {
                self.agents[at].stamp_items();
            }
            let agent = &self.agents[at];
            if agent.workflows_seen != agent.items.rev() && self.shown_talks.contains(&agent.key) {
                self.load_workflows(at);
            }
        }
    }

    /// 前に動かしたワークフローの進み具合を、呼び出しの結果の run_id で DB から読みます（1 つの呼び出しにつき 1 度だけ）。
    /// 会話の行が変わったときだけ呼びます。
    pub(crate) fn load_workflows(&mut self, index: usize) {
        let agent = &mut self.agents[index];
        agent.workflows_seen = agent.items.rev();
        let mut wanted = Vec::new();
        for item in agent.items.iter() {
            let ChatItem::Tools(rows) = item else {
                continue;
            };
            for row in rows {
                if row.name == crate::workflow::RUN_TOOL
                    && row.state != ToolState::Running
                    && !agent.workflows_loaded.contains(&row.id)
                {
                    wanted.push((row.id.clone(), workflow_run_id(&row.output)));
                }
            }
        }
        for (tool_id, run_id) in wanted {
            agent.workflows_loaded.insert(tool_id.clone());
            let run = run_id.and_then(|id| self.workflows.run(&agent.key, &id).ok().flatten());
            let Some(run) = run else {
                continue;
            };
            agent.workflows.insert(
                tool_id,
                Arc::new(WorkflowView {
                    name: run.name,
                    status: run.status,
                    progress: run.progress,
                }),
            );
        }
    }

    /// エージェントの会話を開いたので、次の `Core::step` を待たずに公開する会話に加えます。
    pub(super) fn show_talk(&mut self, index: usize) {
        let key = &self.agents[index].key;
        if !self.shown_talks.contains(key) {
            self.shown_talks.push(key.clone());
        }
        if self.agents[index].workflows_seen != self.agents[index].items.rev() {
            self.load_workflows(index);
        }
    }

    /// しばらく使わなかった会話をメモリから外します（先に保存し、保存できなければ外さない）。DB を持たないとき
    /// （読み戻せないとき）は外しません。次に外す会話があれば、それまでの時間を返します（画面が描き直しを頼む）。
    pub(crate) fn release_conversations(
        &mut self,
        now: f64,
        open: &OpenConversations,
    ) -> Option<Duration> {
        self.set_shown_talks(&open.shown);
        self.db.as_ref()?;
        // いちばん早く外す会話までの秒数。
        let mut next: Option<f64> = None;
        for index in 0..self.agents.len() {
            if self.agents[index].held == store::Held::Header {
                // 開いている会話は、選んだ道（`select_agent` など）で読むが、起動直後の画面のように道を通らずに
                // 出た物もここで読む。
                let shown = open.shows(&self.agents[index].key);
                // 読めなかった会話は、毎フレーム読み直さない（開き直すと読み直す）。
                if shown && !self.failed_reads.contains_key(&self.agents[index].key) {
                    self.read_conversation(index);
                }
                continue;
            }
            if self.needs_conversation(index, open) {
                self.conversations_needed.insert(self.agents[index].id, now);
                continue;
            }
            let id = self.agents[index].id;
            let at = *self.conversations_needed.entry(id).or_insert(now);
            if now - at >= RELEASE_CONVERSATION_AFTER {
                if self.store_agent(index) {
                    self.agents[index].release_conversation();
                    self.conversations_needed.remove(&id);
                } else {
                    // 保存できなければ外さず、また決めた時間を待ってから試す。
                    self.conversations_needed.insert(id, now);
                    next = Some(next.map_or(RELEASE_CONVERSATION_AFTER, |next: f64| {
                        next.min(RELEASE_CONVERSATION_AFTER)
                    }));
                }
            } else {
                // 外す時刻にフレームが来るよう頼む（ほかに何も起きなくても、時刻どおりに外す）。
                let left = at + RELEASE_CONVERSATION_AFTER - now;
                next = Some(next.map_or(left, |next: f64| next.min(left)));
            }
        }
        // 外す時刻は画面の時刻（`input.time`。壁の時計ではなく、スリープの間は進まない）で数えるので、時計の見直し
        // （`wall_clock_wait`）を通しても早くはならない。外すまでの待ちを 1 回だけ頼む（保存に失敗したときも、次は
        // また決めた時間を待つ。毎分は起きない）。
        next.map(|left| Duration::from_secs_f64(left.max(0.0)))
    }

    /// エージェントの手が空いた（ターンが終わった）・続きの予約を送った・worktree の用意ができた。そのエージェントに
    /// 「送る」のまま残した予約（種類を問わない: 人・エージェントの予約、利用枠やアップデートからの再開、裏の知らせ）が
    /// あれば、すぐ描き直しを頼み、同じ秒でも見回り直させます（`schedule_checked` を戻す）。予約は時刻で見回る
    /// （`next_schedule_at`）だけで毎秒は見回らないので、残した物はこの出来事で拾います。
    pub(crate) fn rewake_held_news(&mut self, index: usize) {
        let key = &self.agents[index].key;
        let held = self
            .scheduled
            .sending()
            .iter()
            .any(|message| &message.agent == key);
        if held {
            self.schedule_checked = 0;
            crate::wake::wake();
        }
    }

    /// いまの作業のきっかけの投稿を保存します（途中で閉じても、続きのカードを同じスレッドに出せるように）。
    pub(crate) fn save_origin(&mut self, index: usize) {
        let agent = &self.agents[index];
        self.works.set_origin(agent.work_origin());
        // 前回止まった作業を続けるか聞いている間は、もう一度開き直しても続けられるよう、その作業の記録を残す。
        if agent.resume_offer {
            return;
        }
        self.scheduled.set_origin(
            crate::scheduled::OriginOf::Agent,
            &agent.key,
            Some(&agent.work_origin()),
        );
    }

    /// エージェント（`index`）のコンテキストの量と大きさ。
    pub(crate) fn context_usage_of(&self, index: usize) -> (usize, usize) {
        let agent = &self.agents[index];
        let tokens = agent
            .context_tokens
            .unwrap_or_else(|| compact::estimate_history(&agent.history));
        (tokens, self.compact_config(index).window)
    }

    /// エージェント `index` に追加フォルダ `path` を足します（手で選んだとき・「フォルダの外」の一覧から足すとき）。
    /// 足したら、その中に入った「フォルダの外」の行を一覧から外します（tanacode と同じく、追加フォルダの側に移る）。
    /// 足せなければ、わけを返します。
    pub(crate) fn add_folder_path(
        &mut self,
        index: usize,
        workspace: &std::path::Path,
        path: &std::path::Path,
    ) -> Result<(), String> {
        let folder = crate::tools::check_added_folder(workspace, path)?;
        if !self.agents[index].added_folders.contains(&folder) {
            self.change_agent(index, |agent| agent.added_folders.push(folder))
                .map_err(|_| self.l.t("agent_save_failed"))?;
        }
        let agent = &mut self.agents[index];
        let folders = agent.other_folders();
        if crate::outside_reads::drop_added(&mut agent.outside_files, &folders) {
            self.save_outside_files(index);
        }
        Ok(())
    }
}

/// 閉じてから（別の画面に移ってから）この秒数の間に使わなかった会話は、メモリから外す（DB には残っていて、
/// 開き直したら読む）。作業中・確認待ち・開いている会話は外さない（`Core::needs_conversation`）。
pub(crate) const RELEASE_CONVERSATION_AFTER: f64 = 5.0 * 60.0;

/// 届いた出来事を当てるのに会話を読めなかったとき、最初に読み直すまでの秒数。読めないたびに倍にする（諦めない）。
pub(crate) const READ_RETRY_FIRST: f64 = 1.0;

/// 読み直すまでの秒数の上限。
pub(crate) const READ_RETRY_MAX: f64 = 60.0;

/// `tries` 回読めなかったあと、次に読み直すまでの秒数。
pub(crate) fn read_retry_wait(tries: u32) -> f64 {
    (READ_RETRY_FIRST * 2f64.powi(tries.min(16) as i32)).min(READ_RETRY_MAX)
}

/// `run_workflow` の結果（JSON）の run_id。
fn workflow_run_id(output: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(output)
        .ok()?
        .get("run_id")?
        .as_str()
        .map(str::to_owned)
}
