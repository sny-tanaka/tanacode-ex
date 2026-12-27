//! 裏で動かすコマンド（Claude Code の Bash の `run_in_background`）と、出力の行を知らせる `monitor`（Claude Code の
//! Monitor）。
//!
//! `run_command` に `run_in_background` を付けると、ここで起動してすぐ戻ります。出力は貯めておき、
//! エージェントは `background_output` で読み、`stop_background` で止めます。右ペインの「タスク」にも並びます。
//!
//! 知らせ: 裏のコマンドが終わったら、また monitor が stdout に行を出したら、そのエージェントへの「知らせ」を予約の
//! 表（`scheduled`、`By::Background`）に入れます。起こす道は予約の「手が空くのを待って送る」と同じで、手が空いていれば
//! すぐ新しいターンが始まり、作業中なら今のターンのツールの区切り（`take`）で結果に添えて届けます（届けた物は予約から
//! 消すので、二重にならない）。人やエージェントが止めた作業は起こしません（次の依頼に「止めた」とだけ添える）。
//!
//! 知らせは型（[`News`]）で持ち、予約の表には JSON で書きます（[`News::encode`]）。モデルに渡す英語は
//! [`News::model_text`]、画面の文は画面が文言から組み立てます（作業の id・種類・終わり方・出力の行）。
//!
//! 作業の id（`bg-<起動の印>-<番号>`）には起動ごとの印を付け、開き直したあとに前の起動の知らせが届いても、今の起動の
//! 別の作業を指さないようにします。
//!
//! 出力の置き場: 出力はデータ領域の一時の置き場（`set_output_dir`）のファイルに書き、メモリには終わりの
//! `TAIL_BYTES` だけを持ちます（終わった作業がいくつ残っても、メモリは増えすぎない）。`background_output` はファイルから
//! 読みます。ファイルは作業を片付けた・エージェントを消した・アプリを閉じたときに消し、次の起動でも置き場ごと片付けます。
//!
//! 予約の表への書き込み: monitor の行はメモリで数え、表へは `MONITOR_BATCH_SECS` 秒のまとめごとに 1 回だけ
//! 書きます（まとめの終わりに、起こす知らせとして書く）。終わった・止めた・取り出した・閉じるときはすぐ書きます。表を
//! 書く間は作業の一覧の Mutex を握らず（画面の糸を待たせない）、書く順は `writes` の Mutex でそろえます。

use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use crate::scheduled::{By, Scheduled};
use crate::tools::ToolResult;

/// 軽い写し（`Background::brief`）に入れる、出力の最後の行の長さの上限（字数）。
const BRIEF_CHARS: usize = 120;
/// 最後の行を探すときに読む、出力の終わりのバイト数（出力全部を字にしないため）。
const BRIEF_SCAN_BYTES: usize = 4096;

/// 出力の最後の空でない行（`BRIEF_CHARS` 字まで）。
fn last_line(output: &[u8]) -> String {
    let start = output.len().saturating_sub(BRIEF_SCAN_BYTES);
    String::from_utf8_lossy(&output[start..])
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(BRIEF_CHARS).collect())
        .unwrap_or_default()
}

/// 出力の終わりの `lines` 行を字にします。結果は、出力の全部を字にして `str::lines` で分け、終わりの
/// `lines` 行を `\n` でつないだ物と同じです（`\r\n` の `\r` を落とす・終わりの改行は行に数えない、も同じ）。
/// 全部は字にせず、後ろから `lines + 1` 個目の改行のすぐあと（行の頭）から字にします。そこから先の行は、
/// 全部を分けたときの終わりの行と同じなので、結果は変わりません。
fn text_tail(output: &[u8], lines: usize) -> String {
    let mut seen = 0;
    let start = output
        .iter()
        .rposition(|byte| {
            if *byte == b'\n' {
                seen += 1;
            }
            seen > lines
        })
        .map_or(0, |at| at + 1);
    let text = String::from_utf8_lossy(&output[start..]);
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// 出力のファイルの置き場が無いとき（データ領域が無い・テスト）に、メモリに貯めておく出力の長さ。超えたら古いほうを
/// 捨てます。
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// 出力をファイルに置くときに、メモリにも持つ出力の終わりの長さ（画面のターミナルの欄・タスクのカード・知らせの終わりの
/// 行に使う。全部は `background_output` がファイルから読む）。
const TAIL_BYTES: usize = 32 * 1024;
/// 出力のファイル 1 つの長さの上限。超えたら前のファイルを 1 つだけ残して新しいファイルに書き（古い物から捨てる）、
/// ディスクを使いすぎないようにします（`background_output` が読めるのは、最後の 1〜2 つのファイルの分）。
const LOG_SEGMENT_BYTES: u64 = 4 * 1024 * 1024;
/// monitor の stdout の、改行の来ていない行を持つ長さの上限。超えた分は、改行が来るまで捨てます（知らせの 1 行は
/// `NEWS_LINE_CHARS` 字で切るので、知らせに出る字は減らない。全部は出力のファイルに残る）。
const MAX_PARTIAL_BYTES: usize = 8 * 1024;
/// 出力が来たときの描き直しを、まとめて頼む間隔（塊ごとに描き直さない。終わった・知らせを入れたときはすぐ描く）。
const OUTPUT_REPAINT_AFTER: Duration = Duration::from_secs(MONITOR_BATCH_SECS);
/// 読むときの既定の行数と、いちどに読める行数。
const DEFAULT_LINES: usize = 100;
const MAX_LINES: usize = 2000;

/// 裏のコマンドが終わった知らせに添える、出力の終わりの行数（アプリを開き直したあとも、知らせだけで分かるように）。
const NEWS_TAIL_LINES: usize = 20;
/// 知らせに入れる 1 行の長さの上限（字数）。
const NEWS_LINE_CHARS: usize = 500;
/// monitor の 1 回の知らせにまとめる行の上限。超えた分は数だけ書き、`background_output` で読ませる。
pub(crate) const MONITOR_MAX_LINES_PER_NEWS: usize = 40;
/// monitor の行を、起こす前にまとめて待つ秒（続けて出た行を 1 回の知らせにする。起こしすぎをこれで抑える）。
pub(crate) const MONITOR_BATCH_SECS: u64 = 2;
/// monitor の締め切りの既定と上限（ミリ秒。Claude Code の Monitor と同じ 5 分と 30 分）。`persistent` の物には無い。
pub(crate) const MONITOR_DEFAULT_TIMEOUT_MS: u64 = 5 * 60 * 1000;
pub(crate) const MONITOR_MAX_TIMEOUT_MS: u64 = 30 * 60 * 1000;
/// 子が終わった・止めたあと、裏の孫が出力を握っていても読み続ける時間の上限（過ぎたら読む仕事を止める）。
const DRAIN_GRACE: Duration = Duration::from_millis(500);
/// 止めるとき、グループに SIGTERM を送ってからシェルが終わるのを待つ上限。グループは `ProcessGroupGuard` が
/// `TERM_GRACE`（1 秒）のあと SIGKILL で止めるので、ふつうはそれより前に終わる。過ぎたらシェルだけを強く止める。
const STOP_WAIT: Duration = Duration::from_secs(3);
/// アプリを閉じたので止めた知らせを、閉じた時刻から何秒あとの予約として入れるか。予約の表は過ぎた時刻（今と同じ
/// 時刻も）では入れられず、すぐ送る形（`add_due`）で入れると開き直したときに遅れを見ない（何日もあとに開いても
/// 届く）ので、いちばん近い先の 1 秒にする。閉じる途中の見回りで送らず、開き直したときの見回りで 5 分の遅れを見る。
const REOPEN_WAKE_DELAY_SECS: u64 = 1;
/// 作業の id に付ける、起動ごとの印の字数（16 進）。
const LAUNCH_TAG_CHARS: usize = 6;
/// 予約の表に書く知らせの JSON の版（読めない物は前の版の字の知らせとして扱う）。
const NEWS_FORMAT: u64 = 1;

pub(crate) const OUTPUT_TOOL: &str = "background_output";
pub(crate) const STOP_TOOL: &str = "stop_background";
pub(crate) const MONITOR_TOOL: &str = "monitor";

/// 作業の状態。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JobState {
    Running,
    /// 終わった。終了コード（シグナルで終わったときは無し）。
    Exited(Option<i32>),
    /// 止めた。
    Stopped,
    /// 起動か待つのに失敗した。
    Failed(String),
}

impl JobState {
    pub(crate) fn running(&self) -> bool {
        matches!(self, Self::Running)
    }

    /// エージェントに見せる言い方。
    fn describe(&self) -> String {
        match self {
            Self::Running => "running".to_owned(),
            Self::Exited(Some(code)) => format!("exited with code {code}"),
            Self::Exited(None) => "ended by a signal".to_owned(),
            Self::Stopped => "stopped".to_owned(),
            Self::Failed(error) => format!("failed: {error}"),
        }
    }
}

/// 作業の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobKind {
    /// `run_command` の `run_in_background`。終わったら起こす。
    Command,
    /// `monitor` とプラグインの monitor。stdout の行を知らせ、締め切りまで（`persistent` なら止めるまで）動く。
    Monitor,
}

impl JobKind {
    /// 予約の表に書く名前。
    fn storage(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Monitor => "monitor",
        }
    }

    fn from_storage(name: &str) -> Option<Self> {
        match name {
            "command" => Some(Self::Command),
            "monitor" => Some(Self::Monitor),
            _ => None,
        }
    }

    /// モデルに渡す名前。
    fn model_name(self) -> &'static str {
        match self {
            Self::Command => "Background command",
            Self::Monitor => "Monitor",
        }
    }
}

/// 作業が終わったわけ（終わる前に決まる物は、止める頼みのときに書く）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndCause {
    /// 動いている・自分で終わった。
    Natural,
    /// monitor の締め切りが来た（起こす）。
    Deadline,
    /// 人かエージェントが止めた（起こさない。まだ届けていない知らせも取り消し、行も捨てる）。
    Cancelled,
    /// エージェントをアーカイブしたので止めた（止まったことでは起こさない。まだ届けていない行は予約に残し、戻したら届ける）。
    Archived,
    /// アプリを閉じる（monitor。止まったことでは起こさない。まだ届けていない行は予約に残し、開き直したら届ける）。
    Closing,
    /// アプリを閉じたので止めた（裏のコマンド。開き直したら「アプリを閉じたので止めた」を届ける）。
    AppClosed,
}

