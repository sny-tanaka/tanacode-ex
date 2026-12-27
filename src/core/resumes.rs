//! 利用枠の上限とアップデートで止まった作業の、続きの予約。

use super::{ChatItem, Core, post_clock};
use crate::{
    channel,
    l10n::L10n,
    scheduled::By,
    store::{self, NoticeKind},
};

pub(crate) fn usage_limit_notice(
    l: &L10n,
    resume: Option<u64>,
    resets_at: Option<u64>,
    now: u64,
) -> String {
    match (resume, resets_at.filter(|at| *at > now)) {
        (Some(at), _) => l
            .t("usage_limit_resume_at")
            .replace("{time}", &post_clock(at, now)),
        (None, Some(at)) => l
            .t("usage_limit_resets_at")
            .replace("{time}", &post_clock(at, now)),
        (None, None) => l.t("usage_limit_stopped"),
    }
}

impl Core {
    /// 利用枠の上限で止まった（アダプターが型で知らせた）。設定が入なら、枠が戻る時刻に再開の予約を入れ、
    /// 会話に「何時に再開するか」の知らせを出します。
    /// `now` はいまの時刻（UNIX 秒。テストでは決めた時刻を渡す）。
    pub(crate) fn usage_limit_hit(
        &mut self,
        index: usize,
        hit: &crate::usage_limit::LimitHit,
        now: u64,
    ) {
        let retries = self.agents[index].limit_retries;
        self.agents[index].limit_retries = retries.saturating_add(1);
        // 前に止まったときの予約は入れ直す（1 つのエージェントに 1 つだけ）。
        self.cancel_agent_resumes(index);
        let key = self.agents[index].key.clone();
        let prompt = self.l.t("usage_resume_prompt");
        let base = self
            .settings
            .usage_resume
            .then(|| crate::usage_resume::resume_at(hit.resets_at, retries, now))
            .flatten();
        let added = base.and_then(|base| {
            let origin = self.agents[index].work_origin();
            self.add_usage_resume(&key, &prompt, base, origin, now)
        });
        // 並べたあとの時刻（親子でずらしたもの）を知らせる。
        let at = added
            .and_then(|id| self.scheduled.get(&id))
            .map(|message| message.at);
        let text = usage_limit_notice(&self.l, at, hit.resets_at, now);
        let agent = &mut self.agents[index];
        agent.items.push(ChatItem::Notice {
            text,
            kind: NoticeKind::UsageLimit,
        });
        agent.limit_resume = Some(channel::WorkEnd::UsageLimit {
            at: now,
            resume_at: at,
        });
        self.schedule_checked = 0;
    }

    /// そのエージェントの、利用枠からの再開の予約を取り消します。
    pub(crate) fn cancel_agent_resumes(&mut self, index: usize) {
        // 止めていた受け箱を動かす（手がふさがっていれば、終わってから動く）。
        let key = self.agents[index].key.clone();
        self.resume_inbox |= self.cancel_usage_resumes(Some(&key));
    }

    /// アップデートのあとに続ける予約が、まだ送られていないか（時刻を過ぎて人に任せたものは数えない）。
    /// 途中で止まった作業を「続ける」予約も同じく先に送る（メンションは続きのあと）。
    pub(crate) fn update_resume_pending(&mut self, index: usize) -> bool {
        self.refresh_schedule_cache();
        self.scheduled_ahead(&self.agents[index].key, &[By::Update, By::Resume])
    }

    /// エージェントのターンが終わった。区切りで止まったか中止された（`stopped`）なら、アップデートのあとに続けるものとして控え、
    /// 止まらずに終えたなら外します。待ち合わせの外では何もしません。
    pub(crate) fn note_update_end(&mut self, index: usize, stopped: bool) {
        let Some(wait) = &mut self.update_wait else {
            return;
        };
        let key = self.agents[index].key.clone();
        if stopped {
            // 止まった時点で会話を残し、続きの予約を入れておく（閉じる途中で落ちても取り残さない）。
            if wait.note_stopped(&key) {
                self.save_agent(index);
                self.ensure_update_resume(&key);
            }
        } else {
            wait.note_ended(&key);
            self.drop_update_resume(&key);
        }
    }

    /// そのエージェントの、アップデートのあとに続ける予約（1 つだけ）。無ければ入れて、その ID を返します。
    /// 止まった時点で入れておくので、閉じる途中で落ちても、次に開いたときにこの予約で続けられる（遅れても送る）。
    pub(crate) fn ensure_update_resume(&mut self, key: &str) -> Option<String> {
        // 送らなかった（以前のバージョンで「時刻を過ぎていた」になった）ものは無いとみなし、新しく入れる。
        if let Some(message) = self.scheduled.list(Some(key)).into_iter().find(|message| {
            message.by == By::Update && message.state != crate::scheduled::State::Missed
        }) {
            return Some(message.id);
        }
        let now = store::now_secs();
        let message = self
            .scheduled
            .add(
                key,
                &self.l.t(self
                    .update_wait
                    .as_ref()
                    .map_or(crate::update_wait::AfterWait::Relaunch, |wait| wait.after)
                    .texts()
                    .resume_prompt),
                now + crate::update_wait::RESUME_AFTER_SECS,
                By::Update,
                now,
            )
            .ok()?;
        if let Some(index) = self.agent_index(key) {
            self.bind_resume(&message.id, self.agents[index].work_origin());
        }
        self.schedule_checked = 0;
        Some(message.id)
    }

    /// そのエージェントの、アップデートのあとに続ける予約を外します（止まらずに終えた・人が止めた・アーカイブした）。
    /// 外したら、続きを待って止めていた受け箱を動かします。
    pub(crate) fn drop_update_resume(&mut self, key: &str) {
        for message in self.scheduled.list(Some(key)) {
            if message.by == By::Update {
                self.scheduled.remove(&message.id);
                self.resume_inbox = true;
            }
        }
    }

    /// 受け箱の「許可しました」の知らせのうち、その許可がもう使われた（か期限が切れた）ものを外します。
    /// アップデートをやめて続けた走りなどで、知らせより先に許可を使ったとき、遅れて届いた知らせで
    /// モデルが同じ呼び出しをもう一度して、確認が出ないように（閉じる道で許可を戻したときと同じ扱い）。
    pub(crate) fn drop_used_grant_answers(&mut self, index: usize) {
        let agent = &mut self.agents[index];
        let before = agent.inbox.len();
        {
            let engine = agent
                .permissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            agent.inbox.retain(|delivery| {
                delivery
                    .grant
                    .as_ref()
                    .is_none_or(|detail| engine.has_grant(detail))
            });
        }
        if agent.inbox.len() != before {
            self.save_agent(index);
        }
    }
}
