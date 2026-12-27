//! 描かずに進める処理の順番。
//!
//! スマホへの応答がまだ画面側にあり、閉じる要求は画面が未保存の内容を添えて渡すので、3 つに分けて、画面側が間に挟みます。
//!
//! 1. `Core::receive`: 届いた物の反映（引き取り待ちの依頼 → 回答の配達 → 受け箱 → 出来事）
//! 2. スマホへの応答（画面側）
//! 3. `Core::settle`: 会話の解放、フォーカス、既読
//! 4. 閉じる要求（`Core::request_quit`）。終了してよいと決めたら、5 には進まない
//! 5. `Core::tick`: 時刻で進む物
//!
//! 順番には意味があります。変えるときは、設計書（`docs/core-separation.md`）の「守ること」を確かめてください。

use super::{Core, Effect, OpenConversations, Shown, ViewedPlace};
use crate::{ProviderKind, notice::NotificationKind, runtime::UiEvent};

impl Core {
    /// 届いた物を反映します。作業フォルダのファイルが変わったかもしれなければ真を返します。
    pub(crate) fn receive(&mut self, shown: &mut Shown) -> bool {
        // 終了してよいと決めた後は、新しい作業を始めない（`settle` と `tick` も同じ）。
        if self.quit.leaving {
            return false;
        }
        // 受け箱を始める前に、前に用意の途中で止まった worktree を用意中に入れる（半端な node_modules で動き出さない。
        // tanacode と同じ順）。
        self.resume_interrupted_prepares();
        self.drop_closed_elicitations();
        self.sync_status(shown);
        // 手が空いたエージェントに、引き取りを待っているスマホ・claude.ai からの依頼があれば、答えの配達・受け箱より先に
        // 引き取る（CLI はもうそのターンを進めていて、そのツールの呼び出しは引き取るまで待っている）。
        self.adopt_waiting_remote(shown);
        self.deliver_answers(shown);
        self.sync_browser_asks(shown);
        if std::mem::take(&mut self.resume_inbox) {
            self.resume_inboxes(shown);
        }
        self.start_idle_inboxes(shown);
        self.sync_steering();
        self.retry_marks();
        self.finish_worktree_prepares();
        self.finish_worktree_cleanups();
        self.finish_archive_deletes();
        while let Ok(event) = self.rx.try_recv() {
            self.apply_app_event(event, shown);
        }
        let mut files_changed = false;
        for index in 0..self.agents.len() {
            files_changed |= self.apply_agent_events(index, shown, false);
        }
        // 出来事（ログイン・キーのカード、ターンの終わり）を受けたあとで、待っていたエージェントを起こす
        // （受け箱から始めた依頼のほうが先。動いていれば、次のターンの終わりに起こす）。
        self.sync_mcp_waits(shown);
        self.receive_translations();
        // 取り込んだエージェントは画面が開くので、見ている場所を使う処理の後に行う。
        self.finish_imports();
        // 作業フォルダが変わったら、読めなかったプラグインと言語サーバーを確かめ直す。
        self.ensure_plugin_check();
        self.poll_plugin_jobs();
        files_changed
    }

    /// 使っていない会話を外し、フォーカスと既読を反映します。`place` は、フォーカスに関わらず画面に出している場所です。
    pub(crate) fn settle(
        &mut self,
        now: f64,
        focused: bool,
        place: Option<ViewedPlace>,
        open: &OpenConversations,
    ) {
        if self.quit.leaving {
            return;
        }
        if let Some(wait) = self.release_conversations(now, open) {
            self.wake_after(wait);
        }
        let viewed = place.filter(|_| focused);
        self.focus_changed(focused, viewed.as_ref());
        self.sync_read_marks(viewed.as_ref());
    }

    /// 時刻で進む処理です。`secs` は今の UNIX 秒。
    pub(crate) fn tick(&mut self, shown: &Shown, secs: u64) {
        if self.quit.leaving {
            return;
        }
        self.close_after_cleanup(shown.now);
        self.recheck_claude_version(shown.now);
        self.prune_archives_when_due(shown.now);
        // 最初のチャンネルを作るまでは、エージェントも予約も無い。
        if self.channels.is_empty() {
            return;
        }
        self.schedule_tick_at(shown, secs);
        self.close_idle_lives(secs);
        if self.update_wait.is_some() {
            self.update_wait_tick(shown.now);
        }
    }

    /// どのエージェントの物でもない出来事を反映します。
    fn apply_app_event(&mut self, event: UiEvent, shown: &Shown) {
        match event {
            UiEvent::Models(id, models) => {
                self.models_pending.remove(&id);
                // 既定の接続の一覧が届き、既定のモデルが無ければ、その先頭にする。
                if self
                    .default_connection()
                    .is_some_and(|profile| profile.id == id)
                    && !models.contains(&self.model)
                {
                    self.model = models.first().cloned().unwrap_or_default();
                    let _ = self.persist(shown);
                }
                self.models_known.insert(id.clone(), models.clone());
                self.models_by_connection.insert(id, Ok(models));
            }
            UiEvent::ModelsFailed(id, message) => {
                self.models_pending.remove(&id);
                self.models_by_connection.insert(id, Err(message));
            }
            UiEvent::ModelsAsleep(id) => {
                self.models_pending.remove(&id);
                // 止まっている間は、前に読めた一覧をそのまま使う。
                let models = self.models_known.get(&id).cloned();
                if models.is_none() {
                    self.servers_asleep.insert(id.clone());
                }
                let models = models.ok_or_else(|| self.l.t("server_asleep"));
                self.models_by_connection.insert(id, models);
            }
            UiEvent::CliStatus(id, status) => {
                if self
                    .connection_profile(&id)
                    .is_some_and(|profile| profile.kind == ProviderKind::Claude)
                {
                    self.claude_version.learn(&status);
                }
                self.cli_status.insert(id, status);
            }
            UiEvent::ClaudeVersion(ticket, version) => {
                self.claude_version.finish(ticket, version);
            }
            UiEvent::OpenUrl(url) => self.effects.push(Effect::OpenUrl(url)),
            _ => {}
        }
    }

    /// ウィンドウのフォーカスが変わったことを反映します。戻ったときに開いている場所の、投稿の知らせは役目が終わる。
    pub(crate) fn focus_changed(&mut self, focused: bool, viewed: Option<&ViewedPlace>) {
        let back = focused && !self.viewing.focused;
        self.viewing.focused = focused;
        if !back {
            return;
        }
        let mut notices = std::mem::take(&mut self.notices);
        notices.retain(|notice| {
            use NotificationKind as Kind;
            let about_post = match notice.kind {
                Kind::Mention | Kind::Await => true,
                Kind::ScheduleMissed | Kind::Reminder => false,
            };
            let place = self.channels.iter().position(|c| c.id == notice.channel);
            !(about_post
                && place.is_some_and(|at| self.viewing_place(at, notice.root.as_deref(), viewed)))
        });
        self.notices = notices;
    }
}
