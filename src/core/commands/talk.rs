//! 会話を読む側の操作。

use crate::core::{Core, Failure, Shown};

#[derive(Debug)]
pub(crate) enum TalkCommand {}

/// 画面だけができることの依頼。`src/screen_effects/talk.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TalkEffect {
    /// 投稿（ID）のカードに答えたので、書きかけの回答を捨てる。
    CardAnswered(String),
}

impl Core {
    pub(super) fn run_talk(
        &mut self,
        command: TalkCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {}
    }
}