impl EndCause {
    /// 止まったこと自体では起こさない終わりか。
    fn quiet(self) -> bool {
        matches!(self, Self::Cancelled | Self::Archived | Self::Closing)
    }
}

/// 知らせの、作業の終わり方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NewsEnd {
    /// 終わった（終了コード。シグナルで終わったときは無し）。
    Exited(Option<i32>),
    /// 止めた（人・エージェント・アーカイブ・アプリを閉じた）。
    Stopped,
    /// monitor の締め切りが来たので止めた。
    Deadline,
    /// アプリを閉じたので止めた（裏のコマンド）。
    AppClosed,
    /// 起動か待つのに失敗した（失敗の文は原文のまま）。
    Failed(String),
}

impl NewsEnd {
    fn model_text(&self) -> String {
        match self {
            Self::Exited(Some(code)) => format!("exited with code {code}"),
            Self::Exited(None) => "ended by a signal".to_owned(),
            Self::Stopped | Self::Deadline => "stopped".to_owned(),
            Self::AppClosed => {
                "stopped because the app was closed (start it again if you still need it)"
                    .to_owned()
            }
            Self::Failed(error) => format!("failed: {error}"),
        }
    }

    fn encode(&self) -> Value {
        match self {
            Self::Exited(code) => json!({"type": "exited", "code": code}),
            Self::Stopped => json!({"type": "stopped"}),
            Self::Deadline => json!({"type": "deadline"}),
            Self::AppClosed => json!({"type": "app_closed"}),
            Self::Failed(error) => json!({"type": "failed", "error": error}),
        }
    }

    fn decode(value: &Value) -> Option<Self> {
        Some(match value["type"].as_str()? {
            "exited" => Self::Exited(
                value["code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok()),
            ),
            "stopped" => Self::Stopped,
            "deadline" => Self::Deadline,
            "app_closed" => Self::AppClosed,
            "failed" => Self::Failed(value["error"].as_str().unwrap_or_default().to_owned()),
            _ => return None,
        })
    }
}

/// 1 つの作業の、まだ届けていない知らせ（予約の表にはこれを JSON で書く。画面とモデルは、それぞれここから文を作る）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct News {
    /// 作業の id（`bg-<起動の印>-<番号>`）。
    pub id: String,
    pub kind: JobKind,
    /// 説明（無ければコマンド。原文のまま）。
    pub label: String,
    /// monitor が出した行（原文のまま。`MONITOR_MAX_LINES_PER_NEWS` 行まで）。
    pub lines: Vec<String>,
    /// 入りきらなかった行の数（`background_output` で読める）。
    pub omitted: usize,
    /// 終わったなら、その終わり方。
    pub end: Option<NewsEnd>,
    /// 終わったコマンドの出力の終わりの行（原文のまま）。
    pub tail: Vec<String>,
}

impl News {
    /// モデルに渡す英語（作業ごとの行。頭の文と読み方は [`news_body`] が付ける）。
    pub(crate) fn model_text(&self) -> String {
        let mut parts = Vec::new();
        if !self.lines.is_empty() || self.omitted > 0 {
            let mut text = format!("- Monitor {} ({}) printed:", self.id, self.label);
            for line in &self.lines {
                text.push_str("\n  ");
                text.push_str(line);
            }
            if self.omitted > 0 {
                text.push_str(&format!(
                    "\n  ... and {} more lines (read them with {OUTPUT_TOOL})",
                    self.omitted
                ));
            }
            parts.push(text);
        }
        if let Some(end) = &self.end {
            let mut text = format!(
                "- {} {} ({}): {}.",
                self.kind.model_name(),
                self.id,
                self.label,
                end.model_text()
            );
            if *end == NewsEnd::Deadline {
                text.push_str(
                    " It reached its deadline. Start it again with monitor if you still need it.",
                );
            }
            if !self.tail.is_empty() {
                text.push_str("\n  Last lines of its output:");
                for line in &self.tail {
                    text.push_str("\n  ");
                    text.push_str(line);
                }
            }
            parts.push(text);
        }
        parts.join("\n")
    }

    /// 予約の表に書く形。
    pub(crate) fn encode(&self) -> String {
        json!({
            "format": NEWS_FORMAT,
            "id": self.id,
            "kind": self.kind.storage(),
            "label": self.label,
            "lines": self.lines,
            "omitted": self.omitted,
            "end": self.end.as_ref().map(NewsEnd::encode),
            "tail": self.tail,
        })
        .to_string()
    }

    fn decode(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        if value["format"].as_u64() != Some(NEWS_FORMAT) {
            return None;
        }
        let strings = |key: &str| -> Vec<String> {
            value[key]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let end = match &value["end"] {
            Value::Null => None,
            end => Some(NewsEnd::decode(end)?),
        };
        Some(Self {
            id: value["id"].as_str()?.to_owned(),
            kind: JobKind::from_storage(value["kind"].as_str()?)?,
            label: value["label"].as_str().unwrap_or_default().to_owned(),
            lines: strings("lines"),
            omitted: value["omitted"].as_u64().unwrap_or(0) as usize,
            end,
            tail: strings("tail"),
        })
    }
}

/// 予約の表から読んだ知らせ。前の版は、モデルに渡す英語をそのまま書いていた。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stored {
    News(News),
    /// 前の版が書いた字の知らせ（モデルにはそのまま渡す）。
    Legacy(String),
}

impl Stored {
    /// 予約の表の本文を読みます（型で読めなければ、前の版の字の知らせ）。
    pub(crate) fn decode(text: &str) -> Self {
        News::decode(text).map_or_else(|| Self::Legacy(text.to_owned()), Self::News)
    }

    pub(crate) fn model_text(&self) -> String {
        match self {
            Self::News(news) => news.model_text(),
            Self::Legacy(text) => text.clone(),
        }
    }
}

/// 知らせを、モデルに渡す作業ごとの行にします。
pub(crate) fn model_items(items: &[Stored]) -> String {
    items
        .iter()
        .map(Stored::model_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// データ領域の中の、裏の作業の出力のファイルの置き場（一時の物。起動のたびに片付ける）。
pub(crate) fn output_dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join("tmp").join("background")
}

/// 起動ごとの印（`LAUNCH_TAG_CHARS` 字の 16 進。起動をまたいで作業の id が重ならないように）。
fn launch_tag() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..LAUNCH_TAG_CHARS].to_owned()
}

/// 画面に出すための、作業の写し。
#[derive(Clone, Debug)]
pub(crate) struct JobView {
    pub id: String,
    pub command: String,
    pub description: Option<String>,
    pub state: JobState,
    pub elapsed: Duration,
    pub output: String,
    pub truncated: bool,
}

struct Job {
    id: String,
    agent: String,
    kind: JobKind,
    command: String,
    description: Option<String>,
    /// この作業を始めた、エージェントの作業の ID（`work_words::Work`）。分からなければ空。
    work: String,
    state: JobState,
    started: Instant,
    ended: Option<Instant>,
    /// 出力の終わり（ファイルに置くときは `TAIL_BYTES`、置けないときは `MAX_OUTPUT_BYTES` まで）。
    output: Vec<u8>,
    /// メモリの出力から古いほうを捨てたか。
    truncated: bool,
    /// 出力の全部を書くファイル（置き場が無い・作れなかったときは無し）。
    log: Option<Arc<Mutex<OutputLog>>>,
    /// 送ると止まる。落としても止まる。
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    /// 終わったことをエージェントに知らせたか。
    reported: bool,
    end: EndCause,
    /// monitor の stdout の、まだ改行の来ていない行。
    partial: Vec<u8>,
    /// monitor の、まだ届けていない行（`MONITOR_MAX_LINES_PER_NEWS` まで）と、入りきらなかった行の数。
    events: Vec<String>,
    omitted: usize,
    /// monitor が 1 行でも出したか。
    emitted: bool,
    /// まだ届けていない知らせ（予約の表の ID）。
    wake: Option<String>,
    /// 予約の表にまだ書いていない行があり、それが入り始めた時刻（`MONITOR_BATCH_SECS` 秒たったら書く）。
    pending: Option<Instant>,
    /// エージェントを消したので、終わったら一覧から外す。
    orphan: bool,
    /// 出力の通しの長さ（出力の版。画面の終わりの行の控えに使う）。
    total: u64,
    /// 画面に出した出力の終わりの行の控え（出力の版・行の数・字）。出力が増えるまでファイルを読み直さない。
    tail_cache: Option<(u64, usize, String, Instant)>,
    /// シェルが自分で終わった終わり方（出力を読み終えて `finish` するまでの間だけ意味がある。閉じるときに、閉じる前に
    /// 終わっていた物の終了コードを優先して届けるため）。
    exited: Option<JobState>,
}

impl Job {
    fn new(id: String, agent: &str, kind: JobKind, command: &str) -> Self {
        Self {
            id,
            agent: agent.to_owned(),
            kind,
            command: command.to_owned(),
            description: None,
            work: String::new(),
            state: JobState::Running,
            started: Instant::now(),
            ended: None,
            output: Vec::new(),
            truncated: false,
            log: None,
            stop: None,
            reported: false,
            end: EndCause::Natural,
            partial: Vec::new(),
            events: Vec::new(),
            omitted: 0,
            emitted: false,
            wake: None,
            pending: None,
            orphan: false,
            total: 0,
            tail_cache: None,
            exited: None,
        }
    }

    /// メモリに持つ出力の上限。
    fn output_limit(&self) -> usize {
        if self.log.is_some() {
            TAIL_BYTES
        } else {
            MAX_OUTPUT_BYTES
        }
    }

    /// 出力をメモリの終わりに足します。上限の 2 倍を超えたら上限まで詰めます（塊ごとに詰め直さない）。
    fn push_output(&mut self, bytes: &[u8]) {
        self.output.extend_from_slice(bytes);
        self.total += bytes.len() as u64;
        let limit = self.output_limit();
        if self.output.len() > limit * 2 {
            self.trim_output();
        }
    }

