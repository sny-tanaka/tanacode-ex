//! 今の作業の元になった人の文と、依頼を渡したあとに届いた人の文。取り消せない操作を頼まれたかの判定
//! （`judge::asked_by_user`）に見せます。
//!
//! - 作業には ID が 1 つあり、元の依頼と見始める番号を [`Works`] が ID ごとに持ちます。質問・確認のカード・再開の予約・
//!   バックグラウンドのコマンドはその ID を覚え、答え・再開・コマンドの終了はその作業だけを続けます。間に別の作業が始まっても混ざりません。
//! - 根拠にする文（[`Work::words`]）は、作業を始めた依頼と、その作業の途中で届いた依頼だけです。ほかのエージェントの投稿で
//!   始まった作業は、投稿の ID から元の依頼をたどります。
//! - 依頼が通ってきた会話とスレッドに、そのあと届いた人の文は、取り消し・禁止・条件の追加としてだけ使います
//!   （`UserWords::later`）。人の文は届いた順に [`HumanLog`] へ置き、確認のたびに読みます。
//!
//! AI の判定が断った操作の数（`permission::Refusals`）も、作業の ID ごとに持ちます。
//!
//! どれも保存しません。開き直したあとは「たどれない」になり、取り消せない操作は人に聞きます。

use crate::judge::{AddedNow, Task, TextPart, UserText, UserWords};
use crate::permission::Refusals;
use crate::question::Answer;
use crate::scheduled::Origin;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

/// 覚えておく作業・エージェントの投稿・カードの数の上限（それぞれ、古い物から忘れる）。
const MAX_KEPT: usize = 500;
/// 覚えておく人の文の数の上限（古い物から忘れる）。
const MAX_SAID: usize = 1_000;
/// 判定に見せる、依頼のあとに届いた文の合計の長さの上限。超えたら人に聞く。
const MAX_LATER_CHARS: usize = 24_000;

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
    /// 依頼か投稿。長すぎるか届いていなくて、見せられなければ `None`。
    Text(Option<String>),
    Answers(Vec<Answer>),
    /// 確認を断った（操作と理由）。
    Denied(String),
    /// 前の投稿を書き直した。
    Edited {
        /// 書き直した文の番号。
        of: u64,
        before: String,
        now: String,
    },
}

impl Said {
    /// 許可の根拠にはしないので、貼り付けた文も見せます。人の文か分けられなければ、届いた文 `raw` をそのまま見せます。
    pub(crate) fn text(user: &UserText, raw: &str) -> Self {
        let text = match user {
            UserText::Unknown => raw.trim().to_owned(),
            UserText::Parts(parts) => {
                let shown: Vec<String> = parts
                    .iter()
                    .map(|part| match part {
                        TextPart::Own(text) => text.clone(),
                        TextPart::Pasted(text) => format!("[pasted text: {text}]"),
                        TextPart::Quote(_) => "[quoted text]".to_owned(),
                    })
                    .collect();
                let shown = shown.join("\n").trim().to_owned();
                if shown.is_empty() {
                    "[no text]".to_owned()
                } else {
                    shown
                }
            }
        };
        let fits = !text.is_empty() && text.chars().count() <= MAX_LATER_CHARS;
        Self::Text(fits.then_some(text))
    }

    /// 判定に見せる文。見せられなければ `None`。`requests` は、根拠の側に見せる依頼の番号。
    fn shown(&self, requests: &[u64]) -> Option<String> {
        Some(match self {
            Self::Text(text) => text.clone()?,
            Self::Answers(answers) => {
                let shown: Vec<String> = answers
                    .iter()
                    .map(|answer| {
                        format!(
                            "(answer to the agent's question \"{}\") {} {}",
                            answer.question,
                            answer.answer,
                            answer.notes.as_deref().unwrap_or_default()
                        )
                    })
                    .collect();
                shown.join("\n")
            }
            Self::Denied(text) => format!("(the user denied this action) {text}"),
            Self::Edited { of, now, .. } if requests.contains(of) => {
                format!("(the user edited the request itself; the request now reads) {now}")
            }
            Self::Edited { before, now, .. } => format!(
                "(the user edited another message, not the request) before: {before}\nafter: {now}"
            ),
        })
    }
}

