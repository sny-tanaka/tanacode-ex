//! コマンドが触るパスと、コマンドを動かす場所を調べます（ファイルシステムを見るのはここだけ）。
//!
//! 中か外かは、ファイルのツールと同じ `place` で決めます。一時フォルダは作業フォルダと同じに扱います。

use crate::delegation::{FileFacts, FileTarget, OutsideFacts, OwnWorktree};
use std::path::{Path, PathBuf};

/// コマンドを動かす周り。
#[derive(Clone, Debug)]
pub(crate) struct Surroundings {
    /// 作業フォルダ（シンボリックリンクを解いたもの）。
    pub workspace: PathBuf,
    pub added: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    /// 一時フォルダ（シンボリックリンクを解いたもの。先頭が `mktemp` の作る所）。
    pub temps: Vec<PathBuf>,
    /// 確認を出したエージェント自身の worktree。
    pub own: Option<OwnWorktree>,
    /// CLI が確認を出したエージェントの会話のために、長い結果を書き出したフォルダ（シンボリックリンクを解いたもの）。
    /// 読むだけなら確かめない。
    pub outputs: Vec<PathBuf>,
    /// ユーザーが登録した、確認なしに書いてよい `.claude/` の下のフォルダ（`output_folders`）。
    pub output_folders: Vec<String>,
}

/// パスの指す場所。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Spot {
    /// 作業フォルダか追加フォルダの中。
    Work(FileFacts),
    /// 一時フォルダの中（一時フォルダからの相対パス。空なら一時フォルダそのもの）。
    Temp(PathBuf),
    Outside(OutsideFacts),
    /// `/dev/null` など、読み書きしても何も残らない物。
    Device,
}

/// 読み書きしても何も残らない場所。
const DEVICES: [&str; 7] = [
    "/dev/null",
    "/dev/stdin",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "/dev/zero",
    "/dev/urandom",
];

/// 1 つのワイルドカードで調べる数の上限。
const MAX_MATCHES: usize = 2_000;
/// リンクを探して見る数の上限。
const MAX_VISITS: usize = 3_000;
/// 写すフォルダの中を一覧する数の上限。
const MAX_LISTED: usize = 30_000;
/// 写すフォルダの中で見つける、確かめる名前の数の上限。
const MAX_FOUND: usize = 2_000;
/// アーカイブの一覧の長さの上限（バイト）。
const MAX_LISTING: u64 = 8_000_000;
/// アーカイブの一覧を待つ時間の上限。
const MAX_LISTING_TIME: std::time::Duration = std::time::Duration::from_secs(2);
/// 中身を比べるファイルの大きさの上限（バイト）。
const MAX_COMPARED: u64 = 1_000_000;
/// git の小さなファイルを読む長さの上限（バイト）。
const MAX_SMALL_FILE: u64 = 4_096;
/// ワイルドカードを含む 1 つの名前の長さの上限。
const MAX_NAME: usize = 1_000;

impl Surroundings {
    pub(crate) fn new(
        workspace: &Path,
        added: &[PathBuf],
        home: Option<&Path>,
        own: Option<OwnWorktree>,
    ) -> Option<Self> {
        let mut temps: Vec<PathBuf> = Vec::new();
        for temp in [
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
            PathBuf::from("/private/tmp"),
        ] {
            if let Ok(temp) = std::fs::canonicalize(temp)
                // 一時フォルダが `/` やホームフォルダを指していたら、一時フォルダとして扱わない。
                && temp.components().count() > 1
                && home.is_none_or(|home| !home.starts_with(&temp))
                && !temps.contains(&temp)
            {
                temps.push(temp);
            }
        }
        Some(Self {
            workspace: std::fs::canonicalize(workspace).ok()?,
            added: added.to_vec(),
            home: home.map(Path::to_path_buf),
            temps,
            own,
            outputs: Vec::new(),
            output_folders: Vec::new(),
        })
    }

    /// 確かめずに読める、CLI の出力の置き場を足す。今は無いフォルダは足さない。
    pub(crate) fn with_outputs(mut self, folders: &[PathBuf]) -> Self {
        let real = folders
            .iter()
            .filter_map(|path| std::fs::canonicalize(path).ok());
        self.outputs.extend(real);
        self
    }

    /// ユーザーが登録した成果物の置き場を足す。
    pub(crate) fn with_output_folders(mut self, folders: Vec<String>) -> Self {
        self.output_folders = folders;
        self
    }

