//! 人の文と、カード・依頼の作業を、作業の記録（`work_words`）につなぐ所。

use super::*;
use crate::work_words::{Place, Said};

impl TanacodeApp {
    /// 作業の途中で届ける依頼の、判定に見せる分。
    pub(super) fn added_of(&self, delivery: &Delivery) -> crate::judge::Added {
        let said = self.core.works.log.numbers(&Core::said_ids(delivery));
        crate::judge::Added {
            said: said.unwrap_or_default(),
            ..crate::judge::Added::of(&delivery.parts)
        }
    }

    /// 人が答えたカードを出した作業の ID。質問への回答は、その作業に足します。断った確認は、前の依頼の取り消しかも
    /// しれないので記録し、作業は続けません（空を返す）。
    pub(super) fn answered_work(&mut self, index: usize, answered: &Answered) -> String {
        let agent = &self.core.agents[index];
        let (origin, card, in_chat) = match answered {
            Answered::Question { origin, card, .. } => (origin, card, &agent.question_work),
            Answered::Permission(pending, _) => {
                (&pending.origin, &pending.card, &agent.permission_work)
            }
        };
        let work = match card {
            Some(card) => self.core.works.asker(&card.post),
            None => in_chat.clone(),
        };
        let thread = origin
            .as_ref()
            .and_then(|(channel, post)| self.core.thread_place(channel, post));
        let places: Vec<Place> = std::iter::once(agent.chat_place()).chain(thread).collect();
        match answered {
            Answered::Question { answers, .. } => {
                self.core.works.answered(&work, places, answers.clone())
            }
            Answered::Permission(
                _,
                PermissionAnswer::Allow | PermissionAnswer::AllowForSession,
            ) => work,
            Answered::Permission(pending, answer) => {
                let action = permission_plain(&pending.detail.redacted());
                let reason = match answer {
                    PermissionAnswer::Deny(Some(reason)) => reason.as_str(),
                    _ => "",
                };
                let said = Said::Denied(format!("{action}\n{reason}"));
                self.core.works.log.say(None, places, said);
                String::new()
            }
        }
    }

    /// 作業中に、スマホの Claude アプリか claude.ai から来た依頼（文が届いていなければ空）を記録します。
    pub(super) fn log_remote(&self, index: usize, prompt: &str) {
        let place = self.core.agents[index].chat_place();
        let said = Said::text(&UserText::Unknown, prompt);
        self.core.works.log.say(None, vec![place], said);
    }
}
