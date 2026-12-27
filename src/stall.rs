//! スマホの操作が Mac の画面の処理をどれだけ待ったかの記録。
//!
//! スマホの接続中だけ、待ち時間の件数と、画面の処理が止まったことを Mac の中のファイルに残します。外へは送りません。
//!
//! - 書けるのは時刻、数値、決まった種類の名前だけです（[`Entry`]）。投稿、名前、ID、パス、エラーの文を渡せる関数は
//!   作りません。
//! - 画面と API サーバーは、短いロックの中で数えるだけです。ファイルへは専用のスレッドが書き、
//!   失敗しても何もしません。
//! - 「止まった」は、API サーバーが画面を起こしてから [`STALLED`] たっても `advance` が始まらないことです。何も
//!   起きなければ長く描かないのが正常なので、フレームの間隔では判定しません。

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// 画面を起こしてから、止まったとみなすまでの時間。スマホが待機表示を出し始める時間と同じです。
const STALLED: Duration = Duration::from_secs(1);

/// 待ち時間を数える区切り（ミリ秒）。最後の区切り以上は 1 つにまとめます。
const LIMITS_MS: [u64; 6] = [16, 33, 100, 300, 1000, 3000];

/// 件数を 1 行にまとめて書く間隔。
const SUMMARY_EVERY: Duration = Duration::from_secs(10 * 60);

/// 記録のファイルの大きさの上限（バイト）。超える前に 1 世代だけ残して作り直します。
const MAX_LOG: u64 = 1024 * 1024;

/// 記録のファイルの場所。
pub(crate) fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("diagnostics").join("phone-wait.jsonl")
}

/// 時間を測る区間。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    /// API サーバーが画面を起こしてから、次の `advance` が始まるまで。
    Loop,
    /// `Command` を送ってから、画面が処理を終えるまで。
    Command,
    /// スマホが場所を開いてから、その中身を送り始めるまで。
    OpenList,
    OpenChannel,
    OpenThread,
    OpenTalk,
    /// `advance` と `show` の 1 回の時間。
    Advance,
    Show,
    /// スマホに出す内容を用意して作る時間と、そのうち一覧（`remote_app::LISTS`）の分。
    Snapshot,
    Lists,
}

impl Wait {
    const ALL: [Self; 10] = [
        Self::Loop,
        Self::Command,
        Self::OpenList,
        Self::OpenChannel,
        Self::OpenThread,
        Self::OpenTalk,
        Self::Advance,
        Self::Show,
        Self::Snapshot,
        Self::Lists,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::Loop => "loop_wait",
            Self::Command => "command",
            Self::OpenList => "open_list",
            Self::OpenChannel => "open_channel",
            Self::OpenThread => "open_thread",
            Self::OpenTalk => "open_talk",
            Self::Advance => "advance",
            Self::Show => "show",
            Self::Snapshot => "snapshot",
            Self::Lists => "lists",
        }
    }
}

/// 画面のスレッドが入っている処理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    Advance,
    Show,
    #[default]
    Outside,
}

impl Phase {
    const fn id(self) -> &'static str {
        match self {
            Self::Advance => "advance",
            Self::Show => "show",
            Self::Outside => "outside",
        }
    }
}

type Counts = [[u32; LIMITS_MS.len() + 1]; Wait::ALL.len()];

/// 始まった停止。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Began {
    /// 画面を起こした時刻。
    asked: Instant,
    /// `asked` の UNIX 時刻（ミリ秒）。
    at: u64,
    phase: Phase,
    hidden: bool,
}

/// 記録の 1 行。自由な文字列を持たせません。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// 停止が始まった。止まっている間に書きます。
    Stall(Began),
    /// 停止が終わった。`resumed` が偽なら、画面の処理が始まる前に接続が無くなった。
    StallEnd {
        began: Began,
        ms: u64,
        resumed: bool,
    },
    /// `from` から `to`（UNIX 時刻のミリ秒）までの件数。
    Summary {
        from: u64,
        to: u64,
        counts: Box<Counts>,
    },
}

impl Entry {
    fn json(&self) -> Value {
        match self {
            Self::Stall(began) => json!({
                "kind": "stall",
                "at": began.at,
                "phase": began.phase.id(),
                "hidden": began.hidden,
            }),
            Self::StallEnd { began, ms, resumed } => json!({
                "kind": "stall_end",
                "at": began.at,
                "ms": ms,
                "phase": began.phase.id(),
                "hidden": began.hidden,
                "resumed": resumed,
            }),
            Self::Summary { from, to, counts } => {
                let counts: serde_json::Map<String, Value> = Wait::ALL
                    .iter()
                    .zip(counts.iter())
                    .filter(|(_, counts)| counts.iter().any(|count| *count > 0))
                    .map(|(wait, counts)| (wait.id().to_owned(), json!(counts)))
                    .collect();
                json!({
                    "kind": "summary",
                    "from": from,
                    "to": to,
                    "limits_ms": LIMITS_MS,
                    "counts": counts,
                })
            }
        }
    }
}

