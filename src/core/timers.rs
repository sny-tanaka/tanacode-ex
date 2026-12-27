//! 時刻で進む処理。予約、後で見る投稿の時刻、ステータスの変化、使っていない CLI を閉じること。

use super::{
    ChatItem, Core, NOTICE_TEXT_CHARS, NewPost, PostImages, Shown, first_line, post_clock,
};
use crate::{
    channel::Member,
    judge::Task,
    l10n::L10n,
    runtime::Request,
    scheduled::By,
    status::UserStatus,
    store::{self, NoticeKind},
    tools::truncate_chars,
};
use std::collections::HashSet;

/// 壁の時計（UNIX 秒）で決めた時刻を待つときの、いちばん長い待ち（予約・リマインダー・取り込み中の期限）。
/// 描き直しの待ちは起動してからの時計（Mac ではスリープの間に進まない）で数えるので、スリープをはさむと時刻より遅れます。
/// 時刻どおりに送ると約束した物だけは、待つ物がある間 1 分ごとに時計を見直して、スリープのあとの遅れを 1 分までにします。
pub(crate) const WALL_CLOCK_CHECK: u64 = 60;

/// 壁の時計で `left` 秒あとの時刻を待つ描き直しの間（1 秒から `WALL_CLOCK_CHECK` まで）。
pub(crate) fn wall_clock_wait(left: u64) -> std::time::Duration {
    std::time::Duration::from_secs(left.clamp(1, WALL_CLOCK_CHECK))
}

/// 最後に使った時刻（`last_active`、UNIX 秒）から、使わずに CLI を閉じる時刻。`minutes` が 0 なら閉じない（`None`）。
pub(crate) fn idle_deadline(last_active: u64, minutes: u32) -> Option<u64> {
    (minutes > 0).then(|| last_active.saturating_add(u64::from(minutes) * 60))
}

/// 使わない時間で閉じるかを決めるための、エージェント 1 人の事実。
#[derive(Clone, Copy, Debug)]
pub(crate) struct IdleFacts {
    /// 立ち上げたままの CLI が置き場にある。
    pub open: bool,
    /// 作業中。
    pub busy: bool,
    /// 人の答え（確認・質問・ブラウザでの操作）を待っている。
    pub waiting: bool,
    /// 動いている裏のコマンドの数。
    pub background: usize,
    /// 依頼の外のターン（スマホ・claude.ai から来た依頼）の途中。
    pub foreign_turn: bool,
    /// 最後に依頼を始めた・終えた時刻（UNIX 秒）。
    pub last_active: u64,
}

/// 使わない時間で閉じる見回りの、エージェント 1 人ぶんの決め。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdleStep {
    /// 何もしない（CLI が無い・作業中・確認待ち・閉じない設定）。
    Keep,
    /// 裏の作業が動いている。閉じずに、最後に使った時刻を今にする（終わってから数え直す）。
    Restart,
    /// 閉じる（オフラインにする）。
    Close,
    /// この時刻（UNIX 秒）に閉じる。それまで待つ。
    WakeAt(u64),
}

/// `minutes` は設定の分数（0 は閉じない）、`secs` は今の UNIX 秒。
pub(crate) fn idle_step(facts: IdleFacts, minutes: u32, secs: u64) -> IdleStep {
    if !facts.open || facts.busy || facts.waiting {
        return IdleStep::Keep;
    }
    // 裏の作業とスマホ・claude.ai から来た依頼のターンの間は閉じず、終わってから数え直す。
    if facts.background > 0 || facts.foreign_turn {
        return IdleStep::Restart;
    }
    match idle_deadline(facts.last_active, minutes) {
        None => IdleStep::Keep,
        Some(due) if due <= secs => IdleStep::Close,
        Some(due) => IdleStep::WakeAt(due),
    }
}

/// 裏のコマンドの知らせで起こす依頼（`TanacodeApp::background_wake` が組む）。
pub(crate) struct BackgroundWake {
    /// 知らせが全部、1 つの作業が始めたコマンドの終わりなら、その作業の ID。
    work: Option<String>,
    /// この起動の作業から取り出した知らせ（始められなかったら `Background::put_back` で戻す）。
    taken: Vec<crate::background::News>,
    /// まとめて届ける、前の起動が残した知らせ（予約の ID。始められたら消す）。
    left: Vec<String>,
    /// 会話に出す知らせ（画面の言葉）。
    pub item: ChatItem,
    /// モデルに渡す依頼（英語の知らせ）。
    prompt: String,
    /// 題を付けるときに使う文（画面の言葉）。
    title: String,
}

