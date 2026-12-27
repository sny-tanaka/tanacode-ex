//! チャンネルとスレッドの投稿に出てくるファイルのパスを、押すとエディタで開くリンクにするための、あるかどうかの確かめ。
//!
//! 1 対 1 の会話（`file_links::Resolver`）は描きながらディスクを見ますが、投稿の一覧は書き手ごとに見るフォルダが違い、
//! 数も多いので、描く間はディスクを見ません。画面に出た投稿のパスだけを裏の糸で 1 回確かめ、結果を覚えます。
//!
//! - 探す所（[`Place`]）は書き手で決まります。エージェントの投稿はその作業フォルダと追加したフォルダ、人の投稿は
//!   チャンネルの作業フォルダです。エージェントの作業フォルダが無くなっていたら（worktree を片付けた・消えた）、
//!   チャンネルの作業フォルダの同じ相対パスを代わりにし、代わりだと分かるようにします（[`Hit::note`]）。そこにも
//!   無ければ、追加したフォルダを探し、どのフォルダの物かを同じように知らせます。
//!   作業フォルダがあるのにファイルが無いときは、代わりを探しません（消した・まだ取り込んでいないファイルなので）。
//! - ファイルが変わったと分かる出来事（`TanacodeApp` の、エクスプローラーを読み直す所と窓に戻ったとき）と、押したら
//!   無かったときに `refresh` を呼び、次に画面に出たときに確かめ直します。確かめ直す間は前の結果のままにします。
//! - エージェントが投稿に付けたファイル（`Store::linked`）も、同じ仕組みで種類と大きさを確かめます。

use crate::disk_gate::{Gate, STALL, Ticket};
use crate::file_links::{Files, Hit, Resolver};
use crate::post_file::Shown;
use crate::wake::Repaint;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    hash::Hash,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

/// 覚えておく結果の数の上限。超えたら全部忘れて確かめ直します（画面に出ている物は少ないので、すぐ埋まり直す）。
const KEPT_LIMIT: usize = 4096;

/// 投稿の中のパスを探す所（書き手で決まる）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Place {
    /// 書き手の作業フォルダ（人の投稿なら、チャンネルの作業フォルダ）。
    pub own: Option<PathBuf>,
    /// 書き手に追加したフォルダ。
    pub added: Vec<PathBuf>,
    /// `own` が無くなっていたら、代わりに見るフォルダ（チャンネルの作業フォルダ）。
    pub instead: Option<PathBuf>,
}

/// 見つかったファイル。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    path: PathBuf,
    /// 書き手の作業フォルダが無く、代わりに見つけたフォルダ（チャンネルの作業フォルダか、追加したフォルダ）。
    instead: Option<PathBuf>,
}

/// パスを確かめます（ディスクを見るので、裏の糸で呼ぶ）。
fn check(place: &Place, home: Option<PathBuf>, path: &str) -> Option<Found> {
    let own = place.own.clone().filter(|folder| folder.is_dir());
    // 絶対パスと `~/` は作業フォルダと関わらないので、代わりを探さない。
    let relative = !path.starts_with('/') && !path.starts_with("~/");
    // 作業フォルダが無ければ、追加したフォルダより先に代わりを見る。追加したフォルダは別のリポジトリのことが多く、
    // 同じ相対パス（`README.md` など）があっても別の物なので後にする。どちらも、わけを出す（`Notes`）。
    if own.is_none() && relative {
        return place.instead.iter().chain(&place.added).find_map(|folder| {
            let path = Resolver::new(Some(folder.clone()), Vec::new(), None).resolve(path)?;
            Some(Found {
                path,
                instead: Some(folder.clone()),
            })
        });
    }
    Resolver::new(own, place.added.clone(), home)
        .resolve(path)
        .map(|path| Found {
            path,
            instead: None,
        })
}

/// 書き手の作業フォルダが無く、代わりのフォルダのファイルを開くことを知らせる文。
#[derive(Default)]
pub(crate) struct Notes {
    /// チャンネルの作業フォルダの物。
    pub channel: String,
    /// 書き手に追加したフォルダの物（`{folder}` はそのフォルダの名前）。
    pub added: String,
}

/// 確かめるパスと、探す所。
type Question = (Place, String);

/// 同時に確かめる数。
const CHECKS: usize = 2;
/// 応答しないドライブで止まった物も含めた、確かめるスレッドの数の上限。
const MAX_CHECK_THREADS: usize = 8;

