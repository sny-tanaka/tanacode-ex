//! Claude Code が読み込む設定ファイルの一覧（tanacode の `claude-config.ts` の `loadedSettingsFiles` と同じ）。
//!
//! エクスプローラーの末尾に「Claude の設定ファイル」として、強い順（管理者 → プロジェクトの
//! `.claude/settings.local.json` → `.claude/settings.json` → ユーザー（設定のフォルダ）の `settings.json`）に、
//! あるものだけを並べます。押すとエディタで開きます。
//! tanacode の「登録した設定」（`--settings` で渡すファイル）は、tanacode-ex が `--settings` を使わないので無い。

use std::path::{Path, PathBuf};

/// 管理者の設定（macOS）。`managed-settings.json` と、`managed-settings.d` の `*.json`（名前の順）を Claude Code が読む
/// （tanacode が 2.1.314 で確かめた）。
pub(crate) const MANAGED_DIR: &str = "/Library/Application Support/ClaudeCode";

/// 一覧を読み直す間隔（秒）。設定ファイルは画面の外（Claude Code やほかのエディタ）でも作られるので、ときどき確かめる。
pub(crate) const RELOAD_SECS: f64 = 5.0;

/// 設定ファイルを探す場所（管理者のフォルダ・`CLAUDE_CONFIG_DIR`・ホーム）。アプリは本物の場所を使い、
/// テストでは一時フォルダに差し替えます（本物の `~/.claude` や管理者の設定を読まない）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Roots {
    pub managed: Option<PathBuf>,
    pub config_env: Option<std::ffi::OsString>,
    pub home: Option<PathBuf>,
}

impl Roots {
    /// アプリの場所。テストのビルドでは、どこも指さない（読むファイルが無い）。
    pub(crate) fn system() -> Self {
        if cfg!(test) {
            return Self {
                managed: None,
                config_env: None,
                home: None,
            };
        }
        Self {
            managed: Some(PathBuf::from(MANAGED_DIR)),
            config_env: std::env::var_os("CLAUDE_CONFIG_DIR"),
            home: std::env::var_os("HOME").map(PathBuf::from),
        }
    }

    /// 接続の設定のフォルダの入力（`ConnectionProfile::claude_dir`）から、ユーザーの設定のフォルダを決めます。
    /// 入力は CLI に `CLAUDE_CONFIG_DIR` を渡す側と同じ `provider::claude_dir` で読みます（前後の空白・`~/`・
    /// 相対パスの扱いの正本）。読めない入力は、CLI の側と同じく決めていないものとして扱います。
    pub(crate) fn user_dir(&self, claude_dir: &str) -> Option<PathBuf> {
        let configured = crate::provider::claude_dir(claude_dir).ok().flatten();
        user_dir(configured, self.config_env.clone(), self.home.clone())
    }
}

/// 設定ファイルの段（強い順）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// 管理者（`managed-settings.json`・`managed-settings.d/*.json`）。
    Managed,
    /// プロジェクトの、手元だけの設定（`.claude/settings.local.json`）。
    Local,
    /// プロジェクトの設定（`.claude/settings.json`）。
    Project,
    /// ユーザーの設定（設定のフォルダの `settings.json`）。
    User,
}

impl Scope {
    /// 段の順（強い順）。文言の並びもこの順。
    pub(crate) const ALL: [Self; 4] = [Self::Managed, Self::Local, Self::Project, Self::User];

    /// `ALL` の中の位置（文言の配列の添え字）。並びの正本は `ALL` だけ。
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|scope| *scope == self)
            .expect("Scope::ALL にすべての段がある（テストで確かめる）")
    }

    /// 行の右に出す、段の名前の文言のキー。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Managed => "claude_settings_scope_managed",
            Self::Local => "claude_settings_scope_local",
            Self::Project => "claude_settings_scope_project",
            Self::User => "claude_settings_scope_user",
        }
    }
}

/// 1 つの設定ファイル。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SettingsFile {
    /// 絶対パス。
    pub path: PathBuf,
    pub scope: Scope,
}

/// ユーザーの設定のフォルダ。接続に設定のフォルダを決めていればそれ、無ければ `CLAUDE_CONFIG_DIR`、
/// それも無ければホームの `.claude`（Claude Code と同じ）。どれも分からなければ `None`。
/// `claude_dir` は `provider::claude_dir` で読んだもの。
fn user_dir(
    claude_dir: Option<PathBuf>,
    env: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(dir) = claude_dir {
        return Some(dir);
    }
    if let Some(dir) = env.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|home| !home.as_os_str().is_empty())
        .map(|home| home.join(".claude"))
}