    /// `cwd` から見た `text` の絶対パス（`~` を開き、`..` は残す）。
    pub(crate) fn absolute(&self, cwd: &Path, text: &str) -> Option<PathBuf> {
        if text == "~" {
            return self.home.clone();
        }
        if let Some(rest) = text.strip_prefix("~/") {
            return Some(self.home.as_ref()?.join(rest));
        }
        if text.starts_with('~') {
            return None;
        }
        Some(cwd.join(text))
    }

    /// 絶対パス `path` の指す場所（シンボリックリンクと `..` を解く）。決められなければ `None`。
    pub(crate) fn spot(&self, path: &Path) -> Option<Spot> {
        let text = path.to_str()?;
        if DEVICES.contains(&text) || text.starts_with("/dev/fd/") {
            return Some(Spot::Device);
        }
        let roots = crate::place::Roots {
            workspace: &self.workspace,
            added: &self.added,
            home: self.home.as_deref(),
        };
        let located = crate::place::for_write(roots, text).ok()?;
        Some(match located.target {
            FileTarget::Root(facts) => Spot::Work(facts),
            FileTarget::Outside(outside) => match self
                .temps
                .iter()
                .find_map(|temp| outside.path.strip_prefix(temp).ok())
            {
                Some(inside) if !outside.network => Spot::Temp(inside.to_path_buf()),
                _ => Spot::Outside(outside),
            },
        })
    }

    /// 消す・移す物の場所。最後の名前がシンボリックリンクなら、指す先でなくリンクそのもの。
    pub(crate) fn entry_spot(&self, path: &Path) -> Option<Spot> {
        let text = path.to_str()?;
        let is_link = !text.ends_with('/')
            && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
        if !is_link {
            return self.spot(path);
        }
        let name = path.file_name()?;
        Some(match self.spot(path.parent()?)? {
            Spot::Work(facts) => Spot::Work(FileFacts {
                relative: facts.relative.join(name),
                ..facts
            }),
            Spot::Temp(inside) => Spot::Temp(inside.join(name)),
            Spot::Outside(outside) => Spot::Outside(OutsideFacts {
                path: outside.path.join(name),
                ..outside
            }),
            Spot::Device => Spot::Device,
        })
    }

    /// ワイルドカードを含む絶対パスに当たる物。多すぎるか読めなければ `None`。
    pub(crate) fn matches(&self, pattern: &Path) -> Option<Vec<PathBuf>> {
        let mut found = vec![PathBuf::new()];
        let mut expanded = false;
        // 最後の `/` は、フォルダだけに当たり、リンクの先を指す。
        let folders_only = pattern.to_str()?.ends_with('/');
        for part in pattern.components() {
            let name = part.as_os_str().to_str()?;
            if !name.contains(['*', '?', '[']) {
                // まだ無い名前も残す（繰り返しの変数に入ったワイルドカードの下へ書くことがある）。
                if expanded {
                    found.retain(|path| path.is_dir());
                }
                for path in &mut found {
                    path.push(name);
                }
                continue;
            }
            expanded = true;
            if name == "**" {
                found = all_folders(found)?;
                continue;
            }
            // `a**` はシェルによって当たり方が違う。長すぎる名前も調べない。
            if name.contains("**") || name.len() > MAX_NAME {
                return None;
            }
            let mut next = Vec::new();
            for folder in found {
                let Ok(entries) = std::fs::read_dir(&folder) else {
                    continue;
                };
                // macOS の bash の `.*` は `..` にも当たる。
                if name.starts_with('.') && wildcard(name, "..") {
                    next.push(folder.join(".."));
                }
                for entry in entries.flatten() {
                    let entry_name = entry.file_name();
                    if entry_name
                        .to_str()
                        .is_none_or(|entry| wildcard(name, entry))
                    {
                        next.push(folder.join(entry_name));
                    }
                    if next.len() > MAX_MATCHES {
                        return None;
                    }
                }
            }
            found = next;
        }
        if folders_only {
            found.retain(|path| path.is_dir());
            for path in &mut found {
                // 終わりに `/` を付ける。
                path.push("");
            }
        }
        Some(found)
    }

    /// `path` がシンボリックリンクか、下にリンクを含むか（調べきれなければ真）。無ければ偽。
    pub(crate) fn has_links(&self, path: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        meta.is_symlink() || (meta.is_dir() && any_below(path, |_, kind| kind.is_symlink()))
    }

    /// フォルダ `source` の中身を `target` へ写すと、`target` の下のリンクを通るか（調べきれなければ真）。
    pub(crate) fn meets_links(&self, source: &Path, target: &Path) -> bool {
        source.is_dir()
            && std::fs::symlink_metadata(target).is_ok()
            && any_below(source, |path, _| {
                path.strip_prefix(source).is_ok_and(|inside| {
                    std::fs::symlink_metadata(target.join(inside))
                        .is_ok_and(|meta| meta.is_symlink())
                })
            })
    }