/// 裏のコマンドの知らせの、画面に出す文。作業ごとに、種類・id・名前と、出した行・終わり方・出力の終わりを、画面の
/// 言葉の文言で組みます（モデルに渡す英語 `News::model_text` とは分ける）。名前と出力の行は原文のまま。以前のバージョンがテキストで
/// 書いた知らせは、以前のバージョンの物と断ってそのまま出します。
pub(crate) fn background_news_text(l: &L10n, items: &[crate::background::Stored]) -> String {
    use crate::background::{JobKind, NewsEnd, Stored};
    let mut parts = Vec::new();
    for item in items {
        let news = match item {
            Stored::News(news) => news,
            Stored::Legacy(text) => {
                parts.push(format!("{}\n{text}", l.t("background_news_legacy")));
                continue;
            }
        };
        let kind = l.t(match news.kind {
            JobKind::Command => "background_kind_command",
            JobKind::Monitor => "background_kind_monitor",
        });
        let fill = |text: String| {
            text.replace("{kind}", &kind)
                .replace("{id}", &news.id)
                .replace("{label}", &news.label)
        };
        let lines = |text: &mut String, lines: &[String]| {
            for line in lines {
                text.push_str("\n  ");
                text.push_str(line);
            }
        };
        if !news.lines.is_empty() || news.omitted > 0 {
            let mut text = fill(l.t("background_news_printed"));
            lines(&mut text, &news.lines);
            if news.omitted > 0 {
                text.push_str("\n  ");
                text.push_str(
                    &l.t("background_news_omitted")
                        .replace("{count}", &news.omitted.to_string())
                        .replace("{tool}", crate::background::OUTPUT_TOOL),
                );
            }
            parts.push(text);
        }
        if let Some(end) = &news.end {
            let how = match end {
                NewsEnd::Exited(Some(code)) => l
                    .t("background_end_exited")
                    .replace("{code}", &code.to_string()),
                NewsEnd::Exited(None) => l.t("background_end_signal"),
                NewsEnd::Stopped => l.t("background_end_stopped"),
                NewsEnd::Deadline => l.t("background_end_deadline"),
                NewsEnd::AppClosed => l.t("background_end_app_closed"),
                NewsEnd::Failed(error) => l.t("background_end_failed").replace("{error}", error),
            };
            let mut text = fill(l.t("background_news_ended")).replace("{end}", &how);
            if !news.tail.is_empty() {
                text.push('\n');
                text.push_str(&l.t("background_news_tail"));
                lines(&mut text, &news.tail);
            }
            parts.push(text);
        }
    }
    parts.join("\n")
}

/// 右下の知らせの文を、`NOTICE_TEXT_CHARS` に収まるよう組みます。`template` の `{text}` に入れる本文（1 行目）を
/// 先に短く切るので、本文が長くても、そのあとの結論（「投稿していません」など）は切れずに残ります。
pub(crate) fn fit_notice(template: &str, text: &str) -> String {
    let frame = template.replace("{text}", "").chars().count();
    let room = NOTICE_TEXT_CHARS.saturating_sub(frame).max(1);
    template.replace("{text}", &truncate_chars(first_line(text), room))
}

impl Core {
    /// ステータスの変化を反映します。取り込み中の終わりが来たらアクティブに戻し、
    /// アクティブでなくなったら動いているエージェントに印を付け、アクティブに戻ったら印のあるエージェントに報告させます。
    /// エージェントが `set_user_status` で変えたときも、ここで拾います。
    pub(crate) fn sync_status(&mut self, shown: &Shown) {
        let secs = store::now_secs();
        let changed = self.status_changed(secs);
        // 取り込み中に終わりがあれば、その時刻に描き直して戻す（毎秒の見回りはしない）。
        if let Some(until) = self.presence.until() {
            self.wake_after(wall_clock_wait(until.saturating_sub(secs)));
        }
        let Some(status) = changed else {
            return;
        };
        if status != UserStatus::Active {
            for agent in &mut self.agents {
                agent.stepped_out |= agent.busy;
            }
            return;
        }
        for index in 0..self.agents.len() {
            if !std::mem::take(&mut self.agents[index].stepped_out) {
                continue;
            }
            // チャンネルのエージェントは、保留したことと決めたことを概要の「あなたへの依頼」に集めている。
            if self.agent_role(index) != crate::mcp_tools::AgentRole::Solo {
                continue;
            }
            if self.agents[index].busy {
                self.agents[index].report_pending = true;
            } else {
                self.report_back(index, shown);
            }
        }
    }

