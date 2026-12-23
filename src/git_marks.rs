//! エクスプローラーとエディタに出す git の印（tanacode の `scm/useGitState.ts` の `gitMarks` と
//! `editor/diffDecorations.ts` の移植）。
//!
//! 作業フォルダの git の状態と、ブランチの基点からの変更を裏の糸で読みます。返すのは、
//! ファイル名の色（`FileMark`）・中に変更のあるフォルダ・ブランチで足した／変えたファイル（タブとツリーの印）・
//! エディタの行の印のための基点の中身です。画面に出している間だけ、`REFRESH` 秒ごとに読み直します。

use crate::{
    git::{self, BranchFile, ChangeKind, CodeTone, StatusEntry},
    theme,
};
use eframe::egui::{self, Color32};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// 画面に出している間に、描き直したとき状態を読み直す、いちばん短い間隔（秒。描き直しを頼む間隔ではない）。
/// ソース管理のタブと同じ。
const REFRESH: f64 = 3.0;

/// 変更の種類の記号の色合いを、画面の色にします（ソース管理の一覧・ツリー・タブで同じに塗る）。
pub(crate) fn tone_color(tone: CodeTone) -> Color32 {
    match tone {
        CodeTone::Ok => theme::OK,
        CodeTone::Danger => theme::DANGER,
        CodeTone::Warn => theme::WARN,
    }
}

/// エクスプローラーのファイル名の色にする、作業ツリーの git の状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileMark {
    Modified,
    Added,
    Untracked,
    Deleted,
    /// ぶつかっている（両方で変えた・両方で足した・両方で消した）。
    Conflict,
}

impl FileMark {
    /// すべての状態（画面の言葉をこの順に並べる）。
    pub(crate) const ALL: [Self; 5] = [
        Self::Modified,
        Self::Added,
        Self::Untracked,
        Self::Deleted,
        Self::Conflict,
    ];

    /// `ALL` の中の位置。
    pub(crate) fn index(self) -> usize {
        self as usize
    }

    /// 乗せたときに出す言葉の、ロケールの文言の ID。
    pub(crate) fn text_key(self) -> &'static str {
        match self {
            Self::Modified => "explorer_git_modified",
            Self::Added => "explorer_git_added",
            Self::Untracked => "explorer_git_untracked",
            Self::Deleted => "explorer_git_deleted",
            Self::Conflict => "explorer_git_conflict",
        }
    }

    /// `git status --porcelain` の 2 文字から決めます。
    pub(crate) fn of(entry: &StatusEntry) -> Self {
        let pair = (entry.index, entry.worktree);
        if entry.index == 'U' || entry.worktree == 'U' || pair == ('A', 'A') || pair == ('D', 'D') {
            Self::Conflict
        } else if entry.index == '?' {
            Self::Untracked
        } else if entry.index == 'D' || entry.worktree == 'D' {
            Self::Deleted
        } else if entry.index == 'A' {
            Self::Added
        } else {
            Self::Modified
        }
    }

    pub(crate) fn tone(self) -> CodeTone {
        match self {
            Self::Modified => CodeTone::Warn,
            Self::Added | Self::Untracked => CodeTone::Ok,
            Self::Deleted | Self::Conflict => CodeTone::Danger,
        }
    }

    pub(crate) fn color(self) -> Color32 {
        tone_color(self.tone())
    }
}

/// ブランチで変えたファイルの印（ツリーの右の字とタブの点）の色。
pub(crate) fn change_color(kind: ChangeKind) -> Color32 {
    tone_color(CodeTone::of(kind.code()))
}

/// 読んだ状態（パスはどれも絶対パス）。
#[derive(Clone, Debug, Default, PartialEq)]
struct Snapshot {
    /// 作業ツリーの状態（ファイル名の色）。
    files: HashMap<PathBuf, FileMark>,
    /// 中に作業ツリーの変更があるフォルダ（見ているフォルダそのものは含めない）。
    dirs: HashSet<PathBuf>,
    /// ブランチの基点から変えたファイル。
    branch: HashMap<PathBuf, ChangeKind>,
    /// ブランチの基点（コミットの ID）。基点が無ければ `None`。
    merge_base: Option<String>,
    /// ブランチで名前を変えたファイル（今の名前 → 基点での名前。見ているフォルダからの相対パス）。
    renamed: HashMap<PathBuf, String>,
}

impl Snapshot {
    fn build(
        root: &Path,
        entries: &[StatusEntry],
        merge_base: Option<String>,
        branch_files: &[BranchFile],
    ) -> Self {
        let mut snapshot = Self {
            merge_base,
            ..Self::default()
        };
        for entry in entries {
            let path = root.join(&entry.path);
            let mut dir = path.parent();
            while let Some(parent) = dir {
                if parent == root
                    || !parent.starts_with(root)
                    || !snapshot.dirs.insert(parent.into())
                {
                    break;
                }
                dir = parent.parent();
            }
            snapshot.files.insert(path, FileMark::of(entry));
        }
        for file in branch_files {
            snapshot.branch.insert(root.join(&file.path), file.kind);
        }
        snapshot
    }
}