/// 確かめる物と、頼んだときの `Store::round`。
type Job<Q> = (Q, u64);

/// 確かめる物が、どこのファイルか（止まったドライブを見分ける。`disk_gate`）。
trait OnDisk {
    fn place(&self) -> &Path;
}

impl OnDisk for Question {
    fn place(&self) -> &Path {
        let (place, path) = self;
        match &place.own {
            Some(own) if !path.starts_with('/') => own,
            _ => Path::new(path),
        }
    }
}

impl OnDisk for PathBuf {
    fn place(&self) -> &Path {
        self
    }
}

/// 頼まれた物（`Q`）を、バックグラウンドの数本のスレッドで 1 つずつ確かめる仕組み。応答しないドライブの物があっても、ほかの物は
/// 進めます。結果を覚えるのは呼ぶ側です。
struct Checker<Q, A> {
    /// これから確かめる物。
    asked: HashSet<Q>,
    /// 順番を待っているか、確かめている物。
    pending: HashSet<Q>,
    /// 順番を待っている物（スレッドが手の空いた順に取る）。
    waiting: Arc<Mutex<VecDeque<Job<Q>>>>,
    gate: Arc<Gate>,
    sender: mpsc::Sender<(Q, Known<A>)>,
    done: mpsc::Receiver<(Q, Known<A>)>,
}

impl<Q, A> Default for Checker<Q, A> {
    fn default() -> Self {
        let (sender, done) = mpsc::channel();
        Self {
            asked: HashSet::new(),
            pending: HashSet::new(),
            waiting: Arc::default(),
            gate: Gate::new(CHECKS, MAX_CHECK_THREADS, STALL),
            sender,
            done,
        }
    }
}

/// 順番を待っている物から、今始めてよい最初の物を取ります。待っているのに始められなければ、次に見直すまでの時間を返します。
fn next_job<Q: OnDisk>(
    waiting: &Mutex<VecDeque<Job<Q>>>,
    gate: &Arc<Gate>,
) -> Result<(Job<Q>, Ticket), Option<Duration>> {
    let mut waiting = waiting.lock().unwrap_or_else(|error| error.into_inner());
    let mut retry: Option<Duration> = None;
    for at in 0..waiting.len() {
        match gate.start(waiting[at].0.place()) {
            Ok(ticket) => return waiting.remove(at).map(|job| (job, ticket)).ok_or(None),
            Err(wait) => retry = Some(retry.map_or(wait, |known| known.min(wait))),
        }
    }
    Err(retry)
}

impl<Q, A> Checker<Q, A>
where
    Q: OnDisk + Clone + Eq + Hash + Send + 'static,
    A: Send + 'static,
{
    /// 確かめるように頼みます。既に頼んであれば何もしません。
    fn ask(&mut self, repaint: &Repaint, question: Q) {
        if !self.pending.contains(&question) && self.asked.insert(question) {
            repaint.request_repaint();
        }
    }

    /// 終わった結果（と、頼んだときの `round`）を返し、頼まれた物があれば確かめ始めます。
    fn poll<C>(
        &mut self,
        repaint: &Repaint,
        round: u64,
        check: impl FnOnce() -> C,
    ) -> Vec<(Q, Known<A>)>
    where
        C: Fn(&Q) -> Option<A> + Send + Sync + 'static,
    {
        let finished: Vec<_> = self.done.try_iter().collect();
        for (question, _) in &finished {
            self.pending.remove(question);
        }
        if self.pending.is_empty() && self.asked.is_empty() {
            return finished;
        }
        self.waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .extend(self.asked.iter().cloned().map(|question| (question, round)));
        self.pending.extend(self.asked.drain());
        let mut first = match next_job(&self.waiting, &self.gate) {
            Ok(first) => first,
            Err(retry) => {
                if let Some(retry) = retry {
                    repaint.request_repaint_after(retry);
                }
                return finished;
            }
        };
        let check = Arc::new(check());
        let retry = loop {
            let (check, repaint) = (check.clone(), repaint.clone());
            let (waiting, gate) = (self.waiting.clone(), self.gate.clone());
            let sender = self.sender.clone();
            std::thread::spawn(move || {
                let mut next = Ok(first);
                while let Ok(((question, round), ticket)) = next {
                    // 途中で落ちたら、見つからなかったことにする（頼み直し続けない）。
                    let look = std::panic::AssertUnwindSafe(|| check(&question));
                    let found = std::panic::catch_unwind(look).ok().flatten();
                    drop(ticket);
                    let _ = sender.send((question, Known { found, round }));
                    repaint.request_repaint();
                    next = next_job(&waiting, &gate);
                }
            });
            match next_job(&self.waiting, &self.gate) {
                Ok(next) => first = next,
                Err(retry) => break retry,
            }
        };
        // 動いている物が止まったら、その分のスレッドを足せるように見直す。
        if retry.is_some() {
            repaint.request_repaint_after(STALL);
        }
        finished
    }

    #[cfg(test)]
    fn idle(&self) -> bool {
        self.asked.is_empty() && self.pending.is_empty()
    }
}