    /// 予約の見回りの中身（`secs` は今の時刻。テストは時刻を渡して、開き直したときの遅れを確かめる）。
    pub(crate) fn schedule_tick_at(&mut self, shown: &Shown, secs: u64) {
        if secs == self.schedule_checked {
            return;
        }
        self.schedule_checked = secs;
        self.note_wakeup_origins();
        for message in self.scheduled.tick(secs) {
            if matches!(message.by, By::UsageLimit | By::Update | By::Resume) {
                // 再開を待たなくなったので、止めていた受け箱を動かす。
                self.resume_inbox = true;
            }
            if let Some(index) = self
                .agents
                .iter()
                .position(|agent| agent.key == message.agent)
            {
                // 裏のコマンドの知らせの本文は、モデルに向けた決まった頭で始まるので、字は出さない。
                let text = if message.by == By::Background {
                    self.l
                        .t("background_missed_notice")
                        .replace("{time}", &post_clock(message.at, secs))
                } else {
                    self.l
                        .t("schedule_missed_notice")
                        .replace("{time}", &post_clock(message.at, secs))
                        .replace("{text}", &truncate_chars(first_line(&message.text), 60))
                };
                let agent = &mut self.agents[index];
                agent.items.push(ChatItem::Notice {
                    text: text.clone(),
                    kind: NoticeKind::ScheduleMissed,
                });
                agent.unread = shown.conversation.as_ref() != Some(&agent.key);
                self.save_agent(index);
            }
        }
        // この見回りで始められなかったエージェント（同じ見回りで、ほかの予約でも試し直さない）。
        let mut refused: HashSet<usize> = HashSet::new();
        for message in self.scheduled.sending() {
            // アップデートの区切りを待つ間は、新しい作業を始めない（閉じる前に始めて、また止めることになる）。
            if self.update_holds() {
                break;
            }
            let Some(index) = self
                .agents
                .iter()
                .position(|agent| agent.key == message.agent)
            else {
                self.scheduled.remove(&message.id);
                continue;
            };
            if self.agents[index].archived || self.agents[index].busy || refused.contains(&index) {
                continue;
            }
            // 裏のコマンドの知らせは、そのエージェントのまだ届けていない知らせを 1 回にまとめて起こす。アップデートの
            // あとに続ける予約がまだ送られていないエージェントは、続きを先に送る（続きのターンが 1 回だけの許可を使う
            // 順を崩さない。閉じたので止めた知らせは、続きのあとに届く）。
            // 前に落ちたアプリが残した CLI を止め終えるまでも、裏の知らせで起こさない（同じ会話の CLI が 2 つ立たないように。
            // 続きと同じ決め）。
            if message.by == By::Background {
                if self.update_resume_pending(index) || (self.reaping)() {
                    continue;
                }
                if !self.wake_for_background(index, &message.id, shown) {
                    refused.insert(index);
                }
                continue;
            }
            // 前に落ちたアプリが残した CLI を止め終えるまでは、続きを送らない（同じ会話の CLI が 2 つ立たないように）。
            if matches!(message.by, By::Update | By::Resume) && (self.reaping)() {
                continue;
            }
            if message.by == By::Update {
                self.restore_update_grants(index, &message.id);
            }
            // 人が入れた予約は、入れたときに拾った `@サーバー:URI` を依頼に渡す（エージェントの予約は字のまま）。
            if message.by == By::User {
                self.agents[index].mentioned_resources = self.scheduled.resources(&message.id);
            }
            let item = match message.by {
                By::Agent => ChatItem::Mention {
                    header: self.l.t("schedule_wakeup_header"),
                    text: message.text.clone(),
                    post: None,
                },
                By::UsageLimit => ChatItem::Mention {
                    header: self.l.t("usage_resume_header"),
                    text: message.text.clone(),
                    post: None,
                },
                By::Resume => ChatItem::Mention {
                    header: self.l.t("interrupted_resume_header"),
                    text: message.text.clone(),
                    post: None,
                },
                By::Update => ChatItem::Mention {
                    header: self.l.t("update_resume_header"),
                    text: message.text.clone(),
                    post: None,
                },
                // 上の `wake_for_background` が受け持つので、ここへは来ない（来ても同じ見え方にする）。
                By::Background => ChatItem::Mention {
                    header: self.l.t("background_wake_header"),
                    text: background_news_text(
                        &self.l,
                        &[crate::background::Stored::decode(&message.text)],
                    ),
                    post: None,
                },
                By::User => ChatItem::User(message.text.clone()),
            };
            // アプリが入れた再開の文は、渡らなくても控えない（止まるたびに積まれる。元の依頼は控えに残る）。
            self.agents[index].passing =
                matches!(message.by, By::UsageLimit | By::Update | By::Resume);
            let mut request = Request::Prompt(message.prompt());
            let quotes = super::texts::closed_quote(message.quote.as_ref());
            self.open_request(index, &mut request, quotes);
            let task = match message.by {
                By::User => Task::User(self.scheduled.parts(&message.id)),
                By::Agent => Task::OwnNote,
                By::UsageLimit | By::Update | By::Resume => Task::Resume,
                By::Background => Task::App,
            };
            if task == Task::Resume
                && let Some(origin) = self.wakeup_origins.get(&message.id)
            {
                self.agents[index].starting.work.clone_from(&origin.work);
            }
            let started = self.start_run(index, item, request, &message.text, task, shown);
            match started {
                Ok(()) => {
                    self.mark_run_quote(index, message.quote.clone());
                    // 予約した依頼は 1 つの作業として進め、途中では何も届けない。
                    self.agents[index].steer_place = None;
                    // 始められたので予約から消す（始める前に消すと、始められなかったときに本文を失う）。
                    self.scheduled.remove(&message.id);
                    if matches!(message.by, By::UsageLimit | By::Update | By::Resume) {
                        // 再開の予約が待つ状態から外れた。止めていた受け箱は、手が空いてから動く。
                        self.resume_inbox = true;
                        // 続きのあとに回した裏の知らせを、見回り直す。
                        self.rewake_held_news(index);
                    }
                    if message.by != By::User {
                        // 起こしと利用枠からの再開は、予約したときのきっかけの投稿を引き継ぐ（カードをそのスレッドに出す）。
                        self.take_wakeup_origin(index, &message.id);
                    }
                }
                Err(reason) if matches!(message.by, By::UsageLimit | By::Update | By::Resume) => {
                    // アプリが入れた再開の予約は、残すと受け箱を止め続けるので前からの動きのまま外し、止めていた受け箱を
                    // 動かす（本文はアプリの決まった文なので、外しても失わない）。
                    self.scheduled.remove(&message.id);
                    self.resume_inbox = true;
                    self.note_start_refused(index, reason);
                    refused.insert(index);
                }
                Err(reason) => {
                    // 人とエージェントの予約は、始められなかったら（worktree を用意している途中など）予約から消さずに
                    // 残し、次の見回りで送り直す（本文を失わない）。
                    self.note_start_refused(index, reason);
                    refused.insert(index);
                }
            }
            self.save_agent(index);
        }
        self.scheduled_posts_tick(secs, shown);
        self.saved_tick(secs);
        // アーカイブしたチャンネルの過ぎた予約で、次の見回りが過去にならないよう外す（戻すまで描き直さない）。
        if let Some(next) = self.next_schedule_at(secs) {
            self.wake_after(wall_clock_wait(next.saturating_sub(secs)));
        }
    }

