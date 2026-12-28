//! エージェント専用の作業場所（`git worktree`）。
//!
//! エージェントの作業を、チャンネルマスター（もとのリポジトリ）の作業ツリーから隔てるために使います。
//! worktree はエージェント個人の持ち物で、エージェントの作業フォルダになります。
//! worktree はリポジトリの中の `.tanacode/worktrees/{名前}` に作り、`.git/info/exclude` に足して
//! エクスプローラーや検索、`git status` に出ないようにします。ブランチは `tanacode/{名前}` です。
//! git の操作は CLI（`git`）を呼びます。worktree を片付ける（`remove`）ときは、未コミットの変更を捨てずに控え
//! （`refs/tanacode/backup/{名前}`）に残し、手元にしか無いコミットのあるブランチは残します（作業を失わないため）。

use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// worktree を置く、リポジトリの中の場所。
pub(crate) const WORKTREES_DIR: &str = ".tanacode/worktrees";
const EXCLUDE_LINE: &str = "/.tanacode/worktrees/";

/// できた worktree。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Worktree {
    pub path: PathBuf,
    pub branch: String,
    /// 作ったもとのリポジトリの最上位（`node_modules` を写すもと）。
    pub root: PathBuf,
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::from(crate::git::command())
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true)
        .output()
        .await
        .context("git を起動できません")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} が失敗しました: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `path` を含む git リポジトリの最上位。git の管理下でなければ `None`。
pub(crate) async fn repo_root(path: &Path) -> Option<PathBuf> {
    git(path, &["rev-parse", "--show-toplevel"])
        .await
        .ok()
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}

/// worktree とブランチの名前に使えるよう、英小文字・数字・ハイフンだけにします。
pub(crate) fn slug(name: &str) -> String {
    let mut slug = String::new();
    for char in name.chars() {
        if char.is_ascii_alphanumeric() {
            slug.push(char.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    slug.chars().take(40).collect::<String>()
}

/// worktree のフォルダ名から、そのブランチの名前を作ります（`create` と、`delegation_facts::is_agent_worktree` の
/// 確かめの正本）。
pub(crate) fn branch_name(name: &str) -> String {
    format!("{BRANCH_PREFIX}{name}")
}

/// `path` を含む、置き場（`WORKTREES_DIR`）の中の worktree の最上位。置き場の中でなければ `None`。
pub(crate) fn containing(path: &Path) -> Option<PathBuf> {
    let found = path.ancestors().find(|path| {
        path.parent()
            .is_some_and(|parent| parent.ends_with(WORKTREES_DIR))
    });
    found.map(Path::to_path_buf)
}

/// 置き場の中の worktree `path` の、もとのリポジトリの最上位。
pub(crate) fn root_of(path: &Path) -> Option<PathBuf> {
    // worktree のフォルダから最上位までの段の数（`{最上位}/.tanacode/worktrees/{名前}`）。
    let up = Path::new(WORKTREES_DIR).components().count() + 1;
    containing(path)?.ancestors().nth(up).map(Path::to_path_buf)
}

/// リポジトリ `root` の今のコミットに、最上位から見て `inner` のフォルダがあるか（最上位そのものなら真）。
pub(crate) async fn tracks(root: &Path, inner: &Path) -> bool {
    if inner.as_os_str().is_empty() {
        return true;
    }
    let object = format!("HEAD:{}", inner.to_string_lossy());
    git(root, &["cat-file", "-e", &object]).await.is_ok()
}

/// `create` と同じですが、`name` のブランチかフォルダが残っていれば、番号を付けた空いている名前で作ります。
pub(crate) async fn create_unused(repo: &Path, name: &str) -> Result<Worktree> {
    const MAX_TRIES: usize = 20;
    let root = repo_root(repo)
        .await
        .ok_or_else(|| anyhow!("git リポジトリではありません: {}", repo.display()))?;
    // 番号を付けても `slug` の長さの上限で切れないよう、先に短くする。
    let base: String = slug(name).chars().take(36).collect();
    for n in 1..=MAX_TRIES {
        let name = if n == 1 {
            slug(name)
        } else {
            format!("{base}-{n}")
        };
        let reference = format!("refs/heads/{}", branch_name(&name));
        let taken = root.join(WORKTREES_DIR).join(&name).exists()
            || git(&root, &["show-ref", "--verify", "--quiet", &reference])
                .await
                .is_ok();
        if !taken {
            return create(&root, &name).await;
        }
    }
    bail!("worktree の空いている名前がありません: {name}")
}

/// `repo` の今のコミット（HEAD）から、新しいブランチの worktree を作ります。
/// `name` は worktree のフォルダ名とブランチ名の元（エージェントの名前など）。
pub(crate) async fn create(repo: &Path, name: &str) -> Result<Worktree> {
    let name = slug(name);
    if name.is_empty() {
        return Err(anyhow!("worktree の名前が空です"));
    }
    let root = repo_root(repo)
        .await
        .ok_or_else(|| anyhow!("git リポジトリではありません: {}", repo.display()))?;
    exclude_worktrees(&root).await?;
    let path = root.join(WORKTREES_DIR).join(&name);
    let branch = branch_name(&name);
    let path_text = path.to_string_lossy().into_owned();
    git(
        &root,
        &["worktree", "add", "-b", &branch, &path_text, "HEAD"],
    )
    .await?;
    Ok(Worktree { path, branch, root })
}

/// worktree の置き場を、リポジトリの除外の設定（`.git/info/exclude`、どの worktree からも共通）に足します。
async fn exclude_worktrees(root: &Path) -> Result<()> {
    let common = git(root, &["rev-parse", "--git-common-dir"]).await?;
    let common = root.join(common);
    let exclude = common.join("info/exclude");
    let current = tokio::fs::read_to_string(&exclude)
        .await
        .unwrap_or_default();
    if current.lines().any(|line| line.trim() == EXCLUDE_LINE) {
        return Ok(());
    }
    tokio::fs::create_dir_all(common.join("info")).await?;
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(EXCLUDE_LINE);
    text.push('\n');
    tokio::fs::write(&exclude, text).await?;
    Ok(())
}

/// 消す前の控えを置く ref の場所（tanacode と同じ）。
pub(crate) const BACKUP_REFS: &str = "refs/tanacode/backup/";
/// エージェントの worktree のブランチの頭（`branch_name` の正本と同じ形）。片付けで消してよいのは、この形のブランチだけ。
const BRANCH_PREFIX: &str = "tanacode/";
/// 控えのコミットの書き手（利用者の git の設定に触らないよう、控えを作るときだけ渡す）。
const BACKUP_AUTHOR: (&str, &str) = ("tanacode-ex", "tanacode-ex@localhost");

/// 片付けたあとのブランチ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BranchFate {
    /// 手元にしか無いコミットが無いので消した。
    Deleted(String),
    /// 手元にしか無いコミットがあるので残した（コミットの数）。
    Kept(String, usize),
    /// ほかの worktree（本体の作業ツリーを含む）が取り出しているので残した。
    InUse(String),
}

/// worktree を片付けた結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Removal {
    /// 消すと失われる作業（未コミットの変更・未追跡のファイル・どこからも辿れない detached HEAD のコミット）の控え
    /// （`refs/tanacode/backup/{名前}`）。失われる物が無ければ `None`。
    pub backup: Option<String>,
    pub branches: Vec<BranchFate>,
}

/// worktree を片付けられなかったわけ。ロックと submodule は、何も変えずに断る。
#[derive(Debug)]
pub(crate) enum RemoveError {
    /// ロックされている（`git worktree lock` の理由。無ければ空）。
    Locked(String),
    /// 中に、消すと失われる物（未コミットの変更・未追跡のファイル・stash・手元にしか無いコミット）がある submodule
    /// （worktree からのパス）。控えには submodule の中身が入らないため。
    SubmoduleChanges(Vec<String>),
    /// git の失敗など。
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for RemoveError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

impl std::fmt::Display for RemoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locked(reason) => write!(f, "worktree はロックされています: {reason}"),
            Self::SubmoduleChanges(paths) => {
                write!(
                    f,
                    "サブモジュールの中に失われるデータがあります: {}",
                    paths.join(", ")
                )
            }
            Self::Failed(error) => write!(f, "{error:#}"),
        }
    }
}

