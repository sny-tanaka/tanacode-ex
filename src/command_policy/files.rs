//! パスの調べ方と、ファイルを作る・移す・消すコマンド。

use super::bulk::{Bulk, Excluded, Extraction, Lands};
use super::inline::{harmless_awk, harmless_sed};
use super::options::{NONE, Options, Split, short};
use super::{
    CURRENT_BRANCH, Checker, ITEM, MAX_VALUES, Role, State, Stream, UNKNOWN, below, known, listing,
};
use crate::command_places::Spot;
use crate::delegation::{self, CommandRisk, OutsidePlace, RiskyCommand, SensitivePath};
use crate::irreversible::Irreversible;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

pub(super) const WILDCARDS: [char; 3] = ['*', '?', '['];
/// 覚えておくリンクの場所の数の上限。
const MAX_SUSPECTS: usize = 500;

impl Checker<'_> {
    /// 1 つのパスを、今いるかもしれないフォルダのどれから見ても調べる。
    pub(super) fn path(&mut self, state: &State, text: &str, role: Role) {
        if role == Role::Ignore || text.is_empty() || text == "-" {
            return;
        }
        if !known(text) {
            return self.unreadable();
        }
        let cwds = match &state.cwds {
            Some(cwds) => cwds.clone(),
            None if text.starts_with(['/', '~']) => vec![PathBuf::from("/")],
            None => return self.ask_judge(CommandRisk::OutsidePathArgument),
        };
        for cwd in cwds {
            let Some(path) = self.around.absolute(&cwd, text) else {
                self.unreadable();
                continue;
            };
            if text.contains(WILDCARDS) {
                self.wildcard(&path, role);
            } else {
                self.place(&path, role, false);
            }
        }
    }

    /// 書く名前がそのまま分かる 1 つの物を調べる。登録した成果物の置き場に書くのは、この書き方だけを通す。展開・取得・git など、
    /// できる物の名前がここで分からない書き方では使わない。
    pub(super) fn write_one(&mut self, state: &State, text: &str, role: Role) {
        self.single = !text.contains(WILDCARDS);
        self.path(state, text, role);
        self.single = false;
    }

    /// ワイルドカードに当たる物を 1 つずつ調べる（シンボリックリンクで外へ出る物があるため）。
    fn wildcard(&mut self, path: &Path, role: Role) {
        let folder: PathBuf = path
            .components()
            .take_while(|part| !part.as_os_str().to_string_lossy().contains(WILDCARDS))
            .collect();
        let everything = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().chars().all(|c| c == '*'));
        self.place(&folder.join(ITEM), role, everything);
        // この文の中で作ったリンクは、当たる物を探してもまだ見つからない。最後の名前を消すだけなら先へは入らない。
        let inner = path
            .parent()
            .is_some_and(|parent| parent.to_string_lossy().contains(WILDCARDS));
        let enters = role != Role::Delete || inner || path.to_string_lossy().ends_with('/');
        // フォルダを解くのはファイルを読むので、比べるリンクがあるときだけにする。
        if enters && role != Role::Meta && !self.suspects.is_empty() {
            let folder = self.resolved(&folder);
            if self.suspects.iter().any(|link| link.starts_with(&folder)) {
                self.ask_judge(CommandRisk::OutsidePathArgument);
            }
        }
        // 当たる物を探すのはファイルを読むので時間がかかる。上限の後は探さない。
        if self.paths_over() {
            return self.unreadable();
        }
        match self.around.matches(path) {
            Some(found) => {
                for path in found {
                    self.place(&path, role, false);
                }
            }
            // 全部を調べられないので安全としない。
            None => self.unreadable(),
        }
    }

    /// `everything` はフォルダの中の全部（`*`）を指すか。
    pub(super) fn place(&mut self, path: &Path, role: Role, everything: bool) {
        let checks = self.take_path();
        // 場所を調べるのはファイルを読むので、決まっていないときだけ調べる。
        self.changes |= !self.changes
            && matches!(role, Role::Write | Role::Make | Role::Delete)
            && !matches!(self.around.spot(path), Some(Spot::Device));
        if !checks {
            return self.unreadable();
        }
        if role == Role::Delete && self.removed.len() <= MAX_SUSPECTS {
            let removed = self.resolved(path);
            self.removed.insert(removed);
        }
        if matches!(role, Role::Write | Role::Make) {
            let made = self.resolved(path);
            self.made.insert(made);
        }
        let spot = if role == Role::Delete {
            self.around.entry_spot(path)
        } else {
            self.around.spot(path)
        };
        let Some(spot) = spot else {
            return self.ask_judge(CommandRisk::OutsidePathArgument);
        };
        if !matches!(role, Role::Ignore | Role::Meta)
            && matches!(spot, Spot::Work(_) | Spot::Temp(_))
            && self.may_be_link(path, role)
        {
            self.ask_judge(CommandRisk::OutsidePathArgument);
        }
        match role {
            Role::Ignore => {}
            Role::Meta | Role::Read | Role::Walk => self.reading(&spot, role),
            Role::Write | Role::Make | Role::Delete => {
                self.changing(path, &spot, role, everything);
            }
        }
    }

    /// この文の前の部分が、調べた時点では無かったリンクを `path` か途中に置いたかもしれないか。
    fn may_be_link(&self, path: &Path, role: Role) -> bool {
        let is_here = |path: &Path| path.symlink_metadata().is_ok();
        let folder_is_here = path.parent().is_none_or(is_here);
        // リンクそのものを消すときは、指す先に触らない。
        let entry = role == Role::Delete && !path.to_string_lossy().ends_with('/');
        let reads = matches!(role, Role::Read | Role::Walk);
        self.under_suspect(path, entry)
            || (self.moved && !(if entry { folder_is_here } else { is_here(path) }))
            || (self.updated && !reads && !folder_is_here)
    }

    /// `path` が、この文の中で作ったリンクの下か。`entry` ならリンクそのものは含めない。
    fn under_suspect(&self, path: &Path, entry: bool) -> bool {
        if self.suspects.is_empty() {
            return false;
        }
        [self.resolved(path), small(&lexical(path))]
            .iter()
            .any(|path| {
                self.suspects
                    .iter()
                    .any(|link| path.starts_with(link) && !(entry && path == link))
            })
    }

    /// 今ある所までリンクを解いたパス（大文字と小文字を区別しないため小文字にする）。最後の名前がリンクなら解かない。
    pub(super) fn resolved(&self, path: &Path) -> PathBuf {
        small(&self.located(path))
    }

    /// リンクが来たかもしれない場所を覚える。
    fn suspect(&mut self, state: &State, target: &str, sources: &[String]) {
        // 上限の後は、覚えても使う所が無い。
        if self.paths_over() {
            return self.unreadable();
        }
        let Some(cwds) = &state.cwds else {
            return self.unreadable();
        };
        let mut found = Vec::new();
        for cwd in cwds {
            let Some(path) = self.around.absolute(cwd, target) else {
                return self.unreadable();
            };
            // 先がフォルダなら、中に元と同じ名前でできる。中身だけを写す書き方もある。
            let here = self.resolved(&path);
            let whole = !path.is_dir()
                || self.removed.len() > MAX_SUSPECTS
                || self.removed.iter().any(|removed| here.starts_with(removed))
                || sources
                    .iter()
                    .any(|source| source.ends_with(['/', '.']) || source.contains(WILDCARDS));
            if whole {
                found.push(path.clone());
            }
            for source in sources {
                if let Some(name) = Path::new(source).file_name() {
                    found.push(path.join(name));
                }
            }
        }
        for path in found {
            self.suspects.insert(small(&lexical(&path)));
            self.suspects.insert(self.resolved(&path));
        }
        if self.suspects.len() > MAX_SUSPECTS {
            self.unreadable();
        }
    }

    fn reading(&mut self, spot: &Spot, role: Role) {
        let Spot::Outside(outside) = spot else {
            return;
        };
        if role == Role::Meta && !outside.network {
            return;
        }
        // CLI がこのエージェントのために書き出した長い結果（`Read` と同じ。`tools::Prepared::trusting`）。
        let outputs = &self.around.outputs;
        if !outside.network && outputs.iter().any(|dir| outside.path.starts_with(dir)) {
            return;
        }
        let home = self.around.home.as_deref();
        match delegation::outside_read_place(outside, home, role == Role::Walk) {
            Some(OutsidePlace::Sensitive(kind)) if kind.holds_secrets() => {
                self.ask_human(Irreversible::ReadSecret);
            }
            Some(_) => self.ask_judge(CommandRisk::OutsidePathArgument),
            // ホームの設定のフォルダをまとめて読むと、下にある資格情報も入る。
            None if role == Role::Walk
                && home.is_some_and(|home| holds_settings(&outside.path, home)) =>
            {
                self.ask_judge(CommandRisk::OutsidePathArgument);
            }
            None => {}
        }
    }

    fn changing(&mut self, path: &Path, spot: &Spot, role: Role, everything: bool) {
        if role != Role::Delete {
            self.spaced |= path.to_string_lossy().contains([' ', '\t', '\n']);
        }
        let home = self.around.home.as_deref();
        match spot {
            Spot::Device => {}
            Spot::Work(facts) => {
                if facts.relative.as_os_str().is_empty() {
                    if role == Role::Delete {
                        self.ask_judge(CommandRisk::WholeFolder);
                    }
                    return;
                }
                let git_dir = crate::delegation_facts::has_git_dir(&facts.root_dir);
                let folders: &[String] = if self.single {
                    &self.around.output_folders
                } else {
                    &[]
                };
                if let Some(kind) = delegation::sensitive_target(facts, home, git_dir, folders)
                    .filter(|kind| *kind != SensitivePath::BuildDefinition)
                {
                    self.ask_judge(CommandRisk::SensitivePath(kind));
                }
            }
            Spot::Temp(inside) => {
                let depth = inside.components().count();
                if role == Role::Delete && depth == 0 {
                    self.ask_human(Irreversible::OutsideChange);
                } else if role == Role::Delete && depth == 1 && everything {
                    // ほかのアプリの一時ファイルも消える。
                    self.ask_judge(CommandRisk::WholeFolder);
                } else if let Some(kind @ (SensitivePath::GitDir | SensitivePath::GitConfig)) =
                    delegation::sensitive_path(inside)
                {
                    self.ask_judge(CommandRisk::SensitivePath(kind));
                }
            }
            Spot::Outside(outside) => {
                let sensitive = delegation::changes_settings(outside, home);
                let exists = path.symlink_metadata().is_ok();
                match role {
                    Role::Make if exists => {}
                    Role::Make | Role::Write if !exists && !sensitive => {
                        self.ask_judge(CommandRisk::OutsidePathArgument);
                    }
                    _ => self.ask_human(Irreversible::OutsideChange),
                }
            }
        }
    }

    /// 今いるかもしれないフォルダが、どれも作業フォルダか一時フォルダの中か（リポジトリのコードを動かすとき）。
    pub(super) fn at_work(&mut self, state: &State) {
        let inside = state.cwds.as_ref().is_some_and(|cwds| {
            cwds.iter()
                .all(|cwd| matches!(self.around.spot(cwd), Some(Spot::Work(_) | Spot::Temp(_))))
        });
        if !inside {
            self.ask_judge(CommandRisk::OutsidePathArgument);
        }
    }

    /// 引数に外を指すパスがあれば判定に回す（どう使うか分からないコマンドで使う）。
    pub(super) fn outside_args(&mut self, state: &State, args: &[String]) {
        for value in args.iter().flat_map(|arg| path_pieces(arg)) {
            let outward =
                value.starts_with(['/', '~']) || value.split('/').any(|part| part == "..");
            for cwd in state.cwds.iter().flatten() {
                if !self.take_path() {
                    return self.unreadable();
                }
                // 中の名前でも、リンクなら外を指すことがある。
                if !outward && !value.contains('/') && !cwd.join(value).is_symlink() {
                    continue;
                }
                let spot = self
                    .around
                    .absolute(cwd, value)
                    .and_then(|path| self.around.spot(&path));
                let inside = match spot {
                    Some(Spot::Work(_) | Spot::Temp(_) | Spot::Device) => true,
                    Some(Spot::Outside(_)) => false,
                    None => !outward,
                };
                if !inside {
                    self.ask_judge(CommandRisk::OutsidePathArgument);
                }
            }
        }
    }

    pub(super) fn change_folder(&mut self, state: &mut State, args: &[String]) {
        let targets: Vec<&String> = args
            .iter()
            .filter(|arg| !["-P", "-L", "-q", "--"].contains(&arg.as_str()))
            .collect();
        let before = state.clone();
        let cwds = state.cwds.take();
        let text = match targets.as_slice() {
            [] => "~",
            [only] => only.as_str(),
            // zsh の `cd 旧 新` は、今のフォルダの名前の一部を置き換えて移る。
            _ => return,
        };
        // `cd -` と `cd +1` は前にいたフォルダ。
        if text.starts_with(['-', '+']) || !known(text) || text.contains(WILDCARDS) {
            return;
        }
        let cwds = match cwds {
            Some(cwds) => cwds,
            None if text.starts_with('/') => vec![PathBuf::from("/")],
            None => return,
        };
        let mut next = Vec::new();
        // オプションを付けた `cd` は、失敗するシェルがある。
        let mut certain = args.iter().all(|arg| arg == "--" || !arg.starts_with('-'));
        for cwd in cwds {
            let Some(path) = self.around.absolute(&cwd, text) else {
                return;
            };
            if let Ok(real) = std::fs::canonicalize(&path)
                && real.is_dir()
            {
                let enters = real
                    .metadata()
                    .is_ok_and(|meta| meta.permissions().mode() & 0o100 != 0);
                certain &= enters && !self.touched;
                // シェルはリンクの名前のまま今のフォルダを覚え、後の `cd ..` をその名前から数える。
                let named = lexical(&path);
                if named != real && named.is_dir() {
                    next.push(named);
                }
                next.push(real);
                continue;
            }
            // まだ無いフォルダ。この文の中で作るか、移れずに今の所に残る。
            certain = false;
            next.push(match self.around.spot(&path) {
                Some(Spot::Work(facts)) => facts.root_dir.join(facts.relative),
                Some(Spot::Temp(_)) => path,
                _ => return,
            });
        }
        next.sort();
        next.dedup();
        // 別のリポジトリへ移ると、前に切り替えたブランチとは限らない。
        let repository = |cwds: &[PathBuf]| -> Vec<Option<PathBuf>> {
            let mut tops: Vec<_> = cwds
                .iter()
                .map(|cwd| {
                    let real = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.clone());
                    self.around.git_top(&real)
                })
                .collect();
            tops.sort();
            tops.dedup();
            tops
        };
        if state.vars.contains_key(CURRENT_BRANCH)
            && repository(before.cwds.as_deref().unwrap_or_default()) != repository(&next)
        {
            state.vars.insert(CURRENT_BRANCH.to_owned(), None);
        }
        if !certain {
            self.failure = Some(before);
        }
        self.certain = certain;
        state.cwds = Some(next);
    }

    /// 1 つだけ取るオプションの値。2 つ以上あれば、どれが効くかを決めつけずに判定に回す。
    fn single(&mut self, split: &Split, options: &[&str]) -> Option<String> {
        let found = split.all(options);
        if found.len() > 1 {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
        found.first().map(|value| (*value).clone())
    }

    pub(super) fn make_temporary(&mut self, state: &State, args: &[String]) -> Stream {
        let split = Options {
            long: &["--directory", "--quiet"],
            long_valued: &["--suffix"],
            ..short("dqu", "tp")
        }
        .split(args);
        self.check_split(&split);
        let folder = self.single(&split, &["-p"]);
        for path in split.rest.iter().chain(&folder) {
            self.path(state, path, Role::Write);
        }
        let made = match (split.rest.first(), &folder, self.around.temps.first()) {
            (Some(template), ..) => template.clone(),
            (None, Some(folder), _) => below(folder),
            (None, None, Some(temp)) => below(&temp.to_string_lossy()),
            (None, None, None) => return Stream::data(),
        };
        Stream::items(vec![made])
    }

    /// 消すコマンド。
    pub(super) fn delete(&mut self, state: &State, name: &str, args: &[String]) {
        let options = match name {
            "rm" => Options {
                long: &["--force", "--recursive", "--verbose", "--dir"],
                ..short("rRfivdIPx", "")
            },
            "rmdir" => short("pv", ""),
            _ => NONE,
        };
        let split = options.split(args);
        self.check_split(&split);
        for path in &split.rest {
            self.path(state, path, Role::Delete);
            // だれの worktree を消すのかを判定への文で分ける。
            let own = self.around.own.as_ref();
            let refined = delegation::refine(RiskyCommand::Remove, std::slice::from_ref(path), own);
            if refined != RiskyCommand::Remove {
                self.ask_judge(CommandRisk::Known(refined));
            }
        }
    }

    /// 引数のファイルを作るか書き換えるコマンド。
    pub(super) fn create(&mut self, state: &State, name: &str, args: &[String]) {
        let options = match name {
            "mkdir" => Options {
                long: &["--parents", "--verbose"],
                ..short("pv", "m")
            },
            "touch" => short("acmh", "rtdA"),
            "tee" => Options {
                long: &["--append"],
                ..short("ai", "")
            },
            "chmod" | "chown" => short("RvfhPLH", ""),
            "gzip" | "gunzip" => short("#cdfkqrvnN", ""),
            "truncate" => short("c", "sr"),
            _ => NONE,
        };
        let split = options.split(args);
        self.check_split(&split);
        let (role, skip) = match name {
            "mkdir" => (Role::Make, 0),
            // 最初の引数は権限か持ち主。
            "chmod" | "chown" => (Role::Write, 1),
            _ => (Role::Write, 0),
        };
        let unpacks = (name == "gunzip" || (name == "gzip" && split.has("-d"))) && !split.has("-c");
        for path in split.rest.iter().skip(skip) {
            if ["mkdir", "touch", "tee"].contains(&name) {
                self.write_one(state, path, role);
            } else {
                self.path(state, path, role);
            }
            // 解凍すると、最後の拡張子を外した名前でできる。
            if unpacks && let Some((plain, _)) = path.rsplit_once('.') {
                self.path(state, plain, role);
            }
        }
        // フォルダの中か、中に書いてある名前でできる。
        if unpacks && split.has_any(&["-r", "-N"]) {
            self.ask_judge(CommandRisk::UnlistedFiles);
        }
        if name == "chown" {
            self.ask_judge(CommandRisk::Known(RiskyCommand::Privilege));
        }
    }

    pub(super) fn block_copy(&mut self, state: &State, args: &[String]) {
        for arg in args {
            match arg.split_once('=') {
                Some(("if", path)) => self.path(state, path, Role::Read),
                Some(("of", path)) => self.path(state, path, Role::Write),
                Some(("bs" | "count" | "skip" | "seek" | "conv" | "status", _)) => {}
                _ => self.ask_judge(CommandRisk::UnsafeOption),
            }
        }
    }

    /// 写す・移すコマンド（別のコンピュータへ送る物を含む）。
    pub(super) fn copy(&mut self, state: &State, name: &str, args: &[String]) {
        const TARGET: &[&str] = &["--target-directory"];
        let options = match name {
            "cp" => Options {
                long: &[
                    "--recursive",
                    "--force",
                    "--archive",
                    "--verbose",
                    "--parents",
                ],
                long_valued: TARGET,
                // `-l` は写さずに同じファイルを指すので入れない。
                ..short("RrafpPLHvncX", "t")
            },
            "mv" => Options {
                long: &["--force", "--verbose", "--no-clobber"],
                long_valued: TARGET,
                ..short("fvnih", "t")
            },
            "ln" => short("sfnvhFi", ""),
            "scp" => short("rpqCv3", "P"),
            "rsync" => Options {
                long: &[
                    "--archive",
                    "--verbose",
                    "--recursive",
                    "--delete",
                    "--dry-run",
                    "--progress",
                    "--stats",
                    "--checksum",
                    "--ignore-existing",
                    "--update",
                    "--human-readable",
                    "--mkpath",
                    "--links",
                ],
                long_valued: &["--exclude", "--include"],
                ..short("avzrRlptgoDhPnuciWxqHAXmLk", "")
            },
            _ => NONE,
        };
        let split = options.split(args);
        self.check_split(&split);
        let sends = ["rsync", "scp", "sftp"].contains(&name);
        let remote = |path: &str| {
            sends
                && (path.contains("://")
                    || path
                        .split_once(':')
                        .is_some_and(|(host, _)| !host.contains('/')))
        };
        let given = self.single(&split, &["-t", "--target-directory"]);
        let (sources, target) = match (given, split.rest.split_last()) {
            (Some(target), _) => (split.rest.as_slice(), Some(target)),
            (None, Some((last, sources))) if !sources.is_empty() => (sources, Some(last.clone())),
            _ => (split.rest.as_slice(), None),
        };
        if name == "sftp" || split.rest.iter().any(|path| remote(path)) {
            self.ask_judge(CommandRisk::Known(RiskyCommand::Network));
        }
        if target.as_ref().is_some_and(|target| remote(target)) {
            self.ask_human(Irreversible::SendFile);
        }
        for source in sources.iter().filter(|source| !remote(source)) {
            match name {
                "mv" => {
                    self.cwd_lost |= self.holds_cwd(state, source);
                    self.path(state, source, Role::Delete);
                    self.path(state, source, Role::Read);
                }
                "ln" if split.has("-s") => self.link(state, source, target.as_deref()),
                // 同じファイルに別の名前を付けるので、後で書き込むと元も変わる。
                "ln" => self.path(state, source, Role::Write),
                _ => self.path(state, source, Role::Walk),
            }
        }
        if let Some(target) = target.filter(|target| !remote(target)) {
            // `--parents` は、元のフォルダの形のまま写す。
            self.single = name == "cp"
                && !split.has("--parents")
                && sources
                    .iter()
                    .all(|source| self.is_plain_file(state, source));
            self.destination(state, sources, &target, name == "rsync");
            self.single = false;
            let rehearses = name == "rsync" && split.has_any(&["-n", "--dry-run"]);
            if !rehearses {
                let sources = sources.iter().filter(|source| !remote(source)).collect();
                self.bring_all(state, name, &split, sources, &target);
            }
            self.copy_written(state, sources, &target);
            if split.has("--delete") {
                self.path(state, &target, Role::Delete);
            }
        }
        let local: Vec<String> = sources
            .iter()
            .filter(|source| !remote(source))
            .cloned()
            .collect();
        if name == "ln" || local.iter().any(|source| self.brings_links(state, source)) {
            let target = split_target(&split, name);
            self.suspect(state, &target, &local);
        }
    }

    /// 写す物の中身を、名前の出ない物まで調べる（[`Self::bring`]）。
    fn bring_all(
        &mut self,
        state: &State,
        name: &str,
        split: &Split,
        sources: Vec<&String>,
        target: &str,
    ) {
        // `ln` は、ワイルドカードと一覧の出力に当たる物だけを見る（ほかの名前は文に出ている）。
        let open = |source: &&String| source.contains(WILDCARDS) || source.contains(ITEM);
        let sources: Vec<&String> = sources
            .into_iter()
            .filter(|source| name != "ln" || open(source))
            .collect();
        // `--include` があると、どちらが効くかは順で決まる。
        let mut excluded = if split.has_value(&["--include"]) {
            Vec::new()
        } else {
            Excluded::of(&split.all(&["--exclude"]), true)
        };
        // 元が `/` で終わらなければ、直下はフォルダそのものを指す。
        if sources.iter().any(|source| !source.ends_with('/')) {
            excluded.retain(|excluded| !excluded.top);
        }
        self.bring(
            state,
            &Bulk {
                sources,
                target,
                lands: match name {
                    "rsync" => Lands::BySlash,
                    "ditto" => Lands::Contents,
                    _ => Lands::Inside,
                },
                recursive: !["cp", "scp", "rsync"].contains(&name)
                    || split.has_any(&["-r", "-R", "-a", "--recursive", "--archive"]),
                follows: split.has_any(&["-L", "-k"]),
                keeps_path: split.has("--parents") || (name == "rsync" && split.has("-R")),
                excluded,
            },
        );
    }

    /// `source` がふつうのファイルだと分かるか。この文の中で書いた物も含む。文の中で消した・移した・作ったリンクがあると、
    /// 調べた時点と違う物になりうるので、分からないとする。
    fn is_plain_file(&self, state: &State, source: &str) -> bool {
        let settled = self.removed.is_empty() && self.suspects.is_empty();
        let Some(cwds) = state.cwds.as_ref().filter(|_| settled) else {
            return false;
        };
        !self.moved
            && !self.updated
            && cwds.iter().all(|cwd| {
                self.around.absolute(cwd, source).is_some_and(|path| {
                    path.is_file() || self.written.contains_key(&self.resolved(&path))
                })
            })
    }

    /// `source` が今いるフォルダか、その上のフォルダか。
    fn holds_cwd(&self, state: &State, source: &str) -> bool {
        state.cwds.iter().flatten().any(|cwd| {
            // 調べないだけで、今いるフォルダを失った扱いにはしない。後ろの相対パスを人に聞けなくなる。
            // 上限を超えた文は [`Self::finish`] で安全としない。
            if self.paths_over() {
                return false;
            }
            let Some(path) = self.around.absolute(cwd, source) else {
                return true;
            };
            let found = if source.contains(WILDCARDS) {
                match self.around.matches(&path) {
                    Some(found) => found,
                    None => return true,
                }
            } else {
                vec![path]
            };
            let here = [small(cwd), self.resolved(cwd)];
            found.iter().any(|path| {
                let moved = [small(&lexical(path)), self.resolved(path)];
                here.iter()
                    .any(|cwd| moved.iter().any(|path| cwd.starts_with(path)))
            })
        })
    }

    /// シンボリックリンクの指す先。リンクを置くフォルダから解く。
    fn link(&mut self, state: &State, source: &str, target: Option<&str>) {
        let bases = state.cwds.as_ref().and_then(|cwds| {
            cwds.iter()
                .map(|cwd| {
                    let Some(target) = target else {
                        return Some(cwd.clone());
                    };
                    let path = self.around.absolute(cwd, target)?;
                    if path.is_dir() {
                        Some(path)
                    } else {
                        path.parent().map(Path::to_path_buf)
                    }
                })
                .collect::<Option<Vec<_>>>()
        });
        if bases.is_none() {
            self.unreadable();
        }
        let from = State {
            vars: BTreeMap::new(),
            cwds: bases,
        };
        self.path(&from, source, Role::Read);
        // 外を指すリンクを作ると後ろの部分のパスが外へ出る。
        self.outside_args(&from, &[source.to_owned()]);
    }

    /// 移すか写す物がリンクか、中にリンクを含むか。
    fn brings_links(&self, state: &State, source: &str) -> bool {
        state.cwds.iter().flatten().any(|cwd| {
            if self.paths_over() {
                return true;
            }
            let Some(path) = self.around.absolute(cwd, source) else {
                return true;
            };
            // 前の部分で作ったリンクか、それを含むフォルダ。
            let inside = self.resolved(&path);
            if self.under_suspect(&path, false)
                || self.suspects.iter().any(|link| link.starts_with(&inside))
            {
                return true;
            }
            if source.contains(WILDCARDS) {
                self.around
                    .matches(&path)
                    .is_none_or(|found| found.iter().any(|path| self.around.has_links(path)))
            } else {
                self.around.has_links(&path)
            }
        })
    }

    /// この文の中で書いたファイルを写すか移したら、写した先も同じ中身とする。
    fn copy_written(&mut self, state: &State, sources: &[String], target: &str) {
        if self.written.is_empty() {
            return;
        }
        for source in sources {
            let text = state.cwds.iter().flatten().find_map(|cwd| {
                let path = self.around.absolute(cwd, source)?;
                self.written.get(&self.resolved(&path)).cloned()
            });
            if let Some(text) = text {
                let name = Path::new(source).file_name().and_then(|name| name.to_str());
                let inside = format!("{}/{}", target.trim_end_matches('/'), name.unwrap_or("."));
                self.note_written(state, &[target.to_owned(), inside], text, false);
            }
        }
    }

    /// 写す先。フォルダならその中に元と同じ名前でできる。`merges` なら今ある中身も書き換える（`rsync`）。
    fn destination(&mut self, state: &State, sources: &[String], target: &str, merges: bool) {
        let is_folder = state.cwds.iter().flatten().any(|cwd| {
            self.around
                .absolute(cwd, target)
                .is_some_and(|path| path.is_dir())
        });
        if !is_folder || merges {
            self.path(state, target, Role::Write);
        }
        if !is_folder {
            return;
        }
        for source in sources {
            if self.paths_over() {
                return self.unreadable();
            }
            // フォルダの中身を写すと、写す先の同じ名前のリンクを通ることがある。
            let meets = state.cwds.iter().flatten().any(|cwd| {
                let paths = self
                    .around
                    .absolute(cwd, source)
                    .zip(self.around.absolute(cwd, target));
                paths.is_some_and(|(from, to)| {
                    let inside = from.file_name().map(|name| to.join(name));
                    self.around.meets_links(&from, &to)
                        || inside.is_some_and(|to| self.around.meets_links(&from, &to))
                })
            });
            if meets {
                self.ask_judge(CommandRisk::OutsidePathArgument);
            }
            let name = Path::new(source).file_name().and_then(|name| name.to_str());
            match name.filter(|_| !source.ends_with("/.")) {
                Some(name) => {
                    let path = format!("{}/{name}", target.trim_end_matches('/'));
                    self.path(state, &path, Role::Write);
                }
                // `cp -R src/. 先` は中身を先のフォルダへ直に写す。
                None => self.path(state, &below(target), Role::Write),
            }
        }
    }

    pub(super) fn archive(&mut self, state: &State, name: &str, args: &[String]) -> Stream {
        match name {
            "tar" => self.tar(state, args),
            "zip" => {
                let split = short("rqj#yXv", "").split(args);
                self.check_split(&split);
                if let Some((archive, files)) = split.rest.split_first() {
                    self.path(state, archive, Role::Write);
                    for file in files {
                        self.path(state, file, Role::Walk);
                    }
                    self.pack(state, archive, "", files, false);
                }
            }
            _ => {
                let split = short("oqlnjvtpC", "d").split(args);
                self.check_split(&split);
                if let Some(archive) = split.rest.first() {
                    self.path(state, archive, Role::Read);
                }
                if !split.has_any(&["-l", "-v", "-t", "-p"]) {
                    let folder = self.single(&split, &["-d"]);
                    let folder = folder.as_deref().unwrap_or(".");
                    self.path(state, &below(folder), Role::Write);
                    self.extract(
                        state,
                        &Extraction {
                            archive: split.rest.first().map(String::as_str),
                            zip: true,
                            folder,
                            members: split.rest.get(1..).unwrap_or_default(),
                            strip: Some(0),
                            flat: split.has("-j"),
                            excluded: Vec::new(),
                        },
                    );
                    self.moved = true;
                }
            }
        }
        Stream::data()
    }

    fn tar(&mut self, state: &State, args: &[String]) {
        let mut args = args.to_vec();
        // `tar czf x` のように最初の `-` を省いた書き方。
        if let Some(first) = args
            .first_mut()
            .filter(|first| first.chars().all(|c| "ctxzjJvpkf".contains(c)))
        {
            first.insert(0, '-');
        }
        let split = Options {
            long: &["--create", "--extract", "--list", "--gzip", "--verbose"],
            long_valued: &["--exclude", "--strip-components", "--file", "--directory"],
            ..short("ctxzjJvpkOm", "fC")
        }
        .split(&args);
        self.check_split(&split);
        let folder = self.single(&split, &["-C", "--directory"]);
        let creates = split.has_any(&["-c", "--create"]);
        self.single(&split, &["-f", "--file"]);
        let archive = split.value(&["-f", "--file"]).map(String::as_str);
        for archive in split.all(&["-f", "--file"]) {
            let role = if creates { Role::Write } else { Role::Read };
            self.path(state, archive, role);
        }
        if creates {
            for path in split.rest.iter().chain(&folder) {
                self.path(state, path, Role::Walk);
            }
            if let Some(archive) = archive.filter(|archive| *archive != "-") {
                let folder = folder.as_deref().unwrap_or_default();
                self.pack(state, archive, folder, &split.rest, true);
            }
        } else if split.has_any(&["-x", "--extract"]) {
            for folder in split.all(&["-C", "--directory"]) {
                self.path(state, &below(folder), Role::Write);
            }
            if folder.is_none() {
                self.path(state, &below("."), Role::Write);
            }
            // `-O` は画面へ出すだけ。
            if !split.has("-O") {
                let strip = split.value(&["--strip-components"]);
                self.extract(
                    state,
                    &Extraction {
                        archive: archive.filter(|archive| *archive != "-"),
                        zip: false,
                        folder: folder.as_deref().unwrap_or("."),
                        members: &split.rest,
                        strip: strip.map_or(Some(0), |count| count.parse().ok()),
                        flat: false,
                        excluded: Excluded::of(&split.all(&["--exclude"]), false),
                    },
                );
            }
            self.moved = true;
        }
    }

    pub(super) fn xargs(&mut self, state: &State, args: &[String], stdin: &Stream) -> Stream {
        let mut at = 0;
        let mut replace = None;
        while let Some(option) = args.get(at).and_then(|arg| arg.strip_prefix('-')) {
            at += 1;
            let kind = option.chars().next().unwrap_or_default();
            if !option.is_empty() && option.chars().all(|c| "0rt".contains(c)) {
                continue;
            }
            if !"InPLd".contains(kind) || option.is_empty() {
                self.ask_judge(CommandRisk::UnsafeOption);
                self.tail(state, args);
                return Stream::data();
            }
            let value = if option.len() == 1 {
                at += 1;
                args.get(at - 1).cloned()
            } else {
                Some(option[1..].to_owned())
            };
            if kind == 'I' {
                replace = value.filter(|value| !value.is_empty());
            }
        }
        let command = args.get(at..).unwrap_or_default();
        if command.is_empty() {
            // 引用符とバックスラッシュを外して出す。
            let quotes = |item: &String| item.contains(['\'', '"', '\\']);
            return Stream {
                items: stdin
                    .items
                    .clone()
                    .filter(|items| !items.iter().any(quotes)),
                data: stdin.data,
                text: None,
            };
        }
        // 空白と引用符で分けて渡すので、分けた物を 1 つずつ調べる。
        let items = stdin
            .items
            .clone()
            .filter(|items| items.iter().all(|item| !item.contains(['\'', '"', '\\'])))
            .map(|items| -> Vec<String> {
                items
                    .iter()
                    .flat_map(|item| item.split_whitespace().chain([item.as_str()]))
                    .map(str::to_owned)
                    .collect()
            })
            .filter(|items| {
                !items.is_empty() && items.len() <= MAX_VALUES && !self.may_split(items)
            })
            .unwrap_or_else(|| vec![UNKNOWN.to_string()]);
        for item in items {
            let words: Vec<String> = match &replace {
                Some(mark) => command.iter().map(|arg| arg.replace(mark, &item)).collect(),
                None => command.iter().cloned().chain([item]).collect(),
            };
            self.command(&mut state.clone(), &words, &Stream::default());
        }
        Stream::data()
    }

    pub(super) fn find(&mut self, state: &State, args: &[String]) -> Stream {
        const FLAGS: [&str; 20] = [
            "-print",
            "-print0",
            "-not",
            "-o",
            "-or",
            "-a",
            "-and",
            "-empty",
            "-prune",
            "-depth",
            "-ls",
            "-true",
            "-false",
            "!",
            "(",
            ")",
            "-xdev",
            "-mount",
            "-readable",
            "-executable",
        ];
        const VALUED: [&str; 22] = [
            "-name",
            "-iname",
            "-path",
            "-ipath",
            "-wholename",
            "-regex",
            "-iregex",
            "-type",
            "-maxdepth",
            "-mindepth",
            "-mtime",
            "-mmin",
            "-atime",
            "-amin",
            "-ctime",
            "-size",
            "-newer",
            "-perm",
            "-user",
            "-group",
            "-printf",
            "-newermt",
        ];
        // 名前で絞る条件。
        const NARROWING: [&str; 6] = ["-name", "-iname", "-path", "-ipath", "-newer", "-regex"];
        let mut rest = args.iter().peekable();
        let mut follows = false;
        while let Some(option) =
            rest.next_if(|arg| ["-L", "-H", "-P", "-E", "-x", "-s"].contains(&arg.as_str()))
        {
            follows |= option == "-L";
        }
        let mut starts = Vec::new();
        while let Some(start) =
            rest.next_if(|arg| !arg.starts_with('-') && *arg != "!" && *arg != "(")
        {
            starts.push(start.clone());
        }
        if starts.is_empty() {
            starts.push(".".to_owned());
        }
        let mut narrowed = false;
        let mut negated = false;
        let mut deletes = false;
        let mut prints = false;
        let mut names: Vec<String> = Vec::new();
        let mut either = false;
        // 絞る条件より前の働きは全部に当たる。
        let mut early = false;
        let mut commands: Vec<(bool, Vec<String>)> = Vec::new();
        while let Some(arg) = rest.next() {
            let arg = arg.as_str();
            prints |= arg == "-ls" || arg == "-printf";
            if FLAGS.contains(&arg) {
                // `-o` の片側には絞る条件が効かない。
                narrowed &= arg != "-o" && arg != "-or";
                either |= arg == "-o" || arg == "-or";
                negated |= arg == "!" || arg == "-not";
            } else if VALUED.contains(&arg) {
                let value = rest.next().map_or("", String::as_str);
                // 当たらない物を選ぶ条件では絞れない。
                let selects = !std::mem::take(&mut negated);
                narrowed |=
                    selects && NARROWING.contains(&arg) && value.chars().any(char::is_alphanumeric);
                if selects && ["-name", "-iname"].contains(&arg) {
                    names.push(value.to_owned());
                }
            } else if arg == "-delete" {
                deletes = true;
                early |= !narrowed;
            } else if ["-exec", "-execdir", "-ok", "-okdir"].contains(&arg) {
                let mut command = Vec::new();
                let mut closed = false;
                for word in rest.by_ref() {
                    if word == ";" || word == "+" {
                        closed = true;
                        break;
                    }
                    command.push(word.clone());
                }
                if !closed {
                    self.unreadable();
                }
                early |= !narrowed;
                commands.push((arg.ends_with("dir"), command));
            } else {
                // `-fprint` などは次の引数へ書き出す。
                self.ask_judge(CommandRisk::UnsafeOption);
                if let Some(path) = rest.next() {
                    self.path(state, path, Role::Write);
                }
            }
        }
        narrowed &= !early;
        if either || early {
            names.clear();
        }
        self.touched |= deletes;
        // リンクの先へ入る物と、ワイルドカードに当たるリンクは追わない。
        if (deletes || !commands.is_empty())
            && (follows || starts.iter().any(|start| start.contains(WILDCARDS)))
        {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
        for start in &starts {
            // 絞っていなければ、始めたフォルダそのものにも当たる。
            let found = if narrowed {
                below(start)
            } else {
                start.clone()
            };
            self.path(state, start, Role::Meta);
            if deletes {
                self.path(state, &found, Role::Delete);
            }
            for (beside, command) in &commands {
                if self.is_over() {
                    break;
                }
                self.path(state, start, Role::Walk);
                let mut inner = state.clone();
                let mut each = vec![found.clone()];
                // `-execdir` は見つけた物のあるフォルダで動く。
                if *beside {
                    self.change_folder(&mut inner, std::slice::from_ref(start));
                    self.failure = None;
                    each = vec![ITEM.to_owned()];
                } else if !narrowed {
                    each.push(below(start));
                }
                let outer = std::mem::replace(&mut self.item_names, names.clone());
                for found in each {
                    let words: Vec<String> = command
                        .iter()
                        .map(|arg| arg.replace("{}", &found))
                        .collect();
                    self.command(&mut inner.clone(), &words, &Stream::default());
                }
                self.item_names = outer;
            }
        }
        // 名前のほかも出す。
        if prints || !commands.is_empty() {
            return Stream::data();
        }
        let mut out = listing(&starts, false);
        if !narrowed && let Some(items) = &mut out.items {
            items.extend(starts);
        }
        out
    }

    pub(super) fn sed(&mut self, state: &State, args: &[String], stdin: &Stream) -> Stream {
        let mut scripts = Vec::new();
        let mut files = Vec::new();
        let mut in_place = false;
        let mut backs_up = false;
        let mut rest = args.iter().peekable();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "-n" | "-E" | "-r" | "-u" | "-l" | "-nE" | "-En" | "-nr" => {}
                "-e" | "-ne" | "--expression" => scripts.extend(rest.next().cloned()),
                "-i" => {
                    in_place = true;
                    // macOS では次の語が必ず拡張子になり、Linux では式になる。
                    let extension = |arg: &str| {
                        arg.is_empty()
                            || arg.strip_prefix('.').is_some_and(|name| {
                                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric())
                            })
                    };
                    match rest.next_if(|arg| extension(arg)) {
                        Some(extension) => backs_up |= !extension.is_empty(),
                        None => self.ask_judge(CommandRisk::UnsafeOption),
                    }
                }
                "-i.bak" | "-i.orig" | "--in-place" => {
                    in_place = true;
                    backs_up = true;
                }
                option if option.starts_with('-') && option.len() > 1 => {
                    in_place |= option.contains('i');
                    self.ask_judge(CommandRisk::UnsafeOption);
                }
                _ => files.push(arg.clone()),
            }
        }
        if scripts.is_empty() && !files.is_empty() {
            scripts.push(files.remove(0));
        }
        if !scripts.iter().all(|script| harmless_sed(script)) {
            self.ask_judge(CommandRisk::InlineCode);
        }
        self.file_read |= !files.is_empty() && !in_place;
        for file in &files {
            match (in_place, backs_up) {
                (true, false) => self.write_one(state, file, Role::Write),
                // バックアップは、別の名前のファイルになる。
                (true, true) => self.path(state, file, Role::Write),
                (false, _) => self.path(state, file, Role::Read),
            }
        }
        Stream {
            data: stdin.data || !files.is_empty(),
            ..Stream::default()
        }
    }

    pub(super) fn awk(&mut self, state: &State, args: &[String]) -> Stream {
        let split = short("", "Fv").split(args);
        self.check_split(&split);
        if let Some((program, files)) = split.rest.split_first() {
            if !harmless_awk(program) {
                self.ask_judge(CommandRisk::InlineCode);
            }
            for file in files.iter().filter(|file| !file.contains('=')) {
                self.file_read = true;
                self.path(state, file, Role::Read);
            }
        }
        Stream::data()
    }

    pub(super) fn jq(&mut self, state: &State, args: &[String]) -> Stream {
        let mut plain = Vec::new();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                // 名前と値の 2 つを取る。
                "--arg" | "--argjson" => {
                    let _ = rest.nth(1);
                }
                "--slurpfile" | "--rawfile" => {
                    if let Some(file) = rest.nth(1) {
                        self.path(state, file, Role::Read);
                    }
                }
                _ => plain.push(arg.clone()),
            }
        }
        let split: Split = Options {
            long: &[
                "--raw-output",
                "--compact-output",
                "--null-input",
                "--slurp",
                "--exit-status",
                "--raw-input",
                "--sort-keys",
                "--color-output",
                "--tab",
            ],
            long_valued: &["--indent"],
            ..short("acCeMnrRsSjPN", "op")
        }
        .split(&plain);
        self.check_split(&split);
        if let Some((filter, files)) = split.rest.split_first() {
            // 環境変数とほかのファイルを読む名前。
            let reaches = filter
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| {
                    ["import", "include", "env", "ENV", "strenv", "envsubst"].contains(&word)
                        || word.starts_with("load")
                });
            if reaches {
                self.ask_judge(CommandRisk::InlineCode);
            }
            for file in files {
                self.file_read = true;
                self.path(state, file, Role::Read);
            }
        }
        Stream::data()
    }
}

