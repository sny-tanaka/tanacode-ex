//! 一覧と受信箱、エディタ、ターミナル、ブラウザからの操作。

use std::path::PathBuf;

use crate::{
    core::{Core, Failure, Shown},
    store,
};

#[derive(Debug)]
pub(crate) enum ListsCommand {
    /// 「後で見る」の投稿を完了にする（`done` が偽なら、まだの物に戻す）。
    SetSavedDone { post: String, done: bool },
    /// 投稿を「後で見る」から外す。
    RemoveSaved { post: String },
}

/// 画面だけができることの依頼。`src/screen_effects/lists.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListsEffect {
    /// エージェントが内蔵ブラウザの操作を頼んだので、選んでいるエージェントならブラウザのタブを出す。
    BrowserAsked { agent: String },
    /// スマホが作業フォルダ `folder` のファイルを変えたので、エディタとエクスプローラーに反映する。
    FilesChanged {
        folder: Option<PathBuf>,
        change: crate::remote_contents::Change,
    },
}

impl Core {
    pub(super) fn run_lists(
        &mut self,
        command: ListsCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            ListsCommand::SetSavedDone { post, done } => {
                self.set_saved_done(&post, done);
            }
            ListsCommand::RemoveSaved { post } => self.forget_saved_post(&post),
        }
        Ok(())
    }

    /// 「後で見る」の投稿を完了にするか、まだの物に戻します（知らせる時刻は残る）。もう外れていれば何もせず、偽を返します。
    pub(in crate::core) fn set_saved_done(&mut self, post: &str, done: bool) -> bool {
        let Some(channel) = self.saved.get(post).map(|item| item.channel.clone()) else {
            return false;
        };
        let now = store::now_secs();
        if done {
            self.saved.done(post, now);
        } else {
            self.saved.save(post, &channel, now);
        }
        self.save_saved();
        true
    }
}
