//! 依頼に添える物と、送る形にした依頼。

use crate::{
    attachment::Image,
    post_file::{Copying, State},
    runtime::Request,
};

/// 順番を待つ依頼に添えた画像の写しの頭（始めたら消す）。
pub(crate) const QUEUE_HEAD: &str = "queued";

/// 入力欄に添えた物。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Attachment {
    /// 依頼に中身を添えられる画像。
    Image(Image),
    /// 置き場に写したファイル（写している途中の物も）。
    File(Copying),
}

impl From<Image> for Attachment {
    fn from(image: Image) -> Self {
        Self::Image(image)
    }
}

impl Attachment {
    /// 下書きの印に使う、名前・大きさ・写し終えたか。
    pub(crate) fn signature(&self) -> (&str, u64, bool) {
        match self {
            Self::Image(image) => (&image.name, image.data.len() as u64, true),
            Self::File(file) => (
                file.stored_name(),
                file.info().map_or(0, |info| info.size),
                file.state() == State::Ready,
            ),
        }
    }

    /// 画像の中身（テストで確かめる）。
    #[cfg(test)]
    pub(crate) fn image(&self) -> Option<&Image> {
        match self {
            Self::Image(image) => Some(image),
            Self::File(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn file(&self) -> Option<&Copying> {
        match self {
            Self::Image(_) => None,
            Self::File(file) => Some(file),
        }
    }
}

/// 送るために置き場に置いた物。始められなかったら、`Core::take_back` で元に戻せます。
#[derive(Default)]
pub(crate) struct Placed {
    /// 置き場の名前（添えた順）。
    pub names: Vec<String>,
    /// 名前を変えたファイルの、前の名前（画像は `None`）。`names` と同じ並び。
    pub before: Vec<Option<String>>,
}

/// エージェントに送る形にした依頼（`Core::outgoing`）。
pub(crate) struct Outgoing {
    /// 一言を足す前の文（受け箱に積むときに持たせ、取り消したら入力欄に戻す）。
    pub text: String,
    /// 会話に出す文（添えた画像の名前の一言を足した物。ファイルはすぐ後ろの行に記録する）。
    pub shown: String,
    /// モデルに渡す文（ファイルの場所の案内を足した物）。
    pub prompt: String,
    /// 会話の題のもと。
    pub title: String,
    /// `text` を、書いた人ごとに分けた物（送る側が決める。決めなければ分けられない文）。
    pub parts: crate::judge::UserText,
    pub request: Request,
    pub placed: Placed,
}

/// 人の依頼を、今は始めずに受け箱に取っておくわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// アップデートの区切りを待つ間。
    Update,
    /// worktree の node_modules を用意している間。
    Worktree,
    /// 作業中。
    Busy,
    /// 手は空いているが、受け箱に先に待っている依頼がある（追い越さない）か、前に落ちたアプリの CLI を止めている途中。
    Behind,
}

/// 受け箱に取っておく人の依頼が、文のほかに呼んだ物（始めるときに Runtime へ渡す）。
#[derive(Default)]
pub(crate) struct Called {
    pub skill: Option<crate::skills::Invoked>,
    pub mcp_prompt: Option<crate::mcp::PromptCall>,
    pub resources: Vec<crate::mcp::ResourceMention>,
    /// 引用した会話の行。
    pub quote: Option<crate::channel::PostQuote>,
}
