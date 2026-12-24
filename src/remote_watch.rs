//! スマホの画面が開いているフォルダ・ファイルの見張り（OS の知らせ。macOS では FSEvents。tanacode の WatchOpenFiles と
//! 同じく、アプリの外（git・ほかのエディタ・ターミナルのコマンド）で変わった物にも気づく）。
//!
//! 決めたこと:
//! - 見張るのは、スマホが開いている 1 つの場所だけ（接続ごと。待ち受けが持ち、閉じたら外す）。画面が裏に回ったら外し、
//!   前に出たら付け直して読み直させる（`remote_server`）
//! - 見るのは、その場所の実体（リンクなら行き先）だけ（直下だけ。親フォルダはホームのような大きなフォルダのことがあるので
//!   見ない）。FSEvents はパスで見張るので、名前の付け替えで保存する・消して作り直す・フォルダごと消える・親フォルダごと
//!   消えて作り直される（ブランチの切り替え）、にも気づく。付けるときに無い場所は、いちばん近くにある親フォルダが作業フォルダ
//!   （か追加したフォルダ）の中にある間だけ、その親フォルダを代わりに見て、できたら実体の見張りに付け替える（`places`）。
//!   知らせの中身（どのパスか）は使わず、知らせが
//!   来たら待ち受けが場所の様子（`remote_contents::Stamp`）を見直し、変わっていたときだけスマホに知らせる（知らせの重なり
//!   や、パスの書き方の違いに左右されない）
//! - 知らせは「起こすだけ」の印（`tokio::sync::Notify`。待っていなければ 1 つだけ取っておき、重なった知らせは 1 つに
//!   まとまる）
//! - 付ける・外す（FSEvents の流れを作る・止めて糸を待つ）は止まって待つ仕事なので、待ち受けは tokio の糸の上では
//!   行わない（`start_blocking` と、捨てたときの `Drop`）
//! - リンクの行き先は付けるときに解くが、知らせが来たとき・前に出たとき・ずれの備えの見直しのときに解き直し、違っていれば
//!   付け直す（`refresh_blocking`。リンクの置き場は見ないので、リンクの付け替えにはすぐには気づかない。tanacode と同じ）
//! - 知らせを取りこぼしたときの備えは、待ち受けが Mac の画面の見直し（`SYNC_TICK`。ずれの備えの番号
//!   `Snapshot::resync`）に合わせて様子を見直すこと。時計で見回らない

use notify::{RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

/// 付けた見張り。捨てると外れる（tokio の糸の上で捨てたときは、止まって待つ外しを止まってよい糸へ回す）。
pub(crate) struct FileWatch {
    watcher: Option<notify::RecommendedWatcher>,
    /// 頼まれた場所と、付けたときに解いた見張る場所（`places`。リンクが付け替えられたら変わる）。
    path: PathBuf,
    places: Vec<PathBuf>,
    /// 無い場所の代わりに近い親フォルダを見てよい範囲（作業フォルダと追加したフォルダ）と、付けたときに場所が無く、親フォルダを
    /// 代わりに見ているか（`places`）。
    bounds: Vec<PathBuf>,
    waiting: bool,
    /// 変更の一覧の見張りで、git の置き場が変わった（`.git` ができた・消えた）印。立ったら待ち受けが付け直す。
    stale: Arc<std::sync::atomic::AtomicBool>,
    /// 変更の一覧の見張りで、git に無視を聞いた回数（テストで、聞きすぎていないかを見る）。
    // 製品では読まない（数えるのは見分けの側。テストだけが `asked` で読む）
    #[cfg_attr(not(test), allow(dead_code))]
    asked: Arc<std::sync::atomic::AtomicUsize>,
    /// 変更の一覧の見張りで、決まり・設定のファイルの見比べ（様子は `TreeFilter::rules` の 1 か所に持つ）。
    rules: Option<Rules>,
}

/// 変更の一覧の見張りの、決まり・設定のファイルの見比べの口（待ち受けが、まとめの終わりと見直しのときに使う。見分けは
/// OS の見張りの糸と分け合う）。
#[derive(Clone)]
pub(crate) struct Rules {
    filter: Arc<std::sync::Mutex<TreeFilter>>,
    stale: Arc<std::sync::atomic::AtomicBool>,
    /// 知らせが来たのに、前の見比べから `RECHECK_GAP` たっていないので見比べなかった印（待ち受けが、まとめの終わりに
    /// `recheck` する）。
    wanted: Arc<Notify>,
    /// 見分けた知らせのパスと答えの記録（テストが、捨てた知らせも届いて見分けたことを確かめる。FSEvents は別のファイルの
    /// 知らせを起きた順に届けるとは限らないので、区切りの知らせでは確かめられない）。
    #[cfg(test)]
    took: Took,
}

/// 見分けた知らせのパスと答えの記録と、記録したことの知らせ（テストだけ）。
#[cfg(test)]
#[derive(Clone, Default)]
struct Took {
    log: Arc<std::sync::Mutex<Vec<(PathBuf, Seen)>>>,
    wake: Arc<Notify>,
}

impl Rules {
    fn lock(&self) -> std::sync::MutexGuard<'_, TreeFilter> {
        self.filter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 見比べなかった知らせのあとの、まとめの終わりの見比べ（最後の変化を取りこぼさない）。変わっていれば真（決まりなら
    /// 覚えを捨て、設定や、外のファイルができた・消えたなら付け直しの印を立てる）。止まって待つ（OS の見張りの糸の見分けを
    /// 待つことがある）。
    pub(crate) fn recheck(&self) -> bool {
        let changed = self.lock().recheck(std::time::Instant::now());
        if changed
            .as_ref()
            .is_some_and(|(seen, _)| *seen == Seen::Moved)
        {
            self.stale.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        changed.is_some()
    }

    /// 見比べなかった知らせが来た印（待ち受けが待つ）。
    pub(crate) fn wanted(&self) -> Arc<Notify> {
        self.wanted.clone()
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        let Some(watcher) = self.watcher.take() else {
            return;
        };
        // FSEvents の流れを止めて糸を待つので、tokio の糸の上なら止まってよい糸で行う（接続の終わり・付け替え・裏に回った
        // ときのどれでも）
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(move || drop(watcher));
            }
            Err(_) => drop(watcher),
        }
    }
}

impl FileWatch {
    /// `path` の実体（リンクなら行き先）を見張り、何か変わったら `changed` を起こす。無い場所は、いちばん近くにある親フォルダが
    /// `bounds`（作業フォルダと追加したフォルダ）の中にあれば、その親フォルダを代わりに見る（できたら実体の見張りに付け替える。
    /// `refresh_blocking`）。見張れなければ `None`（親フォルダが範囲の外など。そのときは、付け直し・ずれの備えの見直しで気づく）。
    /// 止まって待つ。
    pub(crate) fn start(path: &Path, bounds: &[PathBuf], changed: Arc<Notify>) -> Option<Self> {
        Self::start_in(path, bounds, move |_| changed.notify_one())
    }

    /// 範囲を持たずに `start` と同じく見張り、知らせ（読み取りだけの物は除く）ごとに `on_event` を呼ぶ（テストは、どのパスの
    /// 知らせかを見る）。
    #[cfg(test)]
    pub(crate) fn start_with(
        path: &Path,
        on_event: impl Fn(&notify::Event) + Send + Sync + 'static,
    ) -> Option<Self> {
        Self::start_in(path, &[], on_event)
    }

    /// `start` の中身（知らせごとに `on_event` を呼ぶ）。代わりの親フォルダを見ている間に、付けるまでに下のフォルダや場所が
    /// できていた（知らせが来ない）ときは、解き直して付け直す（回数で区切る。区切りを超えたら、次の知らせ・見直しで付け替える）。
    fn start_in(
        path: &Path,
        bounds: &[PathBuf],
        on_event: impl Fn(&notify::Event) + Send + Sync + 'static,
    ) -> Option<Self> {
        let on_event = Arc::new(on_event);
        let mut watch = None;
        for _ in 0..ATTACH_SETTLE {
            let (now, waiting) = places(path, bounds);
            let on_event = on_event.clone();
            let mut started = Self::start_places(path, now, move |event| on_event(event))?;
            started.bounds = bounds.to_vec();
            started.waiting = waiting;
            let settled = !started.moved();
            watch = Some(started);
            if settled {
                break;
            }
        }
        watch
    }

    /// `places` を見張る（`start_with` の中身。テストは区切りのファイルを同じ見張りに足す）。
    fn start_places(
        path: &Path,
        places: Vec<PathBuf>,
        on_event: impl Fn(&notify::Event) + Send + 'static,
    ) -> Option<Self> {
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // 読み取りだけの知らせ（開いた・閉じた）は数えない
                if let Ok(event) = event
                    && !event.kind.is_access()
                {
                    on_event(&event);
                }
            })
            .ok()?;
        let mut watched = false;
        for place in &places {
            watched |= watcher.watch(place, RecursiveMode::NonRecursive).is_ok();
        }
        watched.then_some(Self {
            watcher: Some(watcher),
            path: path.to_path_buf(),
            places,
            bounds: Vec::new(),
            waiting: false,
            stale: Arc::default(),
            asked: Arc::default(),
            rules: None,
        })
    }

    /// 変更の一覧の見張りで、作業フォルダの外の無視の決まりのファイル・設定のファイルが、最後に見たときから、できた・消えた・
    /// 書き換わったか（無いファイルは見張れず、あるファイルも知らせが届かないことがあるので見比べる。ずれの備えの見直しの
    /// ときに見て、変わっていれば付け直す。前に出たときは付け直すので見比べは要らない）。止まって待つことがある。
    pub(crate) fn outside_moved(&self) -> bool {
        self.rules
            .as_ref()
            .is_some_and(|rules| rules.lock().outside_moved())
    }

    /// 変更の一覧の見張りの、決まり・設定のファイルの見比べの口（変更の一覧の見張りでなければ `None`）。
    pub(crate) fn rules(&self) -> Option<Rules> {
        self.rules.clone()
    }

    /// 変更の一覧の見張りで、git に無視を聞いた回数（テスト用）。
    #[cfg(test)]
    pub(crate) fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 待ち受けのテストで、付けたことにする見張り（何も見張らない）。
    #[cfg(test)]
    pub(crate) fn fake(path: &Path) -> Self {
        Self {
            watcher: None,
            path: path.to_path_buf(),
            places: Vec::new(),
            bounds: Vec::new(),
            waiting: false,
            stale: Arc::default(),
            asked: Arc::default(),
            rules: None,
        }
    }

    /// 変更の一覧の見張りで、git の置き場が変わったので付け直すべきか。
    pub(crate) fn stale(&self) -> bool {
        self.stale.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 見張る場所を今の様子で解き直すと、付けたときと違うか（リンクが付け替えられた・代わりに見ていた親フォルダの下に場所や
    /// 下のフォルダができた・その親フォルダが消えた）。付けたときにあった場所が消えている間（消して書く保存の途中・ブランチの
    /// 切り替えの途中）は違うとみなさず、今の見張りを残す（作り直されたときに、残した見張りで気づく）。
    fn moved(&self) -> bool {
        (self.waiting || std::fs::canonicalize(&self.path).is_ok())
            && places(&self.path, &self.bounds).0 != self.places
    }

    /// tokio の糸を止めずに付ける（付け終わるまでは待つので、続けて届いた頼みより前に付く）。
    pub(crate) async fn start_blocking(
        path: PathBuf,
        bounds: Vec<PathBuf>,
        changed: Arc<Notify>,
    ) -> Option<Self> {
        tokio::task::spawn_blocking(move || Self::start(&path, &bounds, changed))
            .await
            .ok()
            .flatten()
    }

    /// 知らせが来たあとに、見張る場所を解き直し、変わっていれば付け直す（代わりに見ていた親フォルダの下に場所ができた・リンクが
    /// 付け替えられた）。変わっていない・付けたときにあった場所が消えている間は今の見張りを返す（`moved`）。解き直しと
    /// 付け直しは、止まってよい糸で行う。
    pub(crate) async fn refresh_blocking(
        watch: Option<Self>,
        path: PathBuf,
        bounds: Vec<PathBuf>,
        changed: Arc<Notify>,
    ) -> Option<Self> {
        tokio::task::spawn_blocking(move || match watch {
            Some(watch) if watch.path == path && watch.bounds == bounds && !watch.moved() => {
                Some(watch)
            }
            _ => Self::start(&path, &bounds, changed),
        })
        .await
        .ok()
        .flatten()
    }
}

/// 変更の一覧（ソース管理）のための見張り（スマホが変更の一覧を前に出して開いている間だけ。前の 5 秒ごとの読み直しの
/// 代わり）。作業フォルダの下の全部と、git の本当の置き場（`GitPlaces`。worktree・作業フォルダより上の `.git`・
/// サブモジュールの `.git/modules/…` でも）を見て、git の様子が変わりうる知らせ（`GitPlaces::changes_status`）のときだけ
/// `changed` を起こす。作業ツリーの物は名前で捨てない（git で追跡しているビルド結果も読み直す。続けて変わる間は待ち受けが
/// まとめる）。作業フォルダが無い・見張れなければ `None`（そのときは、ずれの備えの見直しで読み直し、付け直す）。止まって待つ。
pub(crate) fn start_tree(root: &Path, changed: Arc<Notify>) -> Option<FileWatch> {
    start_tree_with(root, move |_| changed.notify_one())
}

/// `start_tree` と同じ場所を見張り、git の様子が変わりうる知らせのパスごとに `on_change` を呼ぶ（テストはパスを見る）。
pub(crate) fn start_tree_with(
    root: &Path,
    on_change: impl Fn(&Path) + Send + 'static,
) -> Option<FileWatch> {
    start_tree_in(root, &GitEnv::default(), on_change)
}

/// git を動かすときと、利用者の設定の場所を求めるときに足す環境変数（ふだんは空。テストは `HOME`・`XDG_CONFIG_HOME`・
/// `GIT_CONFIG_GLOBAL` を一時フォルダに向け、本物のホームの設定に触れない）。
#[derive(Clone, Debug, Default)]
pub(crate) struct GitEnv(pub Vec<(String, String)>);

