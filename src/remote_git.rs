//! 遠隔操作のスマホの画面の「変更」（ソース管理）。tanacode の GitState・GitBranches・GitRun・GitDiffSides・
//! GitBranchDiffSides・GitLastMessage に当たります。
//!
//! 決めたこと:
//! - 本人確認を通ったスマホは本人と同じに扱う（tanacode と同じ）。できることは Mac のソース管理（`scm_view`）と同じで、
//!   一覧・差分・ステージ・取り消し・破棄・コミット（直前のコミットの修正）・プッシュ・プル・フェッチ・ブランチの切り替え・
//!   最新のデフォルトブランチへの切り替え。git を動かすのは Mac と同じ `git.rs` の関数
//! - 差分はスマホで作らず、Mac と同じ `diff::unified` の 1 列の形で返す（行の上限も Mac と同じ）
//! - 一覧の記号と色合いは `git::StatusEntry::code`・`git::CodeTone` で作って返す（Mac と同じ 1 か所）
//! - git の失敗は、理由の id `git` と、Mac の画面に出すのと同じ文（git の文か、ロケールの文）を返す
//! - 作業ツリーを変えたかもしれない操作のあとは、Mac のエディタとエクスプローラーに読み直させる（`Change::Git`）

use crate::remote_contents::{Change, Failure, Workspace};
use crate::{diff, git};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 1 つの頼みで受けるパスの数の上限（すべてをステージするときなど）。
const MAX_PATHS: usize = 10_000;
/// 頼みで受ける文（パス・ブランチ名）の長さの上限（バイト）。
const MAX_TEXT: usize = 4_096;
/// コミットメッセージの長さの上限（バイト）。
const MAX_MESSAGE: usize = 64 * 1024;

/// 作業フォルダごとに、書く git の操作（`GitKind::Run`）を 1 つずつ動かす鍵（接続をまたいで共有する）。
/// 鍵はリンクを解いた作業フォルダのパスで分け（同じフォルダを別の書き方で指しても同じ鍵。別の worktree は別の鍵）、
/// 使い終えて誰も持っていない鍵は外す。読むだけの頼み（一覧・差分）は鍵を取らない。
#[derive(Default)]
pub(crate) struct GitLocks(Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>);

impl GitLocks {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `root` の鍵を取って `work` を動かします（前の操作が終わるまで待つ）。
    pub(crate) async fn run<T>(
        &self,
        root: &Path,
        work: impl std::future::Future<Output = T>,
    ) -> T {
        let key = tokio::fs::canonicalize(root)
            .await
            .unwrap_or_else(|_| root.to_path_buf());
        let lock = self.map().entry(key.clone()).or_default().clone();
        let out = {
            let _turn = lock.lock().await;
            work.await
        };
        // 一覧と自分のほかに持っている者がいなければ外す（鍵を配るのは一覧の鍵の中だけなので、数えてから外すまでに増えない）
        let mut map = self.map();
        if Arc::strong_count(&lock) == 2 {
            map.remove(&key);
        }
        out
    }

    /// 持っている鍵の数（テストで、使い終えた鍵が外れたかを見る）。
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map().len()
    }
}

/// 頼みの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitKind {
    /// ブランチ・同期の様子・変更の一覧・ブランチの変更。
    State,
    /// 切り替えられるブランチ。
    Branches,
    /// 1 つのファイルの差分。
    Diff,
    /// 操作（ステージなど）。
    Run,
    /// 直前のコミットのメッセージ（修正するときに欄へ入れる）。
    LastMessage,
}

impl GitKind {
    /// 頼みの `kind` が git の頼みなら、その種類。
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "git_state" => Some(Self::State),
            "git_branches" => Some(Self::Branches),
            "git_diff" => Some(Self::Diff),
            "git_run" => Some(Self::Run),
            "git_last_message" => Some(Self::LastMessage),
            _ => None,
        }
    }
}

/// 差分のどちら側を見るか（Mac の `scm_view` と同じ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DiffSide {
    /// HEAD とステージ済み。
    Staged,
    /// ステージ済みと作業ツリー。
    Changed,
    /// ブランチの基点（コミットの ID）と作業ツリー。
    Branch(String),
}

