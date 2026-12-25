//! 最適化圧縮（tanacode の optimized compaction を移したもの）。
//!
//! 会話を要約にせず、会話を消して、エージェントのメモから再開します。流れは `runtime::run_session` が動かします。
//! 1. 仕上げ: 続きに要ることを、メモに書かせる（`handoff_text`）。このターンはメモのツールだけを渡します。
//! 2. 切り替え: 会話（`Message` の並び）を、再開の文 1 つに置き換える。Claude Code なら Provider 側の会話も捨てる。
//! 3. 再開: 再開の文（`resume_text`。決定事項と「いまの状態」のカードの本文、ほかのリストの名前と進み具合、
//!    ターンの途中で止めたなら止めた場所）を最初の発言として、エージェントを動かす。続けるか待つかは、メモで決めさせる。
//!
//! 仕上げでメモを 1 度も書き換えなかったら、会話は消しません（tanacode の not-used）。
//! 仕上げのターンがコンテキストの超過で断られたら、メモが古いかもしれないと書き添えて切り替えます。ほかの失敗では会話を
//! 残します。ボタンで始めたときは、最終更新なしで切り替えるかをユーザーに選んでもらいます（`runtime::Request::Reset`）。
//!
//! 自動で始める大きさは、コンテキストの割合で選びます（40 / 60 / 80%、既定 80%、切ることもできる）。
//! ターンの終わりに超えていれば仕上げを始め、1 つのターンが長いときは、ツールの切れ目で 10 ポイント上（90% まで）を超えたら止めます。
//! コンテキストの量は、会話・システムプロンプト・ツールの定義の文字から見積もります（`estimate_tokens`）。

use crate::memo::{self, Kind, List};
use crate::runtime::Message;
use std::{
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) const HANDOFF_TAG: &str = "tanacode-handoff";
pub(crate) const RESUME_TAG: &str = "tanacode-resume";

/// 自動で始める大きさの選択肢（コンテキストの割合）。0 は切る。
pub(crate) const AUTO_PERCENTS: [u8; 4] = [0, 40, 60, 80];
pub(crate) const DEFAULT_AUTO_PERCENT: u8 = 80;
/// ターンの途中で止める大きさは、設定より 10 ポイント上（90% まで）。
const MID_TURN_MARGIN: u8 = 10;
const MID_TURN_MAX: u8 = 90;

/// 再開の文の長さの上限（全体・カード）と、カード 1 枚の本文の上限。
const RESUME_MAX_CHARS: usize = 40_000;
const CARDS_CHARS: usize = 24_000;
const CARD_BODY_CHARS: usize = 4_000;
/// 仕上げの頼みで、1 枚のカードをこの長さまでにして、超えるなら分けるよう伝える。
const HANDOFF_CARD_CHARS: usize = 3_000;
const STOPPED_TEXT_CHARS: usize = 1_000;
const STOPPED_TOOLS: usize = 5;
/// 再開の文に持ち越す、今の作業のきっかけの長さの上限。
const REQUEST_CHARS: usize = 3_000;
/// 再開の文に持ち越す、作業の途中で届いた依頼の長さの上限（合わせて）。
const ADDED_CHARS: usize = 6_000;

/// 圧縮の設定。`window` はモデルのコンテキストの大きさ（トークン）、`auto_percent` は自動で始める割合（0 で切る）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Config {
    pub window: usize,
    pub auto_percent: u8,
}

impl Config {
    /// ターンの終わりに仕上げを始める量（トークン）。切っていれば `None`。
    pub(crate) fn turn_end_limit(&self) -> Option<usize> {
        (self.auto_percent > 0).then(|| self.window * self.auto_percent as usize / 100)
    }

    /// ターンの途中でツールの切れ目に止める量（トークン）。
    pub(crate) fn mid_turn_limit(&self) -> Option<usize> {
        (self.auto_percent > 0).then(|| {
            let percent = (self.auto_percent + MID_TURN_MARGIN).min(MID_TURN_MAX);
            self.window * percent as usize / 100
        })
    }

    pub(crate) fn percent_of(&self, tokens: usize) -> usize {
        (tokens * 100).checked_div(self.window).unwrap_or(0)
    }
}

/// 接続先ごとの、コンテキストの大きさの既定（トークン）。
/// モデルの大きさを接続先から読めないとき（読む前を含む）にだけ使います。読み方は `context_window`。
/// Claude Code は、自動圧縮の既定の大きさ（400K）を、最初の返事で CLI が知らせるまでの仮の値にします。
pub(crate) fn default_window(kind: crate::ProviderKind) -> usize {
    use crate::ProviderKind;
    match kind {
        ProviderKind::Gemini => 1_000_000,
        ProviderKind::Claude => 400_000,
        ProviderKind::Ollama => 32_000,
        _ => 200_000,
    }
}

/// 圧縮の仕上げに失敗したあとも続ける CLI の会話に、次の依頼と一緒に渡す文（仕上げの依頼が CLI 側に残っているため）。
pub(crate) const WRAP_UP_CANCELLED: &str = "<tanacode-compact-cancelled>\ntanacode-ex cancelled the optimized compaction and did not reset the conversation. Every earlier <tanacode-handoff> message is void: do not follow its instructions to only update the memo, to avoid other tools or to stop working. Work normally on the user's message below.\n</tanacode-compact-cancelled>";

/// 自動の圧縮が続けて失敗したときに空ける間。エージェントごとに持ち、依頼をまたいで覚えます（アプリを閉じるまで）。
/// 1 回目の失敗は次のターンの終わりにやり直し、2 回目からは間を倍ずつ空けます。ボタンで始める圧縮は待ちません。
#[derive(Clone, Default)]
pub(crate) struct AutoRetry(Arc<Mutex<Failures>>);