impl GitEnv {
    /// 環境変数の値（足した物があればそれ、無ければこの待ち受けの環境）。
    fn var(&self, key: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(key).ok())
            .filter(|value| !value.is_empty())
    }

    /// git の利用者の設定の置き場（`$XDG_CONFIG_HOME/git`。無ければ `~/.config/git`）。
    fn xdg_git(&self) -> Option<PathBuf> {
        self.var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                self.var("HOME")
                    .map(|home| PathBuf::from(home).join(".config"))
            })
            .map(|base| base.join("git"))
    }

    /// 利用者の git の設定のファイル（`GIT_CONFIG_GLOBAL` があればそれだけ。無ければ `~/.gitconfig` と `$XDG_CONFIG_HOME/git/config`）。
    fn global_configs(&self) -> Vec<PathBuf> {
        if let Some(global) = self.var("GIT_CONFIG_GLOBAL") {
            return vec![PathBuf::from(global)];
        }
        let mut files: Vec<PathBuf> = self
            .var("HOME")
            .map(|home| PathBuf::from(home).join(".gitconfig"))
            .into_iter()
            .collect();
        files.extend(self.xdg_git().map(|dir| dir.join("config")));
        files
    }
}

/// 決まり・設定のファイルを見比べる間（知らせ 1 つごとに stat しない。間の中に来た知らせは、待ち受けがまとめの終わりに
/// 見比べる。`Rules::recheck`）。
pub(crate) const RECHECK_GAP: std::time::Duration = std::time::Duration::from_millis(500);

/// `start_tree_with` を、git に足す環境変数 `env` で付ける。
pub(crate) fn start_tree_in(
    root: &Path,
    env: &GitEnv,
    on_change: impl Fn(&Path) + Send + 'static,
) -> Option<FileWatch> {
    start_tree_at(root, env, RECHECK_GAP, on_change)
}

/// 変更の一覧の見張りで、下まで見張る場所（作業フォルダの実体 `real` と、その外にある git の置き場）。
fn tree_places(real: &Path, git: Option<&GitPlaces>) -> Vec<PathBuf> {
    let mut places = vec![real.to_path_buf()];
    if let Some(git) = git {
        for place in [&git.dir, &git.common] {
            if !places.iter().any(|watched| place.starts_with(watched)) {
                places.push(place.clone());
            }
        }
    }
    places
}

/// `start_tree_in` を、見比べる間 `gap` で付ける（テストは長くして、見比べを止めた形で、ファイルそのものの見張りを確かめる）。
fn start_tree_at(
    root: &Path,
    env: &GitEnv,
    gap: std::time::Duration,
    on_change: impl Fn(&Path) + Send + 'static,
) -> Option<FileWatch> {
    let real = std::fs::canonicalize(root).ok()?;
    let git = GitPlaces::of(&real, env);
    let places = tree_places(&real, git.as_ref());
    let mut filter = TreeFilter::new(real, git, env.clone());
    filter.gap = gap;
    filter.mark_outside(&places);
    let outside: Vec<PathBuf> = filter
        .rules
        .iter()
        // ふつうのファイルだけを見張る（`/dev/null` のような物は、ほかのプロセスの書き込みの知らせが来るだけなので見ない）
        .filter(|rule| rule.outside && matches!(rule.stamp, FileStamp::File(..)))
        .map(|rule| rule.path.clone())
        .collect();
    let asked = filter.asked.clone();
    let stale = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rules = Rules {
        filter: Arc::new(std::sync::Mutex::new(filter)),
        stale: stale.clone(),
        wanted: Arc::new(Notify::new()),
        #[cfg(test)]
        took: Took::default(),
    };
    let events = TreeEvents(rules.clone());
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event {
            events.take(&event, &on_change);
        }
    })
    .ok()?;
    for place in &places {
        watcher.watch(place, RecursiveMode::Recursive).ok()?;
    }
    for file in &outside {
        // 見張れなくても（その間に消えた）、作業フォルダの見張りは続ける（見比べで気づく）
        let _ = watcher.watch(file, RecursiveMode::NonRecursive);
    }
    Some(FileWatch {
        watcher: Some(watcher),
        path: root.to_path_buf(),
        places,
        bounds: Vec::new(),
        waiting: false,
        stale,
        asked,
        rules: Some(rules),
    })
}

/// 変更の一覧の見張りの知らせを受ける所（OS の見張りの糸で呼ばれる。テストは印付きの知らせを直に渡す）。
struct TreeEvents(Rules);

impl TreeEvents {
    /// 知らせ 1 つを見分け、git の様子が変わりうるパスごとに `on_change` を呼ぶ。
    fn take(&self, event: &notify::Event, on_change: &impl Fn(&Path)) {
        let mut filter = self.0.lock();
        // FSEvents が知らせを取りこぼした印（下を見直せ）は、パスに関わらず読み直させる（作業フォルダより上のパスで届いても
        // 捨てない）
        if event.need_rescan() {
            on_change(&filter.root);
            return;
        }
        if event.kind.is_access() {
            return;
        }
        // 決まり・設定のファイルの知らせが遅れた・届かなかったときの備え: 前の見比べから `gap` たっていれば、見分ける前に
        // 見比べる。たっていなければ見比べず、待ち受けに、まとめの終わりに見比べるよう知らせる（知らせ 1 つごとに stat しない）
        let now = std::time::Instant::now();
        if filter.due(now) {
            if let Some((seen, file)) = filter.recheck(now) {
                if seen == Seen::Moved {
                    self.0
                        .stale
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                on_change(&file);
            }
        } else if !filter.pending {
            filter.pending = true;
            self.0.wanted.notify_one();
        }
        for path in &event.paths {
            let seen = filter.classify(path);
            #[cfg(test)]
            {
                let took = &self.0.took;
                took.log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((path.clone(), seen));
                took.wake.notify_one();
            }
            match seen {
                Seen::Skip => {}
                Seen::Change => on_change(path),
                // git の置き場が変わった（`.git` ができた・消えた）。見張る場所を求め直す（待ち受けが付け直す）
                Seen::Moved => {
                    self.0
                        .stale
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    on_change(path);
                }
            }
        }
    }
}

/// 変更の一覧の見張りの、知らせのパスの見分け。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// git の様子は変わらない（git の置き場の中身の物・git が無視する物）。
    Skip,
    /// git の様子が変わりうる。
    Change,
    /// git の置き場そのものが変わった（見張る場所を求め直す）。
    Moved,
}

/// 変更の一覧の見張りで、知らせのパスを見分ける。作業ツリーの物は、git が無視する物（`git check-ignore`。追跡している物は
/// 無視しない）だけを捨てる。聞いた答えはパスごとに覚え（フォルダはフォルダとして覚え、その下の物は聞き直さない）、無視の
/// 決まり（`.gitignore`・`info/exclude`・利用者の決まりのファイル）やインデックスが変わったら忘れる。git の設定のファイル
/// （利用者の物とリポジトリの物）が変わったら、決まりのファイルの場所が替わったかもしれないので、見張りを付け直させる。
struct TreeFilter {
    root: PathBuf,
    git: Option<GitPlaces>,
    env: GitEnv,
    /// 作業フォルダからの相対パス → 無視されるか（フォルダは、追跡している物が中に無いときだけ無視とする）。
    known: std::collections::HashMap<PathBuf, bool>,
    /// 利用者の無視の決まりのファイル（`core.excludesFile`。設定が無ければ git の決まった場所 `$XDG_CONFIG_HOME/git/ignore`、
    /// 無ければ `~/.config/git/ignore`）。
    excludes: Option<PathBuf>,
    /// git の設定のファイル（利用者の物と、リポジトリの `config`・`config.worktree`）。変わったら付け直させる。
    configs: Vec<PathBuf>,
    /// 決まりのファイルと設定のファイルの、最後に見た様子（`recheck`。そのファイルの知らせが遅れた・届かなかったときも、
    /// 作業フォルダの知らせのあとに見比べて気づく。外のファイルの見直し `outside_moved` も、この様子と見比べる）。
    rules: Vec<RuleFile>,
    /// 見比べる間（`RECHECK_GAP`）と、前に見比べた時刻と、間の中に来た知らせで見比べなかった印（待ち受けが、まとめの終わりに
    /// 見比べる）。
    gap: std::time::Duration,
    checked: std::time::Instant,
    pending: bool,
    /// git に聞けなかった（`git check-ignore` が失敗した）。覚えを捨てるまでは聞かずに「読み直す」と決める。
    broken: bool,
    /// git に無視を聞いた回数（テストで、聞きすぎていないかを見る）。
    asked: Arc<std::sync::atomic::AtomicUsize>,
}

/// 覚えておく答えの数の上限（超えたら忘れて聞き直す。ビルドで多くのファイルができても、覚えが増え続けないように）。
const MAX_KNOWN: usize = 10_000;

impl TreeFilter {
    fn new(root: PathBuf, git: Option<GitPlaces>, env: GitEnv) -> Self {
        let excludes = git.as_ref().and_then(|_| {
            let set =
                crate::git::read_env(&root, &["config", "--path", "core.excludesFile"], &env.0)
                    .ok()
                    .map(|path| path.trim().to_owned())
                    .filter(|path| !path.is_empty());
            set.map(PathBuf::from)
                .or_else(|| env.xdg_git().map(|dir| dir.join("ignore")))
        });
        let mut configs = env.global_configs();
        if let Some(git) = &git {
            configs.push(git.common.join("config"));
            configs.push(git.dir.join("config.worktree"));
        }
        // 知らせのパスは実体で来るので、見分けは実体で比べる（無いファイルは、置いてあるフォルダの実体の下の同じ名前）。
        // 見比べは書かれたままのパスも持ち、リンクの先が替わったことに気づく（`RuleFile`）
        let rules: Vec<RuleFile> = excludes
            .iter()
            .map(|file| RuleFile::new(file, false))
            .chain(configs.iter().map(|file| RuleFile::new(file, true)))
            .collect();
        let excludes = excludes.map(|path| real_of(&path));
        let configs: Vec<PathBuf> = configs.iter().map(|path| real_of(path)).collect();
        Self {
            root,
            git,
            env,
            known: std::collections::HashMap::new(),
            excludes,
            configs,
            rules,
            gap: RECHECK_GAP,
            checked: std::time::Instant::now(),
            pending: false,
            broken: false,
            asked: Arc::default(),
        }
    }

    /// 決まり・設定のファイルのうち、下まで見張る場所 `places` の外にある物に印を付ける。外の物は、あればファイルそのものだけを
    /// 見る（置き場のフォルダはホームのような大きなフォルダのことがあり、FSEvents がその下の全部の知らせを届けるため、
    /// 見張らない）。無いファイル（~/.gitconfig など）ができたことは、作業フォルダの知らせのあとの見比べ・前に出たとき・ずれの
    /// 備えの見直し（数分に 1 回）のときに気づき、付け直して見張る（ホームを見張らないので、作業フォルダが静かならすぐには
    /// 気づかない）。あるファイルの書き換えは、その知らせに加えて、作業フォルダの知らせのあとにも見比べる（`recheck`）。
    fn mark_outside(&mut self, places: &[PathBuf]) {
        for rule in &mut self.rules {
            rule.outside = !places.iter().any(|watched| rule.path.starts_with(watched));
        }
    }

    /// 覚えを捨てる（聞けなかった印も戻し、次は聞き直す）。
    fn forget(&mut self) {
        self.known.clear();
        self.broken = false;
    }

    /// 前に見比べてから `gap` たったか。
    fn due(&self, now: std::time::Instant) -> bool {
        now.saturating_duration_since(self.checked) >= self.gap
    }

    /// 決まりのファイル・設定のファイルの様子を、最後に見たときと見比べる（そのファイルの知らせは、重いときに遅れて
    /// 届くことがあり、作業フォルダの知らせが先に来ると、古い決まりで見分けてしまうため）。付け直すほどの変化なら `Moved`、
    /// 決まりの書き換えだけなら `Change`（決め方は `RuleFile::refresh`。どちらも覚えを捨てる）。変わった物のパスも返す。
    fn recheck(&mut self, now: std::time::Instant) -> Option<(Seen, PathBuf)> {
        self.checked = now;
        self.pending = false;
        let mut changed: Option<(Seen, PathBuf)> = None;
        for rule in &mut self.rules {
            let Some(seen) = rule.refresh() else {
                continue;
            };
            if changed.as_ref().is_none_or(|(was, _)| *was != Seen::Moved) {
                changed = Some((seen, rule.path.clone()));
            }
        }
        if changed.is_some() {
            self.forget();
        }
        changed
    }

    /// 作業フォルダの外の決まり・設定のファイルが、最後に見たときから、できた・消えた・書き換わったか（見比べの様子は
    /// 更新しない。待ち受けが付け直す）。
    fn outside_moved(&self) -> bool {
        // 外のファイルの様子が替わった、または、どのファイルでもリンクの先が替わった
        self.rules.iter().any(|rule| {
            let (path, stamp) = rule.now();
            path != rule.path || (rule.outside && stamp != rule.stamp)
        })
    }

    fn classify(&mut self, path: &Path) -> Seen {
        // 利用者の無視の決まりのファイルが変わった: 覚えを捨てて読み直す（見比べの様子も今にそろえる）。外のファイルが、
        // 無い・ふつうでない物・ふつうのファイルの間で替わった、またはリンクの先が替わったなら、見張るファイルそのものが
        // 替わるので付け直させる（`recheck` と同じ決め）
        if self.excludes.as_deref() == Some(path) {
            let seen = self
                .rules
                .iter_mut()
                .find(|rule| rule.path == path)
                .and_then(RuleFile::refresh)
                .unwrap_or(Seen::Change);
            self.forget();
            return seen;
        }
        // git の設定が変わった: 決まりのファイルの場所が替わったかもしれないので、付け直させる
        if self.configs.iter().any(|config| config == path) {
            return Seen::Moved;
        }
        let Some(git) = &self.git else {
            // git の作業ツリーでない間は、`.git` ができたことだけを見る（ほかの変化では、変更の一覧は変わらない）
            return if path.starts_with(self.root.join(".git")) {
                Seen::Moved
            } else {
                Seen::Skip
            };
        };
        // git の置き場そのものが消えた・できた（`.git` を消した・作り直した）: 求め直す
        if path == git.dir || path == git.common {
            return Seen::Moved;
        }
        if path.starts_with(&git.dir) || path.starts_with(&git.common) {
            if !git.changes_status(path) {
                return Seen::Skip;
            }
            // インデックス（追跡しているか）・無視の決まりが変わったら、覚えを捨てる
            if path
                .file_name()
                .is_some_and(|name| name == "index" || name == "exclude")
            {
                self.forget();
            }
            return Seen::Change;
        }
        // worktree の `.git`（ファイル）が変わった・消えた: git の置き場を求め直す
        if path == self.root.join(".git") {
            return Seen::Moved;
        }
        // 作業フォルダの外（設定のフォルダの、ほかのファイル）は見ない
        if !path.starts_with(&self.root) {
            return Seen::Skip;
        }
        if path.file_name().is_some_and(|name| name == ".gitignore") {
            self.forget();
            return Seen::Change;
        }
        if self.ignored(path) {
            Seen::Skip
        } else {
            Seen::Change
        }
    }

