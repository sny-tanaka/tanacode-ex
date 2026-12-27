//! 入力欄から送る側の操作。

use crate::{
    channel::PostQuote,
    core::{Attachment, Core, Failure, ScheduleChange, Shown},
    judge::TextPart,
};
use std::{collections::HashSet, path::PathBuf};

#[derive(Debug)]
pub(crate) enum InputCommand {
    /// 予約したメッセージを、時刻を待たずに送る。
    SendScheduled { id: String },
    /// 下書きを保存する（前の物は、すべて置き換える）。
    SaveDrafts {
        drafts: Vec<crate::db::StoredDraft>,
        /// 入力欄に戻した画像の、保存先に残っている写しの名前。
        returned: Vec<String>,
        /// 下書きの画像を、すべてファイルに書けた。
        written: bool,
    },
    /// 最初の案内で選んだ作業フォルダを、既定にする。
    SetFirstFolder(PathBuf),
}

/// 画面だけができることの依頼。`src/screen_effects/input.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputEffect {
    /// エージェントの MCP の接続が終わった。`wait` の番号で待っていた入力欄の文があれば、送り直す。
    McpConnected { agent: String, wait: Option<u64> },
    /// 予約が変わったので、予約から作った文を捨てる。
    ScheduleChanged(ScheduleChange),
    /// 取り消した物か断った物を、入力欄に戻す。画面は、受け取ったその場で下書きに保存する。
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "使うのは、送信と取り消しを操作に置き換える C2 と B"
        )
    )]
    Return(Box<ReturnedInput>),
}

/// 入力欄に戻す物。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReturnedInput {
    pub place: InputPlace,
    pub at: Returned,
    pub text: String,
    /// `text` のうち、人が打っていない部分（分けられない文なら `None`）。
    pub inserted: Option<Vec<TextPart>>,
    /// 貼り付けのチップの中身。
    pub pastes: Vec<String>,
    pub files: ReturnedFiles,
    /// 欄に別の引用があれば、欄の物を残す。
    pub quote: Option<PostQuote>,
}

/// 入力欄の場所。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "使うのは、送信と取り消しを操作に置き換える C2 と B"
    )
)]
pub(crate) enum InputPlace {
    /// 1 対 1 の会話（エージェントの ID）。下書きは保存しない。
    Agent(String),
    /// チャンネルの直下（チャンネルの ID）。
    Channel(String),
    /// スレッド（属するチャンネルの ID と、根の投稿の ID）。
    Thread { channel: String, root: String },
}

/// 欄に書きかけがあるときに、戻す位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "使うのは、送信と取り消しを操作に置き換える C2 と B"
    )
)]
pub(crate) enum Returned {
    /// 断った物。待つ間に書いた文より先に送ろうとした物なので、前に戻す。
    Front,
    /// 取り消した物。
    Back,
}

/// 戻す添付。
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "使うのは、送信と取り消しを操作に置き換える C2 と B"
    )
)]
pub(crate) enum ReturnedFiles {
    /// 保存先にある物の名前と、そのうち画像の元の名前（分からなければ空）。画面が開き直す。
    Stored {
        names: Vec<String>,
        image_names: Vec<String>,
    },
    /// まだ保存先に置いていない、欄にあった物。
    Held(Vec<Attachment>),
}

impl Core {
    pub(super) fn run_input(
        &mut self,
        command: InputCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            InputCommand::SendScheduled { id } => self.send_scheduled(&id),
            InputCommand::SaveDrafts {
                drafts,
                returned,
                written,
            } => self.save_drafts(&drafts, returned, written)?,
            InputCommand::SetFirstFolder(path) => {
                // 選んでいる間に最初のチャンネルができたら、そのフォルダを変えない。
                if self.channels.is_empty() {
                    self.settings.workspace = Some(path);
                    self.save_settings()?;
                }
            }
        }
        Ok(())
    }

    /// 下書きを保存し、どの下書きも指さなくなった画像を消します。戻した画像の写しは、画像も下書きに書けたときだけ消し、
    /// 書けなければ、書けるまで覚えておきます。
    fn save_drafts(
        &mut self,
        drafts: &[crate::db::StoredDraft],
        returned: Vec<String>,
        written: bool,
    ) -> Result<(), Failure> {
        self.returned_images.extend(returned);
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_drafts(drafts)
        {
            return Err(self.save_failed(error));
        }
        let now: HashSet<String> = drafts.iter().flat_map(|d| d.images.clone()).collect();
        let before = std::mem::replace(&mut self.draft_images, now);
        let mut unused: Vec<String> = before.difference(&self.draft_images).cloned().collect();
        if written {
            unused.append(&mut self.returned_images);
        }
        if let Some(dir) = &self.post_images_dir {
            crate::post_image::remove(dir, &unused);
        }
        Ok(())
    }

    /// 予約したメッセージを、次の見回りで送ります。
    pub(in crate::core) fn send_scheduled(&mut self, id: &str) {
        self.scheduled.send_now(id);
        self.schedule_checked = 0;
    }
}
