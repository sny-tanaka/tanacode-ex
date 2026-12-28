//! チャンネルのエージェントの確認のうち、作業を止めて待つ間に答えの出なかった物へ、手が空いたチャンネルマスターに
//! 答えてもらう仕組み。確認は人には回しません。
//!
//! マスターが長い作業をしている間の確認と、マスター自身（とその子エージェント）の確認は、記録のカードにしてエージェントを
//! 先に進ませ、マスターの手が空いたら聞きます。マスターが何度聞いても答えなければ、理由を
//! 添えて取り下げます。カードには人も
//! 答えられ、先に答えた方が効きます。
//!
//! 聞くための材料は、アプリを開いている間だけ持ちます。開き直したら、答えを待っていたカードを取り下げ、必要なら同じ操作を
//! 呼び直すようエージェントに伝えます（呼び直せば、今の材料でまた聞く）。

use super::{Agent, CardReply, Core, Shown};
use crate::{
    channel::Post,
    judge::UserWords,
    master_ask::{Fallback, LateAsk, MasterVerdict, Placed, Subject, Unavailable, prompt},
    permission::{PermissionAnswer, PermissionRequest, SkillCall},
};
use std::time::Duration;
use tokio::sync::oneshot::error::TryRecvError;

/// 1 つの確認を、マスターに聞く回数の上限（答えずに終えた分を数える）。超えたら取り下げる。
const MAX_TRIES: usize = 3;
/// マスターが利用枠などで止まっているとき、次に確かめるまでの間。
const STOPPED_RETRY: Duration = Duration::from_secs(60);

/// マスターの答えを待つカード。
pub(crate) struct LateCard {
    /// 確認を出したエージェント（保存用 ID）。
    agent: String,
    place: LatePlace,
    ask: LateAsk,
    /// 確認を出したスキルの呼び出し（同じ確認かを見分ける）。
    skill_call: Option<SkillCall>,
    tries: usize,
    /// 画面の時計で、この時刻までは聞かない。
    not_before: f64,
    asked: Option<Asking>,
}

/// カードを出した所。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LatePlace {
    /// チャンネルの投稿（チャンネルと投稿の ID）。
    Post(String, String),
    /// エージェントの会話（カードの番号）。
    Chat(u64),
}

/// マスターに届けた確認。
struct Asking {
    placed: Placed,
    /// 見せた人の文。
    words: UserWords,
}

impl LateCard {
    /// 断り続けた操作を何度も聞かないよう、その場で答えたときと同じ記録を付けます。
    fn count(&self, allowed: bool) {
        let Subject::Permission { detail, .. } = &self.ask.material.subject else {
            return;
        };
        let mut refusals =
            (self.ask.work.refusals.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        if allowed {
            refusals.allowed();
        } else {
            refusals.refused(detail);
        }
    }
}

impl Core {
    /// 出したカードを、手が空いたマスターに聞く物として覚えます。
    pub(crate) fn ask_master_later(
        &mut self,
        index: usize,
        place: LatePlace,
        ask: LateAsk,
        skill_call: Option<SkillCall>,
    ) {
        self.late_cards.push(LateCard {
            agent: self.agents[index].key.clone(),
            place,
            ask,
            skill_call,
            tries: 0,
            not_before: 0.0,
            asked: None,
        });
    }

    /// エージェント `key` の同じ確認を、もうスレッドのカードにしてマスターに聞いているか。
    pub(crate) fn asking_master(&self, key: &str, request: &PermissionRequest) -> bool {
        self.late_cards.iter().any(|card| {
            card.agent == key
                && matches!(card.place, LatePlace::Post(..))
                && card.skill_call == request.skill_call
                && matches!(&card.ask.material.subject, Subject::Permission { detail, .. }
                    if detail.same_request(&request.detail))
                && (self.agent_index(key)).is_some_and(|at| self.late_card_waits(at, &card.place))
        })
    }

    /// 前に閉じたときマスターの答えを待っていたカードを、取り下げます（開いたあとに 1 回だけ）。
    fn withdraw_late_cards(&mut self) {
        let mut left = Vec::new();
        for (at, channel) in self.channels.iter().enumerate() {
            if channel.archived {
                continue;
            }
            for post in channel.posts.iter() {
                let waiting = post.card.as_ref().filter(|card| {
                    card.waiting() && card.to_master && self.agent_live(&card.agent)
                });
                if waiting.is_some() {
                    left.push((at, post.id.clone()));
                }
            }
        }
        for (at, post) in left {
            let reason = self.l.t("master_reopened_no_answer");
            let withdrawn = PermissionAnswer::Withdrawn { reason };
            self.answer_card(at, &post, CardReply::Permission(withdrawn));
        }
    }

    /// 覚えているカードを 1 回進めます（毎回の `receive`）。答えが届いていればカードに入れ、手の空いたマスターがいれば
    /// 聞きます。
    pub(crate) fn step_late_cards(&mut self, shown: &Shown) {
        if !std::mem::replace(&mut self.late_withdrawn, true) {
            self.withdraw_late_cards();
        }
        if self.late_cards.is_empty() {
            return;
        }
        let mut cards = std::mem::take(&mut self.late_cards);
        cards.retain_mut(|card| self.step_late_card(card, shown));
        cards.append(&mut self.late_cards);
        self.late_cards = cards;
    }