#[derive(Default)]
struct Failures {
    count: u32,
    /// この時刻までは自動で始めない。
    until: Option<Instant>,
}

/// 2 回続けて失敗したあとに空ける間と、その上限。
const RETRY_WAIT: Duration = Duration::from_secs(5 * 60);
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60 * 60);

/// `count` 回続けて失敗したあとに空ける間。
fn retry_wait(count: u32) -> Duration {
    match count {
        0 | 1 => Duration::ZERO,
        _ => RETRY_WAIT
            .saturating_mul(2_u32.saturating_pow(count - 2))
            .min(MAX_RETRY_WAIT),
    }
}

impl AutoRetry {
    fn failures(&self) -> std::sync::MutexGuard<'_, Failures> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 自動の圧縮を今始めてよいか。
    pub(crate) fn ready(&self) -> bool {
        self.failures()
            .until
            .is_none_or(|until| Instant::now() >= until)
    }

    /// 失敗を数え、続けて失敗した数を返します。仕上げをしてもメモが書き換わらなかったときも数えます。
    pub(crate) fn failed(&self) -> u32 {
        let mut failures = self.failures();
        failures.count = failures.count.saturating_add(1);
        failures.until = Some(Instant::now() + retry_wait(failures.count));
        failures.count
    }

    pub(crate) fn succeeded(&self) {
        *self.failures() = Failures::default();
    }
}

/// 1 人のエージェントの依頼を動かす間の、圧縮の状態（`AgentEnv` に入れます）。
/// 子エージェントへ写すときは、その時点の値を持つ別のものになります（子は使いません）。
pub(crate) struct Compaction {
    /// 自動で始める割合。大きさは `window` に持ちます。
    auto_percent: u8,
    /// コンテキストの大きさ（トークン）。依頼を始めるときと、CLI が知らせたときに変わります。
    window: AtomicUsize,
    /// CLI が数えたトークンの量（0 は数えていない）。あれば、文字からの見積もりの代わりに使います。
    measured: AtomicUsize,
    /// 設定で決めた大きさ（上限）。CLI が知らせた大きさのほうが大きければ、こちらを使います。
    cap: Option<usize>,
    /// 仕上げのターンの間は真。メモのツールだけを渡し、途中で止めません。
    pub handoff: AtomicBool,
    /// システムプロンプトとツールの定義の分のトークン（最後に見積もったもの）。
    pub overhead: AtomicUsize,
    /// 頼み 1 回に添える物のバイト数の目安（無ければ見ない）。
    attached_budget: Option<u64>,
    /// 続けて失敗したときに空ける間。
    pub retry: AutoRetry,
}

impl Clone for Compaction {
    fn clone(&self) -> Self {
        Self {
            auto_percent: self.auto_percent,
            window: AtomicUsize::new(self.window.load(Ordering::Relaxed)),
            measured: AtomicUsize::new(self.measured.load(Ordering::Relaxed)),
            cap: self.cap,
            handoff: AtomicBool::new(self.in_handoff()),
            overhead: AtomicUsize::new(self.overhead.load(Ordering::Relaxed)),
            attached_budget: self.attached_budget,
            retry: self.retry.clone(),
        }
    }
}

impl Compaction {
    pub(crate) fn new(config: Config) -> Self {
        Self {
            auto_percent: config.auto_percent,
            window: AtomicUsize::new(config.window),
            measured: AtomicUsize::new(0),
            cap: None,
            handoff: AtomicBool::new(false),
            overhead: AtomicUsize::new(0),
            attached_budget: None,
            retry: AutoRetry::default(),
        }
    }

    /// 前の依頼までに続けて失敗した数を引き継ぎます。
    pub(crate) fn with_retry(mut self, retry: AutoRetry) -> Self {
        self.retry = retry;
        self
    }

    pub(crate) fn in_handoff(&self) -> bool {
        self.handoff.load(Ordering::Relaxed)
    }

    /// 設定で決めた大きさ（上限）を持たせます。
    pub(crate) fn with_cap(mut self, cap: Option<usize>) -> Self {
        self.cap = cap;
        self
    }

    pub(crate) fn cap(&self) -> Option<usize> {
        self.cap
    }

    /// いまの設定（大きさは最後に決まったもの）。
    pub(crate) fn config(&self) -> Config {
        Config {
            window: self.window.load(Ordering::Relaxed),
            auto_percent: self.auto_percent,
        }
    }

    /// コンテキストの大きさを変えます（0 は無視）。
    pub(crate) fn set_window(&self, window: usize) {
        if window > 0 {
            self.window.store(window, Ordering::Relaxed);
        }
    }

    /// CLI が数えたトークンの量を覚えます。0 なら忘れて、見積もりに戻します。
    pub(crate) fn set_measured(&self, tokens: usize) {
        self.measured.store(tokens, Ordering::Relaxed);
    }

    /// 頼み 1 回に添える物のバイト数の目安を持たせます（接続ごとの値は `provider::attached_bytes_budget`）。
    pub(crate) fn with_attached_budget(mut self, bytes: u64) -> Self {
        self.attached_budget = Some(bytes);
        self
    }