    /// メモリの出力を上限まで詰めます（切る位置は字の頭まで進める）。
    fn trim_output(&mut self) {
        let limit = self.output_limit();
        if self.output.len() > limit {
            let cut = char_start(&self.output, self.output.len() - limit);
            self.output.drain(..cut);
            self.output.shrink_to(limit);
            self.truncated = true;
        }
    }

    /// monitor の stdout の塊から行を拾います。改行を探すのは足した塊の中だけで、改行の来ていない行は
    /// `MAX_PARTIAL_BYTES` まで持ちます。行が増えたら真。
    fn scan_lines(&mut self, bytes: &[u8]) -> bool {
        let before = self.events.len() + self.omitted;
        let mut rest = bytes;
        while let Some(at) = rest.iter().position(|byte| *byte == b'\n') {
            self.keep_partial(&rest[..at]);
            let line = std::mem::take(&mut self.partial);
            self.push_event(&line);
            rest = &rest[at + 1..];
        }
        self.keep_partial(rest);
        self.events.len() + self.omitted != before
    }

    /// 改行の来ていない行に足します（`MAX_PARTIAL_BYTES` を超えた分は捨てる）。
    fn keep_partial(&mut self, bytes: &[u8]) {
        let room = MAX_PARTIAL_BYTES.saturating_sub(self.partial.len());
        let end = if bytes.len() > room {
            // 上限で切るときは、字の途中で切らない。
            char_end(bytes, room)
        } else {
            bytes.len()
        };
        self.partial.extend_from_slice(&bytes[..end]);
    }

    fn view(&self) -> JobView {
        JobView {
            id: self.id.clone(),
            command: self.command.clone(),
            description: self.description.clone(),
            state: self.state.clone(),
            elapsed: self.ended.unwrap_or_else(Instant::now) - self.started,
            output: String::from_utf8_lossy(&self.output).into_owned(),
            truncated: self.truncated,
        }
    }

    /// 知らせに書く名前（説明があれば説明）。
    fn label(&self) -> &str {
        self.description.as_deref().unwrap_or(&self.command)
    }

    /// monitor の 1 行を、まだ届けていない行に足します（空の行は数えない）。
    fn push_event(&mut self, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        let line = text.trim_end_matches('\r').trim_end();
        if line.trim().is_empty() {
            return;
        }
        self.emitted = true;
        if self.events.len() < MONITOR_MAX_LINES_PER_NEWS {
            self.events.push(clip(line));
        } else {
            self.omitted += 1;
        }
    }

    /// 終わったことだけで起こすか。コマンドはいつも。monitor は、条件の行を出して 0 で終わった（ふつうの終わり）なら
    /// 起こさない（行の知らせで起きるので、1 回で済む）。締め切り・失敗・何も出さずに終わったときは起こす。止めた・
    /// アーカイブした・アプリを閉じたときは起こさない。
    fn end_wakes(&self) -> bool {
        if self.state.running() || self.reported || self.end.quiet() {
            return false;
        }
        match self.kind {
            JobKind::Command => true,
            JobKind::Monitor => {
                self.end != EndCause::Natural
                    || self.state != JobState::Exited(Some(0))
                    || !self.emitted
            }
        }
    }

    /// 起こしたいことがあるか（人やエージェントが止めた作業は起こさない）。
    fn wants_wake(&self) -> bool {
        self.end != EndCause::Cancelled
            && (!self.events.is_empty() || self.omitted > 0 || self.end_wakes())
    }

    /// 終わり方。
    fn news_end(&self) -> NewsEnd {
        // シェルが自分で終わったが、まだ `finish` していない間は、その終わり方で見る。
        let state = match (&self.state, &self.exited) {
            (JobState::Running, Some(exited)) => exited,
            _ => &self.state,
        };
        match (state, self.end) {
            (_, EndCause::Deadline) => NewsEnd::Deadline,
            // 閉じる前に自分で終わっていた物（終了コードがある・失敗した）は、その終わり方を届ける。
            (JobState::Exited(Some(code)), EndCause::AppClosed) => NewsEnd::Exited(Some(*code)),
            (JobState::Failed(error), EndCause::AppClosed) => NewsEnd::Failed(error.clone()),
            (_, EndCause::AppClosed) => NewsEnd::AppClosed,
            (JobState::Exited(code), _) => NewsEnd::Exited(*code),
            (JobState::Failed(error), _) => NewsEnd::Failed(error.clone()),
            _ => NewsEnd::Stopped,
        }
    }

    /// まだ届けていない知らせ（無ければ `None`）。止めた作業も「止めた」とだけ書く（前からの次の依頼への添え）。
    fn news(&self) -> Option<News> {
        self.news_with(!self.state.running() && !self.reported)
    }

    /// 終わったことにした知らせ（アプリを閉じるとき。プロセスが止まる前に、止めたことを予約に入れておく）。
    fn news_as_ended(&self) -> Option<News> {
        self.news_with(!self.reported)
    }

    fn news_with(&self, ended: bool) -> Option<News> {
        if self.events.is_empty() && self.omitted == 0 && !ended {
            return None;
        }
        let tail = if ended && self.kind == JobKind::Command && self.end != EndCause::Cancelled {
            tail_lines(&self.output, NEWS_TAIL_LINES)
        } else {
            Vec::new()
        };
        Some(News {
            id: self.id.clone(),
            kind: self.kind,
            label: self.label().to_owned(),
            lines: self.events.clone(),
            omitted: self.omitted,
            end: ended.then(|| self.news_end()),
            tail,
        })
    }

    /// 届けられなかった知らせを戻します（届けた印を外し、行を前に足す。上限を超えた分は数だけ）。
    fn restore(&mut self, news: News) {
        if news.end.is_some() {
            self.reported = false;
        }
        let mut lines = news.lines;
        lines.append(&mut self.events);
        let over = lines.len().saturating_sub(MONITOR_MAX_LINES_PER_NEWS);
        lines.truncate(MONITOR_MAX_LINES_PER_NEWS);
        self.events = lines;
        self.omitted += news.omitted + over;
    }
}

/// 1 行を `NEWS_LINE_CHARS` 字までにします。
fn clip(line: &str) -> String {
    if line.chars().count() <= NEWS_LINE_CHARS {
        return line.to_owned();
    }
    let mut text: String = line.chars().take(NEWS_LINE_CHARS).collect();
    text.push('…');
    text
}

/// 出力の終わりの `lines` 行（空の行を除く。1 行は `NEWS_LINE_CHARS` 字まで）。
fn tail_lines(output: &[u8], lines: usize) -> Vec<String> {
    let text = String::from_utf8_lossy(output);
    let all: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = all.len().saturating_sub(lines);
    all[start..].iter().map(|line| clip(line)).collect()
}

/// 作業の出力の全部を書くファイル。`LOG_SEGMENT_BYTES` を超えたら、今のファイルを `.old` に替えて新しく書き始めます
/// （前の `.old` は捨てる）。stdout と stderr の読み手がこの Mutex を握って書き、そのままメモリの終わりにも足すので、
/// ファイルとメモリの順はそろいます。
struct OutputLog {
    path: PathBuf,
    file: Option<std::fs::File>,
    /// 今のファイルに書いた長さ。
    written: u64,
    /// ファイルに書けた出力の長さ（初めからの通し。捨てた古い物も数える）。
    logged: u64,
    /// 前のファイル（`.old`）があるか。
    rotated: bool,
    /// 古い物を捨てたか（`.old` を上書きした）。
    dropped: bool,
    /// 書けなくなった（ディスクがいっぱいなど）。書けた所までは読め、そのあとはメモリの終わりを合わせる。
    broken: bool,
    /// ファイルを消した（もう読まない）。
    discarded: bool,
}

/// 後ろから読むときの 1 回の長さ。
const LOG_READ_BLOCK: u64 = 64 * 1024;

impl OutputLog {
    fn create(path: PathBuf) -> Option<Self> {
        let file = std::fs::File::create(&path).ok()?;
        Some(Self {
            path,
            file: Some(file),
            written: 0,
            logged: 0,
            rotated: false,
            dropped: false,
            broken: false,
            discarded: false,
        })
    }

    fn old_path(&self) -> PathBuf {
        self.path.with_extension("old")
    }

    fn write(&mut self, bytes: &[u8]) {
        if self.broken || self.file.is_none() {
            return;
        }
        if self.written > 0 && self.written + bytes.len() as u64 > LOG_SEGMENT_BYTES {
            self.file = None;
            // 替えられなければ、今のファイルは書けた所までのまま残す（作り直して空にしない）。
            if std::fs::rename(&self.path, self.old_path()).is_err() {
                self.broken = true;
                return;
            }
            self.dropped |= self.rotated;
            self.rotated = true;
            self.written = 0;
            match std::fs::File::create(&self.path) {
                Ok(file) => self.file = Some(file),
                Err(_) => {
                    self.broken = true;
                    return;
                }
            }
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if file.write_all(bytes).is_ok() {
            self.written += bytes.len() as u64;
            self.logged += bytes.len() as u64;
        } else {
            // 途中まで書けた分は切り戻し、書けた所（`logged`）とファイルの中身をそろえる。
            let _ = file.set_len(self.written);
            self.file = None;
            self.broken = true;
        }
    }

    /// 読む順のファイル（前のファイル、今のファイル）。
    fn paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if self.rotated {
            paths.push(self.old_path());
        }
        paths.push(self.path.clone());
        paths
    }

    /// 書いた出力の全部と、古い物を捨てたか。無い・読めないファイルは空として読む。消したあとは `None`。
    fn read(&self) -> Option<(Vec<u8>, bool)> {
        if self.discarded {
            return None;
        }
        let mut bytes = Vec::new();
        for path in self.paths() {
            if let Ok(read) = std::fs::read(path) {
                bytes.extend(read);
            }
        }
        self.skip_cut_char(&mut bytes);
        Some((bytes, self.dropped))
    }