/// 覚えた結果。
struct Known<A> {
    found: Option<A>,
    /// 頼んだときの `Store::round`。
    round: u64,
}

/// 確かめた結果の覚えと、確かめを頼んだ物。
#[derive(Default)]
pub(crate) struct Store {
    /// 確かめた結果。
    known: HashMap<Place, HashMap<String, Known<Found>>>,
    /// 覚えている結果の数。
    kept: usize,
    checker: Checker<Question, Found>,
    /// 投稿に付いたファイル（`channel::Attached::Linked`）の、カードに出す中身。
    linked: HashMap<PathBuf, Known<Shown>>,
    linked_checker: Checker<PathBuf, Shown>,
    /// `refresh` のたびに進む数。これより前に頼んだ結果は、次に画面に出たときに確かめ直す。
    round: u64,
    /// 確かめ終えたときなどに、描き直しを頼む。
    repaint: Repaint,
    /// ディスクを確かめに行った回数（テスト用）。
    #[cfg(test)]
    pub checked: usize,
}

impl Store {
    pub(crate) fn new(repaint: Repaint) -> Self {
        Self {
            repaint,
            ..Self::default()
        }
    }

    /// ファイルが変わったかもしれない。覚えた結果を、次に画面に出たときに確かめ直します。
    pub(crate) fn refresh(&mut self) {
        self.round += 1;
    }

    /// 確かめ終えた物を受け取り、頼まれた物があれば裏で確かめ始めます（描き始めに 1 回呼ぶ）。
    pub(crate) fn poll(&mut self, home: impl FnOnce() -> Option<PathBuf>) {
        let finished = self.checker.poll(&self.repaint, self.round, || {
            let home = home();
            move |(place, path): &Question| check(place, home.clone(), path)
        });
        #[cfg(test)]
        {
            self.checked += finished.len();
        }
        for (question, known) in finished {
            self.keep(question, known);
        }
        let finished = self.linked_checker.poll(&self.repaint, self.round, || {
            |path: &PathBuf| Some(Shown::look(path, &crate::post_file::file_name(path)))
        });
        #[cfg(test)]
        {
            self.checked += finished.len();
        }
        if self.linked.len() + finished.len() > KEPT_LIMIT {
            self.linked.clear();
        }
        // スマホに出す中身は、描き直したフレームで作り直す。
        if !finished.is_empty() {
            self.repaint.request_repaint();
        }
        self.linked.extend(finished);
    }

    /// 投稿に付いたファイルの、カードに出す中身。覚えた結果だけを返し、無いか古ければバックグラウンドで確かめます。
    pub(crate) fn linked(&mut self, path: &Path) -> Shown {
        let known = self.linked.get(path);
        let shown = known.map_or_else(
            || Shown::unchecked(path),
            |known| known.found.unwrap_or(Shown::MISSING),
        );
        if known.is_none_or(|known| known.round != self.round) {
            self.linked_checker.ask(&self.repaint, path.to_path_buf());
        }
        shown
    }

    fn keep(&mut self, (place, path): Question, known: Known<Found>) {
        if self.kept >= KEPT_LIMIT {
            self.known.clear();
            self.kept = 0;
        }
        let paths = self.known.entry(place).or_default();
        if paths.insert(path, known).is_none() {
            self.kept += 1;
        }
    }

    /// 確かめを頼んだ物も、確かめている物も無いか（テストで、終わるまで待つ）。
    #[cfg(test)]
    pub(crate) fn idle(&self) -> bool {
        self.checker.idle() && self.linked_checker.idle()
    }
}

/// 1 つの投稿の本文に渡す口。描く間は覚えた結果だけを見て、足りない物を控えます。
pub(crate) struct PostFiles<'a> {
    store: &'a crate::shared::Shared<Store>,
    place: Place,
    notes: Notes,
    /// 覚えていない・確かめ直すパス。
    wanted: RefCell<Vec<String>>,
}