/// 操作（Mac の `scm_view` の `Op` と同じ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Stage(Vec<String>),
    Unstage(Vec<String>),
    /// 渡したパスだけを破棄する（「すべて破棄」も、スマホが出している一覧のパスを送る。Mac・tanacode と同じ）。
    Discard(Vec<String>),
    Commit {
        message: String,
        amend: bool,
    },
    Push,
    Pull,
    Fetch,
    Checkout {
        branch: String,
        mode: git::Checkout,
    },
    LatestDefault,
}

impl Action {
    /// 作業ツリーを変えるかもしれない操作か（Mac のエディタとエクスプローラーに読み直させる）。
    fn touches_files(&self) -> bool {
        matches!(
            self,
            Self::Discard(_) | Self::Pull | Self::Checkout { .. } | Self::LatestDefault
        )
    }
}

/// スマホからの 1 つの頼み。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitCall {
    pub kind: GitKind,
    pub agent: String,
    /// 差分を見るファイル（`Diff` だけ。作業フォルダからの相対パス）。
    pub path: Option<String>,
    /// 差分の側（`Diff` だけ）。
    pub side: Option<DiffSide>,
    /// 操作（`Run` だけ）。
    pub action: Option<Action>,
}

/// Mac の画面と同じ、git の操作を断るときの文（ロケールから）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Texts {
    pub message_required: String,
    pub bad_branch: String,
    pub no_default_branch: String,
    pub diverged: String,
}

/// 断った理由と、スマホに出す文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refused {
    pub failure: Failure,
    pub detail: Option<String>,
    /// 失敗しても作業ツリーを変えたかもしれない（途中まで進んだプル・切り替えなど）。Mac に読み直させる。
    pub change: Option<Change>,
}

impl From<Failure> for Refused {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            detail: None,
            change: None,
        }
    }
}

/// 済んだ頼みの結果。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Done {
    pub value: Value,
    /// 作業ツリーを変えたかもしれない（Mac に読み直させる）。
    pub change: Option<Change>,
}

fn text(message: &Value, key: &str) -> Result<String, Failure> {
    message[key]
        .as_str()
        .filter(|text| text.len() <= MAX_TEXT)
        .map(str::to_owned)
        .ok_or(Failure::BadRequest)
}

/// 操作するパス（1 つ以上。空なら断る: 見ていない物まで巻き込まないため）。
fn paths(message: &Value) -> Result<Vec<String>, Failure> {
    let Value::Array(items) = &message["paths"] else {
        return Err(Failure::BadRequest);
    };
    if items.is_empty() || items.len() > MAX_PATHS {
        return Err(Failure::BadRequest);
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|path| !path.is_empty() && path.len() <= MAX_TEXT)
                .map(str::to_owned)
                .ok_or(Failure::BadRequest)
        })
        .collect()
}

fn parse_action(message: &Value) -> Result<Action, Failure> {
    Ok(
        match message["action"].as_str().ok_or(Failure::BadRequest)? {
            "stage" => Action::Stage(paths(message)?),
            "unstage" => Action::Unstage(paths(message)?),
            "discard" => Action::Discard(paths(message)?),
            "commit" => Action::Commit {
                message: message["message"]
                    .as_str()
                    .filter(|text| text.len() <= MAX_MESSAGE)
                    .ok_or(Failure::BadRequest)?
                    .to_owned(),
                amend: message["amend"].as_bool().ok_or(Failure::BadRequest)?,
            },
            "push" => Action::Push,
            "pull" => Action::Pull,
            "fetch" => Action::Fetch,
            "checkout" => Action::Checkout {
                branch: text(message, "branch")?,
                mode: match message["mode"].as_str().ok_or(Failure::BadRequest)? {
                    "local" => git::Checkout::Local,
                    "remote" => git::Checkout::Remote,
                    "create" => git::Checkout::Create,
                    _ => return Err(Failure::BadRequest),
                },
            },
            "switch_default" => Action::LatestDefault,
            _ => return Err(Failure::BadRequest),
        },
    )
}