    /// 古い物を捨てたあとの `.old` は、書いた塊の切れ目（字の途中のこともある）から始まるので、読む頭を字の頭まで
    /// 進めます（頭が字の途中だと、字にしたときに置き換えの字が出る）。
    fn skip_cut_char(&self, bytes: &mut Vec<u8>) {
        if self.dropped {
            let start = char_start(bytes, 0);
            bytes.drain(..start);
        }
    }

    /// 書いた出力の終わり（`lines` 行より多くの改行が入るか、初めまで）。後ろから `LOG_READ_BLOCK` ずつ読み、全部は
    /// 読みません。消したあとは `None`。
    fn read_tail(&self, lines: usize) -> Option<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        if self.discarded {
            return None;
        }
        // 新しい物から読んだ塊（あとで逆にしてつなぐ）。
        let mut blocks: Vec<Vec<u8>> = Vec::new();
        let mut newlines = 0;
        'files: for path in self.paths().into_iter().rev() {
            let Ok(mut file) = std::fs::File::open(path) else {
                continue;
            };
            let mut at = file.metadata().map_or(0, |meta| meta.len());
            while at > 0 {
                let size = at.min(LOG_READ_BLOCK);
                at -= size;
                let mut block = vec![0; size as usize];
                if file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut block).is_err() {
                    break 'files;
                }
                newlines += block.iter().filter(|byte| **byte == b'\n').count();
                blocks.push(block);
                if newlines > lines {
                    break 'files;
                }
            }
        }
        let mut bytes: Vec<u8> = blocks.into_iter().rev().flatten().collect();
        self.skip_cut_char(&mut bytes);
        Some(bytes)
    }

    /// ファイルを消します（もう書かない）。
    fn discard(&mut self) {
        self.file = None;
        self.broken = true;
        self.discarded = true;
        let _ = std::fs::remove_file(&self.path);
        if self.rotated {
            let _ = std::fs::remove_file(self.old_path());
        }
    }
}

/// ファイルに書けた出力（通しの `logged` までの物）に、メモリの終わり（通しの `total` までの物）のうちファイルに
/// 無い分を足します。ファイルが書けなくなったあとの出力も読めるように。間が抜けたら真も返します。
fn merge_output(mut file: Vec<u8>, logged: u64, memory: &[u8], total: u64) -> (Vec<u8>, bool) {
    let memory_start = total.saturating_sub(memory.len() as u64);
    if logged >= total {
        return (file, false);
    }
    let gap = logged < memory_start;
    let from = logged.saturating_sub(memory_start) as usize;
    file.extend_from_slice(&memory[from.min(memory.len())..]);
    (file, gap)
}

/// `bytes[at..]` が字の途中から始まらないよう、`at` を UTF-8 の字の頭まで進めます（続きのバイトを飛ばす）。
fn char_start(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && (bytes[at] & 0b1100_0000) == 0b1000_0000 {
        at += 1;
    }
    at
}

/// `bytes[..end]` が字の途中で終わらないよう、`end` を字の頭まで戻します（`end` が字の頭ならそのまま）。
fn char_end(bytes: &[u8], mut end: usize) -> usize {
    while end > 0 && end < bytes.len() && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
        end -= 1;
    }
    end
}

fn lock_log(log: &Mutex<OutputLog>) -> MutexGuard<'_, OutputLog> {
    log.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 予約の表への書き込み（作業の一覧の Mutex の中で決め、外で書く）。
enum WakeWrite {
    /// 知らせを消す（予約の ID）。
    Remove(String),
    /// 知らせを入れるか書き換える。`job` は今の起動の作業（無ければ前の起動の物で、入れるだけ）。`wake` は今の知らせ。
    Put {
        job: Option<String>,
        agent: String,
        wake: Option<String>,
        body: String,
        /// 書き換えるときに、時刻を待たずに送るか（コマンドと、終わった monitor）。
        due: bool,
        /// アプリを閉じたので止めた知らせ。新しく入れるときは時刻を待つ形で入れ、開き直したときの見回りで遅れを見る
        /// （すぐ送る形で入れると、何日もあとに開いても届いてしまう）。
        reopen: bool,
    },
}

/// 知らせの頭（ターンの区切り・次の依頼・起こすとき、どれも同じ）。
const NEWS_HEAD: &str =
    "News from your background commands and monitors (this is not from the user):";

#[derive(Default)]
struct Inner {
    jobs: Vec<Job>,
    next: u64,
    /// この起動の印（初めて id を振るときに決める）。
    launch: String,
    repaint: Option<crate::wake::Repaint>,
    /// 知らせを入れる予約の表（アプリが `set_wakes` でつなぐ。無ければ起こさず、次の依頼とターンの区切りにだけ添える）。
    wakes: Option<Scheduled>,
    /// この起動の間に始めた（始めようとした）プラグインの monitor（エージェントと、プラグインと名前の組）。
    plugin_monitors: HashSet<(String, String)>,
    /// 出力のファイルの置き場（アプリが `set_output_dir` で決める。無ければメモリにだけ持つ）。
    output_dir: Option<PathBuf>,
    /// テストでは利用者のシェルを通さず `/bin/sh` で動かす。
    #[cfg(test)]
    test_shell: bool,
}

impl Inner {
    /// 新しい作業の id（`bg-<起動の印>-<番号>`）。
    fn next_id(&mut self) -> String {
        if self.launch.is_empty() {
            self.launch = launch_tag();
        }
        self.next += 1;
        format!("bg-{}-{}", self.launch, self.next)
    }
}

/// 動かす物。
struct Spawn<'a> {
    agent: &'a str,
    kind: JobKind,
    command: &'a str,
    description: Option<String>,
    workspace: &'a Path,
    /// 締め切り（monitor だけ。`persistent` とプラグインの monitor は無し）。
    limit: Option<Duration>,
}

/// アプリで 1 つ。エージェントの実行と画面で共有します。
#[derive(Clone, Default)]
pub(crate) struct Background {
    inner: Arc<Mutex<Inner>>,
    /// 予約の表に書く順をそろえる（`inner` より先に取る。表を書く間は `inner` を握らない）。
    writes: Arc<Mutex<()>>,
    /// 作業が終わるたびに鳴らす（テストが終わりを合図で待つため）。
    ended: Arc<tokio::sync::Notify>,
    /// 予約の表に書いた回数（テストで数える）。
    #[cfg(test)]
    wrote: Arc<std::sync::atomic::AtomicUsize>,
}

/// 受け取った知らせ。作業が途中で止まって会話に残らなかったときに失わないよう、[`Self::delivered`] を呼ばずに捨てると
/// 元に戻します（[`Background::put_back`]。手の空いたエージェントは、その知らせで起きる）。
#[must_use]
pub(crate) struct Notice {
    background: Background,
    agent: String,
    news: Vec<News>,
}

impl Notice {
    /// モデルに渡す文（囲み付き）。
    pub(crate) fn text(&self) -> String {
        let items: Vec<Stored> = self.news.iter().cloned().map(Stored::News).collect();
        crate::scheduled::background_text(&model_items(&items))
    }

    /// モデルに届いたか、次の依頼で読む会話に残した。もう戻しません。
    pub(crate) fn delivered(mut self) {
        self.news.clear();
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        if !self.news.is_empty() {
            self.background
                .put_back(&self.agent, std::mem::take(&mut self.news));
        }
    }
}

/// 中身ではなく、同じ物を指しているかを比べます。
impl PartialEq for Background {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Background {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 予約の表に書く順の Mutex（`inner` より先に取る）。
    fn writes(&self) -> MutexGuard<'_, ()> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn set_repaint(&self, ctx: crate::wake::Repaint) {
        self.lock().repaint = Some(ctx);
    }

    /// 出力のファイルの置き場を決めます（アプリの起動のとき）。前の起動が残したファイルは片付けます。置き場の中を
    /// どれも前の起動の物とみなせるのは、同じデータ領域でアプリが 1 つしか動かないから（`main.rs` が起動の初めに
    /// `single_instance::acquire` を取り、2 つ目の起動は 1 つ目の窓を前に出して終わる。`src/single_instance.rs`）。
    /// 鍵を取れないまま動くのはデータ領域に書けないときで、そのときはこの置き場も作れない見込み。この決まりが変わる
    /// ときは、ここで消すのをやめ、起動ごとの印（`launch`）の付いた物だけを片付けること。
    pub(crate) fn set_output_dir(&self, dir: PathBuf) {
        let _ = std::fs::remove_dir_all(&dir);
        let made = std::fs::create_dir_all(&dir).is_ok();
        self.lock().output_dir = made.then_some(dir);
    }

    /// 知らせを入れる予約の表をつなぎます（アプリの起動のとき）。
    pub(crate) fn set_wakes(&self, scheduled: Scheduled) {
        self.lock().wakes = Some(scheduled);
    }

    /// テストで、利用者のシェルを通さず `/bin/sh` で動かします（`HISTFILE=/dev/null`）。
    #[cfg(test)]
    pub(crate) fn use_test_shell(&self) {
        self.lock().test_shell = true;
    }

    fn repaint(&self) {
        if let Some(ctx) = self.lock().repaint.clone() {
            ctx.request_repaint();
        }
    }

    /// 裏でコマンドを起動して ID を返します。tokio の実行の中で呼びます。
    pub(crate) fn start(
        &self,
        agent: &str,
        command: &str,
        description: Option<String>,
        workspace: &Path,
    ) -> Result<String, String> {
        self.spawn(Spawn {
            agent,
            kind: JobKind::Command,
            command,
            description,
            workspace,
            limit: None,
        })
    }

    /// コマンド `id` を、エージェントの作業 `work` が始めた。
    pub(crate) fn belongs_to(&self, id: &str, work: &str) {
        if let Some(job) = self.lock().jobs.iter_mut().find(|job| job.id == id) {
            work.clone_into(&mut job.work);
        }
    }