    /// 次に予約を見回る時刻。待っている物の時刻に加えて、「送る」のまま残した物も取り残さないようにします。
    /// - 作業中で手が空くのを待つ・続きの予約を先に送る・worktree の用意を待つ物は、手が空いた・続きを送った・用意が
    ///   できた出来事で見回り直します（`rewake_held_news`）。毎秒の見回りにしないよう、ここでは数えません。
    /// - 前に落ちたアプリの CLI を止め終えるのを待つ物（`reaping`）は、止め終えたことが届かないので、止めている間
    ///   （起動の直後だけ）は、いま送れる物として数えて見回ります。
    ///
    /// アーカイブしたエージェントの物は、戻すまで数えません（過ぎた時刻で見回り続けない）。
    pub(crate) fn next_schedule_at(&self, secs: u64) -> Option<u64> {
        let open = self.open_channels();
        let waiting = self.scheduled.next_at(|channel| open.contains(channel));
        let held = ((self.reaping)()
            && self.scheduled.sending().into_iter().any(|message| {
                self.agents
                    .iter()
                    .any(|agent| agent.key == message.agent && !agent.archived)
            }))
        .then_some(secs);
        waiting.into_iter().chain(held).min()
    }

    /// しばらく使っていない（`Settings::live_idle_minutes`）エージェントの、立ち上げたままの CLI を閉じます（オフラインに
    /// する）。次のメンションや依頼で、`--resume` で起こし直して続きから答えます。`secs` は今の UNIX 秒。
    /// 次に閉じる時刻に描き直しを頼み、手が空いている間も時刻どおりに閉じます。
    pub(crate) fn close_idle_lives(&mut self, secs: u64) {
        let minutes = self.settings.live_idle_minutes;
        let mut next: Option<u64> = None;
        for index in 0..self.agents.len() {
            let background = self.background.running_count(&self.agents[index].key);
            let agent = &self.agents[index];
            let step = idle_step(
                IdleFacts {
                    open: agent.live.is_open(),
                    busy: agent.busy,
                    waiting: agent.waits_for_human(),
                    background,
                    foreign_turn: agent.live.in_foreign_turn(),
                    last_active: agent.last_active,
                },
                minutes,
                secs,
            );
            match step {
                IdleStep::Keep => {}
                // 裏の作業が動いている間は閉じず（終わりの知らせを失わないため）、終わってから数え直す。
                IdleStep::Restart if agent.last_active == secs => {}
                IdleStep::Restart => self.agents[index].last_active = secs,
                IdleStep::Close => {
                    crate::provider::close_live(&agent.live, crate::provider::CloseCause::Idle);
                    // しばらく使わずにオフラインになったら、MCP のサーバーも止める（次の依頼でまたつなぐ）。
                    self.agents[index].stop_mcp();
                }
                IdleStep::WakeAt(due) => next = Some(next.map_or(due, |next| next.min(due))),
            }
        }
        // 閉じる時刻は壁の時計で決めるので、スリープのあとに遅れないよう時計の見直し（`WALL_CLOCK_CHECK`）を通す。
        if let Some(next) = next {
            self.wake_after(wall_clock_wait(next.saturating_sub(secs)));
        }
    }