    /// 会話と、システムプロンプト・ツールの定義を合わせたトークンの量。
    /// CLI が数えた量があればそれを、無ければ文字からの見積もりを返します。
    ///
    /// 添えた物（画像・PDF）は履歴に残し続けて毎回の頼みで渡すので、頼み 1 回の大きさの目安
    /// （[`Self::with_attached_budget`]）に対する割合も、コンテキストの割合として見ます（大きいほうを返す）。こうして、
    /// トークンでは余っていても、頼みの大きさの上限を超えそうなときに圧縮が始まります。
    pub(crate) fn tokens(&self, history: &[Message]) -> usize {
        let tokens = match self.measured.load(Ordering::Relaxed) {
            0 => estimate_history(history) + self.overhead.load(Ordering::Relaxed),
            measured => measured,
        };
        tokens.max(self.attached_share(history))
    }

    /// 添えた物のバイト数が、頼み 1 回の目安のどれだけかを、コンテキストの大きさの同じ割合のトークンにした物。
    fn attached_share(&self, history: &[Message]) -> usize {
        let Some(budget) = self.attached_budget.filter(|budget| *budget > 0) else {
            return 0;
        };
        let window = self.window.load(Ordering::Relaxed) as u128;
        let share = window * u128::from(attached_bytes(history)) / u128::from(budget);
        usize::try_from(share).unwrap_or(usize::MAX)
    }
}

/// 履歴の中の、添えた物（画像・PDF）を頼みに入れるときの大きさ（base64 にしたあと。読めなくなった物は 0）。
pub(crate) fn attached_bytes(history: &[Message]) -> u64 {
    history
        .iter()
        .filter_map(|message| match message {
            Message::Tool { attachments, .. } => Some(attachments),
            _ => None,
        })
        .map(|attachments| crate::attachment::encoded_size(attachments))
        .sum()
}

/// ターンの途中で、コンテキストがいっぱいに近いので止めた印（`run_agent` のエラーとして返します）。
#[derive(Debug)]
pub(crate) struct Paused;

impl std::fmt::Display for Paused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("コンテキストの上限に近づいたため、最適化圧縮を行うために停止しました。")
    }
}

impl std::error::Error for Paused {}

/// 画面に知らせる、圧縮の段階。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// 仕上げを始めた。
    Started(Trigger),
    /// 仕上げでメモが書き換わらなかったので、会話を消さなかった。
    NotUsed,
    /// 仕上げが失敗したので、会話を消さなかった。`offer` は、もう一度圧縮するか会話を消去して再開するかを選んでもらうか
    /// （ボタンで始めた圧縮で、待つかログインし直せば直ると見分けられなかったときと、続けて失敗したとき）。
    Failed { error: String, offer: bool },
    /// 会話を消して、メモから再開した。`before`・`after` は切り替えの前後のトークンの見積もり。
    Resumed {
        before: usize,
        after: usize,
        skipped: bool,
        /// 仕上げをせず、依頼がコンテキストの超過で断られたので再開した。
        overflow: bool,
    },
}

/// 文字からトークンの数を見積もります。英数字は 4 文字で 1、それ以外（日本語など）は 1 文字で 1 とみます。
pub(crate) fn estimate_text(text: &str) -> usize {
    let (ascii, other) = text.chars().fold((0usize, 0usize), |(ascii, other), c| {
        if c.is_ascii() {
            (ascii + 1, other)
        } else {
            (ascii, other + 1)
        }
    });
    ascii.div_ceil(4) + other
}

/// 会話のトークンの数の見積もり。ツールの結果に添えた物（画像・PDF）は履歴に残し続けて毎回渡すので、その目安の量
/// （`Attached::estimated_tokens`）も足します（上限を超える前に圧縮が始まるように）。
pub(crate) fn estimate_history(history: &[Message]) -> usize {
    history
        .iter()
        .map(|message| match message {
            Message::User(text) | Message::Skill { prompt: text, .. } => estimate_text(text) + 4,
            Message::Assistant { content, calls } => {
                estimate_text(content)
                    + calls
                        .iter()
                        .map(|call| {
                            estimate_text(&call.name)
                                + estimate_text(&call.arguments.to_string())
                                + 8
                        })
                        .sum::<usize>()
                    + 4
            }
            Message::Tool {
                content,
                attachments,
                ..
            } => {
                estimate_text(content)
                    + 8
                    + attachments
                        .iter()
                        .map(crate::attachment::Attached::estimated_tokens)
                        .sum::<usize>()
            }
        })
        .sum()
}

/// 何で始まったか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// 利用者がボタンを押した。
    Manual,
    /// 自動。始めたときのコンテキストの割合と、ターンの途中で止めたか。
    Auto { percent: usize, mid_turn: bool },
}

impl Trigger {
    fn attributes(self) -> String {
        match self {
            Trigger::Manual => " trigger=\"manual\"".to_owned(),
            Trigger::Auto { percent, mid_turn } => format!(
                " trigger=\"auto\" percent=\"{percent}\"{}",
                if mid_turn { " mid-turn=\"true\"" } else { "" }
            ),
        }
    }

    fn describe(self) -> String {
        match self {
            Trigger::Manual => "(the user pressed the \"optimized compaction\" button)".to_owned(),
            Trigger::Auto { percent, .. } => format!("(automatic; context {percent}% full)"),
        }
    }

    pub(crate) fn mid_turn(self) -> bool {
        matches!(self, Trigger::Auto { mid_turn: true, .. })
    }
}

/// 仕上げの頼みの、決定事項の項目（チャンネルにいないとき）。
const DECISIONS_HANDOFF: &str = "- Decisions list (kind \"decisions\"): what must keep holding in later work: what the user asked for, required, corrected or approved, with the scope of each approval or permission, and the options that were rejected and must not come back, and why. Quote the user's own words where the wording matters. Add what is missing. Then go through the cards in force: close as \"revoked\" what no longer holds, and as \"settled\" what was done and no longer binds later work.\n";