/// 書き込みのスレッドへの依頼。
enum Job {
    Write(Entry),
    /// ここまでの依頼を書き終えたら知らせる。
    Done(mpsc::Sender<()>),
}

#[derive(Default)]
struct State {
    /// まだ `advance` が始まっていない、最初の依頼の時刻。
    asked: Option<Instant>,
    stall: Option<Began>,
    /// 停止を確かめるタイマーが動いているか。
    watching: bool,
    phase: Phase,
    /// 最後の `advance` で、ウィンドウが隠れていたか。
    hidden: bool,
    counts: Counts,
    /// 件数を数え始めた時刻と、その UNIX 時刻（ミリ秒）。何も数えていなければ `None`。
    since: Option<(Instant, u64)>,
    log: Option<mpsc::Sender<Job>>,
}

impl State {
    fn write(&self, entry: Entry) {
        if let Some(log) = &self.log {
            let _ = log.send(Job::Write(entry));
        }
    }

    fn count(&mut self, wait: Wait, took: Duration, now: Instant) {
        let ms = took.as_millis();
        let slot = LIMITS_MS
            .iter()
            .position(|limit| ms < u128::from(*limit))
            .unwrap_or(LIMITS_MS.len());
        let count = &mut self.counts[wait as usize][slot];
        *count = count.saturating_add(1);
        let (since, _) = *self.since.get_or_insert_with(|| (now, unix_ms()));
        if now.saturating_duration_since(since) >= SUMMARY_EVERY {
            self.summarize();
        }
    }

    /// 数えた件数を 1 行にまとめ、数え直します。
    fn summarize(&mut self) {
        if let Some((_, from)) = self.since.take() {
            let counts = Box::new(std::mem::take(&mut self.counts));
            self.write(Entry::Summary {
                from,
                to: unix_ms(),
                counts,
            });
        }
    }

    fn begin_stall(&mut self, asked: Instant, now: Instant) {
        let waited = millis(now.saturating_duration_since(asked));
        let began = Began {
            asked,
            at: unix_ms().saturating_sub(waited),
            phase: self.phase,
            hidden: self.hidden,
        };
        self.stall = Some(began);
        self.write(Entry::Stall(began));
    }

    fn end_stall(&mut self, now: Instant, resumed: bool) {
        if let Some(began) = self.stall.take() {
            self.write(Entry::StallEnd {
                began,
                ms: millis(now.saturating_duration_since(began.asked)),
                resumed,
            });
        }
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, millis)
}

/// 計測と記録。画面と API サーバーが複製して使います。
#[derive(Clone)]
pub(crate) struct Stall {
    state: Arc<Mutex<State>>,
    /// 接続中のスマホの数。0 の間は記録しません。
    clients: Arc<AtomicUsize>,
}

