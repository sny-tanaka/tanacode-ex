//! フォルダごとのコピー・移動・展開・パッチで、文に名前の出ないファイルが置かれる所を調べます。
//!
//! 写す元かアーカイブの中身を一覧し、確かめる名前（`delegation::sensitive_path`）の物だけを置く先のパスにして、
//! ふつうの書き込みと同じ表（`Checker::place`）に通します。ほかの名前だけなら今までどおり聞きません。
//!
//! 次の物は、エージェントの動きを確認なしに変えられないので調べません。
//!
//! - 一時フォルダへ置く物。一時フォルダから作業フォルダへ写すときに調べる。
//! - 一時フォルダのほかにある物を、作業フォルダの中の新しい場所へ写す物。元を書くときに確認を通っていて、今ある設定も
//!   変わらない。作業フォルダの最上位に来る物は、置くだけで効くので調べる。
//! - 今ある物と同じ中身の物と、`node_modules` の中（パッケージの道具が確認なしに書く所）。

use super::files::{WILDCARDS, lexical, small};
use super::{Checker, ITEM, State};
use crate::command_places::{Spot, wildcard};
use crate::delegation::{self, CommandRisk, SensitivePath};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// パッケージの道具が確認なしに書くフォルダ。中の物は、設定や指示として読まれない。
const PACKAGES: &str = "node_modules";
/// この文の中でした、コピーと展開をたどる深さの上限。
const MAX_STEPS: usize = 8;
/// 中身を読むパッチの大きさの上限（バイト）。
const MAX_PATCH: u64 = 2_000_000;

/// 写す元と写す先の決まり。
pub(super) struct Bulk<'a> {
    pub sources: Vec<&'a String>,
    pub target: &'a str,
    pub lands: Lands,
    /// フォルダの中まで写すか。
    pub recursive: bool,
    /// リンクの先まで写すか。
    pub follows: bool,
    /// 元のパスの形のまま写すか（`cp --parents`・`rsync -R`）。
    pub keeps_path: bool,
    /// 写さない名前（`rsync --exclude`）。
    pub excluded: Vec<Excluded>,
}

/// フォルダを写したときの、中身の行き先。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lands {
    /// 先がフォルダなら、中に元と同じ名前でできる。無ければ中身が直に入る（`cp`・`mv`）。元が `/` で終わるときは
    /// macOS と Linux で違うので両方を見る。
    Inside,
    /// 元が `/` で終わるときだけ中身が直に入る（`rsync`）。
    BySlash,
    /// いつも中身が直に入る（`ditto`）。
    Contents,
}

/// アーカイブの展開。
pub(super) struct Extraction<'a> {
    /// 標準入力から読むなら `None`。
    pub archive: Option<&'a str>,
    pub zip: bool,
    pub folder: &'a str,
    /// 取り出す物（空なら全部）。
    pub members: &'a [String],
    /// 名前の頭から外すフォルダの数（分からなければ `None`）。
    pub strip: Option<usize>,
    /// フォルダを作らず、ファイルだけを並べるか（`unzip -j`）。
    pub flat: bool,
    pub excluded: Vec<Excluded>,
}

/// 写さない 1 つの名前。ワイルドカードと途中の `/` のある書き方は使わない（写す物として調べる）。
#[derive(Clone)]
pub(super) struct Excluded {
    name: String,
    /// 写すフォルダの直下だけか（`/` で始まる）。
    pub(super) top: bool,
    /// フォルダだけか（`/` で終わる）。
    folder: bool,
}

