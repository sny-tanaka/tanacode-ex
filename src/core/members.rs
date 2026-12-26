//! エージェントとチャンネルの増減（作成、アーカイブ、復元）と、マスターの交代。

use crate::settings::Settings;
use std::{collections::HashSet, path::PathBuf};

/// 作ったエージェントと、知らせておくこと。
pub(crate) struct Invited {
    /// 作ったエージェント（`agents` の位置）。
    pub index: usize,
    /// 作業フォルダが git のリポジトリでなく、チャンネルマスターと同じフォルダを共有している。
    pub shared: bool,
}

/// アーカイブしたチャンネルを戻せなかったわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreRefusal {
    /// 古いアーカイブとして裏で消している最中（終わるまで待つ）。
    Deleting,
    /// もう無いか、もう開いている。
    Unavailable,
}

/// チャンネルマスターを今は交代できない理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MasterSwapBlock {
    /// 前のマスターか新しいマスターが作業中（走っている作業に、前の役目の指示とツールが残る）。
    Busy,
    /// 新しいマスターの worktree を用意している途中（終わるまで指示を待たせている）。
    Preparing,
}

impl MasterSwapBlock {
    /// 押せない理由の文言のキー（ツールチップと注意の知らせ）。
    pub(crate) fn note_key(self) -> &'static str {
        match self {
            Self::Busy => "master_swap_busy",
            Self::Preparing => "master_swap_preparing",
        }
    }

    /// 右クリックのメニューの行の右に出す、短い押せない理由のキー。
    pub(crate) fn menu_note_key(self) -> &'static str {
        match self {
            Self::Busy => "menu_note_busy",
            Self::Preparing => "menu_note_preparing",
        }
    }
}

/// 続けて行った 2 つの保存の結果をまとめます。両方失敗したら、後の失敗を残します。
pub(crate) fn later_failure<E>(first: Result<(), E>, second: Result<(), E>) -> Result<(), E> {
    second.and(first)
}

/// 設定に残した作業フォルダ（まだあるものだけ）。
pub(crate) fn settings_workspace(settings: &Settings) -> Option<PathBuf> {
    settings.workspace.clone().filter(|path| path.is_dir())
}

/// 投稿の、以前のバージョンの答えを待っていた計画のカードを閉じます（`at` は閉じた時刻、`note` は閉じたわけの文）。閉じたカードを
/// 出したエージェントを `notes` に足し、1 枚でも閉じたら真（保存し直す）。
pub(crate) fn close_past_plans(
    posts: &mut crate::channel_counts::Posts,
    at: u64,
    note: &str,
    notes: &mut HashSet<String>,
) -> bool {
    // 閉じたカードがあるときだけ、投稿の並びの番号を進める（起動のたびに全部のチャンネルを書き直さない）。
    posts.update_each(|post| {
        let Some(card) = post.card.as_mut() else {
            return false;
        };
        let closed = card.close_past_plan(at, note);
        if closed {
            notes.insert(card.agent.clone());
        }
        closed
    })
}
