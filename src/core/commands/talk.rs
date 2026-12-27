//! 会話と入力欄からの操作。

use crate::core::{Core, Failure, Shown};

#[derive(Debug)]
pub(crate) enum TalkCommand {
    /// 予約したメッセージを、時刻を待たずに送る。
    SendScheduled { id: String },
}

impl Core {
    pub(super) fn run_talk(
        &mut self,
        command: TalkCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            TalkCommand::SendScheduled { id } => self.send_scheduled(&id),
        }
        Ok(())
    }

    /// 予約したメッセージを、次の見回りで送ります。
    pub(in crate::core) fn send_scheduled(&mut self, id: &str) {
        self.scheduled.send_now(id);
        self.schedule_checked = 0;
    }
}