/// エージェントの worktree を片付けます（tanacode の `removeWorktree` と同じ作り）。何も捨てません。
/// 0. ロックされていれば、何も変えずに断る。submodule の中に失われる物があれば、何も変えずに断る（控えに入らないため）。
/// 1. 未コミットの変更と未追跡のファイル（.gitignore で無視されるものは除く）があるか、detached HEAD で、どのブランチ・タグ・
///    リモートからも辿れないコミットにいるときは、ふだんのインデックスに触らずにコミットにして、控え（`refs/tanacode/backup/{名前}`。
///    同じ名前があれば `-2`・`-3`…）に残す。親はそのときの HEAD（どこからも辿れないコミットも、控えから辿れる）。
/// 2. `git worktree remove --force`（控えに残したので、変更があっても消してよい）。
/// 3. 起動したときのブランチ（`tanacode/{名前}`）と、今のブランチ（`tanacode/` で始まるものだけ）を、手元にしか無い
///    コミットが無ければ消す（確かめたときの先頭のままのときだけ）。あれば残す。ほかの worktree が取り出していれば残す。
///
/// `path` はエージェントの worktree（`.tanacode/worktrees/{名前}`）。
pub(crate) async fn remove(path: &Path) -> std::result::Result<Removal, RemoveError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("worktree の名前を読み取れません: {}", path.display()))?
        .to_owned();
    let common = git(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    // 本体のリポジトリ（共通の git のデータの親）。
    let root = Path::new(&common)
        .parent()
        .ok_or_else(|| anyhow!("リポジトリの場所を読み取れません: {common}"))?
        .to_path_buf();
    let me = std::fs::canonicalize(path).context("worktree のフォルダを読み取れません")?;
    // 一覧に自身が見つからなければ、ロックを確かめられないので断る。
    let listed = list_worktrees(&root)
        .await?
        .into_iter()
        .find(|listed| listed.path == me)
        .ok_or_else(|| anyhow!("git の worktree の一覧に見つかりません: {}", path.display()))?;
    if let Some(reason) = listed.locked {
        return Err(RemoveError::Locked(reason));
    }
    let left = submodules_with_leftovers(path).await?;
    if !left.is_empty() {
        return Err(RemoveError::SubmoduleChanges(left));
    }
    let current = git(path, &["symbolic-ref", "--short", "-q", "HEAD"])
        .await
        .ok()
        .filter(|branch| !branch.is_empty());
    let dirty = !git(path, &["status", "--porcelain", "--untracked-files=all"])
        .await?
        .is_empty();
    // detached HEAD のコミットが、どこからも辿れない（worktree を消すと、HEAD の記録ごと失われる）。数えられなければ、ある側に倒す。
    let stray = current.is_none()
        && count_commits(
            path,
            &["HEAD", "--not", "--branches", "--tags", "--remotes"],
        )
        .await
        .is_none_or(|count| count > 0);
    let backup = if dirty || stray {
        Some(backup_changes(&root, path, &name, dirty).await?)
    } else {
        None
    };
    let path_text = path.to_string_lossy().into_owned();
    git(&root, &["worktree", "remove", "--force", &path_text]).await?;
    let mut names = vec![branch_name(&name)];
    if let Some(current) = current
        && current.starts_with(BRANCH_PREFIX)
        && !names.contains(&current)
    {
        names.push(current);
    }
    // 消したあとで、ほかの worktree が取り出しているブランチ（消すと、その作業ツリーの HEAD が壊れる）。
    let in_use: Vec<String> = list_worktrees(&root)
        .await?
        .into_iter()
        .filter_map(|listed| listed.branch)
        .collect();
    let mut branches = Vec::new();
    for branch in names {
        if in_use.contains(&branch) {
            branches.push(BranchFate::InUse(branch));
            continue;
        }
        if let Some(fate) = settle_branch(&root, &branch).await? {
            branches.push(fate);
        }
    }
    Ok(Removal { backup, branches })
}

