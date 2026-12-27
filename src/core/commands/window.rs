//! ウィンドウ全体の操作。

use crate::core::{Core, NoticeTarget};

#[derive(Debug)]
pub(crate) enum WindowCommand {
    /// OS の通知を出す。押されたら `target` へ移る。
    Notify {
        subtitle: String,
        body: String,
        target: NoticeTarget,
    },
    /// 場所（チャンネルの ID と、スレッドの根）の知らせをすべて消す。
    DropNotices {
        channel: String,
        root: Option<String>,
    },
}

impl Core {
    pub(super) fn run_window(&mut self, command: WindowCommand) {
        match command {
            WindowCommand::Notify {
                subtitle,
                body,
                target,
            } => self.os_notify(subtitle, body, target),
            WindowCommand::DropNotices { channel, root } => {
                self.notices
                    .retain(|notice| notice.channel != channel || notice.root != root);
            }
        }
    }
}
