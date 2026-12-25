//! 人の文と、カード・依頼の作業を、作業の記録（`work_words`）につなぐ所。

use super::*;
use crate::work_words::{Place, Said, Starting};

impl Agent {
    /// このエージェントとの会話。
    pub(super) fn conversation(&self) -> Place {
        Place::Conversation(self.key.clone())
    }
}

impl TanacodeApp {
    fn thread_place(&self, channel: &str, post: &str) -> Option<Place> {
        Some(Place::Thread {
            channel: channel.to_owned(),
            root: self.steer_root(channel, post)?,
        })
    }

    /// 人の依頼の文の、記録での ID（1 対 1 の依頼か、投稿）。
    fn said_ids(delivery: &Delivery) -> Vec<String> {
        match &delivery.reason {
            DeliveryReason::Typed(typed) => vec![typed.id.clone()],
            DeliveryReason::Unmentioned { posts, .. } => posts.clone(),
            _ if delivery.channel.is_empty() => Vec::new(),
            _ => vec![delivery.post.clone()],
        }
    }

    /// 作業の途中で届ける依頼の、判定に見せる分。
    pub(super) fn added_of(&self, delivery: &Delivery) -> crate::judge::Added {
        let said = self.works.log.numbers(&Self::said_ids(delivery));
        crate::judge::Added {
            said: said.unwrap_or_default(),
            ..crate::judge::Added::of(&delivery.parts)
        }
    }

    /// 始める依頼の出どころ。
    pub(super) fn starting(&self, delivery: &Delivery) -> Starting {
        let said = Self::said_ids(delivery);
        let threads = if delivery.channel.is_empty() {
            Vec::new()
        } else {
            said.iter()
                .filter_map(|post| self.thread_place(&delivery.channel, post))
                .collect()
        };
        let work = match &delivery.reason {
            DeliveryReason::Allowed(work) | DeliveryReason::Answered(_, work) => work.clone(),
            _ => String::new(),
        };
        Starting {
            said,
            threads,
            work,
        }
    }

    /// 人が答えたカードを出した作業の ID。質問への回答は、その作業に足します。断った確認は、前の依頼の取り消しかも
    /// しれないので記録し、作業は続けません（空を返す）。
    pub(super) fn answered_work(&mut self, index: usize, answered: &Answered) -> String {
        let agent = &self.agents[index];
        let (origin, card, in_chat) = match answered {
            Answered::Question { origin, card, .. } => (origin, card, &agent.question_work),
            Answered::Permission(pending, _) => {
                (&pending.origin, &pending.card, &agent.permission_work)
            }
        };
        let work = match card {
            Some(card) => self.works.asker(&card.post),
            None => in_chat.clone(),
        };
        let thread = origin
            .as_ref()
            .and_then(|(channel, post)| self.thread_place(channel, post));
        let places: Vec<Place> = std::iter::once(agent.conversation())
            .chain(thread)
            .collect();
        match answered {
            Answered::Question { answers, .. } => {
                self.works.answered(&work, places, answers.clone())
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
                self.works.log.say(None, places, said);
                String::new()
            }
        }
    }

    /// 作業中に、スマホの Claude アプリか claude.ai から来た依頼（文が届いていなければ空）を記録します。
    pub(super) fn log_remote(&self, index: usize, prompt: &str) {
        let place = self.agents[index].conversation();
        let said = Said::text(&UserText::Unknown, prompt);
        self.works.log.say(None, vec![place], said);
    }
}