impl Excluded {
    /// `slashes` なら、前後の `/` の意味が決まっている（`rsync`）。`tar` は種類によって違うので、名前だけの書き方を使う。
    pub(super) fn of(patterns: &[&String], slashes: bool) -> Vec<Self> {
        // `!` は、そこまでの指定を取り消す。
        if patterns.iter().any(|pattern| *pattern == "!") {
            return Vec::new();
        }
        let read = |pattern: &&String| {
            let folder = slashes && pattern.ends_with('/');
            let text = if folder {
                pattern.trim_end_matches('/')
            } else {
                pattern.as_str()
            };
            let bare = text.strip_prefix('/').filter(|_| slashes);
            let name = bare.unwrap_or(text);
            let plain = !name.is_empty() && !name.contains(['/', '\\', '*', '?', '[']);
            plain.then(|| Self {
                name: name.to_owned(),
                top: bare.is_some(),
                folder,
            })
        };
        patterns.iter().filter_map(read).collect()
    }

    /// `inside` は写すフォルダからの相対パス。`is_folder` は最後の名前がフォルダか。
    fn hits(&self, inside: &Path, is_folder: bool) -> bool {
        let count = inside.components().count();
        inside.iter().enumerate().any(|(at, part)| {
            part.to_str() == Some(self.name.as_str())
                && (at == 0 || !self.top)
                && (!self.folder || at + 1 < count || is_folder)
        })
    }
}

/// 写す物か展開する物の出どころ。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Origin {
    Folder(PathBuf),
    Archive {
        file: PathBuf,
        zip: bool,
        strip: usize,
        flat: bool,
    },
}

/// 一覧で見つけた、確かめる名前の物。
struct Found {
    /// 一覧を始めたフォルダからの相対パス。
    inside: PathBuf,
    /// 今ある実物。アーカイブの中の物と、この文の中で作る物は `None`。
    real: Option<PathBuf>,
    /// 一時フォルダのほかに今ある物か（書いたときに確認を通っている）。
    vetted: bool,
}

/// 一覧の範囲。
struct Look<'a> {
    /// 一覧を始めたフォルダの下で当たる名前の並び（無ければ全部）。
    pattern: &'a [String],
    recursive: bool,
    follows: bool,
    /// 一時フォルダのほかに今ある物は調べない。
    skips_vetted: bool,
    /// `*` が `.` で始まる名前にも当たるか。
    dots: bool,
    /// 頭からこの数までの名前は、置く先に残らないことがある。
    loose: usize,
}

const EVERYTHING: Look<'static> = Look {
    pattern: &[],
    recursive: true,
    follows: false,
    skips_vetted: false,
    dots: true,
    loose: 0,
};

impl Look<'_> {
    /// 並びのどこに当たるかが決まらない（どの深さの名前にもなる）か。
    fn anywhere(&self) -> bool {
        self.pattern
            .iter()
            .any(|part| part.contains(ITEM) || part.contains("**"))
    }

    /// 中を 1 つずつ見なくてよい `.git` のフォルダか。
    fn closes(&self, inside: &Path) -> bool {
        inside.components().count() > self.loose
            && inside
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(".git"))
    }

    fn admits(&self, inside: &Path) -> bool {
        if inside.iter().skip(self.loose).any(|name| name == PACKAGES) {
            return false;
        }
        if self.anywhere() {
            return true;
        }
        let matched = inside.iter().zip(self.pattern).all(|(name, pattern)| {
            name.to_str().is_none_or(|name| {
                wildcard(pattern, name)
                    && (self.dots || pattern.starts_with('.') || !name.starts_with('.'))
            })
        });
        matched && (self.recursive || inside.components().count() <= self.pattern.len())
    }
}

