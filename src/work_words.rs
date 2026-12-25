//! 今の作業の元になった人の文と、依頼を渡したあとに届いた人の文。取り消せない操作を頼まれたかの判定
//! （`judge::asked_by_user`）に見せます。
//!
//! - 根拠にする文（[`Work::words`]）は、今の作業を始めた依頼と、その作業の途中で届いた依頼だけです。ほかのエージェントの
//!   投稿で始まった作業は、投稿の ID から元の依頼をたどります（[`PostedWords`]）。
//! - 依頼が通ってきた会話とスレッドに、そのあと届いた人の文は、取り消し・禁止・条件の追加としてだけ使います
//!   （`UserWords::later`）。人の文は届いた順に [`HumanLog`] へ置き、確認のたびに読みます。
//!
//! どれも保存しません。開き直したあとは「たどれない」になり、取り消せない操作は人に聞きます。

use crate::judge::{Added, AddedNow, MAX_ADDED, Task, UserText, UserWords};
use crate::question::Answer;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

/// 覚えておくエージェントの投稿の数の上限（古い物から忘れる）。
const MAX_POSTED: usize = 200;
/// 覚えておく人の文の数の上限（古い物から忘れる）。
const MAX_SAID: usize = 1_000;

/// 人の文が届いた場所。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// エージェント（保存用の ID）との会話。メンションで届いた投稿も入ります。
    Conversation(String),
    Thread {
        channel: String,
        root: String,
    },
}

/// 人の文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Said {
    Text(Added),
    Answers(Vec<Answer>),
    /// 確認を断った（操作と理由）。
    Denied(String),
}

impl Said {
    pub(crate) fn text(user: &UserText) -> Self {
        Self::Text(Added::of(user))
    }
}

struct Entry {
    at: u64,
    /// 投稿か、順番待ちの依頼の ID。
    id: Option<String>,
    places: Vec<Place>,
    said: Said,
}

#[derive(Default)]
struct Entries {
    /// 次に置く文の番号。
    next: u64,
    /// これより前の番号の文は忘れた。
    kept_from: u64,
    list: VecDeque<Entry>,
}

/// 人の文を届いた順に置いた記録。画面が書き、動いている作業が確認のたびに読みます。
#[derive(Clone, Default)]
pub(crate) struct HumanLog(Arc<Mutex<Entries>>);

impl HumanLog {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn say(&self, id: Option<&str>, places: Vec<Place>, said: Said) {
        let mut entries = self.entries();
        let at = entries.next;
        entries.next += 1;
        entries.list.push_back(Entry {
            at,
            id: id.map(str::to_owned),
            places,
            said,
        });
        if entries.list.len() > MAX_SAID
            && let Some(gone) = entries.list.pop_front()
        {
            entries.kept_from = gone.at + 1;
        }
    }

    /// 人の文 `id` が、`place` にも届いた。
    pub(crate) fn reach(&self, id: &str, place: Place) {
        let mut entries = self.entries();
        if let Some(entry) = entries
            .list
            .iter_mut()
            .rev()
            .find(|entry| entry.id.as_deref() == Some(id))
            && !entry.places.contains(&place)
        {
            entry.places.push(place);
        }
    }

    fn now(&self) -> u64 {
        self.entries().next
    }

    /// 人の文 `id` のすぐ後ろの番号。記録に無ければ `None`。
    fn after(&self, id: &str) -> Option<u64> {
        self.entries()
            .list
            .iter()
            .rev()
            .find(|entry| entry.id.as_deref() == Some(id))
            .map(|entry| entry.at + 1)
    }

    /// `watch` のどれかの場所に、その番号から後に届いた文（届いた順）。忘れた文があるかもしれなければ `None`。
    fn since(&self, watch: &[(Place, u64)]) -> Option<Vec<Said>> {
        let entries = self.entries();
        if watch.iter().any(|(_, from)| *from < entries.kept_from) {
            return None;
        }
        let said = entries
            .list
            .iter()
            .filter(|entry| {
                watch
                    .iter()
                    .any(|(place, from)| entry.at >= *from && entry.places.contains(place))
            })
            .map(|entry| entry.said.clone());
        Some(said.collect())
    }
}

/// 始める依頼の、[`HumanLog`] での ID と届いたスレッド。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Arrival {
    pub id: String,
    pub threads: Vec<Place>,
}