/// `git worktree list --porcelain` の 1 つ分。
struct Listed {
    /// worktree のフォルダ（シンボリックリンクを解いた物。読めなければ書かれたまま）。
    path: PathBuf,
    /// ロックの理由（理由の無いロックは空）。ロックされていなければ `None`。
    locked: Option<String>,
    /// 取り出しているブランチ（`refs/heads/` を除く。detached HEAD は `None`）。
    branch: Option<String>,
}

async fn list_worktrees(root: &Path) -> Result<Vec<Listed>> {
    // `-z`: パスやロックの理由を、引用符で囲んだり字を符号にしたりせずに出す（行は NUL で区切り、組の間は空の行）。
    let out = git(root, &["worktree", "list", "--porcelain", "-z"]).await?;
    let mut list = Vec::new();
    for block in out.split("\0\0") {
        let mut path = None;
        let mut locked = None;
        let mut branch = None;
        for line in block.split('\0') {
            if let Some(rest) = line.strip_prefix("worktree ") {
                path = Some(std::fs::canonicalize(rest).unwrap_or_else(|_| PathBuf::from(rest)));
            } else if line == "locked" {
                locked = Some(String::new());
            } else if let Some(reason) = line.strip_prefix("locked ") {
                locked = Some(reason.trim().to_owned());
            } else if let Some(name) = line.strip_prefix("branch refs/heads/") {
                branch = Some(name.to_owned());
            }
        }
        if let Some(path) = path {
            list.push(Listed {
                path,
                locked,
                branch,
            });
        }
    }
    Ok(list)
}

/// `git rev-list --count` の数。数えられなければ `None`。
async fn count_commits(dir: &Path, args: &[&str]) -> Option<usize> {
    let mut all = vec!["rev-list", "--count"];
    all.extend_from_slice(args);
    git(dir, &all).await.ok()?.parse().ok()
}