    /// フォルダ `folder` の下の、`hit` に当たる物の相対パス。`admits` に当たらない物の下へは入らない。`follows` ならリンクの先へも
    /// 入る。`closed` に当たるフォルダは中へ入らず、それ 1 つを調べる。全部を見られなければ 2 つ目が偽。
    pub(crate) fn names_below(
        &self,
        folder: &Path,
        follows: bool,
        admits: &dyn Fn(&Path) -> bool,
        closed: &dyn Fn(&Path) -> bool,
        hit: &dyn Fn(&Path) -> bool,
    ) -> (Vec<PathBuf>, bool) {
        let mut found = Vec::new();
        if !folder.is_dir() {
            return (found, true);
        }
        let mut visits = 0;
        let mut rest = vec![PathBuf::new()];
        while let Some(inside) = rest.pop() {
            let Ok(entries) = std::fs::read_dir(folder.join(&inside)) else {
                return (found, false);
            };
            for entry in entries.flatten() {
                visits += 1;
                if visits > MAX_LISTED || found.len() > MAX_FOUND {
                    return (found, false);
                }
                let inside = inside.join(entry.file_name());
                if !admits(&inside) {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    return (found, false);
                };
                let is_folder =
                    kind.is_dir() || (follows && kind.is_symlink() && entry.path().is_dir());
                if is_folder && !closed(&inside) {
                    rest.push(inside);
                } else if hit(&inside) {
                    found.push(inside);
                }
            }
        }
        (found, true)
    }

    /// アーカイブの中の名前（展開する道具と同じ物に一覧を出させる）。読めなければ `None`。
    pub(crate) fn archive_names(&self, file: &Path, zip: bool) -> Option<Vec<String>> {
        let programs: &[(&str, &[&str])] = if zip {
            &[("unzip", &["-Z1"])]
        } else {
            &[("tar", &["-tf"])]
        };
        // 書く側を待つパイプと、終わりの無いデバイスは読まない。`unzip x` は `x.zip` も探す。
        let mut file = file.to_path_buf();
        if zip && file.symlink_metadata().is_err() {
            file.as_mut_os_string().push(".zip");
        }
        if !std::fs::metadata(&file).is_ok_and(|meta| meta.is_file()) {
            return None;
        }
        programs
            .iter()
            .find_map(|(program, args)| listed_by(program, args, &file))
    }

    /// `folder` で git を動かすとき、git が作業フォルダの中のファイルを設定として読まないか。上へたどって最初に見つかるのが
    /// ふつうの `.git` なら真で、git のディレクトリの形をした物が先にあれば偽。
    pub(crate) fn git_ready(&self, folder: &Path) -> bool {
        for folder in folder.ancestors() {
            if crate::delegation_facts::has_git_dir(folder) {
                return true;
            }
            if folder.join("HEAD").symlink_metadata().is_ok()
                || folder.join(".git").symlink_metadata().is_ok()
            {
                return false;
            }
        }
        false
    }

    /// `folder` の git の最上位。
    pub(crate) fn git_top(&self, folder: &Path) -> Option<PathBuf> {
        folder
            .ancestors()
            .find(|folder| folder.join(".git").symlink_metadata().is_ok())
            .map(Path::to_path_buf)
    }

    /// `folder` で今いるブランチ。
    pub(crate) fn branch(&self, folder: &Path) -> Option<String> {
        let git = self.git_top(folder)?.join(".git");
        let head = if git.is_dir() {
            git.join("HEAD")
        } else {
            let pointer = small_file(&git)?;
            let target = pointer.trim().strip_prefix("gitdir:")?.trim();
            git.parent()?.join(target).join("HEAD")
        };
        small_file(&head)?
            .trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_owned)
    }
}

/// 道具の出す名前の一覧。失敗するか、時間がかかりすぎるか、多すぎれば `None`。
fn listed_by(program: &str, args: &[&str], file: &Path) -> Option<Vec<String>> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .arg(file)
        // 日本語の名前があると、文字コードの決まらない macOS の tar は失敗を返す。
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let out = child.stdout.take()?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = out.take(MAX_LISTING + 1).read_to_end(&mut bytes);
        let _ = send.send(read.ok().map(|_| bytes));
    });
    let bytes = receive.recv_timeout(MAX_LISTING_TIME).ok().flatten();
    // 途中でやめた物は、ここで終わらせる。読み終えた物は終わっているので、結果は変わらない。
    let bytes = bytes.filter(|bytes| bytes.len() as u64 <= MAX_LISTING);
    if bytes.is_none() {
        let _ = child.kill();
    }
    let ended = child.wait().ok()?;
    let bytes = bytes.filter(|_| ended.success())?;
    Some(
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::to_owned)
            .collect(),
    )
}