struct Entry {
    at: u64,
    /// 投稿か、順番待ちの依頼の ID。
    id: Option<String>,
    places: Vec<Place>,
    said: Said,
    /// 人が投稿を削除した。
    deleted: bool,
}

#[derive(Default)]
struct Entries {
    /// 次に置く文の番号。
    next: u64,
    /// これより前の番号の文は忘れた。
    kept_from: u64,
    list: VecDeque<Entry>,
}

impl Entries {
    fn find(&mut self, id: &str) -> Option<&mut Entry> {
        self.list
            .iter_mut()
            .rev()
            .find(|entry| entry.id.as_deref() == Some(id))
    }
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

    /// 人の文を置き、その番号を返します。
    pub(crate) fn say(&self, id: Option<&str>, places: Vec<Place>, said: Said) -> u64 {
        let mut entries = self.entries();
        let at = entries.next;
        entries.next += 1;
        entries.list.push_back(Entry {
            at,
            id: id.map(str::to_owned),
            places,
            said,
            deleted: false,
        });
        if entries.list.len() > MAX_SAID
            && let Some(gone) = entries.list.pop_front()
        {
            entries.kept_from = gone.at + 1;
        }
        at
    }

    /// 人の文 `id` が、`place` にも届いた。
    pub(crate) fn reach(&self, id: &str, place: Place) {
        if let Some(entry) = self.entries().find(id)
            && !entry.places.contains(&place)
        {
            entry.places.push(place);
        }
    }

    /// 人が投稿 `id` を書き直した。前の文は根拠のまま残し、今の文は取り消し・条件の追加としてだけ見せます。
    pub(crate) fn edited(&self, id: &str, before: &str, now: &str) {
        let found = self
            .entries()
            .find(id)
            .map(|entry| (entry.at, entry.places.clone()));
        if let Some((of, places)) = found {
            let said = Said::Edited {
                of,
                before: before.to_owned(),
                now: now.to_owned(),
            };
            self.say(None, places, said);
        }
    }

    /// 人が投稿 `id` を削除した。許可の根拠から外します。
    pub(crate) fn deleted(&self, id: &str) {
        if let Some(entry) = self.entries().find(id) {
            entry.deleted = true;
        }
    }

    /// 人の文 `ids` の番号。記録に無い物があれば `None`。
    pub(crate) fn numbers(&self, ids: &[String]) -> Option<Vec<u64>> {
        let mut entries = self.entries();
        ids.iter()
            .map(|id| entries.find(id).map(|entry| entry.at))
            .collect()
    }

    fn now(&self) -> u64 {
        self.entries().next
    }

    fn any_deleted(&self, numbers: &[u64]) -> bool {
        self.entries()
            .list
            .iter()
            .any(|entry| entry.deleted && numbers.contains(&entry.at))
    }

    /// `watch` のどれかの場所に、その番号から後に届いた文と番号（届いた順）。忘れた文があるかもしれなければ `None`。
    fn since(&self, watch: &[(Place, u64)]) -> Option<Vec<(u64, Said)>> {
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
            .map(|entry| (entry.at, entry.said.clone()));
        Some(said.collect())
    }
}

/// 始める依頼の出どころ。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Starting {
    /// 依頼の文の、[`HumanLog`] での ID。空なら、始めるときに記録します。
    pub said: Vec<String>,
    /// 依頼が届いたスレッド。
    pub threads: Vec<Place>,
    /// 続ける作業の ID（答えと再開）。
    pub work: String,
}

/// 1 つの作業の元になった人の文と、そのあとの人の文を見る場所。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Work {
    pub id: String,
    pub words: UserWords,
    /// `words` の依頼と回答の、[`HumanLog`] での番号（途中の依頼は `Added::said` が持つ）。
    said: Vec<u64>,
    /// 依頼が通ってきた場所と、見始める番号。
    watch: Vec<(Place, u64)>,
    /// ほかのエージェントに渡したときの番号。
    handed: Option<u64>,
    /// そのあとの人の文が分からない（開き直す前に積んだ依頼・答え・再開）。
    lost: bool,
}