impl Stall {
    pub(crate) fn new(clients: Arc<AtomicUsize>) -> Self {
        Self {
            state: Arc::default(),
            clients,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn connected(&self) -> bool {
        self.clients.load(Ordering::Relaxed) > 0
    }

    /// 記録を `path` に書くようにします。呼ばなければ、どこにも書きません。
    pub(crate) fn save_to(&self, path: PathBuf) {
        let (log, jobs) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("phone-wait-log".to_owned())
            .spawn(move || {
                for job in jobs {
                    match job {
                        // 記録できなくても、アプリの動作は変えない。
                        Job::Write(entry) => drop(append(&path, &entry)),
                        Job::Done(done) => drop(done.send(())),
                    }
                }
            });
        if spawned.is_ok() {
            self.lock().log = Some(log);
        }
    }

    /// `wait` に `took` かかった。
    pub(crate) fn record(&self, wait: Wait, took: Duration) {
        // 接続の確認もロックの中で行う（切断時にまとめたあとへ、前の接続の分を残さない）。
        let mut state = self.lock();
        if self.connected() {
            state.count(wait, took, Instant::now());
        }
    }

    /// API サーバーが画面を起こす。止まったら分かるように、処理が始まるまでタイマーで確かめます。
    pub(crate) fn asked(&self) {
        if !self.ask(Instant::now()) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.lock().watching = false;
            return;
        };
        let stall = self.clone();
        runtime.spawn(async move {
            while let Some(wait) = stall.look(Instant::now()) {
                tokio::time::sleep(wait).await;
            }
        });
    }

    /// 依頼を控え、タイマーを新しく始める必要があれば真を返します。
    fn ask(&self, now: Instant) -> bool {
        let mut state = self.lock();
        if !self.connected() {
            return false;
        }
        state.asked.get_or_insert(now);
        !std::mem::replace(&mut state.watching, true)
    }

    /// 止まっていれば記録します。まだ確かめる必要があれば、次に確かめるまでの時間を返します。
    fn look(&self, now: Instant) -> Option<Duration> {
        let mut state = self.lock();
        if let Some(asked) = state.asked.filter(|_| state.stall.is_none()) {
            let waited = now.saturating_duration_since(asked);
            if waited < STALLED {
                return Some(STALLED - waited);
            }
            state.begin_stall(asked, now);
        }
        state.watching = false;
        None
    }

    /// `advance` が始まった。返した物を捨てるまでを 1 回の時間とします。
    pub(crate) fn advance(&self, hidden: bool) -> Span {
        let now = Instant::now();
        self.advance_at(hidden, now);
        self.enter(Phase::Advance, Wait::Advance, now)
    }

    fn advance_at(&self, hidden: bool, now: Instant) {
        let mut state = self.lock();
        if let Some(asked) = state.asked.take() {
            let waited = now.saturating_duration_since(asked);
            state.count(Wait::Loop, waited, now);
            // タイマーが確かめる前に動き出しても、止まったことは残す。
            if waited >= STALLED && state.stall.is_none() {
                state.begin_stall(asked, now);
            }
            state.end_stall(now, true);
        }
        state.hidden = hidden;
    }

    /// `show` が始まった。返した物を捨てるまでを 1 回の時間とします。
    pub(crate) fn show(&self) -> Span {
        self.enter(Phase::Show, Wait::Show, Instant::now())
    }

    fn enter(&self, phase: Phase, wait: Wait, started: Instant) -> Span {
        self.lock().phase = phase;
        Span {
            stall: self.clone(),
            wait,
            started,
        }
    }

    /// 接続が 1 つ終わった。残りが無ければ、待っている依頼の計測をやめ、ここまでの件数を書きます。
    pub(crate) fn disconnected(&self) {
        let mut state = self.lock();
        if !self.connected() {
            state.asked = None;
            state.end_stall(Instant::now(), false);
            state.summarize();
        }
    }

    /// 残りの件数を書きます。返した受け口には、書き終えると届きます。
    pub(crate) fn finish(&self) -> mpsc::Receiver<()> {
        let (done, finished) = mpsc::channel();
        let mut state = self.lock();
        state.summarize();
        if let Some(log) = &state.log {
            let _ = log.send(Job::Done(done));
        }
        finished
    }
}

/// 測っている 1 回の処理。
#[must_use = "捨てた時までを測ります"]
pub(crate) struct Span {
    stall: Stall,
    wait: Wait,
    started: Instant,
}

impl Drop for Span {
    fn drop(&mut self) {
        self.stall.lock().phase = Phase::Outside;
        self.stall.record(self.wait, self.started.elapsed());
    }
}

fn append(path: &Path, entry: &Entry) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let line = format!("{}\n", entry.json());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|file| file.len() + line.len() as u64 > MAX_LOG) {
        std::fs::rename(path, path.with_extension("1.jsonl"))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected(path: &Path) -> Stall {
        let stall = Stall::new(Arc::new(AtomicUsize::new(1)));
        stall.save_to(path.to_owned());
        stall
    }

    fn lines(stall: &Stall, path: &Path) -> Vec<Value> {
        stall.finish().recv().unwrap();
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
        lines.iter().filter(|line| line["kind"] == kind).collect()
    }

    #[test]
    fn 起こして_1_秒たっても始まらなければ_停止を_1_件だけ残す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let stall = connected(&path);
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        assert!(stall.ask(start));
        assert!(!stall.ask(after(500)));
        assert_eq!(stall.look(after(400)), Some(Duration::from_millis(600)));
        assert_eq!(stall.look(after(1000)), None);
        // 止まっている間に重ねて起こしても、1 件のまま。
        assert!(stall.ask(after(1500)));
        assert_eq!(stall.look(after(3000)), None);
        let during = lines(&stall, &path);
        assert_eq!(during.len(), 1);
        assert_eq!(
            (
                &during[0]["kind"],
                &during[0]["phase"],
                &during[0]["hidden"]
            ),
            (&json!("stall"), &json!("outside"), &json!(false))
        );
        stall.advance_at(true, after(4000));
        let all = lines(&stall, &path);
        assert_eq!(of_kind(&all, "stall").len(), 1);
        let end = of_kind(&all, "stall_end");
        assert_eq!(end.len(), 1);
        assert_eq!(
            (&end[0]["ms"], &end[0]["resumed"]),
            (&json!(4000), &json!(true))
        );
        assert_eq!(
            of_kind(&all, "summary")[0]["counts"],
            json!({ "loop_wait": [0, 0, 0, 0, 0, 0, 1] })
        );
    }

    #[test]
    fn 依頼が無いか_すぐ始まれば_長く描かなくても停止にしない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let stall = connected(&path);
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        assert_eq!(stall.look(after(300_000)), None);
        assert!(stall.ask(after(300_000)));
        stall.advance_at(false, after(300_020));
        assert_eq!(stall.look(after(301_000)), None);
        stall.advance_at(false, after(600_000));
        let all = lines(&stall, &path);
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0]["counts"],
            json!({ "loop_wait": [0, 1, 0, 0, 0, 0, 0] })
        );
    }

    #[tokio::test]
    async fn 画面が止まっている最中に_タイマーが停止を書く() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let stall = connected(&path);
        let span = stall.show();
        stall.asked();
        for _ in crate::test_wait::tries() {
            if std::fs::metadata(&path).is_ok_and(|file| file.len() > 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let all = lines(&stall, &path);
        assert_eq!(of_kind(&all, "stall")[0]["phase"], "show");
        drop(span);
    }

    #[test]
    fn 接続していない間は記録せず_切れたら計測をやめる() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let stall = connected(&path);
        let start = Instant::now();
        stall.clients.store(0, Ordering::Relaxed);
        assert!(!stall.ask(start));
        stall.record(Wait::Command, Duration::ZERO);
        drop(stall.advance(false));
        assert!(lines(&stall, &path).is_empty());
        assert!(!path.exists());

        stall.clients.store(1, Ordering::Relaxed);
        assert!(stall.ask(start));
        stall.look(start + STALLED);
        stall.record(Wait::Command, Duration::ZERO);
        // ほかのスマホが残っている間は、区切らない。
        stall.disconnected();
        assert!(stall.lock().stall.is_some());
        assert!(stall.lock().since.is_some());
        stall.clients.store(0, Ordering::Relaxed);
        stall.disconnected();
        assert!(stall.lock().asked.is_none());
        assert!(stall.lock().since.is_none());
        // 次の接続の分は、別の行になる。
        stall.clients.store(1, Ordering::Relaxed);
        stall.record(Wait::Show, Duration::ZERO);
        let all = lines(&stall, &path);
        assert_eq!(of_kind(&all, "stall_end")[0]["resumed"], false);
        let counts: Vec<&Value> = of_kind(&all, "summary")
            .into_iter()
            .map(|line| &line["counts"])
            .collect();
        assert_eq!(
            counts,
            [
                &json!({ "command": [1, 0, 0, 0, 0, 0, 0] }),
                &json!({ "show": [1, 0, 0, 0, 0, 0, 0] })
            ]
        );
    }

    #[test]
    fn 件数は_10_分ごとに_1_行にまとめる() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let stall = connected(&path);
        let start = Instant::now();
        let count = |ms, after| {
            let mut state = stall.lock();
            state.count(Wait::Lists, Duration::from_millis(ms), start + after);
        };
        for ms in [0, 15, 16, 99, 100, 2999, 3000] {
            count(ms, Duration::ZERO);
        }
        count(5, SUMMARY_EVERY);
        count(5, SUMMARY_EVERY);
        let all = lines(&stall, &path);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["counts"], json!({ "lists": [3, 1, 1, 1, 0, 1, 1] }));
        assert_eq!(all[1]["counts"], json!({ "lists": [1, 0, 0, 0, 0, 0, 0] }));
        // 数えた物が無ければ書かない。
        assert_eq!(lines(&stall, &path).len(), 2);
    }

    #[test]
    fn 記録が上限を超える前に_1_世代だけ残して作り直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let entry = Entry::Summary {
            from: 1,
            to: 2,
            counts: Box::default(),
        };
        append(&path, &entry).unwrap();
        let old = path.with_file_name("phone-wait.1.jsonl");
        assert!(!old.exists());
        for text in ["a", "b"] {
            std::fs::write(&path, text.repeat(MAX_LOG as usize)).unwrap();
            append(&path, &entry).unwrap();
            assert!(std::fs::metadata(&path).unwrap().len() < 1000);
            assert!(std::fs::read_to_string(&old).unwrap().starts_with(text));
        }
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2
        );
    }
}
