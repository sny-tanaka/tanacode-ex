//! 人の文と、カード・依頼の作業を、作業の記録（`work_words`）につなぐ所。

use super::*;
use crate::work_words::Said;

impl TanacodeApp {
    /// 作業の途中で届ける依頼の、判定に見せる分。
    pub(super) fn added_of(&self, delivery: &Delivery) -> crate::judge::Added {
        let said = self.core.works.log.numbers(&Core::said_ids(delivery));
        crate::judge::Added {
            said: said.unwrap_or_default(),
            ..crate::judge::Added::of(&delivery.parts)
        }
    }

    /// 作業中に、スマホの Claude アプリか claude.ai から来た依頼（文が届いていなければ空）を記録します。
    pub(super) fn log_remote(&self, index: usize, prompt: &str) {
        let place = self.core.agents[index].chat_place();
        let said = Said::text(&UserText::Unknown, prompt);
        self.core.works.log.say(None, vec![place], said);
    }
}
