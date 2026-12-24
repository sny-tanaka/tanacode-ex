//! ファイルのパスが、作業フォルダ・追加フォルダ（根）の中か外かの判定の正本。
//!
//! ファイルのツール（読む・探す・一覧・書く・編集）と、シェルのコマンドの引数のパスの確かめ
//! （`delegation_facts::arg_paths`）、スキルの `< file` の確かめ（`tools::reads_inside`）、`lsp` のファイルの
//! 確かめ（`tools::existing_file_in`）は、みなここで決めます（ほかで決め直さない）。
//!
//! 決め方:
//! - ネットワークの形（`\\host\…` と、`smb://…` などの URL の形）は、ファイルシステムに触らずに
//!   ネットワークの場所とします（つなぎに行くと待たされたり、ほかの機械に届いたりするため）。`//host/…` は Unix では
//!   手元の絶対パスなので、ほかの絶対パスと同じに解きます。
//! - `~` と `~/…` はホームフォルダに展開します（シェルと同じ）。相対パスは作業フォルダからたどります。
//! - すでにある部分はシンボリックリンクと `..` をファイルシステムで解きます（中から外を指すリンクは外）。まだ無い
//!   ファイルは、ある親までを解いてから残りをつなぎます。無い部分のあとの `..` は断ります（字の上で畳むと、その先の
//!   すでにあるリンクを解かずに決めてしまうため）。書く直前には `Pinned::still_same` で解き直して照らします。
//! - 解いた先が根の下か（`Path::starts_with` で部分ごとに比べる。字の前方一致ではないので `/a/b` と `/a/bc` は
//!   別）を見て、中なら根からの相対パス、外ならこの Mac の外のファイルシステム（macOS の `statfs` で `MNT_LOCAL`
//!   が無い）かを見ます。別のドライブ（`/Volumes/…`）も、根の下でなければ外です。

use crate::delegation::{FileFacts, FileRoot, FileTarget, OutsideFacts};
use std::path::{Component, Path, PathBuf};

/// パスをたどる根と、`~` を展開するホームフォルダ。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Roots<'a> {
    /// 作業フォルダ（相対パスはここから）。
    pub workspace: &'a Path,
    /// 利用者が足した追加フォルダ。
    pub added: &'a [PathBuf],
    /// ホームフォルダ（`~` の展開に使う。分からなければ `~` は読めない）。
    pub home: Option<&'a Path>,
}

/// 決めた先（指した先の絶対パスと、根の中か外か）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Located {
    /// 指した先。シンボリックリンクと `..` を解いた絶対パス（ネットワークの形なら、書いたまま）。
    pub path: PathBuf,
    pub target: FileTarget,
}

impl Located {
    /// 根の外なら、その事実。
    pub(crate) fn outside(&self) -> Option<&OutsideFacts> {
        match &self.target {
            FileTarget::Outside(outside) => Some(outside),
            FileTarget::Root(_) => None,
        }
    }

    /// ネットワークの場所か。
    pub(crate) fn is_network(&self) -> bool {
        self.outside().is_some_and(|outside| outside.network)
    }
}

/// すでにあるファイル・フォルダを指すパスを決めます（読む・探す・一覧・編集）。無ければ、モデルに返す文で断ります。
pub(crate) fn existing(roots: Roots<'_>, input: &str) -> Result<Located, String> {
    let absolute = match absolute(roots, input)? {
        Absolute::Network(path) => return Ok(network(path)),
        Absolute::Path(path) => path,
    };
    let real =
        std::fs::canonicalize(&absolute).map_err(|error| format!("{}: {error}", input.trim()))?;
    place_of(roots, real)
}