/// 伝文を頼みにします（`kind` は `GitKind::from_id` で見分けたもの）。
pub(crate) fn parse(kind: GitKind, message: &Value) -> Result<GitCall, Failure> {
    let agent = message["agent"]
        .as_str()
        .filter(|agent| !agent.is_empty() && agent.len() <= crate::remote_app::MAX_AGENT_KEY)
        .ok_or(Failure::BadRequest)?
        .to_owned();
    let (path, side) = match kind {
        GitKind::Diff => {
            let side = match message["side"].as_str().ok_or(Failure::BadRequest)? {
                "staged" => DiffSide::Staged,
                "changed" => DiffSide::Changed,
                "branch" => DiffSide::Branch(text(message, "base")?),
                _ => return Err(Failure::BadRequest),
            };
            (Some(text(message, "path")?), Some(side))
        }
        _ => (None, None),
    };
    let action = match kind {
        GitKind::Run => Some(parse_action(message)?),
        _ => None,
    };
    Ok(GitCall {
        kind,
        agent,
        path,
        side,
        action,
    })
}

/// 頼みに応えます。git を動かすので、待ち受けの糸の外で呼びます。
pub(crate) fn run(
    workspace: Option<&Workspace>,
    call: &GitCall,
    texts: &Texts,
) -> Result<Done, Refused> {
    let root = &workspace.ok_or(Failure::NoWorkspace)?.root;
    let read = |value: Value| Done {
        value,
        change: None,
    };
    match call.kind {
        GitKind::State => Ok(read(state(root))),
        GitKind::Branches => {
            let branches = git::branches(root);
            Ok(read(json!({
                "local": branches.local,
                "remote": branches.remote,
                "default": branches.default_branch,
            })))
        }
        GitKind::Diff => {
            let (Some(path), Some(side)) = (&call.path, &call.side) else {
                return Err(Failure::BadRequest.into());
            };
            let (before, after) = match side {
                DiffSide::Staged => git::diff_sides(root, path, true),
                DiffSide::Changed => git::diff_sides(root, path, false),
                DiffSide::Branch(base) => git::branch_diff_sides(root, base, path),
            };
            // 行の種類も返す（Mac の差分の行と同じ `diff::DiffLine` で見分ける。ツールの差分と同じ形）
            Ok(read(diff::unified(&before, &after).remote_value()))
        }
        GitKind::LastMessage => Ok(read(json!({ "message": git::last_commit_message(root) }))),
        GitKind::Run => {
            let action = call.action.as_ref().ok_or(Failure::BadRequest)?;
            // 作業ツリーを変えうる操作は、失敗しても途中まで変えたかもしれないので、どちらでも Mac に読み直させる
            let change = action.touches_files().then_some(Change::Git);
            run_action(root, action, texts).map_err(|detail| Refused {
                failure: Failure::Git,
                detail: Some(detail),
                change: change.clone(),
            })?;
            Ok(Done {
                value: json!({}),
                change,
            })
        }
    }
}

/// 操作を動かします（Mac の `scm_view` の `run` と同じ関数と同じ文）。
fn run_action(root: &Path, action: &Action, texts: &Texts) -> Result<(), String> {
    match action {
        Action::Stage(paths) => git::stage(root, paths),
        Action::Unstage(paths) => git::unstage(root, paths),
        Action::Discard(paths) => git::discard(root, paths),
        Action::Commit { message, amend } => {
            git::commit(root, message, *amend, &texts.message_required)
        }
        Action::Push => git::push(root),
        Action::Pull => git::pull(root),
        Action::Fetch => git::fetch(root),
        Action::Checkout { branch, mode } => git::checkout(root, branch, *mode, &texts.bad_branch),
        Action::LatestDefault => {
            git::switch_to_latest_default(root, &texts.no_default_branch, &texts.diverged)
        }
    }
}

/// 一覧の 1 行（記号と色合いは Mac と同じ作り）。
fn row(path: &str, code: char) -> Value {
    json!({ "path": path, "code": code.to_string(), "tone": git::CodeTone::of(code).id() })
}

