//! チャンネルの窓を広げる読みと、窓より前の区切りの要約を作る・作り直すなめを、裏の糸で行います。
//!
//! - 画面の糸は頼みを送るだけで、DB を読みません。裏の糸は、読むだけの別のつながり（`Db::open_reader`）で読み、
//!   読み終えたら画面を起こします（`crate::wake`）。定期の見回りはしません。
//! - 答えは次のフレームで受け取ります（`TanacodeApp::finish_window_jobs`）。窓を広げた答えは、読み始めたときから
//!   窓の頭が動いていれば捨て、読んでいる間に直した投稿は差し替えます。区切りの要約は、版が違えば捨てます。
//! - 同じチャンネルの同じ頼みは、答えを受け取るまで重ねて送りません（`pending`）。

use crate::channel::Post;
use crate::channel_summary::{ChunkCounts, PrefixCounts, SUMMARY_CHUNK};
use crate::db::Db;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// 窓の頭を、目当ての位置よりどれだけ前に置くか（飛ぶ先・スレッドの根の上にも行を出す）。
pub(crate) const WINDOW_MARGIN: usize = 200;

/// 窓を広げる頼み: 全体の位置 `[from, to)`（`to` は頼んだときの窓の頭）の投稿と、`from` より前の直下に出る最後の
/// 投稿を読む。`since` は、頼んだときの窓より前の直しの通し番号（読んでいる間に直した投稿は、受け取るときに直した形
/// に差し替える。捨てて読み直さないので、続けて直されても必ず終わる）。`generation` は、頼んだときの広げる待ちの
/// 世代（待ちを外すたびに進む。外した待ちの答えを見分けて捨てる）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WidenJob {
    pub channel: String,
    pub from: usize,
    pub to: usize,
    pub since: u64,
    pub generation: u64,
}

/// 区切り `index` の要約を作り直す頼み（頼んだときの区切りの版 `rev`）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SummarizeJob {
    pub channel: String,
    pub index: usize,
    pub rev: u64,
}

/// 全体の位置 `before`（頼んだときの窓の頭）より前で、直下に出る最後の投稿を読む頼み（覚えた物を消したとき）。
/// `since` は、頼んだときの窓より前の直しの通し番号（読んでいる間に直した投稿は、受け取るときに差し替える）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HeadJob {
    pub channel: String,
    pub before: usize,
    pub since: u64,
}

/// 窓より前の投稿 `ids` を読む頼み（受信箱の行の本文。件数が多いとき）。`forgets` は、頼んだときの読む口の
/// 覚えを捨てた回数（`PostArchive::remember`）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PrefetchJob {
    pub channel: String,
    pub ids: Vec<String>,
    pub forgets: u64,
}

/// 窓を縮めるための、外す範囲の区切りの要約を作る頼み。`from` は頼んだときの窓の頭（区切りの頭）です。
/// - 起動・アーカイブから戻すとき（`from` は 0、`to` は `None`。投稿は全部手元にある）: 窓の頭も裏の糸で決めます
///   （`head_of`）。`total` は頼んだときの投稿の数、`mark` は直下の既読の印（投稿の ID）。
/// - 読み足して広がった窓の遠い所を捨てるとき: 画面の糸が決めた新しい頭 `to` までをなめます。
///
/// `base` は頼んだときの窓より前の要約です。裏の糸は、それに作った区切りを足した要約と、その重ねた答え
/// （`PrefixCounts::merged`）まで作って返します（画面の糸で重ねない）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BuildJob {
    pub channel: String,
    pub from: usize,
    pub to: Option<usize>,
    pub total: usize,
    pub mark: Option<String>,
    pub base: BasePrefix,
}

/// 頼みに添える、窓より前の要約（区切りは `Arc` なので、写しは軽い）。頼みの見分け（`Eq`・`Hash`）は要約の版で
/// します。
#[derive(Clone, Debug, Default)]
pub(crate) struct BasePrefix(pub PrefixCounts);

impl PartialEq for BasePrefix {
    fn eq(&self, other: &Self) -> bool {
        self.0.rev() == other.0.rev()
    }
}

