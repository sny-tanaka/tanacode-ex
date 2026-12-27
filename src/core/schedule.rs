//! 予約のうち、作業を始めずに進められる処理。

use super::{Core, Effect};
use crate::core::InputEffect;
use crate::scheduled::{By, Message, Origin, OriginOf, State};
use std::collections::{HashMap, HashSet};

/// 予約の一覧で変わった物。画面は、この予約から作った文を捨てます。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScheduleChange {
    None,
    /// 全部を読み直した。
    All,
    /// 変わった予約の ID。
    Ids(HashSet<String>),
}

impl Core {
    /// 予約の一覧の控え（予約が変わったときだけ、変わった行を読み直す。変更の記録が残っていないときは全部）。
    /// 変わったら、画面に知らせます。
    pub(crate) fn refresh_schedule_cache(&mut self) {
        let change = self.read_schedule_changes();
        if change != ScheduleChange::None {
            self.effects
                .push(Effect::Input(InputEffect::ScheduleChanged(change)));
        }
    }

    fn read_schedule_changes(&mut self) -> ScheduleChange {
        let Some((revision, changed)) = self.scheduled.changes_since(self.schedule_cache.0) else {
            self.schedule_cache = (self.scheduled.revision(), self.scheduled.list(None));
            return ScheduleChange::All;
        };
        if changed.is_empty() {
            return ScheduleChange::None;
        }
        let ids: HashSet<String> = changed.into_iter().map(|(_, id)| id).collect();
        let cache = &mut self.schedule_cache.1;
        cache.retain(|message| !ids.contains(&message.id));
        cache.extend(ids.iter().filter_map(|id| self.scheduled.get(id)));
        cache.sort_by_key(|message| (message.at, message.created_at));
        self.schedule_cache.0 = revision;
        ScheduleChange::Ids(ids)
    }

    /// 予約した投稿の一覧の控えを、変わっていれば読み直します。
    pub(crate) fn refresh_schedule_post_cache(&mut self) {
        let revision = self.scheduled.post_revision();
        if self.schedule_post_cache.0 != revision {
            self.schedule_post_cache = (revision, self.scheduled.posts(None));
        }
    }

    /// 受け箱より先に送る予約（種類は `kinds`）が、まだ送られていないか（時刻を過ぎて人に任せたものは数えない）。予約の控えを見るので、
    /// 呼ぶ側が先に `refresh_schedule_cache` を呼ぶ。
    pub(crate) fn scheduled_ahead(&self, agent: &str, kinds: &[By]) -> bool {
        self.schedule_cache.1.iter().any(|message| {
            message.agent == agent && kinds.contains(&message.by) && message.state != State::Missed
        })
    }

    /// 利用枠からの再開を待っているエージェントと、その時刻（左の一覧の印）。`scheduled_ahead` と同じく控えを見ます。
    pub(crate) fn usage_resume_times(&self) -> HashMap<String, u64> {
        let mut times = HashMap::new();
        for message in &self.schedule_cache.1 {
            if message.by == By::UsageLimit && message.state != State::Missed {
                times
                    .entry(message.agent.clone())
                    .and_modify(|at: &mut u64| *at = (*at).min(message.at))
                    .or_insert(message.at);
            }
        }
        times
    }

    /// 利用枠からの再開の予約を取り消します（`agent` が `None` なら全員の分）。取り消した物があれば真を返します。
    pub(crate) fn cancel_usage_resumes(&mut self, agent: Option<&str>) -> bool {
        let mut cancelled = false;
        for message in self.scheduled.list(agent) {
            if message.by == By::UsageLimit {
                self.scheduled.remove(&message.id);
                cancelled = true;
            }
        }
        cancelled
    }

    /// 利用枠からの再開の予約を入れ、同じ時刻の予約と並べ直します。入れた予約の ID を返します。
    pub(crate) fn add_usage_resume(
        &mut self,
        agent: &str,
        prompt: &str,
        base: u64,
        origin: Origin,
        now: u64,
    ) -> Option<String> {
        let message = self
            .scheduled
            .add(agent, prompt, base, By::UsageLimit, now)
            .ok()?;
        self.bind_resume(&message.id, origin);
        self.usage_resume_seq += 1;
        self.usage_resume_bases
            .insert(message.id.clone(), (base, self.usage_resume_seq));
        self.arrange_usage_resumes(base, now);
        Some(message.id)
    }

