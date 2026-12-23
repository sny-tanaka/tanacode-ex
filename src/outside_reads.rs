//! エージェントが作業フォルダ（と追加フォルダ）の外を読み書きした（しようとした）ファイルの一覧（tanacode の
//! `outside-reads.ts`・`knowledge-tracker.ts` の移植）。エクスプローラーのツリーの下に出します。
//!
//! tanacode と同じく、読む・書くファイルのツール（`tools::file_access`）を呼んだ時点で数えます。
//! シェルのコマンドで読んだ物と、子エージェントの呼び出しは数えません（tanacode も数えない）。
//! ファイルのツールは外も読み書きできます（ふつうの外は聞かずに読み、外に書く・外の機微な場所を読むのは判定に
//! 回す）。外かどうかは `place` の判定（ツールの準備が外と決めた先 `tools::Prepared::outside_file`）を正本にし、
//! ここでは決め直しません。ネットワークの場所は載せません（リポジトリを探しにファイルシステムを見に行くため）。
//! 一覧の行には、読み書きできなかったこと（判定や人が断った・失敗した。`Entry::refused`）を持たせて、アイコンと
//! 説明で出します。通した物は `refused` が偽の行になります。
//!
//! 単位は tanacode と同じ 2 つです。ファイルの上に `.git` があれば、そのリポジトリのいちばん上をフォルダとして載せ
//! （「ワークスペースに追加」で追加フォルダにできる）、無ければファイルを 1 つずつ載せます。ただし、リポジトリが
//! ホームかホームより上にあるとき（dotfiles など）と、作業フォルダを含むリポジトリ（worktree の元など）のときは、
//! ファイルとして載せます。Claude の設定フォルダと一時フォルダの中は載せません。

use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

/// ファイルのツールでしたこと。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
}

impl Access {
    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        [Self::Read, Self::Write]
            .into_iter()
            .find(|access| access.id() == id)
    }
}

/// 一覧の 1 行の単位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    /// git のリポジトリのいちばん上のフォルダ（中で読み書きしようとしたファイルをまとめる）。
    Folder,
    /// リポジトリに入っていないファイル。
    File,
}

impl Unit {
    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        [Self::Folder, Self::File]
            .into_iter()
            .find(|unit| unit.id() == id)
    }
}

/// 一覧の 1 行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub path: PathBuf,
    pub unit: Unit,
    /// 書こうとしたことがあれば `Write`（読んだだけの印で上書きしない）。
    pub access: Access,
    /// 読み書きできなかった（判定や人が断った・答えを待った・失敗した）ことがあるか。偽なら、通して読み書きした物だけ。
    /// 保存の形は前の版と同じ（前の版の「断った」の行は、そのまま真で読む）。
    pub refused: bool,
}

impl Entry {
    /// 保存する形（`agents.outside_files` の JSON の配列の 1 つ）。
    pub(crate) fn to_value(&self) -> Value {
        json!({
            "path": self.path.to_string_lossy(),
            "unit": self.unit.id(),
            "access": self.access.id(),
            "refused": self.refused,
        })
    }

    /// 保存した形から読みます。この版の知らない単位・したことの行は読み飛ばします（新しい版の DB を古い版で開いたとき）。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            path: PathBuf::from(value["path"].as_str().filter(|path| !path.is_empty())?),
            unit: Unit::from_id(value["unit"].as_str()?)?,
            access: Access::from_id(value["access"].as_str()?)?,
            refused: value["refused"].as_bool().unwrap_or(false),
        })
    }
}

/// 字の上でパスを整えます（`.` と末尾の `/` を除き、`..` を畳む）。
pub(crate) fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 字の形と、シンボリックリンクをたどった形（読めれば）。
fn forms(path: &Path) -> Vec<PathBuf> {
    let plain = lexical(path);
    match plain.canonicalize() {
        Ok(real) if real != plain => vec![plain, real],
        _ => vec![plain],
    }
}

/// `path` が `roots` のどれかの中か（除く場所・追加フォルダに入ったかの確かめ）。外かどうかの判定ではありません
/// （それは `place` が正本）。どちらの書き方でも中なら中として、載せない側・
/// 一覧から外す側に倒します（`/var` と `/private/var` のような書き方の違いで、除く場所の中の物を載せないため）。
fn inside(path: &Path, roots: &[PathBuf]) -> bool {
    let paths = forms(path);
    roots
        .iter()
        .flat_map(|root| forms(root))
        .any(|root| paths.iter().any(|path| path.starts_with(&root)))
}

