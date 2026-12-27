//! 会話を読む側（段階 5 の C1）が使う、公開する項目。

use crate::{
    channel::Member,
    core::{
        Agent, CardPost, ChatItem, Core, PendingPermission, PendingQuestion, People, QueueHead,
        Rows, ThreadNote, WorkflowView,
    },
    elicitation::Asked,
    store::EntryMarks,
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
            /// 画面の部品の ID に使う番号。
            id: u64,
            /// 会話に物が増えた回数と、一番下まで送ることを頼んだ回数。
            news: u64,
            latest: u64,
            compacting: bool,
            compact_failed: bool,
            reset_offer: bool,
            /// MCP の質問のカードを出したスレッド。
            elicitation_post: Option<CardPost>,
            /// 内蔵ブラウザで頼んでいる操作（番号）と、それを出したスレッド。
            browser_post: Option<(u64, CardPost)>,
        }
        made {
            /// 答えを待っている、MCP サーバーの質問のカード。
            elicitation: Option<ElicitationCard> = ElicitationCard::of,
            /// 答えを待っている、実行の許可のカード。
            permission: Option<CardOf<PendingPermission>> = |agent| CardOf::of(&agent.pending_permission),
            /// 答えを待っている、エージェントの質問のカード。
            question: Option<CardOf<PendingQuestion>> = |agent| CardOf::of(&agent.pending_question),
        }
        live {
        }
    }
}

/// 答えを待っているカード。中身が大きいことがあるので、分け合い、同じ物かだけを比べます。
pub(crate) struct CardOf<T>(Arc<T>);

impl<T> CardOf<T> {
    fn of(pending: &Option<Arc<T>>) -> Option<Self> {
        pending.as_ref().map(|card| Self(Arc::clone(card)))
    }
}

impl<T> Clone for CardOf<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> PartialEq for CardOf<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> std::fmt::Debug for CardOf<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CardOf")
    }
}

impl<T> std::ops::Deref for CardOf<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// MCP サーバーの質問のカード。
#[derive(Clone, Debug)]
pub(crate) struct ElicitationCard {
    /// エージェントの中で重ならない番号。答えるときに付けて、別のカードに答えないようにします。
    pub number: u64,
    pub asked: Arc<Asked>,
}

impl ElicitationCard {
    fn of(agent: &Agent) -> Option<Self> {
        let pending = agent.pending_elicitation.as_ref()?;
        Some(Self {
            number: pending.number,
            asked: Arc::clone(&pending.request.asked),
        })
    }
}

impl PartialEq for ElicitationCard {
    fn eq(&self, other: &Self) -> bool {
        self.number == other.number && Arc::ptr_eq(&self.asked, &other.asked)
    }
}

/// 会話 1 つ。中身はすべて `Arc` なので、変わった物だけを作り直して差し替えます。
#[derive(Clone)]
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
    pub workflows: Arc<HashMap<String, Arc<WorkflowView>>>,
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

    /// 引用の中身と、行の持ち主を引くための形。
    pub(crate) fn quote_rows(&self) -> Rows<'_> {
        Rows {
            items: &self.rows,
            marks: &self.marks,
            times: &self.times,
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
    note: ThreadNote,
    /// 今の作業を止めると、続けて始まる依頼がある。
    pub next_waits: bool,
    /// 停止を待つ間に、すぐ停止できる（CLI を起動したままにできる接続）。
    pub stops_now: bool,
}

impl AgentQueue {
    /// スレッド（根の ID）に出す、順番待ちの依頼がまだ始まらない理由（文言の ID）。`Core::queue_note` と同じです。
    #[allow(dead_code, reason = "スレッドの作業の行を置き換えるときに読む")]
    pub(crate) fn note(&self, root: &str) -> Option<&'static str> {
        self.note.at(root)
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
        let note = core.thread_note(at);
        AgentQueue {
            agent: agent.key.clone(),
            head: typed.then(|| core.queue_head_with(at, &note)),
            note,
            next_waits: core.next_waits(at),
            stops_now: core.supports_live(at),
        }
    })
}

impl super::Public {
    /// 1 対 1 の会話（エージェントの ID）の 2 人。
    pub(crate) fn people(&self, agent: &str) -> Option<People> {
        self.agent(agent)?;
        let member = Member::Agent(agent.to_owned());
        Some(People {
            user: (Member::User, self.member_name(&Member::User)),
            agent: (member.clone(), self.member_name(&member)),
        })
    }

    /// 画面に出している会話（エージェントの ID）。開いた直後で、まだ公開していなければ `None`。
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
