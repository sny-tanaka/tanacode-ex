//! テストが動かす `git` を、一時フォルダのリポジトリだけに働かせます。
//!
//! `GIT_DIR` などが設定されていたり、一時フォルダがリポジトリの中にあったりすると、`git` は手元の本物のリポジトリを
//! 見つけます。その状態で push を試すテストを動かすと、本物のリモートに届くおそれがあります。テストごとの対応では
//! 漏れるので、テストのプログラムが起動したときに 1 度だけ環境を整え、子プロセスにも引き継がせます。

/// `git` に、働くリポジトリや設定を外から渡す環境変数（`git rev-parse --local-env-vars` と `GIT_NAMESPACE`）。
const REPOSITORY_VARS: [&str; 16] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

extern "C" fn isolate_git() {
    // SAFETY: `main` より前に動くので、環境変数を読み書きするほかのスレッドはまだ無い。
    unsafe {
        for name in REPOSITORY_VARS {
            std::env::remove_var(name);
        }
        // 一時フォルダより上のフォルダでは、リポジトリを探さない。
        std::env::set_var("GIT_CEILING_DIRECTORIES", std::env::temp_dir());
    }
}

// SAFETY: macOS が起動時に呼ぶ関数の一覧に、引数の無い関数を 1 つ加えるだけ。
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static ISOLATE_GIT: extern "C" fn() = isolate_git;

#[test]
fn テストの_git_は一時フォルダの外のリポジトリを見つけない() {
    for name in REPOSITORY_VARS {
        assert!(std::env::var_os(name).is_none(), "{name}");
    }
    let dir = tempfile::tempdir().unwrap();
    let found = std::process::Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!found.status.success(), "{found:?}");
}