impl Checker<'_> {
    /// フォルダごとか、ワイルドカードと一覧の出力で写す物を調べる。
    pub(super) fn bring(&mut self, state: &State, bulk: &Bulk) {
        for cwd in &starts(state) {
            let Some(to) = self.around.absolute(cwd, bulk.target) else {
                continue;
            };
            for source in &bulk.sources {
                if self.paths_over() {
                    return self.unreadable();
                }
                if let Some(from) = self.around.absolute(cwd, source) {
                    self.bring_one(source, &from, &to, bulk);
                }
            }
        }
    }

    fn bring_one(&mut self, text: &str, from: &Path, to: &Path, bulk: &Bulk) {
        let whole = self.located(from);
        let is_open = |part: &Component| {
            let part = part.as_os_str().to_string_lossy();
            part.contains(WILDCARDS) || part.contains(ITEM)
        };
        let root: PathBuf = whole.components().take_while(|it| !is_open(it)).collect();
        let pattern: Vec<String> = whole
            .components()
            .skip_while(|it| !is_open(it))
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        let slash = text.ends_with('/');
        let contents = text.ends_with("/.") || matches!(text, "." | "..") || text.ends_with("/..");
        // 先が無ければ、この文の中で作るかもしれないのでどちらも見る。
        let is_here = to.is_dir() && !self.is_removed(to);
        let (named, direct) = match bulk.lands {
            _ if contents => (false, true),
            Lands::Inside => (true, slash || !is_here),
            Lands::BySlash => (!slash, slash),
            Lands::Contents => (false, true),
        };
        // 一覧の相対パスの頭からいくつ外して、どこへ置くか。
        let mut bases: Vec<(PathBuf, usize)> = Vec::new();
        if pattern.is_empty() {
            if let Some(name) = whole.file_name().filter(|_| named) {
                bases.push((to.join(name), 0));
            }
            if direct {
                bases.push((to.to_path_buf(), 0));
            }
        } else {
            bases.push((to.to_path_buf(), pattern.len() - 1));
            if direct {
                bases.push((to.to_path_buf(), pattern.len()));
            }
        }
        if bulk.keeps_path {
            for path in [text, text.rsplit("/./").next().unwrap_or(text)] {
                let kept: PathBuf = Path::new(path)
                    .components()
                    .filter(|part| matches!(part, Component::Normal(_)) && !is_open(part))
                    .collect();
                // 途中のフォルダの名前は、写す先のパスとしてまだ調べていない。
                let entry = if pattern.is_empty() {
                    kept.clone()
                } else {
                    kept.join(ITEM)
                };
                if self.is_guarded(&entry) && self.lands_at_work(to) {
                    self.place(&to.join(entry), super::Role::Write, false);
                }
                bases.push((to.join(kept), 0));
            }
        }
        // 後ろの部分で、写した先からさらに写すことがある。
        let copied: Vec<(Origin, PathBuf)> = bases
            .iter()
            .map(|(base, _)| (Origin::Folder(root.clone()), self.located(base)))
            .collect();
        // 1 つのファイルの名前は文に出ているので、写す先のパスとして調べてある。
        let lists = bulk.recursive || !pattern.is_empty();
        if lists && self.lands_at_work(to) {
            let look = Look {
                pattern: &pattern,
                recursive: bulk.recursive,
                follows: bulk.follows,
                skips_vetted: bases.iter().all(|(base, _)| self.is_new_folder(base)),
                dots: self.dots,
                loose: if pattern
                    .iter()
                    .any(|part| part.contains(ITEM) || part.contains("**"))
                {
                    usize::MAX
                } else {
                    bases
                        .iter()
                        .map(|(_, skip)| *skip)
                        .max()
                        .unwrap_or_default()
                },
            };
            let mut found = Vec::new();
            if !self.collect(&root, Path::new(""), &look, &mut Vec::new(), &mut found) {
                self.ask_judge(CommandRisk::UnlistedFiles);
            }
            for found in &found {
                let count = found.inside.components().count();
                for (base, skip) in &bases {
                    let last = match (look.anywhere(), bulk.recursive) {
                        (false, _) => *skip,
                        (true, true) => count.saturating_sub(1),
                        // フォルダの形は残らない。
                        (true, false) => count - 1,
                    };
                    let first = if look.anywhere() && !bulk.recursive {
                        last
                    } else {
                        *skip
                    };
                    for skip in first..=last {
                        self.bring_found(found, base, skip, bulk);
                    }
                }
            }
        }
        self.copies.extend(copied);
    }

    fn bring_found(&mut self, found: &Found, base: &Path, skip: usize, bulk: &Bulk) {
        let inside: PathBuf = found.inside.iter().skip(skip).collect();
        let Some(entry) = inside.iter().next() else {
            return;
        };
        // `find -name` で絞った名前。
        let chosen = self.item_names.is_empty()
            || entry.to_str().is_none_or(|entry| {
                self.item_names
                    .iter()
                    .any(|pattern| wildcard(pattern, entry))
            });
        let is_folder = found.real.as_ref().is_some_and(|real| real.is_dir());
        if chosen && !bulk.excluded.iter().any(|it| it.hits(&inside, is_folder)) {
            self.land(found, &base.join(inside));
        }
    }

    /// 展開する物を調べる。
    pub(super) fn extract(&mut self, state: &State, extraction: &Extraction) {
        for cwd in &starts(state) {
            let Some(to) = self.around.absolute(cwd, extraction.folder) else {
                continue;
            };
            let file = extraction
                .archive
                .and_then(|file| self.around.absolute(cwd, file));
            let origin = file.zip(extraction.strip).map(|(file, strip)| {
                let file = self.located(&file);
                Origin::Archive {
                    file,
                    zip: extraction.zip,
                    strip,
                    flat: extraction.flat,
                }
            });
            if self.lands_at_work(&to) {
                let mut found = Vec::new();
                let listed = origin.as_ref().is_some_and(|origin| {
                    self.collect_from(
                        origin,
                        Path::new(""),
                        &EVERYTHING,
                        &mut Vec::new(),
                        &mut found,
                    )
                });
                if !listed {
                    self.ask_judge(CommandRisk::UnlistedFiles);
                }
                for found in &found {
                    let wanted = extraction.strip != Some(0)
                        || extraction.flat
                        || extraction.members.is_empty()
                        || extraction.members.iter().any(|member| {
                            member.contains(WILDCARDS)
                                || strip(&found.inside, &names_only(Path::new(member))).is_some()
                        });
                    let is_out = |it: &Excluded| it.hits(&found.inside, false);
                    if wanted && !extraction.excluded.iter().any(is_out) {
                        self.land(found, &to.join(&found.inside));
                    }
                }
            }
            if let Some(origin) = origin {
                let to = self.located(&to);
                self.copies.insert((origin, to));
            }
        }
    }

    /// この文の中でアーカイブに入れた物を覚える。`replaces` なら、今ある中身は残らない。
    pub(super) fn pack(
        &mut self,
        state: &State,
        archive: &str,
        folder: &str,
        sources: &[String],
        replaces: bool,
    ) {
        for cwd in &starts(state) {
            let Some(file) = self.around.absolute(cwd, archive) else {
                continue;
            };
            let file = self.resolved(&file);
            if replaces {
                self.packs.insert((file.clone(), None));
            }
            for source in sources {
                let whole = Path::new(folder).join(source);
                let Some(from) = self.around.absolute(cwd, &whole.to_string_lossy()) else {
                    continue;
                };
                let closed = |part: &Component| {
                    !part.as_os_str().to_string_lossy().contains(WILDCARDS)
                        && !part.as_os_str().to_string_lossy().contains(ITEM)
                };
                let from: PathBuf = from.components().take_while(closed).collect();
                let inside: PathBuf = Path::new(source).components().take_while(closed).collect();
                let entry = (self.located(&from), names_only(&inside));
                self.packs.insert((file.clone(), Some(entry)));
            }
        }
    }

    /// パッチが書き換えるファイルを調べる。`text` は中身（分からなければ `None`）。
    pub(super) fn patched(&mut self, state: &State, text: Option<&str>, strips: Option<usize>) {
        let Some((text, strips)) = text.zip(strips) else {
            return self.ask_judge(CommandRisk::UnlistedFiles);
        };
        for name in patch_names(text) {
            let inside: PathBuf = names_only(Path::new(&name)).iter().skip(strips).collect();
            if !self.is_guarded(&inside) {
                continue;
            }
            for cwd in &starts(state) {
                self.place(&cwd.join(&inside), super::Role::Write, false);
            }
        }
    }

    /// パッチのファイルの中身。この文の中で書いた物も含む。
    pub(super) fn patch_text(&self, state: &State, file: &str) -> Option<String> {
        // 今いるかもしれないフォルダが 2 つ以上あると、どれを読むか決まらない。
        let [cwd] = state.cwds.as_deref()? else {
            return None;
        };
        let path = self.around.absolute(cwd, file)?;
        let key = self.resolved(&path);
        match self.written.get(&key) {
            Some(text) => text.clone(),
            None if self.made.contains(&key) => None,
            None => crate::command_places::text_of(&path, MAX_PATCH),
        }
    }

    /// 見つけた物を `path` に置くのを調べる。
    fn land(&mut self, found: &Found, path: &Path) {
        let Some(Spot::Work(facts)) = self.around.spot(path) else {
            return;
        };
        if facts.relative.iter().any(|name| name == PACKAGES) {
            return;
        }
        let is_here = path.symlink_metadata().is_ok() && !self.is_removed(path);
        if found.vetted && !is_here && !self.takes_effect(&facts.relative) {
            return;
        }
        let unchanged = is_here
            && !self.moved
            && !self.updated
            && found.real.as_ref().is_some_and(|real| {
                !self.made.contains(&self.resolved(real)) && crate::command_places::same(real, path)
            });
        if !unchanged {
            self.place(path, super::Role::Write, false);
        }
    }

    /// 作業フォルダの最上位の設定になる場所か。
    fn takes_effect(&self, relative: &Path) -> bool {
        relative.components().count() == 1
            || relative
                .iter()
                .next()
                .is_some_and(|first| self.is_guarded(Path::new(first)))
    }

    /// 書くと確認の必要な名前か（ビルドの定義は、作業フォルダでは確かめない）。
    fn is_guarded(&self, inside: &Path) -> bool {
        delegation::sensitive_path(inside)
            .is_some_and(|kind| kind != SensitivePath::BuildDefinition)
            || (delegation::git_layout_at_root(inside)
                && !crate::delegation_facts::has_git_dir(&self.around.workspace))
    }

    fn lands_at_work(&self, path: &Path) -> bool {
        matches!(self.around.spot(path), Some(Spot::Work(_)))
    }

    /// 作業フォルダの中の、まだ無い場所か。
    fn is_new_folder(&self, path: &Path) -> bool {
        (path.symlink_metadata().is_err() || self.is_removed(path))
            && matches!(
                self.around.spot(path),
                Some(Spot::Work(facts)) if !facts.relative.as_os_str().is_empty()
            )
    }

    /// この文の前の部分で消した物か。
    fn is_removed(&self, path: &Path) -> bool {
        if self.removed.is_empty() {
            return false;
        }
        let path = self.resolved(path);
        self.removed.iter().any(|removed| path.starts_with(removed))
    }

    fn collect_from(
        &self,
        origin: &Origin,
        prefix: &Path,
        look: &Look,
        steps: &mut Vec<PathBuf>,
        out: &mut Vec<Found>,
    ) -> bool {
        match origin {
            Origin::Folder(root) => self.collect(root, prefix, look, steps, out),
            Origin::Archive {
                file,
                zip,
                strip,
                flat,
            } => {
                let mut names = Vec::new();
                let complete = self.members(file, *zip, steps, &mut names);
                for name in names {
                    let count = name.components().count();
                    let skip = if *flat { count.max(1) - 1 } else { *strip };
                    let rest: PathBuf = name.iter().skip(skip).collect();
                    if rest.as_os_str().is_empty() {
                        continue;
                    }
                    let inside = prefix.join(rest);
                    if self.is_guarded(&inside) && look.admits(&inside) {
                        out.push(Found {
                            inside,
                            real: None,
                            vetted: false,
                        });
                    }
                }
                complete
            }
        }
    }

    /// `root` の下の、確かめる名前の物を集める。この文の中で書く物・写す物・展開する物も含む。全部を見られなければ偽。
    fn collect(
        &self,
        root: &Path,
        prefix: &Path,
        look: &Look,
        steps: &mut Vec<PathBuf>,
        out: &mut Vec<Found>,
    ) -> bool {
        // 自分の中へ写した物には、同じ名前しか無い。
        if steps.iter().any(|step| step == root) {
            return true;
        }
        if steps.len() >= MAX_STEPS || self.is_over() {
            return false;
        }
        steps.push(root.to_path_buf());
        let mut complete = true;
        let vetted = matches!(
            self.around.spot(root),
            Some(Spot::Work(_) | Spot::Outside(_))
        );
        if !(vetted && look.skips_vetted) {
            let (found, all) = self.around.names_below(
                root,
                look.follows,
                &|inside| look.admits(&prefix.join(inside)),
                &|inside| look.closes(&prefix.join(inside)),
                &|inside| self.is_guarded(&prefix.join(inside)),
            );
            complete &= all;
            out.extend(found.into_iter().map(|inside| Found {
                real: Some(root.join(&inside)),
                inside: prefix.join(inside),
                vetted,
            }));
        }
        for made in &self.made {
            let Some(rest) = strip(made, root).filter(|rest| !rest.as_os_str().is_empty()) else {
                continue;
            };
            let inside = prefix.join(rest);
            if self.is_guarded(&inside) && look.admits(&inside) {
                out.push(Found {
                    inside,
                    real: None,
                    vetted: false,
                });
            }
        }
        for (origin, to) in &self.copies {
            if let Some(rest) = strip(to, root) {
                complete &= self.collect_from(origin, &prefix.join(rest), look, steps, out);
            } else if let Some(rest) = strip(root, to) {
                complete &= match origin {
                    Origin::Folder(from) => {
                        self.collect(&from.join(rest), prefix, look, steps, out)
                    }
                    // アーカイブの中の 1 つのフォルダだけを写すときも、全部の名前で見る。
                    Origin::Archive { .. } => self.collect_from(origin, prefix, look, steps, out),
                };
            }
        }
        steps.pop();
        complete
    }

    /// アーカイブの中の名前。全部を読めなければ偽。
    fn members(
        &self,
        file: &Path,
        zip: bool,
        steps: &mut Vec<PathBuf>,
        out: &mut Vec<PathBuf>,
    ) -> bool {
        let key = self.resolved(file);
        let mut complete = true;
        let mut packed = false;
        let mut replaced = false;
        for (_, entry) in self.packs.iter().filter(|(file, _)| *file == key) {
            let Some((from, inside)) = entry else {
                replaced = true;
                continue;
            };
            packed = true;
            if self.is_guarded(inside) {
                out.push(inside.clone());
            }
            let mut found = Vec::new();
            // 展開するときに頭のフォルダを外すことがある。
            let look = Look {
                loose: usize::MAX,
                ..EVERYTHING
            };
            complete &= self.collect(from, inside, &look, steps, &mut found);
            out.extend(found.into_iter().map(|found| found.inside));
        }
        if replaced {
            return complete;
        }
        // 写したか移したアーカイブ。
        for (origin, to) in &self.copies {
            if let Origin::Folder(from) = origin
                && small(to) == key
                && steps.len() < MAX_STEPS
            {
                steps.push(to.clone());
                let found = self.members(from, zip, steps, out);
                steps.pop();
                return found;
            }
        }
        if self.made.contains(&key) && !packed {
            return false;
        }
        match self.around.archive_names(file, zip) {
            Some(names) => out.extend(names.iter().map(|name| names_only(Path::new(name)))),
            None => return packed && complete && file.symlink_metadata().is_err(),
        }
        complete
    }

    /// 今ある所までリンクを解いたパス。大文字と小文字は元のまま残す。
    pub(super) fn located(&self, path: &Path) -> PathBuf {
        let path = lexical(path);
        let mut rest: Vec<OsString> = Vec::new();
        let mut at = path.as_path();
        while let (Some(parent), Some(name)) = (at.parent(), at.file_name()) {
            rest.push(name.to_owned());
            if let Ok(real) = std::fs::canonicalize(parent) {
                return rest.iter().rev().fold(real, |path, name| path.join(name));
            }
            at = parent;
        }
        path
    }
}

