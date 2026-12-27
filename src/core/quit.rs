//! 終了とアップデート。閉じてよいかの判定、区切りの待ち合わせ、保存、停止を受け持ちます。
//!
//! 閉じる要求が届くと、画面がエディタの未保存の内容を添えて [`Core::request_quit`] に聞きます。閉じてよければ、次の順に進めます。
//! 1. `Core::prepare_quit`: 取り消し待ちの確定、続きの予約、エージェントとチャンネルの保存
//! 2. 画面が、下書きと見ていた場所を保存する
//! 3. `Core::finish_quit`: 言語サーバーの停止、入れ替えか起動し直しの準備
//! 4. ウィンドウが閉じた後に `Core::shutdown`: CLI とバックグラウンドのコマンドの停止

use super::{Core, Effect, Shown};
use crate::core::InputEffect;
use crate::{mcp, permission::PermissionDetail, store, tools, update_wait::AfterWait};
use std::{collections::BTreeMap, path::PathBuf, sync::mpsc, time::Duration};

/// エディタで保存していないファイルと、その内容のハッシュ。
pub(crate) type Unsaved = BTreeMap<PathBuf, u64>;

/// アプリを閉じるときに、裏で片付けている worktree を待つ上限。
pub(crate) const CLEANUP_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// 閉じるときに、言語サーバーが止まるのを待つ時間（過ぎたら消す。閉じるのを長く止めないよう決めた値）。
pub(crate) const LSP_QUIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// 閉じる要求への答え。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QuitAnswer {
    /// 保存していない変更があるので、保存するかをユーザーに聞く。
    AskUnsaved,
    /// worktree の片付けを待つ。終わるか上限を過ぎたら、コアが閉じるよう頼む。
    WaitCleanup,
    /// 作業中のエージェントの区切りを待つ。そろったら、コアが閉じるよう頼む。
    WaitPause,
    /// 作業中のエージェントがいるので、止めて閉じるかをユーザーに聞く。
    AskBusy,
    /// まだ判定しない。次の回に判定するよう、コアが閉じるよう頼み直す。
    PutOff,
    /// 終了してよい。続けて `prepare_quit` を呼ぶ。
    Ready,
    /// もう終了の処理を済ませた（閉じる要求が重ねて届いた）。
    Leaving,
}

/// 終了の途中の様子。終了をやめたら、`Core::abandon_quit` がすべて最初に戻します。
#[derive(Default)]
pub(crate) struct Quit {
    /// 閉じる要求を受けたとき、別のスレッドの片付けを待っている締め切り（画面の時刻・秒）。終わるか締め切りが来たら閉じる。
    /// 待つ間は「worktree を片付けています」と知らせる（何も出ずに止まって見えないように）。
    pub cleanup_deadline: Option<f64>,
    /// 片付けが上限までに終わらず、待つのをやめて閉じるよう頼んだ（もう一度は待たない）。
    pub cleanup_sent: bool,
    /// 閉じるときの更新で待つ間に「更新せずに止めて閉じる」を選び、閉じに行っている。入れ替えず、続きの予約を外し、
    /// 止めたエージェントに「途中で止まった」の印を付けるのは、閉じる直前（`prepare_quit`）。閉じるのを取りやめたら戻す。
    pub plain: bool,
    /// 確認で「保存せずに終了」を選んだときの、未保存の内容。後で編集した内容には効かない。
    discarded: Unsaved,
    /// 確認で「止めて閉じる」を選んだ。
    pub busy_ok: bool,
    /// ウィンドウを閉じるよう頼み、閉じる要求が届くのを待っている（重ねて頼まない）。
    asked: bool,
    /// 閉じる要求と更新の待ちの判定を、次の回に延ばした（続けては延ばさない）。
    pub(super) put_off: bool,
    /// 終了してよいと決めた。ここからは、新しい作業も片付けも始めない。
    pub leaving: bool,
    /// 入れ替えか起動し直しの準備を済ませた（1 度だけ行う）。
    finished: bool,
}

