//! エージェントのツールからの頼み（投稿、スタンプ、投稿の変更、読むこと、マスターへの確認）。

use std::{collections::HashSet, path::PathBuf};

/// メモリに持つ範囲より前の投稿も読む物（エージェントの履歴のツール）が、投稿をどこから読むか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PostSource {
    /// DB（保存した正本。手元に読んでいない投稿もある）。
    Saved,
    /// 手元の投稿（保存しないとき・読む前に書けなかったとき）。範囲を縮めていれば、範囲の中はメモリから、範囲より前は DB
    /// から（縮める前に書いた物なので古くない）合わせて読む。
    Held,
}

/// エージェントの投稿を読む依頼の 1 回で、チャンネルごとに投稿をどこから読むか。
pub(crate) struct PostSources {
    /// 保存しているか（DB から読めるか）。
    pub saved: bool,
    /// 読む前に書けなかったチャンネル（の位置）。DB の中身が手元より古いので、手元から読む（前と同じ答えにする）。
    pub unwritten: HashSet<usize>,
}

impl PostSources {
    pub(crate) fn of(&self, channel: usize) -> PostSource {
        if self.saved && !self.unwritten.contains(&channel) {
            PostSource::Saved
        } else {
            PostSource::Held
        }
    }
}

/// エージェントが投稿に付けた物。
pub(crate) struct AgentAttached {
    /// 内容を保存先にコピーし、メンションした相手のモデルにも見せる画像。
    pub images: Vec<crate::attachment::Image>,
    /// パスだけを持つファイル。
    pub files: Vec<PathBuf>,
}

impl From<Vec<crate::attachment::Image>> for AgentAttached {
    fn from(images: Vec<crate::attachment::Image>) -> Self {
        Self {
            images,
            files: Vec::new(),
        }
    }
}