/// worktree を消すと失われる物が中にある submodule の、worktree からのパス（tanacode の `submodulesWithLeftovers` にならう）。
/// 取り出してある submodule は、未コミットの変更・未追跡のファイル。取り出してあるか（deinit したものも）にかかわらず、
/// worktree の git のデータの中の submodule のデータの、stash と手元にしか無いコミット（どのリモートにも無い物）。
/// tanacode は元のフォルダの submodule のデータから辿れるコミットを除くが、ここでは除かず、失われる側に倒す。
async fn submodules_with_leftovers(path: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    // 取り出してある submodule（入れ子も。`--recursive` のパスは worktree から見た物）。
    // 確かめられなければ、断る（失われる物が無いと言い切れない）。
    let status = git(path, &["submodule", "status", "--recursive"])
        .await
        .context("サブモジュールを確認できません")?;
    let mut checked: Vec<PathBuf> = Vec::new();
    for line in status.lines() {
        // `[ +-U]<oid> <パス>( (<describe>))`。`-` はまだ取り出していない。
        if line.starts_with('-') {
            continue;
        }
        let Some(rest) = line.get(1..).and_then(|rest| rest.split_once(' ')) else {
            continue;
        };
        let sub = rest.1.rsplit_once(" (").map_or(rest.1, |(sub, _)| sub);
        let dir = path.join(sub);
        // 取り出してあるはずなのに中が読めない（パスが引用符で囲まれた字など）ときは、失われる側に倒す。
        if !dir.join(".git").exists() {
            found.push(sub.to_owned());
            continue;
        }
        let changes = git(
            &dir,
            &[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=dirty",
            ],
        )
        .await;
        let gitdir = git(&dir, &["rev-parse", "--absolute-git-dir"]).await;
        match (changes, gitdir) {
            (Ok(changes), Ok(gitdir)) => {
                let gitdir = std::fs::canonicalize(&gitdir).unwrap_or_else(|_| gitdir.into());
                if !changes.is_empty() || local_only(&gitdir).await {
                    found.push(sub.to_owned());
                }
                checked.push(gitdir);
            }
            // 確かめられなければ、失われる側に倒す。
            _ => found.push(sub.to_owned()),
        }
    }
    // 取り出していない（deinit した）submodule のデータ。
    let gitdir = git(path, &["rev-parse", "--absolute-git-dir"]).await?;
    let modules = Path::new(&gitdir).join("modules");
    // （探すフォルダ, 画面に出す名前の頭）。入れ子の submodule のデータは `{親}/modules/{名前}` にあるので、名前は `{親}/{名前}`。
    let mut stack = vec![(modules, String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        // 無い所（submodule の無いリポジトリ・入れ子の無い submodule）は飛ばし、読めない所は断る。
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(anyhow!(error).context(format!(
                    "サブモジュールのデータを確認できません: {}",
                    dir.display()
                )));
            }
        };
        for entry in entries.flatten() {
            let sub = entry.path();
            if !sub.is_dir() {
                continue;
            }
            let label = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if !(sub.join("HEAD").exists() && sub.join("objects").is_dir()) {
                stack.push((sub, format!("{label}/")));
                continue;
            }
            stack.push((sub.join("modules"), format!("{label}/")));
            let canonical = std::fs::canonicalize(&sub).unwrap_or_else(|_| sub.clone());
            if checked.contains(&canonical) {
                continue;
            }
            if local_only(&canonical).await {
                found.push(label);
            }
        }
    }
    Ok(found)
}

/// submodule の git のデータ（`gitdir`）に、stash か、どのリモートにも無いコミット（ブランチ・タグ・HEAD から辿れる物）があるか。
/// 確かめられなければ、ある側に倒す。
async fn local_only(gitdir: &Path) -> bool {
    let data = |args: &'static [&'static str]| {
        let gitdir = gitdir.to_path_buf();
        async move {
            let output = Command::from(crate::git::command())
                .arg("--git-dir")
                .arg(&gitdir)
                // deinit したあとは、データに書かれた作業フォルダ（core.worktree）がもう無く、git が動けない。
                // 調べるのは履歴だけなので、作業フォルダには、あるフォルダ（データそのもの）を渡す。
                .arg("--work-tree")
                .arg(&gitdir)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .kill_on_drop(true)
                .output()
                .await
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
    };
    let stash = data(&["for-each-ref", "--format=%(refname)", "refs/stash"]).await;
    let local = data(&["rev-list", "--count", "--all", "--not", "--remotes"]).await;
    match (stash, local) {
        (Some(stash), Some(local)) => !stash.is_empty() || local != "0",
        _ => true,
    }
}

/// ブランチに手元にしか無いコミットが無ければ消し、あれば残します。ブランチが無ければ `None`。
async fn settle_branch(root: &Path, branch: &str) -> Result<Option<BranchFate>> {
    let full = format!("refs/heads/{branch}");
    let Ok(oid) = git(root, &["rev-parse", "--verify", "-q", &full]).await else {
        return Ok(None);
    };
    // ほかのブランチ・タグ・リモートのどこからも辿れないコミットの数（このブランチ自身は除く。`--branches` と組む
    // `--exclude` の名前は `refs/heads/` を付けずに書く）。
    let exclude = format!("--exclude={branch}");
    let only_here = count_commits(
        root,
        &[&oid, "--not", &exclude, "--branches", "--tags", "--remotes"],
    )
    .await
    .unwrap_or(usize::MAX);
    if only_here > 0 {
        return Ok(Some(BranchFate::Kept(branch.to_owned(), only_here)));
    }
    // 確かめたときの先頭のままのときだけ消す。
    git(root, &["update-ref", "-d", &full, &oid]).await?;
    let section = format!("branch.{branch}");
    let _ = git(root, &["config", "--remove-section", &section]).await;
    Ok(Some(BranchFate::Deleted(branch.to_owned())))
}

