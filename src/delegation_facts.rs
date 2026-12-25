//! 判定（`delegation`）に渡す事実を、ファイルシステムを見て作ります。
//!
//! `delegation::classify` は純粋な関数のままにし、シンボリックリンクを解く・パスがあるかを見るといった、
//! ファイルシステムに触る仕事はここだけで行います。分からないときは、安全とみなされない側の事実を返します
//! （`None`）。Provider を知りません。コマンドの引数のパスは `command_places` が見ます。

use crate::delegation::OwnWorktree;
use std::path::{Path, PathBuf};

/// `workspace` が、`repo`（チャンネルの作業フォルダ）のリポジトリに `worktree::create` が作った、`branch` の worktree か。
/// 次をすべて満たすときだけ真です（どれかが分からなければ偽 = 専用の worktree とみなさない）。
/// - `{本体}/.tanacode/worktrees/{名前}` の場所にあり、ブランチが `worktree::branch_name(名前)`。
/// - `repo` がその本体のリポジトリの中。
/// - worktree の `.git` ファイルの `gitdir:` が、本体の `.git/worktrees/{名前}` を指す（別のリポジトリの同じ名前の worktree ではない）。
///
/// エクスプローラーなどから作業フォルダを向け直すとブランチは残るので、ブランチがあるかだけでは決めません。
#[cfg(test)]
pub(crate) fn is_agent_worktree(workspace: &Path, branch: &str, repo: &Path) -> bool {
    agent_worktree(workspace, branch, repo).is_some()
}

/// `is_agent_worktree` と同じ確かめをして、専用の worktree なら、そのフォルダ名と本体のリポジトリの最上位（シンボリックリンクを解いて確かめた側）。
/// worktree・ブランチを消すコマンドが自身の物かを見分ける名前の出どころは、ここと `created_worktree` だけです。
pub(crate) fn agent_worktree(workspace: &Path, branch: &str, repo: &Path) -> Option<OwnWorktree> {
    let own = worktree_shape(workspace, branch)?;
    let repo = std::fs::canonicalize(repo).ok()?;
    if !repo.starts_with(&own.root) {
        return None;
    }
    let workspace = own
        .root
        .join(crate::worktree::WORKTREES_DIR)
        .join(&own.name);
    let marker = std::fs::read_to_string(workspace.join(".git")).ok()?;
    let gitdir = marker.trim().strip_prefix("gitdir:").map(str::trim)?;
    let pointed = std::fs::canonicalize(workspace.join(gitdir)).ok()?;
    let expected =
        std::fs::canonicalize(own.root.join(".git").join("worktrees").join(&own.name)).ok()?;
    (pointed == expected).then_some(own)
}

/// `worktree::create` が今作った worktree（ワークフローの子の作業場）を、自身の worktree として表します。
/// 作ったばかりで向け直されていないので、場所とブランチの形だけを確かめます（作業フォルダ自体が worktree の中のときも、
/// その中に作った置き場を最上位として扱えるように、`.git` の指し先は見ない）。
pub(crate) fn created_worktree(worktree: &crate::worktree::Worktree) -> Option<OwnWorktree> {
    worktree_shape(&worktree.path, &worktree.branch)
}

/// `{最上位}/.tanacode/worktrees/{名前}` の場所にあり、ブランチが `worktree::branch_name(名前)` なら、その名前と最上位
/// （シンボリックリンクを解いた側）。
fn worktree_shape(workspace: &Path, branch: &str) -> Option<OwnWorktree> {
    let workspace = std::fs::canonicalize(workspace).ok()?;
    let name = workspace.file_name().and_then(|name| name.to_str())?;
    let parent = workspace.parent()?;
    if !parent.ends_with(crate::worktree::WORKTREES_DIR)
        || crate::worktree::branch_name(name) != branch
    {
        return None;
    }
    // 本体のリポジトリの最上位（`.tanacode/worktrees` を除いた所）。
    let root = parent.ancestors().nth(
        Path::new(crate::worktree::WORKTREES_DIR)
            .components()
            .count(),
    )?;
    Some(OwnWorktree {
        name: name.to_owned(),
        root: root.to_path_buf(),
    })
}