    /// 裏のコマンドの知らせ（`By::Background`）で、手の空いたエージェントを起こします（予約の「手が空くのを待って送る」
    /// と同じ道。オフラインなら `start_run` がオンラインに戻す）。この起動の作業がまだ届けていない知らせ
    /// （`Background::take`）と、前の起動が残した知らせを 1 つの依頼にまとめ、どれも予約から消します（二重に起こさない）。
    /// 知らせはエージェントへの知らせとして会話に出し（文は型から画面の言葉で組む）、予約したときのきっかけの投稿を
    /// 引き継ぎます（チャンネルのメンバーならカードをそのスレッドに出す。エージェントの起こしと同じ）。始められなかったら
    /// 予約に戻し（消さない・届けた印を付けない）、`false` を返します。
    pub(crate) fn wake_for_background(&mut self, index: usize, id: &str, shown: &Shown) -> bool {
        // ターンの区切りか次の依頼で、もう届けた。
        if self.scheduled.get(id).is_none() {
            return true;
        }
        let Some(wake) = self.background_wake(index) else {
            return true;
        };
        let BackgroundWake {
            taken,
            left,
            item,
            prompt,
            title,
            work,
        } = wake;
        // コマンドを始めた作業の続きなら、その作業の元の依頼と、カードを出すスレッドを引き継ぐ。
        let task = match work {
            Some(work) => {
                if let Some(origin) = self.works.origin(&work).cloned() {
                    self.wakeup_origins.insert(id.to_owned(), origin);
                }
                self.agents[index].starting.work = work;
                Task::Resume
            }
            None => Task::App,
        };
        match self.start_run(index, item, Request::Prompt(prompt), &title, task, shown) {
            Ok(()) => {
                for message in &left {
                    self.scheduled.remove(message);
                }
                self.take_wakeup_origin(index, id);
                self.save_agent(index);
                true
            }
            Err(reason) => {
                let key = self.agents[index].key.clone();
                self.background.put_back(&key, taken);
                self.note_start_refused(index, reason);
                false
            }
        }
    }