impl Core {
    /// 閉じる要求に答えます（⌘Q・閉じるボタン・メニュー）。`unsaved` は、エディタで保存していない内容です。
    pub(crate) fn request_quit(&mut self, now: f64, unsaved: &Unsaved) -> QuitAnswer {
        self.quit.asked = false;
        if self.quit.leaving {
            return QuitAnswer::Leaving;
        }
        let accepted = |(path, text)| self.quit.discarded.get(path) == Some(text);
        if !unsaved.iter().all(accepted) {
            return QuitAnswer::AskUnsaved;
        }
        if self.background_cleaning() && !self.quit.cleanup_sent {
            // worktree を片付けている間は、閉じるのを止めて待つ。上限は最初の要求から数え、重ねて届いても延ばさない。
            let limit = now + CLEANUP_EXIT_WAIT.as_secs_f64();
            if now < *self.quit.cleanup_deadline.get_or_insert(limit) {
                // 前の知らせが消えていても待っていることが分かるよう、届くたびに出す（同じ知らせは画面が 1 つにまとめる）。
                self.inform(self.l.t("worktree_cleaning_quit"));
                return QuitAnswer::WaitCleanup;
            }
        }
        if self.any_busy() && !self.quit.busy_ok {
            // 閉じるときに更新するなら、「再起動して更新」と同じく区切りで止めて続きの予約を入れ、入れ替えて閉じる。
            if self.update_wait.is_none() && self.updates_on_quit() {
                self.begin_update_wait(now, AfterWait::Quit);
                return QuitAnswer::WaitPause;
            }
            // 作業中のエージェントは、閉じると止まる（CLI はアプリの子なので、閉じたあとは続けられない）。
            return QuitAnswer::AskBusy;
        }
        self.quit.leaving = true;
        QuitAnswer::Ready
    }

    /// 閉じる要求と更新の待ちの判定を、次の回に延ばすかを決めます。MCP の接続を待っていた入力欄の文は、この回の後に画面が
    /// 送り直すので、先に判定すると、始まる作業を見落とします。続けては延ばさないので、終了も更新も必ず進みます。
    pub(super) fn put_off_judging(&mut self) {
        let resends = (self.effects.iter()).any(|effect| {
            matches!(
                effect,
                Effect::Input(InputEffect::McpConnected { wait: Some(_), .. })
            )
        });
        self.quit.put_off = resends && !self.quit.put_off;
    }

    /// 閉じる要求に答えます。判定を延ばす回なら、次の回に閉じるよう頼み直します。
    pub(super) fn answer_close(&mut self, now: f64, unsaved: &Unsaved) -> QuitAnswer {
        if !self.quit.put_off {
            return self.request_quit(now, unsaved);
        }
        self.quit.asked = false;
        self.ask_close();
        QuitAnswer::PutOff
    }

    /// 確認で「保存せずに終了」を選んだ。`unsaved` の内容は、保存しないまま閉じてよいことにします。
    pub(crate) fn discard_unsaved(&mut self, unsaved: Unsaved) {
        self.quit.discarded = unsaved;
    }

    /// 終了をやめた（確認で取りやめた、閉じないまま確認が消えた、更新をやめた）。次に閉じるときは最初から確かめます。
    /// 「更新せずに止めて閉じる」を取りやめても、更新の待ち合わせは続きます。
    /// 区切りで止めたエージェントには、このアプリですぐ続きの予約を送り、止めていた受け箱を動かします。
    pub(crate) fn abandon_quit(&mut self) {
        // 終了してよいと決めた後は、もうやめられない。
        if self.quit.leaving {
            return;
        }
        self.quit = Quit::default();
        self.update_relaunch = false;
        // このアプリで続けるので、1 回だけの許可はメモリに残したまま（持ち越すと、同じ許可が 2 つになって 2 回通る）。
        self.schedule_update_resumes(false);
        self.resume_inbox = true;
    }

    /// ウィンドウを閉じるよう画面に頼みます。閉じる要求が届くまで、重ねて頼みません。
    pub(super) fn ask_close(&mut self) {
        if !self.quit.leaving && !std::mem::replace(&mut self.quit.asked, true) {
            self.effects.push(Effect::CloseWindow);
        }
    }

    /// アプリを閉じる直前の片付け（閉じる要求が通ったとき）。区切りを待つ間に閉じたなら、もう止まったエージェントも
    /// 続けるものに入れ、起動し直したら続ける予約を入れてから保存します。
    pub(crate) fn prepare_quit(&mut self, shown: &mut Shown) {
        self.commit_removed_stamps();
        if self.quit.plain {
            self.settle_quit_plain();
        }
        if let Some(wait) = self.update_wait.take() {
            self.update_resumes.extend(wait.into_stopped());
        }
        // 閉じる直前なので、このアプリでは送らない。1 回だけの許可は、閉じると消えるので予約に持ち越す。
        self.schedule_update_resumes(true);
        self.save_work(shown);
    }