/// 一覧に載せるかを決める場所。
pub(crate) struct Rules {
    pub workspace: PathBuf,
    pub home: Option<PathBuf>,
    /// 載せない場所（その接続の Claude の設定フォルダ・一時フォルダ）。
    pub excluded: Vec<PathBuf>,
}

impl Rules {
    /// アプリの決まり: その接続の Claude の設定フォルダ（`claude_dir`。Claude の接続でなければ無い）と、一時フォルダ
    /// （`temp_dirs`）を除く（tanacode と同じ）。
    pub(crate) fn new(
        workspace: PathBuf,
        home: Option<PathBuf>,
        claude_dir: Option<PathBuf>,
        temp_dirs: Vec<PathBuf>,
    ) -> Self {
        let mut excluded: Vec<PathBuf> = claude_dir.into_iter().collect();
        excluded.extend(temp_dirs);
        Self {
            workspace,
            home,
            excluded,
        }
    }

    /// 載せる行の単位とパス。載せない場所なら `None`。
    fn unit_of(&self, file: &Path) -> Option<(Unit, PathBuf)> {
        if inside(file, &self.excluded) {
            return None;
        }
        let repo = repo_of(file, |dir| dir.join(".git").exists());
        let Some(repo) = repo else {
            return Some((Unit::File, file.to_path_buf()));
        };
        let above_home = self
            .home
            .as_deref()
            .is_some_and(|home| home.starts_with(&repo));
        let holds_workspace = inside(&self.workspace, std::slice::from_ref(&repo));
        if above_home || holds_workspace {
            Some((Unit::File, file.to_path_buf()))
        } else {
            Some((Unit::Folder, repo))
        }
    }
}

/// ツールが外を読み書きしようとしたことを一覧に足します。もう載っているファイル・載っているフォルダの中なら、
/// その行の印（書こうとした・断った）だけを足します。一覧が変わったら真を返します。
pub(crate) fn record(
    list: &mut Vec<Entry>,
    rules: &Rules,
    file: &Path,
    access: Access,
    refused: bool,
) -> bool {
    let Some((unit, path)) = rules.unit_of(file) else {
        return false;
    };
    let existing = list.iter_mut().find(|entry| match entry.unit {
        Unit::Folder => file.starts_with(&entry.path),
        Unit::File => entry.path == path,
    });
    match existing {
        Some(entry) => {
            let before = entry.clone();
            if access == Access::Write {
                entry.access = Access::Write;
            }
            entry.refused |= refused;
            *entry != before
        }
        None => {
            list.push(Entry {
                path,
                unit,
                access,
                refused,
            });
            true
        }
    }
}

/// ファイルの入っている git のリポジトリのいちばん上（`has_git` が真になる最も近い上のフォルダ）。ディスクのいちばん上は
/// リポジトリとして見ません（tanacode の repoRoot と同じ）。
fn repo_of(file: &Path, has_git: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .filter(|dir| dir.parent().is_some())
        .find(|dir| has_git(dir))
        .map(Path::to_path_buf)
}

/// アプリの一時フォルダ（`TMPDIR` と `/tmp`）。テストでは使わず、場所を `Rules::new` に渡す。
pub(crate) fn temp_dirs() -> Vec<PathBuf> {
    vec![std::env::temp_dir(), PathBuf::from("/tmp")]
}

