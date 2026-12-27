//! 会話を読む側への依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_talk_effect(&mut self, effect: TalkEffect) {
        match effect {
            TalkEffect::CardAnswered(post) => {
                self.card_forms.borrow_mut().remove(&post);
            }
        }
    }
}