    /// 裏のコマンドの知らせで起こす依頼を組みます（[`Self::wake_for_background`] の中身。この起動の作業の知らせは
    /// 取り出す）。届ける物が無ければ `None`。
    pub(crate) fn background_wake(&mut self, index: usize) -> Option<BackgroundWake> {
        use crate::background::Stored;
        use crate::scheduled::State;
        let key = self.agents[index].key.clone();
        let taken = self.background.take(&key);
        // この起動の作業の知らせは `take` が予約から消した。残るのは前の起動が残した物と、もう無い作業の物。
        let left: Vec<crate::scheduled::Message> = self
            .scheduled
            .list(Some(&key))
            .into_iter()
            .filter(|message| message.by == By::Background && message.state == State::Sending)
            .collect();
        if taken.is_empty() && left.is_empty() {
            return None;
        }
        let mut items: Vec<Stored> = taken.iter().cloned().map(Stored::News).collect();
        items.extend(left.iter().map(|message| Stored::decode(&message.text)));
        let title = background_news_text(&self.l, &items);
        let work = left
            .is_empty()
            .then(|| self.background.work_of(&taken))
            .flatten();
        Some(BackgroundWake {
            work,
            taken,
            left: left.into_iter().map(|message| message.id).collect(),
            item: ChatItem::Mention {
                header: self.l.t("background_wake_header"),
                text: title.clone(),
                post: None,
            },
            prompt: crate::scheduled::background_text(&crate::background::model_items(&items)),
            title,
        })
    }

    /// 予約で起こす依頼を始められなかった。わけを会話に、わけごとに 1 度だけ出します（予約は残して見回りごとに送り
    /// 直すので、始められるまで同じわけを重ねない。わけが変われば新しいわけを出す。始められたら `start_run` が印を外す）。
    pub(crate) fn note_start_refused(&mut self, index: usize, reason: &'static str) {
        if self
            .schedule_refused
            .insert((self.agents[index].key.clone(), reason))
        {
            let text = self.l.t(reason);
            self.agents[index].items.push(ChatItem::Notice {
                text,
                kind: NoticeKind::Error,
            });
            self.save_agent(index);
        }
    }

    /// 予約 `id` で始めた作業に、予約したときのきっかけの投稿を引き継がせます。投稿かチャンネルがもう無ければ引き継がず、
    /// 1 対 1 の作業と同じく会話にカードを出します。
    pub(crate) fn take_wakeup_origin(&mut self, index: usize, id: &str) {
        let origin = self.wakeup_origins.remove(id).filter(|origin| {
            let (channel, post) = &origin.post;
            self.channels
                .iter()
                .any(|held| held.id == *channel && held.root_of(post).is_some())
        });
        let agent = &mut self.agents[index];
        (agent.origin_post, agent.origin_bundle) = match origin {
            Some(origin) => (Some(origin.post), origin.bundle),
            None => (None, Vec::new()),
        };
        self.save_origin(index);
    }

    /// 予約した投稿の時刻を見回り、時刻になったものを人の名前で投稿します（メンションした相手にも届ける）。
    /// 遅れて気づいたものは投稿せず、右下の知らせで知らせて、入力欄の上の一覧で選ばせます（エージェントへの予約と
    /// 同じ決まり）。アーカイブしたチャンネル（一覧に無い）の分は待たせ、戻したときに遅れを見ます。
    pub(crate) fn scheduled_posts_tick(&mut self, secs: u64, shown: &Shown) {
        let open = self.open_channels();
        for post in self
            .scheduled
            .tick_posts(secs, |channel| open.contains(channel))
        {
            let Some(index) = self.channel_index(&post.channel) else {
                continue;
            };
            let root = self.scheduled_post_root(index, &post);
            let place = self.place_of(index, root.as_deref());
            let text = fit_notice(
                &self
                    .l
                    .t("schedule_post_missed_notice")
                    .replace("{time}", &post_clock(post.at, secs)),
                &post.text,
            );
            let notice = self.new_notice(
                index,
                (root, place),
                &Member::User,
                &text,
                crate::notice::NotificationKind::ScheduleMissed,
            );
            self.push_notice(notice);
        }
        for post in self.scheduled.due_posts() {
            let Some(index) = self
                .channel_index(&post.channel)
                .filter(|_| open.contains(&post.channel))
            else {
                // 投稿する前にアーカイブした。戻したときに遅れを見るよう、時刻を待つものに戻す。
                self.scheduled.wait_post(&post.id);
                continue;
            };
            let parts = self.scheduled.post_parts(&post.id);
            self.scheduled.remove_post(&post.id);
            // スレッドの根が消えていたら、チャンネル直下に投稿する。
            let parent = self.scheduled_post_root(index, &post);
            self.publish_with_images(
                index,
                Member::User,
                NewPost {
                    text: post.text,
                    parts,
                    parent,
                    images: PostImages::Saved(post.images),
                    files: Vec::new(),
                    quote: post.quote,
                },
                shown,
            );
        }
    }

