//! チャンネルとスレッドからの操作。

use crate::core::{Core, Failure, Shown};

#[derive(Debug)]
pub(crate) enum ChannelsCommand {
    /// 予約した投稿を、時刻を待たずに投稿する。
    SendScheduledPost { id: String },
}

impl Core {
    pub(super) fn run_channels(
        &mut self,
        command: ChannelsCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            ChannelsCommand::SendScheduledPost { id } => self.send_scheduled_post(&id),
        }
        Ok(())
    }

    /// 予約した投稿を、次の見回りで投稿します。
    pub(in crate::core) fn send_scheduled_post(&mut self, id: &str) {
        self.scheduled.send_post_now(id);
        self.schedule_checked = 0;
    }
}