/// 消すと失われる作業（未コミットの変更と未追跡のファイル。`dirty` が偽なら、どこからも辿れない detached HEAD のコミットだけ）を、
/// ふだんのインデックスに触らずにコミットにして、控えの ref に残します。親はそのときの HEAD。
/// 一時的なインデックスは、その worktree の git のデータの中に置く（アプリが途中で終わっても、worktree と一緒に片付く）。
async fn backup_changes(root: &Path, path: &Path, name: &str, dirty: bool) -> Result<String> {
    let gitdir = git(path, &["rev-parse", "--absolute-git-dir"]).await?;
    let index = Path::new(&gitdir).join(BACKUP_INDEX);
    let index_text = index.to_string_lossy().into_owned();
    let env = [
        ("GIT_INDEX_FILE", index_text.as_str()),
        ("GIT_AUTHOR_NAME", BACKUP_AUTHOR.0),
        ("GIT_AUTHOR_EMAIL", BACKUP_AUTHOR.1),
        ("GIT_COMMITTER_NAME", BACKUP_AUTHOR.0),
        ("GIT_COMMITTER_EMAIL", BACKUP_AUTHOR.1),
    ];
    let result = async {
        git_env(path, &["read-tree", "HEAD"], &env).await?;
        git_env(path, &["add", "-A", "--", "."], &env).await?;
        let tree = git_env(path, &["write-tree"], &env).await?;
        let what = if dirty {
            "未コミットの変更と未追跡のファイル"
        } else {
            "変更はなく、どのブランチ・タグ・リモートにも含まれないコミットを残すためのもの"
        };
        let message =
            format!("tanacode-ex: worktree {name} を削除する前のバックアップ（{what}。親は、そのときの HEAD）");
        // 署名の設定（commit.gpgsign）があっても、鍵の入力などで止まらないよう署名しない（控えは手元だけの物）。
        let commit = git_env(
            path,
            &[
                "commit-tree",
                "--no-gpg-sign",
                &tree,
                "-p",
                "HEAD",
                "-m",
                &message,
            ],
            &env,
        )
        .await?;
        store_backup(root, name, &commit).await
    }
    .await;
    let _ = tokio::fs::remove_file(&index).await;
    result
}

/// 同じ名前の控えを上書きしないよう、まだ無い名前（`{名前}`・`{名前}-2`・`{名前}-3`…）に控えを作ります。
/// 確かめてから作るまでの隙に、ほかが同じ名前を作っても上書きしないよう、`update-ref <ref> <commit> ""`
/// （まだ無いときだけ作る）で作り、作れなければ次の番号にします。
async fn store_backup(root: &Path, name: &str, commit: &str) -> Result<String> {
    for number in 1..=MAX_BACKUPS_PER_NAME {
        let candidate = if number == 1 {
            format!("{BACKUP_REFS}{name}")
        } else {
            format!("{BACKUP_REFS}{name}-{number}")
        };
        if git(root, &["update-ref", &candidate, commit, ""])
            .await
            .is_ok()
        {
            return Ok(candidate);
        }
        // 作れなかったのが、もうあるからでなければ、そのまま失敗にする。
        if git(root, &["show-ref", "--verify", "-q", &candidate])
            .await
            .is_err()
        {
            bail!("バックアップ {candidate} を作成できません");
        }
    }
    bail!("バックアップ {BACKUP_REFS}{name} の番号の上限に達しました")
}

/// 同じ名前の控えの数の上限（番号を探し続けないため）。
const MAX_BACKUPS_PER_NAME: usize = 1000;
/// 控えを作るときの一時的なインデックスの名前（worktree の git のデータの中）。
const BACKUP_INDEX: &str = "tanacode-ex-backup-index";

/// `git` に環境変数を足して動かします（控えを作るときの一時的なインデックスと書き手）。
async fn git_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
    let output = Command::from(crate::git::command())
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().copied())
        .kill_on_drop(true)
        .output()
        .await
        .context("git を起動できません")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} が失敗しました: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `path` がエージェントの worktree として片付けられる物か（`.tanacode/worktrees/{名前}` にあり、フォルダがある）。
pub(crate) fn removable(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| parent.ends_with(WORKTREES_DIR))
        && path.is_dir()
}