/// 書く先のパスを決めます（まだ無いファイルも指せる）。すでにある部分のシンボリックリンクがたどれない（切れたリンク）
/// ときは、書くとどこにできるか分からないので断ります。
pub(crate) fn for_write(roots: Roots<'_>, input: &str) -> Result<Located, String> {
    let absolute = match absolute(roots, input)? {
        Absolute::Network(path) => return Ok(network(path)),
        Absolute::Path(path) => path,
    };
    let parts: Vec<Component> = absolute.components().collect();
    // ある部分をいちばん長く取り、ファイルシステムで解く。
    for end in (1..=parts.len()).rev() {
        let prefix: PathBuf = parts[..end].iter().collect();
        match std::fs::canonicalize(&prefix) {
            Ok(mut real) => {
                // 残り（まだ無い部分）をつなぐ。無い部分のあとの `..` は断る（字の上で畳むと、その先のすでにある
                // リンクを解かずに中と決めてしまい、書くときはリンクをたどって外に出るため。`missing/../link/x`）。
                for part in &parts[end..] {
                    match part {
                        Component::Normal(name) => real.push(name),
                        Component::ParentDir => {
                            return Err(format!("{}: {PARENT_AFTER_MISSING}", input.trim()));
                        }
                        Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
                    }
                }
                return place_of(roots, real);
            }
            // あるのにたどれない（切れたシンボリックリンクなど）。
            Err(_) if std::fs::symlink_metadata(&prefix).is_ok() => {
                return Err(BROKEN_LINK.to_owned());
            }
            Err(_) => {}
        }
    }
    Err(format!("{}: 書き込み先を確認できません。", input.trim()))
}

/// 切れたシンボリックリンクを通って書こうとしたときの文。
const BROKEN_LINK: &str = "書き込み先のシンボリックリンクをたどれないため、書き込めません（ファイルの作成場所を特定できません）。";

/// まだ無いフォルダのあとに `..` があるパスに書こうとしたときの文。
const PARENT_AFTER_MISSING: &str = "存在しないフォルダの後に .. があるパスには書き込めません（場所を特定できません）。.. を除いたパスを指定してください。";

/// 書く先を決めたときの置き場（書く直前に解き直して照らす物）。判定を待つ間に途中のフォルダをリンクに入れ替えられても、
/// 判定のときと違う所へ書かないために使います（`still_same`）。
#[derive(Clone, Debug)]
pub(crate) struct Pinned {
    workspace: PathBuf,
    added: Vec<PathBuf>,
    home: Option<PathBuf>,
    located: Located,
}

impl Pinned {
    /// `roots` で決めた `located` を覚えます。
    pub(crate) fn new(roots: Roots<'_>, located: &Located) -> Self {
        Self {
            workspace: roots.workspace.to_path_buf(),
            added: roots.added.to_vec(),
            home: roots.home.map(Path::to_path_buf),
            located: located.clone(),
        }
    }

    /// 書く直前に、決めたときの絶対パスを解き直し、置き場（中か外か・解いた絶対パス）が同じか確かめます。違えば
    /// モデルに返す文で断ります（判定はやり直さない）。
    pub(crate) fn still_same(&self) -> Result<(), String> {
        let roots = Roots {
            workspace: &self.workspace,
            added: &self.added,
            home: self.home.as_deref(),
        };
        match for_write(roots, &self.located.path.to_string_lossy()) {
            Ok(now) if now == self.located => Ok(()),
            _ => Err(MOVED.to_owned()),
        }
    }
}

/// 判定のあとに書く先の置き場が変わったときの文。最後の部品がリンクに替えられて `O_NOFOLLOW` で開けなかった
/// とき（ELOOP）も、同じ文を返す（`tools::write_pinned`）。
pub(crate) const MOVED: &str = "確認の後に書き込み先の場所が変わりました（途中のフォルダがシンボリックリンクに置き換わったなど）。書き込みは行っていません。パスを確認してから、もう一度書き込んでください。";

/// モデルが書いたパスを、絶対パス（まだ解いていない）か、ネットワークの形にします。
enum Absolute {
    Path(PathBuf),
    Network(PathBuf),
}

fn absolute(roots: Roots<'_>, input: &str) -> Result<Absolute, String> {
    let raw = input.trim();
    if is_network_form(raw) {
        return Ok(Absolute::Network(PathBuf::from(raw)));
    }
    if raw == "~" || raw.starts_with("~/") {
        let home = roots
            .home
            .ok_or_else(|| "ホームフォルダが不明なため、~ を使えません。".to_owned())?;
        let rest = raw.trim_start_matches('~').trim_start_matches('/');
        return Ok(Absolute::Path(home.join(rest)));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Ok(Absolute::Path(path.to_path_buf()));
    }
    Ok(Absolute::Path(workspace_root(roots.workspace)?.join(path)))
}