/// 管理者の設定の続きのファイル（`*.json`）を置くフォルダ。
pub(crate) const MANAGED_DROP_IN: &str = "managed-settings.d";

/// 管理者の設定のフォルダの、設定ファイル（`managed-settings.json` と、`managed-settings.d` の `*.json`）。
/// `managed-settings.json` は、無くても入ります。
pub(crate) fn managed_files(managed_dir: &Path) -> Vec<PathBuf> {
    let mut files = vec![managed_dir.join("managed-settings.json")];
    files.extend(json_files_in(&managed_dir.join(MANAGED_DROP_IN)));
    files
}

/// Claude Code が `.claude/settings.local.json` を読むフォルダ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalFolders {
    /// 強い順。
    pub folders: Vec<PathBuf>,
    /// 全部を確かめられたか。worktree の元の場所が分からなければ偽。
    pub complete: bool,
}

/// フォルダ `workspace` で動く Claude Code が `.claude/settings.local.json` を読むフォルダ。リポジトリのルート（worktree なら
/// 元のチェックアウトのルート）と、起動したフォルダです（公式の文書の 2.1.211 以降の決まりと、2.1.356 で確認）。
/// `.claude/settings.json` は起動したフォルダの物だけを読みます。
pub(crate) fn local_folders(workspace: &Path) -> LocalFolders {
    use crate::runtime::{MainWorktree, trace_main_worktree};
    let here = workspace.to_path_buf();
    let real = std::fs::canonicalize(workspace).unwrap_or_else(|_| here.clone());
    let top = real
        .ancestors()
        .find(|folder| folder.join(".git").symlink_metadata().is_ok());
    let Some(top) = top else {
        return LocalFolders {
            folders: vec![here],
            complete: true,
        };
    };
    let (root, complete) = match trace_main_worktree(top) {
        Ok(MainWorktree::Found(main)) => (main, true),
        Ok(MainWorktree::Itself) => (top.to_path_buf(), true),
        Ok(MainWorktree::Unknown) | Err(_) => (top.to_path_buf(), false),
    };
    let same = std::fs::canonicalize(&root).is_ok_and(|root| root == real);
    LocalFolders {
        folders: if same { vec![here] } else { vec![root, here] },
        complete,
    }
}

/// フォルダ `workspace` で動く Claude Code が読む設定ファイルのうち、あるものを強い順に返します。
/// 同じファイルが 2 つの段に当たるとき（ワークスペースがホームのときなど）は、強いほうに 1 つだけ出します。
/// `managed_dir` は管理者の設定のフォルダ（本物は `MANAGED_DIR`。`None` なら探さない）。
pub(crate) fn loaded_files(
    workspace: &Path,
    user_dir: Option<&Path>,
    managed_dir: Option<&Path>,
) -> Vec<SettingsFile> {
    let mut candidates = Vec::new();
    if let Some(managed_dir) = managed_dir {
        candidates.extend(
            managed_files(managed_dir)
                .into_iter()
                .map(|path| SettingsFile {
                    path,
                    scope: Scope::Managed,
                }),
        );
    }
    let claude = workspace.join(".claude");
    for folder in local_folders(workspace).folders {
        candidates.push(SettingsFile {
            path: folder.join(".claude/settings.local.json"),
            scope: Scope::Local,
        });
    }
    candidates.push(SettingsFile {
        path: claude.join("settings.json"),
        scope: Scope::Project,
    });
    if let Some(dir) = user_dir {
        candidates.push(SettingsFile {
            path: dir.join("settings.json"),
            scope: Scope::User,
        });
    }
    let mut files: Vec<SettingsFile> = Vec::new();
    for file in candidates {
        if file.path.is_file() && !files.iter().any(|shown| shown.path == file.path) {
            files.push(file);
        }
    }
    files
}

/// どこの設定ファイルを読んだか（ワークスペースと、ユーザーの設定のフォルダ）。変われば読み直す。
pub(crate) type Place = (PathBuf, Option<PathBuf>);