/// 今の作業の元になった人の文と、そのあとの人の文を見る場所。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Work {
    pub words: UserWords,
    /// 依頼が通ってきた場所と、見始める番号。
    watch: Vec<(Place, u64)>,
    /// ほかのエージェントに渡したときの番号。
    handed: Option<u64>,
    /// 始めた依頼が記録に無く、そのあとの文が分からない（開き直す前に積んだ依頼）。
    lost: bool,
}

impl Work {
    /// 始める依頼に合わせます。前の作業の文は残しません。`here` は始めるエージェントの会話。
    /// 質問への回答と再開は、直前の作業の続きとして引き継ぎます（別の作業が間に入っていれば、呼ぶ側が先に空にする）。
    pub(crate) fn start(
        &mut self,
        task: &Task,
        here: Place,
        arrived: Option<Arrival>,
        log: &HumanLog,
    ) {
        let mut from = None;
        match task {
            Task::User(user) => {
                *self = Self::default();
                self.words.note(task.clone(), "");
                match &arrived {
                    Some(arrived) => {
                        from = log.after(&arrived.id);
                        self.lost = from.is_none();
                    }
                    // すぐ始まった依頼は、ここで記録する（この会話を通った前の依頼の取り消しかもしれない）。
                    None => log.say(None, vec![here.clone()], Said::text(user)),
                }
            }
            Task::Answers(answers) => self.words.answered(answers.clone()),
            Task::OtherAgent(work) => {
                self.clone_from(work);
                from = self.handed;
            }
            Task::Resume => {}
            Task::OwnNote | Task::App => *self = Self::default(),
        }
        let from = from.unwrap_or_else(|| log.now());
        let threads = arrived.into_iter().flat_map(|arrived| arrived.threads);
        for place in std::iter::once(here).chain(threads) {
            self.watch(place, from);
        }
    }

    fn watch(&mut self, place: Place, from: u64) {
        if !self.watch.iter().any(|(watched, _)| *watched == place) {
            self.watch.push((place, from));
        }
    }
}

/// エージェントの投稿の ID と、その投稿を書いた作業。投稿で頼まれた作業から、人の依頼へたどるのに使います。
#[derive(Default)]
pub(crate) struct PostedWords(VecDeque<(String, Work)>);

impl PostedWords {
    /// `work` の作業が、スレッド `place` に投稿 `post` を書いた。
    pub(crate) fn note(&mut self, post: &str, work: &Work, place: Place, log: &HumanLog) {
        if work.words == UserWords::default() {
            return;
        }
        let mut work = work.clone();
        let now = log.now();
        work.handed = Some(now);
        work.watch(place, now);
        self.0.push_back((post.to_owned(), work));
        let extra = self.0.len().saturating_sub(MAX_POSTED);
        self.0.drain(..extra);
    }

    pub(crate) fn of(&self, post: &str) -> Work {
        self.0
            .iter()
            .find(|(id, _)| id == post)
            .map(|(_, work)| work.clone())
            .unwrap_or_default()
    }
}

/// 動いている作業が持つ、元の人の文と記録。
#[derive(Clone, Default)]
pub(crate) struct LiveWork {
    pub work: Work,
    pub log: HumanLog,
}

impl LiveWork {
    /// 判定に見せる人の文の、今の値。`added` は、この作業の途中で届いた依頼。
    pub(crate) fn words(&self, added: &AddedNow) -> UserWords {
        let mut words = added.with(&self.work.words);
        let Some(said) = self.log.since(&self.work.watch) else {
            words.later_hidden = true;
            return words;
        };
        let mut hidden = self.work.lost;
        for said in said {
            match said {
                // この作業に届いた依頼と回答は、根拠の側にもう入っている。
                Said::Text(added) if words.added.contains(&added) => {}
                Said::Answers(answers)
                    if answers.iter().all(|answer| words.answers.contains(answer)) => {}
                Said::Text(added) => {
                    hidden |= added.hidden();
                    words.later.extend(added.own);
                }
                Said::Answers(answers) => {
                    for answer in answers {
                        let notes = answer.notes.unwrap_or_default();
                        let text = format!(
                            "(answer to the agent's question \"{}\") {} {notes}",
                            answer.question, answer.answer
                        );
                        let shown = crate::master_ask::clip(&text);
                        hidden |= shown != text;
                        words.later.push(shown);
                    }
                }
                Said::Denied(text) => {
                    let shown = crate::master_ask::clip(&text);
                    hidden |= shown != text;
                    words
                        .later
                        .push(format!("(the user denied this action) {shown}"));
                }
            }
        }
        words.later_hidden = hidden || words.later.len() > MAX_ADDED;
        words
    }
}