    /// カード 1 枚を進めます。もう聞かないなら偽。
    fn step_late_card(&mut self, card: &mut LateCard, shown: &Shown) -> bool {
        let Some(index) = self.live_agent(&card.agent) else {
            return false;
        };
        // 人が先に答えた・カードが無くなった。
        if !self.late_card_waits(index, &card.place) {
            return false;
        }
        if let Some(asking) = &mut card.asked {
            let settled = match asking.placed.answer.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Closed) => Err(Fallback::ToolError),
                Ok(settled) => settled,
            };
            let changed = card.ask.now().user_words != asking.words;
            card.asked = None;
            let (allowed, reason) = match settled {
                // 待つ間に人の文が増えたら、見せた文では決めない（今の文を見せて聞き直す）。
                Ok(MasterVerdict::Allow { .. }) if changed => {
                    return self.ask_late_card(index, card, shown);
                }
                Ok(MasterVerdict::Allow { reason }) => (true, reason),
                Ok(MasterVerdict::Deny { reason }) => (false, reason),
                // 人がマスターを止めた。聞き直すとまた動き出すので、取り下げて、必要なら呼び直してもらう。
                Err(Fallback::MasterCancelled) => {
                    return self.withdraw_late_card(index, card, "master_stopped_no_answer");
                }
                // 交代した。次のマスターに聞く。
                Err(Fallback::MasterReplaced) => return self.ask_late_card(index, card, shown),
                // 答えずに終えたか、答えを読めなかった（質問への答えは来ない）。
                Ok(MasterVerdict::AskHuman { .. } | MasterVerdict::Answered { .. }) | Err(_) => {
                    card.tries += 1;
                    if card.tries >= MAX_TRIES {
                        return self.withdraw_late_card(index, card, "master_no_answer");
                    }
                    return self.ask_late_card(index, card, shown);
                }
            };
            card.count(allowed);
            let answer = PermissionAnswer::ByMaster { allowed, reason };
            self.answer_late_card(index, &card.place, answer);
            return false;
        }
        self.ask_late_card(index, card, shown)
    }

    /// マスターの答えを得られないので、理由 `why` を添えて取り下げます。もう聞かないので偽を返します。同じ操作で繰り返さない
    /// よう、断った分として数えます。
    fn withdraw_late_card(&mut self, index: usize, card: &LateCard, why: &str) -> bool {
        card.count(false);
        let reason = self.l.t(why);
        self.answer_late_card(index, &card.place, PermissionAnswer::Withdrawn { reason });
        false
    }

    /// 手の空いたマスターに聞きます。もう聞けないなら取り下げて偽。
    fn ask_late_card(&mut self, index: usize, card: &mut LateCard, shown: &Shown) -> bool {
        let channel = &self.agents[index].channel;
        let Some(master) = self
            .channels
            .iter()
            .find(|found| found.id == *channel && !found.archived)
            .and_then(|found| self.live_agent(&found.master))
        else {
            return self.withdraw_late_card(index, card, "master_missing_no_answer");
        };
        if self.agents[master].busy || shown.now < card.not_before {
            return true;
        }
        // 利用枠の再開を待っているなど。回数には数えず、間を置いて確かめる。
        if self.inbox_held(master) || self.unread_stall(master, shown.now).is_some() {
            self.retry_late_card(card, shown);
            return true;
        }
        let mut material = card.ask.now();
        // 確認を出したあとで、マスターが交代したかもしれない。
        material.from_master = master == index;
        let desk = self.agents[master].desk.clone();
        let placed = desk.place(&material.subject);
        let text = prompt(&placed.id, &material);
        match self.deliver_master_ask(index, &desk, &placed.id, text, shown) {
            Ok(()) => {
                card.asked = Some(Asking {
                    placed,
                    words: material.user_words,
                });
                true
            }
            Err(Unavailable::Busy | Unavailable::Replaced) => true,
            // 止まっているだけなら、動けるようになるまで待つ。
            Err(Unavailable::Stopped) => {
                self.retry_late_card(card, shown);
                true
            }
            Err(Unavailable::NoMaster) => {
                self.withdraw_late_card(index, card, "master_missing_no_answer")
            }
        }
    }

    fn retry_late_card(&mut self, card: &mut LateCard, shown: &Shown) {
        card.not_before = shown.now + STOPPED_RETRY.as_secs_f64();
        self.wake_after(STOPPED_RETRY);
    }

    /// カードがまだ答えを待っているか。
    fn late_card_waits(&self, index: usize, place: &LatePlace) -> bool {
        match place {
            LatePlace::Post(channel, post) => self
                .channels
                .iter()
                .find(|found| found.id == *channel)
                .and_then(|found| found.find(post))
                .is_some_and(|post: &Post| {
                    !post.deleted() && post.card.as_ref().is_some_and(crate::card::Card::waiting)
                }),
            LatePlace::Chat(number) => {
                let agent: &Agent = &self.agents[index];
                (agent.pending_permission.as_ref()).is_some_and(|held| held.number == *number)
            }
        }
    }

    /// マスターの答えをカードに入れます。続けて `deliver_answers` が、確認を出したエージェントに届けます。
    fn answer_late_card(&mut self, index: usize, place: &LatePlace, answer: PermissionAnswer) {
        match place {
            LatePlace::Post(channel, post) => {
                let found = self.channels.iter().position(|found| found.id == *channel);
                if let Some(at) = found {
                    self.answer_card(at, post, CardReply::Permission(answer));
                }
            }
            LatePlace::Chat(number) => self.agents[index].answer_permission(*number, answer),
        }
        // 答えを届けるのは次の回なので、すぐにもう一度進める。
        self.wake_after(Duration::ZERO);
    }
}
