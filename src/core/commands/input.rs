//! 入力欄から送る側の操作。

use crate::core::{Core, Failure, ScheduleChange, Shown};

#[derive(Debug)]
pub(crate) enum InputCommand {
    /// 予約したメッセージを、時刻を待たずに送る。
    SendScheduled { id: String },
}

/// 画面だけができることの依頼。`src/screen_effects/input.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputEffect {
    /// エージェントの MCP の接続が終わった。`wait` の番号で待っていた入力欄の文があれば、送り直す。
    McpConnected { agent: String, wait: Option<u64> },
    /// 予約が変わったので、予約から作った文を捨てる。
    ScheduleChanged(ScheduleChange),
}

impl Core {
    pub(super) fn run_input(
        &mut self,
        command: InputCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            InputCommand::SendScheduled { id } => self.send_scheduled(&id),
        }
        Ok(())
    }

    /// 予約したメッセージを、次の見回りで送ります。
    pub(in crate::core) fn send_scheduled(&mut self, id: &str) {
        self.scheduled.send_now(id);
        self.schedule_checked = 0;
    }
}
