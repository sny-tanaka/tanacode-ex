//! 会話を読む側（段階 5 の C1）が使う、公開する項目。

use crate::{
    core::{Agent, ChatItem, Core, QueueHead, WorkflowView},
    store::{Delivery, EntryMarks},
};
use std::{collections::HashMap, sync::Arc};

public_part! {
    TalkPublic {
        /// 画面に出している会話（`Core::shown_talks`）。
        conversations: Arc<Vec<Conversation>> = with {
            make: |core: &Core| Arc::new(shown(core).map(|(at, agent)| Conversation::of(at, agent)).collect()),
            same: |old: &Arc<Vec<Conversation>>, core: &Core| {
                old.len() == core.shown_talks.len() && old.iter().zip(&core.shown_talks).all(|(old, key)| {
                    old.agent == *key
                        && core.agents.get(old.place).is_some_and(|agent| agent.key == *key && old.shows(agent))
                })
            }
        },
        /// 作業中か、順番待ちの依頼があるエージェントの様子（ほかのエージェントは入らない）。
        queues: Arc<Vec<AgentQueue>> = with {
            make: |core: &Core| Arc::new(queues(core).collect()),
            same: |old: &Arc<Vec<AgentQueue>>, core: &Core| old.iter().cloned().eq(queues(core))
        },
    }
}

agent_part! {
    TalkAgent {
        copied {
            /// 作業を始めた時刻（画面の時計）。
            run_started: Option<f64>,
            compacting: bool,
            compact_failed: bool,
            reset_offer: bool,
        }
        made {
        }
        live {
        }
    }
}

/// 会話 1 つ。中身はすべて `Arc` なので、変わった物だけを作り直して差し替えます。
#[derive(Clone)]
#[allow(dead_code, reason = "会話の画面を置き換えるときに読む")]
pub(crate) struct Conversation {
    /// エージェントの ID。
    pub agent: String,
    /// 会話の行と、その番号（`ChatItems::rev`）。
    pub rows: Arc<Vec<Arc<ChatItem>>>,
    pub rev: u64,
    /// 行を書いた時刻。加えたばかりの行の分は、まだ無いことがあります。
    pub times: Arc<Vec<u64>>,
    /// 行の ID と、引用した行。
    pub marks: Arc<EntryMarks>,
    /// ワークフローの進み具合（`run_workflow` の呼び出しごと）。
    pub workflows: Arc<HashMap<String, WorkflowView>>,
    /// 公開したときの、`Core::agents` の位置（同じ物かを比べるときに、探さずに済ませる）。
    place: usize,
}

impl Conversation {
    fn of(place: usize, agent: &Agent) -> Self {
        Self {
            agent: agent.key.clone(),
            rows: agent.items.share(),
            rev: agent.items.rev(),
            times: agent.item_times.share(),
            marks: agent.item_marks.share(),
            workflows: agent.workflows.share(),
            place,
        }
    }

    /// `agent` の今の会話と同じか。印、時刻、進み具合は、行の番号が変わらなくても変わる。
    fn shows(&self, agent: &Agent) -> bool {
        self.rev == agent.items.rev()
            && agent.item_times.is(&self.times)
            && agent.item_marks.is(&self.marks)
            && agent.workflows.is(&self.workflows)
    }
}

impl PartialEq for Conversation {
    fn eq(&self, other: &Self) -> bool {
        self.agent == other.agent
            && self.place == other.place
            && self.rev == other.rev
            && Arc::ptr_eq(&self.times, &other.times)
            && Arc::ptr_eq(&self.marks, &other.marks)
            && Arc::ptr_eq(&self.workflows, &other.workflows)
    }
}

/// 画面に出している会話のエージェントと、その位置。
fn shown(core: &Core) -> impl Iterator<Item = (usize, &Agent)> {
    let place = |key: &String| core.agent_index(key).map(|at| (at, &core.agents[at]));
    core.shown_talks.iter().filter_map(place)
}

/// エージェント 1 人の、いまの作業と順番待ちの様子。
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code, reason = "入力欄とスレッドの作業の行を置き換えるときに読む")]
pub(crate) struct AgentQueue {
    /// エージェントの ID。
    pub agent: String,
    /// 1 対 1 の順番待ちの一覧の見出し。人の依頼が待っていなければ `None`。
    pub head: Option<QueueHead>,
    /// 投稿の依頼がまだ始まらない理由（文言の ID）。
    note: Option<&'static str>,
    /// 次の切れ目で届く投稿の依頼の、スレッドの根。
    next_root: Option<String>,
    /// 今の作業を止めると、続けて始まる依頼がある。
    pub next_waits: bool,
    /// 停止を待つ間に、すぐ停止できる（CLI を起動したままにできる接続）。
    pub stops_now: bool,
}

impl AgentQueue {
    /// スレッド（根の ID）に出す、順番待ちの依頼がまだ始まらない理由（文言の ID）。`Core::queue_note` と同じです。
    #[allow(dead_code, reason = "スレッドの作業の行を置き換えるときに読む")]
    pub(crate) fn note(&self, root: &str) -> Option<&'static str> {
        if self.note == Some("queue_note_busy") && self.next_root.as_deref() == Some(root) {
            return Some("queue_note_step");
        }
        self.note
    }
}

/// 毎回通るので、作業中でも順番待ちでもないエージェントは、ここで外す。
fn queues(core: &Core) -> impl Iterator<Item = AgentQueue> {
    let agents = core.agents.iter().enumerate();
    let active = agents.filter(|(_, agent)| {
        agent.busy || !agent.inbox.is_empty() || agent.handing.is_some() || !agent.unsure.is_empty()
    });
    active.map(|(at, agent)| {
        let typed = agent.queue_rows().any(|(row, _)| row.typed().is_some());
        let handing = agent.handing.as_ref().map(|handing| &handing.delivery);
        let next: Option<&Delivery> = handing.or_else(|| agent.inbox.get(core.steer_pick(at)?));
        AgentQueue {
            agent: agent.key.clone(),
            head: typed.then(|| core.queue_head(at)),
            // どのスレッドでもない根で聞き、スレッドで変わる「次の切れ目で届く」は `next_root` で決める。
            note: core.queue_note(at, ""),
            next_root: next
                .filter(|next| next.typed().is_none())
                .and_then(|next| core.steer_root(&next.channel, &next.post)),
            next_waits: core.next_waits(at),
            stops_now: core.supports_live(at),
        }
    })
}

impl super::Public {
    /// 画面に出している会話（エージェントの ID）。開いた直後で、まだ公開していなければ `None`。
    #[allow(dead_code, reason = "会話の画面を置き換えるときに読む")]
    pub(crate) fn conversation(&self, agent: &str) -> Option<&Conversation> {
        let mut shown = self.talk.conversations.iter();
        shown.find(|conversation| conversation.agent == agent)
    }

    /// エージェント（ID）の、いまの作業と順番待ちの様子。作業中でなく、順番待ちも無ければ `None`。
    #[allow(dead_code, reason = "入力欄とスレッドの作業の行を置き換えるときに読む")]
    pub(crate) fn queue(&self, agent: &str) -> Option<&AgentQueue> {
        self.talk.queues.iter().find(|queue| queue.agent == agent)
    }
}