/// 2 つが同じ中身のファイルか（動かせるかも比べる）。リンクなら同じ先を指すか。大きすぎれば偽。
pub(crate) fn same(one: &Path, other: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let (Ok(first), Ok(second)) = (
        std::fs::symlink_metadata(one),
        std::fs::symlink_metadata(other),
    ) else {
        return false;
    };
    if first.is_symlink() && second.is_symlink() {
        return std::fs::read_link(one).ok() == std::fs::read_link(other).ok();
    }
    first.is_file()
        && second.is_file()
        && first.len() == second.len()
        && first.len() <= MAX_COMPARED
        && first.permissions().mode() & 0o111 == second.permissions().mode() & 0o111
        && std::fs::read(one)
            .ok()
            .is_some_and(|bytes| std::fs::read(other).is_ok_and(|other| other == bytes))
}

/// 普通の小さなファイルの中身。
fn small_file(path: &Path) -> Option<String> {
    text_of(path, MAX_SMALL_FILE)
}

/// `limit` バイトまでの普通のファイルの中身。終わりの無いデバイスと、書く側を待つパイプは読まない。
pub(crate) fn text_of(path: &Path, limit: u64) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.is_file() && meta.len() <= limit {
        std::fs::read_to_string(path).ok()
    } else {
        None
    }
}

/// `folder` の下に `hit` に当たる物があるか。リンクの先へは入らず、数が多すぎるか読めなければ真。
fn any_below(folder: &Path, hit: impl Fn(&Path, std::fs::FileType) -> bool) -> bool {
    let mut visits = 0;
    let mut rest = vec![folder.to_path_buf()];
    while let Some(folder) = rest.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return true;
        };
        for entry in entries.flatten() {
            visits += 1;
            let Ok(kind) = entry.file_type() else {
                return true;
            };
            if visits > MAX_VISITS || hit(&entry.path(), kind) {
                return true;
            }
            if kind.is_dir() {
                rest.push(entry.path());
            }
        }
    }
    false
}

/// `**` に当たるフォルダ（始めのフォルダと、下の全部のフォルダ）。macOS の bash では `*` と同じ意味になるので、直下の
/// フォルダを指すリンクも含める。多すぎれば `None`。
fn all_folders(starts: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut visits = 0;
    for start in starts {
        let mut rest = vec![(start, true)];
        while let Some((folder, first)) = rest.pop() {
            for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                visits += 1;
                if visits > MAX_VISITS {
                    return None;
                }
                let kind = entry.file_type().ok()?;
                if kind.is_dir() {
                    rest.push((entry.path(), false));
                } else if first && kind.is_symlink() && entry.path().is_dir() {
                    found.push(entry.path());
                }
            }
            found.push(folder);
        }
    }
    Some(found)
}

/// `text` が `pattern` に当たるか。`[…]` はどの 1 文字にも当たるとみなす（広く当てて、確かめる物を増やす側に倒す）。
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    let mut parts: Vec<char> = Vec::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '[' && chars.clone().any(|c| c == ']') {
            let _ = chars.by_ref().find(|c| *c == ']');
            parts.push('?');
        } else {
            parts.push(c);
        }
    }
    let text: Vec<char> = text.chars().collect();
    // `at[i]` は、文字列の先頭 i 文字まで当たったか。
    let mut at = vec![false; text.len() + 1];
    at[0] = true;
    for part in parts {
        let mut next = vec![false; text.len() + 1];
        for i in 0..=text.len() {
            next[i] = match part {
                '*' => at[i] || (i > 0 && next[i - 1]),
                '?' => i > 0 && at[i - 1],
                c => i > 0 && at[i - 1] && c.eq_ignore_ascii_case(&text[i - 1]),
            };
        }
        at = next;
    }
    at[text.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ワイルドカードは大文字と小文字を分けずに当てる() {
        for (pattern, text, hit) in [
            ("*.rs", "a.rs", true),
            ("*.rs", "a.rsx", false),
            ("a?c", "ABC", true),
            ("[ab]*", "zz", true),
            ("*", "", true),
        ] {
            assert_eq!(wildcard(pattern, text), hit, "{pattern} {text}");
        }
    }
}
