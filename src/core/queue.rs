//! 順番待ちの依頼の見出しと、始まらない理由。Mac の入力欄の上の一覧と、スマホの会話の下の一覧で同じ物を使います。

use super::Core;
use crate::{icon_id::Icon, scheduled::By, steer::Place, store::Delivery};

/// いまの作業が終わるのを待っている理由の、文言の鍵。
const BUSY: &str = "queue_note_busy";

/// いまの作業を待つ依頼でも、次の切れ目で届くなら（`steers`）、その理由に替えます。
fn sooner(note: Option<&'static str>, steers: bool) -> Option<&'static str> {
    if steers && note == Some(BUSY) {
        return Some("queue_note_step");
    }
    note
}

/// 投稿から届いて順番を待つ依頼が、まだ始まらない理由（どのスレッドの分も答えられる形）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ThreadNote {
    note: Option<&'static str>,
    /// 次の切れ目で届く依頼の場所。
    next: Option<Place>,
}

impl ThreadNote {
    /// 根の投稿が `root` のスレッドに出す理由の、文言の鍵。
    pub(crate) fn at(&self, root: &str) -> Option<&'static str> {
        let here = matches!(&self.next, Some(Place::Thread { root: next, .. }) if next == root);
        sooner(self.note, here)
    }
}

/// 順番待ちの一覧の見出し。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueueHead {
    pub icon: Icon,
    pub title: String,
    /// 何を待っているか。
    pub note: Option<String>,
    /// 前の作業が失敗して止めていて、「始める」を出すなら、先頭の依頼の ID。
    pub start: Option<String>,
}

/// 待ち合わせの種類の印。入れ替えるもの（更新）はアップデートの印、入れ替えずに起動し直すものは読み込み直しの印。
pub(crate) fn wait_icon(after: crate::update_wait::AfterWait) -> Icon {
    match after {
        crate::update_wait::AfterWait::Relaunch | crate::update_wait::AfterWait::Quit => {
            Icon::Download
        }
        crate::update_wait::AfterWait::Restart => Icon::Reload,
    }
}

impl Core {
    /// エージェントの順番待ちの見出し。予約の控えを見るので、呼ぶ側が先に `refresh_schedule_cache` を呼びます。
    pub(crate) fn queue_head(&self, index: usize) -> QueueHead {
        self.queue_head_with(index, &self.thread_note(index))
    }

    /// `queue_head` と同じ見出しを、作ってある `thread_note` から作ります（次に届く依頼を選ぶのを 1 回で済ませる）。
    pub(crate) fn queue_head_with(&self, index: usize, waits: &ThreadNote) -> QueueHead {
        let agent = &self.agents[index];
        if self.update_holds() {
            let after = self.hold_after();
            return QueueHead {
                icon: wait_icon(after),
                title: self.l.t(after.texts().queue_title),
                note: None,
                start: None,
            };
        }
        let held = agent
            .inbox
            .iter()
            .filter_map(Delivery::typed)
            .find(|typed| typed.held)
            .map(|typed| typed.id.clone());
        let mut start = None;
        // 止めている人の依頼にだけ当たる理由（帯の答え待ち・前の失敗）は、`queue_note` の 2 つの組の間に入る。
        let note = if let Some(note) = self.queue_note_first(index) {
            Some(note)
        } else if agent.resume_offer {
            // 帯は、作業中は出ない。
            Some(if agent.busy {
                "queue_note_offer_later"
            } else {
                "queue_note_offer"
            })
        } else if held.is_some() {
            start = held;
            Some("queue_note_failed")
        } else if agent.waiting().any(|delivery| delivery.typed().is_some()) {
            sooner(waits.note, waits.next == Some(Place::Conversation))
        } else {
            // 届いたか分からない依頼だけなら、待っている物は無い。
            None
        };
        QueueHead {
            icon: Icon::ListView,
            title: self.l.t("queue_title"),
            note: note.map(|key| self.l.t(key)),
            start,
        }
    }

    /// 投稿から届いて順番を待つ依頼が、まだ始まらない理由の文の鍵。`root` は、順番待ちを出すスレッドの根の投稿。
    #[cfg(test)]
    pub(crate) fn queue_note(&self, index: usize, root: &str) -> Option<&'static str> {
        self.thread_note(index).at(root)
    }

    /// 投稿から届いて順番を待つ依頼が、まだ始まらない理由。人の 1 対 1 の依頼を止めていても（`Agent::holds_typed`）、
    /// 投稿の依頼は続けて始まるので、その理由は出しません。`queue_head` と同じく、予約の控えを先に新しくしておきます。
    pub(crate) fn thread_note(&self, index: usize) -> ThreadNote {
        if self.update_holds() {
            return ThreadNote::default();
        }
        let first = self.queue_note_first(index);
        ThreadNote {
            note: first.or_else(|| self.queue_note_last(index)),
            next: self.steer_next(index),
        }
    }

    /// どの依頼も始められない理由（worktree の用意・先に送る予約）。
    fn queue_note_first(&self, index: usize) -> Option<&'static str> {
        if self.preparing_worktrees.contains(&self.agents[index].key) {
            Some("queue_note_worktree")
        } else if self.scheduled_ahead(&self.agents[index].key, &[By::UsageLimit]) {
            Some("queue_note_usage")
        } else if self.scheduled_ahead(&self.agents[index].key, &[By::Update, By::Resume]) {
            Some("queue_note_resume")
        } else {
            None
        }
    }

    /// `queue_note_first` のほかの理由（前のアプリの片付け・始められない設定・いまの作業）。
    fn queue_note_last(&self, index: usize) -> Option<&'static str> {
        let agent = &self.agents[index];
        if (self.reaping)() {
            Some("queue_note_reaping")
        } else if self.stalled_inboxes.contains_key(&agent.key) {
            Some("queue_note_stalled")
        } else {
            agent.busy.then_some(BUSY)
        }
    }

    /// 今の作業を止めると、続けて始まる依頼があるか（止めている人の依頼は始まらない。許しのあとに始め直す `/名前` は、止めると
    /// 捨てる。`cancel_agent`）。`queue_head` と同じく、予約の控えを先に新しくしておきます。
    pub(crate) fn next_waits(&self, index: usize) -> bool {
        let agent = &self.agents[index];
        let held = agent.holds_typed();
        !self.inbox_held_now(index)
            // 渡している途中の依頼も、届く前に止めれば次の作業として始まる。
            && agent.waiting().any(|delivery| match delivery.typed() {
                Some(typed) => !held && typed.leaving.is_none(),
                None => delivery.skill.is_none(),
            })
    }
}