/// 作業フォルダ（シンボリックリンクを解いた形）。
fn workspace_root(workspace: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(workspace).map_err(|error| format!("ワークスペースを開けません: {error}"))
}

/// ネットワークの形（Windows の UNC `\\host\…` と、`smb://`・`afp://` などの URL）。`//host/…` は Unix では
/// 手元の絶対パス（`//Users/…` は `/Users/…`）なので含めない（手元のパスとして解き、つないだ先なら `statfs` が見る）。
pub(crate) fn is_network_form(raw: &str) -> bool {
    let unc = raw.starts_with("\\\\");
    let url = raw.split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() >= URL_SCHEME_MIN
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    });
    unc || url
}

/// URL の形と見る、`://` の前の字の数の下限（`C://` のようなドライブの字を URL と見ないため）。
const URL_SCHEME_MIN: usize = 2;

fn network(path: PathBuf) -> Located {
    Located {
        target: FileTarget::Outside(OutsideFacts {
            path: path.clone(),
            network: true,
        }),
        path,
    }
}

/// 解いた先 `real` が、どの根の中か（作業フォルダを先に見る）。どれにも入らなければ外。
fn place_of(roots: Roots<'_>, real: PathBuf) -> Result<Located, String> {
    let workspace = workspace_root(roots.workspace)?;
    let candidates = std::iter::once((workspace, FileRoot::Workspace)).chain(
        roots
            .added
            .iter()
            .filter_map(|folder| std::fs::canonicalize(folder).ok())
            .map(|folder| (folder, FileRoot::Added)),
    );
    for (root_dir, root) in candidates {
        if let Ok(relative) = real.strip_prefix(&root_dir) {
            let relative = relative.to_path_buf();
            return Ok(Located {
                path: real,
                target: FileTarget::Root(FileFacts {
                    root,
                    root_dir,
                    relative,
                }),
            });
        }
    }
    let network = on_network_volume(&real);
    Ok(Located {
        target: FileTarget::Outside(OutsideFacts {
            path: real.clone(),
            network,
        }),
        path: real,
    })
}