/// 追加フォルダが変わったら、その中に入った行を一覧から外します（tanacode と同じく、追加フォルダの側に移る）。
pub(crate) fn drop_added(list: &mut Vec<Entry>, added: &[PathBuf]) -> bool {
    let before = list.len();
    list.retain(|entry| !inside(&entry.path, added));
    list.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(dir: &Path) -> Rules {
        Rules {
            workspace: dir.join("work"),
            home: Some(dir.join("home")),
            excluded: vec![dir.join("home/.claude"), dir.join("tmp")],
        }
    }

    #[test]
    fn リポジトリはいちばん上のフォルダで載せ_ホーム以上と作業フォルダを含むものはファイルで載せる()
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rules = rules(root);
        std::fs::create_dir_all(root.join("lib/.git")).unwrap();
        std::fs::create_dir_all(root.join("lib/src")).unwrap();
        // 作業フォルダを含むリポジトリ（worktree の元）
        std::fs::create_dir_all(root.join("work")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let mut list = Vec::new();
        assert!(record(
            &mut list,
            &rules,
            &root.join("lib/src/a.rs"),
            Access::Read,
            true
        ));
        // 同じリポジトリの中は足さず、書こうとした印だけを足す
        assert!(record(
            &mut list,
            &rules,
            &root.join("lib/b.rs"),
            Access::Write,
            true
        ));
        assert!(!record(
            &mut list,
            &rules,
            &root.join("lib/c.rs"),
            Access::Read,
            true
        ));
        assert!(record(
            &mut list,
            &rules,
            &root.join("notes.txt"),
            Access::Read,
            true
        ));
        assert_eq!(
            list,
            vec![
                Entry {
                    path: root.join("lib"),
                    unit: Unit::Folder,
                    access: Access::Write,
                    refused: true,
                },
                Entry {
                    path: root.join("notes.txt"),
                    unit: Unit::File,
                    access: Access::Read,
                    refused: true,
                },
            ]
        );
    }

    #[test]
    fn ホームのリポジトリの中はファイルで載せる() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rules = rules(root);
        std::fs::create_dir_all(root.join("home/.git")).unwrap();
        let mut list = Vec::new();
        assert!(record(
            &mut list,
            &rules,
            &root.join("home/.zshrc"),
            Access::Read,
            true
        ));
        assert_eq!(list[0].unit, Unit::File);
        assert_eq!(list[0].path, root.join("home/.zshrc"));
    }

    #[test]
    fn claude_の設定フォルダと一時フォルダの中は載せない() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rules = rules(root);
        let mut list = Vec::new();
        assert!(!record(
            &mut list,
            &rules,
            &root.join("home/.claude/settings.json"),
            Access::Read,
            true
        ));
        assert!(!record(
            &mut list,
            &rules,
            &root.join("tmp/x/../y.txt"),
            Access::Write,
            true
        ));
        assert!(list.is_empty());
        // アプリの決まりは、その接続の設定フォルダと渡した一時フォルダだけを除く（ホームの .claude は決め打ちしない）
        let app = Rules::new(
            root.join("work"),
            Some(root.join("home")),
            Some(root.join("cfg")),
            vec![root.join("tmpdir")],
        );
        assert_eq!(app.excluded, [root.join("cfg"), root.join("tmpdir")]);
        // Claude の接続でなければ、設定フォルダは除かない
        let other = Rules::new(root.join("work"), None, None, Vec::new());
        assert!(other.excluded.is_empty());
        // アプリの一時フォルダは TMPDIR と /tmp
        assert_eq!(temp_dirs(), [std::env::temp_dir(), PathBuf::from("/tmp")]);
    }

    #[test]
    fn ディスクのいちばん上はリポジトリとして見ない() {
        // ルートに .git がある形（本物のルートには作れないので、.git の有無を渡して確かめる）
        let everywhere = |_: &Path| true;
        assert_eq!(repo_of(Path::new("/notes.txt"), everywhere), None);
        assert_eq!(
            repo_of(Path::new("/src/lib/a.rs"), everywhere),
            Some(PathBuf::from("/src/lib"))
        );
        let only_root = |dir: &Path| dir == Path::new("/");
        assert_eq!(repo_of(Path::new("/src/lib/a.rs"), only_root), None);
    }

    #[test]
    fn 保存した形から読み戻せ_知らない種類は読み飛ばす() {
        let entry = Entry {
            path: PathBuf::from("/etc/hosts"),
            unit: Unit::File,
            access: Access::Write,
            refused: true,
        };
        assert_eq!(Entry::from_value(&entry.to_value()), Some(entry));
        assert_eq!(
            Entry::from_value(&json!({"path": "/a", "unit": "board", "access": "read"})),
            None
        );
        assert_eq!(
            Entry::from_value(&json!({"path": "", "unit": "file", "access": "read"})),
            None
        );
    }

    #[test]
    fn 追加フォルダに入った行は一覧から外す() {
        let mut list = vec![Entry {
            path: PathBuf::from("/w/lib"),
            unit: Unit::Folder,
            access: Access::Read,
            refused: true,
        }];
        assert!(!drop_added(&mut list, &[PathBuf::from("/w/other")]));
        assert!(drop_added(&mut list, &[PathBuf::from("/w/lib")]));
        assert!(list.is_empty());
    }
}
