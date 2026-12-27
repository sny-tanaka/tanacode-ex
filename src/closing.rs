//! 終了の間と、コアが動いていないときの画面。
//!
//! 閉じる要求の答えを待つ間と、終了が決まってから実際に閉じるまでは、入力を受けません。コアが保存した後に編集した内容が
//! 失われないようにするためです。コアが答えないときと panic したときは、画面が下書きを自分で保存し、終了を選べる
//! ようにします。

use super::*;
use crate::core::{CLOSE_WAIT, NotSaved, STOP_WAIT, Stopped};
use std::time::Duration;

/// 画面が下書きを自分で保存するときに、コアの保存が終わるのを待つ上限。
const RESCUE_WAIT: Duration = Duration::from_secs(3);

/// コアを待たずに終了するときに、停止を待つ上限。答えないコアを長くは待たない。
const ABANDONED_WAIT: Duration = Duration::from_secs(2);

/// 終了の途中の、画面の側の様子。
#[derive(Default)]
pub(super) struct Closing {
    /// コアを待たずに閉じると決めた。
    pub(super) abandoned: bool,
    /// コアが止まった後に、下書きを保存した結果。
    pub(super) rescued: Option<Result<(), String>>,
}

impl TanacodeApp {
    /// コアを待てないので、終了だけを選べる画面を出すか。
    fn core_lost(&self) -> bool {
        self.core.crashed() || self.core.close_overdue(CLOSE_WAIT)
    }

    /// 入力を受けない間か。
    fn holds_input(&self) -> bool {
        self.closing.abandoned || !self.core_lost() && (self.core.closing() || self.public.leaving)
    }

    /// 入力を受けない間に届いた入力を捨てます。押していたボタンとキーを離したことだけは伝えます（押したままに
    /// なるのを防ぐ）。離した場所は画面の外とし、ボタンを押したことにしません。
    pub(super) fn hold_events(&mut self, input: &mut egui::RawInput) {
        use egui::Event;
        if !self.holds_input() {
            return;
        }
        input.events.retain_mut(|event| match event {
            Event::PointerButton {
                pos,
                pressed: false,
                ..
            } => {
                *pos = Pos2::new(-1.0e5, -1.0e5);
                true
            }
            Event::Key { pressed: false, .. }
            | Event::PointerMoved(_)
            | Event::PointerGone
            | Event::WindowFocused(_) => true,
            _ => false,
        });
        input.dropped_files.clear();
        self.menu_queue.take();
    }