    /// 知らせが全部、エージェントの 1 つの作業が始めたコマンドの終わりなら、その作業の ID。monitor の知らせや、
    /// ほかの作業のコマンドが混ざっていれば `None`。
    pub(crate) fn work_of(&self, news: &[News]) -> Option<String> {
        let inner = self.lock();
        let work = |news: &News| {
            let job = inner.jobs.iter().find(|job| job.id == news.id)?;
            let ended = job.kind == JobKind::Command && news.end.is_some();
            (ended && !job.work.is_empty()).then_some(&job.work)
        };
        let first = work(news.first()?)?;
        news.iter()
            .all(|news| work(news) == Some(first))
            .then(|| first.clone())
    }

    /// monitor を起動して ID を返します。`limit` は締め切り（無ければ止めるまで動く。`persistent` とプラグインの monitor）。
    pub(crate) fn start_monitor(
        &self,
        agent: &str,
        command: &str,
        description: Option<String>,
        workspace: &Path,
        limit: Option<Duration>,
    ) -> Result<String, String> {
        self.spawn(Spawn {
            agent,
            kind: JobKind::Monitor,
            command,
            description,
            workspace,
            limit,
        })
    }

    fn process(&self, command: &str, workspace: &Path) -> tokio::process::Command {
        let extra = crate::tools::plugin_bin_dirs(workspace);
        #[cfg(all(unix, test))]
        if self.lock().test_shell {
            let mut process = crate::tools::shell_command_in("/bin/sh", command, &extra);
            process.env("HISTFILE", "/dev/null");
            return process;
        }
        crate::tools::shell_command_with_path(command, &extra)
    }

    fn spawn(&self, spec: Spawn<'_>) -> Result<String, String> {
        let mut process = self.process(spec.command, spec.workspace);
        process
            .current_dir(spec.workspace)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = process
            .spawn()
            .map_err(|error| format!("コマンドを起動できません: {error}"))?;
        // シェルは自分のプロセスグループを作る（`process_group(0)`）。見張りに入れ、閉じるとき（`stop_all_groups`）と、
        // 落ちたあとの次の起動の片付け（`leftover`）でも、孫ごと止まるようにする。
        let guard = crate::tools::ProcessGroupGuard::new(&child, process.as_std().get_program());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (id, log) = {
            let mut inner = self.lock();
            let id = inner.next_id();
            let mut job = Job::new(id.clone(), spec.agent, spec.kind, spec.command);
            job.description = spec.description;
            job.stop = Some(stop);
            job.log = inner
                .output_dir
                .as_ref()
                .and_then(|dir| OutputLog::create(dir.join(format!("{id}.log"))))
                .map(|log| Arc::new(Mutex::new(log)));
            let log = job.log.clone();
            inner.jobs.push(job);
            (id, log)
        };
        let events = spec.kind == JobKind::Monitor;
        let mut readers = [
            self.drain(&id, child.stdout.take().map(boxed), events, log.clone()),
            self.drain(&id, child.stderr.take().map(boxed), false, log),
        ];
        let this = self.clone();
        let job = id.clone();
        let limit = spec.limit;
        tokio::spawn(async move {
            let deadline = async {
                match limit {
                    Some(limit) => tokio::time::sleep(limit).await,
                    None => std::future::pending().await,
                }
            };
            let (state, deadline_hit) = tokio::select! {
                status = child.wait() => match status {
                    Ok(status) => (JobState::Exited(status.code()), false),
                    Err(error) => (JobState::Failed(error.to_string()), false),
                },
                // 止めると頼まれたか、アプリを閉じて頼みの口が落ちた。
                _ = stopped => (JobState::Stopped, false),
                _ = deadline => (JobState::Stopped, true),
            };
            if state == JobState::Stopped {
                // 見張りを落とすと、グループ（孫まで）に SIGTERM を送り、`TERM_GRACE` のあと残りを SIGKILL で止める。
                drop(guard);
                if tokio::time::timeout(STOP_WAIT, child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            } else {
                // シェルが自分で終わった（閉じるときに止められたときも含む）。前景の `run_command` と同じく見張りから
                // 外し、わざと切り離した常駐の物（`nohup x &`・`cmd > log &`）は止めない。
                let mut guard = guard;
                guard.disarm();
                this.note_exited(&job, &state);
            }
            // 裏で動かした孫が出力を握っていても、待ち続けない。猶予を過ぎたら読む仕事を止める（終わった作業を
            // 画面から片付けたあとも、出力のたびに書き足して描き直し続けないように）。
            let until = tokio::time::Instant::now() + DRAIN_GRACE;
            for reader in &mut readers {
                if tokio::time::timeout_at(until, &mut *reader).await.is_err() {
                    reader.abort();
                }
            }
            this.finish(&job, state, deadline_hit.then_some(EndCause::Deadline));
        });
        self.repaint();
        Ok(id)
    }

    /// シェルが自分で終わったことを控えます（出力を読み終えて `finish` するまでの間に閉じたときのため）。
    fn note_exited(&self, id: &str, state: &JobState) {
        if let Some(job) = self.lock().jobs.iter_mut().find(|job| job.id == id) {
            job.exited = Some(state.clone());
        }
    }

    /// 作業が終わった。状態を書き、知らせを入れ直します。
    fn finish(&self, id: &str, state: JobState, cause: Option<EndCause>) {
        let _writes = self.writes();
        let (wakes, write, orphan) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone();
            let Some(job) = inner.jobs.iter_mut().find(|job| job.id == id) else {
                drop(inner);
                self.ended.notify_waiters();
                return;
            };
            job.state = state;
            job.ended = Some(Instant::now());
            job.stop = None;
            if let Some(cause) = cause {
                job.end = cause;
            }
            // 止める頼み（止めた・アーカイブ・締め切り）は、終わりのわけを先に書く。わけの無いまま止まったのは、
            // アプリを閉じて頼みの口が落ちたとき（止まったことでは起こさず、まだ届けていない行は残す）。
            if job.state == JobState::Stopped && job.end == EndCause::Natural {
                job.end = EndCause::Closing;
            }
            if !job.partial.is_empty() {
                let rest = std::mem::take(&mut job.partial);
                job.push_event(&rest);
            }
            job.trim_output();
            // 終わったら、まとめを待たずにすぐ書く（起こす直前に書く）。
            let write = wakes.is_some().then(|| plan_wake(job)).flatten();
            let orphan = job.orphan.then(|| job.log.take()).flatten();
            if job.orphan {
                inner.jobs.retain(|job| job.id != id);
            }
            (wakes, write, orphan)
        };
        if let (Some(wakes), Some(write)) = (wakes, write) {
            self.apply(&wakes, write);
        }
        if let Some(log) = orphan {
            lock_log(&log).discard();
        }
        self.ended.notify_waiters();
        self.repaint();
    }