    /// 予約した投稿の行き先のスレッドの根。根が消えていればチャンネル直下（`None`）。
    pub(crate) fn scheduled_post_root(
        &self,
        index: usize,
        post: &crate::scheduled::ScheduledPost,
    ) -> Option<String> {
        post.parent
            .clone()
            .filter(|root| self.channels[index].find_any(root).is_some())
    }

    /// 知らせる時刻が来た「後で見る」投稿を、右下の知らせで知らせます（ほかのアプリを見ていれば OS の通知も。
    /// `push_notice` の決まり）。アーカイブ中（「元に戻す」の間も）のチャンネルの物は、知らせたことにせず残し、戻した
    /// あとの見回りで知らせます（予約した投稿と同じく `open_channels` で決める）。投稿が消えていたら知らせず、
    /// 知らせたことにだけします。次の時刻に描き直しを頼みます（何もしていなくても時刻に知らせる。待ちは予約の側と
    /// 同じく 1〜60 秒）。
    pub(crate) fn saved_tick(&mut self, secs: u64) {
        let open = self.open_channels();
        // 知らせる物が無ければ書き換えない（書き換えると、公開する分を作り直す）。
        let next = self.saved.next_remind(|channel| open.contains(channel));
        let due = if next.is_some_and(|at| at <= secs) {
            self.saved.take_due(secs, |channel| open.contains(channel))
        } else {
            Vec::new()
        };
        if !due.is_empty() {
            self.save_saved();
        }
        for item in due {
            let Some(index) = self
                .channel_index(&item.channel)
                .filter(|&index| !self.channels[index].archived)
            else {
                continue;
            };
            let Some(post) = self.channels[index]
                .find_any(&item.post)
                .filter(|post| !post.deleted())
                .map(std::borrow::Cow::into_owned)
            else {
                continue;
            };
            let root = post.parent.clone();
            let place = self.place_of(index, root.as_deref());
            let mut notice = self.new_notice(
                index,
                (root, place),
                &post.author,
                &post.text,
                crate::notice::NotificationKind::Reminder,
            );
            notice.post = Some(post.id.clone());
            self.push_notice(notice);
        }
        if let Some(at) = self.saved.next_remind(|channel| open.contains(channel)) {
            self.wake_after(wall_clock_wait(at.saturating_sub(secs)));
        }
    }

    /// 持ち越した 1 回だけの許可を、続きを送る前にそのエージェントの Permission Engine へ戻します（期限を超えたものは戻さない）。
    /// 戻した許可に当たる「許可しました」の知らせが受け箱に残っていれば取り除く（遅れて届くと、モデルが同じ呼び出しを
    /// もう一度して、許可がもう使われたあとの確認が出るため）。
    pub(crate) fn restore_update_grants(&mut self, index: usize, id: &str) {
        let grants =
            crate::update_wait::grants_from_json(&self.scheduled.grants(id), store::now_secs());
        if grants.is_empty() {
            return;
        }
        let agent = &mut self.agents[index];
        {
            let mut engine = agent
                .permissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (detail, age) in &grants {
                engine.restore_grant(detail.clone(), *age);
            }
        }
        for (detail, _) in &grants {
            if let Some(position) = agent
                .inbox
                .iter()
                .position(|delivery| delivery.grant.as_ref() == Some(detail))
            {
                agent.inbox.remove(position);
            }
        }
        self.save_agent(index);
    }
}
