//! パスの調べ方と、ファイルを作る・移す・消すコマンド。

use super::inline::{harmless_awk, harmless_sed};
use super::options::{NONE, Options, Split, short};
use super::{Checker, ITEM, MAX_VALUES, Role, State, Stream, UNKNOWN, below, known, listing};
use crate::command_places::Spot;
use crate::delegation::{self, CommandRisk, OutsidePlace, RiskyCommand, SensitivePath};
use crate::irreversible::Irreversible;
use std::path::{Path, PathBuf};

const WILDCARDS: [char; 3] = ['*', '?', '['];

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
        match self.around.matches(path) {
            Some(found) => {
                for path in found {
                    self.place(&path, role, false);
                }
            }
            // 読むだけの `**` は始めのフォルダだけで決める。ほかは全部を調べられないので安全としない。
            None if matches!(role, Role::Meta | Role::Read | Role::Walk)
                && path.to_string_lossy().contains("**") => {}
            None => self.unreadable(),
        }
    }

    /// `everything` はフォルダの中の全部（`*`）を指すか。
    fn place(&mut self, path: &Path, role: Role, everything: bool) {
        self.paths += 1;
        if self.is_over() {
            return self.unreadable();
        }
        let spot = if role == Role::Delete {
            self.around.entry_spot(path)
        } else {
            self.around.spot(path)
        };
        let Some(spot) = spot else {
            return self.ask_judge(CommandRisk::OutsidePathArgument);
        };
        match role {
            Role::Ignore => {}
            Role::Meta | Role::Read | Role::Walk => self.reading(&spot, role),
            Role::Write | Role::Make | Role::Delete => {
                self.changing(path, &spot, role, everything);
            }
        }
    }

    fn reading(&mut self, spot: &Spot, role: Role) {
        let Spot::Outside(outside) = spot else {
            return;
        };
        if role == Role::Meta && !outside.network {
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
                if let Some(kind) = delegation::sensitive_target(facts, home, git_dir)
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
        for arg in args {
            let value = if arg.starts_with('-') {
                arg.split_once('=').map_or("", |(_, value)| value)
            } else {
                arg.as_str()
            };
            if !(value.starts_with(['/', '~']) || value.split('/').any(|part| part == "..")) {
                continue;
            }
            for cwd in state.cwds.clone().unwrap_or_default() {
                let spot = self
                    .around
                    .absolute(&cwd, value)
                    .and_then(|path| self.around.spot(&path));
                if !matches!(spot, Some(Spot::Work(_) | Spot::Temp(_) | Spot::Device)) {
                    self.ask_judge(CommandRisk::OutsidePathArgument);
                }
            }
        }
    }

    pub(super) fn change_folder(&mut self, state: &mut State, args: &[String]) {
        let target = args
            .iter()
            .find(|arg| !["-P", "-L", "-q", "--"].contains(&arg.as_str()));
        let text = target.map_or("~", String::as_str);
        let cwds = state.cwds.take();
        if text == "-" || !known(text) || text.contains(WILDCARDS) {
            return;
        }
        let cwds = match cwds {
            Some(cwds) => cwds,
            None if text.starts_with('/') => vec![PathBuf::from("/")],
            None => return,
        };
        let mut next = Vec::new();
        let mut certain = true;
        for cwd in cwds {
            let Some(path) = self.around.absolute(&cwd, text) else {
                return;
            };
            if let Ok(real) = std::fs::canonicalize(&path)
                && real.is_dir()
            {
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
            next.push(cwd);
        }
        next.sort();
        next.dedup();
        self.certain = certain;
        state.cwds = Some(next);
    }

    pub(super) fn make_temporary(&mut self, state: &State, args: &[String]) -> Stream {
        let split = Options {
            long: &["--directory", "--quiet"],
            long_valued: &["--suffix"],
            ..short("dqu", "tp")
        }
        .split(args);
        self.check_split(&split);
        let folder = split.value(&["-p"]);
        for path in split.rest.iter().chain(folder) {
            self.path(state, path, Role::Write);
        }
        self.certain = true;
        let made = match (split.rest.first(), folder, self.around.temps.first()) {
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
            "mkdir" => {
                self.certain = true;
                (Role::Make, 0)
            }
            // 最初の引数は権限か持ち主。
            "chmod" | "chown" => (Role::Write, 1),
            _ => (Role::Write, 0),
        };
        for path in split.rest.iter().skip(skip) {
            self.path(state, path, role);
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
                ..short("RrafpPLHvncXl", "t")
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
        let given = split.value(&["-t", "--target-directory"]).cloned();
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
                    self.path(state, source, Role::Delete);
                    self.path(state, source, Role::Read);
                }
                "ln" => {
                    self.path(state, source, Role::Read);
                    // 外を指すリンクを作ると後ろの部分のパスが外へ出る。
                    self.outside_args(state, std::slice::from_ref(source));
                }
                _ => self.path(state, source, Role::Walk),
            }
        }
        if let Some(target) = target.filter(|target| !remote(target)) {
            self.destination(state, sources, &target);
            if split.has("--delete") {
                self.path(state, &target, Role::Delete);
            }
        }
    }

    /// 写す先。フォルダならその中に元と同じ名前でできる。
    fn destination(&mut self, state: &State, sources: &[String], target: &str) {
        let is_folder = state.cwds.iter().flatten().any(|cwd| {
            self.around
                .absolute(cwd, target)
                .is_some_and(|path| path.is_dir())
        });
        if !is_folder {
            return self.path(state, target, Role::Write);
        }
        for source in sources {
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
                }
            }
            _ => {
                let split = short("oqlnjvtpC", "d").split(args);
                self.check_split(&split);
                if let Some(archive) = split.rest.first() {
                    self.path(state, archive, Role::Read);
                }
                if !split.has_any(&["-l", "-v", "-t", "-p"]) {
                    let folder = split.value(&["-d"]).map_or(".", String::as_str);
                    self.path(state, &below(folder), Role::Write);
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
        let folder = split.value(&["-C", "--directory"]);
        let creates = split.has_any(&["-c", "--create"]);
        if let Some(archive) = split.value(&["-f", "--file"]) {
            let role = if creates { Role::Write } else { Role::Read };
            self.path(state, archive, role);
        }
        if creates {
            for path in split.rest.iter().chain(folder) {
                self.path(state, path, Role::Walk);
            }
        } else if split.has_any(&["-x", "--extract"]) {
            let folder = folder.map_or(".", String::as_str);
            self.path(state, &below(folder), Role::Write);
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
            return stdin.clone();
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
            .filter(|items| !items.is_empty() && items.len() <= MAX_VALUES)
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
        while rest
            .next_if(|arg| ["-L", "-H", "-P", "-E", "-x", "-s"].contains(&arg.as_str()))
            .is_some()
        {}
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
        let mut commands: Vec<Vec<String>> = Vec::new();
        while let Some(arg) = rest.next() {
            let arg = arg.as_str();
            if FLAGS.contains(&arg) {
                // `-o` の片側には絞る条件が効かない。
                narrowed &= arg != "-o" && arg != "-or";
                negated |= arg == "!" || arg == "-not";
            } else if VALUED.contains(&arg) {
                let value = rest.next().map_or("", String::as_str);
                // 当たらない物を選ぶ条件では絞れない。
                narrowed |= !std::mem::take(&mut negated)
                    && NARROWING.contains(&arg)
                    && value.chars().any(char::is_alphanumeric);
            } else if arg == "-delete" {
                deletes = true;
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
                commands.push(command);
            } else {
                // `-fprint` などは次の引数へ書き出す。
                self.ask_judge(CommandRisk::UnsafeOption);
                if let Some(path) = rest.next() {
                    self.path(state, path, Role::Write);
                }
            }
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
            for command in &commands {
                if self.is_over() {
                    break;
                }
                self.path(state, start, Role::Walk);
                let words: Vec<String> = command
                    .iter()
                    .map(|arg| arg.replace("{}", &found))
                    .collect();
                self.command(&mut state.clone(), &words, &Stream::default());
            }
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
        let mut rest = args.iter().peekable();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "-n" | "-E" | "-r" | "-u" | "-l" | "-nE" | "-En" | "-nr" => {}
                "-e" | "--expression" => scripts.extend(rest.next().cloned()),
                "-i" => {
                    in_place = true;
                    // macOS の `-i ''`。
                    let _ = rest.next_if(|arg| arg.is_empty());
                }
                "-i.bak" | "-i.orig" | "--in-place" => in_place = true,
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
        for file in &files {
            self.path(state, file, if in_place { Role::Write } else { Role::Read });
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
                .any(|word| ["env", "ENV", "load", "import", "include"].contains(&word));
            if reaches {
                self.ask_judge(CommandRisk::InlineCode);
            }
            for file in files {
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
    path.strip_prefix(home).is_ok_and(|inside| {
        let inside = inside.to_string_lossy().to_lowercase();
        FOLDERS.contains(&inside.as_str())
    })
}