    fn drain(
        &self,
        id: &str,
        reader: Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>,
        events: bool,
        log: Option<Arc<Mutex<OutputLog>>>,
    ) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let Some(mut reader) = reader else {
                return;
            };
            let mut chunk = [0_u8; 8192];
            // まだ予約の表に書いていない monitor の行を書く時刻。
            let mut flush_at: Option<Instant> = None;
            loop {
                let read = match flush_at {
                    Some(at) => tokio::select! {
                        read = reader.read(&mut chunk) => Some(read),
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => None,
                    },
                    None => Some(reader.read(&mut chunk).await),
                };
                match read {
                    None => flush_at = this.flush(&id, Instant::now()),
                    Some(Ok(0) | Err(_)) => break,
                    Some(Ok(read)) => {
                        let bytes = &chunk[..read];
                        // ファイルとメモリに同じ順で足す（stdout と stderr の読み手が、同じ Mutex を握って書く）。
                        let mut log = log.as_ref().map(|log| lock_log(log));
                        if let Some(log) = log.as_mut() {
                            log.write(bytes);
                        }
                        let now = Instant::now();
                        let next = this.append(&id, bytes, events, now);
                        // 予約の表に書くのは、ファイルの Mutex を外してから（`writes` を握ってファイルを消す道と
                        // 取り合わない）。
                        drop(log);
                        if let Some(next) = next {
                            flush_at = this.flush_if_due(&id, next, now);
                        }
                    }
                }
            }
        })
    }

    /// 出力を足します。monitor の行が増えたら、予約の表にはまとめの終わり（行が入り始めてから `MONITOR_BATCH_SECS`
    /// 秒）に書くので、書く時刻を返します（ここでは書かない。読み手はファイルの Mutex を外してから
    /// [`Self::flush_if_due`] で書き、まだならその時刻に [`Self::flush`] を呼ぶ）。描き直しは塊ごとには頼まず、
    /// `OUTPUT_REPAINT_AFTER` のうちに 1 回にまとめます。
    fn append(&self, id: &str, bytes: &[u8], events: bool, now: Instant) -> Option<Instant> {
        let (repaint, at) = {
            let mut inner = self.lock();
            let repaint = inner.repaint.clone();
            let job = inner.jobs.iter_mut().find(|job| job.id == id)?;
            job.push_output(bytes);
            let at = if events && job.end != EndCause::Cancelled {
                if job.scan_lines(bytes) {
                    job.pending.get_or_insert(now);
                }
                job.pending
                    .map(|since| since + Duration::from_secs(MONITOR_BATCH_SECS))
            } else {
                None
            };
            (repaint, at)
        };
        if let Some(ctx) = repaint {
            ctx.request_repaint_after(OUTPUT_REPAINT_AFTER);
        }
        at
    }

    /// 足したあとの書き込み: まとめの終わり `at` が来ていれば書き、まだならその時刻を返します。
    fn flush_if_due(&self, id: &str, at: Instant, now: Instant) -> Option<Instant> {
        if at <= now {
            self.flush(id, now)
        } else {
            Some(at)
        }
    }

    /// まとめ待ちの monitor の行を、まとめの終わり（`now` がその時刻を過ぎた）なら予約の表に書きます（書く物が無い・
    /// まだなら何もしない）。まだ書く時刻でなければ、その時刻を返します。
    fn flush(&self, id: &str, now: Instant) -> Option<Instant> {
        let _writes = self.writes();
        let (wakes, write) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone()?;
            let job = inner.jobs.iter_mut().find(|job| job.id == id)?;
            let at = job.pending? + Duration::from_secs(MONITOR_BATCH_SECS);
            if at > now {
                return Some(at);
            }
            (wakes, plan_wake(job))
        };
        if let Some(write) = write {
            self.apply(&wakes, write);
            self.repaint();
        }
        None
    }

    /// 予約の表に書きます（`writes` を握って、`inner` は握らずに呼ぶ）。新しく入れた知らせの ID は作業に覚えます。
    fn apply(&self, wakes: &Scheduled, write: WakeWrite) {
        #[cfg(test)]
        self.wrote
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match write {
            WakeWrite::Remove(id) => {
                wakes.remove(&id);
            }
            WakeWrite::Put {
                job,
                agent,
                wake,
                body,
                due,
                reopen,
            } => {
                if let Some(id) = &wake
                    && wakes.set_text(id, &body)
                {
                    if due {
                        wakes.send_now(id);
                    }
                    return;
                }
                // 無い・人が取り消した・届けた。新しく入れる（まとめの終わりか終わったときに書くので、すぐ送る）。
                let now = crate::store::now_secs();
                let added = if reopen {
                    // 閉じたあとの見回りでは送らず（閉じる途中で始めない）、開き直したときに遅れを見る。
                    wakes.add(
                        &agent,
                        &body,
                        now + REOPEN_WAKE_DELAY_SECS,
                        By::Background,
                        now,
                    )
                } else {
                    wakes.add_due(&agent, &body, By::Background, now)
                }
                .ok()
                .map(|message| message.id);
                if let Some(job) = job
                    && let Some(job) = self.lock().jobs.iter_mut().find(|item| item.id == job)
                {
                    job.wake = added;
                }
            }
        }
    }

    /// テストで、まとめ待ちの行を書く時刻が来たことにします（読み手のタイマーと同じ道）。
    #[cfg(test)]
    pub(crate) fn flush_for_test(&self, id: &str, now: Instant) {
        let _ = self.flush(id, now);
    }

    /// テストで、予約の表に書いた回数を読みます。
    #[cfg(test)]
    pub(crate) fn wrote_for_test(&self) -> usize {
        self.wrote.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// テストと画面の写真のための作業を足します（プロセスは起動しない）。`state` が動いているなら、止める頼みの
    /// 受け口を返します（落とすと止められなくなる）。`age` は動き出してからの時間。知らせは入れません。
    #[cfg(test)]
    pub(crate) fn insert_for_test(
        &self,
        agent: &str,
        command: &str,
        description: Option<&str>,
        state: JobState,
        output: &str,
        age: Duration,
    ) -> (String, Option<tokio::sync::oneshot::Receiver<()>>) {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let running = state.running();
        let started = Instant::now() - age;
        let mut inner = self.lock();
        let id = inner.next_id();
        let mut job = Job::new(id.clone(), agent, JobKind::Command, command);
        job.description = description.map(str::to_owned);
        job.state = state;
        job.started = started;
        job.ended = (!running).then_some(started + age);
        job.output = output.as_bytes().to_vec();
        job.stop = running.then_some(stop);
        // 終わった物として足した作業は、もう知らせた物として扱う（写真と一覧の試しで、知らせを入れない）。
        job.reported = !running;
        inner.jobs.push(job);
        (id, running.then_some(stopped))
    }

    /// テストと写真で、起動の印を決めます（写真の id を毎回同じにする）。
    #[cfg(test)]
    pub(crate) fn set_launch_for_test(&self, tag: &str) {
        self.lock().launch = tag.to_owned();
    }

    /// テストで、足した作業の種類を変えます（monitor の試し）。
    #[cfg(test)]
    pub(crate) fn set_kind_for_test(&self, id: &str, kind: JobKind) {
        if let Some(job) = self.lock().jobs.iter_mut().find(|job| job.id == id) {
            job.kind = kind;
        }
    }

    /// テストで、作業が stdout に出したことにします（monitor の行の知らせと同じ道）。
    #[cfg(test)]
    pub(crate) fn print_for_test(&self, id: &str, bytes: &[u8]) {
        self.print_at_for_test(id, bytes, Instant::now());
    }

    /// テストで、作業が stdout に出し、まとめの終わりが来て予約の表に書いたことにします。
    #[cfg(test)]
    pub(crate) fn print_batched_for_test(&self, id: &str, bytes: &[u8]) {
        let now = Instant::now();
        self.print_at_for_test(id, bytes, now);
        self.flush_for_test(id, now + Duration::from_secs(MONITOR_BATCH_SECS));
    }

    /// テストで、作業が `now` に stdout に出したことにします（まとめの時刻を試しが決める）。
    #[cfg(test)]
    pub(crate) fn print_at_for_test(&self, id: &str, bytes: &[u8], now: Instant) {
        if let Some(at) = self.append(id, bytes, true, now) {
            let _ = self.flush_if_due(id, at, now);
        }
    }

    /// 止めます（人の操作と `stop_background`）。止めた作業は起こしません（まだ届けていない知らせも取り消す）。
    /// 動いていなければ false。
    pub(crate) fn stop(&self, id: &str) -> bool {
        let _writes = self.writes();
        let (wakes, removed, sent) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone();
            let Some(job) = inner
                .jobs
                .iter_mut()
                .find(|job| job.id == id && job.state.running())
            else {
                return false;
            };
            let removed = cancel(job);
            let sent = job.stop.take().is_some_and(|stop| stop.send(()).is_ok());
            (wakes, removed, sent)
        };
        if let (Some(wakes), Some(removed)) = (wakes, removed) {
            self.apply(&wakes, WakeWrite::Remove(removed));
        }
        sent
    }

    /// エージェントの monitor を全部止めます（アーカイブしたとき。Claude Code でもセッションが終わると止まる）。
    /// まだ届けていない行の知らせは予約に残し、戻したら届けます（止まったことでは起こさない）。プラグインの monitor は
    /// 始めた印を外し、戻したあとの次の依頼で始め直します。裏のコマンドは前からの動きのまま動かし続けます。
    pub(crate) fn stop_monitors(&self, agent: &str) {
        let mut inner = self.lock();
        inner.plugin_monitors.retain(|(owner, _)| owner != agent);
        for job in inner
            .jobs
            .iter_mut()
            .filter(|job| job.state.running() && job.agent == agent && job.kind == JobKind::Monitor)
        {
            job.end = EndCause::Archived;
            if let Some(stop) = job.stop.take() {
                let _ = stop.send(());
            }
        }
    }

    /// アプリを閉じる前の印を付けます。動いている作業のプロセスグループ（孫まで）は見張りに入っているので、このあと
    /// アプリが `tools::stop_all_groups` で CLI のグループとまとめて止めます（Claude Code もセッションを閉じると止める）。
    /// - monitor: 止まったことでは起こさず、まとめ待ちの行の知らせは予約に残します（開き直したら届く）。
    /// - 裏のコマンド: 「アプリを閉じたので止めた」の知らせを、いま予約に入れます（開き直したら、予約と同じ決めで
    ///   届く。遅れたら会話に知らせるだけ）。止めたあとの終わり（`finish`）は、アプリが先に終わると来ないので待たない。
    pub(crate) fn close(&self) {
        let _writes = self.writes();
        // 一覧の Mutex の中では書く物を決めるだけにし、予約の表へは外で書く。
        let (wakes, writes) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone();
            let mut writes = Vec::new();
            for job in inner.jobs.iter_mut().filter(|job| job.state.running()) {
                match job.kind {
                    JobKind::Monitor => {
                        if job.end == EndCause::Natural {
                            job.end = EndCause::Closing;
                        }
                    }
                    // 人やエージェントが止めている途中の物は、止めた物のまま（起こさない）。
                    JobKind::Command if job.end == EndCause::Natural => {
                        job.end = EndCause::AppClosed;
                        if wakes.is_some()
                            && let Some(news) = job.news_as_ended()
                        {
                            writes.push(put_wake(job, &news));
                        }
                    }
                    JobKind::Command => {}
                }
            }
            (wakes, writes)
        };
        if let Some(wakes) = wakes {
            for write in writes {
                self.apply(&wakes, write);
            }
        }
    }

    /// エージェントの作業を全部止めます（エージェントを消したとき。もう誰にも見えないので動かし続けない）。終わった
    /// 作業は一覧から外して出力のファイルも消し、動いている作業は止まりきったら外します。
    pub(crate) fn stop_agent(&self, agent: &str) {
        let _writes = self.writes();
        let (wakes, removed, logs) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone();
            let mut removed = Vec::new();
            for job in inner
                .jobs
                .iter_mut()
                .filter(|job| job.state.running() && job.agent == agent)
            {
                removed.extend(cancel(job));
                job.orphan = true;
                if let Some(stop) = job.stop.take() {
                    let _ = stop.send(());
                }
            }
            let mut logs = Vec::new();
            inner.jobs.retain_mut(|job| {
                let keep = job.agent != agent || job.state.running();
                if !keep {
                    logs.extend(job.log.take());
                }
                keep
            });
            (wakes, removed, logs)
        };
        if let Some(wakes) = wakes {
            for id in removed {
                self.apply(&wakes, WakeWrite::Remove(id));
            }
        }
        for log in logs {
            lock_log(&log).discard();
        }
    }

    /// アプリを閉じるときの出力と知らせの後始末。まとめ待ちの monitor の行は予約の表に書き（開き直したら届く）、
    /// 出力のファイルを消します。[`Self::close`] のあとに呼びます。
    pub(crate) fn shutdown_output(&self) {
        let _writes = self.writes();
        let (wakes, writes, logs, dir) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone();
            let writes: Vec<WakeWrite> = if wakes.is_some() {
                inner
                    .jobs
                    .iter_mut()
                    .filter(|job| job.pending.is_some())
                    .filter_map(plan_wake)
                    .collect()
            } else {
                Vec::new()
            };
            let logs: Vec<_> = inner
                .jobs
                .iter_mut()
                .filter_map(|job| job.log.take())
                .collect();
            (wakes, writes, logs, inner.output_dir.take())
        };
        if let Some(wakes) = wakes {
            for write in writes {
                self.apply(&wakes, write);
            }
        }
        for log in logs {
            lock_log(&log).discard();
        }
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// エージェントの作業の写し（試しで中身を見る口。画面は `brief`、ツールは `full_output` を使う）。新しいものが後ろです。
    #[cfg(test)]
    pub(crate) fn jobs(&self, agent: &str) -> Vec<JobView> {
        self.lock()
            .jobs
            .iter()
            .filter(|job| job.agent == agent)
            .map(Job::view)
            .collect()
    }

    /// エージェントの作業の軽い写し（タスクの一覧・数の印のため）。出力は全部を写さず、最後の空でない行
    /// （`BRIEF_CHARS` 字まで）だけを `output` に入れます。新しいものが後ろです。
    pub(crate) fn brief(&self, agent: &str) -> Vec<JobView> {
        self.lock()
            .jobs
            .iter()
            .filter(|job| job.agent == agent)
            .map(|job| JobView {
                id: job.id.clone(),
                command: job.command.clone(),
                description: job.description.clone(),
                state: job.state.clone(),
                elapsed: job.ended.unwrap_or_else(Instant::now) - job.started,
                output: last_line(&job.output),
                truncated: job.truncated,
            })
            .collect()
    }

    /// エージェントの動いている作業の数（左の一覧の「裏の作業待ち」）。出力は写さず、状態（`JobState::running`）
    /// だけを見ます。タスクの一覧の「実行中」も同じ判定です。
    pub(crate) fn running_count(&self, agent: &str) -> usize {
        self.lock()
            .jobs
            .iter()
            .filter(|job| job.agent == agent && job.state.running())
            .count()
    }

    /// テストで作業を終わらせます（終わったときと同じ道で、知らせも入れる）。
    #[cfg(test)]
    pub(crate) fn finish_for_test(&self, id: &str, state: JobState) {
        self.finish(id, state, None);
    }

    /// テストで、作業が動いていない（終わった・止まった）のを合図で待ちます。
    #[cfg(test)]
    pub(crate) async fn wait_done(&self, id: &str) {
        let wait = async {
            loop {
                let notified = self.ended.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !self.is_running(id) {
                    return;
                }
                notified.await;
            }
        };
        // 壊れていて終わらないときに、試し全体を止めないための逃げ道（ふだんは合図ですぐ抜ける）。
        tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("裏の作業が終わりません");
    }

    /// 作業がまだ動いているか（無い作業は false）。
    pub(crate) fn is_running(&self, id: &str) -> bool {
        self.lock()
            .jobs
            .iter()
            .any(|job| job.id == id && job.state.running())
    }

    /// 作業の出力の終わりの `lines` 行（空の行を除く）。無い作業は `None`。
    pub(crate) fn output_tail(&self, id: &str, lines: usize) -> Option<Vec<String>> {
        let inner = self.lock();
        let job = inner.jobs.iter().find(|job| job.id == id)?;
        let text = String::from_utf8_lossy(&job.output);
        let all: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let start = all.len().saturating_sub(lines);
        Some(all[start..].iter().map(|line| (*line).to_owned()).collect())
    }

    /// 作業の出力の全部（ファイルから読む。ファイルが無い・読めないときはメモリの終わり）と、古い物を捨てたか。
    /// 無い作業（ほかのエージェントの作業も）は `None`。ファイルは作業の一覧の Mutex を外してから読みます。
    fn full_output(&self, agent: &str, id: &str) -> Option<(JobView, String, bool)> {
        let log = self
            .lock()
            .jobs
            .iter()
            .find(|job| job.agent == agent && job.id == id)?
            .log
            .clone();
        // ファイルの Mutex を握る間は読み手が足せないので、ファイルとメモリの終わりがそろう（ファイル → 一覧の順に取る）。
        let log = log.as_ref().map(|log| lock_log(log));
        let file = log.as_ref().and_then(|log| log.read());
        let inner = self.lock();
        let job = inner
            .jobs
            .iter()
            .find(|job| job.agent == agent && job.id == id)?;
        let view = job.view();
        let (output, truncated) = match (file, log.as_ref()) {
            (Some((bytes, dropped)), Some(log)) => {
                // 書けなくなったあとの出力は、メモリの終わりから足す。
                let (bytes, gap) = merge_output(bytes, log.logged, &job.output, job.total);
                (String::from_utf8_lossy(&bytes).into_owned(), dropped || gap)
            }
            _ => (view.output.clone(), view.truncated),
        };
        Some((view, output, truncated))
    }

    /// 画面に出す、作業の出力の終わりの `lines` 行（空の行も含め、出したままの形。結果は出力の全部を字にして
    /// `str::lines` で分け、終わりの `lines` 行をつないだ物と同じ）。出力のファイルがあれば、その終わりから読むので
    /// 1 行が長くても `lines` 行が出ます。読むのは出力が増えたとき（と行の数を変えたとき）だけで、毎フレームは
    /// 控えを返します。出力が増え続けても、読み直すのは前に読んでから `OUTPUT_REPAINT_AFTER` たってから（ほかの
    /// わけで毎フレーム描くときも、毎フレームはファイルを読まない。その間は前の控えを出し、読み直す時刻に描き直しを
    /// 頼む）。無い作業は `None`。
    pub(crate) fn output_text_tail(&self, id: &str, lines: usize) -> Option<String> {
        self.output_text_tail_at(id, lines, Instant::now())
    }

    /// [`Self::output_text_tail`] を、時刻 `now` で読みます（試しが時刻を決める）。
    fn output_text_tail_at(&self, id: &str, lines: usize, now: Instant) -> Option<String> {
        let log = {
            let inner = self.lock();
            let job = inner.jobs.iter().find(|job| job.id == id)?;
            if let Some((total, count, text, read_at)) = &job.tail_cache
                && *count == lines
            {
                if *total == job.total {
                    return Some(text.clone());
                }
                let next = *read_at + OUTPUT_REPAINT_AFTER;
                if now < next {
                    if let Some(ctx) = &inner.repaint {
                        ctx.request_repaint_after(next - now);
                    }
                    return Some(text.clone());
                }
            }
            job.log.clone()
        };
        let log = log.as_ref().map(|log| lock_log(log));
        let file = log.as_ref().and_then(|log| log.read_tail(lines));
        let mut inner = self.lock();
        let job = inner.jobs.iter_mut().find(|job| job.id == id)?;
        let text = match (file, log.as_ref()) {
            (Some(bytes), Some(log)) => {
                let (bytes, _) = merge_output(bytes, log.logged, &job.output, job.total);
                text_tail(&bytes, lines)
            }
            _ => text_tail(&job.output, lines),
        };
        job.tail_cache = Some((job.total, lines, text.clone(), now));
        Some(text)
    }
    /// テストで、作業の出力のファイルが書けなくなったことにします（ディスクがいっぱいなど）。
    #[cfg(test)]
    pub(crate) fn break_log_for_test(&self, id: &str) {
        let log = self
            .lock()
            .jobs
            .iter()
            .find(|job| job.id == id)
            .and_then(|job| job.log.clone());
        if let Some(log) = log {
            let mut log = lock_log(&log);
            log.file = None;
            log.broken = true;
        }
    }

    /// テストで、出力の終わりの行の控えを使ったか（同じ出力の版で読み直していないか）を確かめるため、作業の出力の
    /// ファイルを書き換えます（控えを使えば、書き換えは見えない）。
    #[cfg(test)]
    pub(crate) fn log_path_for_test(&self, id: &str) -> Option<PathBuf> {
        let log = self
            .lock()
            .jobs
            .iter()
            .find(|job| job.id == id)
            .and_then(|job| job.log.clone())?;
        Some(lock_log(&log).path.clone())
    }

    /// 画面から終わった作業を片付けます（まだ届けていない知らせは、予約の表に残っていれば届く）。出力のファイルも消します。
    pub(crate) fn remove(&self, id: &str) {
        let mut logs = Vec::new();
        self.lock().jobs.retain_mut(|job| {
            let keep = job.id != id || job.state.running();
            if !keep {
                logs.extend(job.log.take());
            }
            keep
        });
        for log in logs {
            lock_log(&log).discard();
        }
    }

    /// まだ届けていない知らせを全部取り出します。届けた物には印を付け、予約の表の知らせも消します（二重に起こさない）。
    /// ターンの区切り・次の依頼・起こすとき（予約の道）の 3 か所が使います。起こすときに始められなかったら
    /// [`Background::put_back`] で戻します。
    pub(crate) fn take(&self, agent: &str) -> Vec<News> {
        self.take_unless(agent, || false)
    }

    /// [`Self::take`] と同じに取り出します。`stopped` が真なら何も取り出しません。コマンドの終わり（`finish`）と同じロックの
    /// 中で確かめるので、止めた後に終わったコマンドの知らせは、止めた作業が一瞬でも取り出すことはありません。
    fn take_unless(&self, agent: &str, stopped: impl FnOnce() -> bool) -> Vec<News> {
        let _writes = self.writes();
        if stopped() {
            return Vec::new();
        }
        let (wakes, news, removed) = {
            let mut inner = self.lock();
            let wakes = inner.wakes.clone();
            let mut news = Vec::new();
            let mut removed = Vec::new();
            for job in inner.jobs.iter_mut().filter(|job| job.agent == agent) {
                if let Some(item) = job.news() {
                    news.push(item);
                }
                job.events.clear();
                job.omitted = 0;
                job.pending = None;
                if !job.state.running() {
                    job.reported = true;
                }
                removed.extend(job.wake.take());
            }
            (wakes, news, removed)
        };
        if let Some(wakes) = wakes {
            for id in removed {
                self.apply(&wakes, WakeWrite::Remove(id));
            }
        }
        news
    }

    /// 取り出したが届けられなかった（起こす依頼を始められなかった）知らせを戻します。この起動の作業の物は、届けた印を
    /// 外して予約に入れ直し、もう無い作業の物はそのまま予約に入れます。
    pub(crate) fn put_back(&self, agent: &str, news: Vec<News>) {
        let _writes = self.writes();
        let (wakes, writes) = {
            let mut inner = self.lock();
            let Some(wakes) = inner.wakes.clone() else {
                return;
            };
            let mut writes = Vec::new();
            for item in news {
                if let Some(job) = inner
                    .jobs
                    .iter_mut()
                    .find(|job| job.agent == agent && job.id == item.id)
                {
                    job.restore(item);
                    writes.extend(plan_wake(job));
                } else {
                    writes.push(WakeWrite::Put {
                        job: None,
                        agent: agent.to_owned(),
                        wake: None,
                        body: item.encode(),
                        due: true,
                        reopen: false,
                    });
                }
            }
            (wakes, writes)
        };
        for write in writes {
            self.apply(&wakes, write);
        }
    }

    /// 前の依頼から後の知らせ（次の依頼とターンの区切りに添える）。作業が止められていれば（`stopped`）受け取りません。
    /// 会話に残すと決まったら [`Notice::delivered`] を呼びます。呼ばずに捨てると、届けていないことに戻します。
    pub(crate) fn notice(&self, agent: &str, stopped: impl FnOnce() -> bool) -> Option<Notice> {
        let news = self.take_unless(agent, stopped);
        (!news.is_empty()).then(|| Notice {
            background: self.clone(),
            agent: agent.to_owned(),
            news,
        })
    }

    /// プラグインの monitor `key` を、このエージェントで始めてよいか（この起動の間で初めてなら `true` を返し、印を
    /// 付ける。許しが出なかった物も、この起動の間はもう聞かない。アーカイブで印を外す）。
    pub(crate) fn claim_plugin_monitor(&self, agent: &str, key: &str) -> bool {
        self.lock()
            .plugin_monitors
            .insert((agent.to_owned(), key.to_owned()))
    }

    /// エージェントのツール。
    pub(crate) fn call(&self, agent: &str, name: &str, args: &Value) -> ToolResult {
        let id = args["id"].as_str().map(str::trim).unwrap_or_default();
        match name {
            OUTPUT_TOOL if id.is_empty() => {
                let jobs = self.brief(agent);
                if jobs.is_empty() {
                    return ToolResult::ok("No background commands.");
                }
                let lines: Vec<String> = jobs
                    .iter()
                    .map(|job| {
                        format!(
                            "- {}: {} ({}, {}s)",
                            job.id,
                            job.command,
                            job.state.describe(),
                            job.elapsed.as_secs()
                        )
                    })
                    .collect();
                ToolResult::ok(lines.join("\n"))
            }
            OUTPUT_TOOL => {
                let Some((job, output, truncated)) = self.full_output(agent, id) else {
                    return ToolResult::error(format!(
                        "{id} というバックグラウンド処理はありません。"
                    ));
                };
                let lines = args["lines"]
                    .as_u64()
                    .map_or(DEFAULT_LINES, |lines| lines as usize)
                    .clamp(1, MAX_LINES);
                let all: Vec<&str> = output.lines().collect();
                let start = all.len().saturating_sub(lines);
                let mut text = format!(
                    "{}: {} ({}, {}s)",
                    job.id,
                    job.command,
                    job.state.describe(),
                    job.elapsed.as_secs()
                );
                if start > 0 || truncated {
                    text.push_str(&format!("\n(showing the last {} lines)", all.len() - start));
                }
                text.push_str("\n--- output ---\n");
                text.push_str(&all[start..].join("\n"));
                ToolResult::ok(text)
            }
            STOP_TOOL => {
                let known = self
                    .lock()
                    .jobs
                    .iter()
                    .any(|job| job.agent == agent && job.id == id);
                if !known {
                    return ToolResult::error(format!(
                        "{id} というバックグラウンド処理はありません。"
                    ));
                }
                if self.stop(id) {
                    ToolResult::ok(format!("Stopped {id}."))
                } else {
                    ToolResult::ok(format!("{id} is no longer running."))
                }
            }
            _ => ToolResult::error(format!("登録されていないツールです: {name}")),
        }
    }
}