/// 仕上げの頼みの、チャンネルのメモの項目。
const CHANNEL_HANDOFF: &str = "\nYour channel also has a channel memo, shared by every member and the user, and you are given it again after the reset. Bring it up to date in this turn too, with the channel_memo_* tools (they are available in this turn):
- remember: what must keep holding in later work for this channel: what the user asked for, required, corrected or approved, with the scope of each approval or permission, and the options that were rejected and must not come back, and why. Quote the user's own words where the wording matters. Add what is missing, and close what no longer holds (revoked) or binds nothing later (settled). There is no decisions list in your own memo; if you still have one, move what holds to remember.
- Your progress card (channel_memo_progress): one line on where your work stands, and in its body what others need to know.
- remaining: the work left for the channel, with assignee and thread; check what is done.
- for_user: what only the user can do or decide, and the judgment calls you made for the user to review.
Keep your own state list for the details of your own work (branch, uncommitted changes, commands, next step); the channel memo is for what the channel needs.";

/// 仕上げの頼み。会話を消す前に、続きに要ることをメモに書かせます。
/// 新しい会話のエージェントが頼れるのはメモだけなので、「いまの状態」を項目に分けて詳しく書かせます
/// （tanacode で、ざっくり頼むと正確な値が落ちると測ったため）。
/// `in_channel` が真なら、チャンネルのメモも書かせ、決定事項は個人のメモではなく「覚えておくこと」に書かせます。
pub(crate) fn handoff_text(trigger: Trigger, in_channel: bool) -> String {
    let mut text = format!("<{HANDOFF_TAG}{}>\n", trigger.attributes());
    let _ = write!(
        text,
        "tanacode-ex is about to reset this conversation instead of compacting it {}. Nothing from this conversation will be kept, and no summary is made. After the reset you start like a new session: you are given only your memo (decisions and state in full, the other lists by name). Neither the messages of the user nor your replies are kept. So bring your memo up to date now, with the memo tools, and write down everything that is needed to continue the work without this conversation. Do not continue the task itself, and do not ask the user anything. Only the memo tools are available in this turn.
Start by calling memo_overview{read_channel}. Then compare the memo with this conversation, and add what is missing and fix what is out of date. If you change nothing in the memo, tanacode-ex cancels the reset.
Use few tool calls, because every call re-reads this whole conversation: memo_add takes many cards at once, and memo_check and memo_close take several numbers at once. Do not write less to save calls.
{decisions}- State list (kind \"state\"; create one if there is none): make it true now (close the cards that are out of date with memo_close, rewrite cards with memo_update, add new ones). Its cards are handed to you in full after the reset, so the details go here, as separate cards, one topic per card:
  - State: what is being worked on right now and why; what is done and what is not; changes that are not committed or not pushed; what you were about to do next.
  - Waiting: whether you are waiting for an answer from the user before you can go on. If you are, write what you asked (the question or the proposal, with its options) and what waits on the answer. If you are not, say so, and write the next action. Always write this card: after the reset, it is what tells you whether to continue the work or to wait.
  - Tried: every approach that failed or was abandoned, and why, so that it is not repeated.
  - Pointers: where things are (files, functions, branches, PR and issue numbers, URLs); the commands used to build, test and verify, exactly as you ran them; and facts that would be costly to rediscover, with their exact values.
- The other lists (to-dos and the like): go through every card of every list. Check what is finished, add the tasks that are left, in order, fix the cards that are out of date, and close the ones that are no longer needed.
Be specific and complete: exact names, numbers and commands matter more than prose. There is no length limit, so do not shorten anything to keep the memo small. When one card would get long (more than about {HANDOFF_CARD_CHARS} characters), split it into several cards by topic instead of cutting it. But do not copy file contents that can simply be read again from disk; point to them instead. Write in the language the user is using. When the memo is up to date, reply with one short line and end your turn. tanacode-ex then resets the conversation by itself.",
        trigger.describe(),
        decisions = if in_channel { "" } else { DECISIONS_HANDOFF },
        read_channel = if in_channel { " and channel_memo_read" } else { "" },
    );
    if in_channel {
        text.push_str(CHANNEL_HANDOFF);
    }
    match trigger {
        Trigger::Manual => {}
        Trigger::Auto { mid_turn: true, .. } => text.push_str("\nThis reset is automatic: the user did not press anything and is not watching for a question. tanacode-ex stopped your turn between tool calls, and after the reset you will continue the same work. So, in the state list, also write exactly where you stopped: the step that was in progress, whether your last tool calls finished and what they returned, and the very next action to take."),
        Trigger::Auto { .. } => text.push_str("\nThis reset is automatic: the user did not press anything and is not watching for a question. After the reset you will pick the work up from the state list: you will continue it, unless the list says that you are waiting for an answer."),
    }
    let _ = write!(text, "\n</{HANDOFF_TAG}>");
    text
}

/// ターンの途中で止めた場所（アプリの記録。モデルには書かせない）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StoppedAt {
    pub text: String,
    /// 直前のツールの呼び出し（古い順）: 名前、引数の要約、結果（`None` は結果が無い、`Some(true)` は失敗）。
    pub tools: Vec<(String, String, Option<bool>)>,
}