impl Eq for BasePrefix {}

impl std::hash::Hash for BasePrefix {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.rev().hash(state);
    }
}

/// 窓を縮めるための答え（`BuildJob` の答え）。
#[derive(Debug)]
pub(crate) struct Built {
    /// 窓を縮めるときの窓の頭。
    pub head: usize,
    /// 窓の頭（`BuildJob::from`）から `head` までの区切りの要約。
    pub chunks: Vec<ChunkCounts>,
    /// 頼んだときの窓より前の要約（`BuildJob::base`）に `chunks` を足し、重ねた答えまで作った物。受け取るときに、
    /// 窓より前の要約の版が頼んだときと同じで、`chunks` をそのまま全部使うときだけ使います（違えば捨てて、
    /// `chunks` から画面の糸で作る）。
    pub ready: PrefixCounts,
}

/// 裏の糸への頼み。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Job {
    Widen(WidenJob),
    Summarize(SummarizeJob),
    Head(HeadJob),
    Prefetch(PrefetchJob),
    Build(BuildJob),
}

/// 窓を広げる読みで読んだ物（足す投稿と、新しい窓の頭より前で直下に出る最後の投稿）。
pub(crate) type Widened = (Vec<Post>, Option<Post>);

/// 裏の糸の答え。種類ごとに、答えた頼みと読んだ物を組にします（頼みと答えの種類は、いつもそろう）。
#[derive(Debug)]
pub(crate) enum Done {
    Widen(WidenJob, Box<Result<Widened, ReadError>>),
    Summarize(SummarizeJob, Result<Box<ChunkCounts>, ReadError>),
    Head(HeadJob, Result<Option<Box<Post>>, ReadError>),
    Prefetch(PrefetchJob, Result<Vec<(usize, Post)>, ReadError>),
    Build(BuildJob, Result<Built, ReadError>),
}

impl Done {
    /// 答えた頼み。
    fn job(&self) -> Job {
        match self {
            Self::Widen(job, _) => Job::Widen(job.clone()),
            Self::Summarize(job, _) => Job::Summarize(job.clone()),
            Self::Head(job, _) => Job::Head(job.clone()),
            Self::Prefetch(job, _) => Job::Prefetch(job.clone()),
            Self::Build(job, _) => Job::Build(job.clone()),
        }
    }
}

/// 窓より前の空け場所が見えたときに、1 度に広げる区切りの数（頭まで一気に引いても、足すフレームの数え直しを
/// 足した分の大きさに抑える）。
pub(crate) const WINDOW_PREPEND_CHUNKS: usize = 5;

/// 窓を縮めるときも、末尾から少なくともこれだけの投稿は手元に持ちます。
pub(crate) const WINDOW_MIN: usize = 200;

/// 読み足して広がった窓の遠い所を捨てるとき、見ているチャンネルで、見えている一番上の投稿より前に残す投稿の
/// 数（読み足すのと同じ大きさ。少し上へ戻しただけで読み直さない）。
pub(crate) const TRIM_KEEP_ABOVE: usize = WINDOW_PREPEND_CHUNKS * SUMMARY_CHUNK;

/// 遠い所を捨てるのは、これだけ以上を外せるときだけ（少しずつ何度も捨てて、読み直さない）。
pub(crate) const TRIM_MIN: usize = WINDOW_PREPEND_CHUNKS * SUMMARY_CHUNK;

/// 読み足してから、この間が経ったら、遠い所を捨てられるか見ます（その時刻まで、画面は毎フレーム残りの時間で
/// 描き直しを頼む。`collect_trims`）。
pub(crate) const TRIM_AFTER: std::time::Duration = std::time::Duration::from_secs(2 * 60);

/// 遠い所を捨てる要約を裏の糸で作れなかったとき、頼み直すまでの間。
pub(crate) const TRIM_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// 窓の頭: `min(最初の未読の位置, 直下の既読の印の位置,
/// total − WINDOW_MIN) − WINDOW_MARGIN` を区切りの頭に切り下げた位置。
pub(crate) fn head_of(first_unread: Option<usize>, mark: Option<usize>, total: usize) -> usize {
    let limit = [first_unread, mark, Some(total.saturating_sub(WINDOW_MIN))]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(0);
    head_for(limit)
}