/// 止めた作業の、まだ届けていない知らせを取り消します（行は次の依頼に添える）。消す予約の ID を返します。
fn cancel(job: &mut Job) -> Option<String> {
    job.end = EndCause::Cancelled;
    job.pending = None;
    job.wake.take()
}

/// 作業の知らせを予約の表にどう書くかを決めます（無ければ入れ、あれば本文を書き換える。起こすことが無くなれば消す）。
/// 書くのは、コマンドが終わったとき・monitor のまとめの終わり（行が入り始めてから `MONITOR_BATCH_SECS` 秒。起こし
/// すぎはこれで抑え、回数では止めない）・終わったとき・戻したとき・閉じるときで、入れる知らせはすぐ送ります。
/// 書く物が決まったら、まとめ待ちの印を外します。
fn plan_wake(job: &mut Job) -> Option<WakeWrite> {
    job.pending = None;
    if !job.wants_wake() {
        return job.wake.take().map(WakeWrite::Remove);
    }
    let news = job.news()?;
    Some(put_wake(job, &news))
}

/// 作業の知らせ `news` を入れるか書き換える書き込み。アプリを閉じたので止めた物は、時刻を待つ形で入れ、開き直したときの
/// 見回りで遅れを見る（5 分以内なら届け、遅れたら会話に知らせるだけ）。
fn put_wake(job: &Job, news: &News) -> WakeWrite {
    let reopen = job.end == EndCause::AppClosed;
    WakeWrite::Put {
        job: Some(job.id.clone()),
        agent: job.agent.clone(),
        wake: job.wake.clone(),
        body: news.encode(),
        due: !reopen && (job.kind == JobKind::Command || !job.state.running()),
        reopen,
    }
}