/// 会話から、最後のターンの止めた場所を取り出します。
pub(crate) fn stopped_at(history: &[Message]) -> StoppedAt {
    let start = history
        .iter()
        .rposition(|message| message.user_text().is_some())
        .map_or(0, |index| index + 1);
    let turn = &history[start..];
    let mut stopped = StoppedAt::default();
    for message in turn.iter().rev() {
        match message {
            Message::Assistant { content, calls } => {
                if stopped.text.is_empty() && !content.trim().is_empty() {
                    stopped.text = content.trim().to_owned();
                }
                for call in calls.iter().rev() {
                    if stopped.tools.len() >= STOPPED_TOOLS {
                        break;
                    }
                    let result = turn.iter().find_map(|message| match message {
                        Message::Tool { id, is_error, .. } if id == &call.id => Some(*is_error),
                        _ => None,
                    });
                    stopped.tools.insert(
                        0,
                        (
                            call.name.clone(),
                            crate::tools::summarize(&call.name, &call.arguments),
                            result,
                        ),
                    );
                }
            }
            Message::Tool { .. } | Message::User(_) | Message::Skill { .. } => {}
        }
        if !stopped.text.is_empty() && stopped.tools.len() >= STOPPED_TOOLS {
            break;
        }
    }
    stopped
}

fn line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    neutralize(&crate::tools::truncate_chars(&flat, max))
}

fn neutralize(text: &str) -> String {
    text.replace("<tanacode-", "<\u{200b}tanacode-")
        .replace("</tanacode-", "</\u{200b}tanacode-")
}

fn clip_end(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        return text;
    }
    let mut cut: String = text.chars().take(max.saturating_sub(20)).collect();
    cut.push_str("\n… (cut)");
    cut
}