/// 窓を縮めるための要約を作ります（`BuildJob`）。直下の印が見つかればその位置まで、無ければ最初の未読（人以外の、
/// 消していない直下の投稿。`UnreadTally` の決まり）までを見て窓の頭を決め、それより前の区切りだけをなめます
/// （投稿は持たずに捨てる）。印が見つからない（別の場所の投稿か、無い）ときは、未読なしと同じく末尾から決めます。
fn build(db: &Db, job: &BuildJob) -> Result<Built, ReadError> {
    if let Some(to) = job.to {
        debug_assert!(
            job.from.is_multiple_of(SUMMARY_CHUNK)
                && to.is_multiple_of(SUMMARY_CHUNK)
                && job.from < to
        );
        let mut chunks = Vec::new();
        for start in (job.from..to).step_by(SUMMARY_CHUNK) {
            let posts = range(db, &job.channel, start, start + SUMMARY_CHUNK)?;
            chunks.push(ChunkCounts::scan(start, &posts));
        }
        return Ok(built(job, to, chunks));
    }
    debug_assert_eq!(job.from, 0, "起動・戻すときは全部を持っている");
    let mark = match &job.mark {
        Some(id) => TopMark::of(
            db.post(&job.channel, id)?
                .as_ref()
                .map(|(at, post)| (*at, post)),
        ),
        None => TopMark::None,
    };
    let mut chunks = Vec::new();
    let mut first_unread = None;
    let mut start = 0;
    loop {
        let head = window_head(mark, first_unread, job.total);
        if start + SUMMARY_CHUNK > head {
            chunks.truncate(head / SUMMARY_CHUNK);
            return Ok(built(job, head, chunks));
        }
        let posts = range(db, &job.channel, start, start + SUMMARY_CHUNK)?;
        if mark == TopMark::None && first_unread.is_none() {
            first_unread = posts
                .iter()
                .position(top_unread)
                .map(|offset| start + offset);
        }
        chunks.push(ChunkCounts::scan(start, &posts));
        start += SUMMARY_CHUNK;
    }
}

/// 作った区切りから答えを組みます。頼んだときの窓より前の要約に区切りを足し、重ねた答えまで裏の糸で作っておきます
/// （画面の糸が縮めるフレームで重ねない）。
pub(crate) fn built(job: &BuildJob, head: usize, chunks: Vec<ChunkCounts>) -> Built {
    let ready = job.base.0.extended(chunks.clone());
    let _ = ready.merged();
    Built {
        head,
        chunks,
        ready,
    }
}

/// 直下の既読の印（窓の頭を決めるときの見方）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TopMark {
    /// 印が無い（最初の未読から決める）。
    None,
    /// 印の投稿（直下の投稿）の全体の位置。
    At(usize),
    /// 印の投稿が無い・直下の投稿ではない: 直下に未読は無い（`UnreadTally` で、印の投稿が見つからない場所と同じ）。
    Lost,
}

impl TopMark {
    /// 印の投稿を引いた答え（全体の位置と投稿。無ければ `None`）から決めます。
    pub(crate) fn of(found: Option<(usize, &Post)>) -> Self {
        match found {
            Some((at, post)) if post.parent.is_none() => Self::At(at),
            _ => Self::Lost,
        }
    }
}

/// 直下の未読に数え得る投稿か（直下で、`Post::may_be_unread`）。最初の未読を探すときに使います。
pub(crate) fn top_unread(post: &Post) -> bool {
    post.parent.is_none() && post.may_be_unread()
}