/// `path`（無ければ、ある親）が、この Mac の外のファイルシステム（SMB・AFP・NFS などでつないだ物）にあるか。
#[cfg(target_os = "macos")]
fn on_network_volume(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(existing) = path.ancestors().find(|dir| dir.exists()) else {
        return false;
    };
    let Ok(text) = std::ffi::CString::new(existing.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `text` は NUL で終わる字で、`stats` は書き込める領域。`statfs` はこの 2 つだけを使う。
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    let status = unsafe { libc::statfs(text.as_ptr(), &mut stats) };
    status == 0 && stats.f_flags & (libc::MNT_LOCAL as u32) == 0
}

/// macOS のほかでは、ネットワークの形だけを見る。
#[cfg(not(target_os = "macos"))]
fn on_network_volume(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// 作業フォルダ `work`・追加フォルダ `added`・外の `outside`・偽のホーム `home` を持つ一時フォルダ。
    struct Dirs {
        _temp: tempfile::TempDir,
        root: PathBuf,
        workspace: PathBuf,
        home: PathBuf,
    }

    impl Dirs {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            for dir in ["work/src", "added", "outside", "home"] {
                std::fs::create_dir_all(root.join(dir)).unwrap();
            }
            std::fs::write(root.join("work/src/a.rs"), "fn main() {}").unwrap();
            std::fs::write(root.join("outside/x.txt"), "外").unwrap();
            Self {
                _temp: temp,
                workspace: root.join("work"),
                home: root.join("home"),
                root,
            }
        }

        fn roots<'a>(&'a self, added: &'a [PathBuf]) -> Roots<'a> {
            Roots {
                workspace: &self.workspace,
                added,
                home: Some(&self.home),
            }
        }
    }

    fn is_outside(located: &Located) -> bool {
        matches!(located.target, FileTarget::Outside(_))
    }

    #[test]
    fn 相対パスは作業フォルダからたどり_追加フォルダは絶対パスで中になる() {
        let dirs = Dirs::new();
        let added = vec![dirs.root.join("added")];
        let located = existing(dirs.roots(&added), "src/a.rs").unwrap();
        assert_eq!(
            located.target,
            FileTarget::Root(FileFacts {
                root: FileRoot::Workspace,
                root_dir: dirs.root.join("work"),
                relative: PathBuf::from("src/a.rs"),
            })
        );
        let new = dirs.root.join("added/new.txt");
        let located = for_write(dirs.roots(&added), &new.to_string_lossy()).unwrap();
        assert_eq!(
            located.target,
            FileTarget::Root(FileFacts {
                root: FileRoot::Added,
                root_dir: dirs.root.join("added"),
                relative: PathBuf::from("new.txt"),
            })
        );
    }

    #[test]
    fn 二重のドットで外へ出れば外で_中に戻れば中() {
        let dirs = Dirs::new();
        let out = existing(dirs.roots(&[]), "../outside/x.txt").unwrap();
        assert!(is_outside(&out));
        assert_eq!(out.path, dirs.root.join("outside/x.txt"));
        // まだ無いファイルでも同じ。
        let out = for_write(dirs.roots(&[]), "src/../../outside/new.txt").unwrap();
        assert_eq!(out.path, dirs.root.join("outside/new.txt"));
        assert!(is_outside(&out));
        // 無いフォルダのあとの `..` は、どこを指すか決められないので断る。
        assert!(for_write(dirs.roots(&[]), "new/../../work/src/b.rs").is_err());
        let back = existing(dirs.roots(&[]), "../work/src/a.rs").unwrap();
        assert!(!is_outside(&back));
    }

    #[test]
    fn 無い部分のあとの二重のドットの先に外を指すリンクがあっても中と決めない() {
        let dirs = Dirs::new();
        symlink(dirs.root.join("outside"), dirs.root.join("work/link")).unwrap();
        // 字の上で畳むと `link/x.txt`（中）に見えるが、書けばリンクをたどって外に出る形。
        assert!(for_write(dirs.roots(&[]), "missing/../link/x.txt").is_err());
        assert!(for_write(dirs.roots(&[]), "missing/../link/new.txt").is_err());
        // 読む側はファイルシステムがまとめて解く（無い部分があれば、たどれずに断る）。
        assert!(existing(dirs.roots(&[]), "missing/../link/x.txt").is_err());
        // すでにある部分の `..` は解いてよい（リンクを解いてから上がる）。
        let through = for_write(dirs.roots(&[]), "src/../link/new.txt").unwrap();
        assert!(is_outside(&through));
        assert_eq!(through.path, dirs.root.join("outside/new.txt"));
    }

    #[test]
    fn 決めたあとに途中のフォルダがリンクに替わると置き場が変わったとして断る() {
        let dirs = Dirs::new();
        let located = for_write(dirs.roots(&[]), "src/new.txt").unwrap();
        let pinned = Pinned::new(dirs.roots(&[]), &located);
        assert!(pinned.still_same().is_ok());
        // 判定を待つ間に `src` を外を指すリンクに入れ替える。
        std::fs::rename(dirs.root.join("work/src"), dirs.root.join("work/old_src")).unwrap();
        symlink(dirs.root.join("outside"), dirs.root.join("work/src")).unwrap();
        assert!(pinned.still_same().is_err());
    }

    #[test]
    fn 中から外を指すリンクは外_無いファイルもある親まで解いてつなぐ() {
        let dirs = Dirs::new();
        symlink(dirs.root.join("outside"), dirs.root.join("work/link")).unwrap();
        symlink(
            dirs.root.join("outside/x.txt"),
            dirs.root.join("work/file_link"),
        )
        .unwrap();
        let through = for_write(dirs.roots(&[]), "link/new/deep.txt").unwrap();
        assert!(is_outside(&through));
        assert_eq!(through.path, dirs.root.join("outside/new/deep.txt"));
        let file = for_write(dirs.roots(&[]), "file_link").unwrap();
        assert!(is_outside(&file));
        assert_eq!(file.path, dirs.root.join("outside/x.txt"));
        assert!(is_outside(
            &existing(dirs.roots(&[]), "link/x.txt").unwrap()
        ));
        // 切れたリンクを通って書く先は分からないので断る。
        symlink(dirs.root.join("missing"), dirs.root.join("work/dangling")).unwrap();
        assert!(for_write(dirs.roots(&[]), "dangling/x").is_err());
        assert!(for_write(dirs.roots(&[]), "dangling").is_err());
    }

    #[test]
    fn 字の前方一致では中にしない() {
        let dirs = Dirs::new();
        // `/…/work` と `/…/workbench` は別の場所。
        std::fs::create_dir_all(dirs.root.join("workbench")).unwrap();
        std::fs::write(dirs.root.join("workbench/x.txt"), "隣").unwrap();
        let text = dirs.root.join("workbench/x.txt");
        assert!(is_outside(
            &existing(dirs.roots(&[]), &text.to_string_lossy()).unwrap()
        ));
        assert!(is_outside(
            &for_write(
                dirs.roots(&[]),
                &dirs.root.join("workbench/y").to_string_lossy()
            )
            .unwrap()
        ));
        // 追加フォルダ `added` と `added2` も同じ。
        std::fs::create_dir_all(dirs.root.join("added2")).unwrap();
        let added = vec![dirs.root.join("added")];
        assert!(is_outside(
            &for_write(
                dirs.roots(&added),
                &dirs.root.join("added2/z").to_string_lossy()
            )
            .unwrap()
        ));
    }

    #[test]
    fn チルダはホームに展開する() {
        let dirs = Dirs::new();
        std::fs::write(dirs.root.join("home/.zshrc"), "x").unwrap();
        let zshrc = existing(dirs.roots(&[]), "~/.zshrc").unwrap();
        assert_eq!(zshrc.path, dirs.root.join("home/.zshrc"));
        assert!(is_outside(&zshrc));
        assert_eq!(
            existing(dirs.roots(&[]), "~").unwrap().path,
            dirs.root.join("home")
        );
        // ホームが分からなければ使えない。
        let roots = Roots {
            home: None,
            ..dirs.roots(&[])
        };
        assert!(existing(roots, "~/.zshrc").is_err());
    }

    #[test]
    fn ネットワークの形はファイルシステムに触らずにネットワークとする() {
        let dirs = Dirs::new();
        for raw in [
            "\\\\fileserver\\share\\a.txt",
            "smb://fileserver/share/a.txt",
            "afp://nas.local/x",
        ] {
            let located = existing(dirs.roots(&[]), raw).unwrap();
            assert!(located.is_network(), "{raw}");
            assert_eq!(located.path, PathBuf::from(raw));
            assert!(
                for_write(dirs.roots(&[]), raw).unwrap().is_network(),
                "{raw}"
            );
        }
        // `//x`・`///x` は Unix ではふつうの絶対パス、手元の一時フォルダはネットワークではない。
        assert!(!is_network_form("//fileserver/share/a.txt"));
        assert!(!is_network_form("///etc/hosts"));
        assert!(!is_network_form("C://x"));
        let doubled = format!("/{}", dirs.root.join("outside/x.txt").display());
        let local = existing(dirs.roots(&[]), &doubled).unwrap();
        assert_eq!(local.path, dirs.root.join("outside/x.txt"));
        assert!(is_outside(&local) && !local.is_network());
        let doubled_work = format!("/{}", dirs.root.join("work/src/a.rs").display());
        assert!(!is_outside(
            &existing(dirs.roots(&[]), &doubled_work).unwrap()
        ));
        let local = existing(
            dirs.roots(&[]),
            &dirs.root.join("outside/x.txt").to_string_lossy(),
        )
        .unwrap();
        assert!(is_outside(&local) && !local.is_network());
    }
}