/// `workspace` の直下に、git が必ず先に読むディレクトリがあるか（`.git` のファイルか、`HEAD`・`objects`・`refs` のそろった
/// `.git` のフォルダ）。git は、中身のそろわない `.git` のフォルダを飛ばして `workspace` そのものを git のディレクトリとして読むことが
/// あるので、フォルダがあるだけでは真にしない。
pub(crate) fn has_git_dir(workspace: &Path) -> bool {
    let git = workspace.join(".git");
    let Ok(meta) = std::fs::metadata(&git) else {
        return false;
    };
    meta.is_file()
        || (git.join("HEAD").symlink_metadata().is_ok()
            && git.join("objects").is_dir()
            && git.join("refs").is_dir())
}

/// ホームフォルダ（`HOME`。シンボリックリンクを解いたもの）。分からなければ `None`（そのときファイルの書き換えは
/// 安全とみなされない）。
pub(crate) fn home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
    std::fs::canonicalize(home).ok()
}

/// 名前で呼んだプログラム（`command_policy::Checked::programs`）のどれかが、リポジトリから来たプラグインの `bin/`
/// （`dirs`。`plugins::repository_bin_dirs`）にもあるか。あれば、1 段目の表はそのコマンドを通さない（PATH の後ろに足すので、
/// ほかに無い名前ならプラグインの物が動く）。
pub(crate) fn from_repository_bin(
    programs: &std::collections::BTreeSet<String>,
    dirs: &[PathBuf],
) -> bool {
    programs
        .iter()
        .any(|program| dirs.iter().any(|dir| dir.join(program).exists()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Place {
        workspace: tempfile::TempDir,
        outside: tempfile::TempDir,
    }

    /// 作業フォルダ（`src/a.rs`、外を指す `link`、行き先の無い `dangling`、中を指す `inner`）と、その外のフォルダ。
    fn place() -> Place {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(workspace.path().join("src")).unwrap();
        std::fs::write(workspace.path().join("src/a.rs"), "fn main() {}").unwrap();
        std::fs::write(outside.path().join("secret.txt"), "秘密").unwrap();
        symlink(outside.path(), workspace.path().join("link")).unwrap();
        symlink(
            outside.path().join("secret.txt"),
            workspace.path().join("secret_link"),
        )
        .unwrap();
        symlink(
            outside.path().join("missing"),
            workspace.path().join("dangling"),
        )
        .unwrap();
        symlink(workspace.path().join("src"), workspace.path().join("inner")).unwrap();
        // `-` で始まる名前の、外を指すリンク（`cat -- -x` で読める）。
        symlink(
            outside.path().join("secret.txt"),
            workspace.path().join("-x"),
        )
        .unwrap();
        Place { workspace, outside }
    }

    /// `repo` に、`worktree::create` と同じ場所とブランチ名で worktree を作る。
    fn add_worktree(repo: &Path, name: &str) -> PathBuf {
        let path = repo.join(crate::worktree::WORKTREES_DIR).join(name);
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["worktree", "add", "-q", "-b"])
            .arg(crate::worktree::branch_name(name))
            .arg(&path)
            .arg("HEAD")
            .status()
            .unwrap();
        assert!(status.success());
        path
    }

    #[test]
    fn 専用の_worktree_かはチャンネルの本体のリポジトリの_worktree_かまで確かめる() {
        if !crate::worktree::tests::git_available() {
            return;
        }
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        crate::worktree::tests::init_repo(first.path());
        crate::worktree::tests::init_repo(second.path());
        let alice = add_worktree(first.path(), "alice");
        let bob = add_worktree(first.path(), "bob");
        let other_alice = add_worktree(second.path(), "alice");
        let first = first.path();
        assert!(is_agent_worktree(&alice, "tanacode/alice", first));
        // チャンネルの作業フォルダが本体の中のフォルダでもよい。
        std::fs::create_dir(first.join("sub")).unwrap();
        assert!(is_agent_worktree(
            &alice,
            "tanacode/alice",
            &first.join("sub")
        ));
        // ブランチが違う・別のメンバーの worktree・本体のリポジトリそのものは違う。
        assert!(!is_agent_worktree(&alice, "tanacode/bob", first));
        assert!(!is_agent_worktree(&bob, "tanacode/alice", first));
        assert!(!is_agent_worktree(first, "tanacode/alice", first));
        // 別のリポジトリの、同じ名前の worktree へ向け直しても違う（チャンネルの本体を指していない）。
        assert!(!is_agent_worktree(&other_alice, "tanacode/alice", first));
        assert!(!is_agent_worktree(&alice, "tanacode/alice", second.path()));
        // `.git` ファイルの gitdir を、別のリポジトリの worktree に書き換えても違う。
        let other_marker = std::fs::read_to_string(other_alice.join(".git")).unwrap();
        std::fs::write(alice.join(".git"), other_marker).unwrap();
        assert!(!is_agent_worktree(&alice, "tanacode/alice", first));
        // 印が読めない・フォルダが無いときも違う。
        std::fs::write(alice.join(".git"), "x").unwrap();
        assert!(!is_agent_worktree(&alice, "tanacode/alice", first));
        assert!(!is_agent_worktree(
            &first.join("missing"),
            "tanacode/alice",
            first
        ));
    }

    #[test]
    fn 名前と_git_ファイルだけ似せたフォルダは専用の_worktree_ではない() {
        let repo = tempfile::tempdir().unwrap();
        let tree = repo
            .path()
            .join(crate::worktree::WORKTREES_DIR)
            .join("alice");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: ../../../.git/worktrees/alice").unwrap();
        assert!(!is_agent_worktree(&tree, "tanacode/alice", repo.path()));
    }

    #[test]
    fn リポジトリの_bin_にある名前を見つける() {
        let bin = tempfile::tempdir().unwrap();
        std::fs::write(bin.path().join("rg"), "#!/bin/sh\n").unwrap();
        let dirs = [bin.path().to_path_buf()];
        let programs = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        assert!(from_repository_bin(&programs(&["ls", "rg"]), &dirs));
        assert!(!from_repository_bin(&programs(&["ls"]), &dirs));
    }

    #[test]
    fn 書く先は作業フォルダか追加フォルダからの相対パスになり_どちらでもなければ外() {
        use crate::delegation::{FileFacts, FileRoot, FileTarget, OutsideFacts};
        let place = place();
        let workspace = std::fs::canonicalize(place.workspace.path()).unwrap();
        let added = std::fs::canonicalize(place.outside.path()).unwrap();
        fn roots<'a>(workspace: &'a Path, added: &'a [PathBuf]) -> crate::place::Roots<'a> {
            crate::place::Roots {
                workspace,
                added,
                home: None,
            }
        }
        let with_added = vec![added.clone()];
        let work = place.workspace.path();
        assert_eq!(
            crate::place::for_write(roots(work, &with_added), "src/new.rs")
                .unwrap()
                .target,
            FileTarget::Root(FileFacts {
                root: FileRoot::Workspace,
                root_dir: workspace.clone(),
                relative: PathBuf::from("src/new.rs"),
            })
        );
        // 作業フォルダの中のリンク（`secret_link`）を解いた先が追加フォルダなら、追加フォルダ。
        assert_eq!(
            crate::place::for_write(roots(work, &with_added), "secret_link")
                .unwrap()
                .target,
            FileTarget::Root(FileFacts {
                root: FileRoot::Added,
                root_dir: added.clone(),
                relative: PathBuf::from("secret.txt"),
            })
        );
        // 追加フォルダが無ければ、リンクを解いた先は外。
        assert_eq!(
            crate::place::for_write(roots(work, &[]), "secret_link")
                .unwrap()
                .target,
            FileTarget::Outside(OutsideFacts {
                path: added.join("secret.txt"),
                network: false,
            })
        );
    }

    #[test]
    fn git_のディレクトリは_ファイルか中身のそろったフォルダだけ() {
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        assert!(!has_git_dir(dir.path()));
        // git は中身のそろわないフォルダを飛ばすので、あるとみなさない。
        std::fs::create_dir(&git).unwrap();
        assert!(!has_git_dir(dir.path()));
        std::fs::create_dir(git.join("objects")).unwrap();
        std::fs::create_dir(git.join("refs")).unwrap();
        assert!(!has_git_dir(dir.path()));
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main").unwrap();
        assert!(has_git_dir(dir.path()));
        // worktree の `.git` はファイル。
        let tree = tempfile::tempdir().unwrap();
        std::fs::write(tree.path().join(".git"), "gitdir: /x").unwrap();
        assert!(has_git_dir(tree.path()));
        // 作業フォルダの上のフォルダにあるだけでは、あるとみなさない。
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(!has_git_dir(&sub));
    }
}
