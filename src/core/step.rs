//! 描かずに進める処理の順番。
//!
//! [`Core::step`] が、次の順に 1 回ずつ進めます。1 の前に、投稿の範囲を広げる・縮める仕事の答えを反映します
//! （[`Core::sync_ranges`]。未読の線を、既読が進む前の状態で決めるため）。
//!
//! 1. 届いた物の反映（引き取り待ちの依頼 → 回答の配達 → 受け箱 → 出来事）
//! 2. スマホからの操作（届いた順に 1 件ずつ）、回答の配達、スマホへの公開
//! 3. 会話の解放、フォーカス、既読
//! 4. MCP の接続を待っていた文の送り直し、閉じる要求。終了してよいと決めたら、5 には進まない
//! 5. 時刻で進む物
//!
//! 画面に頼むこと（[`Effect`]）は、すべて終わってから画面がまとめて行います。途中で表示が移ったときは、コアが `Shown` を
//! 移し、続く処理はその場所で判定します。
//!
//! 順番には意味があります。変えるときは、設計書（`docs/core-separation.md`）の「守ること」を確かめてください。

use super::{
    Core, Effect, OpenConversations, Screen, Shown, ViewedPlace, quit::QuitAnswer, thread::LastSave,
};
use crate::{ProviderKind, notice::NotificationKind, runtime::UiEvent};

/// [`Core::step`] の結果。
pub(crate) struct Stepped {
    /// 作業フォルダのファイルが変わったかもしれない。
    pub files_changed: bool,
    /// 閉じる要求への答え（要求が無ければ `None`）。
    pub quit: Option<QuitAnswer>,
}

impl Core {
    /// 描かずに進める処理を、決まった順に 1 回進めます。`secs` は今の UNIX 秒。
    pub(crate) fn step(&mut self, screen: Screen, secs: u64) -> Stepped {
        let Screen {
            mut shown,
            focused,
            bottom,
            open,
            ranges,
            close,
        } = screen;
        self.sync_ranges(&ranges, &bottom, &shown);
        self.viewing.bottom = bottom;
        // 見えなくなったことは、届いた物を通知や既読に反映する前に伝える。戻ったことは `focus_changed` で伝える。
        self.viewing.focused &= focused;
        shown.focus(self.viewing.focused);
        let files_changed = self.take_in(&mut shown);
        self.settle(&mut shown, focused, &open);
        // 送り直した文で始まる作業を見落とさないよう、閉じるかと更新の待ちが終わったかを決める前に行う。
        self.resend_connected(&shown);
        let quit = close.map(|unsaved| self.request_quit(shown.now, &unsaved));
        self.tick(&shown, secs);
        let now = shown.now;
        // エージェントが作業の途中で加えた予約も、変わった回に画面へ出す。
        self.refresh_schedule_cache();
        // 人へのメンションが届いた。ほかのアプリを使っていれば、Dock のアイコンで知らせる。
        if std::mem::take(&mut self.attention) && !self.viewing.focused {
            self.effects.push(Effect::Attention);
        }
        // 読めなかった会話は、読み直してよくなる時刻にもう一度進める。終了が決まった後は読み直さないので、頼むと
        // 時刻を過ぎたまま休まず回り続ける。
        if !self.quit.leaving
            && let Some(wait) = self.read_retry_in(now)
        {
            self.wake_after(wait);
        }
        self.awake = self.remote_app.watched() || self.update_waits_for_any();
        Stepped {
            files_changed,
            quit,
        }
    }

    /// `step` の後、終了してよければ、保存から入れ替えの準備までを続けて行います。`last_save` は、コアの保存に続けて行う、
    /// 画面から頼まれた保存です。
    pub(crate) fn step_and_close(
        &mut self,
        screen: Screen,
        last_save: Option<LastSave>,
        secs: u64,
    ) -> Stepped {
        let mut shown = screen.shown.clone();
        let stepped = self.step(screen, secs);
        if stepped.quit == Some(QuitAnswer::Ready) {
            self.close_down(&mut shown, last_save);
        }
        stepped
    }

    /// 届いた物とスマホからの操作を反映し、スマホへ公開します。作業フォルダのファイルが変わったかもしれなければ真を返します。
    pub(crate) fn take_in(&mut self, shown: &mut Shown) -> bool {
        let files_changed = self.receive(shown);
        if files_changed {
            self.post_files.lock().refresh();
        }
        if !self.quit.leaving {
            self.serve_phone(shown);
        }
        files_changed
    }

    /// 届いた物を反映します。作業フォルダのファイルが変わったかもしれなければ真を返します。
    pub(super) fn receive(&mut self, shown: &mut Shown) -> bool {
        // 終了してよいと決めた後は、新しい作業を始めない（続く処理も同じ）。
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
        self.step_late_cards(shown);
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
        // マスターのターンが終わっていれば、待っていたカードをすぐ聞く。
        self.step_late_cards(shown);
        // 出来事（ログイン・キーのカード、ターンの終わり）を受けたあとで、待っていたエージェントを起こす
        // （受け箱から始めた依頼のほうが先。動いていれば、次のターンの終わりに起こす）。
        self.sync_mcp_waits(shown);
        self.receive_translations();
        // 取り込んだエージェントを画面に出すので、見ている場所を使う処理の後に行う。
        self.finish_imports(shown);
        // 作業フォルダが変わったら、読めなかったプラグインと言語サーバーを確かめ直す。
        self.ensure_plugin_check();
        self.poll_plugin_jobs();
        files_changed
    }

    /// 画面が使っている会話に、スマホが開いている会話を加えます。
    pub(crate) fn with_phone(&self, open: &OpenConversations) -> OpenConversations {
        let mut open = open.clone();
        open.used.extend(self.remote_app.opened_agents());
        open
    }

    /// 使っていない会話を外し、フォーカスと既読を反映します。
    pub(super) fn settle(&mut self, shown: &mut Shown, focused: bool, open: &OpenConversations) {
        if self.quit.leaving {
            return;
        }
        // 途中で表示が移っていれば、移った先の会話も外さない。
        let mut open = self.with_phone(open);
        open.shown.extend(shown.conversation.clone());
        if let Some(wait) = self.release_conversations(shown.now, &open) {
            self.wake_after(wait);
        }
        // ほかのアプリで作成・削除したファイルは、ウィンドウに戻ったときに投稿のリンクへ反映する。
        if focused && !self.viewing.focused {
            self.post_files.lock().refresh();
        }
        shown.focus(focused);
        self.focus_changed(focused, shown.place.as_ref());
        self.sync_read_marks(shown.place.as_ref());
    }

    /// 時刻で進む処理です。`secs` は今の UNIX 秒。
    pub(crate) fn tick(&mut self, shown: &Shown, secs: u64) {
        if self.quit.leaving {
            return;
        }
        self.close_after_cleanup(shown.now);
        self.auto_cleanup_tick(shown.now);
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
