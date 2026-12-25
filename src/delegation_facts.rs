//! 判定（`delegation`）に渡す事実を、ファイルシステムを見て作ります。
//!
//! `delegation::classify` は純粋な関数のままにし、シンボリックリンクを解く・パスがあるかを見るといった、
//! ファイルシステムに触る仕事はここだけで行います。分からないときは、安全とみなされない側の事実を返します
//! （`None` や `ArgPaths::Outside`）。Provider を知りません。

use crate::delegation::{ArgPaths, OwnWorktree, path_operands};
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

/// コマンドの名前（最初の語）が、リポジトリから来たプラグインの `bin/` のどれか（`dirs`。`plugins::repository_bin_dirs`）
/// にあるか。あれば、1 段目の表はそのコマンドを「よく知るコマンド」として通さない（PATH の後ろに足すので、手元に無い
/// 名前ならプラグインの物が動く）。
///
/// 名前は、表と同じ語の分け方（`delegation::command_words`。引用符を解いたもの）の最初の語です（`'rg' foo`・`r"g" foo`
/// も `rg`）。語に分けられないコマンドは、表も通さないので、ここでも安全とみなさない側（真）にそろえます。
pub(crate) fn from_repository_bin(command: &str, dirs: &[PathBuf]) -> bool {
    let one = |command: &str| {
        let Some(words) = crate::delegation::command_words(command) else {
            return true;
        };
        let Some(program) = words.first() else {
            return false;
        };
        // パスで書いたコマンドは PATH を引かない（`./x` などは表が通さない）。
        if program.contains('/') {
            return false;
        }
        dirs.iter().any(|dir| dir.join(program).exists())
    };
    crate::delegation::joined_commands(command)
        .into_iter()
        .any(one)
}

/// コマンドの引数のパスが、シンボリックリンクまで解いて作業フォルダの中に収まるか。安全の表のコマンドとして
/// 読めない・作業フォルダが無いときは `None`（そのときは安全とはみなされない）。
///
/// 確かめる語は、判定の表（`delegation::path_operands`）がコマンドごとの一覧で読んだ、パスかもしれない語
/// （オプションでない引数・`--` のあとの語・オプションの値。くっついた値も含む）です。パスとして当たる物が無い語
/// （検索の言葉など）は、作業フォルダの中として扱います。
///
/// 中か外かは、ファイルのツールと同じ `place`（根は作業フォルダだけ）で決めます。絶対パス・`~`・`..` は、表の側
/// （`delegation::points_outside`）が字の上で先に外とみなすので、ここでは主にシンボリックリンクを見ます。
pub(crate) fn arg_paths(workspace: &Path, command: &str) -> Option<ArgPaths> {
    let operands = path_operands(command)?;
    std::fs::canonicalize(workspace).ok()?;
    let home = home_dir();
    let roots = crate::place::Roots {
        workspace,
        added: &[],
        home: home.as_deref(),
    };
    let outside = operands.iter().any(|value| leaves(roots, value));
    Some(if outside {
        ArgPaths::Outside
    } else {
        ArgPaths::Inside
    })
}

/// `value` を作業フォルダからのパスとして読み、外を指しうるか。まだ無いパス（これから作るファイル）は、いちばん近くの
/// ある親で確かめる（`place::for_write`）。たどれない（行き先の無いシンボリックリンクなど）は、外とみなす。
fn leaves(roots: crate::place::Roots<'_>, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    match crate::place::for_write(roots, value) {
        Ok(located) => !matches!(located.target, crate::delegation::FileTarget::Root(_)),
        Err(_) => true,
    }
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

    #[test]
    fn 作業フォルダの中を指す引数は中() {
        let place = place();
        for command in [
            "cat src/a.rs",
            "cat inner/a.rs",
            "rg -n 'fn main' src",
            "rg --glob='*.rs' foo",
            "cargo build --target-dir=target",
            "cat src/new_file.rs",
            "ls new_dir/sub",
            "git log --format=%h -n 3",
            "git status",
        ] {
            assert_eq!(
                arg_paths(place.workspace.path(), command),
                Some(ArgPaths::Inside),
                "{command:?}"
            );
        }
    }

    #[test]
    fn シンボリックリンクで外を指す引数は外() {
        let place = place();
        for command in [
            "cat link/secret.txt",
            "cat secret_link",
            "ls link",
            "cat link/missing.txt",
            "cargo build --target-dir=link",
            "cargo build --target-dir link",
            "cat dangling",
            "cat dangling/x",
            "cat ../x",
            "cat /etc/hosts",
            "cat ~/x",
            // `--` のあとの語は、`-` で始まっていてもパス。
            "cat -- -x",
            "rg -e foo -- -x",
            "git diff -- -x",
            "grep -r foo -- -x",
            // 値のくっついた短いオプションの値もパスとして確かめる。
            "rg -glink foo",
            "rg -elink",
            "cargo build -plink",
            "head -nsecret_link",
        ] {
            assert_eq!(
                arg_paths(place.workspace.path(), command),
                Some(ArgPaths::Outside),
                "{command:?}"
            );
        }
        drop(place.outside);
    }

    #[test]
    fn 安全の表で読めないか作業フォルダが無いと分からない() {
        let place = place();
        assert_eq!(arg_paths(place.workspace.path(), "cat a; rm b"), None);
        assert_eq!(arg_paths(place.workspace.path(), "rm link"), None);
        assert_eq!(arg_paths(place.workspace.path(), "cat --foo link"), None);
        assert_eq!(
            arg_paths(&place.workspace.path().join("missing"), "cat a"),
            None
        );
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
    fn リポジトリの_bin_の名前は表と同じく引用符を解いて見る() {
        let bin = tempfile::tempdir().unwrap();
        std::fs::write(bin.path().join("rg"), "#!/bin/sh\n").unwrap();
        let dirs = [bin.path().to_path_buf()];
        for command in ["rg foo", "'rg' foo", "\"rg\" foo", "r\"g\" foo", "r'g' foo"] {
            // 表（`command_words`）が読む名前と同じ `rg` になること。
            assert_eq!(
                crate::delegation::command_words(command).unwrap()[0],
                "rg",
                "{command:?}"
            );
            assert!(from_repository_bin(command, &dirs), "{command:?}");
        }
        // 語に分けられない（`\rg`・引用符が閉じない）コマンドは、安全とみなさない側。
        for command in ["\\rg foo", "'rg foo"] {
            assert!(crate::delegation::command_words(command).is_none());
            assert!(from_repository_bin(command, &dirs), "{command:?}");
        }
        // 別の名前・パスで書いた名前・空のコマンドは当たらない。
        for command in ["ls", "'ls' rg", "./rg", ""] {
            assert!(!from_repository_bin(command, &dirs), "{command:?}");
        }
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