/// 設定ファイルの一覧の覚え。ファイルの有る無しは画面の糸の外で読み（ネットワークのドライブで画面を止めない）、
/// 届くまでは前の一覧を出します（場所が変わったときは空）。
#[derive(Default)]
pub(crate) struct Loader {
    /// 今の一覧を読んだ場所と時刻（画面の時計）。
    loaded: Option<(Place, f64)>,
    files: Vec<SettingsFile>,
    /// 読んでいる最中の場所と、結果の受け口。
    pending: Option<(Place, std::sync::mpsc::Receiver<Vec<SettingsFile>>)>,
}

impl Loader {
    /// 場所 `place` の一覧を返します。読んでから `RELOAD_SECS` たったか、場所が変わったか、`forget` のあとなら、
    /// `start` で読み始めます（読んでいる最中は重ねない）。`start` は裏で `loaded_files` を読み、受け口を返します。
    pub(crate) fn files(
        &mut self,
        place: Place,
        now: f64,
        start: impl FnOnce(Place) -> std::sync::mpsc::Receiver<Vec<SettingsFile>>,
    ) -> &[SettingsFile] {
        if let Some((pending_place, receiver)) = &self.pending {
            match receiver.try_recv() {
                Ok(files) => {
                    self.loaded = Some((pending_place.clone(), now));
                    self.files = files;
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let same_place = self
            .loaded
            .as_ref()
            .is_some_and(|(loaded, _)| *loaded == place);
        if !same_place {
            // 別の場所の一覧は出さない（読み終わるまで空）。
            self.files.clear();
        }
        let stale = self
            .loaded
            .as_ref()
            .is_none_or(|(loaded, at)| *loaded != place || now - at >= RELOAD_SECS);
        let reading = self
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| *pending == place);
        if stale && !reading {
            self.pending = Some((place.clone(), start(place)));
        }
        &self.files
    }

    /// 覚えを捨て、次に `files` を呼んだときに読み直させます（エクスプローラーの「読み直す」）。今の一覧は届くまで残します。
    pub(crate) fn forget(&mut self) {
        if let Some((_, at)) = &mut self.loaded {
            *at = f64::NEG_INFINITY;
        }
    }
}

/// フォルダの中の `*.json`（隠しファイルを除く。名前の順）。読めなければ空。
fn json_files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json") && !name.starts_with('.'))
        .collect();
    names.sort();
    names.into_iter().map(|name| dir.join(name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}").unwrap();
    }

    #[test]
    fn あるものだけを強い順に並べる() {
        let dir = tempfile::tempdir().unwrap();
        let managed = dir.path().join("managed");
        let workspace = dir.path().join("work");
        let user = dir.path().join("home/.claude");
        write(&managed.join("managed-settings.json"));
        write(&managed.join("managed-settings.d/20-b.json"));
        write(&managed.join("managed-settings.d/10-a.json"));
        // 隠しファイルと json でないものは読まない
        write(&managed.join("managed-settings.d/.hidden.json"));
        write(&managed.join("managed-settings.d/notes.txt"));
        write(&workspace.join(".claude/settings.json"));
        write(&user.join("settings.json"));
        // 無いファイル（settings.local.json）は出さない
        let files = loaded_files(&workspace, Some(&user), Some(&managed));
        let got: Vec<(PathBuf, Scope)> = files.into_iter().map(|f| (f.path, f.scope)).collect();
        assert_eq!(
            got,
            vec![
                (managed.join("managed-settings.json"), Scope::Managed),
                (managed.join("managed-settings.d/10-a.json"), Scope::Managed),
                (managed.join("managed-settings.d/20-b.json"), Scope::Managed),
                (workspace.join(".claude/settings.json"), Scope::Project),
                (user.join("settings.json"), Scope::User),
            ]
        );
    }

    #[test]
    fn 同じファイルは強いほうに1つだけ出す() {
        let dir = tempfile::tempdir().unwrap();
        // ワークスペースがホームで、ユーザーの設定のフォルダがその .claude のとき
        let home = dir.path().join("home");
        write(&home.join(".claude/settings.json"));
        let files = loaded_files(&home, Some(&home.join(".claude")), None);
        assert_eq!(
            files,
            vec![SettingsFile {
                path: home.join(".claude/settings.json"),
                scope: Scope::Project,
            }]
        );
    }

    /// 元のチェックアウトのルート・サブフォルダ・worktree・worktree のサブフォルダのどこで起動しても、CLI が読む物を並べる。
    #[test]
    fn local_の設定はリポジトリのルートと元のチェックアウトの物も読む() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("repo");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        crate::worktree::tests::init_repo(&root);
        let tree = root.parent().unwrap().join("tree");
        crate::git::user(
            &root,
            &["worktree", "add", "-q", &tree.to_string_lossy()],
            None,
        )
        .unwrap();
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        for folder in [&root, &root.join("sub"), &tree] {
            write(&folder.join(".claude/settings.json"));
            write(&folder.join(".claude/settings.local.json"));
        }
        let read = |workspace: &Path| -> Vec<PathBuf> {
            loaded_files(workspace, None, None)
                .into_iter()
                .map(|file| file.path)
                .collect()
        };
        let local = |folder: &Path| folder.join(".claude/settings.local.json");
        let project = |folder: &Path| folder.join(".claude/settings.json");
        assert_eq!(read(&root), [local(&root), project(&root)]);
        // ルートの `settings.json` は読まない。
        let sub = root.join("sub");
        assert_eq!(read(&sub), [local(&root), local(&sub), project(&sub)]);
        assert_eq!(read(&root.join("sub/deep")), [local(&root)]);
        assert_eq!(read(&tree), [local(&root), local(&tree), project(&tree)]);
        assert_eq!(read(&tree.join("sub")), [local(&root)]);
        assert!(local_folders(&tree).complete);
        // 元の場所が分からない worktree。
        std::fs::write(tree.join(".git"), "gitdir: /nowhere/x\n").unwrap();
        assert!(!local_folders(&tree).complete);
    }