    /// 閉じる要求が届いたフレームの終わりに呼びます。まだ閉じてよいか分からなければ、閉じるのを取り消します。
    pub(super) fn hold_close(&mut self, ctx: &egui::Context, close_requested: bool) {
        if !self.core.closing() {
            return;
        }
        if close_requested && !self.closing.abandoned {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        // 答えが来ないまま上限を過ぎたことに気づけるようにする。
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    /// コアが panic で止まっていれば、届いていた物を反映し、下書きを保存して真を返します。続きの処理は行いません。
    pub(super) fn settle_crash(&mut self, ctx: &egui::Context, close_requested: bool) -> bool {
        if !self.core.crashed() {
            if !self.core_lost() {
                // 作業を続けられるようになった。次にコアを待てなくなったら、下書きを保存し直す。
                self.closing.rescued = None;
            }
            return false;
        }
        if self.closing.rescued.is_none() {
            // 入力欄に戻す文が届いていることがあるので、先に反映する。
            self.receive();
            self.closing.rescued = Some(self.rescue_drafts());
            crate::single_instance::bring_to_front(ctx);
        }
        // エディタの内容を失わないよう、保存するかを選ぶまでは閉じない。
        if close_requested && !self.closing.abandoned && self.editor.unsaved_count() > 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        true
    }

    /// コアを通さずに、下書きと見ていた場所を保存します。
    fn rescue_drafts(&mut self) -> Result<(), String> {
        let number = self.draft_order.number();
        let (drafts, _, failed) = self.stored_drafts();
        let place = self.last_place();
        let Some(dir) = self.public.data_dir.clone() else {
            return Ok(());
        };
        if let Some(place) = place {
            place.save(&dir);
        }
        let saved = self.draft_order.save(number, RESCUE_WAIT, || {
            Db::open(&db::path_in(&dir)).and_then(|mut db| db.save_drafts(&drafts))
        });
        match saved {
            // もっと新しい内容が保存されている。
            Ok(()) | Err(NotSaved::Older) => failed.map_or(Ok(()), |error| Err(error.to_string())),
            Err(NotSaved::Busy) => Err(self.public.l.t("core_drafts_busy")),
            Err(NotSaved::Failed(error)) => Err(error.to_string()),
        }
    }

    /// コアを待てないときの画面を描きます。ふつうの画面を描いてよければ偽を返します。
    pub(super) fn core_lost_view(&mut self, ui: &mut Ui) -> bool {
        if !self.core_lost() {
            return false;
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::BG_CHROME))
            .show(ui, |_| {});
        if self.closing.abandoned {
            return true;
        }
        let crashed = self.core.crashed();
        let l = self.public.l.clone();
        let (title, mut message) = if crashed {
            (l.t("core_crashed_title"), l.t("core_crashed"))
        } else {
            (l.t("core_late_title"), l.t("core_late"))
        };
        if let Some(Err(error)) = &self.closing.rescued {
            message = format!(
                "{message}\n{}",
                l.t("core_drafts_failed").replace("{error}", error)
            );
        }
        let unsaved = self.editor.unsaved_count();
        if unsaved > 0 {
            message = format!("{message}\n{}", l.tn("quit_unsaved", unsaved));
        }
        let (close, wait) = (l.t("close"), l.t("core_wait"));
        let (quit, save_all, dont_save) = (
            l.t("core_quit"),
            l.t("quit_save_all"),
            l.t("quit_dont_save"),
        );
        // 保存せずに終了、待つ、すべて保存して終了の 3 つは、幅の狭い段には並ばない。
        let size = if unsaved > 0 {
            DialogSize::Medium
        } else {
            DialogSize::Small
        };
        let mut dialog = Dialog::new("core_lost", size, Icon::Warning, &title, &close);
        if crashed {
            // 待っても戻らないので、閉じる道は終了だけにする。
            dialog = dialog.without_close();
        }
        let mut footer = DialogFooter::new();
        if unsaved > 0 {
            footer = footer.leading(DialogButton::new(
                Icon::Trash,
                &dont_save,
                ButtonTone::Quiet,
            ));
        }
        if !crashed {
            footer = footer.secondary(DialogButton::new(Icon::Schedule, &wait, ButtonTone::Normal));
        }
        let footer = footer.confirm(if unsaved > 0 {
            DialogButton::new(Icon::Check, &save_all, ButtonTone::Primary)
        } else {
            DialogButton::new(Icon::Power, &quit, ButtonTone::Primary)
        });
        let response = dialog.show(ui.ctx(), |parts| {
            parts.body(|ui| {
                ui.prose(RichText::new(&message).color(theme::TEXT_PRIMARY));
            });
            parts.footer(footer)
        });
        match response.inner {
            Some(DialogChoice::Confirm) if unsaved > 0 && !self.editor.save_all() => {}
            Some(DialogChoice::Confirm | DialogChoice::Leading(_)) => self.abandon_core(ui.ctx()),
            choice if !crashed && (response.close || choice.is_some()) => {
                self.core.wait_more();
                self.closing.rescued = None;
            }
            _ => {}
        }
        true
    }

    /// コアを待たずに閉じます。
    pub(super) fn abandon_core(&mut self, ctx: &egui::Context) {
        if self.closing.rescued.is_none() {
            let rescued = self.rescue_drafts();
            // 保存できなければ理由を出し、もう一度選んでもらう（次は保存せずに閉じる）。
            let failed = rescued.is_err();
            self.closing.rescued = Some(rescued);
            if failed {
                return;
            }
        }
        self.closing.abandoned = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// ウィンドウが閉じた後に、コアを止めます。
    pub(super) fn stop_core(&mut self) -> Stopped {
        self.core.stop(if self.closing.abandoned {
            ABANDONED_WAIT
        } else {
            STOP_WAIT
        })
    }
}