/// 基点の中身を読んでいるところか、読んだもの（基点に無いファイルなら空の文字）。
#[derive(Clone)]
enum Baseline {
    Loading,
    Ready(Arc<str>),
}

/// 裏の糸から返るもの。
enum Done {
    Snapshot(PathBuf, Snapshot),
    /// 見ているフォルダ・基点・ファイル・中身。
    Baseline(PathBuf, String, PathBuf, Arc<str>),
}

type Slot = Arc<Mutex<Vec<Done>>>;

#[derive(Default)]
pub(crate) struct GitMarks {
    root: Option<PathBuf>,
    snapshot: Snapshot,
    loading: bool,
    loaded_at: Option<f64>,
    /// 基点の中身（いまの基点のものだけ。基点が変われば捨てる）。
    baselines: HashMap<PathBuf, Baseline>,
    slot: Slot,
    /// 裏で読んでいる糸（テストだけ。読み終えた所が別の糸から頼むすぐの描き直しが、テストの測るフレームに入らないよう、
    /// 測る前に終わりを待つ。`join`）。
    #[cfg(test)]
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl GitMarks {
    fn spawn(&self, ctx: &egui::Context, work: impl FnOnce() -> Done + Send + 'static) {
        let slot = self.slot.clone();
        let ctx = ctx.clone();
        let _thread = std::thread::spawn(move || {
            let done = work();
            slot.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(done);
            ctx.request_repaint();
        });
        #[cfg(test)]
        self.threads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(_thread);
    }

    /// 裏で読んでいる糸が全部終わるまで待ち、待った糸の数を返す（テストだけ。読み終えた物は次のフレームで受け取る）。
    #[cfg(test)]
    pub(crate) fn join(&self) -> usize {
        let threads = std::mem::take(
            &mut *self
                .threads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let count = threads.len();
        for thread in threads {
            thread.join().expect("git の印を読む糸が落ちた");
        }
        count
    }

    /// 見るフォルダを合わせ、読み終えたものを受け取り、間隔が空いていれば読み直します。
    /// エクスプローラーかエディタを出しているフレームで呼びます。
    pub(crate) fn poll(&mut self, ctx: &egui::Context, root: Option<&Path>, now: f64) {
        if self.root.as_deref() != root {
            self.root = root.map(Path::to_path_buf);
            self.snapshot = Snapshot::default();
            self.baselines.clear();
            self.loading = false;
            self.loaded_at = None;
        }
        let done: Vec<Done> = std::mem::take(
            &mut *self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for done in done {
            // 読み直しの間隔は、読み終えて受け取った時刻から数える（読み始めた時刻から数えると、git が遅い作業フォルダでは、
            // 読み終えた途端に次を読み始め、描き直すたびに git を続けて動かす）
            if self.receive(done) {
                self.loaded_at = Some(now);
            }
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        let due = self.loaded_at.is_none_or(|at| now - at >= REFRESH);
        // 窓が隠れている（しまった・ほかの窓の後ろに隠れた）間は読み直さない（tanacode と同じ）。
        let hidden = ctx.input(|input| {
            let viewport = input.viewport();
            viewport.minimized == Some(true) || viewport.occluded == Some(true)
        });
        if !self.loading && due && !hidden {
            // 読んでいる間は読み始めない（`loading`）。間隔は受け取ったときに数え直す
            self.loading = true;
            self.spawn(ctx, move || {
                let entries = git::status(&root).unwrap_or_default();
                let info = git::repo_info(&root);
                let base = git::branch_base(&root, &info);
                let files = base
                    .as_ref()
                    .map(|base| git::branch_files(&root, &base.merge_base))
                    .unwrap_or_default();
                let renames = base
                    .as_ref()
                    .map(|base| git::branch_renames(&root, &base.merge_base))
                    .unwrap_or_default();
                let mut snapshot =
                    Snapshot::build(&root, &entries, base.map(|base| base.merge_base), &files);
                snapshot.renamed = renames
                    .into_iter()
                    .map(|(to, from)| (root.join(to), from))
                    .collect();
                Done::Snapshot(root, snapshot)
            });
        }
        // 間を見て読み直すのは、描き直したときだけ（見回りの描き直しは頼まない）。ファイルが変わるのは、たいてい
        // エージェントの出来事・エディタ・ターミナルの出力・窓に戻ったときで、どれも画面を起こすので、そのときに読み直す。
        // 何も起きないときは、画面の見直し（`SYNC_TICK`）で読み直す。
    }

    /// 読み終えた物を受け取る。いま見ているフォルダの様子を受け取ったら真（読み直しの間隔を数え直す）。
    fn receive(&mut self, done: Done) -> bool {
        match done {
            Done::Snapshot(root, snapshot) => {
                if self.root.as_ref() != Some(&root) {
                    return false;
                }
                self.loading = false;
                if snapshot.merge_base != self.snapshot.merge_base {
                    self.baselines.clear();
                }
                self.snapshot = snapshot;
                true
            }
            Done::Baseline(root, merge_base, path, text) => {
                if self.root.as_ref() == Some(&root)
                    && self.snapshot.merge_base.as_deref() == Some(merge_base.as_str())
                {
                    self.baselines.insert(path, Baseline::Ready(text));
                }
                false
            }
        }
    }

    /// 決まった状態を入れ、git を読みにいかないようにします（画面の写真で、git を動かさずに印を見せるため）。
    /// `baselines` は、ブランチで変えたファイルの基点での中身（見ているフォルダからの相対パスと中身）です。
    #[cfg(test)]
    pub(crate) fn fixed_for_test(
        root: &Path,
        entries: &[StatusEntry],
        branch_files: &[BranchFile],
        baselines: &[(&str, &str)],
    ) -> Self {
        Self {
            root: Some(root.to_path_buf()),
            snapshot: Snapshot::build(root, entries, Some("0000".into()), branch_files),
            // 読んでいる途中の扱いにして、読み直しを始めない。
            loading: true,
            loaded_at: Some(0.0),
            baselines: baselines
                .iter()
                .map(|(path, text)| (root.join(path), Baseline::Ready(Arc::from(*text))))
                .collect(),
            slot: Slot::default(),
            threads: Mutex::default(),
        }
    }

    /// ファイル名の色にする状態。
    pub(crate) fn file(&self, path: &Path) -> Option<FileMark> {
        self.snapshot.files.get(path).copied()
    }

    /// 中に作業ツリーの変更があるフォルダか。
    pub(crate) fn has_changes_inside(&self, dir: &Path) -> bool {
        self.snapshot.dirs.contains(dir)
    }

    /// ブランチの基点から足した・変えたファイルか（消したファイルは開けないので印を出さない）。
    pub(crate) fn branch_change(&self, path: &Path) -> Option<ChangeKind> {
        self.snapshot
            .branch
            .get(path)
            .copied()
            .filter(|kind| *kind != ChangeKind::Deleted)
    }

    /// エディタの行の印に使う、基点での中身。ブランチで変えていないファイルは `None`。
    /// 足したファイルは空の中身で、変えたファイルはまだ読んでいなければ裏で読み始めて `None` を返します。
    pub(crate) fn baseline(&mut self, ctx: &egui::Context, path: &Path) -> Option<Arc<str>> {
        let kind = self.branch_change(path)?;
        // 名前を変えたファイルは、基点での元の名前の中身と比べる（全部「足した」にしない）。
        let renamed_from = self.snapshot.renamed.get(path).cloned();
        if kind == ChangeKind::Added && renamed_from.is_none() {
            return Some(Arc::from(""));
        }
        if let Some(baseline) = self.baselines.get(path) {
            return match baseline {
                Baseline::Ready(text) => Some(text.clone()),
                Baseline::Loading => None,
            };
        }
        let root = self.root.clone()?;
        let merge_base = self.snapshot.merge_base.clone()?;
        let relative = match renamed_from {
            Some(from) => from,
            None => path
                .strip_prefix(&root)
                .ok()?
                .to_string_lossy()
                .into_owned(),
        };
        self.baselines.insert(path.to_path_buf(), Baseline::Loading);
        let path = path.to_path_buf();
        self.spawn(ctx, move || {
            let text = git::show_at(&root, &merge_base, &relative).unwrap_or_default();
            Done::Baseline(root, merge_base, path, Arc::from(text))
        });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 読み直しの間隔は_読み終えて受け取った時刻から数える() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut marks = GitMarks::default();
        // 0 秒に読み始め、読み終えた物を 10 秒に受け取る（git が遅い作業フォルダ）
        marks.poll(&ctx, Some(dir.path()), 0.0);
        assert_eq!(marks.join(), 1, "はじめに読む");
        marks.poll(&ctx, Some(dir.path()), 10.0);
        assert_eq!(
            marks.join(),
            0,
            "受け取った途端に読み直さない（読み始めてからは 3 秒たっている）"
        );
        // 受け取ってから間隔がたつまでは読み直さず、たったら読み直す
        marks.poll(&ctx, Some(dir.path()), 10.0 + REFRESH - 0.5);
        assert_eq!(marks.join(), 0);
        marks.poll(&ctx, Some(dir.path()), 10.0 + REFRESH);
        assert_eq!(marks.join(), 1);
    }

    fn entry(path: &str, index: char, worktree: char) -> StatusEntry {
        StatusEntry {
            path: path.into(),
            from: None,
            index,
            worktree,
        }
    }

    #[test]
    fn 作業ツリーの状態からファイル名の色を決める() {
        assert_eq!(FileMark::of(&entry("a", ' ', 'M')), FileMark::Modified);
        assert_eq!(FileMark::of(&entry("a", 'M', ' ')), FileMark::Modified);
        assert_eq!(FileMark::of(&entry("a", 'R', ' ')), FileMark::Modified);
        assert_eq!(FileMark::of(&entry("a", 'A', ' ')), FileMark::Added);
        assert_eq!(FileMark::of(&entry("a", 'A', 'M')), FileMark::Added);
        assert_eq!(FileMark::of(&entry("a", '?', '?')), FileMark::Untracked);
        assert_eq!(FileMark::of(&entry("a", ' ', 'D')), FileMark::Deleted);
        assert_eq!(FileMark::of(&entry("a", 'D', ' ')), FileMark::Deleted);
        assert_eq!(FileMark::of(&entry("a", 'U', 'U')), FileMark::Conflict);
        assert_eq!(FileMark::of(&entry("a", 'A', 'A')), FileMark::Conflict);
        assert_eq!(FileMark::of(&entry("a", 'D', 'D')), FileMark::Conflict);
        assert_eq!(FileMark::Modified.color(), theme::WARN);
        assert_eq!(FileMark::Untracked.color(), theme::OK);
        assert_eq!(FileMark::Conflict.color(), theme::DANGER);
        assert_eq!(change_color(ChangeKind::Added), theme::OK);
        assert_eq!(change_color(ChangeKind::Modified), theme::WARN);
        // 画面の言葉は ALL の順に並べるので、位置と順がそろっている
        for (index, mark) in FileMark::ALL.iter().enumerate() {
            assert_eq!(mark.index(), index);
        }
    }

    #[test]
    fn 変更のあるファイルの上のフォルダを集め_見ているフォルダは含めない() {
        let root = Path::new("/w");
        let snapshot = Snapshot::build(
            root,
            &[entry("src/ui/a.rs", ' ', 'M'), entry("top.txt", '?', '?')],
            Some("abcd".into()),
            &[BranchFile {
                path: "src/new.rs".into(),
                kind: ChangeKind::Added,
                added: 1,
                removed: 0,
                binary: false,
            }],
        );
        let dirs: HashSet<PathBuf> = ["/w/src", "/w/src/ui"].map(PathBuf::from).into();
        assert_eq!(snapshot.dirs, dirs);
        assert_eq!(
            snapshot.files.get(Path::new("/w/top.txt")),
            Some(&FileMark::Untracked)
        );
        assert_eq!(
            snapshot.branch.get(Path::new("/w/src/new.rs")),
            Some(&ChangeKind::Added)
        );
    }

    #[test]
    fn 足したファイルの基点は空で_変えていないファイルは印を出さない() {
        let ctx = egui::Context::default();
        let mut marks = GitMarks {
            root: Some("/w".into()),
            ..GitMarks::default()
        };
        marks.snapshot = Snapshot::build(
            Path::new("/w"),
            &[],
            Some("abcd".into()),
            &[
                BranchFile {
                    path: "new.rs".into(),
                    kind: ChangeKind::Added,
                    added: 1,
                    removed: 0,
                    binary: false,
                },
                BranchFile {
                    path: "gone.rs".into(),
                    kind: ChangeKind::Deleted,
                    added: 0,
                    removed: 1,
                    binary: false,
                },
            ],
        );
        assert_eq!(
            marks.baseline(&ctx, Path::new("/w/new.rs")).as_deref(),
            Some("")
        );
        assert_eq!(marks.baseline(&ctx, Path::new("/w/same.rs")), None);
        assert_eq!(marks.branch_change(Path::new("/w/gone.rs")), None);
        // 基点が変わったら、前の基点の中身は受け取らない
        marks.receive(Done::Baseline(
            "/w".into(),
            "ffff".into(),
            "/w/x.rs".into(),
            Arc::from("old"),
        ));
        assert!(marks.baselines.is_empty());

        // 名前を変えたファイル（足したもの）は空ではなく、元の名前の基点の中身と比べる
        marks
            .snapshot
            .renamed
            .insert("/w/new.rs".into(), "old.rs".to_owned());
        marks
            .baselines
            .insert("/w/new.rs".into(), Baseline::Ready(Arc::from("元の中身")));
        assert_eq!(
            marks.baseline(&ctx, Path::new("/w/new.rs")).as_deref(),
            Some("元の中身")
        );
    }
}