/// ブランチ・同期の様子・変更の一覧・ブランチの変更（Mac の `scm_view` の `refresh` と同じ物）。
fn state(root: &Path) -> Value {
    let Some(entries) = git::status(root) else {
        return json!({ "repo": false });
    };
    let info = git::repo_info(root);
    let base = git::branch_base(root, &info);
    let branch_files = base
        .as_ref()
        .map(|base| git::branch_files(root, &base.merge_base))
        .unwrap_or_default();
    let staged: Vec<Value> = entries
        .iter()
        .filter(|entry| entry.staged())
        .map(|entry| row(&entry.path, entry.code(true)))
        .collect();
    let changed: Vec<Value> = entries
        .iter()
        .filter(|entry| entry.changed())
        .map(|entry| row(&entry.path, entry.code(false)))
        .collect();
    let branch: Vec<Value> = branch_files
        .iter()
        .map(|file| {
            let mut value = row(&file.path, file.kind.code());
            value["added"] = json!(file.added);
            value["removed"] = json!(file.removed);
            value["binary"] = json!(file.binary);
            value
        })
        .collect();
    json!({
        "repo": true,
        "branch": info.branch,
        "upstream": info.upstream,
        "ahead": info.ahead,
        "behind": info.behind,
        "empty": info.empty,
        "staged": staged,
        "changed": changed,
        "base": base.map(|base| json!({
            "ref": base.reference,
            "merge_base": base.merge_base,
            "from_branch": base.from_branch,
        })),
        "branch_files": branch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(status.status.success(), "{args:?}: {status:?}");
    }

    /// コミットが 1 つあるリポジトリ（a.txt）。
    /// 確かめられる側（`git.rs`）は利用者の設定のまま git を動かすので、テストのリポジトリの設定で、
    /// 利用者のフック・署名・自動の書き換えが走らないように固める。
    fn pin(dir: &Path) {
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
            ("core.autocrlf", "false"),
            ("core.fsmonitor", "false"),
            ("pull.rebase", "false"),
            ("pull.ff", "true"),
            ("push.default", "simple"),
            ("init.defaultBranch", "main"),
        ] {
            git(dir, &["config", key, value]);
        }
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        pin(dir.path());
        std::fs::write(dir.path().join("a.txt"), "一\n").unwrap();
        git(dir.path(), &["add", "a.txt"]);
        git(dir.path(), &["commit", "-q", "-m", "最初"]);
        dir
    }

    fn texts() -> Texts {
        Texts {
            message_required: "メッセージが要る".into(),
            bad_branch: "使えない名前".into(),
            no_default_branch: "デフォルトが無い".into(),
            diverged: "分かれている".into(),
        }
    }

    fn call(message: Value) -> GitCall {
        let kind = GitKind::from_id(message["kind"].as_str().unwrap()).unwrap();
        parse(kind, &message).unwrap()
    }

    fn ask(dir: &Path, message: Value) -> Result<Done, Refused> {
        run(Some(&Workspace::at(dir)), &call(message), &texts())
    }

    fn act(dir: &Path, action: Value) -> Result<Done, Refused> {
        let mut message = json!({ "kind": "git_run", "agent": "a" });
        for (key, value) in action.as_object().unwrap() {
            message[key] = value.clone();
        }
        ask(dir, message)
    }

    #[test]
    fn 頼みの形が違えば断り_git_の頼みでない種類は見分けない() {
        assert_eq!(GitKind::from_id("read_file"), None);
        let bad = |message: Value| parse(GitKind::Run, &message).unwrap_err();
        assert_eq!(
            bad(json!({ "agent": "a", "action": "nope" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "agent": "a", "action": "stage" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "agent": "a", "action": "stage", "paths": [""] })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "agent": "a", "action": "commit", "message": "m" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "agent": "a", "action": "checkout", "branch": "x", "mode": "y" })),
            Failure::BadRequest
        );
        assert_eq!(
            parse(
                GitKind::Diff,
                &json!({ "agent": "a", "path": "a", "side": "branch" })
            ),
            Err(Failure::BadRequest)
        );
        assert_eq!(
            run(
                None,
                &call(json!({ "kind": "git_state", "agent": "a" })),
                &texts()
            ),
            Err(Failure::NoWorkspace.into())
        );
    }

    #[test]
    fn git_の管理下でなければそう返す() {
        let dir = tempfile::tempdir().unwrap();
        let state = ask(dir.path(), json!({ "kind": "git_state", "agent": "a" })).unwrap();
        assert_eq!(state.value, json!({ "repo": false }));
    }

    #[test]
    fn 一覧は_mac_と同じ記号と色合いで_ステージと変更に分ける() {
        let dir = repo();
        std::fs::write(dir.path().join("a.txt"), "一\n二\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "新").unwrap();
        std::fs::write(dir.path().join("staged.txt"), "s").unwrap();
        git(dir.path(), &["add", "staged.txt"]);
        let state = ask(dir.path(), json!({ "kind": "git_state", "agent": "a" }))
            .unwrap()
            .value;
        assert_eq!(state["repo"], true);
        assert_eq!(state["branch"], "main");
        assert_eq!(
            state["staged"],
            json!([{ "path": "staged.txt", "code": "A", "tone": "ok" }])
        );
        assert_eq!(
            state["changed"],
            json!([
                { "path": "a.txt", "code": "M", "tone": "warn" },
                { "path": "new.txt", "code": "U", "tone": "ok" },
            ])
        );
    }

    #[test]
    fn 差分は_mac_と同じ_1_列の形で_行の種類を添えて返す() {
        let dir = repo();
        std::fs::write(dir.path().join("a.txt"), "一\n二\n").unwrap();
        let diff = ask(
            dir.path(),
            json!({ "kind": "git_diff", "agent": "a", "path": "a.txt", "side": "changed" }),
        )
        .unwrap()
        .value;
        let (before, after) = git::diff_sides(dir.path(), "a.txt", false);
        let patch = diff::unified(&before, &after);
        let expected: Vec<Value> = patch
            .lines
            .iter()
            .map(|line| json!({ "text": line, "kind": diff::DiffLine::of(line).id() }))
            .collect();
        assert_eq!(diff["lines"], json!(expected));
        assert_eq!(diff["added"], 1);
        assert_eq!(diff["removed"], 0);
        let lines = diff["lines"].as_array().unwrap();
        assert!(lines.contains(&json!({ "text": "+二", "kind": "add" })));
        assert!(lines.iter().any(|line| line["kind"] == "hunk"));
    }

    #[test]
    fn ステージ_取り消し_コミットができ_メッセージが無ければ_mac_と同じ文で断る() {
        let dir = repo();
        std::fs::write(dir.path().join("a.txt"), "一\n二\n").unwrap();
        let staged = act(dir.path(), json!({ "action": "stage", "paths": ["a.txt"] })).unwrap();
        assert_eq!(staged.change, None);
        let state = ask(dir.path(), json!({ "kind": "git_state", "agent": "a" }))
            .unwrap()
            .value;
        assert_eq!(state["staged"][0]["path"], "a.txt");
        act(
            dir.path(),
            json!({ "action": "unstage", "paths": ["a.txt"] }),
        )
        .unwrap();
        act(dir.path(), json!({ "action": "stage", "paths": ["a.txt"] })).unwrap();
        assert_eq!(
            act(
                dir.path(),
                json!({ "action": "commit", "message": "  ", "amend": false })
            ),
            Err(Refused {
                failure: Failure::Git,
                detail: Some("メッセージが要る".into()),
                change: None,
            })
        );
        act(
            dir.path(),
            json!({ "action": "commit", "message": "二を足す", "amend": false }),
        )
        .unwrap();
        let last = ask(
            dir.path(),
            json!({ "kind": "git_last_message", "agent": "a" }),
        )
        .unwrap()
        .value;
        assert_eq!(last["message"].as_str().unwrap().trim(), "二を足す");
        // 直前のコミットの修正
        act(
            dir.path(),
            json!({ "action": "commit", "message": "直した", "amend": true }),
        )
        .unwrap();
        assert_eq!(git::last_commit_message(dir.path()).trim(), "直した");
    }

    #[test]
    fn 破棄は渡したパスだけを戻し_空は断り_mac_に読み直させる() {
        let dir = repo();
        std::fs::write(dir.path().join("a.txt"), "変えた\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "新").unwrap();
        let one = act(
            dir.path(),
            json!({ "action": "discard", "paths": ["a.txt"] }),
        )
        .unwrap();
        assert_eq!(one.change, Some(Change::Git));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "一\n"
        );
        assert!(dir.path().join("new.txt").exists());
        // 「すべて破棄」はスマホが出している一覧のパスを送る。そのあとに増えた物（見ていない物）は残る
        std::fs::write(dir.path().join("a.txt"), "また\n").unwrap();
        std::fs::write(dir.path().join("later.txt"), "あとから").unwrap();
        act(
            dir.path(),
            json!({ "action": "discard", "paths": ["a.txt", "new.txt"] }),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "一\n"
        );
        assert!(!dir.path().join("new.txt").exists());
        assert!(dir.path().join("later.txt").exists());
        // 空は断る（待ち受けがそのときの一覧を読み直して全部を消すことはしない）
        assert_eq!(
            parse(
                GitKind::Run,
                &json!({ "agent": "a", "action": "discard", "paths": [] })
            ),
            Err(Failure::BadRequest)
        );
    }

    #[test]
    fn 作業ツリーを変えうる操作は失敗しても_mac_に読み直させる() {
        let dir = repo();
        // origin が無いのでプルは失敗する
        let refused = act(dir.path(), json!({ "action": "pull" })).unwrap_err();
        assert_eq!(refused.failure, Failure::Git);
        assert!(refused.detail.is_some());
        assert_eq!(refused.change, Some(Change::Git));
        // プッシュは作業ツリーを変えないので、失敗しても伝えない
        let refused = act(dir.path(), json!({ "action": "push" })).unwrap_err();
        assert_eq!(refused.change, None);
    }

    #[test]
    fn ブランチを作って切り替え_一覧に出る_使えない名前は_mac_と同じ文で断る() {
        let dir = repo();
        let made = act(
            dir.path(),
            json!({ "action": "checkout", "branch": "feature/x", "mode": "create" }),
        )
        .unwrap();
        assert_eq!(made.change, Some(Change::Git));
        let branches = ask(dir.path(), json!({ "kind": "git_branches", "agent": "a" }))
            .unwrap()
            .value;
        let local = branches["local"].as_array().unwrap();
        assert!(local.contains(&json!("feature/x")) && local.contains(&json!("main")));
        assert_eq!(
            ask(dir.path(), json!({ "kind": "git_state", "agent": "a" }))
                .unwrap()
                .value["branch"],
            "feature/x"
        );
        assert_eq!(
            act(
                dir.path(),
                json!({ "action": "checkout", "branch": "-x", "mode": "create" })
            ),
            Err(Refused {
                failure: Failure::Git,
                detail: Some("使えない名前".into()),
                change: Some(Change::Git),
            })
        );
        act(
            dir.path(),
            json!({ "action": "checkout", "branch": "main", "mode": "local" }),
        )
        .unwrap();
    }

    #[test]
    fn ブランチの変更は基点からの差分と数を返す() {
        let dir = repo();
        act(
            dir.path(),
            json!({ "action": "checkout", "branch": "work", "mode": "create" }),
        )
        .unwrap();
        std::fs::write(dir.path().join("b.txt"), "一\n二\n").unwrap();
        git(dir.path(), &["add", "b.txt"]);
        git(dir.path(), &["commit", "-q", "-m", "b"]);
        let state = ask(dir.path(), json!({ "kind": "git_state", "agent": "a" }))
            .unwrap()
            .value;
        // main から分けたブランチなので、基点は main（`git::TRUNK_NAMES` の候補）に決まる
        let base = state["base"].as_object().expect("基点が決まる");
        assert_eq!(base["ref"], "main");
        assert_eq!(base["from_branch"], true);
        let merge_base = base["merge_base"].as_str().unwrap();
        assert_eq!(
            state["branch_files"],
            json!([{ "path": "b.txt", "code": "A", "tone": "ok", "added": 2, "removed": 0, "binary": false }])
        );
        let diff = ask(
            dir.path(),
            json!({ "kind": "git_diff", "agent": "a", "path": "b.txt", "side": "branch", "base": merge_base }),
        )
        .unwrap()
        .value;
        assert_eq!(diff["added"], 2);
    }

    /// bare のリポジトリを origin にした、コミットが 1 つあるリポジトリと、origin と、origin を取り込んだ 2 つ目の手元。
    fn with_origin() -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
        let origin = tempfile::tempdir().unwrap();
        git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
        let dir = repo();
        let url = origin.path().to_str().unwrap();
        git(dir.path(), &["remote", "add", "origin", url]);
        git(dir.path(), &["push", "-q", "-u", "origin", "main"]);
        let other = tempfile::tempdir().unwrap();
        git(other.path(), &["clone", "-q", url, "."]);
        pin(other.path());
        (dir, origin, other)
    }

    fn state(dir: &Path) -> Value {
        ask(dir, json!({ "kind": "git_state", "agent": "a" }))
            .unwrap()
            .value
    }

    #[test]
    fn プッシュ_フェッチ_プルが_origin_と行き来する() {
        let (dir, _origin, other) = with_origin();
        // 手元のコミットをプッシュすると、もう一方の手元から見える
        std::fs::write(dir.path().join("a.txt"), "一\n二\n").unwrap();
        act(dir.path(), json!({ "action": "stage", "paths": ["a.txt"] })).unwrap();
        act(
            dir.path(),
            json!({ "action": "commit", "message": "二", "amend": false }),
        )
        .unwrap();
        assert_eq!(state(dir.path())["ahead"], 1);
        let pushed = act(dir.path(), json!({ "action": "push" })).unwrap();
        assert_eq!(pushed.change, None);
        assert_eq!(state(dir.path())["ahead"], 0);
        // もう一方でフェッチすると遅れが見え、プルで取り込む（作業ツリーが変わるので Mac に伝える）
        act(other.path(), json!({ "action": "fetch" })).unwrap();
        assert_eq!(state(other.path())["behind"], 1);
        let pulled = act(other.path(), json!({ "action": "pull" })).unwrap();
        assert_eq!(pulled.change, Some(Change::Git));
        assert_eq!(
            std::fs::read_to_string(other.path().join("a.txt")).unwrap(),
            "一\n二\n"
        );
        // 上流の無いブランチのプッシュは、origin に同じ名前で作る（Mac と同じ）
        act(
            other.path(),
            json!({ "action": "checkout", "branch": "topic", "mode": "create" }),
        )
        .unwrap();
        act(other.path(), json!({ "action": "push" })).unwrap();
        assert_eq!(state(other.path())["upstream"], "origin/topic");
    }

    #[test]
    fn 最新のデフォルトブランチに切り替えて_origin_の新しいコミットまで進める() {
        let (dir, _origin, other) = with_origin();
        // もう一方が main に進める
        std::fs::write(other.path().join("b.txt"), "b").unwrap();
        git(other.path(), &["add", "b.txt"]);
        git(other.path(), &["commit", "-q", "-m", "b"]);
        git(other.path(), &["push", "-q", "origin", "main"]);
        // こちらは作業のブランチにいる
        act(
            dir.path(),
            json!({ "action": "checkout", "branch": "work", "mode": "create" }),
        )
        .unwrap();
        let switched = act(dir.path(), json!({ "action": "switch_default" })).unwrap();
        assert_eq!(switched.change, Some(Change::Git));
        let state = state(dir.path());
        assert_eq!(state["branch"], "main");
        assert_eq!(state["behind"], 0);
        assert!(dir.path().join("b.txt").exists());
    }

    #[tokio::test]
    async fn 同じ作業フォルダの書く操作は重ならず_ほかの作業フォルダとは重なり_終えた鍵は外す() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let locks = Arc::new(GitLocks::default());
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        // 同じフォルダを、字の違う 2 つのパス（`.` をはさむ）で指す
        let a_other = a.path().join(".");
        let inside = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let work = |inside: Arc<AtomicUsize>, most: Arc<AtomicUsize>| async move {
            let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            inside.fetch_sub(1, Ordering::SeqCst);
        };
        let tasks: Vec<_> = [
            a.path().to_path_buf(),
            a_other.clone(),
            a.path().to_path_buf(),
        ]
        .into_iter()
        .map(|root| {
            let (locks, inside, most) = (locks.clone(), inside.clone(), most.clone());
            tokio::spawn(async move { locks.run(&root, work(inside, most)).await })
        })
        .collect();
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), 1, "同じ作業フォルダで重なった");
        assert_eq!(locks.len(), 0, "使い終えた鍵が残っている");
        // ほかの作業フォルダとは重なる
        most.store(0, Ordering::SeqCst);
        let first = {
            let (locks, inside, most, root) = (
                locks.clone(),
                inside.clone(),
                most.clone(),
                a.path().to_path_buf(),
            );
            tokio::spawn(async move { locks.run(&root, work(inside, most)).await })
        };
        let second = {
            let (locks, inside, most, root) = (
                locks.clone(),
                inside.clone(),
                most.clone(),
                b.path().to_path_buf(),
            );
            tokio::spawn(async move { locks.run(&root, work(inside, most)).await })
        };
        first.await.unwrap();
        second.await.unwrap();
        assert_eq!(most.load(Ordering::SeqCst), 2);
        assert_eq!(locks.len(), 0);
    }
}