impl Work {
    fn new() -> Self {
        Self {
            id: crate::store::new_id(),
            ..Self::default()
        }
    }

    fn watch(&mut self, place: Place, from: u64) {
        if !self.watch.iter().any(|(watched, _)| *watched == place) {
            self.watch.push((place, from));
        }
    }
}

/// ID と中身の組を、新しい順に [`MAX_KEPT`] 件まで覚えます。
struct Kept<T>(VecDeque<(String, T)>);

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T> Kept<T> {
    fn put(&mut self, id: &str, value: T) {
        self.0.retain(|(kept, _)| kept != id);
        self.0.push_back((id.to_owned(), value));
        let extra = self.0.len().saturating_sub(MAX_KEPT);
        self.0.drain(..extra);
    }

    fn get(&self, id: &str) -> Option<&T> {
        let (_, value) = self.0.iter().find(|(kept, _)| kept == id)?;
        Some(value)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        let (_, value) = self.0.iter_mut().find(|(kept, _)| kept == id)?;
        Some(value)
    }
}

/// 作業の記録。
#[derive(Default)]
pub(crate) struct Works {
    works: Kept<Work>,
    /// エージェントの投稿の ID と、書いたときの作業。
    posted: Kept<Work>,
    /// カードの投稿の ID と、カードを出した作業の ID。
    cards: Kept<String>,
    /// 作業の ID と、きっかけの投稿。
    origins: Kept<Origin>,
    /// 作業の ID と、AI の判定が断った操作。
    refusals: Kept<Arc<Mutex<Refusals>>>,
    pub log: HumanLog,
}

impl Works {
    #[cfg(test)]
    pub(crate) fn get(&self, id: &str) -> Option<&Work> {
        self.works.get(id)
    }

    /// 作業のきっかけの投稿を覚えます。続きを始めるときに投稿が無ければ、前の記録を残します。
    pub(crate) fn set_origin(&mut self, origin: Origin) {
        let work = origin.work.clone();
        if origin.post.1.is_empty() && self.origins.get(&work).is_some() {
            return;
        }
        self.origins.put(&work, origin);
    }

    /// 作業 `id` のきっかけの投稿。
    pub(crate) fn origin(&self, id: &str) -> Option<&Origin> {
        self.origins.get(id)
    }

    /// 作業 `id` の途中で人の依頼が届いた。
    pub(crate) fn add(&mut self, id: &str, added: crate::judge::Added) {
        if let Some(work) = self.works.get_mut(id) {
            work.words.add(added);
        }
    }

    /// 依頼を始め、その作業を返します。`here` は始めるエージェントの会話、`text` は依頼の文。
    /// 答えと再開は `starting.work` の作業を続け、ほかは新しい作業になります。
    pub(crate) fn start(
        &mut self,
        task: &Task,
        here: Place,
        starting: Starting,
        text: &str,
    ) -> LiveWork {
        let mut from = self.log.now();
        let mut work = Work::new();
        match task {
            Task::User(user) => {
                work.words.note(task.clone(), "");
                let said = if starting.said.is_empty() {
                    // すぐ始まった依頼は、ここで記録する（この会話を通った前の依頼の取り消しかもしれない）。
                    let said = Said::text(user, text);
                    Some(vec![self.log.say(None, vec![here.clone()], said)])
                } else {
                    self.log.numbers(&starting.said)
                };
                work.lost = said.is_none();
                work.said = said.unwrap_or_default();
                from = work.said.iter().min().map_or(from, |first| first + 1);
            }
            Task::Answers(_) | Task::Resume => match self.works.get(&starting.work) {
                // 答えは、答えたときに足してある。
                Some(found) => work = found.clone(),
                None => {
                    work.lost = true;
                    if let Task::Answers(answers) = task {
                        work.words.answered(answers.clone());
                    }
                }
            },
            Task::OtherAgent(handed) => {
                let id = std::mem::take(&mut work.id);
                work = Work {
                    id,
                    ..(**handed).clone()
                };
                from = work.handed.unwrap_or(from);
            }
            Task::OwnNote | Task::App => {}
        }
        for place in std::iter::once(here).chain(starting.threads) {
            work.watch(place, from);
        }
        self.works.put(&work.id, work.clone());
        let refusals = self.refusals.get(&work.id).cloned().unwrap_or_default();
        self.refusals.put(&work.id, refusals.clone());
        LiveWork {
            work,
            log: self.log.clone(),
            refusals,
        }
    }