/// 窓の頭（`head_of`）を、直下の印 `mark` と最初の未読の位置 `first_unread`（印が無いときだけ見る）から決めます。
/// 起動時の要約（`build`）と、遠い所を捨てる（画面の糸）の両方が使う、窓の頭の決まりの正本です。
pub(crate) fn window_head(mark: TopMark, first_unread: Option<usize>, total: usize) -> usize {
    match mark {
        TopMark::At(at) => head_of(None, Some(at), total),
        TopMark::Lost => head_of(None, None, total),
        TopMark::None => head_of(first_unread, None, total),
    }
}

/// 裏の糸で読めなかったわけ（画面の糸が、画面の言葉の文に替えて知らせる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadError {
    /// 読むつながりを開けなかった。
    NoDatabase,
    /// 位置の範囲の投稿の数が合わなかった（`expected` 件のはずが `found` 件）。
    Missing { expected: usize, found: usize },
    /// DB の誤り（SQLite の文）。
    Db(String),
    /// 裏の糸が読む途中で落ちた・止まっていた（答えが来ない）。
    Crashed,
}

impl ReadError {
    /// 知らせに添える、画面の言葉の文（`text` は文言の鍵から文を引く）。
    pub(crate) fn detail(&self, text: impl Fn(&str) -> String) -> String {
        match self {
            Self::NoDatabase => text("posts_read_no_database"),
            Self::Missing { expected, found } => text("posts_read_missing")
                .replace("{expected}", &expected.to_string())
                .replace("{found}", &found.to_string()),
            Self::Db(error) => error.clone(),
            Self::Crashed => text("posts_read_crashed"),
        }
    }
}

impl From<rusqlite::Error> for ReadError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.to_string())
    }
}

/// 位置の範囲 `[from, to)` の投稿を読みます（数が合わなければ誤り。位置に抜けがあると、全体の位置がずれるため）。
fn range(db: &Db, channel: &str, from: usize, to: usize) -> Result<Vec<Post>, ReadError> {
    let posts = db.posts_range(channel, from, to)?;
    if posts.len() != to - from {
        return Err(ReadError::Missing {
            expected: to - from,
            found: posts.len(),
        });
    }
    Ok(posts)
}

/// 頼みを 1 つ、DB から読んで答えます（裏の糸で。テストでは、その場で読む形でも使う）。
fn run(db: Option<&Db>, job: Job) -> Done {
    let db = db.ok_or(ReadError::NoDatabase);
    match job {
        Job::Widen(job) => {
            let read = db.and_then(|db| {
                let posts = range(db, &job.channel, job.from, job.to)?;
                let before = if job.from == 0 {
                    None
                } else {
                    db.last_top_before(&job.channel, job.from)?
                };
                Ok((posts, before))
            });
            Done::Widen(job, Box::new(read))
        }
        Job::Summarize(job) => {
            // 窓より前の区切りは、いつも SUMMARY_CHUNK 件そろっている（窓の頭は区切りの頭）。
            let start = job.index * SUMMARY_CHUNK;
            let read = db.and_then(|db| {
                range(db, &job.channel, start, start + SUMMARY_CHUNK)
                    .map(|posts| Box::new(ChunkCounts::scan(start, &posts)))
            });
            Done::Summarize(job, read)
        }
        Job::Head(job) => {
            let read =
                db.and_then(|db| Ok(db.last_top_before(&job.channel, job.before)?.map(Box::new)));
            Done::Head(job, read)
        }
        Job::Prefetch(job) => {
            let read = db.and_then(|db| Ok(db.posts_by_ids(&job.channel, &job.ids)?));
            Done::Prefetch(job, read)
        }
        Job::Build(job) => {
            let read = db.and_then(|db| build(db, &job));
            Done::Build(job, read)
        }
    }
}

/// 頼み `job` を、読めなかった（`error`）と答えます。
fn lost(job: Job, error: ReadError) -> Done {
    match job {
        Job::Widen(job) => Done::Widen(job, Box::new(Err(error))),
        Job::Summarize(job) => Done::Summarize(job, Err(error)),
        Job::Head(job) => Done::Head(job, Err(error)),
        Job::Prefetch(job) => Done::Prefetch(job, Err(error)),
        Job::Build(job) => Done::Build(job, Err(error)),
    }
}