/// モデルに渡す知らせの文（頭の文と、作業ごとの行と、読み方）。予約の表には型（[`News`]）だけを持ち、渡すときに
/// 付けます（`scheduled::background_text`）。
pub(crate) fn news_body(items: &str) -> String {
    format!(
        "{NEWS_HEAD}\n{items}\nRead the full output with {OUTPUT_TOOL} and stop a command with {STOP_TOOL}."
    )
}

fn boxed(
    reader: impl tokio::io::AsyncRead + Unpin + Send + 'static,
) -> Box<dyn tokio::io::AsyncRead + Unpin + Send> {
    Box::new(reader)
}

pub(crate) fn is_background_tool(name: &str) -> bool {
    matches!(name, OUTPUT_TOOL | STOP_TOOL)
}

/// run_command の引数に付ける説明。
pub(crate) const RUN_IN_BACKGROUND: &str = "Run the command in the background and return at once with its id (such as bg-1a2b3c-1). Use it for servers, watchers and long builds; the timeout does not apply. Read its output with background_output and stop it with stop_background. When it ends you are told: right away if you are idle (a new turn starts), or with the result of your next tool call if you are working.";

/// システムプロンプトに足す説明。
pub(crate) const INSTRUCTIONS: &str = "
Background commands and monitors (run_command with run_in_background, monitor): text wrapped in <tanacode-background> is not from the user; it is news from commands you started in the background (a command ended, or a monitor printed lines). It arrives as soon as you are idle (a new turn starts) or with the result of your next tool call. Do not poll or sleep to wait for a background command: end your turn and you are woken when it ends. To wait for a condition, run a monitor whose script prints one line when the condition is met and then exits.
";

pub(crate) fn definitions() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{
            "name": OUTPUT_TOOL,
            "description": "Read the output of a command you started with run_command and run_in_background or with monitor, with its state (running, exit code, stopped). Without id, list your background commands.",
            "parameters":{"type":"object","properties":{
                "id":{"type":"string","description":"Background command id such as bg-1a2b3c-1. Optional."},
                "lines":{"type":"integer","description":"How many of the last lines to read. Optional; defaults to 100, at most 2000."}
            }}
        }}),
        json!({"type":"function","function":{
            "name": STOP_TOOL,
            "description": "Stop a command you started with run_command and run_in_background or with monitor, with everything it started. A stopped command does not wake you.",
            "parameters":{"type":"object","properties":{
                "id":{"type":"string","description":"Background command id such as bg-1a2b3c-1."}
            },"required":["id"]}
        }}),
        json!({"type":"function","function":{
            "name": MONITOR_TOOL,
            "description": format!("Run a shell command in the background and get each line it prints to stdout as news, without pausing the conversation: tail a log and flag errors, poll a CI job or PR until its status changes, watch files. News arrives as soon as you are idle (a new turn starts) or with the result of your next tool call; lines printed close together (within {MONITOR_BATCH_SECS} seconds, or while you are working) come as one notice of at most {MONITOR_MAX_LINES_PER_NEWS} lines (read the rest with {OUTPUT_TOOL}). Print only the lines you need to react to (filter with grep --line-buffered and the like). To wait for a condition, write a loop that prints one line when it is met and exits: you are woken once. A monitor has a deadline (timeout_ms) unless it is persistent: when it comes the monitor is stopped and you are told once. A persistent monitor runs for the whole session, until you stop it, the agent is archived or the app quits. To watch a WebSocket feed, run a client such as websocat as the command. It returns at once with its id (such as bg-1a2b3c-1); read its output with {OUTPUT_TOOL} and stop it with {STOP_TOOL}. The command is checked like run_command before it runs."),
            "parameters":{"type":"object","properties":{
                "command":{"type":"string","description":"Shell command line. It runs in the workspace root."},
                "description":{"type":"string","description":"Short summary of what it watches, shown to the user and in the news."},
                "timeout_ms":{"type":"integer","description":format!("Deadline in milliseconds. Optional; defaults to {MONITOR_DEFAULT_TIMEOUT_MS} (5 minutes), at most {MONITOR_MAX_TIMEOUT_MS} (30 minutes). Ignored when persistent is true.")},
                "persistent":{"type":"boolean","description":"Keep it running for the whole session, with no deadline. Optional; defaults to false."}
            },"required":["command","description"]}
        }}),
    ]
}

/// monitor の締め切り（`timeout_ms`。無ければ既定、上限で切る）。`persistent` なら無し（止めるまで動く）。
pub(crate) fn monitor_limit(args: &Value) -> Option<Duration> {
    if args["persistent"].as_bool() == Some(true) {
        return None;
    }
    let ms = args["timeout_ms"]
        .as_u64()
        .unwrap_or(MONITOR_DEFAULT_TIMEOUT_MS)
        .clamp(1, MONITOR_MAX_TIMEOUT_MS);
    Some(Duration::from_millis(ms))
}

#[cfg(test)]
mod tests;