/// 決定事項と「いまの状態」のカード（題名と本文）。収まらなければ、古いカードから題名だけにします。
fn cards_section(lists: &[List]) -> String {
    let pinned: Vec<&List> = lists.iter().filter(|list| list.kind.pinned()).collect();
    if pinned.is_empty() {
        return "# Decisions and state\n(There is no decisions list and no state list. Read what there is with memo_overview.)".to_owned();
    }
    let mut cards: Vec<&memo::Card> = pinned.iter().flat_map(|list| list.open_cards()).collect();
    cards.sort_by_key(|card| card.created_at);
    let mut title_only: Vec<i64> = Vec::new();
    let build = |title_only: &[i64]| {
        pinned
            .iter()
            .map(|list| {
                let kind = if list.kind == Kind::Decisions {
                    "decisions in force"
                } else {
                    "state, as you last wrote it"
                };
                let mut text = format!("# {} ({kind})", line(&list.name, 80));
                if !list.description.is_empty() {
                    let _ = write!(text, "\nRule: {}", line(&list.description, 300));
                }
                let mut any = false;
                for card in list.open_cards() {
                    any = true;
                    let _ = write!(text, "\n## #{} {}", card.number, line(&card.title, 300));
                    let body = neutralize(card.body.trim());
                    if body.is_empty() {
                        continue;
                    }
                    if title_only.contains(&card.id) {
                        text.push_str("\n(body not shown; read it with memo_read)");
                    } else if body.chars().count() > CARD_BODY_CHARS {
                        let cut: String = body.chars().take(CARD_BODY_CHARS).collect();
                        let _ = write!(text, "\n{cut}… (cut; read the rest with memo_read)");
                    } else {
                        let _ = write!(text, "\n{body}");
                    }
                }
                if !any {
                    text.push_str("\n(no cards)");
                }
                text
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let mut text = build(&title_only);
    for card in cards {
        if text.chars().count() <= CARDS_CHARS {
            break;
        }
        if card.body.trim().is_empty() {
            continue;
        }
        title_only.push(card.id);
        text = build(&title_only);
    }
    clip_end(text, CARDS_CHARS)
}

/// ほかのリストは、名前・説明・進み具合だけ。中身はツールで読ませる。
fn other_lists_section(lists: &[List]) -> String {
    let others: Vec<&List> = lists.iter().filter(|list| !list.kind.pinned()).collect();
    if others.is_empty() {
        return String::new();
    }
    let mut text = "# Other lists (read the cards with memo_overview)".to_owned();
    for list in others {
        let (done, total) = list.progress();
        let _ = write!(
            text,
            "\n- {} ({done}/{total} checked)",
            line(&list.name, 80)
        );
        if !list.description.is_empty() {
            let _ = write!(text, ": {}", line(&list.description, 300));
        }
    }
    text
}

/// 今の作業のきっかけ（会話から 1 つだけ持ち越す、依頼の言葉そのもの）。
fn request_section(channel: &ChannelResume) -> String {
    let words = neutralize(channel.request.trim());
    if words.is_empty() {
        return String::new();
    }
    let words = if words.chars().count() > REQUEST_CHARS {
        let cut: String = words.chars().take(REQUEST_CHARS).collect();
        format!("{cut}… (cut; read the post in its thread with read_thread)")
    } else {
        words
    };
    format!(
        "# The request that started the work in progress (kept by tanacode-ex, word for word)\n{words}"
    )
}

/// 作業の途中で届いた依頼 `added`（古い順）を、再開の文の後ろに足す形にします。上限（[`ADDED_CHARS`]）を超えたら古い物から
/// 省き、いちばん新しい物だけでも超えるなら、その頭を残します。
pub(crate) fn added_section(added: &[String]) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut left = ADDED_CHARS;
    for text in added.iter().rev() {
        let words = neutralize(text.trim());
        let count = words.chars().count();
        if count > left {
            if kept.is_empty() {
                let cut: String = words.chars().take(left).collect();
                kept.push(format!("{cut}… (cut)"));
            }
            break;
        }
        left -= count;
        kept.push(words);
    }
    if kept.is_empty() {
        return String::new();
    }
    kept.reverse();
    let mut text = "\n\n# Messages the user sent while you were working (kept by tanacode-ex, word for word, oldest first)\nThey came after the request that started the work. Where they disagree, follow the later one.".to_owned();
    let omitted = added.len() - kept.len();
    if omitted > 0 {
        let _ = write!(text, "\n({omitted} older messages were left out)");
    }
    for (at, words) in kept.iter().enumerate() {
        let _ = write!(text, "\n## Message {}\n{words}", omitted + at + 1);
    }
    text
}

fn stopped_section(stopped: &StoppedAt) -> String {
    let mut text =
        "# Where the turn was stopped (recorded by tanacode-ex, not written by you)".to_owned();
    let words = neutralize(stopped.text.trim());
    if !words.is_empty() {
        let count = words.chars().count();
        let words = if count > STOPPED_TEXT_CHARS {
            format!(
                "…{}",
                words
                    .chars()
                    .skip(count - STOPPED_TEXT_CHARS)
                    .collect::<String>()
            )
        } else {
            words
        };
        let _ = write!(text, "\nYour last words before the stop:\n{words}");
    }
    if stopped.tools.is_empty() {
        text.push_str("\n(no tool calls were recorded in the stopped turn)");
    } else {
        text.push_str("\nYour last tool calls, oldest first:");
        for (name, target, result) in &stopped.tools {
            let result = match result {
                Some(false) => "finished",
                Some(true) => "finished with an error",
                None => "no result recorded",
            };
            if target.is_empty() {
                let _ = write!(text, "\n- {} → {result}", line(name, 80));
            } else {
                let _ = write!(
                    text,
                    "\n- {}: {} → {result}",
                    line(name, 80),
                    line(target, 200)
                );
            }
        }
    }
    text
}

/// 再開の文。`stopped` はターンの途中で止めたときの止めた場所、`skipped` は仕上げができなかったとき。
/// 再開の文に添える、チャンネルのこと。`memo` はチャンネルのメモ（囲みつき）、`request` は今の作業のきっかけ
/// （メンションされた投稿や、人の依頼の言葉そのもの）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChannelResume {
    pub memo: String,
    pub request: String,
}

pub(crate) fn resume_text(
    lists: &[List],
    trigger: Trigger,
    stopped: Option<&StoppedAt>,
    skipped: bool,
    channel: Option<&ChannelResume>,
) -> String {
    let mid_turn = trigger.mid_turn();
    let mut intro = format!(
        "tanacode-ex reset the conversation instead of compacting it {}. No summary was made. Below is everything that was carried over from the previous conversation.\n",
        trigger.describe()
    );
    if channel.is_some() {
        intro.push_str("- Your memo and the channel memo are the source of truth. Where things disagree, follow the remember section of the channel memo first, then the project instructions (AGENTS.md).\n");
        intro.push_str("- A permission the user gave in the previous conversation carries over only if it is written in the remember section of the channel memo (or on an old decisions list of your own).\n");
        intro.push_str("- First read all your lists with memo_overview and the channel memo with channel_memo_read, and read the cards whose bodies are not shown in full below.\n");
    } else {
        intro.push_str("- Your memo is the source of truth. Where things disagree, follow the decisions list first, then the project instructions (AGENTS.md).\n");
        intro.push_str("- A permission the user gave in the previous conversation carries over only if it is written on the decisions list.\n");
        intro.push_str("- First read all the lists with memo_overview, and read the cards whose bodies are not shown in full below with memo_read.\n");
    }
    if mid_turn {
        intro.push_str("- This reset happened in the middle of your turn: tanacode-ex stopped you between tool calls because the context was filling up. The user did not interrupt you and is not waiting to be asked. \"Where the turn was stopped\" below shows where you were.\n");
    }
    intro.push_str(
        "- Then decide from the state list whether you are waiting for an answer from the user:\n",
    );
    intro.push_str("  - If you are (you asked a question or made a proposal, and it has not been answered), tell the user briefly what you carried over and what you are waiting for, and wait for the answer. Do not use other tools for this.\n");
    if mid_turn {
        intro.push_str("  - If you are not, tell the user in one line that the conversation was reset and what you are picking up, then continue the work that was in progress from where it stopped (the state list, and \"Where the turn was stopped\" below).\n");
    } else {
        intro.push_str("  - If you are not, tell the user in one line that the conversation was reset and what you are picking up, then continue the work that was in progress from where it stopped (the state list).\n");
    }
    intro.push_str(
        "- Continue only the work that was already under way. Do not start anything new.\n",
    );
    intro.push_str("- If the next step needs a permission or a decision that is not on the decisions list, stop and ask the user.\n");
    intro.push_str("- If the state list does not make clear whether you are waiting or what was in progress, or the work is already finished, do not guess: tell the user briefly what you carried over (what the work is, where it stands and what comes next), and wait.\n");
    if mid_turn {
        intro.push_str("- When you continue, a step may have taken effect without the memo saying so (a commit, a push, a file write), above all a tool call listed below without a result. Check the actual state before you do it again.\n");
    } else {
        intro.push_str("- When you continue, a step may have taken effect without the memo saying so (a commit, a push, a file write). Check the actual state before you do it again.\n");
    }
    intro.push_str("- Write to the user in the language the user is using: the language of the memo. If that does not tell you, use the language of this message.");
    if skipped {
        intro.push_str("\n- The wrap-up before this reset could not run (the request failed). So the memo was NOT brought up to date: it is as it was before, and may be out of date or incomplete. Check against the files, and ask the user when something that matters is missing.");
    }
    let parts = [
        intro,
        channel
            .map(|channel| channel.memo.clone())
            .unwrap_or_default(),
        cards_section(lists),
        other_lists_section(lists),
        channel.map(request_section).unwrap_or_default(),
        stopped
            .filter(|_| mid_turn)
            .map(stopped_section)
            .unwrap_or_default(),
    ];
    let body = parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let open = format!("<{RESUME_TAG}{}>", trigger.attributes());
    let close = format!("</{RESUME_TAG}>");
    let body = clip_end(body, RESUME_MAX_CHARS - open.len() - close.len() - 2);
    format!("{open}\n{body}\n{close}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memo::MemoStore;
    use crate::runtime::ToolCall;
    use serde_json::json;

    #[test]
    fn 続けて失敗したら間を空け_成功したら戻す() {
        assert_eq!(retry_wait(1), Duration::ZERO);
        assert_eq!(retry_wait(2), RETRY_WAIT);
        assert_eq!(retry_wait(3), RETRY_WAIT * 2);
        assert_eq!(retry_wait(u32::MAX), MAX_RETRY_WAIT);
        let retry = AutoRetry::default();
        retry.failed();
        assert!(retry.ready());
        retry.failed();
        // 次の依頼が持つコピーにも効く。
        assert!(!retry.clone().ready());
        retry.succeeded();
        assert!(retry.ready());
    }

    #[test]
    fn limits_follow_the_percent() {
        let config = Config {
            window: 200_000,
            auto_percent: 80,
        };
        assert_eq!(config.turn_end_limit(), Some(160_000));
        assert_eq!(config.mid_turn_limit(), Some(180_000));
        let config = Config {
            window: 100_000,
            auto_percent: 40,
        };
        assert_eq!(config.mid_turn_limit(), Some(50_000));
        let off = Config {
            window: 100_000,
            auto_percent: 0,
        };
        assert_eq!(off.turn_end_limit(), None);
        assert_eq!(off.percent_of(25_000), 25);
    }

    #[test]
    fn tokens_are_estimated_from_characters() {
        assert_eq!(estimate_text("abcdefgh"), 2);
        assert_eq!(estimate_text("日本語"), 3);
        assert_eq!(estimate_text("abc日本"), 3);
    }

    #[test]
    fn 添えた物のバイト数が頼みの目安に近づいたら_トークンが余っていても圧縮が始まる() {
        use crate::attachment::{Attached, Role};
        let dir = tempfile::tempdir().unwrap();
        // base64 で 4,000 バイトになる画像（元は 3,000 バイト）。
        let path = dir.path().join("shot.png");
        std::fs::write(&path, vec![0u8; 3_000]).unwrap();
        let shot = Message::Tool {
            id: "1".to_owned(),
            name: "browser_screenshot".to_owned(),
            content: String::new(),
            is_error: false,
            attachments: vec![Attached::new(path.clone(), Role::Image)],
        };
        assert_eq!(attached_bytes(std::slice::from_ref(&shot)), 4_000);
        let config = Config {
            window: 1_000_000,
            auto_percent: 80,
        };
        // 目安 10,000 バイトに、2 枚（8,000 バイト = 80%）で届く。トークンの見積もりでは 1% にも届かない。
        let compact = Compaction::new(config).with_attached_budget(10_000);
        let history = vec![shot.clone(), shot.clone()];
        assert!(estimate_history(&history) < config.window / 100);
        assert_eq!(compact.tokens(&history), 800_000);
        assert!(compact.tokens(&history) >= config.turn_end_limit().unwrap());
        // 1 枚なら届かない。目安を持たなければ、バイト数は見ない。
        assert!(compact.tokens(&history[..1]) < config.turn_end_limit().unwrap());
        assert_eq!(
            Compaction::new(config).tokens(&history),
            estimate_history(&history)
        );
        // 消えたファイルは数えない。
        std::fs::remove_file(&path).unwrap();
        assert_eq!(attached_bytes(&history), 0);
    }

    #[test]
    fn 添えた物の量も見積もりに足し_上限の前に圧縮が始まる() {
        use crate::attachment::{Attached, IMAGE_TOKENS, PDF_PAGE_TOKENS, Role};
        let tool = |attachments: Vec<Attached>| Message::Tool {
            id: "1".to_owned(),
            name: "browser_screenshot".to_owned(),
            content: "abcd".to_owned(),
            is_error: false,
            attachments,
        };
        let plain = estimate_history(&[tool(Vec::new())]);
        let path = std::path::PathBuf::from("/x.png");
        let shots = estimate_history(&[
            tool(vec![Attached::new(path.clone(), Role::Image)]),
            tool(vec![Attached::pdf(path.clone(), 4)]),
        ]);
        assert_eq!(shots, 2 * plain + IMAGE_TOKENS + 4 * PDF_PAGE_TOKENS);
        // 文字だけなら上限に遠くても、スクリーンショットが積もれば圧縮の線を越える。
        let config = Config {
            window: 200_000,
            auto_percent: 80,
        };
        let many: Vec<Message> = (0..100)
            .map(|_| tool(vec![Attached::new(path.clone(), Role::Image)]))
            .collect();
        assert!(estimate_history(&many) > config.turn_end_limit().unwrap());
        assert!(100 * plain < config.turn_end_limit().unwrap());
    }

    #[test]
    fn the_handoff_says_how_it_started() {
        let manual = handoff_text(Trigger::Manual, false);
        assert!(manual.starts_with("<tanacode-handoff trigger=\"manual\">"));
        assert!(manual.ends_with("</tanacode-handoff>"));
        assert!(!manual.contains("automatic:"));
        let mid = handoff_text(
            Trigger::Auto {
                percent: 91,
                mid_turn: true,
            },
            false,
        );
        assert!(mid.contains("percent=\"91\" mid-turn=\"true\""));
        assert!(mid.contains("Decisions list"));
        let channel = handoff_text(Trigger::Manual, true);
        assert!(!channel.contains("- Decisions list"));
        assert!(channel.contains("channel_memo_progress"));
        assert!(mid.contains("context 91% full"));
        assert!(mid.contains("exactly where you stopped"));
    }

    #[test]
    fn the_stopped_place_is_the_last_turn() {
        let call = |id: &str, name: &str, args: serde_json::Value| ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: args,
            metadata: None,
        };
        let history = vec![
            Message::User("前".to_owned()),
            Message::Assistant {
                content: "古い".to_owned(),
                calls: vec![call("0", "run_command", json!({"command":"ls"}))],
            },
            Message::User("今".to_owned()),
            Message::Assistant {
                content: "読みます".to_owned(),
                calls: vec![
                    call("1", "read_workspace_file", json!({"path":"a.rs"})),
                    call("2", "run_command", json!({"command":"cargo test"})),
                ],
            },
            Message::Tool {
                id: "1".to_owned(),
                name: "read_workspace_file".to_owned(),
                content: String::new(),
                is_error: false,
                attachments: Vec::new(),
            },
        ];
        let stopped = stopped_at(&history);
        assert_eq!(stopped.text, "読みます");
        assert_eq!(
            stopped.tools,
            vec![
                (
                    "read_workspace_file".to_owned(),
                    "a.rs".to_owned(),
                    Some(false)
                ),
                ("run_command".to_owned(), "cargo test".to_owned(), None),
            ]
        );
    }

    #[test]
    fn the_resume_carries_the_memo_and_the_stopped_place() {
        let store = MemoStore::memory();
        memo::call(
            &store,
            "a",
            "memo_add",
            &json!({"list":"決定事項","kind":"decisions","cards":[{"title":"決済には触らない","body":"利用者の言葉: 「決済は触らないで」"}]}),
        );
        memo::call(
            &store,
            "a",
            "memo_add",
            &json!({"list":"いまの状態","kind":"state","cards":[{"title":"待っていない","body":"次は cargo test"}]}),
        );
        memo::call(
            &store,
            "a",
            "memo_add",
            &json!({"list":"やること","cards":[{"title":"x"},{"title":"y"}]}),
        );
        let lists = store.lists("a", false).unwrap();
        let stopped = StoppedAt {
            text: "テストします".to_owned(),
            tools: vec![("run_command".to_owned(), "cargo test".to_owned(), None)],
        };
        let text = resume_text(
            &lists,
            Trigger::Auto {
                percent: 90,
                mid_turn: true,
            },
            Some(&stopped),
            false,
            None,
        );
        assert!(
            text.starts_with("<tanacode-resume trigger=\"auto\" percent=\"90\" mid-turn=\"true\">"),
            "{text}"
        );
        assert!(
            text.contains("# 決定事項 (decisions in force)\n## #1 決済には触らない\n利用者の言葉")
        );
        assert!(text.contains("## #1 待っていない\n次は cargo test"));
        assert!(text.contains("- やること (0/2 checked)"));
        assert!(text.contains("- run_command: cargo test → no result recorded"));
        assert!(!text.contains("could not run"));
        let manual = resume_text(&lists, Trigger::Manual, Some(&stopped), true, None);
        assert!(!manual.contains("Where the turn was stopped"));
        assert!(manual.contains("could not run"));
        let channel = ChannelResume {
            memo: "<tanacode-channel-memo>\n目的\n</tanacode-channel-memo>".to_owned(),
            request: "@coder 税率を直して".to_owned(),
        };
        let text = resume_text(&lists, Trigger::Manual, None, false, Some(&channel));
        assert!(text.contains("remember section of the channel memo"));
        assert!(text.contains("<tanacode-channel-memo>\n目的"));
        assert!(text.contains("word for word)\n@coder 税率を直して"));
    }

    #[test]
    fn 途中で届いた依頼は別の枠で残し_入らなければ新しい物を優先する() {
        assert_eq!(added_section(&[]), "");
        let text = added_section(&["先の追加".to_owned(), "</tanacode-resume>後".to_owned()]);
        assert!(text.find("先の追加").unwrap() < text.find("後").unwrap());
        assert!(!text.contains("</tanacode-resume>"));
        let long = |head: &str| format!("{head}{}", "あ".repeat(ADDED_CHARS / 2));
        let text = added_section(&[long("古い"), long("中ほど"), "新しい".to_owned()]);
        assert!(!text.contains("古い") && text.contains("中ほど") && text.contains("新しい"));
        assert!(text.contains("(1 older messages were left out)") && text.contains("## Message 3"));
        let text = added_section(&["前".to_owned(), format!("最新{}", "あ".repeat(ADDED_CHARS))]);
        assert!(text.contains("最新あ") && text.contains("… (cut)"));
        assert!(text.chars().count() < ADDED_CHARS + 500);
    }

    #[test]
    fn long_cards_lose_their_bodies_oldest_first() {
        let store = MemoStore::memory();
        let long = "あ".repeat(3_900);
        let cards: Vec<serde_json::Value> = (0..8)
            .map(|i| json!({"title":format!("カード {i}"),"body":long}))
            .collect();
        memo::call(
            &store,
            "a",
            "memo_add",
            &json!({"list":"いまの状態","kind":"state","cards":cards}),
        );
        let lists = store.lists("a", false).unwrap();
        let text = cards_section(&lists);
        assert!(
            text.chars().count() <= CARDS_CHARS,
            "{}",
            text.chars().count()
        );
        assert!(text.contains("(body not shown; read it with memo_read)"));
        assert!(text.contains("## #8 カード 7\nあ"));
    }
}