    /// エージェントの会話とチャンネルをすべて保存します。
    pub(crate) fn save_work(&mut self, shown: &mut Shown) {
        // 閉じる・アップデートの前に、まだ当てていない出来事を 1 度読み直して当てる（それでも読めなければ残せない。
        // 読めない DB には書けないため）。
        for index in 0..self.agents.len() {
            if !self.agents[index].unapplied.is_empty() {
                self.apply_agent_events(index, shown, true);
            }
        }
        for index in 0..self.agents.len() {
            self.save_agent(index);
        }
        for index in 0..self.channels.len() {
            self.save_channel(index);
        }
    }

    /// 保存の後に、言語サーバーを止め、用意できた新しいバージョンへの入れ替えか、起動し直しの準備をします（どちらも、この
    /// アプリが終わってから始まる）。何度呼ばれても、準備は 1 度だけです。
    pub(crate) fn finish_quit(&mut self) {
        if std::mem::replace(&mut self.quit.finished, true) {
            return;
        }
        self.stop_language_servers();
        let upgrading = !self.quit.plain
            && (self.update_relaunch || self.settings.update_on_quit)
            && self
                .updater
                .as_ref()
                .is_some_and(|updater| (self.upgrader)(updater, self.update_relaunch));
        // 入れ替えるバージョンが無いまま起動し直すとき（`restart_app`）は、終わってから同じアプリを開き直すだけ。
        if self.update_relaunch && !upgrading {
            (self.relauncher)();
        }
    }

    /// ウィンドウが閉じた後に、動いている物をすべて止めます。
    pub(crate) fn shutdown(&mut self) {
        // 片付けている worktree を、上限つきで待つ（半端に消えたフォルダを残さない）。
        // 閉じる前に画面で待った（`Quit::cleanup_deadline`）ときは、もう待たない（上限を 2 度待たない）。
        if self.quit.cleanup_deadline.is_none() {
            self.wait_worktree_cleanups();
        }
        // 立ち上げたままの CLI を閉じる（アップデートの区切りで閉じるときも、ここを通る）。会話ログを書き終えるよう、
        // 止め終わるのを待ってから（どれも同時に止めるので、待つのは `LIVE_CLOSE_WAIT` ほど）、残りを止める。
        // 手でオンラインにして起こしている途中のエージェントは、次の順で止まる。
        // 1. `close_live` が世代を進める。起こし終えた CLI は、札（`WarmTicket::finish`）が置かずに止める側へ回す。
        // 2. `wait_closing` は、その時点で止めている途中の糸を待つ（起こし終える前なら、まだ糸は無い）。
        // 3. `stop_all_groups` が、見張っているプロセスグループをすべて止める。起こした CLI は起動したときに見張りに
        //    入る（`ProcessGroupGuard::new`）ので、起こし終えていてもいなくても、ここで SIGTERM・SIGKILL で止まる。
        // 4. 最後に非同期の実行環境が手放され、起こしている途中の仕事（と、その CLI の口）も落ちる。
        for agent in &self.agents {
            crate::provider::close_live(&agent.live, crate::provider::CloseCause::AppExit);
        }
        crate::provider::wait_closing();
        // 裏のコマンドと monitor に、止める前の印を付ける。monitor は止まったことでは起こさず、まとめ待ちの行の知らせは
        // 予約に残す。裏のコマンドには「アプリを閉じたので止めた」の知らせを予約に入れる（開き直したら届く）。
        self.background.close();
        // まとめ待ちの monitor の行を予約の表に書き、出力のファイルを片付ける。
        self.background.shutdown_output();
        // 動いている CLI（と、それが起動したコマンド）・MCP サーバー・裏のコマンドと monitor（孫まで）を、閉じたあとに
        // 残さないよう止める。どれも見張りに入っているので、ここでまとめて 1 回（最大 `TERM_GRACE`）待って止める。
        tools::stop_all_groups();
    }
    /// 閉じるときに更新する設定で、用意できた新しいバージョンがあるか（作業中のエージェントがいれば、閉じる前に区切りを待つ）。
    pub(crate) fn updates_on_quit(&self) -> bool {
        self.settings.update_on_quit
            && self.updater.as_ref().is_some_and(|updater| {
                matches!(updater.status(), crate::app_update::Status::Ready(_))
            })
    }