impl<'a> PostFiles<'a> {
    pub(crate) fn new(store: &'a crate::shared::Shared<Store>, place: Place, notes: Notes) -> Self {
        Self {
            store,
            place,
            notes,
            wanted: RefCell::default(),
        }
    }

    /// 本文が画面に見えていた。足りなかったパスを、次のフレームで裏で確かめます（見えなければ呼ばない）。
    pub(crate) fn seen(&self) {
        let wanted = self.wanted.take();
        if wanted.is_empty() {
            return;
        }
        let mut store = self.store.lock();
        for path in wanted {
            let Store {
                checker, repaint, ..
            } = &mut *store;
            checker.ask(repaint, (self.place.clone(), path));
        }
    }
}

impl Files for PostFiles<'_> {
    fn find(&self, path: &str) -> Option<Hit> {
        let store = self.store.lock();
        let known = store
            .known
            .get(&self.place)
            .and_then(|paths| paths.get(path));
        if known.is_none_or(|known| known.round != store.round) {
            self.wanted.borrow_mut().push(path.to_owned());
        }
        let found = known?.found.as_ref()?;
        Some(Hit {
            path: found.path.clone(),
            note: found.instead.as_ref().map(|folder| {
                if self.place.instead.as_ref() == Some(folder) {
                    return self.notes.channel.clone();
                }
                let name = folder.file_name().unwrap_or(folder.as_os_str());
                self.notes
                    .added
                    .replace("{folder}", &name.to_string_lossy())
            }),
        })
    }

    fn late(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(root: &std::path::Path, path: &str) -> PathBuf {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn 書き手の作業フォルダで探し_無くなっていたらチャンネルのフォルダを代わりにする() {
        let dir = tempfile::tempdir().unwrap();
        let (own, channel) = (dir.path().join("own"), dir.path().join("channel"));
        let mine = file(&own, "src/a.rs");
        let shared = file(&channel, "src/a.rs");
        let other = file(&channel, "src/b.rs");
        let extra = dir.path().join("added");
        let added = file(&extra, "docs/c.md");
        let place = Place {
            own: Some(own.clone()),
            added: vec![extra.clone()],
            instead: Some(channel.clone()),
        };
        let found = |path: &str| {
            check(&place, Some(dir.path().to_path_buf()), path)
                .map(|found| (found.path, found.instead))
        };
        assert_eq!(found("src/a.rs"), Some((mine, None)));
        assert_eq!(found("docs/c.md"), Some((added.clone(), None)));
        // 作業フォルダがある間は、そこに無いファイルをチャンネルのフォルダで代えない。
        assert_eq!(found("src/b.rs"), None);
        assert_eq!(found("~/channel/src/b.rs"), Some((other.clone(), None)));
        // フォルダは、押せるようにしない（1 対 1 と同じ）。
        assert_eq!(found(&dir.path().join("own").to_string_lossy()), None);
        std::fs::remove_dir_all(&own).unwrap();
        assert_eq!(found("src/a.rs"), Some((shared, Some(channel.clone()))));
        assert_eq!(found("src/b.rs"), Some((other.clone(), Some(channel))));
        // 追加したフォルダの物も、代わりだと分かるようにする。
        assert_eq!(found("docs/c.md"), Some((added, Some(extra))));
        assert_eq!(found(&other.to_string_lossy()), Some((other.clone(), None)));
        assert_eq!(found("src/none.rs"), None);
    }

    #[test]
    fn 同じパスが_3_か所にあれば_作業フォルダ_チャンネルのフォルダ_追加したフォルダの順に開く() {
        let dir = tempfile::tempdir().unwrap();
        let [own, channel, added] = ["own", "channel", "added"].map(|name| dir.path().join(name));
        let [mine, shared, other] = [&own, &channel, &added].map(|root| file(root, "README.md"));
        let place = Place {
            own: Some(own.clone()),
            added: vec![added.clone()],
            instead: Some(channel.clone()),
        };
        let found = |place: &Place| {
            check(place, None, "README.md").map(|found| (found.path, found.instead))
        };
        assert_eq!(found(&place), Some((mine, None)));
        std::fs::remove_dir_all(&own).unwrap();
        // 別のリポジトリかもしれない追加したフォルダより、チャンネルのフォルダを先にする。
        let in_channel = Some((shared.clone(), Some(channel)));
        assert_eq!(found(&place), in_channel);
        // 片付けて、作業フォルダの記録ごと無いときも同じ。
        let cleaned = Place {
            own: None,
            ..place.clone()
        };
        assert_eq!(found(&cleaned), in_channel);
        std::fs::remove_file(&shared).unwrap();
        assert_eq!(found(&place), Some((other, Some(added))));
    }

    #[test]
    fn 見えた投稿のパスだけを裏で_1_回確かめ_変わったと知らされたら確かめ直す() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::shared::Shared::new(Store::default());
        let place = Place {
            own: Some(dir.path().to_path_buf()),
            ..Place::default()
        };
        let look = |visible: bool| {
            let files = PostFiles::new(&store, place.clone(), Notes::default());
            let hit = files.find("src/a.rs").map(|hit| hit.path);
            if visible {
                files.seen();
            }
            hit
        };
        let settle = || {
            let limit = std::time::Instant::now() + crate::test_wait::LIMIT;
            loop {
                store.lock().poll(|| None);
                if store.lock().idle() {
                    break;
                }
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        assert_eq!(look(false), None);
        settle();
        assert_eq!(store.lock().checked, 0, "見えない投稿は確かめない");
        for _ in 0..3 {
            assert_eq!(look(true), None);
            settle();
        }
        assert_eq!(store.lock().checked, 1, "無かったことも覚える");
        let path = file(dir.path(), "src/a.rs");
        assert_eq!(look(true), None);
        store.lock().refresh();
        look(true);
        settle();
        assert_eq!(look(true), Some(path.clone()));
        // 消えても、確かめ直すまでは前の結果のまま。
        std::fs::remove_file(&path).unwrap();
        store.lock().refresh();
        assert_eq!(look(true), Some(path));
        settle();
        assert_eq!(look(true), None);
        assert_eq!(store.lock().checked, 3);
    }

    #[test]
    fn 付いたファイルは_1_回だけ確かめ_消えて戻ったら確かめ直す() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::default();
        let settle = |store: &mut Store| {
            let limit = std::time::Instant::now() + crate::test_wait::LIMIT;
            while {
                store.poll(|| None);
                !store.idle()
            } {
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let path = file(dir.path(), "まとめ.md");
        // 確かめ終わるまでは「見つかりません」と出さない。
        assert!(store.linked(&path).checking);
        settle(&mut store);
        for _ in 0..3 {
            let shown = store.linked(&path);
            assert!(!shown.checking && shown.info.is_some());
            settle(&mut store);
        }
        assert_eq!(store.checked, 1, "描くたびにディスクを見ない");
        std::fs::remove_file(&path).unwrap();
        store.refresh();
        store.linked(&path);
        settle(&mut store);
        assert_eq!(store.linked(&path), Shown::MISSING);
        file(dir.path(), "まとめ.md");
        store.refresh();
        store.linked(&path);
        settle(&mut store);
        assert!(store.linked(&path).info.is_some());
    }

    #[test]
    fn 戻ってこないファイルがあっても_ほかのファイルは確かめ終える() {
        let repaint = Repaint::default();
        let mut checker = Checker::<PathBuf, bool>::default();
        let (release, held) = mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let stuck = |n: usize| PathBuf::from(format!("/Volumes/dead/{n}"));
        // 同時に確かめる数だけ、戻ってこない物で埋める。
        for n in 0..CHECKS {
            checker.ask(&repaint, stuck(n));
        }
        let mut finished = Vec::new();
        let mut poll = |checker: &mut Checker<PathBuf, bool>| {
            let held = held.clone();
            let check = move |path: &PathBuf| {
                if path.starts_with("/Volumes/dead") {
                    let _ = held.lock().unwrap().recv();
                }
                Some(true)
            };
            let done = checker.poll(&repaint, 0, || check);
            finished.extend(done.into_iter().map(|(path, _)| path));
            finished.len()
        };
        poll(&mut checker);
        for n in 0..50 {
            checker.ask(&repaint, stuck(CHECKS + n));
            checker.ask(&repaint, PathBuf::from(format!("/work/{n}")));
        }
        crate::test_wait::until("ほかのファイル", || poll(&mut checker) == 50);
        assert!(checker.gate.running() <= MAX_CHECK_THREADS);
        // ドライブが戻れば、残りも確かめる。
        drop(release);
        crate::test_wait::until("戻ったドライブ", || {
            poll(&mut checker) == 100 + CHECKS && checker.idle()
        });
    }
}