    /// 作業 `id` で、AI の判定が断った操作。
    #[cfg(test)]
    pub(crate) fn refusals(&self, id: &str) -> Arc<Mutex<Refusals>> {
        self.refusals.get(id).cloned().unwrap_or_default()
    }

    /// 作業 `work` の質問に人が答えた。回答を足した作業の ID を返します。作業を忘れていれば、答えたときに始まった
    /// 新しい作業にします。
    pub(crate) fn answered(
        &mut self,
        work: &str,
        places: Vec<Place>,
        answers: Vec<Answer>,
    ) -> String {
        let said = Said::Answers(answers.clone());
        let at = self.log.say(None, places.clone(), said);
        let mut work = self.works.get(work).cloned().unwrap_or_else(|| {
            let mut work = Work::new();
            for place in places {
                work.watch(place, at);
            }
            work
        });
        work.words.answered(answers);
        work.said.push(at);
        let id = work.id.clone();
        self.works.put(&id, work);
        id
    }

    /// 作業 `work` が、スレッド `place` に投稿 `post` を書いた。
    pub(crate) fn posted(&mut self, post: &str, work: &str, place: Place) {
        let Some(mut work) = self.works.get(work).cloned() else {
            return;
        };
        if work.words == UserWords::default() {
            return;
        }
        let now = self.log.now();
        work.handed = Some(now);
        work.watch(place, now);
        self.posted.put(post, work);
    }

    /// 投稿 `post` を書いた作業。たどれなければ空。
    pub(crate) fn writer(&self, post: &str) -> Work {
        self.posted.get(post).cloned().unwrap_or_default()
    }

    /// 作業 `work` が、投稿 `post` のカードを出した。
    pub(crate) fn asked(&mut self, post: &str, work: &str) {
        self.cards.put(post, work.to_owned());
    }

    /// 投稿 `post` のカードを出した作業の ID。分からなければ空。
    pub(crate) fn asker(&self, post: &str) -> String {
        self.cards.get(post).cloned().unwrap_or_default()
    }
}

/// 動いている作業が持つ、元の人の文と記録。
#[derive(Clone, Default)]
pub(crate) struct LiveWork {
    pub work: Work,
    pub log: HumanLog,
    /// この作業で AI の判定が断った操作。
    pub refusals: Arc<Mutex<Refusals>>,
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
        // 根拠の側にもう入っている文。
        let shown: Vec<u64> = words
            .added
            .iter()
            .flat_map(|added| &added.said)
            .chain(&self.work.said)
            .copied()
            .collect();
        // 削除された依頼は根拠から外す。禁止の文だったかもしれないので、取り消しの側には残す。
        let gone = |text: &str| format!("(the user deleted this earlier message) {text}");
        if self.log.any_deleted(&self.work.said) {
            words
                .later
                .extend(words.request.take().map(|text| gone(&text)));
        }
        let (deleted, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut words.added)
            .into_iter()
            .partition(|added| self.log.any_deleted(&added.said));
        words.added = kept;
        for added in deleted {
            hidden |= added.hidden();
            words.later.extend(added.own.map(|text| gone(&text)));
        }
        // 届いたか分からない依頼も、頼まれたとはみなさず、取り消しの側にだけ見せる。
        for added in words.added.extract_if(.., |added| added.unsure) {
            hidden |= added.hidden();
            words.later.extend(added.own);
        }
        for (_, said) in said.iter().filter(|(at, _)| !shown.contains(at)) {
            match said.shown(&shown) {
                Some(text) => words.later.push(text),
                None => hidden = true,
            }
        }
        let length: usize = words.later.iter().map(|text| text.chars().count()).sum();
        words.later_hidden = hidden || length > MAX_LATER_CHARS;
        words
    }
}