    #[test]
    fn フォルダが無ければ空で_フォルダはファイルとして出さない() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".claude/settings.json")).unwrap();
        assert!(loaded_files(dir.path(), None, Some(&dir.path().join("none"))).is_empty());
    }

    #[test]
    fn テストのビルドの場所はどこも指さない() {
        let roots = Roots::system();
        assert_eq!(roots.managed, None);
        assert_eq!(roots.user_dir(""), None);
        // 接続に設定のフォルダを決めていれば、それを使う
        assert_eq!(
            roots.user_dir("/tmp/claude-work"),
            Some(PathBuf::from("/tmp/claude-work"))
        );
    }

    #[test]
    fn ユーザーの設定のフォルダは接続_環境変数_ホームの順に決める() {
        let roots = |config_env: Option<&str>| Roots {
            managed: None,
            config_env: config_env.map(Into::into),
            home: Some(PathBuf::from("/Users/me")),
        };
        assert_eq!(
            roots(Some("/env")).user_dir("/work/claude"),
            Some(PathBuf::from("/work/claude"))
        );
        assert_eq!(
            roots(Some("/env")).user_dir(""),
            Some(PathBuf::from("/env"))
        );
        assert_eq!(
            roots(Some("")).user_dir(""),
            Some(PathBuf::from("/Users/me/.claude"))
        );
        let nowhere = Roots {
            managed: None,
            config_env: None,
            home: None,
        };
        assert_eq!(nowhere.user_dir(""), None);
    }

    #[test]
    fn 接続の設定のフォルダは_cliに渡す側と同じ読み方をする() {
        let roots = Roots {
            managed: None,
            config_env: None,
            home: Some(PathBuf::from("/Users/me")),
        };
        // 前後の空白と、末尾の / は CLI に渡すときと同じく落とす
        for input in ["  /work/claude  ", "/work/claude/"] {
            assert_eq!(
                roots.user_dir(input),
                crate::provider::claude_dir(input).unwrap(),
                "{input}"
            );
            assert_eq!(roots.user_dir(input), Some(PathBuf::from("/work/claude")));
        }
        // ~/ は CLI に渡す側と同じくホームから
        assert_eq!(
            roots.user_dir("~/.claude-work"),
            crate::provider::claude_dir("~/.claude-work").unwrap()
        );
        // 読めない相対パスは、CLI の側と同じく決めていないもの（環境とホームから決める）
        assert_eq!(
            roots.user_dir("relative/dir"),
            Some(PathBuf::from("/Users/me/.claude"))
        );
    }

    /// 読み始めた回数を数え、すぐに `files` を返す読み手。
    fn reader(
        count: &std::cell::Cell<usize>,
        files: Vec<SettingsFile>,
    ) -> impl FnOnce(Place) -> std::sync::mpsc::Receiver<Vec<SettingsFile>> + '_ {
        move |_| {
            count.set(count.get() + 1);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(files).unwrap();
            rx
        }
    }

    fn file(path: &str, scope: Scope) -> SettingsFile {
        SettingsFile {
            path: PathBuf::from(path),
            scope,
        }
    }

    #[test]
    fn 読み手は裏で読み_届くまで前の一覧を出し_5秒たつか場所が変わったら読み直す() {
        let mut loader = Loader::default();
        let count = std::cell::Cell::new(0);
        let place = (PathBuf::from("/work"), None);
        let first = vec![file("/work/.claude/settings.json", Scope::Project)];
        // 最初は読み始めるだけで、まだ空
        assert!(
            loader
                .files(place.clone(), 0.0, reader(&count, first.clone()))
                .is_empty()
        );
        assert_eq!(count.get(), 1);
        // 届いたら出す。5 秒たつまでは読み直さない
        assert_eq!(
            loader.files(place.clone(), 1.0, reader(&count, vec![])),
            first
        );
        assert_eq!(
            loader.files(place.clone(), 4.0, reader(&count, vec![])),
            first
        );
        assert_eq!(count.get(), 1);
        // 5 秒たったら読み直し、届くまでは前の一覧を出す
        assert_eq!(
            loader.files(place.clone(), 1.0 + RELOAD_SECS, reader(&count, vec![])),
            first
        );
        assert_eq!(count.get(), 2);
        assert!(
            loader
                .files(place.clone(), 7.0, reader(&count, vec![]))
                .is_empty()
        );
        // ワークスペースが変わったら、前の場所の一覧は出さずに読み直す
        let other = (PathBuf::from("/other"), None);
        let second = vec![file("/other/.claude/settings.local.json", Scope::Local)];
        assert!(
            loader
                .files(other.clone(), 8.0, reader(&count, second.clone()))
                .is_empty()
        );
        assert_eq!(count.get(), 3);
        assert_eq!(
            loader.files(other.clone(), 8.5, reader(&count, vec![])),
            second
        );
        // ユーザーの設定のフォルダが変わったときも読み直す
        let user = (PathBuf::from("/other"), Some(PathBuf::from("/claude-work")));
        loader.files(user, 9.0, reader(&count, vec![]));
        assert_eq!(count.get(), 4);
    }

    #[test]
    fn 読んでいる最中は重ねて読み始めない() {
        let mut loader = Loader::default();
        let count = std::cell::Cell::new(0);
        let place = (PathBuf::from("/work"), None);
        // 結果をまだ返さない読み手（送り口を持ったまま）
        let (tx, rx) = std::sync::mpsc::channel();
        let mut rx = Some(rx);
        loader.files(place.clone(), 0.0, |_| {
            count.set(count.get() + 1);
            rx.take().unwrap()
        });
        loader.files(place.clone(), RELOAD_SECS * 2.0, reader(&count, vec![]));
        assert_eq!(count.get(), 1);
        tx.send(vec![file("/work/.claude/settings.json", Scope::Project)])
            .unwrap();
        assert_eq!(
            loader
                .files(place, RELOAD_SECS * 2.0, reader(&count, vec![]))
                .len(),
            1
        );
    }

    #[test]
    fn 読み直すで覚えを捨てると_5秒たたなくても読み直す() {
        let mut loader = Loader::default();
        let count = std::cell::Cell::new(0);
        let place = (PathBuf::from("/work"), None);
        let first = vec![file("/work/.claude/settings.json", Scope::Project)];
        loader.files(place.clone(), 0.0, reader(&count, first.clone()));
        loader.files(place.clone(), 0.5, reader(&count, vec![]));
        loader.forget();
        // 捨てても、届くまでは前の一覧を出す
        assert_eq!(
            loader.files(place.clone(), 1.0, reader(&count, vec![])),
            first
        );
        assert_eq!(count.get(), 2);
        assert!(loader.files(place, 1.5, reader(&count, vec![])).is_empty());
    }

    #[test]
    fn 段の添え字はallの順で_すべての段がallにある() {
        // 段を足すと、この match がコンパイルで止まる。足した段は ALL にも足すこと。
        let listed = |scope: Scope| match scope {
            Scope::Managed | Scope::Local | Scope::Project | Scope::User => {
                Scope::ALL.contains(&scope)
            }
        };
        for scope in [Scope::Managed, Scope::Local, Scope::Project, Scope::User] {
            assert!(listed(scope), "{scope:?}");
        }
        for (index, scope) in Scope::ALL.iter().enumerate() {
            assert_eq!(scope.index(), index);
        }
    }
}