/// 今いるかもしれないフォルダ。分からなければ、絶対パスだけを正しく読める `/` にする（相対パスは `Checker::path` が判定に回す）。
fn starts(state: &State) -> Vec<PathBuf> {
    state
        .cwds
        .clone()
        .unwrap_or_else(|| vec![PathBuf::from("/")])
}

/// `path` から `base` を外した残り（大文字と小文字を区別しない）。
fn strip(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for part in base.components() {
        let own = parts.next()?;
        let same = own.as_os_str() == part.as_os_str()
            || own.as_os_str().to_string_lossy().to_lowercase()
                == part.as_os_str().to_string_lossy().to_lowercase();
        if !same {
            return None;
        }
    }
    Some(parts.as_path().to_path_buf())
}

/// `/`・`.`・`..` を除いた名前だけのパス。
fn names_only(path: &Path) -> PathBuf {
    path.components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect()
}

/// パッチに出てくるファイルの名前（`a/` と `b/` は付けたまま）。
fn patch_names(text: &str) -> Vec<String> {
    const HEADS: [&str; 6] = [
        "--- ",
        "+++ ",
        "rename from ",
        "rename to ",
        "copy from ",
        "copy to ",
    ];
    let mut names = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // 中身の変わらない物（権限だけ・空のファイル）は、この行にだけ名前がある。
            let unquoted = unquote(rest);
            names.extend(unquoted.split([' ', '"']).map(str::to_owned));
            if let Some((_, second)) = unquoted.split_once(" b/") {
                names.push(format!("b/{second}"));
            }
            continue;
        }
        let Some((head, rest)) = HEADS
            .iter()
            .find_map(|head| Some((head, line.strip_prefix(head)?)))
        else {
            continue;
        };
        let name = unquote(rest.split('\t').next().unwrap_or_default());
        let name = name.trim_matches('"').trim_end();
        // `rename` と `copy` の行には `a/` が付かない。
        names.push(if head.starts_with(['-', '+']) {
            name.to_owned()
        } else {
            format!("a/{name}")
        });
    }
    names.sort();
    names.dedup();
    names
}