    /// 待つ間と、待ち終わって閉じるまでの間の、待ち合わせの種類（入力欄の文や印を選ぶ）。
    pub(crate) fn hold_after(&self) -> AfterWait {
        self.update_wait
            .as_ref()
            .map_or(self.wait_after, |wait| wait.after)
    }

    /// 待ち合わせの見回り（毎フレーム）。待つ間に動き出したエージェントにも合図を出し、全員の手が空いたら、
    /// 続けるエージェントを控えて閉じます。上限を過ぎたら 1 度だけウインドウで知らせます。
    pub(crate) fn update_wait_tick(&mut self, now: f64) {
        self.pause_busy_for_update();
        if !self.update_waits_for_any() {
            if let Some(wait) = self.update_wait.take() {
                // 「閉じるときに更新」で閉じたなら、入れ替えて閉じる（起動し直さない。`prepare_quit` が入れ替える）。
                self.update_relaunch = wait.after.relaunches();
                self.update_resumes = wait.into_stopped();
            }
            self.ask_close();
            return;
        }
        let Some(wait) = &mut self.update_wait else {
            return;
        };
        if wait.take_alert(now) {
            self.effects.push(Effect::Attention);
        }
        // 区切りを待つ間も、止まったかを見に来る。
        self.wake_after(Duration::from_millis(500));
    }

    /// 閉じるときの更新で待つ間の「更新せずに止めて閉じる」。前の「止めて閉じる」と同じく、作業中のエージェントを止め、
    /// 更新せずに閉じます。続きの予約は外す（次に開いたときは「途中で止まった」）。
    /// ここでは選んだことだけを控えて閉じに行き、片付けは閉じる直前に行う（保存の確認で取りやめたら、待ち合わせのまま続く）。
    pub(crate) fn quit_without_update(&mut self) {
        if self.update_wait.is_none() {
            return;
        }
        self.quit.plain = true;
        self.quit.busy_ok = true;
        self.ask_close();
    }

    /// 「更新せずに止めて閉じる」の片付け（閉じる直前）。合図を出したエージェントと、待ち終わって閉じるのを待っていた
    /// エージェントの続きの予約を外す。「途中で止まった」の印は、区切りで止まったものと、待ち終えて続ける予定だったものに
    /// だけ付ける（黙って取り残さない）。待つ間に頼みを最後まで終えたものには付けない。
    /// まだ動いているものは、今までどおり動いたまま保存されて「途中で止まった」になる。
    pub(crate) fn settle_quit_plain(&mut self) {
        let mut stopped = std::mem::take(&mut self.update_resumes);
        let mut asked = stopped.clone();
        if let Some(wait) = self.update_wait.take() {
            asked.extend(wait.asked_keys());
            stopped.extend(wait.into_stopped());
        }
        for key in asked {
            self.drop_update_resume(&key);
        }
        for key in stopped {
            if let Some(agent) = self.agents.iter_mut().find(|agent| agent.key == key) {
                agent.stopped_by_quit = true;
            }
        }
    }

    /// 「すぐ止めて入れ替える」。作業中のエージェントを今の止め方で止めます。止めたものも、起動し直したら続けます
    /// （合図を出したエージェントの中止は、止まったに数える。`note_update_end`）。
    pub(crate) fn stop_now_for_update(&mut self) {
        for agent in self.agents.iter().filter(|agent| agent.busy) {
            if let Some(handle) = &agent.cancel {
                handle.cancel();
            }
        }
    }

    /// 言語サーバーを止めます（閉じる直前）。shutdown と exit を送り、[`LSP_QUIT_WAIT`] だけ待って、残った物は消す
    /// （閉じるのを長く止めない）。
    pub(crate) fn stop_language_servers(&self) {
        let manager = self.lsp.clone();
        if !manager.has_servers() {
            return;
        }
        let (done, waiting) = std::sync::mpsc::channel();
        let polite = manager.clone();
        self.rt.spawn(async move {
            polite.shutdown_all().await;
            let _ = done.send(());
        });
        if waiting.recv_timeout(LSP_QUIT_WAIT).is_err() {
            manager.kill_all();
        }
    }

    /// アップデートをやめた。まだ止まっていないエージェントはそのまま続け、もう止まったものには続きの予約をすぐ送ります。
    pub(crate) fn cancel_update_wait(&mut self) {
        let Some(wait) = self.update_wait.take() else {
            return;
        };
        for agent in &self.agents {
            if wait.asked(&agent.key)
                && let Some(handle) = &agent.cancel
            {
                handle.unpause();
            }
        }
        self.update_resumes = wait.into_stopped();
        self.abandon_quit();
    }

