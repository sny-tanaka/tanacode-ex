//! 終了とアップデートの操作。

use crate::{
    core::{Core, Shown, Unsaved},
    update_wait::AfterWait,
};

#[derive(Debug)]
pub(crate) enum QuitCommand {
    /// 確認で「保存せずに終了」を選んだ。渡した内容は、保存しないまま閉じてよい。
    DiscardUnsaved(Unsaved),
    /// 確認で「停止して終了」を選んだ。
    StopBusy,
    /// 終了をやめた。
    Abandon,
    /// 作業中の確認を出している間に、作業がすべて終わった。
    BusyEnded,
    /// 作業中のエージェントを区切りで止め、そろったら `after` を行う。`now` は画面の時刻（秒）。
    BeginWait {
        now: f64,
        after: AfterWait,
    },
    CancelWait,
    /// 待つのをやめ、更新せずに止めて閉じる。
    QuitWithoutUpdate,
    /// 作業中のエージェントをすぐに止める。
    StopNow,
    /// 閉じる直前の保存。続けて画面が下書きを保存し、`Finish` を頼む。
    Prepare,
    /// 保存がすべて済んだので、言語サーバーを止め、入れ替えか起動し直しの準備をする。
    Finish,
    /// ウィンドウが閉じたので、動いている物をすべて止める。
    Shutdown,
}

impl Core {
    pub(super) fn run_quit(&mut self, command: QuitCommand, shown: &mut Shown) {
        match command {
            QuitCommand::DiscardUnsaved(unsaved) => self.discard_unsaved(unsaved),
            QuitCommand::StopBusy => self.quit.busy_ok = true,
            QuitCommand::Abandon => self.abandon_quit(),
            QuitCommand::BusyEnded => self.busy_ended(),
            QuitCommand::BeginWait { now, after } => self.begin_update_wait(now, after),
            QuitCommand::CancelWait => self.cancel_update_wait(),
            QuitCommand::QuitWithoutUpdate => self.quit_without_update(),
            QuitCommand::StopNow => self.stop_now_for_update(),
            QuitCommand::Prepare => self.prepare_quit(shown),
            QuitCommand::Finish => self.finish_quit(),
            QuitCommand::Shutdown => self.shutdown(),
        }
    }
}