/// 裏の糸への頼みの列。窓を縮めるための要約（`Job::Build`。起動時に全部のチャンネルの分が並ぶ）より、ほかの頼み
/// （窓を広げる・飛ぶ先・受信箱の本文・作り直し）を先に読みます（すぐ古い投稿へ飛んでも、要約の後ろで待たない）。
#[derive(Default)]
struct Queue {
    urgent: VecDeque<Job>,
    later: VecDeque<Job>,
    /// 糸が動いている（落ちて止まったら偽。送る側は、送れなかったとして立て直す）。
    alive: bool,
    /// 送る側が離れた（糸を終える）。
    closed: bool,
}

impl Queue {
    /// 列に並べます（要約は後ろの列、ほかは先の列）。
    fn put(&mut self, job: Job) {
        if matches!(job, Job::Build(_)) {
            self.later.push_back(job);
        } else {
            self.urgent.push_back(job);
        }
    }

    /// 次に読む頼み（先の列から）。
    fn take(&mut self) -> Option<Job> {
        self.urgent.pop_front().or_else(|| self.later.pop_front())
    }
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Queue> {
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 糸が終わる（落ちたときも）と、列に「止まった」と書く。
struct Alive(Shared);

impl Drop for Alive {
    fn drop(&mut self) {
        lock(&self.0).alive = false;
    }
}

/// 窓の読みの、ただ 1 本の裏の糸への送り口と、答えの受け口。
pub(crate) struct Worker {
    /// DB のファイル（保存しないときは無く、頼みは送らない）。
    db_path: Option<PathBuf>,
    jobs: Option<Shared>,
    done: (Sender<Done>, Receiver<Done>),
    /// 送って、まだ答えを受け取っていない頼み。
    pending: HashSet<Job>,
    /// テストで、頼んだその場で読む（答えは、ふだんと同じく次の `finish_window_jobs` で受け取る。時間で落ちない
    /// ように、テストでは既定でこの形）。
    #[cfg(test)]
    pub inline: bool,
}

impl Worker {
    pub(crate) fn new(db_path: Option<PathBuf>) -> Self {
        Self {
            db_path,
            jobs: None,
            done: mpsc::channel(),
            pending: HashSet::new(),
            #[cfg(test)]
            inline: true,
        }
    }

    /// 頼みを送ります（同じ頼みを答えの前に重ねない）。保存しないときは送らず偽。
    pub(crate) fn send(&mut self, job: Job) -> bool {
        let Some(path) = self.db_path.clone() else {
            return false;
        };
        if self.pending.contains(&job) {
            return true;
        }
        #[cfg(test)]
        if self.inline {
            let db = Db::open_reader(&path).ok();
            let _ = self.done.0.send(run(db.as_ref(), job.clone()));
            self.pending.insert(job);
            return true;
        }
        let shared = match &self.jobs {
            Some(shared) => shared.clone(),
            None => {
                let shared: Shared = Arc::new((
                    Mutex::new(Queue {
                        alive: true,
                        ..Queue::default()
                    }),
                    Condvar::new(),
                ));
                let queue = shared.clone();
                let done = self.done.0.clone();
                let spawned = std::thread::Builder::new()
                    .name("post-window".to_owned())
                    .spawn(move || {
                        let _alive = Alive(queue.clone());
                        // つながりは 1 つを使い回す（開けなかったら、次の頼みでまた開く）。
                        let mut db: Option<Db> = None;
                        loop {
                            let job = {
                                let mut waiting = lock(&queue);
                                loop {
                                    if waiting.closed {
                                        return;
                                    }
                                    if let Some(job) = waiting.take() {
                                        break job;
                                    }
                                    waiting = queue
                                        .1
                                        .wait(waiting)
                                        .unwrap_or_else(PoisonError::into_inner);
                                }
                            };
                            if db.is_none() {
                                db = Db::open_reader(&path).ok();
                            }
                            // 読む途中で落ちても、その頼みは「読めなかった」と答え、糸は続ける（読み込み中のまま
                            // 残さない）。つながりは開き直す。
                            let answer =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    run(db.as_ref(), job.clone())
                                }))
                                .unwrap_or_else(|_| {
                                    db = None;
                                    lost(job, ReadError::Crashed)
                                });
                            let _ = done.send(answer);
                            crate::wake::wake();
                        }
                    });
                if spawned.is_err() {
                    self.give_up();
                    return false;
                }
                self.jobs = Some(shared.clone());
                shared
            }
        };
        {
            let mut queue = lock(&shared);
            if !queue.alive {
                drop(queue);
                // 糸が止まっていた: 送ってあった頼みにも、もう答えは来ない。次に送るときは糸を立て直す。
                self.jobs = None;
                self.give_up();
                return false;
            }
            queue.put(job.clone());
        }
        shared.1.notify_one();
        self.pending.insert(job);
        true
    }

    /// 送ってあった頼みに答えが来ないと分かった（糸が止まった・立てられない）: 頼みを全部「読めなかった」と答え、
    /// 待ちを空にします（読み込み中を外し、受け取る側が知らせる）。
    fn give_up(&mut self) {
        for job in std::mem::take(&mut self.pending) {
            let _ = self.done.0.send(lost(job, ReadError::Crashed));
        }
    }

    /// 送って答えを待っている頼みが無いか（テスト用。頼み続けていないことを確かめる）。
    #[cfg(test)]
    pub(crate) fn idle(&self) -> bool {
        self.pending.is_empty()
    }

    /// 糸が止まった形にします（テスト用。送り口の向こうが無い）。
    #[cfg(test)]
    pub(crate) fn stop_thread_for_test(&mut self) {
        self.close();
        self.jobs = Some(Arc::new((Mutex::new(Queue::default()), Condvar::new())));
    }

    /// 裏の糸を終えます（列を閉じる）。
    fn close(&mut self) {
        if let Some(shared) = self.jobs.take() {
            lock(&shared).closed = true;
            shared.1.notify_all();
        }
    }

    /// 頼みを送ってあったことにします（テスト用。止まった糸に送ってあった頼み）。
    #[cfg(test)]
    pub(crate) fn pretend_sent_for_test(&mut self, job: Job) {
        self.pending.insert(job);
    }

    /// 届いた答え（届いた順）。受け取った頼みは、また送れるようになります。
    pub(crate) fn finished(&mut self) -> Vec<Done> {
        let mut finished = Vec::new();
        while let Ok(done) = self.done.1.try_recv() {
            self.pending.remove(&done.job());
            finished.push(done);
        }
        finished
    }

    /// 裏の糸の答えが 1 つ届くまで待ち、受け口に戻します（テストで、本当の糸を確かめる。上限は長くとり、
    /// 超えたら落とす。ふつうは数ミリ秒で届く）。
    #[cfg(test)]
    pub(crate) fn wait_answer(&mut self) {
        const ANSWER_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
        let done = self
            .done
            .1
            .recv_timeout(ANSWER_LIMIT)
            .expect("裏の糸の答えが 60 秒のうちに届かない");
        self.done.0.send(done).unwrap();
    }

    /// 答えを待っている依頼に入っている投稿を、`job` から除きます。覚えを捨てる前の依頼は、答えを使わないので
    /// 数えません。
    pub(crate) fn drop_requested(&self, job: &mut PrefetchJob) {
        for pending in &self.pending {
            if let Job::Prefetch(sent) = pending
                && sent.channel == job.channel
                && sent.forgets == job.forgets
            {
                let sent: HashSet<&String> = sent.ids.iter().collect();
                job.ids.retain(|id| !sent.contains(id));
            }
        }
    }

    /// 受信箱の行の本文を読んでいるか（テスト用。画面は、行ごとに読み込み中を出す）。
    #[cfg(test)]
    pub(crate) fn prefetching(&self) -> bool {
        self.pending
            .iter()
            .any(|job| matches!(job, Job::Prefetch(_)))
    }

    /// チャンネル `channel` の、窓より前の投稿を読む頼み（広げる・窓の頭の 1 つ前）のうち、一番古い直しの通し番号
    /// （読んでいる間の直しの控えを、それより前の分は捨ててよい）。待っていなければ `None`。
    pub(crate) fn oldest_since(&self, channel: &str) -> Option<u64> {
        self.pending
            .iter()
            .filter_map(|job| match job {
                Job::Widen(job) if job.channel == channel => Some(job.since),
                Job::Head(job) if job.channel == channel => Some(job.since),
                _ => None,
            })
            .min()
    }

    /// チャンネル `channel` の、窓を縮めるための要約を作っているか（同じチャンネルの頼みを重ねない）。
    pub(crate) fn building(&self, channel: &str) -> bool {
        self.pending
            .iter()
            .any(|job| matches!(job, Job::Build(job) if job.channel == channel))
    }

    /// チャンネル `channel` の窓を広げる読みを待っているか（読み込み中の行を出す）。
    pub(crate) fn widening(&self, channel: &str) -> bool {
        self.pending
            .iter()
            .any(|job| matches!(job, Job::Widen(job) if job.channel == channel))
    }
}