    /// 作業中の確認を出している間に作業が終わり、確認が消えた。更新の待ち合わせか、そこから閉じに行っている途中なら、
    /// 終了はそのまま進めます。そうでなければ閉じないまま終わるので、終了をやめたことにします。
    pub(crate) fn busy_ended(&mut self) {
        if self.update_wait.is_none() && !self.quit.asked {
            self.abandon_quit();
        }
    }

    /// 区切りで止めたエージェントに、アップデートのあとに続ける予約を入れます。予約は未来の時刻しか受けないので、
    /// `update_wait::RESUME_AFTER_SECS` 秒あと。閉じる直前に入れれば、起動し直したアプリが送ります。
    /// `carry_grants` が真なら（閉じる直前）、まだ使われていない 1 回だけの許可を予約に持ち越します。
    pub(crate) fn schedule_update_resumes(&mut self, carry_grants: bool) {
        let keys = std::mem::take(&mut self.update_resumes);
        if keys.is_empty() {
            return;
        }
        let now = store::now_secs();
        for key in keys {
            let Some(id) = self.ensure_update_resume(&key) else {
                continue;
            };
            if !carry_grants {
                continue;
            }
            // まだ使われていない 1 回だけの許可（待つ間に確認へ「許可」で答えたもの）を、予約と一緒に保存する。
            // 起動し直すとメモリの許可は消え、同じ確認がもう一度出てしまうため。Engine からは外す（写しを残さない）。
            // 起動し直すと断りの記録も消えるので、あとで断った MCP の起動の許可は、ここで除く。
            let grants = self
                .agents
                .iter()
                .position(|agent| agent.key == key)
                .map(|index| {
                    let channel = self.channel_memo_env(index);
                    let agent = &self.agents[index];
                    let keeps = |detail: &PermissionDetail, at| match (detail, &agent.workspace) {
                        (
                            PermissionDetail::McpServer {
                                fingerprint: Some(fingerprint),
                                ..
                            },
                            Some(folder),
                        ) => {
                            mcp::AnsweredLaunch::of(channel.as_ref(), folder, fingerprint).keeps(at)
                        }
                        _ => true,
                    };
                    agent
                        .permissions
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take_unused_grants(keeps)
                })
                .unwrap_or_default();
            if !grants.is_empty() {
                self.scheduled
                    .set_grants(&id, &crate::update_wait::grants_to_json(&grants, now));
            }
        }
        self.schedule_checked = 0;
    }

    /// アプリを閉じる前に、裏で片付けている worktree を待ちます（上限 `CLEANUP_EXIT_WAIT`）。途中で終わると、半端に消えた
    /// フォルダが残り、エージェントの作業フォルダとブランチも外れないため。片付けた結果は保存する。
    /// 古いアーカイブとして裏で消している最中のチャンネルも待ちます（片付けが終わって消し始めたものも含む）。
    pub(crate) fn wait_worktree_cleanups(&mut self) {
        let deadline = std::time::Instant::now() + CLEANUP_EXIT_WAIT;
        while self.background_cleaning() && std::time::Instant::now() < deadline {
            match self
                .worktree_cleanups
                .1
                .recv_timeout(Duration::from_millis(50))
            {
                Ok((key, result)) => self.worktree_cleanup_done(&key, result),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.finish_archive_deletes();
        }
    }

    /// 閉じる要求で片付けを待っている間に、片付けが終わるか締め切りが来たら、もう一度閉じに行きます。
    pub(crate) fn close_after_cleanup(&mut self, now: f64) {
        let Some(deadline) = self.quit.cleanup_deadline else {
            return;
        };
        if self.quit.cleanup_sent {
            return;
        }
        // 閉じるのを待っている間も、裏で消したチャンネルの結果を受け取る（受け取らないと待ちが終わらない）。
        self.finish_archive_deletes();
        if !self.background_cleaning() {
            // 閉じる要求が届くまでに別の片付けが始まったら、それも待つ。
            self.quit.cleanup_deadline = None;
            self.ask_close();
        } else if now >= deadline {
            self.quit.cleanup_sent = true;
            self.ask_close();
        } else {
            self.wake_after(Duration::from_millis(200));
        }
    }
}
