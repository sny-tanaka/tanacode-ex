//! チャンネルと投稿の保存、既読、後で見る、スレッドの名前。

use crate::channel::Post;

/// メモリに持つ範囲より前の投稿を読む依頼を待っている間に、その範囲より前で直した投稿（直した後の形）。
/// ほかのスレッドの答えは、依頼した時より後の変更を差し替えて使います（捨てて読み直さないので、続けて直されても必ず終わる）。
#[derive(Clone, Debug)]
pub(crate) struct PrefixEdit {
    pub channel: String,
    /// 変更の通し番号（`Core::edit_seq`）。
    pub seq: u64,
    pub post: Post,
}