impl Drop for Worker {
    /// 送り口を捨てたら、裏の糸も終える（待っている列を閉じる）。
    fn drop(&mut self) {
        self.close();
    }
}

/// 全体の位置 `at` の投稿を窓に入れるときの、新しい窓の頭（`WINDOW_MARGIN` 前を、区切りの頭に切り下げる）。
pub(crate) fn head_for(at: usize) -> usize {
    at.saturating_sub(WINDOW_MARGIN) / SUMMARY_CHUNK * SUMMARY_CHUNK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 窓の頭は_直下の印が根ならその位置_根でない印と無い印は未読なし_印が無ければ最初の未読から決める()
     {
        let posts = crate::channel_summary::tests::mixed(3_000);
        let root = posts.iter().position(|post| post.parent.is_none()).unwrap();
        let reply = posts.iter().position(|post| post.parent.is_some()).unwrap();
        assert_eq!(TopMark::of(Some((root, &posts[root]))), TopMark::At(root));
        assert_eq!(TopMark::of(Some((reply, &posts[reply]))), TopMark::Lost);
        assert_eq!(TopMark::of(None), TopMark::Lost);
        let total = posts.len();
        assert_eq!(
            window_head(TopMark::At(2_500), Some(10), total),
            head_of(None, Some(2_500), total)
        );
        // 根でない印・無い印: 最初の未読は見ず、末尾から決める（`UnreadTally` の、印が見つからない場所と同じ）。
        assert_eq!(
            window_head(TopMark::Lost, Some(10), total),
            head_of(None, None, total)
        );
        let first_unread = posts.iter().position(top_unread);
        assert_eq!(
            window_head(TopMark::None, first_unread, total),
            head_of(first_unread, None, total)
        );
        // 最初の未読に数え得るのは、人以外が書いた、消していない直下の投稿だけ（`Post::may_be_unread`）。
        assert!(posts.iter().all(|post| top_unread(post)
            == (post.parent.is_none()
                && post.author != crate::channel::Member::User
                && !post.deleted())));
    }

    #[test]
    fn 起動時の要約が並んでいても_窓を広げる読みと飛ぶ先の読みを先に読む() {
        let build = |channel: &str| {
            Job::Build(BuildJob {
                channel: channel.to_owned(),
                from: 0,
                to: None,
                total: 1_000,
                mark: None,
                base: BasePrefix::default(),
            })
        };
        let widen = Job::Widen(WidenJob {
            channel: "a".to_owned(),
            from: 0,
            to: 200,
            since: 0,
            generation: 0,
        });
        let head = Job::Head(HeadJob {
            channel: "a".to_owned(),
            before: 200,
            since: 0,
        });
        let mut queue = Queue::default();
        for job in [
            build("a"),
            build("b"),
            widen.clone(),
            build("c"),
            head.clone(),
        ] {
            queue.put(job);
        }
        let order: Vec<Job> = std::iter::from_fn(|| queue.take()).collect();
        assert_eq!(order, vec![widen, head, build("a"), build("b"), build("c")]);
    }
}