/// 資格情報を下に含むことの多い、ホームの設定のフォルダか。
fn holds_settings(path: &Path, home: &Path) -> bool {
    const FOLDERS: [&str; 6] = [
        ".config",
        ".cargo",
        ".local",
        ".local/share",
        "library",
        "library/application support",
    ];
    // ブラウザなどのデータのフォルダにも、保存したパスワードがある。
    const APPS: &str = "library/application support/";
    path.strip_prefix(home).is_ok_and(|inside| {
        let inside = inside.to_string_lossy().to_lowercase();
        FOLDERS.contains(&inside.as_str())
            || inside
                .strip_prefix(APPS)
                .is_some_and(|app| app.split('/').count() <= 2)
    })
}

/// 小文字にしたパス（macOS のファイルシステムは大文字と小文字を区別しない）。
pub(super) fn small(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// 写すか移すコマンドの先。`ln` は省くと今のフォルダになる。
fn split_target(split: &Split, name: &str) -> String {
    let given = split.value(&["-t", "--target-directory"]).cloned();
    match (given, split.rest.as_slice()) {
        (Some(target), _) => target,
        (None, [_, .., last]) => last.clone(),
        (None, _) if name == "ln" => ".".to_owned(),
        (None, _) => ITEM.to_owned(),
    }
}

/// シンボリックリンクを解かずに `..` を畳んだパス。
pub(super) fn lexical(path: &Path) -> PathBuf {
    let mut found = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                found.pop();
            }
            Component::CurDir => {}
            other => found.push(other),
        }
    }
    found
}

/// 引数の中の、パスかもしれない部分（`x`・`--out=x`・`-ox`・`-Wl,-o,x`・`OUT=x`）。
fn path_pieces(arg: &str) -> Vec<&str> {
    if arg.contains("://") {
        return Vec::new();
    }
    if let Some(long) = arg.strip_prefix("--") {
        return long
            .split_once('=')
            .map_or_else(Vec::new, |(_, value)| value.split(',').collect());
    }
    let Some(cluster) = arg.strip_prefix('-') else {
        return std::iter::once(arg)
            .chain(arg.split_once('=').map(|(_, value)| value))
            .collect();
    };
    // 読むだけのヘッダーとライブラリの場所。
    if cluster.starts_with(['I', 'L']) {
        return Vec::new();
    }
    let mut letters = cluster.chars();
    let _ = letters.next();
    let attached = letters.as_str();
    // `-sC/x` のように、値を取らないオプションとまとめた物。
    let packed = ["/", "~", ".."]
        .iter()
        .filter_map(|start| cluster.find(start))
        .min()
        .filter(|at| (2..=3).contains(at) && cluster[..*at].chars().all(char::is_alphabetic))
        .map(|at| &cluster[at..]);
    attached.split([',', '=']).chain(packed).collect()
}
