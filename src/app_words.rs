//! 人の文を、届いた順の記録（`work_words::HumanLog`）に置く所。

use super::*;
use crate::work_words::{Arrival, Place, Said};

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

    /// 始める依頼の、記録での ID と届いたスレッド。`/名前` の依頼を始め直すときは、記録に置き直すので `None`。
    pub(super) fn arrival(&self, delivery: &Delivery) -> Option<Arrival> {
        if let Some(typed) = delivery.typed() {
            return Some(Arrival {
                id: typed.id.clone(),
                threads: Vec::new(),
            });
        }
        if delivery.skill.is_some() || delivery.channel.is_empty() {
            return None;
        }
        let posts = match &delivery.reason {
            DeliveryReason::Unmentioned { posts, .. } => posts.as_slice(),
            _ => std::slice::from_ref(&delivery.post),
        };
        Some(Arrival {
            id: posts.last()?.clone(),
            threads: posts
                .iter()
                .filter_map(|post| self.thread_place(&delivery.channel, post))
                .collect(),
        })
    }

    /// カードへの人の答えのうち、前の依頼の取り消しかもしれない物（質問への回答と、断った確認）を記録します。
    pub(super) fn log_answer(&self, index: usize, answered: &Answered) {
        let (origin, said) = match answered {
            Answered::Question {
                origin, answers, ..
            } => (origin, Said::Answers(answers.clone())),
            Answered::Permission(pending, PermissionAnswer::Deny(reason)) => {
                let action = permission_plain(&pending.detail.redacted());
                let reason = reason.as_deref().unwrap_or_default();
                (&pending.origin, Said::Denied(format!("{action}\n{reason}")))
            }
            Answered::Permission(..) => return,
        };
        let thread = origin
            .as_ref()
            .and_then(|(channel, post)| self.thread_place(channel, post));
        let places = std::iter::once(self.agents[index].conversation())
            .chain(thread)
            .collect();
        self.human_log.say(None, places, said);
    }

    /// 作業中に、スマホの Claude アプリか claude.ai から来た依頼（文が届いていなければ空）を記録します。
    pub(super) fn log_remote(&self, index: usize, prompt: &str) {
        let user = if prompt.trim().is_empty() {
            UserText::Unknown
        } else {
            UserText::own(prompt)
        };
        let place = self.agents[index].conversation();
        self.human_log.say(None, vec![place], Said::text(&user));
    }
}