    /// 作業ツリーのこのパス（実体）が、git に無視されるか。上のフォルダが無視されていれば、そのフォルダの答えを使う。
    fn ignored(&mut self, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return false;
        };
        if rel.as_os_str().is_empty() {
            return false;
        }
        // 上のフォルダから順に（浅い方から）。知っている物はその答え、知らない物はまとめて聞く
        let mut chain: Vec<PathBuf> = rel
            .ancestors()
            .filter(|part| !part.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .collect();
        chain.reverse();
        for part in &chain {
            if self.known.get(part) == Some(&true) {
                return true;
            }
        }
        let unknown: Vec<&PathBuf> = chain
            .iter()
            .filter(|part| !self.known.contains_key(*part))
            .collect();
        // 聞けなかったあとは、覚えを捨てるまで聞かずに読み直す方に倒す（失敗のたびに git を流し直さない）
        if unknown.is_empty() || self.broken {
            return false;
        }
        // フォルダは終わりに `/` を付けて聞く（フォルダだけに当たる決まりのため）。いま無い物（消えたフォルダとその下）は、
        // フォルダだったかもしれないので、`/` 付きと無しの両方で聞く（消えたフォルダが無視されていれば、その下は聞き直さない）
        let forms: Vec<Vec<String>> = unknown
            .iter()
            .map(|part| {
                let text = part.to_string_lossy().into_owned();
                let full = self.root.join(part);
                if full.is_dir() {
                    vec![format!("{text}/")]
                } else if full.exists() {
                    vec![text]
                } else {
                    vec![format!("{text}/"), text]
                }
            })
            .collect();
        let asked: Vec<String> = forms.iter().flatten().cloned().collect();
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let Some(ignored) = crate::git::ignored(&self.root, &asked, &self.env.0) else {
            self.broken = true;
            return false;
        };
        let ignored_parts: Vec<&PathBuf> = unknown
            .iter()
            .zip(&forms)
            .filter(|(_, texts)| texts.iter().any(|text| ignored.contains(text)))
            .map(|(part, _)| *part)
            .collect();
        // 無視の決まりに当たる物でも、追跡している物がある（その物・その下）なら無視しない（追跡している物の変更・消しを出す）
        let parts: Vec<&str> = ignored_parts
            .iter()
            .filter_map(|part| part.to_str())
            .collect();
        let tracked: Vec<PathBuf> = if parts.is_empty() {
            Vec::new()
        } else {
            let mut args = vec!["ls-files", "-z", "--"];
            args.extend(&parts);
            crate::git::read_env(&self.root, &args, &self.env.0)
                .map(|out| {
                    out.split('\0')
                        .filter(|line| !line.is_empty())
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        if self.known.len() > MAX_KNOWN {
            self.known.clear();
        }
        for part in &unknown {
            let is_ignored =
                ignored_parts.contains(part) && !tracked.iter().any(|file| file.starts_with(part));
            self.known.insert((*part).clone(), is_ignored);
        }
        chain.iter().any(|part| self.known.get(part) == Some(&true))
    }
}

/// git の本当の置き場（どちらも実体のパス）。`dir` はこの作業ツリーの物（`HEAD`・`index`・合わせる途中の物。worktree なら
/// `<元>/.git/worktrees/<名前>`、サブモジュールなら `<上>/.git/modules/<名前>`）、`common` は共有の物（`refs`・
/// `packed-refs`・`reftable`・`info/exclude`）。読むだけの git（`git rev-parse`）で求める。
#[derive(Clone, Debug, PartialEq, Eq)]
struct GitPlaces {
    dir: PathBuf,
    common: PathBuf,
}

impl GitPlaces {
    /// 作業フォルダ `root` の git の置き場（git の作業ツリーでなければ `None`）。
    fn of(root: &Path, env: &GitEnv) -> Option<Self> {
        let out = crate::git::read_env(
            root,
            &["rev-parse", "--absolute-git-dir", "--git-common-dir"],
            &env.0,
        )
        .ok()?;
        let mut lines = out.lines();
        let dir = std::fs::canonicalize(lines.next()?.trim()).ok()?;
        // 共有の置き場は、作業フォルダからの相対パスで返ることがある
        let common = std::fs::canonicalize(root.join(lines.next()?.trim())).ok()?;
        Some(Self { dir, common })
    }

    /// このパスの変化で、git の様子（変更の一覧）が変わりうるか。git の置き場の中は、ブランチ・ステージ・参照・合わせる途中の
    /// 物だけを見る（中身の置き場 `objects`・`logs`・鍵のファイルは、git が動くたびに変わるので見ない。読み直すときの git は
    /// インデックスを書かない（`GIT_OPTIONAL_LOCKS=0`）ので、読み直しが知らせを呼ぶことはない）。作業ツリーの物（git の
    /// 置き場の外）は全部見る
    fn changes_status(&self, path: &Path) -> bool {
        let first = |base: &Path| {
            path.strip_prefix(base).ok().map(|rel| {
                rel.iter()
                    .map(|name| name.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
        };
        if let Some(names) = first(&self.dir) {
            return match names.first().map(String::as_str) {
                Some(name) if GIT_STATE_FILES.contains(&name) => true,
                // 共有の置き場がこの作業ツリーの置き場と同じ（ふつうの `.git`）なら、共有の物もここで見る
                Some(name) if self.dir == self.common => common_changes(name, &names),
                _ => false,
            };
        }
        if let Some(names) = first(&self.common) {
            return names
                .first()
                .is_some_and(|name| common_changes(name, &names));
        }
        true
    }
}

/// 共有の置き場の中のこの物（はじめの名前 `name`、全部の名前 `names`）の変化で、git の様子が変わりうるか。
fn common_changes(name: &str, names: &[String]) -> bool {
    match name {
        "refs" | "packed-refs" | "reftable" => true,
        // 無視するファイルの決め（.gitignore と同じく、変更の一覧が変わる）
        "info" => names.get(1).is_some_and(|next| next == "exclude"),
        _ => false,
    }
}

/// この作業ツリーの git の置き場の直下で、git の様子が変わったことを表す物（ブランチ・ステージ・取ってきた・合わせる途中・
/// 取り込む途中・戻す途中・付け直す途中）。
const GIT_STATE_FILES: [&str; 9] = [
    "HEAD",
    "index",
    "FETCH_HEAD",
    "ORIG_HEAD",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
];

/// 決まり・設定のファイルの様子。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileStamp {
    /// 無い（時刻を読めないときも）。
    Missing,
    /// ふつうのファイルでない物（`/dev/null` など。git の設定を切るために `GIT_CONFIG_GLOBAL=/dev/null` と書くことがある）。
    /// 中身を時刻と大きさで見分けられない（`/dev/null` の時刻は、ほかのプロセスが書くたびに進む）ので、あるとだけ見て、
    /// 変わったとはみなさない。ファイルそのものも見張らない。
    Special,
    /// ふつうのファイル（変わった時刻と大きさ）。
    File(std::time::SystemTime, u64),
}

/// 変更の一覧の見張りで見比べる、決まり・設定のファイル。
struct RuleFile {
    /// 設定などに書かれたままのパス（`~/.gitconfig` など。リンクのことがある）。リンクの先が替わったことに気づくため、
    /// 見比べのたびに解き直す。
    given: PathBuf,
    /// 付けたときに解いた実体（知らせのパスは実体で来る）。
    path: PathBuf,
    /// 最後に見た様子。
    stamp: FileStamp,
    /// 設定のファイル（変わったら付け直す）か、無視の決まりのファイル（変わったら覚えを捨てる）か。
    config: bool,
    /// 作業フォルダと git の置き場の外（ファイルそのものだけを見張る。無ければ見張れない）か。
    outside: bool,
}

impl RuleFile {
    fn new(given: &Path, config: bool) -> Self {
        let path = real_of(given);
        Self {
            given: given.to_path_buf(),
            stamp: file_stamp(&path),
            path,
            config,
            outside: false,
        }
    }

    /// 今の実体（書かれたままのパスを解き直した物）と、その様子。
    fn now(&self) -> (PathBuf, FileStamp) {
        let path = real_of(&self.given);
        let stamp = file_stamp(&path);
        (path, stamp)
    }

    /// 今の様子を見直し、最後に見たときから変わっていれば、その見分けを返す（様子は今にそろえる。変わっていなければ
    /// `None`）。設定のファイルが変わった、リンクの先が替わった（見分けは付けたときの実体のパスで比べるので、外かどうかに
    /// 関わらず）、外のファイルが無い・ふつうでない物・ふつうのファイルの間で替わった（見張るファイルそのものが替わる）
    /// なら付け直す（`Moved`）。決まりのファイルの書き換えだけなら `Change`。実体は付け直すまで付けたときの物のまま
    /// （付け直すまで、見直しのたびに付け直しを求める）。
    fn refresh(&mut self) -> Option<Seen> {
        let (path, stamp) = self.now();
        if path == self.path && stamp == self.stamp {
            return None;
        }
        let relinked = path != self.path;
        let kind = std::mem::discriminant(&stamp) != std::mem::discriminant(&self.stamp);
        self.stamp = stamp;
        Some(if self.config || relinked || (self.outside && kind) {
            Seen::Moved
        } else {
            Seen::Change
        })
    }
}

fn file_stamp(path: &Path) -> FileStamp {
    let Ok(meta) = std::fs::metadata(path) else {
        return FileStamp::Missing;
    };
    if !meta.is_file() {
        return FileStamp::Special;
    }
    meta.modified()
        .map_or(FileStamp::Missing, |time| FileStamp::File(time, meta.len()))
}

/// パスの実体（無ければ、置いてあるフォルダの実体の下の同じ名前。フォルダも無ければそのまま）。
fn real_of(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    })
}

/// 代わりの親フォルダを見ている間に、付けるまでにできていた物を解き直して付け直す回数の区切り（`FileWatch::start_in`）。
const ATTACH_SETTLE: usize = 4;

/// 見張る場所と、場所が無いので代わりに親フォルダを見るか。
///
/// あれば実体（リンクなら行き先）だけ。親フォルダは見ない（ホームのような大きなフォルダだと、FSEvents がその下の全部の
/// 知らせを届けるため）。FSEvents はパスで見張るので、その場所そのものを見張れば、名前の付け替えで保存する・消して作り
/// 直す・親ごと消えて作り直される、にも気づく。リンクは行き先だけを見る（見張りはリンクを解いて付くので、リンクそのものは
/// 見張れない）。リンクの付け替えは、知らせが来たとき・前に出たとき・ずれの備えの見直しのときに解き直して気づく
/// （`refresh_blocking`。tanacode と同じく、すぐには気づかない）。
///
/// 無ければ（ブランチの切り替え中に開いた・ツールの行から消えたファイルを開いて、あとで作られる）、いちばん近くにある親
/// フォルダの実体を直下だけ見る（できたら、知らせで解き直して実体の見張りに付け替える）。ただし、その親フォルダが `bounds`
/// （作業フォルダと追加したフォルダ）の中に無ければ（ホームのような大きなフォルダのことがある）見ず、空を返す（付け直しと
/// ずれの備えの見直しで気づく）。
fn places(path: &Path, bounds: &[PathBuf]) -> (Vec<PathBuf>, bool) {
    if let Ok(real) = std::fs::canonicalize(path) {
        return (vec![real], false);
    }
    let nearest = path
        .ancestors()
        .skip(1)
        .filter(|parent| !parent.as_os_str().is_empty())
        .find_map(|parent| std::fs::canonicalize(parent).ok());
    let inside = |parent: &PathBuf| {
        bounds
            .iter()
            .any(|bound| std::fs::canonicalize(bound).is_ok_and(|bound| parent.starts_with(bound)))
    };
    (nearest.filter(inside).into_iter().collect(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use notify::EventKind;
    use std::sync::Mutex;

    /// 見張りのテストで、知らせを待つ上限（待ち始めてから、これだけ来なければ来ないとして落とす。重いときの遅れより十分長く）。
    const EVENT_WAIT: Duration = Duration::from_secs(10);

    /// テストの見張り: 知らせのパスと種類を集める（待ち受けは中身を見ないが、テストはその手順で変えたパスの知らせかを見る）。
    struct Probe {
        _watch: FileWatch,
        seen: Arc<Mutex<Vec<Got>>>,
        wake: Arc<Notify>,
        /// 区切りのファイル（同じ見張りで見る。FSEvents は別のファイルの知らせを起きた順に届けるとは限らないので、区切りの
        /// あとに前の物の知らせが届くこともある）と、次に使う番号。
        fences: Vec<PathBuf>,
        next: std::sync::atomic::AtomicUsize,
        _fence_dir: tempfile::TempDir,
    }

    /// テストの見張りに届いた知らせ 1 つ（パスごと）。落ちたときの書き出しで元を見分けられるよう、取りこぼしの印と付記
    /// （`rescan: kernel dropped`・`root changed` など）も持つ。
    struct Got {
        /// 知らせのパス（パスの無い知らせ、たとえば取りこぼしの印だけの物は空）。
        path: PathBuf,
        kind: EventKind,
        flag: Option<notify::event::Flag>,
        info: Option<String>,
    }

    impl Got {
        /// 知らせ 1 つを、パスごとに分ける（パスが無くても 1 つ残す）。
        fn of(event: &notify::Event) -> Vec<Self> {
            let got = |path: &Path| Self {
                path: path.to_path_buf(),
                kind: event.kind,
                flag: event.flag(),
                info: event.info().map(str::to_owned),
            };
            if event.paths.is_empty() {
                vec![got(Path::new(""))]
            } else {
                event.paths.iter().map(|path| got(path)).collect()
            }
        }

        /// 書き出しの 1 行（パス・種類と、あれば取りこぼしの印・付記）。
        fn note(&self) -> String {
            let mut note = format!("{} {:?}", self.path.display(), self.kind);
            if let Some(flag) = self.flag {
                note.push_str(&format!(" 印={flag:?}"));
            }
            if let Some(info) = &self.info {
                note.push_str(&format!(" 付記={info}"));
            }
            note
        }
    }

    /// 区切りのファイルの数（1 つの試しで使う区切りより多く）。
    const FENCES: usize = 32;

    impl Probe {
        async fn start(path: &Path) -> Self {
            let (seen, wake) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Notify::new()));
            let (to_seen, to_wake) = (seen.clone(), wake.clone());
            let path = path.to_path_buf();
            // 区切りのファイルは、見張る場所と別の一時フォルダに置き、同じ見張りに足す（製品の見張りは親フォルダを見ない）
            let fence_dir = tempfile::tempdir().unwrap();
            let fence_root = std::fs::canonicalize(fence_dir.path()).unwrap();
            let fences: Vec<PathBuf> = (0..FENCES)
                .map(|index| fence_root.join(format!("fence-{index}")))
                .collect();
            for fence in &fences {
                std::fs::write(fence, "").unwrap();
            }
            // 並んで動くテストが一度に多くの見張りを作ると、OS が見張りを断ることがある。製品は断られたらずれの備えの
            // 見直しで付け直すので、テストも断られたら付け直す（回数で区切る。時間では待たない）
            let mut watch = None;
            for _ in 0..50 {
                let (to_seen, to_wake, path) = (to_seen.clone(), to_wake.clone(), path.clone());
                let (mut watched, _) = places(&path, &[]);
                watched.extend(fences.iter().cloned());
                watch = tokio::task::spawn_blocking(move || {
                    FileWatch::start_places(&path, watched, move |event| {
                        let mut seen = to_seen.lock().unwrap();
                        seen.extend(Got::of(event));
                        to_wake.notify_one();
                    })
                })
                .await
                .unwrap();
                if watch.is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            let watch = watch.expect("見張りを付けられない");
            Self {
                _watch: watch,
                seen,
                wake,
                fences,
                next: std::sync::atomic::AtomicUsize::new(0),
                _fence_dir: fence_dir,
            }
        }

        /// 集めた知らせを捨てる（次の手順の変更の前に、`fence` で前の手順の知らせを出し切ってから呼ぶ）。
        fn forget(&self) {
            self.seen.lock().unwrap().clear();
        }

        /// 区切り: ほかの手順には出ない名前の区切りのファイル（同じ見張りで見ている）を書き、その名前の知らせが来るまで
        /// 待つ。前の手順の遅れた知らせの多くを出し切るが、FSEvents は別のファイルの知らせを起きた順に届けるとは限らない
        /// ので、区切りのあとに前の物の知らせが届くこともある（出し切ったとは言い切れない）。`_dir` は前の形の名残（区切りは
        /// 見張る場所の外に置く）。
        async fn fence(&self, _dir: &Path) {
            let index = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let fence = &self.fences[index];
            let name = fence.file_name().unwrap().to_string_lossy().into_owned();
            std::fs::write(fence, "x").unwrap();
            if let Err(why) = self.until(&name, |_| true, || true).await {
                panic!("区切り {why}");
            }
        }

        /// 1 つの手順: 区切りで前の手順の知らせの多くを出し切って捨ててから、`change` で変え、名前が `name` の `kind` の
        /// 知らせが来て、様子が `done` になるまで待つ（来なければ、`until` と同じく、落ちた理由の文）。区切りの知らせまでに
        /// 来たかでは見ない（FSEvents は別のファイルの知らせを起きた順に届けるとは限らず、変えた物の知らせが区切りのあとに
        /// 届くことがあるため）。
        async fn step(
            &self,
            dir: &Path,
            change: impl FnOnce(),
            name: &str,
            kind: impl Fn(&EventKind) -> bool,
            done: impl Fn() -> bool,
        ) -> Result<(), String> {
            self.fence(dir).await;
            self.forget();
            change();
            self.until(name, kind, done).await
        }

        /// 名前が `name` のパスについて、種類が `kind` に合う知らせが来て、`done` が真になるまで待つ（待ち始めてから
        /// `EVENT_WAIT` たっても来なければ、落ちた理由の文。ほかの知らせが来続けても延ばさない）。前の手順の遅れた知らせの
        /// 印で起きても、この手順で変えたパスの知らせが無ければ待ち続ける。落ちた理由の文には、元を見分けられるよう、知らせが
        /// 来なかったのか、来たが様子がそろわなかったのかと、届いた知らせ（パス・種類・取りこぼしの印・付記）を入れる。
        async fn until(
            &self,
            name: &str,
            kind: impl Fn(&EventKind) -> bool,
            done: impl Fn() -> bool,
        ) -> Result<(), String> {
            let deadline = tokio::time::Instant::now() + EVENT_WAIT;
            loop {
                let arrived = self.seen.lock().unwrap().iter().any(|got| {
                    got.path.file_name().is_some_and(|got| got == name) && kind(&got.kind)
                });
                if arrived && done() {
                    return Ok(());
                }
                if tokio::time::timeout_at(deadline, self.wake.notified())
                    .await
                    .is_err()
                {
                    let why = if arrived {
                        "知らせは来たが、様子がそろわない（done が偽）"
                    } else {
                        "知らせが来なかった（上限で切れた）"
                    };
                    let notes: Vec<String> =
                        self.seen.lock().unwrap().iter().map(Got::note).collect();
                    return Err(format!("{name}: {why}。届いた知らせ: {notes:?}"));
                }
            }
        }
    }

    /// 書いた・作った・名前を付け替えた知らせ（消した知らせではない）。
    fn written(kind: &EventKind) -> bool {
        matches!(kind, EventKind::Create(_) | EventKind::Modify(_))
    }

    /// 消した知らせ（名前の付け替えの知らせは入れない。入れると、前の手順の名前の付け替えの遅れた知らせだけで、消した
    /// 知らせが来なくても通ってしまう）。
    fn removed(kind: &EventKind) -> bool {
        matches!(kind, EventKind::Remove(_))
    }

    fn text(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "macOS の見張り（FSEvents）はパスを見るが、Linux の見張り（inotify）はファイルの実体を見るので、消えて作り直された物には気づかない"
    )]
    #[tokio::test]
    async fn ファイルの書き換え_名前の付け替えでの保存_消して作り直す_フォルダごと消える_に気づく()
    {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("src");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, "1").unwrap();
        let probe = Probe::start(&file).await;
        let is = |want: &'static str| {
            let file = file.clone();
            move || text(&file).as_deref() == Some(want)
        };
        // そのまま書き換える
        let write = |text: &'static str| {
            let file = file.clone();
            move || std::fs::write(&file, text).unwrap()
        };
        ok(
            "書き換え",
            probe
                .step(&folder, write("2"), "a.txt", written, is("2"))
                .await,
        );
        // 別の名前に書いてから付け替える（エディタの保存）
        let temp = folder.join(".a.txt.tmp");
        std::fs::write(&temp, "3").unwrap();
        let rename = || std::fs::rename(&temp, &file).unwrap();
        ok(
            "名前の付け替えでの保存",
            probe.step(&folder, rename, "a.txt", written, is("3")).await,
        );
        // 消して作り直す
        let remove = || std::fs::remove_file(&file).unwrap();
        ok(
            "消す",
            probe
                .step(&folder, remove, "a.txt", removed, || !file.exists())
                .await,
        );
        ok(
            "作り直す",
            probe
                .step(&folder, write("4"), "a.txt", written, is("4"))
                .await,
        );
        // 親フォルダごと消えて作り直される（ブランチの切り替え）。親は見張っていないが、見張っているファイルが消えた知らせが
        // 来る（区切りは見張る場所の外にあるので、消えたあとも書ける）
        let remove_folder = || std::fs::remove_dir_all(&folder).unwrap();
        ok(
            "フォルダごと消す",
            probe
                .step(&folder, remove_folder, "a.txt", removed, || {
                    !folder.exists()
                })
                .await,
        );
        // 作り直したフォルダの中の a.txt を書いた知らせが来る
        probe.forget();
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, "5").unwrap();
        ok(
            "フォルダを作り直す",
            probe.until("a.txt", written, is("5")).await,
        );
        ok(
            "作り直したあとの書き換え",
            probe
                .step(&folder, write("6"), "a.txt", written, is("6"))
                .await,
        );
        drop(probe);
        // フォルダを見張っている間に、フォルダの中が変わる・フォルダごと消える
        let probe = Probe::start(&folder).await;
        let other = folder.join("b.txt");
        let create = || std::fs::write(&other, "b").unwrap();
        ok(
            "見張るフォルダの中に作る",
            probe
                .step(&folder, create, "b.txt", written, || other.exists())
                .await,
        );
        probe.fence(&folder).await;
        probe.forget();
        std::fs::remove_dir_all(&folder).unwrap();
        ok(
            "見張るフォルダごと消す",
            probe.until("src", removed, || !folder.exists()).await,
        );
    }

    /// 上のテストのうち、実体を見る見張り（Linux）でも成り立つ分。
    #[tokio::test]
    async fn ファイルの書き換え_名前の付け替えでの保存_見張るフォルダの中の変化に気づく() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("src");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, "1").unwrap();
        let probe = Probe::start(&file).await;
        let is = |want: &'static str| {
            let file = file.clone();
            move || text(&file).as_deref() == Some(want)
        };
        let write = || std::fs::write(&file, "2").unwrap();
        ok(
            "書き換え",
            probe.step(&folder, write, "a.txt", written, is("2")).await,
        );
        let temp = folder.join(".a.txt.tmp");
        std::fs::write(&temp, "3").unwrap();
        let rename = || std::fs::rename(&temp, &file).unwrap();
        ok(
            "名前の付け替えでの保存",
            probe.step(&folder, rename, "a.txt", written, is("3")).await,
        );
        drop(probe);
        let probe = Probe::start(&folder).await;
        let other = folder.join("b.txt");
        let create = || std::fs::write(&other, "b").unwrap();
        ok(
            "見張るフォルダの中に作る",
            probe
                .step(&folder, create, "b.txt", written, || other.exists())
                .await,
        );
        probe.fence(&folder).await;
        probe.forget();
        std::fs::remove_dir_all(&folder).unwrap();
        ok(
            "見張るフォルダごと消す",
            probe.until("src", removed, || !folder.exists()).await,
        );
    }

    /// 見張りのテストの手順が通ったか（通らなければ、手順の名前と、落ちた理由の文で落とす）。
    fn ok(what: &str, outcome: Result<(), String>) {
        if let Err(why) = outcome {
            panic!("手順「{what}」で落ちた。{why}");
        }
    }

    #[tokio::test]
    async fn リンクのファイルは行き先の実体の書き換えに気づく() {
        let dir = tempfile::tempdir().unwrap();
        let (real_dir, link_dir) = (dir.path().join("real"), dir.path().join("links"));
        std::fs::create_dir(&real_dir).unwrap();
        std::fs::create_dir(&link_dir).unwrap();
        let target = real_dir.join("a.txt");
        std::fs::write(&target, "1").unwrap();
        let link = link_dir.join("a.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let probe = Probe::start(&link).await;
        let is = |want: &'static str| {
            let link = link.clone();
            move || text(&link).as_deref() == Some(want)
        };
        // 行き先を、そのまま書き換える・名前の付け替えで保存する（どちらもリンクの置き場には知らせが来ない。区切りは
        // 行き先のフォルダに書く）
        let write = || std::fs::write(&target, "2").unwrap();
        ok(
            "行き先の書き換え",
            probe
                .step(&real_dir, write, "a.txt", written, is("2"))
                .await,
        );
        let temp = real_dir.join(".a.txt.tmp");
        std::fs::write(&temp, "3").unwrap();
        let rename = || std::fs::rename(&temp, &target).unwrap();
        ok(
            "行き先の名前の付け替えでの保存",
            probe
                .step(&real_dir, rename, "a.txt", written, is("3"))
                .await,
        );
        // リンクそのもの（置き場）は見張らない（ホームのような置き場を見張らないため。付け替えは解き直しで気づく。
        // `リンクが付け替えられたら_見張る場所を解き直して新しい行き先を見る`）
        assert!(
            probe
                ._watch
                .places
                .iter()
                .all(|place| !place.starts_with(&link_dir))
        );
    }

    #[tokio::test]
    async fn リンクが付け替えられたら_見張る場所を解き直して新しい行き先を見る() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for name in ["one", "two", "links"] {
            std::fs::create_dir(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("a.txt"), name).unwrap();
        }
        let link = root.join("links/b.txt");
        std::os::unix::fs::symlink(root.join("one/a.txt"), &link).unwrap();
        let changed = Arc::new(Notify::new());
        let bounds = vec![root.clone()];
        let watch = FileWatch::start_blocking(link.clone(), bounds.clone(), changed.clone()).await;
        assert_eq!(watch.as_ref().unwrap().places, [root.join("one/a.txt")]);
        // 付け替えていなければ、同じ見張りのまま
        let watch =
            FileWatch::refresh_blocking(watch, link.clone(), bounds.clone(), changed.clone()).await;
        assert!(!watch.as_ref().unwrap().moved());
        assert_eq!(watch.as_ref().unwrap().places, [root.join("one/a.txt")]);
        // 付け替えたら、新しい行き先を見る（古い行き先は見ない）
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(root.join("two/a.txt"), &link).unwrap();
        assert!(watch.as_ref().unwrap().moved());
        let watch =
            FileWatch::refresh_blocking(watch, link.clone(), bounds.clone(), changed.clone()).await;
        assert_eq!(watch.as_ref().unwrap().places, [root.join("two/a.txt")]);
        assert!(!watch.as_ref().unwrap().moved());
        // 行き先が消えている間（消して書く保存の途中）は解き直せないので、付け直さずに今の見張りを残す
        std::fs::remove_file(root.join("two/a.txt")).unwrap();
        assert!(!watch.as_ref().unwrap().moved());
        let watch =
            FileWatch::refresh_blocking(watch, link.clone(), bounds.clone(), changed.clone()).await;
        assert_eq!(watch.as_ref().unwrap().places, [root.join("two/a.txt")]);
        // 付け直した見張りが行き先の書き換えに気づくことは、`リンクのファイルは行き先の実体の書き換えに気づく` と同じ
        // 付け方（`start`）なので、そちらで確かめている
    }

    #[test]
    fn 変更の一覧の見張りは_git_の置き場の中は様子の物だけを見て_作業ツリーは全部見る() {
        let plain = GitPlaces {
            dir: PathBuf::from("/r/.git"),
            common: PathBuf::from("/r/.git"),
        };
        let changes = |git: &GitPlaces, path: &str| git.changes_status(Path::new(path));
        // 作業ツリーの物は全部（git で追跡しているビルド結果も）
        for path in [
            "/r/src/a.rs",
            "/r/dist/app.js",
            "/r/out/x",
            "/r/node_modules/a/b.js",
        ] {
            assert!(changes(&plain, path), "{path}");
        }
        // ブランチ・ステージ・参照・合わせる途中・無視するファイルの決め
        for path in [
            "/r/.git/HEAD",
            "/r/.git/index",
            "/r/.git/refs/heads/main",
            "/r/.git/packed-refs",
            "/r/.git/reftable/tables.list",
            "/r/.git/FETCH_HEAD",
            "/r/.git/CHERRY_PICK_HEAD",
            "/r/.git/REVERT_HEAD",
            "/r/.git/rebase-merge/done",
            "/r/.git/rebase-apply/next",
            "/r/.git/info/exclude",
        ] {
            assert!(changes(&plain, path), "{path}");
        }
        // git が動くたびに変わる中身の置き場・鍵のファイル
        for path in [
            "/r/.git/objects/ab/cd",
            "/r/.git/index.lock",
            "/r/.git/logs/HEAD",
            "/r/.git/info/refs",
        ] {
            assert!(!changes(&plain, path), "{path}");
        }
        // worktree: この作業ツリーの HEAD・index は worktrees/<名前>/ に、参照は共有の所にある。元の作業ツリーの HEAD は見ない
        let worktree = GitPlaces {
            dir: PathBuf::from("/m/.git/worktrees/w"),
            common: PathBuf::from("/m/.git"),
        };
        assert!(changes(&worktree, "/m/.git/worktrees/w/index"));
        assert!(changes(&worktree, "/m/.git/worktrees/w/HEAD"));
        assert!(changes(&worktree, "/m/.git/refs/heads/feature"));
        assert!(changes(&worktree, "/m/.git/packed-refs"));
        assert!(!changes(&worktree, "/m/.git/HEAD"));
        assert!(!changes(&worktree, "/m/.git/worktrees/w/logs/HEAD"));
        assert!(!changes(&worktree, "/m/.git/objects/ab/cd"));
    }

    /// 本物の git（利用者の設定を読まない）。git が無ければ落とす（通ったことにしない）。
    fn git(cwd: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git を動かせない");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// 1 つコミットのある git の作業ツリーを作る。
    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        git(dir, &["add", "a.txt"]);
        git(dir, &["commit", "-q", "-m", "a"]);
    }

    /// 変更の一覧の見張り（テストの物）: git の様子が変わりうる知らせのパスを集める。
    struct TreeProbe {
        _watch: FileWatch,
        seen: Arc<Mutex<Vec<PathBuf>>>,
        wake: Arc<Notify>,
    }

    impl TreeProbe {
        async fn start(root: &Path) -> Self {
            Self::start_in(root, &GitEnv::default()).await
        }

        /// git に足す環境変数 `env` で付ける（利用者の設定の場所を一時フォルダに向けるテスト）。
        async fn start_in(root: &Path, env: &GitEnv) -> Self {
            let (seen, wake) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Notify::new()));
            let mut watch = None;
            // 断られたら付け直す（`Probe::start` と同じ。回数で区切る）
            for _ in 0..50 {
                let (to_seen, to_wake, root, env) =
                    (seen.clone(), wake.clone(), root.to_path_buf(), env.clone());
                watch = tokio::task::spawn_blocking(move || {
                    start_tree_in(&root, &env, move |path| {
                        to_seen.lock().unwrap().push(path.to_path_buf());
                        to_wake.notify_one();
                    })
                })
                .await
                .unwrap();
                if watch.is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            Self {
                _watch: watch.expect("見張りを付けられない"),
                seen,
                wake,
            }
        }

        /// `want` に合うパスの知らせが来るまで待つ（待ち始めてから `EVENT_WAIT` たっても来なければ落とす。ほかの知らせが
        /// 来続けても延ばさない）。
        async fn until(&self, what: &str, want: impl Fn(&Path) -> bool) {
            let deadline = tokio::time::Instant::now() + EVENT_WAIT;
            loop {
                if self.seen.lock().unwrap().iter().any(|path| want(path)) {
                    return;
                }
                tokio::time::timeout_at(deadline, self.wake.notified())
                    .await
                    .unwrap_or_else(|_| {
                        panic!("{what} の知らせが来ない: {:?}", self.seen.lock().unwrap())
                    });
            }
        }

        /// 見分けた知らせのパスと答えの記録。
        fn took(&self) -> &Took {
            &self._watch.rules.as_ref().expect("変更の一覧の見張り").took
        }

        /// 記録のうち、`want` に合うパスの知らせの答え。
        fn answers(&self, want: impl Fn(&Path) -> bool) -> Vec<Seen> {
            self.took()
                .log
                .lock()
                .unwrap()
                .iter()
                .filter(|(path, _)| want(path))
                .map(|(_, seen)| *seen)
                .collect()
        }

        /// `want` に合うパスの知らせを見分けるまで待ち（捨てた知らせも数える。待ち始めてから `EVENT_WAIT` たっても
        /// 見分けなければ落とす）、それまでに見分けたその物の答えを返す。
        async fn until_took(&self, what: &str, want: impl Fn(&Path) -> bool) -> Vec<Seen> {
            let deadline = tokio::time::Instant::now() + EVENT_WAIT;
            loop {
                let answers = self.answers(&want);
                if !answers.is_empty() {
                    return answers;
                }
                tokio::time::timeout_at(deadline, self.took().wake.notified())
                    .await
                    .unwrap_or_else(|_| panic!("{what} の知らせを見分けない"));
            }
        }
    }

    /// パスの終わりの名前が `names` の並びか。
    fn ends_with(path: &Path, names: &[&str]) -> bool {
        let all: Vec<_> = path
            .iter()
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        all.len() >= names.len()
            && all[all.len() - names.len()..]
                == names
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>()
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_worktree_の_index_と共有の参照に気づく() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("m");
        repo(&main);
        git(&main, &["worktree", "add", "-q", "-b", "feature", "../w"]);
        let worktree = dir.path().join("w");
        assert!(
            worktree.join(".git").is_file(),
            "worktree の .git はファイル"
        );
        let probe = TreeProbe::start(&worktree).await;
        std::fs::write(worktree.join("b.txt"), "b").unwrap();
        git(&worktree, &["add", "b.txt"]);
        probe
            .until("worktree の index", |path| {
                ends_with(path, &["worktrees", "w", "index"])
            })
            .await;
        git(&worktree, &["commit", "-q", "-m", "b"]);
        probe
            .until("共有の参照", |path| {
                ends_with(path, &["refs", "heads", "feature"])
            })
            .await;
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_作業フォルダより上の_git_に気づく() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        repo(&root);
        std::fs::create_dir(root.join("sub")).unwrap();
        let probe = TreeProbe::start(&root.join("sub")).await;
        std::fs::write(root.join("b.txt"), "b").unwrap();
        git(&root, &["add", "b.txt"]);
        probe
            .until("上の .git の index", |path| {
                ends_with(path, &["r", ".git", "index"])
            })
            .await;
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_サブモジュールの中の_git_に気づく() {
        let dir = tempfile::tempdir().unwrap();
        let (inner, outer) = (dir.path().join("inner"), dir.path().join("outer"));
        repo(&inner);
        repo(&outer);
        git(
            &outer,
            &["submodule", "add", "-q", inner.to_str().unwrap(), "mod"],
        );
        let module = outer.join("mod");
        let probe = TreeProbe::start(&module).await;
        std::fs::write(module.join("c.txt"), "c").unwrap();
        git(&module, &["add", "c.txt"]);
        probe
            .until("サブモジュールの index", |path| {
                ends_with(path, &["modules", "mod", "index"])
            })
            .await;
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_packed_refs_だけの変化と追跡しているビルド結果に気づく() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        repo(&root);
        std::fs::create_dir(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/app.js"), "1").unwrap();
        git(&root, &["add", "dist/app.js"]);
        git(&root, &["commit", "-q", "-m", "dist"]);
        git(&root, &["branch", "old"]);
        let probe = TreeProbe::start(&root).await;
        git(&root, &["pack-refs", "--all"]);
        probe
            .until("packed-refs", |path| {
                ends_with(path, &[".git", "packed-refs"])
            })
            .await;
        // git で追跡している dist の書き換えも、名前で捨てずに読み直させる
        std::fs::write(root.join("dist/app.js"), "2").unwrap();
        probe
            .until("dist の書き換え", |path| {
                ends_with(path, &["dist", "app.js"])
            })
            .await;
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_git_が無視する物を捨て_無視から外したら読み直させる() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        repo(&root);
        std::fs::write(root.join(".gitignore"), "target/\ndist/\n").unwrap();
        // 無視の決まりに当たるフォルダでも、追跡している物はある（無視しない）
        std::fs::create_dir(root.join("dist")).unwrap();
        std::fs::write(root.join("dist/app.js"), "1").unwrap();
        git(&root, &["add", ".gitignore"]);
        git(&root, &["add", "-f", "dist/app.js"]);
        git(&root, &["commit", "-q", "-m", "ignore"]);
        std::fs::create_dir_all(root.join("target/debug/deps")).unwrap();
        let probe = TreeProbe::start(&root).await;
        // ビルドのように、無視する置き場へ書き続ける。書いた物の全部の知らせを見分けるまで待ち（区切りの知らせでは待たない。
        // FSEvents は別のファイルの知らせを起きた順に届けるとは限らない）、どれも捨てて、無視する置き場の知らせが 1 つも
        // 読み直しに来ないことを、数で確かめる
        const BUILT: usize = 50;
        for index in 0..BUILT {
            std::fs::write(root.join(format!("target/debug/deps/x{index}.o")), "o").unwrap();
        }
        for index in 0..BUILT {
            let name = format!("x{index}.o");
            let answers = probe
                .until_took(&name, |path| ends_with(path, &["deps", &name]))
                .await;
            assert!(
                answers.iter().all(|seen| *seen == Seen::Skip),
                "{name} の答え: {answers:?}"
            );
        }
        let from_target = |probe: &TreeProbe| {
            probe
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|path| path.iter().any(|name| name == "target"))
                .count()
        };
        assert_eq!(
            from_target(&probe),
            0,
            "無視する置き場の書き込みで読み直させない"
        );
        // 同じ書き込みの知らせが遅れて届くこともあるので、区切りのあとにもう一度見る
        tree_fence(&probe, &root, "built").await;
        assert_eq!(
            from_target(&probe),
            0,
            "区切りのあとも、無視する置き場の書き込みで読み直させない"
        );
        // 無視の決まりに当たるフォルダの中でも、追跡している物の書き換えは読み直させる
        std::fs::write(root.join("dist/app.js"), "2").unwrap();
        probe
            .until("追跡している dist の書き換え", |path| {
                ends_with(path, &["dist", "app.js"])
            })
            .await;
        // 無視から外したら（.gitignore が変わったら覚えを捨てて）、その置き場の書き込みでも読み直させる
        std::fs::write(root.join(".gitignore"), "dist/\n").unwrap();
        probe
            .until(".gitignore", |path| ends_with(path, &["r", ".gitignore"]))
            .await;
        std::fs::write(root.join("target/debug/deps/y.o"), "o").unwrap();
        probe
            .until("無視から外した置き場の書き込み", |path| {
                ends_with(path, &["deps", "y.o"])
            })
            .await;
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_git_でない作業フォルダに_git_ができたら付け直しを求める() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plain");
        std::fs::create_dir(&root).unwrap();
        let probe = TreeProbe::start(&root).await;
        assert!(!probe._watch.stale());
        // git でない間は、ほかのファイルの変化では読み直させない（x.txt の知らせを見分けるまで待ち、捨てたことを確かめる。
        // FSEvents は別のファイルの知らせを起きた順に届けるとは限らないので、`.git` の知らせまでに来たかでは見ない）
        std::fs::write(root.join("x.txt"), "x").unwrap();
        git(&root, &["init", "-q"]);
        let answers = probe
            .until_took("x.txt", |path| ends_with(path, &["plain", "x.txt"]))
            .await;
        assert!(
            answers.iter().all(|seen| *seen == Seen::Skip),
            "git でない作業フォルダの変化で読み直させない: {answers:?}"
        );
        probe
            .until(".git", |path| path.iter().any(|name| name == ".git"))
            .await;
        assert!(probe._watch.stale(), "git の置き場を求め直す印が立つ");
        assert!(
            !probe
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|path| ends_with(path, &["x.txt"])),
            "git でない作業フォルダの変化で読み直させない"
        );
        // 付け直した見張りは git の置き場を知っている: ステージ（index）は読み直させ、中身の置き場（objects）は捨てる。
        // 中身の置き場の知らせは index の知らせより遅れて届くことがあるので、その知らせを見分けるまで待って確かめる
        let again = TreeProbe::start(&root).await;
        assert!(!again._watch.stale());
        std::fs::write(root.join("b.txt"), "b").unwrap();
        git(&root, &["add", "b.txt"]);
        again
            .until("index", |path| ends_with(path, &[".git", "index"]))
            .await;
        let in_objects = |path: &Path| path.iter().any(|name| name == "objects");
        let answers = again.until_took("objects", in_objects).await;
        assert!(
            answers.iter().all(|seen| *seen == Seen::Skip),
            "git の中身の置き場の書き込みで読み直させない: {answers:?}"
        );
        let objects = |probe: &TreeProbe| {
            probe
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|path| in_objects(path))
                .count()
        };
        assert_eq!(
            objects(&again),
            0,
            "git の中身の置き場の書き込みで読み直させない"
        );
        // 同じ書き込みの知らせが遅れて届くこともあるので、区切りのあとにもう一度見る
        tree_fence(&again, &root, "objects").await;
        assert!(
            again
                .answers(in_objects)
                .iter()
                .all(|seen| *seen == Seen::Skip),
            "区切りのあとも、git の中身の置き場の書き込みで読み直させない"
        );
        assert_eq!(objects(&again), 0);
        assert!(!again._watch.stale());
    }

    /// 利用者の設定の場所を一時フォルダ `base` の下に向けた環境（本物のホームの設定に触れない）。
    fn user_env(base: &Path) -> GitEnv {
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".config/git")).unwrap();
        std::fs::create_dir_all(base.join("xdg/git")).unwrap();
        let global = home.join(".gitconfig");
        std::fs::write(&global, "").unwrap();
        GitEnv(vec![
            ("HOME".to_owned(), home.to_string_lossy().into_owned()),
            (
                "XDG_CONFIG_HOME".to_owned(),
                base.join("xdg").to_string_lossy().into_owned(),
            ),
            (
                "GIT_CONFIG_GLOBAL".to_owned(),
                global.to_string_lossy().into_owned(),
            ),
        ])
    }

    /// 区切り: 作業フォルダに、ほかの手順には出ない名前 `fence-<name>` のファイルを書き、その知らせが来るまで待つ（付ける
    /// 前に書いた物の知らせの多くを出し切る。FSEvents は別のファイルの知らせを起きた順に届けるとは限らないので、区切りの
    /// あとに前の物の知らせが届くこともある。ある物の知らせが届いたかは `TreeProbe::until_took` で確かめる）。集めた知らせは
    /// 捨てない。
    async fn tree_fence(probe: &TreeProbe, root: &Path, name: &str) {
        let fence = format!("fence-{name}");
        std::fs::write(root.join(&fence), "").unwrap();
        let folder = root.file_name().unwrap().to_string_lossy().into_owned();
        probe
            .until("区切り", |path| ends_with(path, &[&folder, &fence]))
            .await;
    }

    /// `target/<name>` に書き、その知らせを見分けるまで待って、読み直させたか（ほかの物の区切りの知らせでは待たない。
    /// FSEvents は別のファイルの知らせを起きた順に届けるとは限らず、区切りのあとに届くことがあるため）。`target` の
    /// フォルダをこの手順で初めて作るときは、そのフォルダの知らせ（作った）も見分けるまで待ち、同じ答えかを確かめる（無視
    /// するフォルダの知らせだけを読み直させる壊れ方を見逃さない）。答えは、見分けた時点と、区切りのあとにもう一度、全部が
    /// そろうかを確かめ、割れたら落とす。
    async fn target_seen(probe: &TreeProbe, root: &Path, name: &str) -> bool {
        let folder = root.join("target");
        let made = !folder.exists();
        // この手順で書いた物の答えだけを見る（前の手順の記録は捨てる）
        probe.took().log.lock().unwrap().clear();
        std::fs::create_dir_all(&folder).unwrap();
        if made && !cfg!(target_os = "macos") {
            // Linux の見張り（inotify）は、新しいフォルダの中を、作った知らせのあとから見始める。見始める前に書いたファイルの
            // 知らせは来ないが、フォルダは見始めたときに知らせるので、その知らせを待ってから書く
            std::fs::create_dir(folder.join("watched")).unwrap();
            probe
                .until_took("target の中のフォルダ", |path| {
                    ends_with(path, &["target", "watched"])
                })
                .await;
        }
        std::fs::write(folder.join(name), "o").unwrap();
        let ours = |path: &Path| path == folder || ends_with(path, &["target", name]);
        let agree = |answers: &[Seen], when: &str| {
            let changed = answers.contains(&Seen::Change);
            assert!(
                answers
                    .iter()
                    .all(|seen| (*seen == Seen::Change) == changed),
                "{when}、target の知らせの答えが割れる: {answers:?}"
            );
            changed
        };
        probe
            .until_took(&format!("target/{name}"), |path| {
                ends_with(path, &["target", name])
            })
            .await;
        if made {
            probe
                .until_took("target のフォルダ", |path| path == folder)
                .await;
        }
        let changed = agree(&probe.answers(ours), "見分けた時点で");
        // 同じ書き込みの知らせが区切りのあとに届くこともあるので、区切りのあとにもう一度見る
        tree_fence(probe, root, &format!("seen-{name}")).await;
        assert_eq!(
            agree(&probe.answers(ours), "区切りのあとで"),
            changed,
            "区切りのあとで、target の知らせの答えが変わる"
        );
        changed
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_利用者の無視の決まりを効かせ_決まりや設定が変わったら読み直す() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let env = user_env(&base);
        let root = base.join("r");
        repo(&root);
        // 設定が無いときの決まった場所（$XDG_CONFIG_HOME/git/ignore）の決まりが効く
        let default_ignore = base.join("xdg/git/ignore");
        std::fs::write(&default_ignore, "target/\n").unwrap();
        let probe = TreeProbe::start_in(&root, &env).await;
        // 付ける前に書いた物の知らせが遅れて届いても、次の手順に混ざらないよう、区切りで出し切る
        tree_fence(&probe, &root, "start").await;
        assert!(
            !target_seen(&probe, &root, "x.o").await,
            "利用者の決まりで無視する置き場は読み直させない"
        );
        // 利用者の決まりから外したら（覚えを捨てて）読み直させる。決まりのファイルが変わったという知らせ（その知らせか、
        // 作業フォルダの知らせのあとの見比べ）を待ってから書く（区切りの知らせより遅れて届くことがあるので、区切りでは待たない）
        probe.seen.lock().unwrap().clear();
        std::fs::write(&default_ignore, "").unwrap();
        probe
            .until("決まりのファイルが変わった", |path| {
                ends_with(path, &["git", "ignore"])
            })
            .await;
        assert!(
            target_seen(&probe, &root, "y.o").await,
            "決まりから外した置き場は読み直させる"
        );
        // 設定で決まりのファイルの場所を替えたら、付け直しを求める（付け直した見張りでは、新しい場所の決まりが効く）
        let other = base.join("home/other-ignore");
        std::fs::write(&other, "target/\n").unwrap();
        let global = base.join("home/.gitconfig");
        assert!(!probe._watch.stale());
        probe.seen.lock().unwrap().clear();
        std::fs::write(
            &global,
            format!("[core]\n\texcludesFile = {}\n", other.display()),
        )
        .unwrap();
        // 設定のファイルが変わったという知らせ（付け直しの印を立ててから知らせる）を待つ。区切りの知らせより遅れて届く
        // ことがあるので、区切りでは待たない
        let config = std::fs::canonicalize(&global).unwrap();
        probe
            .until("設定のファイルが変わった", |path| {
                path == config
            })
            .await;
        assert!(probe._watch.stale(), "設定が変わったら付け直しを求める");
        let again = TreeProbe::start_in(&root, &env).await;
        tree_fence(&again, &root, "again").await;
        assert!(
            !target_seen(&again, &root, "z.o").await,
            "新しい場所の決まりが効く"
        );
    }

    /// 見分けの試し（ふだんは流さない。`ROUNDS=400 cargo test 試し_消して作り直す -- --ignored --nocapture`。重さは、別に
    /// テストを並べて流して作る）: ファイルそのものを見張り（`Probe` と同じ形）、書き換える・消す・作り直して書くを繰り返し、
    /// どの手順で知らせが上限までに来なかったかを数える（製品の見張りと同じ OS の知らせそのもの）。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn 試し_消して作り直すファイルの知らせを数える() {
        let rounds: usize = std::env::var("ROUNDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(100);
        // 1 つの見張りで使う区切りが `FENCES` を超えないよう、この回数ごとに付け直す（1 回に 4 つ使う）
        const PER_PROBE: usize = 6;
        let dir = tempfile::tempdir().unwrap();
        let folder = std::fs::canonicalize(dir.path()).unwrap().join("src");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, "0").unwrap();
        let (mut written_miss, mut renamed_miss, mut removed_miss, mut recreated_miss) =
            (0, 0, 0, 0);
        let mut done = 0;
        while done < rounds {
            let probe = Probe::start(&file).await;
            for _ in 0..PER_PROBE.min(rounds - done) {
                let first = format!("w{done}");
                let is = |want: String| {
                    let file = file.clone();
                    move || text(&file).as_deref() == Some(want.as_str())
                };
                let write = |body: String| {
                    let file = file.clone();
                    move || std::fs::write(&file, body).unwrap()
                };
                if let Err(why) = probe
                    .step(&folder, write(first.clone()), "a.txt", written, is(first))
                    .await
                {
                    written_miss += 1;
                    eprintln!("MISS written round={done} {why}");
                }
                // 別の名前に書いてから付け替える（エディタの保存。ファイルの実体が替わる）
                let temp = folder.join(".a.txt.tmp");
                let saved = format!("s{done}");
                std::fs::write(&temp, &saved).unwrap();
                let rename = || std::fs::rename(&temp, &file).unwrap();
                if let Err(why) = probe
                    .step(&folder, rename, "a.txt", written, is(saved))
                    .await
                {
                    renamed_miss += 1;
                    eprintln!("MISS renamed round={done} {why}");
                }
                let remove = || std::fs::remove_file(&file).unwrap();
                if let Err(why) = probe
                    .step(&folder, remove, "a.txt", removed, || !file.exists())
                    .await
                {
                    removed_miss += 1;
                    eprintln!("MISS removed round={done} {why}");
                }
                let again = format!("r{done}");
                if let Err(why) = probe
                    .step(&folder, write(again.clone()), "a.txt", written, is(again))
                    .await
                {
                    recreated_miss += 1;
                    eprintln!("MISS recreated round={done} {why}");
                }
                done += 1;
            }
        }
        eprintln!(
            "RESULT rounds={rounds} written_miss={written_miss} renamed_miss={renamed_miss} removed_miss={removed_miss} recreated_miss={recreated_miss}"
        );
    }

    /// 見分けの試し（ふだんは流さない。`ROUNDS=600 cargo test 試し_決まりのファイル -- --ignored --nocapture`。重さは、
    /// 別にテストの全部を 2〜3 本並べて流して作る）: 変更の一覧の見張りと同じ形（作業フォルダを下まで・作業フォルダの外の
    /// 決まりのファイルをファイルそのもので）に OS の見張りを付け、決まりのファイルをその場で書き換える（空にする・中身を
    /// 書くを交互に）たびに、そのあとに書いた作業フォルダの区切りの知らせまでに、決まりのファイルの知らせが届くかを数える。
    /// 届かなかったときは、もう 1 つ区切りを書いて、遅れて届くだけかを見る。付ける直前に書いた物の知らせが、付けたあとに
    /// 届くかも数える。製品の見分けを通さず、OS の知らせそのものを数える（製品は見比べで気づくので、それでは数えられない）。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn 試し_決まりのファイルの知らせを数える() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("r");
        std::fs::create_dir_all(&root).unwrap();
        let rule = base.join("ignore");
        std::fs::write(&rule, "target/\n").unwrap();
        let seen = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let wake = Arc::new(Notify::new());
        let attach = || {
            let (seen, wake) = (seen.clone(), wake.clone());
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    if let Ok(event) = event {
                        seen.lock().unwrap().extend(event.paths);
                        wake.notify_one();
                    }
                })
                .unwrap();
            watcher.watch(&root, RecursiveMode::Recursive).unwrap();
            watcher.watch(&rule, RecursiveMode::NonRecursive).unwrap();
            watcher
        };
        let has = |name: &str| seen.lock().unwrap().iter().any(|path| path.ends_with(name));
        let fence = async |name: String| {
            std::fs::write(root.join(&name), "x").unwrap();
            while !has(&name) {
                tokio::time::timeout(Duration::from_secs(10), wake.notified())
                    .await
                    .expect("区切りの知らせが来ない");
            }
        };
        let rounds: usize = std::env::var("ROUNDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(200);
        let (mut missed, mut never, mut reordered) = (0, 0, 0);
        let watcher = attach();
        fence("start".to_owned()).await;
        for index in 0..rounds {
            seen.lock().unwrap().clear();
            let text = if index % 2 == 0 { "" } else { "target/\n" };
            std::fs::write(&rule, text).unwrap();
            let name = format!("f{index}");
            fence(name.clone()).await;
            // 区切りの知らせを見た時に、決まりのファイルの知らせが来ていない。もう 1 つ区切りを書いても来なければ届かなかった、
            // 来たなら遅れた（区切りより後ろに並んだ）
            if !has("ignore") {
                missed += 1;
                fence(format!("h{index}")).await;
                never += usize::from(!has("ignore"));
                eprintln!("MISS index={index} empty={}", text.is_empty());
            } else {
                // 届いた並び: 区切りより後ろか
                let seen = seen.lock().unwrap();
                let at = |want: &str| seen.iter().position(|path| path.ends_with(want));
                if at("ignore") > at(&name) {
                    reordered += 1;
                }
            }
        }
        drop(watcher);
        let (mut late, tries) = (0, rounds / 10);
        for index in 0..tries {
            seen.lock().unwrap().clear();
            std::fs::write(&rule, format!("target/{index}\n")).unwrap();
            let watcher = tokio::task::block_in_place(attach);
            fence(format!("g{index}")).await;
            late += usize::from(has("ignore"));
            drop(watcher);
        }
        eprintln!(
            "RESULT missed={missed}/{rounds} never={never} reordered={reordered} late_before_attach={late}/{tries}"
        );
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_無視するフォルダを消しても_下の物を一つずつ聞かない() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        repo(&root);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        git(&root, &["add", ".gitignore"]);
        git(&root, &["commit", "-q", "-m", "ignore"]);
        for index in 0..200 {
            let at = root.join(format!("target/debug/d{}", index % 10));
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(at.join(format!("x{index}.o")), "o").unwrap();
        }
        let probe = TreeProbe::start(&root).await;
        // cargo clean のように消す。区切りの a.txt の知らせまでに、git に聞いた回数が消した物の数に比べて少ない
        std::fs::remove_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join("a.txt"), "fence").unwrap();
        probe
            .until("区切りの a.txt", |path| {
                ends_with(path, &["r", "a.txt"])
            })
            .await;
        let asked = probe._watch.asked();
        assert!(
            asked <= 5,
            "消したフォルダの下の物を一つずつ聞いている（{asked} 回）"
        );
        assert!(
            !probe
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.iter().any(|part| part == "target")),
            "消した無視するフォルダで読み直させない"
        );
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_git_の置き場が消えたら付け直しを求める() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        repo(&root);
        let probe = TreeProbe::start(&root).await;
        // 名前の付け替えで一度に外す（中身を消している途中の様子で見分けないように）
        std::fs::rename(root.join(".git"), dir.path().join("gone")).unwrap();
        probe
            .until(".git", |path| ends_with(path, &["r", ".git"]))
            .await;
        assert!(
            probe._watch.stale(),
            "git の置き場そのものが消えたら付け直しを求める"
        );
    }

    #[test]
    fn 変更の一覧の見張りは_git_に聞けなかったら覚えを捨てるまで聞き直さない() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        // git が動かない値（無い git の置き場）を入れる: 無視を聞くと失敗する
        let env = GitEnv(vec![(
            "GIT_DIR".to_owned(),
            root.join("no-such-git").to_string_lossy().into_owned(),
        )]);
        let git = GitPlaces {
            dir: root.join(".git"),
            common: root.join(".git"),
        };
        let mut filter = TreeFilter::new(root.clone(), Some(git), env);
        assert!(
            !filter.ignored(&root.join("src/a.rs")),
            "聞けなければ読み直す方に倒す"
        );
        assert_eq!(filter_asked(&filter), 1);
        // 失敗のあとは、別のパスでも聞き直さない（失敗のたびに git を流し直さない）
        assert!(!filter.ignored(&root.join("src/b.rs")));
        assert!(!filter.ignored(&root.join("c.rs")));
        assert_eq!(filter_asked(&filter), 1);
        // 覚えを捨てたら（無視の決まり・インデックスが変わった）、聞き直す
        filter.forget();
        assert!(!filter.ignored(&root.join("src/b.rs")));
        assert_eq!(filter_asked(&filter), 2);
        // .gitignore の知らせで覚えを捨てる
        assert_eq!(filter.classify(&root.join(".gitignore")), Seen::Change);
        assert!(!filter.ignored(&root.join("src/d.rs")));
        assert_eq!(filter_asked(&filter), 3);
    }

    fn filter_asked(filter: &TreeFilter) -> usize {
        filter.asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn 無い場所は見張らない_リンクは行き先の実体だけを見て親フォルダは見ない() {
        let changed = Arc::new(Notify::new());
        // 無い場所の近い親フォルダ（ここでは /）が範囲の外なら見張らない
        let bounds = [PathBuf::from("/no/such")];
        assert!(FileWatch::start(Path::new("/no/such/place/x"), &bounds, changed).is_none());
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(real.join("real")).unwrap();
        std::fs::create_dir(real.join("links")).unwrap();
        std::fs::write(real.join("real/a.txt"), "").unwrap();
        std::os::unix::fs::symlink(real.join("real/a.txt"), real.join("links/a.txt")).unwrap();
        let inside = [real.clone()];
        // 親フォルダ（ホームのような大きなフォルダのことがある）は見ない
        let file = real.join("real/a.txt");
        assert_eq!(
            places(&real.join("links/a.txt"), &inside),
            (vec![file.clone()], false)
        );
        assert_eq!(places(&file, &inside), (vec![file.clone()], false));
        // まだ無いファイルは、いちばん近くにある親フォルダが範囲の中なら、その親フォルダを代わりに見る（親ごと無くても）
        let folder = real.join("real");
        assert_eq!(
            places(&folder.join("new.txt"), &inside),
            (vec![folder.clone()], true)
        );
        assert_eq!(
            places(&folder.join("x/y/new.txt"), &inside),
            (vec![folder], true)
        );
        // 範囲の外（ホームのような大きなフォルダ）なら見ない
        let other = real.join("links");
        assert_eq!(places(&real.join("real/new.txt"), &[other]), (vec![], true));
        assert_eq!(places(&real.join("real/new.txt"), &[]), (vec![], true));
    }

    /// 無い場所を範囲 `bounds` で見張り、起こされた回数を数える見張り（待ち受けと同じく、起こされたら解き直して付け直す）。
    struct Pending {
        watch: Option<FileWatch>,
        path: PathBuf,
        bounds: Vec<PathBuf>,
        changed: Arc<Notify>,
    }

    impl Pending {
        async fn start(path: &Path, bounds: &[PathBuf]) -> Self {
            let changed = Arc::new(Notify::new());
            let watch =
                FileWatch::start_blocking(path.to_path_buf(), bounds.to_vec(), changed.clone())
                    .await;
            Self {
                watch,
                path: path.to_path_buf(),
                bounds: bounds.to_vec(),
                changed,
            }
        }

        /// 起こされるたびに解き直して付け直し、`want` を見張るようになるまで待つ（起こされなくなったら偽）。
        async fn until_places(&mut self, want: &Path) -> bool {
            loop {
                if tokio::time::timeout(Duration::from_secs(10), self.changed.notified())
                    .await
                    .is_err()
                {
                    return false;
                }
                self.watch = FileWatch::refresh_blocking(
                    self.watch.take(),
                    self.path.clone(),
                    self.bounds.clone(),
                    self.changed.clone(),
                )
                .await;
                if self
                    .watch
                    .as_ref()
                    .is_some_and(|watch| watch.places == [want])
                {
                    return true;
                }
            }
        }
    }

    #[tokio::test]
    async fn 無いファイルを開いて_あとで作ると_代わりの親フォルダの見張りで気づき_実体の見張りに付け替える()
     {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let file = root.join("src/a.txt");
        let mut pending = Pending::start(&file, std::slice::from_ref(&root)).await;
        assert!(
            pending
                .watch
                .as_ref()
                .is_some_and(|watch| watch.places == [root.join("src")])
        );
        // 作ると代わりの親フォルダの見張りで起こされ、実体の見張りに付け替える（実体の書き換えに気づくことは
        // `ファイルの書き換え_…_に気づく` と同じ）
        std::fs::write(&file, "1").unwrap();
        assert!(pending.until_places(&file).await, "できたことに気づかない");
    }

    #[tokio::test]
    async fn 無いファイルの親ごと無くても_作業フォルダの中なら_親を作ってファイルを作ると気づく() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let file = root.join("src/deep/a.txt");
        let mut pending = Pending::start(&file, std::slice::from_ref(&root)).await;
        // いちばん近くにある親フォルダは作業フォルダそのもの
        assert!(
            pending
                .watch
                .as_ref()
                .is_some_and(|watch| watch.places == [root.clone()])
        );
        // 1 つずつ作り、そのたびに起こされて、いちばん近くにある親フォルダの見張りへ下りていく（付け替えるまで次を作らない
        // ので、下のフォルダの見張りで気づいたことを確かめられる）
        for (made, want) in [
            (root.join("src"), root.join("src")),
            (root.join("src/deep"), root.join("src/deep")),
        ] {
            std::fs::create_dir(&made).unwrap();
            assert!(
                pending.until_places(&want).await,
                "{} ができたことに気づかない",
                made.display()
            );
        }
        std::fs::write(&file, "1").unwrap();
        assert!(pending.until_places(&file).await, "できたことに気づかない");
    }

    #[test]
    fn 無いファイルの範囲の判定は_大文字と小文字だけが違う作業フォルダでも中と見る() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let folder = base.join("Work");
        std::fs::create_dir(&folder).unwrap();
        // 大文字と小文字を区別するボリュームでは、違う書き方は別の（無い）フォルダなので、範囲の外として見ない（黙って
        // 通さず、こちらの形を確かめる）
        if !base.join("work").exists() {
            eprintln!(
                "大文字と小文字を区別するボリュームなので、区別しない形は確かめていない（区別する形を確かめる）"
            );
            assert_eq!(
                places(&folder.join("a.txt"), &[base.join("work")]),
                (vec![], true)
            );
            assert_eq!(
                places(&folder.join("a.txt"), std::slice::from_ref(&folder)),
                (vec![folder], true)
            );
            return;
        }
        // 作業フォルダを違う書き方で登録していても、無いファイルの近い親が中にあれば見る（実体にそろえて比べる。
        // `canonicalize` はディスクの上の書き方を返す）
        let bounds = [base.join("work")];
        assert_eq!(
            places(&folder.join("a.txt"), &bounds),
            (vec![folder.clone()], true)
        );
        // ファイルの側を違う書き方で頼んでも同じ
        let bounds = [folder.clone()];
        assert_eq!(
            places(&base.join("WORK/a.txt"), &bounds),
            (vec![folder], true)
        );
    }

    #[test]
    fn 無いファイルの近い親フォルダが作業フォルダの外なら見張らない() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(home.join("work")).unwrap();
        let changed = Arc::new(Notify::new());
        // ホームに見立てた一時フォルダの直下の無いファイルは、作業フォルダ（home/work）の外なので、ホームを見張らない
        let bounds = [home.join("work")];
        assert!(FileWatch::start(&home.join(".gitconfig"), &bounds, changed.clone()).is_none());
        // 作業フォルダの中の無いファイルなら見張る
        let watch = FileWatch::start(&home.join("work/a.txt"), &bounds, changed).unwrap();
        assert_eq!(watch.places, [home.join("work")]);
    }

    /// 見分け `filter` の知らせを受ける所（OS の見張りを通さず、知らせを直に渡すテスト用）。
    fn tree_events(filter: TreeFilter) -> TreeEvents {
        TreeEvents(Rules {
            filter: Arc::new(std::sync::Mutex::new(filter)),
            stale: Arc::default(),
            wanted: Arc::new(Notify::new()),
            took: Took::default(),
        })
    }

    #[test]
    fn 変更の一覧の見張りは_設定が_dev_null_を指していても_ほかの書き込みで設定が変わったとみなさない()
     {
        // `GIT_CONFIG_GLOBAL=/dev/null`（git の設定を切る書き方）。`/dev/null` の時刻は、どのプロセスが書いても進む
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let mut env = user_env(&base);
        for (key, value) in &mut env.0 {
            if key == "GIT_CONFIG_GLOBAL" {
                *value = "/dev/null".to_owned();
            }
        }
        let root = base.join("r");
        repo(&root);
        let null = Path::new("/dev/null");
        assert_eq!(file_stamp(null), FileStamp::Special);
        let mut filter = TreeFilter::new(root.clone(), GitPlaces::of(&root, &env), env);
        assert!(filter.configs.iter().any(|config| config == null));
        // 時刻が進んでも、ふつうのファイルでない物の様子は同じ（Linux の `/dev/null` は、書いても時刻が
        // 進まないので、時刻を進められる名前付きパイプで見る。macOS では、下の `/dev/null` そのもので見る）
        if !cfg!(target_os = "macos") {
            let pipe = base.join("pipe");
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
            let opened = std::fs::File::options()
                .read(true)
                .write(true)
                .open(&pipe)
                .unwrap();
            let first = opened.metadata().unwrap().modified().unwrap();
            assert_eq!(file_stamp(&pipe), FileStamp::Special);
            let later = first + Duration::from_secs(60);
            opened.set_modified(later).unwrap();
            assert_eq!(std::fs::metadata(&pipe).unwrap().modified().unwrap(), later);
            assert_eq!(file_stamp(&pipe), FileStamp::Special);
        }
        // `/dev/null` に書き、その時刻が進んだのを確かめてから見比べる（進まなければ、この確かめは役に立たないので落とす。
        // 回数で区切る。Linux の `/dev/null` は、書いても時刻が進まないので、進んだことは確かめない）
        const WRITES: usize = 100;
        let before = std::fs::metadata(null).unwrap().modified().unwrap();
        let moved = (0..WRITES).any(|_| {
            std::fs::write(null, "x").unwrap();
            std::fs::metadata(null).unwrap().modified().unwrap() != before
        });
        assert!(
            moved || !cfg!(target_os = "macos"),
            "/dev/null の時刻が進まない"
        );
        assert_eq!(
            filter.recheck(std::time::Instant::now()),
            None,
            "/dev/null の時刻が進んでも、設定が変わったとみなさない"
        );
    }

    /// `user_env` の、利用者の設定のファイル（`GIT_CONFIG_GLOBAL`）だけを `global` に替えた環境。
    fn env_with_global(base: &Path, global: &Path) -> GitEnv {
        let mut env = user_env(base);
        for (key, value) in &mut env.0 {
            if key == "GIT_CONFIG_GLOBAL" {
                *value = global.to_string_lossy().into_owned();
            }
        }
        env
    }

    /// 変更の一覧の見張りを付け、OS の見張りに足した場所の一覧を返す。
    fn tree_watched(root: &Path, env: &GitEnv) -> (FileWatch, Vec<PathBuf>) {
        let watch = start_tree_in(root, env, |_| {}).expect("見張りを付けられない");
        let watched = watch
            .watcher
            .as_ref()
            .unwrap()
            .watched_paths()
            .unwrap()
            .into_iter()
            .map(|watched| watched.path)
            .collect();
        (watch, watched)
    }

    #[test]
    fn 変更の一覧の見張りは_外のふつうの設定のファイルは見張り_ふつうでない物は見張らない() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("r");
        repo(&root);
        // ふつうのファイルなら、作業フォルダの外でもファイルそのものを見張る（この確かめが空でないことを先に見る）
        let global = base.join("home/.gitconfig");
        let (_watch, watched) = tree_watched(&root, &env_with_global(&base, &global));
        assert!(watched.contains(&global), "{watched:?}");
        // `/dev/null` は見張らない（ほかのプロセスの書き込みの知らせが来るだけ）
        let null = Path::new("/dev/null");
        let (_watch, watched) = tree_watched(&root, &env_with_global(&base, null));
        assert!(!watched.iter().any(|path| path == null), "{watched:?}");
    }

    /// 変更の一覧の見張りと同じ形の見分け（外の印も付ける。OS の見張りは付けないので、知らせが届く時に左右されない）。
    fn tree_filter(root: &Path, env: &GitEnv) -> TreeFilter {
        let real = std::fs::canonicalize(root).unwrap();
        let git = GitPlaces::of(&real, env);
        let places = tree_places(&real, git.as_ref());
        let mut filter = TreeFilter::new(real, git, env.clone());
        filter.mark_outside(&places);
        filter
    }

    /// 見分けで、ずれの備えの見直し（`outside_moved`）と、まとめの終わりの見比べ（`recheck`）が、付け直すほどの変化に
    /// 気づくか。気づかなければ落とす。
    fn assert_reattach(filter: &mut TreeFilter, what: &str) {
        assert!(
            filter.outside_moved(),
            "{what}: ずれの備えの見直しで気づかない"
        );
        assert!(
            matches!(
                filter.recheck(std::time::Instant::now()),
                Some((Seen::Moved, _))
            ),
            "{what}: 見比べで付け直しを求めない"
        );
    }

    #[test]
    fn 変更の一覧の見張りは_外の決まりのファイルが_ふつうでない物とふつうのファイルの間で替わったら付け直す()
     {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let env = user_env(&base);
        let root = base.join("r");
        repo(&root);
        // 決まりのファイル（$XDG_CONFIG_HOME/git/ignore。作業フォルダの外）を、ふつうでない物（フォルダ）とふつうのファイルの
        // 間で替える。見比べで気づくかと、そのファイルそのものの知らせで気づくか（別の見分けで）を見る
        let ignore = base.join("xdg/git/ignore");
        let to_file = || {
            std::fs::remove_dir(&ignore).unwrap();
            std::fs::write(&ignore, "target/\n").unwrap();
        };
        let to_special = || {
            std::fs::remove_file(&ignore).unwrap();
            std::fs::create_dir(&ignore).unwrap();
        };
        std::fs::create_dir(&ignore).unwrap();
        assert_eq!(file_stamp(&ignore), FileStamp::Special);
        let steps: [(&str, &dyn Fn()); 2] = [
            ("ふつうでない物からふつうのファイルへ", &to_file),
            ("ふつうのファイルからふつうでない物へ", &to_special),
        ];
        for (what, change) in steps {
            let (mut checked, mut told) = (tree_filter(&root, &env), tree_filter(&root, &env));
            assert!(
                checked
                    .rules
                    .iter()
                    .any(|rule| rule.path == ignore && rule.outside)
            );
            assert!(!checked.outside_moved(), "{what}: 替える前");
            change();
            assert_reattach(&mut checked, what);
            assert_eq!(
                told.classify(&ignore),
                Seen::Moved,
                "{what}: そのファイルの知らせで付け直しを求めない"
            );
        }
    }

    #[test]
    fn 変更の一覧の見張りは_設定のファイルのリンクの先が替わったら付け直す() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let env = user_env(&base);
        let root = base.join("r");
        repo(&root);
        // ~/.gitconfig が /dev/null へのリンク。リンクをふつうのファイルに替えたら気づく
        let global = base.join("home/.gitconfig");
        std::fs::remove_file(&global).unwrap();
        std::os::unix::fs::symlink("/dev/null", &global).unwrap();
        let mut filter = tree_filter(&root, &env);
        assert!(!filter.outside_moved());
        std::fs::remove_file(&global).unwrap();
        std::fs::write(&global, "[core]\n").unwrap();
        assert_reattach(&mut filter, "/dev/null へのリンクからふつうのファイルへ");
        // ふつうのファイルどうしでリンクを替える。時刻と大きさが同じ 2 つにして、リンクの先が替わったことだけで気づくかを見る
        let (one, two) = (base.join("home/one.cfg"), base.join("home/two.cfg"));
        std::fs::write(&one, "[a]\n").unwrap();
        std::fs::write(&two, "[b]\n").unwrap();
        let time = std::fs::metadata(&one).unwrap().modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&two)
            .unwrap()
            .set_modified(time)
            .unwrap();
        assert_eq!(file_stamp(&one), file_stamp(&two));
        std::fs::remove_file(&global).unwrap();
        std::os::unix::fs::symlink(&one, &global).unwrap();
        let mut filter = tree_filter(&root, &env);
        assert!(!filter.outside_moved());
        std::fs::remove_file(&global).unwrap();
        std::os::unix::fs::symlink(&two, &global).unwrap();
        assert_reattach(&mut filter, "ふつうのファイルどうしでリンクを替える");
    }

    #[test]
    fn 変更の一覧の見張りは_知らせの多い間は見比べを飛ばし_まとめの終わりに見比べる() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let env = user_env(&base);
        let root = base.join("r");
        repo(&root);
        let ignore = base.join("xdg/git/ignore");
        std::fs::write(&ignore, "target/\n").unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        let git = GitPlaces::of(&root, &env);
        // 間を長くして、前の見比べ（付けたとき）から間がたっていない形にする（時計は進めない）
        let mut filter = TreeFilter::new(root.clone(), git, env);
        filter.gap = Duration::from_secs(24 * 3600);
        let events = tree_events(filter);
        let seen = Mutex::new(Vec::<PathBuf>::new());
        let on_change = |path: &Path| seen.lock().unwrap().push(path.to_path_buf());
        let write = |path: &Path| {
            notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
                .add_path(path.to_path_buf())
        };
        events.take(&write(&root.join("target/x.o")), &on_change);
        assert!(seen.lock().unwrap().is_empty());
        // 間の中の知らせでは見比べない（決まりのファイルを空にしても、その知らせが来なければ古い決まりで見分ける）。代わりに
        // 待ち受けへ「まとめの終わりに見比べて」の印を 1 つだけ出す
        std::fs::write(&ignore, "").unwrap();
        events.take(&write(&root.join("target/y.o")), &on_change);
        events.take(&write(&root.join("target/y2.o")), &on_change);
        assert!(seen.lock().unwrap().is_empty());
        assert!(events.0.lock().pending);
        let wanted = events.0.wanted();
        assert!(
            futures_util::FutureExt::now_or_never(wanted.notified()).is_some(),
            "まとめの終わりに見比べる印"
        );
        // まとめの終わりの見比べ（待ち受けが行う）で、決まりの書き換えに気づき、覚えを捨てる。次の知らせからは読み直させる
        assert!(events.0.recheck());
        assert!(!events.0.lock().pending);
        assert!(!events.0.stale.load(std::sync::atomic::Ordering::SeqCst));
        events.take(&write(&root.join("target/z.o")), &on_change);
        assert_eq!(*seen.lock().unwrap(), [root.join("target/z.o")]);
        // 変わっていなければ、まとめの終わりの見比べは何もしない
        assert!(!events.0.recheck());
    }

    #[test]
    fn 変更の一覧の見張りは_決まりや設定のファイルの知らせが届かなくても_作業フォルダの知らせで見比べて気づく()
     {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let env = user_env(&base);
        let root = base.join("r");
        repo(&root);
        let ignore = base.join("xdg/git/ignore");
        std::fs::write(&ignore, "target/\n").unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        let git = GitPlaces::of(&root, &env);
        // 知らせのたびに見比べる（間を 0 に。間で飛ばす形は `…_知らせの多い間は見比べを飛ばし_まとめの終わりに見比べる`）
        let mut filter = TreeFilter::new(root.clone(), git, env);
        filter.gap = Duration::ZERO;
        let events = tree_events(filter);
        let seen = Mutex::new(Vec::<PathBuf>::new());
        let on_change = |path: &Path| seen.lock().unwrap().push(path.to_path_buf());
        let write = |path: &Path| {
            notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
                .add_path(path.to_path_buf())
        };
        // 決まりで無視する置き場は読み直させない
        events.take(&write(&root.join("target/x.o")), &on_change);
        assert!(seen.lock().unwrap().is_empty());
        // 決まりのファイルを空にしたが、その知らせは届かない。次の作業フォルダの知らせで見比べて、決まりのファイルが
        // 変わったと知らせ、覚えを捨てて、その置き場を読み直させる
        std::fs::write(&ignore, "").unwrap();
        events.take(&write(&root.join("target/y.o")), &on_change);
        assert_eq!(
            *seen.lock().unwrap(),
            [ignore.clone(), root.join("target/y.o")]
        );
        assert!(!events.0.stale.load(std::sync::atomic::Ordering::SeqCst));
        // 変わっていなければ、見比べでは知らせない
        seen.lock().unwrap().clear();
        events.take(&write(&root.join("target/z.o")), &on_change);
        assert_eq!(*seen.lock().unwrap(), [root.join("target/z.o")]);
        // 設定のファイルを書き換えたが、その知らせは届かない。次の作業フォルダの知らせで、付け直しを求める
        seen.lock().unwrap().clear();
        std::fs::write(base.join("home/.gitconfig"), "[core]\n").unwrap();
        events.take(&write(&root.join("b.txt")), &on_change);
        assert!(events.0.stale.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            *seen.lock().unwrap(),
            [base.join("home/.gitconfig"), root.join("b.txt")]
        );
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_作業フォルダの外の決まりのファイルが_できた_書き換わった_ことを見比べで知る()
     {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let mut env = user_env(&base);
        // 設定は GIT_CONFIG_GLOBAL でなく、~/.gitconfig と $XDG_CONFIG_HOME/git/config の 2 つを見る形にする
        env.0.retain(|(name, _)| name != "GIT_CONFIG_GLOBAL");
        env.0.push(("GIT_CONFIG_GLOBAL".to_owned(), String::new()));
        let root = base.join("r");
        repo(&root);
        let ignore = base.join("xdg/git/ignore");
        std::fs::write(&ignore, "target/\n").unwrap();
        // 付けた見張りが、作業フォルダの外のファイルを外と見て控える（様子は見分けの 1 か所に持つ）
        let probe = TreeProbe::start_in(&root, &env).await;
        let config = base.join("xdg/git/config");
        let outside: Vec<PathBuf> = {
            let rules = probe._watch.rules().unwrap();
            let filter = rules.lock();
            filter
                .rules
                .iter()
                .filter(|rule| rule.outside)
                .map(|rule| rule.path.clone())
                .collect()
        };
        assert!(
            outside.contains(&ignore) && outside.contains(&config),
            "{outside:?}"
        );
        assert!(!probe._watch.outside_moved());
        drop(probe);
        // 見比べは、OS の知らせを通さずに見分けの側で確かめる（知らせが来ると控えが今にそろい、見比べの答えが揺れるため）
        let git = GitPlaces::of(&root, &env);
        let mut filter = TreeFilter::new(root.clone(), git, env);
        for rule in &mut filter.rules {
            rule.outside = outside.contains(&rule.path);
        }
        // 無かった設定のファイルができた（見張れないので見比べる）。付け直しを求める
        assert!(!config.exists());
        std::fs::write(&config, "[core]\n").unwrap();
        assert!(filter.outside_moved(), "できたことを見比べで知る");
        let now = std::time::Instant::now();
        assert_eq!(filter.recheck(now), Some((Seen::Moved, config.clone())));
        assert!(!filter.outside_moved(), "見比べたあとは今の様子を控える");
        // あるファイルの書き換え（知らせが届かなくても）も見比べで知る。決まりの書き換えは覚えを捨てるだけ
        std::fs::write(&ignore, "").unwrap();
        assert!(filter.outside_moved(), "書き換わったことを見比べで知る");
        assert_eq!(filter.recheck(now), Some((Seen::Change, ignore.clone())));
        // 外の決まりのファイルが消えた（あとで、できたら見張れるように付け直す）
        std::fs::remove_file(&ignore).unwrap();
        assert_eq!(filter.recheck(now), Some((Seen::Moved, ignore)));
    }

    #[tokio::test]
    async fn 変更の一覧の見張りは_作業フォルダの外の決まりのファイルの書き換えに_そのファイルの見張りで気づく()
     {
        // 見比べを止めた形（間を長くする）で付け、決まりのファイルそのものの見張り（`watcher.watch(file, …)`）の知らせ
        // だけで気づくことを確かめる（その見張りが無ければ、決まりのファイルの知らせが来ずに落ちる）
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let env = user_env(&base);
        let root = base.join("r");
        repo(&root);
        let ignore = base.join("xdg/git/ignore");
        std::fs::write(&ignore, "target/\n").unwrap();
        let (seen, wake) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Notify::new()));
        let watch = {
            let (seen, wake, root, env) = (seen.clone(), wake.clone(), root.clone(), env.clone());
            tokio::task::spawn_blocking(move || {
                start_tree_at(&root, &env, Duration::from_secs(24 * 3600), move |path| {
                    seen.lock().unwrap().push(path.to_path_buf());
                    wake.notify_one();
                })
            })
            .await
            .unwrap()
            .expect("見張りを付けられない")
        };
        let probe = TreeProbe {
            _watch: watch,
            seen,
            wake,
        };
        // 付ける前の書き込みの知らせを出し切る
        tree_fence(&probe, &root, "start").await;
        probe.seen.lock().unwrap().clear();
        // 決まりのファイルだけを書き換える（作業フォルダには書かない。見比べもしないので、届くのはそのファイルの知らせだけ）
        std::fs::write(&ignore, "").unwrap();
        probe
            .until("決まりのファイルそのものの見張り", |path| {
                path == ignore
            })
            .await;
    }

    #[test]
    fn 変更の一覧の見張りは_取りこぼしの印の知らせを_パスに関わらず読み直させる() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let base = tempfile::tempdir().unwrap();
        let env = user_env(base.path());
        let events = tree_events(TreeFilter::new(root.clone(), None, env));
        let seen = Mutex::new(Vec::<PathBuf>::new());
        let on_change = |path: &Path| seen.lock().unwrap().push(path.to_path_buf());
        // 作業フォルダより上のパスで届いた、印付きの知らせ
        let event = notify::Event::new(EventKind::Other)
            .add_path(PathBuf::from("/"))
            .set_flag(notify::event::Flag::Rescan);
        events.take(&event, &on_change);
        assert_eq!(*seen.lock().unwrap(), [root]);
        // 印の無い、作業フォルダの外の知らせは読み直させない
        seen.lock().unwrap().clear();
        let event = notify::Event::new(EventKind::Other).add_path(PathBuf::from("/"));
        events.take(&event, &on_change);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn 開いているファイルの見張りは_ホームのような親フォルダの下の関係ない書き込みを届けない()
    {
        // ホームに見立てた一時フォルダの直下のファイルを見張り、同じフォルダの下の関係ない書き込み（~/Library・ほかの
        // worktree のビルドに見立てる）の知らせが、区切りまでに 1 つも届かない（数える）
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let file = home.join(".gitconfig");
        std::fs::write(&file, "").unwrap();
        std::fs::create_dir_all(home.join("Library/Caches")).unwrap();
        std::fs::create_dir_all(home.join("work/wt/target")).unwrap();
        let probe = Probe::start(&file).await;
        probe.fence(&home).await;
        probe.forget();
        for index in 0..30 {
            std::fs::write(home.join(format!("Library/Caches/c{index}")), "x").unwrap();
            std::fs::write(home.join(format!("work/wt/target/o{index}")), "x").unwrap();
            std::fs::write(home.join(format!("note{index}.txt")), "x").unwrap();
        }
        probe.fence(&home).await;
        let unrelated = probe
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|got| got.path.starts_with(&home) && got.path != file)
            .count();
        assert_eq!(
            unrelated, 0,
            "親フォルダの下の関係ない書き込みの知らせが届いた"
        );
        // 見張っているファイルの書き換えには気づく
        let write = || std::fs::write(&file, "[user]").unwrap();
        ok(
            "見張っているファイルの書き換え",
            probe
                .step(&home, write, ".gitconfig", written, || true)
                .await,
        );
    }
}