    /// 同じ時刻（`base` から `RESUME_STAGGER_SECS` の幅の中）に再開する、時刻を待っている予約を、親（チャンネルマスター）を先に、
    /// `usage_resume::RESUME_STAGGER_SECS` ずつずらして並べ直します。並べる元の時刻と止まった順はメモリにだけ持ちます
    /// （開き直したあとに入れた予約は、開き直す前の予約と並べません）。
    fn arrange_usage_resumes(&mut self, base: u64, now: u64) {
        let waiting: Vec<Message> = self
            .scheduled
            .list(None)
            .into_iter()
            .filter(|message| message.by == By::UsageLimit && message.state == State::Waiting)
            .collect();
        self.usage_resume_bases
            .retain(|id, _| waiting.iter().any(|message| &message.id == id));
        // 幅 RESUME_STAGGER_SECS の中の時刻は同じとみなす（時刻の分からない上限で秒がずれても並べる）。
        // 並べ始めるのは、その中でいちばん遅い元の時刻（どの予約も自分の元の時刻より前に再開しない。遅れは最大 59 秒）。
        let group: Vec<(String, u32, u64, u64)> = waiting
            .iter()
            .filter_map(|message| {
                let (at, order) = *self.usage_resume_bases.get(&message.id)?;
                (at.abs_diff(base) < crate::usage_resume::RESUME_STAGGER_SECS).then(|| {
                    (
                        message.id.clone(),
                        self.resume_depth(&message.agent),
                        order,
                        at,
                    )
                })
            })
            .collect();
        let start = group.iter().map(|entry| entry.3).max().unwrap_or(base);
        let entries = group
            .into_iter()
            .map(|(id, depth, order, _)| (id, depth, order))
            .collect();
        for (id, at) in crate::usage_resume::arrange(start, entries) {
            if waiting
                .iter()
                .any(|message| message.id == id && message.at != at)
            {
                let _ = self.scheduled.reschedule(&id, at, now);
            }
        }
    }

    /// 再開を並べるときの親子の深さ。チャンネルのメンバー（マスターでない）は 1、マスターとチャンネルの無いエージェントは 0。
    fn resume_depth(&self, key: &str) -> u32 {
        let member = self.channels.iter().any(|channel| {
            channel.master != key && channel.members.iter().any(|member| member == key)
        });
        u32::from(member)
    }

    /// 再開の予約 `id` が続ける作業を、予約を入れたときに決めます。始まる前に別の作業が動いても変わりません。
    pub(crate) fn bind_resume(&mut self, id: &str, origin: Origin) {
        self.scheduled
            .set_origin(OriginOf::Message, id, Some(&origin));
        self.wakeup_origins.insert(id.to_owned(), origin);
    }

    /// エージェントが新しく予約した起こしに、そのときのきっかけの投稿を覚えます（予約が変わったときだけ見る）。
    /// 控えを見るので、先に読み直します。
    pub(crate) fn note_wakeup_origins(&mut self) {
        self.refresh_schedule_cache();
        let revision = self.schedule_cache.0;
        if revision == self.wakeup_revision {
            return;
        }
        // 前に合わせたあとに変わった予約だけを見る（変更の記録が残っていないときは全部）。控えに反映済みの変更までを見る。
        let changed: Option<HashSet<String>> = self
            .scheduled
            .changes_since(self.wakeup_revision)
            .map(|(_, changed)| {
                changed
                    .into_iter()
                    .filter(|(at, _)| *at <= revision)
                    .map(|(_, id)| id)
                    .collect()
            });
        self.wakeup_revision = revision;
        let messages = &self.schedule_cache.1;
        self.wakeup_origins.retain(|id, _| {
            changed
                .as_ref()
                .is_some_and(|changed| !changed.contains(id))
                || messages.iter().any(|message| &message.id == id)
        });
        for message in messages.iter().filter(|message| {
            message.by != By::User
                && changed
                    .as_ref()
                    .is_none_or(|changed| changed.contains(&message.id))
        }) {
            if self.wakeup_origins.contains_key(&message.id) {
                continue;
            }
            // 前の起動が保存した物を先に見る。止まった作業の続きは、その作業のきっかけを引き継ぐ（予約に書く前に閉じたときも、
            // 開き直したあとに人が「再開」を押したときも）。
            let saved = self
                .scheduled
                .origin(OriginOf::Message, &message.id)
                .or_else(|| {
                    matches!(message.by, By::Update | By::Resume)
                        .then(|| self.scheduled.origin(OriginOf::Agent, &message.agent))
                        .flatten()
                });
            if let Some(origin) = saved.or_else(|| {
                self.agents
                    .iter()
                    .find(|agent| agent.key == message.agent)
                    .map(crate::core::Agent::work_origin)
            }) {
                self.scheduled
                    .set_origin(OriginOf::Message, &message.id, Some(&origin));
                self.wakeup_origins.insert(message.id.clone(), origin);
            }
        }
    }

    /// このチャンネルに予約した投稿（時刻の順）。`thread` が `Some` ならその場所（`Some(None)` はチャンネル直下、
    /// `Some(Some(根))` はそのスレッド）だけ、`None` ならチャンネルとスレッドの全部です。
    /// スレッドの根が消えた予約は、投稿する先（チャンネル直下）のものとして数えます。
    pub(crate) fn channel_scheduled_posts(
        &mut self,
        index: usize,
        thread: Option<Option<&str>>,
    ) -> Vec<crate::scheduled::ScheduledPost> {
        self.refresh_schedule_post_cache();
        let channel = &self.channels[index].id;
        self.schedule_post_cache
            .1
            .iter()
            .filter(|post| {
                &post.channel == channel
                    && thread.is_none_or(|thread| {
                        self.scheduled_post_root(index, post).as_deref() == thread
                    })
            })
            .cloned()
            .collect()
    }
}