/// git が引用符の中に書く `\143` のような字を戻す。
fn unquote(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((first, after)) = rest.split_first() {
        let octal = (*first == b'\\')
            .then(|| after.get(..3))
            .flatten()
            .and_then(|digits| u8::from_str_radix(std::str::from_utf8(digits).ok()?, 8).ok());
        if let Some(byte) = octal {
            bytes.push(byte);
            rest = &after[3..];
        } else {
            bytes.push(*first);
            rest = after;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn パッチの中の名前を読む() {
        let names = patch_names(
            "diff --git a/x.sh b/x.sh\nold mode 100644\n--- a/src/a.rs\t2026\n+++ \"b/.cl\\141ude/x\"\n\
             rename to .mcp.json\n--foo\n",
        );
        for name in [
            "a/x.sh",
            "b/x.sh",
            "a/src/a.rs",
            "b/.claude/x",
            "a/.mcp.json",
        ] {
            assert!(names.iter().any(|it| it == name), "{name}: {names:?}");
        }
        assert!(!names.iter().any(|name| name.contains("foo")), "{names:?}");
    }

    #[test]
    fn 写さない名前を読む() {
        let patterns = [".git/", "/top", "*.log", "a/b", ".env"].map(str::to_owned);
        let excluded = Excluded::of(&patterns.iter().collect::<Vec<_>>(), true);
        let hits = |path: &str| excluded.iter().any(|it| it.hits(Path::new(path), false));
        for path in ["x/.git/config", "top/a", ".env", "x/.env"] {
            assert!(hits(path), "{path}");
        }
        for path in [".git", "x/top", "x.log", "a/b", ".env.local"] {
            assert!(!hits(path), "{path}");
        }
    }
}