/// worktree の中で、まだコミットしていない変更のあるファイルの数。
#[cfg(test)]
pub(crate) async fn changed_files(path: &Path) -> Result<usize> {
    let status = git(path, &["status", "--porcelain"]).await?;
    Ok(status.lines().filter(|line| !line.is_empty()).count())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    pub(crate) fn init_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "first"]);
    }

    #[test]
    fn 名前は英小文字と数字とハイフンにする() {
        assert_eq!(slug("Thread 1: ログイン/画面"), "thread-1");
        assert_eq!(slug("8d0bb523-1072-4563"), "8d0bb523-1072-4563");
        assert_eq!(slug("日本語だけ"), "");
        assert_eq!(slug(&"a".repeat(80)).len(), 40);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn 作成時のフックからユーザーの_path_のコマンドが見つかる() {
        use crate::shell_path::tests::{FixedPath, script};
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let tools = tempfile::tempdir().unwrap();
        let ran = tools.path().join("ran");
        script(
            &tools.path().join("tanacode-ex-test-hook-tool"),
            &format!("echo ran > '{}'", ran.display()),
        );
        let hooks = dir.path().join(".git/hooks");
        script(
            &hooks.join("post-checkout"),
            "tanacode-ex-test-hook-tool || true",
        );
        // ユーザーの設定にある core.hooksPath の影響を受けないようにする。
        git(
            dir.path(),
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        )
        .await
        .unwrap();
        create(dir.path(), "without").await.unwrap();
        assert!(!ran.exists());

        let _path = FixedPath::before_current(tools.path());
        create(dir.path(), "with").await.unwrap();
        assert!(ran.exists());
        std::fs::remove_file(&ran).unwrap();
        git_env(dir.path(), &["checkout", "-q", "HEAD"], &[])
            .await
            .unwrap();
        assert!(ran.exists());
    }

    #[tokio::test]
    async fn リポジトリの中に除外つきの_worktree_を作り_変更を数える() {
        if !git_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let worktree = create(dir.path(), "Thread-ABC").await.unwrap();
        assert_eq!(worktree.branch, "tanacode/thread-abc");
        assert!(worktree.path.join("README.md").exists());
        let root = repo_root(dir.path()).await.unwrap();
        assert_eq!(worktree.path, root.join(".tanacode/worktrees/thread-abc"));
        // 元の作業ツリーには、worktree が変更として出ない。
        assert_eq!(changed_files(dir.path()).await.unwrap(), 0);
        // worktree の中の変更は、その中だけで数える。
        std::fs::write(worktree.path.join("README.md"), "# changed\n").unwrap();
        std::fs::write(worktree.path.join("new.txt"), "new\n").unwrap();
        assert_eq!(changed_files(&worktree.path).await.unwrap(), 2);
        assert_eq!(changed_files(dir.path()).await.unwrap(), 0);
        // 2 つ目を作っても、除外の行は 1 つだけ。
        create(dir.path(), "second").await.unwrap();
        let exclude = std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches(EXCLUDE_LINE).count(), 1);
        // 同じ名前はもう作れない。
        assert!(create(dir.path(), "thread-abc").await.is_err());
    }

    /// テストの中の git（書き手の設定を渡す）。
    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn has_ref(dir: &Path, reference: &str) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["show-ref", "--verify", "-q", reference])
            .status()
            .unwrap()
            .success()
    }

    #[tokio::test]
    async fn 片付けると未コミットの変更を控えに残し_手元にしか無いコミットのあるブランチは残す() {
        if !git_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let worktree = create(dir.path(), "coder").await.unwrap();
        assert!(removable(&worktree.path));
        // 手元にしか無いコミットと、未コミットの変更・未追跡のファイル。
        std::fs::write(worktree.path.join("a.txt"), "commit\n").unwrap();
        run_git(&worktree.path, &["add", "a.txt"]);
        run_git(&worktree.path, &["commit", "-q", "-m", "local"]);
        std::fs::write(worktree.path.join("README.md"), "# changed\n").unwrap();
        std::fs::write(worktree.path.join("new.txt"), "untracked\n").unwrap();
        let removal = remove(&worktree.path).await.unwrap();
        assert!(!worktree.path.exists());
        let backup = removal.backup.expect("控えがある");
        assert_eq!(backup, format!("{BACKUP_REFS}coder"));
        // 控えには変更と未追跡のファイルが入り、親はそのときの HEAD（手元のコミット）。
        let readme = run_git(&root, &["show", &format!("{backup}:README.md")]);
        assert_eq!(readme, "# changed");
        let untracked = run_git(&root, &["show", &format!("{backup}:new.txt")]);
        assert_eq!(untracked, "untracked");
        let parent = run_git(&root, &["rev-parse", &format!("{backup}^")]);
        assert_eq!(parent, run_git(&root, &["rev-parse", "tanacode/coder"]));
        // 手元にしか無いコミットがあるので、ブランチは残す。
        assert_eq!(
            removal.branches,
            vec![BranchFate::Kept("tanacode/coder".to_owned(), 1)]
        );
        assert!(has_ref(&root, "refs/heads/tanacode/coder"));
        // 本体の作業ツリーには触らない。
        assert_eq!(changed_files(&root).await.unwrap(), 0);

        // 同じ名前で作り直して片付けても、前の控えを上書きしない。
        run_git(&root, &["branch", "-D", "tanacode/coder"]);
        let again = create(dir.path(), "coder").await.unwrap();
        std::fs::write(again.path.join("x.txt"), "x\n").unwrap();
        let removal = remove(&again.path).await.unwrap();
        assert_eq!(removal.backup, Some(format!("{BACKUP_REFS}coder-2")));
        assert!(has_ref(&root, &format!("{BACKUP_REFS}coder")));
    }

    #[tokio::test]
    async fn 変更もコミットも無い_worktree_は控えを作らず_ブランチも消す() {
        if !git_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let worktree = create(dir.path(), "clean").await.unwrap();
        // 今のブランチを、tanacode/ で始まる別の名前にしても一緒に片付ける（main は消さない）。
        run_git(
            &worktree.path,
            &["switch", "-q", "-c", "tanacode/clean-fix"],
        );
        let removal = remove(&worktree.path).await.unwrap();
        assert_eq!(removal.backup, None);
        assert_eq!(
            removal.branches,
            vec![
                BranchFate::Deleted("tanacode/clean".to_owned()),
                BranchFate::Deleted("tanacode/clean-fix".to_owned()),
            ]
        );
        assert!(!has_ref(&root, "refs/heads/tanacode/clean"));
        assert!(has_ref(&root, "refs/heads/main"));
        assert!(!removable(&worktree.path));
    }

    #[tokio::test]
    async fn detached_head_でどこからも辿れないコミットは_変更が無くても控えに残す() {
        assert!(git_available(), "このテストには git が要ります");
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let worktree = create(dir.path(), "stray").await.unwrap();
        // ブランチから外れて、どこからも辿れないコミットを作る（作業ツリーはきれい）。
        run_git(&worktree.path, &["switch", "-q", "--detach"]);
        std::fs::write(worktree.path.join("a.txt"), "stray\n").unwrap();
        run_git(&worktree.path, &["add", "a.txt"]);
        run_git(&worktree.path, &["commit", "-q", "-m", "stray"]);
        let stray = run_git(&worktree.path, &["rev-parse", "HEAD"]);
        let removal = remove(&worktree.path).await.unwrap();
        assert!(!worktree.path.exists());
        // 控えの親が、そのコミット（控えから辿れる）。
        let backup = removal.backup.expect("控えがある");
        assert_eq!(run_git(&root, &["rev-parse", &format!("{backup}^")]), stray);
        // 控えの文は中身に合わせる（変更は無く、コミットを残すためだけの物）。
        let message = run_git(&root, &["log", "-1", "--format=%s", &backup]);
        assert!(message.contains("変更はなく"), "{message}");
        // ブランチ（tanacode/stray）は手元にしか無いコミットが無いので消す。
        assert_eq!(
            removal.branches,
            vec![BranchFate::Deleted("tanacode/stray".to_owned())]
        );
    }

    #[tokio::test]
    async fn ロックされた_worktree_は何も変えずに断る() {
        assert!(git_available(), "このテストには git が要ります");
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let worktree = create(dir.path(), "locked").await.unwrap();
        std::fs::write(worktree.path.join("new.txt"), "x\n").unwrap();
        let path_text = worktree.path.to_string_lossy().into_owned();
        run_git(
            &root,
            &["worktree", "lock", "--reason", "使用中", &path_text],
        );
        match remove(&worktree.path).await {
            Err(RemoveError::Locked(reason)) => assert_eq!(reason, "使用中"),
            other => panic!("ロックで断るはず: {other:?}"),
        }
        // フォルダ・変更・ブランチはそのまま、控えも作らない。
        assert!(worktree.path.join("new.txt").exists());
        assert!(has_ref(&root, "refs/heads/tanacode/locked"));
        assert_eq!(
            run_git(&root, &["for-each-ref", "--format=%(refname)", BACKUP_REFS]),
            ""
        );
    }

    #[tokio::test]
    async fn submodule_の中に失われる物があれば何も変えずに断り_無ければ片付ける() {
        assert!(git_available(), "このテストには git が要ります");
        let sub = tempfile::tempdir().unwrap();
        init_repo(sub.path());
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let sub_url = sub.path().to_string_lossy().into_owned();
        // 手元のフォルダから submodule を足すには、file のやり取りを許す。
        let allow = ["-c", "protocol.file.allow=always"];
        let mut add = allow.to_vec();
        add.extend(["submodule", "add", "-q", sub_url.as_str(), "lib"]);
        run_git(&root, &add);
        run_git(&root, &["commit", "-q", "-m", "submodule"]);
        let worktree = create(dir.path(), "with-sub").await.unwrap();
        let mut init = allow.to_vec();
        init.extend(["submodule", "update", "-q", "--init"]);
        run_git(&worktree.path, &init);
        // submodule の中の未追跡のファイルは控えに入らないので、断る。
        std::fs::write(worktree.path.join("lib/draft.txt"), "draft\n").unwrap();
        match remove(&worktree.path).await {
            Err(RemoveError::SubmoduleChanges(paths)) => assert_eq!(paths, vec!["lib".to_owned()]),
            other => panic!("submodule で断るはず: {other:?}"),
        }
        assert!(worktree.path.join("lib/draft.txt").exists());
        assert!(has_ref(&root, "refs/heads/tanacode/with-sub"));
        // submodule の中の、手元にしか無いコミットも断る。
        run_git(&worktree.path.join("lib"), &["add", "draft.txt"]);
        run_git(&worktree.path.join("lib"), &["commit", "-q", "-m", "local"]);
        assert!(matches!(
            remove(&worktree.path).await,
            Err(RemoveError::SubmoduleChanges(_))
        ));
        // 失われる物が無ければ片付ける。
        run_git(
            &worktree.path.join("lib"),
            &["switch", "-q", "--detach", "HEAD~1"],
        );
        run_git(&worktree.path.join("lib"), &["branch", "-q", "-D", "main"]);
        let removal = remove(&worktree.path).await.unwrap();
        assert!(!worktree.path.exists());
        assert_eq!(removal.backup, None);
    }

    /// file のやり取りを許して git を動かす（手元のフォルダから submodule を足すため）。
    fn run_git_allow_file(dir: &Path, args: &[&str]) -> String {
        let mut all = vec!["-c", "protocol.file.allow=always"];
        all.extend_from_slice(args);
        run_git(dir, &all)
    }

    #[tokio::test]
    async fn 入れ子と_deinit_した_submodule_も調べ_確かめられなければ断る() {
        assert!(git_available(), "このテストには git が要ります");
        // inner を入れた lib を、本体に入れる（lib/inner が入れ子）。
        let inner = tempfile::tempdir().unwrap();
        init_repo(inner.path());
        let lib = tempfile::tempdir().unwrap();
        init_repo(lib.path());
        let inner_url = inner.path().to_string_lossy().into_owned();
        run_git_allow_file(lib.path(), &["submodule", "add", "-q", &inner_url, "inner"]);
        run_git(lib.path(), &["commit", "-q", "-m", "inner"]);
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let lib_url = lib.path().to_string_lossy().into_owned();
        run_git_allow_file(&root, &["submodule", "add", "-q", &lib_url, "lib"]);
        run_git(&root, &["commit", "-q", "-m", "lib"]);
        let worktree = create(dir.path(), "nested").await.unwrap();
        run_git_allow_file(
            &worktree.path,
            &["submodule", "update", "-q", "--init", "--recursive"],
        );
        // 入れ子の中の未追跡のファイル。
        std::fs::write(worktree.path.join("lib/inner/draft.txt"), "draft\n").unwrap();
        match remove(&worktree.path).await {
            Err(RemoveError::SubmoduleChanges(paths)) => {
                assert_eq!(paths, vec!["lib/inner".to_owned()]);
            }
            other => panic!("入れ子の submodule で断るはず: {other:?}"),
        }
        std::fs::remove_file(worktree.path.join("lib/inner/draft.txt")).unwrap();

        // deinit して取り出していない submodule の、手元にしか無いコミット（データだけが残る）。
        std::fs::write(worktree.path.join("lib/local.txt"), "local\n").unwrap();
        run_git(&worktree.path.join("lib"), &["add", "local.txt"]);
        run_git(&worktree.path.join("lib"), &["commit", "-q", "-m", "local"]);
        run_git(
            &worktree.path,
            &["submodule", "deinit", "-q", "--force", "--all"],
        );
        assert!(!worktree.path.join("lib/local.txt").exists());
        match remove(&worktree.path).await {
            Err(RemoveError::SubmoduleChanges(paths)) => assert_eq!(paths, vec!["lib".to_owned()]),
            other => panic!("deinit した submodule のデータで断るはず: {other:?}"),
        }

        // submodule のデータが読めなければ、確かめられないので断る（何も変えない）。権限で読めなくするので unix だけ。
        // root は権限を無視して読めて「読めない」を作れないので、root のときは飛ばす。
        #[cfg(unix)]
        // SAFETY: geteuid は引数を取らず、失敗しない。
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let gitdir = run_git(&worktree.path, &["rev-parse", "--absolute-git-dir"]);
            let modules = Path::new(&gitdir).join("modules");
            let locked = |mode| {
                std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(mode)).unwrap();
            };
            locked(0o000);
            let result = remove(&worktree.path).await;
            locked(0o755);
            assert!(matches!(result, Err(RemoveError::Failed(_))), "{result:?}");
            assert!(worktree.path.exists());
        }

        // `git submodule status` が失敗するとき（.gitmodules が壊れている）も断る。
        std::fs::write(worktree.path.join(".gitmodules"), "[submodule\n").unwrap();
        let result = remove(&worktree.path).await;
        assert!(matches!(result, Err(RemoveError::Failed(_))), "{result:?}");
        assert!(worktree.path.exists());
        assert!(has_ref(&root, "refs/heads/tanacode/nested"));
    }

    #[tokio::test]
    async fn ほかの作業ツリーが取り出しているブランチは消さずに残す() {
        assert!(git_available(), "このテストには git が要ります");
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let root = repo_root(dir.path()).await.unwrap();
        let worktree = create(dir.path(), "busy").await.unwrap();
        // worktree は別のブランチへ移り、起動時のブランチは本体の作業ツリーが取り出す。
        run_git(&worktree.path, &["switch", "-q", "-c", "tanacode/busy-fix"]);
        run_git(&root, &["switch", "-q", "tanacode/busy"]);
        let removal = remove(&worktree.path).await.unwrap();
        assert_eq!(
            removal.branches,
            vec![
                BranchFate::InUse("tanacode/busy".to_owned()),
                BranchFate::Deleted("tanacode/busy-fix".to_owned()),
            ]
        );
        assert!(has_ref(&root, "refs/heads/tanacode/busy"));
        assert_eq!(
            run_git(&root, &["symbolic-ref", "--short", "HEAD"]),
            "tanacode/busy"
        );
    }

    #[tokio::test]
    async fn git_の管理下でなければ作らない() {
        if !git_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(repo_root(dir.path()).await.is_none());
        assert!(create(dir.path(), "thread").await.is_err());
    }
}
