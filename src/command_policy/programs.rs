//! シェルの組み込み・ほかのコマンドを動かす物・パッケージの道具・通信のコマンド。

use super::inline::{harmless_python, stays_local};
use super::options::{Options, short};
use super::tables::{
    self, Effect, Site, Words, changes_programs, runner_effect, site, task_effect,
};
use super::{Checker, ITEM, JOB, Role, State, Stream, fetched_files, known};
use crate::command_places::Spot;
use crate::delegation::{CommandRisk, RiskyCommand};
use crate::irreversible::Irreversible;
use std::collections::BTreeMap;
use std::path::PathBuf;

const NETWORK: CommandRisk = CommandRisk::Known(RiskyCommand::Network);
const INSTALL: CommandRisk = CommandRisk::Known(RiskyCommand::Install);

impl Checker<'_> {
    pub(super) fn special(
        &mut self,
        state: &mut State,
        name: &str,
        args: &[String],
        stdin: &Stream,
    ) -> Stream {
        match name {
            "echo" | "printf" => {
                self.certain = true;
                return printed(name, args);
            }
            "true" | ":" => self.certain = true,
            "false" | "test" | "[" | "[[" | "exit" | "return" | "shift" | "disown" | "clear" => {}
            "break" | "continue" => {
                // 外側の繰り返しまで抜ける `break 2` は追わない。
                if !args.is_empty() {
                    self.unreadable();
                }
                super::merge_into(&mut self.left, Some(state.clone()));
            }
            "pwd" => {
                return state.cwds.as_ref().map_or_else(Stream::data, |cwds| {
                    Stream::items(
                        cwds.iter()
                            .map(|cwd| cwd.to_string_lossy().into_owned())
                            .collect(),
                    )
                });
            }
            // 引数の無い `pushd` は、前にいたフォルダと入れ替える。
            "pushd" if args.is_empty() => state.cwds = None,
            "cd" | "pushd" => self.change_folder(state, args),
            "popd" => state.cwds = None,
            "set" => {
                self.certain = true;
                self.shell_options(args);
            }
            "shopt" => {
                const HARMLESS: [&str; 8] = [
                    "-s",
                    "-u",
                    "-q",
                    "nullglob",
                    "globstar",
                    "dotglob",
                    "failglob",
                    "nocaseglob",
                ];
                if !args.iter().all(|arg| HARMLESS.contains(&arg.as_str())) {
                    self.unreadable();
                }
                self.dots |= args.iter().any(|arg| arg == "dotglob");
            }
            "unset" => {
                for arg in args.iter().filter(|arg| *arg != "-v") {
                    self.set(state, arg, Some(vec![String::new()]), false);
                }
            }
            "export" | "local" | "declare" | "typeset" | "readonly" => {
                self.declare(state, name, args);
            }
            "read" => {
                let split = short("rs", "pdntu").split(args);
                self.check_split(&split);
                // 行がそのまま入るのは、分けることもエスケープを外すことも無いときだけ。
                let plain = |item: &String| {
                    item.trim() == item && (split.has("-r") || !item.contains('\\'))
                };
                let whole = split.rest.len() == 1;
                let values = stdin.items.clone().filter(|items| {
                    !items.is_empty()
                        && !self.splits_input
                        && split.values.iter().all(|(option, _)| option == "-p")
                        && items.iter().all(plain)
                        && (whole || items.iter().all(|item| !item.contains([' ', '\t'])))
                });
                for (at, name) in split.rest.iter().enumerate() {
                    let mut values = values.clone();
                    // 2 つ目からの名前は空になる。
                    if at > 0
                        && let Some(values) = &mut values
                    {
                        values.push(String::new());
                    }
                    self.set(state, name, values, false);
                }
            }
            "trap" => self.trap(state, args),
            "eval" => return self.text(state, &args.join(" "), stdin),
            "source" | "." => self.source(state, args),
            "sh" | "bash" | "zsh" | "dash" | "ksh" => return self.shell(state, args, stdin),
            "env" => {
                return self.apart(state, |checker, state| {
                    checker.environment(state, args, stdin)
                });
            }
            "printenv" => {
                if args.iter().any(|arg| crate::masking::secret_name(arg)) {
                    self.ask_human(Irreversible::ReadSecret);
                } else if args.is_empty() {
                    self.ask_judge(CommandRisk::AllVariables);
                }
                return Stream::data();
            }
            "sudo" | "doas" | "su" => {
                self.ask_judge(CommandRisk::Known(RiskyCommand::Privilege));
                self.exact_only = true;
                let at = args
                    .iter()
                    .position(|arg| !arg.starts_with('-'))
                    .unwrap_or(args.len());
                self.command(&mut state.clone(), &args[at..], stdin);
                self.tail(state, args);
                return Stream::data();
            }
            "xargs" => return self.xargs(state, args, stdin),
            "find" => return self.find(state, args),
            "sed" => return self.sed(state, args, stdin),
            "awk" | "gawk" | "mawk" => return self.awk(state, args),
            "jq" | "yq" => return self.jq(state, args),
            "mktemp" => return self.make_temporary(state, args),
            "rm" | "rmdir" | "unlink" | "trash" => self.delete(state, name, args),
            "tee" => {
                self.create(state, name, args);
                let files: Vec<String> = args
                    .iter()
                    .filter(|arg| !arg.starts_with('-'))
                    .cloned()
                    .collect();
                self.note_written(state, &files, stdin.text.clone(), self.fetches > 0);
                return Stream {
                    text: None,
                    ..stdin.clone()
                };
            }
            "mkdir" | "touch" | "chmod" | "chown" | "truncate" => {
                self.create(state, name, args);
            }
            "gzip" | "gunzip" => {
                self.create(state, name, args);
                return Stream::data();
            }
            "dd" => {
                self.block_copy(state, args);
                return Stream::data();
            }
            "cp" | "mv" | "ln" | "rsync" | "scp" | "sftp" | "ditto" => {
                self.copy(state, name, args);
                // 今いるフォルダを移すと、`..` の指す所が変わる。
                if self.cwd_lost {
                    state.cwds = None;
                }
                return Stream::data();
            }
            "tar" | "zip" | "unzip" => return self.archive(state, name, args),
            "git" => return self.git(state, args, stdin),
            "kill" => {
                // この文の中で始めた物（`$!`・`%1`）だけ。シグナルの後ろの `-1` は全部のプロセスを指す。
                let signal = usize::from(args.first().is_some_and(|arg| arg.starts_with('-')));
                let own = args[signal..]
                    .iter()
                    .all(|arg| arg == JOB || arg.starts_with('%'));
                if !own {
                    self.ask_judge(CommandRisk::Unknown);
                }
            }
            "ps" => {
                // `e` の付く指定は、ほかのプログラムの環境変数まで出すことがある。
                const LISTING: [&str; 4] = ["-e", "-ef", "-efl", "-Ao"];
                let shows = |arg: &String| arg.contains(['e', 'E']) && !arg.contains('=');
                const COLUMNS: [&str; 16] = [
                    "pid", "ppid", "pgid", "comm", "command", "args", "etime", "time", "rss",
                    "vsz", "user", "stat", "pcpu", "pmem", "tty", "state",
                ];
                let columns = |arg: &str| arg.split(',').all(|name| COLUMNS.contains(&name));
                if args.iter().any(|arg| {
                    shows(arg) && !LISTING.contains(&arg.as_str()) && arg != "-eo" && !columns(arg)
                }) {
                    self.ask_judge(CommandRisk::UnsafeOption);
                }
                return Stream::data();
            }
            _ => {
                self.changes = true;
                self.program(state, name, args, stdin);
                return Stream::data();
            }
        }
        Stream::empty()
    }

    /// `set` の引数。決まった働きの物だけを通す。
    fn shell_options(&mut self, args: &[String]) {
        const NAMES: [&str; 7] = [
            "pipefail",
            "errexit",
            "nounset",
            "xtrace",
            "noclobber",
            "noglob",
            "verbose",
        ];
        // 引数が無ければ全部の変数を出す。
        if args.is_empty() {
            return self.ask_judge(CommandRisk::AllVariables);
        }
        for arg in args {
            if arg == "--" {
                return;
            }
            let letters = arg.strip_prefix(['-', '+']);
            let harmless = NAMES.contains(&arg.as_str())
                || letters.is_some_and(|letters| {
                    !letters.is_empty() && letters.chars().all(|c| "euxofvC".contains(c))
                });
            // zsh の `set -A` は配列を作る。
            if !harmless {
                return self.unreadable();
            }
        }
    }

    /// `trap` に渡した文は後で動く。フォルダは分からない物とし、中で使う変数が後で変わったら安全としない。
    fn trap(&mut self, state: &State, args: &[String]) {
        let args = match args {
            [first, rest @ ..] if first == "--" => rest,
            _ => args,
        };
        let Some(text) = args.first() else {
            return;
        };
        if text.starts_with('-') {
            if !["-", "-l", "-p"].contains(&text.as_str()) {
                self.unreadable();
            }
            return;
        }
        let mut later = State {
            vars: state.vars.clone(),
            cwds: None,
        };
        let certain = self.certain;
        self.text(&mut later, text, &Stream::data());
        // 終わるとき以外にも動く物は、変えたフォルダと変数が後ろの文に効く。
        if !args[1..]
            .iter()
            .all(|signal| ["EXIT", "0"].contains(&signal.as_str()))
        {
            let mut now = state.clone();
            self.text(&mut now, text, &Stream::data());
            if now != *state {
                self.unreadable();
            }
        }
        self.failure = None;
        self.certain = certain;
        let used = state.vars.keys().filter(|name| text.contains(*name));
        self.trapped.extend(used.cloned());
    }

    /// 出力を追わないコマンド。
    fn program(&mut self, state: &mut State, name: &str, args: &[String], stdin: &Stream) {
        const PIP: &[&str] = &["list", "show", "freeze", "check"];
        const BREW: &[&str] = &[
            "list", "ls", "info", "search", "outdated", "deps", "--prefix", "config",
        ];
        const DOCKER: &[&str] = &[
            "ps", "images", "logs", "version", "info", "inspect", "stats", "top",
        ];
        match name {
            "curl" | "wget" => self.fetch(state, name, args, stdin),
            "nc" | "ncat" | "telnet" | "ftp" | "ssh" => self.connect(state, name, args, stdin),
            "python" | "python3" => self.python(state, args, stdin),
            "node" | "deno" | "bun" | "ruby" | "perl" | "php" | "osascript" => {
                self.interpreter(state, name, args, stdin);
            }
            "npm" | "pnpm" | "yarn" => self.packages(state, name, args, stdin),
            "npx" | "bunx" | "uvx" | "pipx" => self.run_package(state, args, stdin),
            "uv" | "poetry" | "bundle" | "pipenv" | "rye" => self.project_tool(state, args, stdin),
            "pip" | "pip3" => self.listed(state, (name, args), PIP),
            "brew" => self.listed(state, (name, args), BREW),
            "docker" | "podman" | "nerdctl" | "kubectl" if runs_inside(name, args) => {
                // コンテナの中で動くコマンドも調べる。
                self.ask_judge(CommandRisk::Unknown);
                self.outside_args(state, args);
                self.scan(state, args, true, stdin);
            }
            "docker" | "podman" => self.listed(state, (name, args), DOCKER),
            "rustup" => self.listed(state, (name, args), &["show", "which"]),
            "cargo" => self.cargo(state, args),
            "go" => self.go(state, args),
            "gh" => self.github(state, args),
            _ if tables::DATABASES.contains(&name) => self.database(state, args, stdin),
            _ => {
                self.unknown(state, args);
            }
        }
    }

    /// データベースにつなぐコマンド。
    fn database(&mut self, state: &State, args: &[String], stdin: &Stream) {
        self.unknown(state, args);
        let written = args
            .iter()
            .map(String::as_str)
            .chain(stdin.text.as_deref())
            .any(tables::deletes_rows);
        if written || args.first().is_some_and(|arg| arg == "rm") {
            self.ask_human(Irreversible::DeleteData);
        }
        // ファイルに書いた文は見ていない。
        let from_file = stdin.data
            || args
                .iter()
                .any(|arg| arg.starts_with("-f") || arg.starts_with("--file"));
        if from_file {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
    }

    /// 最初のサブコマンドが `reading` のどれかなら安全。
    fn listed(&mut self, state: &State, (name, args): (&str, &[String]), reading: &[&str]) {
        let words = Words::of(name, args);
        // `brew --prefix` のように、オプションの形の物もある。
        let first = args.first().map(String::as_str);
        if !(words
            .sure()
            .first()
            .is_some_and(|word| reading.contains(word))
            || first.is_some_and(|arg| reading.contains(&arg)))
        {
            self.unknown(state, args);
        }
    }

    /// 名前から分かるタスクの働き。
    fn effect(&mut self, effect: Option<Effect>) {
        match effect {
            Some(Effect::Human(kind)) => self.ask_human(kind),
            Some(Effect::Judge) => self.ask_judge(CommandRisk::Unknown),
            None => {}
        }
    }

    fn declare(&mut self, state: &mut State, name: &str, args: &[String]) {
        self.certain = true;
        // 関数の外の `local` は、シェルによって失敗する。書き換えられない変数への代入も失敗する。
        if name == "local" || name == "readonly" {
            self.unreadable();
        }
        let exported = name == "export" || args.iter().any(|arg| arg == "-x");
        let mut named = false;
        for arg in args {
            if let Some(option) = arg.strip_prefix(['-', '+']) {
                if !option.chars().all(|c| "xg".contains(c)) {
                    self.ask_judge(CommandRisk::UnsafeOption);
                }
                continue;
            }
            named = true;
            if let Some((name, value)) = arg.split_once('=') {
                // zsh は `=cargo` を cargo の場所に置き換える。
                if (value.starts_with('=') && value.len() > 1) || value.contains(":=") {
                    self.unreadable();
                }
                let values = known(value).then(|| vec![value.to_owned()]);
                self.set(state, name, values, exported);
            } else if exported && let Some(values) = state.vars.get(arg).cloned() {
                self.set(state, arg, values, true);
            }
        }
        // 引数が無ければ全部の変数を出す。
        if !named {
            self.ask_judge(CommandRisk::AllVariables);
        }
    }

    fn source(&mut self, state: &mut State, args: &[String]) {
        let Some((file, args)) = args.split_first() else {
            return;
        };
        self.run_file(state, file, args);
        // 中で変数もフォルダも変えられる。
        if !self.trapped.is_empty() {
            self.unreadable();
        }
        for values in state.vars.values_mut() {
            *values = None;
        }
        // 仮想環境を有効にするだけの物はフォルダを変えない。
        if !file.ends_with("bin/activate") {
            state.cwds = None;
        }
    }

    fn shell(&mut self, state: &State, args: &[String], stdin: &Stream) -> Stream {
        let mut inline = false;
        let mut at = 0;
        while let Some(option) = args.get(at).and_then(|arg| arg.strip_prefix('-')) {
            if !option.is_empty() && option.chars().all(|c| "celxunf".contains(c)) {
                inline |= option.contains('c');
            } else if option.ends_with('o') && args.get(at + 1).is_some_and(|arg| arg == "pipefail")
            {
                at += 1;
            } else {
                self.unreadable();
                return Stream::data();
            }
            at += 1;
        }
        let mut inner = State {
            // 渡した変数かどうかを分けず、値の分からない物にする。
            vars: state.vars.keys().map(|name| (name.clone(), None)).collect(),
            cwds: state.cwds.clone(),
        };
        match args.get(at) {
            Some(script) if inline => {
                if !known(script) {
                    self.unreadable();
                }
                self.text(&mut inner, script, stdin)
            }
            Some(file) => {
                self.run_file(state, file, &args[at + 1..]);
                Stream::data()
            }
            None => match &stdin.text {
                Some(text) => self.text(&mut inner, text, &Stream::data()),
                None => {
                    self.unreadable();
                    Stream::data()
                }
            },
        }
    }

    fn environment(&mut self, state: &mut State, args: &[String], stdin: &Stream) -> Stream {
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            match arg.as_str() {
                "-u" => at += 1,
                "-i" | "--" => {}
                option if option.starts_with('-') => {
                    self.unreadable();
                    self.tail(state, args);
                    return Stream::data();
                }
                word => match word.split_once('=') {
                    Some((name, value)) => {
                        if changes_programs(name, Some(value), true) {
                            self.ask_judge(CommandRisk::Environment);
                        }
                        state.vars.insert(name.to_owned(), None);
                    }
                    None => return self.command(state, &args[at..], stdin),
                },
            }
            at += 1;
        }
        // 全部の環境変数を出す。
        self.ask_judge(CommandRisk::AllVariables);
        Stream::data()
    }

    pub(super) fn wrapper(
        &mut self,
        state: &mut State,
        wrapper: &tables::Wrapper,
        args: &[String],
        stdin: &Stream,
    ) -> Stream {
        let mut at = 0;
        while let Some(option) = args
            .get(at)
            .and_then(|arg| arg.strip_prefix('-'))
            .filter(|option| !option.is_empty())
        {
            at += 1;
            if option == "-" {
                break;
            }
            if wrapper.flags.contains('#') && option.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            // `command -v 名前` は場所を出すだけ。
            if wrapper.name == "command" && ["v", "V"].contains(&option) {
                return Stream::default();
            }
            let first = option.chars().next().unwrap_or_default();
            if wrapper.valued.contains(first) {
                at += usize::from(option.chars().count() == 1);
            } else if !option.chars().all(|c| wrapper.flags.contains(c)) && option != "-foreground"
            {
                self.ask_judge(CommandRisk::UnsafeOption);
                self.tail(state, args);
                return Stream::data();
            }
        }
        match args.get(at + wrapper.skip..) {
            Some(inner) if !inner.is_empty() => {
                if tables::IN_SHELL.contains(&wrapper.name) && at == 0 {
                    return self.command(state, inner, stdin);
                }
                let mut after = state.clone();
                let out = self.command(&mut after, inner, stdin);
                state.carry(&after);
                let failure = self.failure.take();
                // シェルによっては別のプログラムとして動くので、変わる前と後のどちらもありうるとする。
                if ["command", "noglob", "time", "builtin"].contains(&wrapper.name) {
                    state.merge(&after);
                    if let Some(failure) = failure {
                        state.merge(&failure);
                    }
                }
                self.certain = false;
                out
            }
            _ => Stream::default(),
        }
    }

    /// リポジトリのコードを動かす道具。
    pub(super) fn dev_tool(&mut self, state: &State, name: &str, args: &[String]) {
        self.at_work(state);
        self.outside_args(state, args);
        // `cmake -E env …` のように、後ろのコマンドを動かす物がある。
        self.tail(state, args);
        // 引数に書いたプログラムも動かす道具。
        let runs_code = ["tsx", "ts-node", "swift", "rake"].contains(&name);
        // 標準入力から読む設定やプログラムは、中身を見ていない。
        let input = |arg: &String| {
            arg.contains("/dev/stdin")
                || arg.contains("/dev/fd/")
                || (runs_code
                    && !arg.starts_with("--")
                    && (arg == "-" || arg.starts_with("-e") || arg.starts_with("-p")))
                || (runs_code && (arg.starts_with("--eval") || arg.starts_with("--print")))
                || (tables::TASK_RUNNERS.contains(&name)
                    && (arg == "-"
                        || (arg.starts_with('-') && arg.ends_with("f-"))
                        || arg.ends_with("=-")
                        || arg.starts_with("--eval")
                        || arg.contains("$(")
                        || arg.contains("${")
                        || arg.contains('`')))
                || (name == "cmake" && arg == "-E")
        };
        let waits = args.is_empty() && ["tsx", "ts-node"].contains(&name);
        if waits || args.iter().any(input) {
            self.ask_judge(CommandRisk::InlineCode);
        }
        if name == "cmake" {
            for pair in args.windows(2) {
                if ["-t", "--target"].contains(&pair[0].as_str())
                    && let Some(kind) = task_effect(&pair[1])
                {
                    self.ask_human(kind);
                }
            }
        }
        if !tables::TASK_RUNNERS.contains(&name) && !["tox", "nox", "ninja"].contains(&name) {
            return;
        }
        for (at, arg) in args.iter().enumerate() {
            // フォルダとファイルの名前はタスクではない。
            let is_place = at > 0 && ["-C", "-f", "-j"].contains(&args[at - 1].as_str());
            if arg.starts_with('-') || is_place {
                continue;
            }
            if let Some((variable, value)) = arg.split_once('=') {
                if changes_programs(variable, Some(value), true) {
                    self.ask_judge(CommandRisk::Environment);
                }
            } else if arg == "install" && ["make", "gmake", "ninja", "just", "task"].contains(&name)
            {
                // 作業フォルダの外に入れることが多い。
                self.ask_judge(INSTALL);
            } else {
                self.effect(runner_effect(arg));
            }
        }
    }

    /// この文の中で書いたファイルを動かす前に、書いた中身を調べる。
    fn written_program(&mut self, state: &State, file: &str, text: Option<&str>) {
        let Some(text) = text else {
            return self.ask_judge(CommandRisk::InlineCode);
        };
        let first = text.lines().next().unwrap_or_default();
        let by = |names: &[&str]| {
            first.starts_with("#!") && names.iter().any(|name| first.contains(name))
        };
        let extension = file.rsplit_once('.').map_or("", |(_, extension)| extension);
        if extension == "py" || by(&["python"]) {
            self.code(Some(text), true);
        } else if [
            "js", "mjs", "cjs", "ts", "mts", "tsx", "rb", "pl", "php", "swift",
        ]
        .contains(&extension)
            || by(&["node", "deno", "bun", "ruby", "perl", "php"])
        {
            self.code(Some(text), false);
        } else {
            let mut inner = State {
                vars: BTreeMap::new(),
                cwds: state.cwds.clone(),
            };
            let certain = self.certain;
            self.text(&mut inner, text, &Stream::data());
            self.failure = None;
            self.certain = certain;
        }
    }

    /// 文に書いたプログラム。
    fn code(&mut self, code: Option<&str>, python: bool) {
        match code {
            Some(code) if python && harmless_python(code) => {}
            Some(code) if stays_local(code) => self.ask_judge(CommandRisk::LocalCode),
            _ => self.ask_judge(CommandRisk::InlineCode),
        }
    }

    /// ファイルをプログラムとして動かす（作業フォルダと一時フォルダの物だけを安全とする）。
    pub(super) fn run_file(&mut self, state: &State, file: &str, args: &[String]) {
        if !known(file) || file.contains(['*', '?', '[']) {
            return self.unreadable();
        }
        if self.fetched {
            self.ask_judge(CommandRisk::Downloaded);
        }
        let cwds = match &state.cwds {
            Some(cwds) => cwds.clone(),
            None if file.starts_with(['/', '~']) => vec![PathBuf::from("/")],
            None => return self.ask_judge(CommandRisk::OutsidePathArgument),
        };
        for cwd in cwds {
            let path = self.around.absolute(&cwd, file);
            let spot = path.as_ref().and_then(|path| self.around.spot(path));
            if !matches!(spot, Some(Spot::Work(_) | Spot::Temp(_))) {
                self.ask_judge(CommandRisk::OutsidePathArgument);
            }
            let Some(path) = path.map(|path| self.resolved(&path)) else {
                continue;
            };
            // 前のコマンドで外から取った物。
            let fetched = fetched_files().contains(&path);
            if fetched {
                self.ask_judge(CommandRisk::Downloaded);
            }
            // 調べる間は外しておく（自分自身を動かすスクリプトを、くり返し調べない）。
            if let Some(text) = self.written.remove(&path) {
                self.written_program(state, file, text.as_deref());
                self.written.insert(path, text);
            }
        }
        if !args.iter().all(|arg| known(arg)) {
            self.unreadable();
        }
        let name = file.rsplit('/').next().unwrap_or_default();
        // `./gradlew clean publish` はどの引数もタスクの名前。
        let runner = tables::TASK_RUNNERS.contains(&name);
        let tasks = args
            .iter()
            .filter(|arg| !arg.starts_with('-') && !arg.contains('/'))
            .take(if runner { args.len() } else { 1 });
        let name_kind = task_effect(name);
        // 後ろに `publish` そのものがあれば、最初の引数が名前の一部だけでも人に聞く。
        let whole = args.iter().any(|arg| {
            !arg.starts_with('-')
                && !arg.contains('/')
                && task_effect(arg).is_some()
                && !tables::effect_in_part(arg)
        });
        let human =
            name_kind.is_some() || (whole && tasks.clone().any(|task| task_effect(task).is_some()));
        // 人に聞く根拠が `release` の語だけなら、中身を読める判定に回す。
        if !runner && human && tables::release_is_only_basis(name, args) {
            self.ask_judge(CommandRisk::ScriptArgument);
        } else {
            if let Some(kind) = name_kind {
                self.ask_human(kind);
            }
            for task in tasks {
                if runner {
                    self.effect(runner_effect(task));
                } else if let Some(kind) = task_effect(task) {
                    if whole {
                        self.ask_human(kind);
                    } else {
                        self.ask_judge(CommandRisk::ScriptArgument);
                    }
                }
            }
        }
        self.outside_args(state, args);
        self.tail(state, args);
    }

    fn python(&mut self, state: &mut State, args: &[String], stdin: &Stream) {
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            match arg.as_str() {
                "-I" | "-u" | "-B" | "-E" | "-s" | "-S" | "-O" | "-q" | "-Iu" | "-uI" => at += 1,
                "-X" | "-W" => at += 2,
                _ => break,
            }
        }
        let rest = args.get(at + 1..).unwrap_or_default();
        let code = match args.get(at).map(String::as_str) {
            None | Some("-") => stdin.text.as_ref(),
            Some("-c") => rest.first(),
            Some("-m") => return self.python_module(state, rest, stdin),
            Some(option) if option.starts_with('-') => {
                return self.ask_judge(CommandRisk::UnsafeOption);
            }
            Some(file) => return self.run_file(state, file, rest),
        };
        self.kind = "python -c".to_owned();
        self.code(code.map(String::as_str), true);
    }

    fn python_module(&mut self, state: &mut State, args: &[String], stdin: &Stream) {
        const TOOLS: [&str; 14] = [
            "pytest",
            "unittest",
            "json.tool",
            "venv",
            "compileall",
            "py_compile",
            "black",
            "ruff",
            "mypy",
            "http.server",
            "build",
            "isort",
            "flake8",
            "pylint",
        ];
        let Some((module, rest)) = args.split_first() else {
            return;
        };
        self.kind = format!("python -m {module}");
        if TOOLS.contains(&module.as_str()) {
            self.dev_tool(state, module, rest);
        } else if module == "pip" || module == "twine" {
            self.command(state, args, stdin);
        } else {
            let file = module.replace('.', "/");
            let here = state.cwds.as_ref().is_some_and(|cwds| {
                cwds.iter()
                    .all(|cwd| cwd.join(&file).is_dir() || cwd.join(format!("{file}.py")).is_file())
            });
            if here {
                self.run_file(state, &file, rest);
            } else {
                self.unknown(state, rest);
            }
        }
    }

    fn interpreter(&mut self, state: &mut State, name: &str, args: &[String], stdin: &Stream) {
        const FLAGS: [&str; 6] = ["--test", "--watch", "-w", "--no-warnings", "-l", "--check"];
        let at = args
            .iter()
            .take_while(|arg| FLAGS.contains(&arg.as_str()))
            .count();
        let Some(first) = args.get(at) else {
            if at == 0 {
                self.ask_judge(CommandRisk::InlineCode);
            } else {
                self.at_work(state);
            }
            return;
        };
        let rest = &args[at + 1..];
        match (name, first.as_str()) {
            ("node" | "ruby" | "php", "-v") => {}
            ("bun", "x") => self.run_package(state, rest, stdin),
            ("bun", "run" | "test" | "install") => self.packages(state, name, args, stdin),
            ("deno", "test" | "lint" | "fmt" | "check" | "task") => {
                self.dev_tool(state, "task", rest);
            }
            ("deno", "run") => match rest.iter().find(|arg| !arg.starts_with('-')) {
                Some(file) if !file.contains("://") => self.run_file(state, file, &[]),
                _ => self.ask_judge(CommandRisk::Unknown),
            },
            ("node", "-e" | "-p" | "-pe" | "--eval" | "--print") => {
                self.code(rest.first().map(String::as_str), false);
            }
            (_, option) if option.starts_with('-') || name == "osascript" => {
                self.ask_judge(CommandRisk::InlineCode);
            }
            // `deno eval` や `bun exec` は引数のプログラムを動かす。
            ("deno" | "bun", word) if !word.contains(['.', '/']) => {
                self.ask_judge(CommandRisk::Unknown);
                if let Some(kind) = task_effect(word) {
                    self.ask_human(kind);
                }
            }
            _ => self.run_file(state, first, rest),
        }
    }

    /// `npm`・`pnpm`・`yarn`・`bun`。
    fn packages(&mut self, state: &mut State, name: &str, args: &[String], stdin: &Stream) {
        const FLAGS: [&str; 20] = [
            "-s",
            "--silent",
            "--if-present",
            "--workspaces",
            "--no-audit",
            "--no-fund",
            "--prefer-offline",
            "--offline",
            "--legacy-peer-deps",
            "--frozen-lockfile",
            "--immutable",
            "--ignore-scripts",
            "-r",
            "--recursive",
            "--json",
            "-v",
            "-D",
            "--save-dev",
            "--production",
            "-w",
        ];
        const READING: [&str; 14] = [
            "ls", "list", "view", "info", "outdated", "why", "explain", "audit", "root", "bin",
            "help", "search", "ping", "prefix",
        ];
        // `pnpm lint` のようにスクリプトの名前だけで動かせる物。
        const SCRIPTS: [&str; 18] = [
            "test",
            "start",
            "serve",
            "watch",
            "build",
            "lint",
            "typecheck",
            "type-check",
            "check",
            "format",
            "fmt",
            "dev",
            "tsc",
            "eslint",
            "prettier",
            "vitest",
            "jest",
            "storybook",
        ];
        self.at_work(state);
        self.outside_args(state, args);
        // `--` の後ろはリポジトリのコードが読む。
        let own = args
            .iter()
            .position(|arg| arg == "--")
            .map_or(args, |at| &args[..at]);
        // 動かすパッケージを選ぶオプション（pnpm の `-w` は値を取らない）。
        let selects: &[&str] = match name {
            "npm" => &["-w", "--workspace", "--prefix"],
            "yarn" => &["--cwd"],
            _ => &["-F", "--filter", "-C", "--dir", "--cwd"],
        };
        let mut words: Vec<&str> = Vec::new();
        let mut rest = own.iter();
        while let Some(arg) = rest.next() {
            if selects.contains(&arg.as_str()) {
                let _ = rest.next();
            } else {
                words.push(arg);
            }
        }
        // `yarn workspace web build`。
        if name == "yarn" && matches!(words.as_slice(), ["workspace", _, ..]) {
            words.drain(..2);
        }
        let plain: Vec<&str> = words
            .iter()
            .copied()
            .filter(|arg| !arg.starts_with('-'))
            .collect();
        let strange = words.iter().any(|arg| {
            arg.starts_with('-')
                && !FLAGS.contains(arg)
                && !arg.starts_with("--workspace=")
                && !arg.starts_with("--filter=")
        });
        // `npm run -- deploy` のタスクは `--` の後ろにあり、`npm run cdk deploy` ではタスクの後ろの引数が働きを決める。
        let all: Vec<String> = plain
            .iter()
            .map(|word| (*word).to_owned())
            .chain(
                args.iter()
                    .skip(own.len())
                    .filter(|arg| *arg != "--")
                    .cloned(),
            )
            .collect();
        let runs = usize::from(matches!(plain.first(), Some(&("run" | "run-script"))));
        if let Some((task, rest)) = all.get(runs..).and_then(<[String]>::split_first)
            && (runs == 1 || name != "npm")
        {
            self.effect(runner_effect(task));
            self.irreversible(task, rest);
            self.effect(tables::argument_effect(task, rest));
        }
        match plain.as_slice() {
            ["run" | "run-script", _, ..] => {
                if own.iter().any(|arg| arg.starts_with("--script-shell")) {
                    self.ask_judge(CommandRisk::UnsafeOption);
                }
                return;
            }
            ["test" | "t" | "start" | "run", ..] => {}
            ["exec" | "dlx", ..] => {
                let at = args
                    .iter()
                    .position(|arg| arg == "exec" || arg == "dlx")
                    .unwrap_or_default();
                return self.run_package(state, &args[at + 1..], stdin);
            }
            // 固定したバージョンか `package.json` の物を入れる。
            [] | ["ci" | "install" | "i" | "version"] => {}
            [
                "install" | "i" | "add" | "remove" | "uninstall" | "update" | "up",
                ..,
            ] => self.ask_judge(INSTALL),
            [word, ..] if READING.contains(word) && !plain.contains(&"fix") => {}
            [word, ..] => {
                if let Some(kind) = task_effect(word).filter(|_| name != "npm") {
                    self.ask_human(kind);
                }
                let script = word.split(':').next().unwrap_or_default();
                if name == "npm" || !SCRIPTS.contains(&script) {
                    self.ask_judge(CommandRisk::Unknown);
                }
            }
        }
        if strange {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
    }

    /// パッケージのコマンドを動かす（無ければ取ってくる）。よく知る道具だけを安全とする。
    fn run_package(&mut self, state: &mut State, args: &[String], stdin: &Stream) {
        const FLAGS: [&str; 5] = ["-y", "--yes", "--no-install", "--", "-q"];
        let at = args
            .iter()
            .take_while(|arg| FLAGS.contains(&arg.as_str()))
            .count();
        let mut words = args[at..].to_vec();
        let Some(first) = words.first_mut() else {
            return self.ask_judge(INSTALL);
        };
        // `tsc@5` のバージョンを外す（`@scope/name` は残す）。
        if let Some((name, version)) = first.clone().split_once('@')
            && !name.is_empty()
        {
            // `tsc@https://…` は別の場所から取ってくる。
            if !version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".^~-".contains(c))
            {
                self.ask_judge(INSTALL);
            }
            name.clone_into(first);
        }
        if first.starts_with('-') || first.contains('/') {
            self.ask_judge(INSTALL);
            return self.tail(state, args);
        }
        let familiar = tables::DEV_TOOLS.contains(&first.as_str());
        self.command(state, &words, stdin);
        if !familiar {
            self.ask_judge(INSTALL);
        }
    }

    /// `uv run`・`bundle exec` のようにプロジェクトの環境で後ろのコマンドを動かす道具。
    fn project_tool(&mut self, state: &mut State, args: &[String], stdin: &Stream) {
        const FLAGS: [&str; 4] = ["--", "--frozen", "--locked", "-q"];
        self.at_work(state);
        let Some((sub, rest)) = args.split_first() else {
            return;
        };
        match sub.as_str() {
            "run" | "exec" => {
                let at = rest
                    .iter()
                    .take_while(|arg| FLAGS.contains(&arg.as_str()))
                    .count();
                match rest[at..].split_first() {
                    Some((file, args)) if file.ends_with(".py") => self.run_file(state, file, args),
                    _ => {
                        self.command(state, &rest[at..], stdin);
                    }
                }
            }
            "sync" | "lock" | "install" | "tree" | "show" | "check" | "list" => {
                if rest.iter().any(|arg| !arg.starts_with('-')) {
                    self.ask_judge(INSTALL);
                }
            }
            _ => {
                self.unknown(state, args);
            }
        }
    }

    fn cargo(&mut self, state: &State, args: &[String]) {
        const SAFE: [&str; 32] = [
            "build",
            "b",
            "check",
            "c",
            "test",
            "t",
            "clippy",
            "fmt",
            "run",
            "r",
            "doc",
            "bench",
            "metadata",
            "tree",
            "nextest",
            "clean",
            "update",
            "fetch",
            "fix",
            "machete",
            "deny",
            "audit",
            "llvm-cov",
            "insta",
            "xtask",
            "remove",
            "generate-lockfile",
            "locate-project",
            "pkgid",
            "version",
            "init",
            "new",
        ];
        let args = match args.first() {
            Some(first) if first.starts_with('+') => &args[1..],
            _ => args,
        };
        let Some((sub, args)) = args.split_first() else {
            return;
        };
        self.kind = format!("cargo {sub}");
        if !SAFE.contains(&sub.as_str()) {
            return self.ask_judge(if sub == "install" || sub == "add" {
                INSTALL
            } else {
                CommandRisk::Unknown
            });
        }
        self.at_work(state);
        self.outside_args(state, args);
        let own = args
            .iter()
            .position(|arg| arg == "--")
            .map_or(args, |at| &args[..at]);
        // ビルドで動かすコマンドを差し込める。
        let injects = |arg: &String| arg.starts_with("--config") || arg.starts_with("-Z");
        // `aarch64-apple-darwin` のような名前だけを通す（設定のファイルも指せる）。
        let is_triple = |value: &str| {
            !value.is_empty()
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        let odd_target = own.iter().enumerate().any(|(at, arg)| {
            let value = if arg == "--target" {
                Some(own.get(at + 1).map_or("", String::as_str))
            } else {
                arg.strip_prefix("--target=")
            };
            value.is_some_and(|value| !is_triple(value))
        });
        if odd_target || own.iter().any(injects) {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
        for (at, arg) in own.iter().enumerate() {
            for option in ["--target-dir", "--artifact-dir", "--out-dir"] {
                let value = if arg == option {
                    own.get(at + 1).map(String::as_str)
                } else {
                    arg.strip_prefix(option)
                        .and_then(|value| value.strip_prefix('='))
                };
                if let Some(value) = value {
                    let role = if sub == "clean" {
                        Role::Delete
                    } else {
                        Role::Make
                    };
                    self.path(state, value, role);
                }
            }
        }
        if sub == "xtask"
            && let Some(kind) = args.first().and_then(|task| task_effect(task))
        {
            self.ask_human(kind);
        }
    }

    fn go(&mut self, state: &State, args: &[String]) {
        const SAFE: [&str; 14] = [
            "build", "test", "vet", "fmt", "run", "mod", "list", "env", "doc", "generate", "tool",
            "clean", "version", "work",
        ];
        let Some((sub, args)) = args.split_first() else {
            return;
        };
        self.at_work(state);
        self.outside_args(state, args);
        // `go run 名前@latest` は取ってきた物を動かす。
        if !SAFE.contains(&sub.as_str()) || args.iter().any(|arg| arg.contains('@')) {
            self.ask_judge(INSTALL);
        }
        let injects = |arg: &String| {
            let name = arg.trim_start_matches('-');
            arg.starts_with('-')
                && (["exec", "toolexec", "overlay"]
                    .iter()
                    .any(|option| name.starts_with(option))
                    || (sub == "env" && name.starts_with('w')))
        };
        if args.iter().any(injects) {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
    }

    fn github(&mut self, state: &State, args: &[String]) {
        let words = Words::of("gh", args);
        let plain = words.sure();
        let reading = match plain.as_slice() {
            [
                "pr" | "issue" | "run" | "workflow" | "repo" | "release" | "label" | "gist"
                | "cache" | "ruleset",
                "view" | "list" | "diff" | "checks" | "status" | "watch",
                ..,
            ]
            | ["search", ..]
            | ["auth", "status", ..] => true,
            ["api", ..] => self.github_api(args),
            _ => false,
        };
        // `-at` のようにまとめた物も見る。
        let shows = args.iter().any(|arg| {
            arg.starts_with("--show-token")
                || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('t'))
        });
        if plain.first() == Some(&"auth") && shows {
            self.ask_human(Irreversible::ReadSecret);
        }
        match plain.as_slice() {
            _ if reading => {}
            // 共有のブランチに取り込む。
            _ if words.has(&["pr", "merge"]) => {
                self.ask_judge(CommandRisk::Known(RiskyCommand::GitPush));
            }
            ["issue", "delete" | "transfer", ..] => self.ask_judge(NETWORK),
            ["pr" | "issue" | "label", ..] | ["run", "rerun" | "cancel", ..] => {
                self.ask_judge(CommandRisk::Known(RiskyCommand::GitHub));
            }
            _ => self.ask_judge(NETWORK),
        }
        // コードを公開するか、新しい場所へ送る。
        let sends = args
            .iter()
            .any(|arg| ["--public", "--push", "--visibility=public"].contains(&arg.as_str()));
        if matches!(plain.as_slice(), ["repo", "create", ..]) && sends {
            self.ask_human(Irreversible::Publish);
        }
        if let ["workflow", "run", rest @ ..] = plain.as_slice()
            && let Some(kind) = rest.iter().find_map(|name| task_effect(name))
        {
            self.ask_human(kind);
        }
        // 本文に使うファイルは外から読めるようになる。
        for (at, arg) in args.iter().enumerate() {
            if ["-F", "--body-file", "--input"].contains(&arg.as_str())
                && plain.first() != Some(&"api")
                && let Some(file) = args.get(at + 1)
            {
                self.path(state, file, Role::Read);
            }
        }
    }

    /// `gh api` が読むだけか。
    fn github_api(&mut self, args: &[String]) -> bool {
        let split = Options {
            long: &[
                "--include",
                "--paginate",
                "--silent",
                "--slurp",
                "--verbose",
            ],
            long_valued: &[
                "--method",
                "--field",
                "--raw-field",
                "--input",
                "--header",
                "--jq",
                "--template",
                "--cache",
            ],
            ..short("i", "XfFHqt")
        }
        .split(args);
        // 2 つ以上あれば後の物が効くが、どれか 1 つでも消す物なら人に聞く。
        let methods: Vec<String> = split
            .all(&["-X", "--method"])
            .into_iter()
            .map(|method| method.trim_start_matches('=').to_uppercase())
            .collect();
        if methods.iter().any(|method| method == "DELETE") {
            self.ask_human(Irreversible::RewriteRemote);
        }
        // `Accept` のほかのヘッダーは、メソッドを差し替えられる。
        let plain_headers = split
            .all(&["-H", "--header"])
            .iter()
            .all(|header| header.to_lowercase().starts_with("accept:"));
        let sends = split.has_value(&["-f", "-F", "--field", "--raw-field", "--input"]);
        !split.strange
            && plain_headers
            && methods.iter().all(|method| method == "GET")
            && (!sends || !methods.is_empty())
            && !split.rest.iter().any(|path| path.contains("://"))
    }

    /// 別のコンピュータにつなぐ。
    fn connect(&mut self, state: &State, name: &str, args: &[String], stdin: &Stream) {
        self.ask_judge(NETWORK);
        if stdin.data {
            self.ask_human(Irreversible::SendFile);
        }
        let _ = state;
        if name != "ssh" {
            return;
        }
        // つないだ先で何でも動かせるので、「このセッションで許可」は同じ文だけに効かせる。
        self.exact_only = true;
        // つないだ先で動くコマンド。
        let command = args
            .iter()
            .position(|arg| !arg.starts_with('-'))
            .map(|at| args[at + 1..].join(" "))
            .filter(|command| !command.is_empty());
        if let Some(command) = command {
            let mut away = State {
                vars: BTreeMap::new(),
                cwds: None,
            };
            self.text(&mut away, &command, stdin);
        }
    }

    fn fetch(&mut self, state: &State, name: &str, args: &[String], stdin: &Stream) {
        let curl = name == "curl";
        // curl の `-O` は値を取らず、URL の名前で今のフォルダに書く。
        let mut saves = false;
        let args: Vec<String> = args
            .iter()
            .map(|arg| match arg.strip_prefix('-') {
                Some(cluster)
                    if curl
                        && cluster.contains('O')
                        && cluster.chars().all(|c| "sSLfOJ".contains(c)) =>
                {
                    saves = true;
                    "-s".to_owned()
                }
                _ => arg.clone(),
            })
            .collect();
        let split = if curl { CURL } else { WGET }.split(&args);
        self.check_split(&split);
        let sites: Vec<Site> = split
            .rest
            .iter()
            .chain(split.all(&["--url"]))
            .map(|url| site(url))
            .collect();
        let local = !sites.is_empty() && sites.iter().all(|site| *site == Site::Local);
        // 「このセッションで許可」は同じ相手だけに効かせる。
        if let [url] = split.rest.as_slice()
            && let Some(host) = host_of(url)
        {
            self.kind = format!("{name} {host}");
        }
        self.fetches += usize::from(!local);
        if sites.contains(&Site::Unclear) {
            self.ask_judge(NETWORK);
        }
        saves |= split.has("--remote-name") || (!curl && split.value(&["-O"]).is_none());
        if saves {
            self.path(state, ITEM, Role::Write);
            let names: Vec<String> = split
                .rest
                .iter()
                .filter_map(|url| url.split(['?', '#']).next()?.rsplit('/').next())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect();
            // 保存する名前は URL で決まる。
            let folder = split.value(&["-P", "--directory-prefix"]);
            for name in &names {
                let path = folder.map_or_else(|| name.clone(), |folder| format!("{folder}/{name}"));
                self.path(state, &path, Role::Write);
            }
            self.note_written(state, &names, None, !local);
        }
        for (option, value) in &split.values {
            match option.as_str() {
                "-o" | "--output" | "--output-document" | "-O" if value != "-" => {
                    saves = true;
                    self.note_written(state, std::slice::from_ref(value), None, !local);
                    // curl の `#1` は URL の一部に置き換わる。
                    if curl && value.contains('#') {
                        self.ask_judge(CommandRisk::UnsafeOption);
                    }
                    self.path(state, value, Role::Write);
                }
                "-w" | "--write-out" => {
                    let file = value.strip_prefix('@');
                    if let Some(file) = file {
                        self.path(state, file, Role::Read);
                    }
                    // `%output{…}` はファイルへ書き出す。ファイルに書いた書式は見ていない。
                    if file.is_some() || value.contains("%output") {
                        self.ask_judge(CommandRisk::UnsafeOption);
                    }
                }
                "-P" | "--directory-prefix" => self.path(state, value, Role::Make),
                "-T" if !curl => {}
                "-T" | "--upload-file" | "--post-file" | "--body-file" => {
                    self.send(state, value, local, stdin);
                }
                "-d" | "--data" | "--data-binary" | "--data-ascii" | "--json" => {
                    self.body(state, value.strip_prefix('@'), local, stdin);
                }
                "-F" | "--form" => {
                    // `名前=@ファイル` と `名前=<ファイル`。
                    let file = value
                        .split_once('=')
                        .and_then(|(_, content)| content.strip_prefix(['@', '<']));
                    self.body(state, file, local, stdin);
                }
                "--data-urlencode" => {
                    // `@ファイル` と `名前@ファイル`。`=` の後ろの `@` は文字。
                    let file = value
                        .split_once('@')
                        .filter(|(head, _)| !head.contains('='))
                        .map(|(_, file)| file);
                    self.body(state, file, local, stdin);
                }
                "--data-raw" | "--form-string" | "--post-data" | "--body-data" => {
                    self.body(state, None, local, stdin);
                }
                "-X" | "--request" | "--method" => {
                    let reads = ["GET", "HEAD", "OPTIONS"]
                        .iter()
                        .any(|method| value.eq_ignore_ascii_case(method));
                    if !reads && !local {
                        self.ask_judge(NETWORK);
                    }
                }
                "-H" | "--header" => {
                    if let Some(file) = value.strip_prefix('@') {
                        self.send(state, file, local, stdin);
                    }
                    let header = value.split(':').next().unwrap_or_default();
                    if !local && crate::masking::secret_name(header) {
                        self.ask_judge(NETWORK);
                    }
                }
                _ => {}
            }
        }
        if saves && !local {
            self.fetched = true;
        }
    }

    /// 送る本文。`file` はファイルの中身を送るときのパス。
    fn body(&mut self, state: &State, file: Option<&str>, local: bool, stdin: &Stream) {
        if let Some(file) = file {
            self.send(state, file, local, stdin);
        }
        if !local {
            self.ask_judge(NETWORK);
            // `-d "$(cat ファイル)"` もファイルの中身を送る。
            if self.file_embedded {
                self.ask_human(Irreversible::SendFile);
            }
        }
    }

    /// ファイルか入力を送る。文の中に書いた入力はファイルの送信とみなさない。
    fn send(&mut self, state: &State, file: &str, local: bool, stdin: &Stream) {
        if file == "-" && !stdin.data {
            return;
        }
        let file = file.split(';').next().unwrap_or_default();
        self.path(state, file, Role::Read);
        if !local {
            self.ask_human(Irreversible::SendFile);
        }
    }
}

const CURL: Options = Options {
    long: &[
        "--silent",
        "--show-error",
        "--location",
        "--fail",
        "--fail-with-body",
        "--head",
        "--include",
        "--verbose",
        "--compressed",
        "--globoff",
        "--remote-name",
        "--create-dirs",
        "--no-progress-meter",
        "--get",
        "--http1.1",
        "--http2",
        "--no-buffer",
    ],
    long_valued: &[
        "--output",
        "--header",
        "--user-agent",
        "--max-time",
        "--connect-timeout",
        "--retry",
        "--retry-delay",
        "--write-out",
        "--request",
        "--max-redirs",
        "--range",
        "--url",
        "--referer",
        "--data",
        "--data-raw",
        "--data-binary",
        "--data-urlencode",
        "--data-ascii",
        "--json",
        "--form",
        "--form-string",
        "--upload-file",
    ],
    ..short("sSLfIivgGN0146", "oHAmwXdFTer")
};

const WGET: Options = Options {
    long: &[
        "--quiet",
        "--no-verbose",
        "--spider",
        "--server-response",
        "--no-clobber",
        "--continue",
    ],
    long_valued: &[
        "--output-document",
        "--directory-prefix",
        "--timeout",
        "--tries",
        "--user-agent",
        "--header",
        "--post-data",
        "--post-file",
        "--body-data",
        "--body-file",
        "--method",
    ],
    ..short("qSncN", "OPTtU")
};

/// コンテナの中でコマンドを動かすか（`docker exec`・`docker compose run`・`kubectl exec`）。
fn runs_inside(name: &str, args: &[String]) -> bool {
    let words = Words::of(name, args);
    let mut leading = words.sure().into_iter().take(2);
    leading.any(|word| word == "exec" || (word == "run" && name != "kubectl"))
}

/// URL の相手の名前。
fn host_of(url: &str) -> Option<String> {
    let text = if url.contains("://") {
        url.to_owned()
    } else {
        format!("http://{url}")
    };
    reqwest::Url::parse(&text)
        .ok()?
        .host_str()
        .map(str::to_owned)
}

/// `echo` と `printf` の出力。
fn printed(name: &str, args: &[String]) -> Stream {
    if !args.iter().all(|arg| known(arg)) {
        return Stream::data();
    }
    // 始めに並ぶオプション（`-ne` のようにまとめた物を含む）だけを外す。
    let is_option = |arg: &&String| {
        arg.strip_prefix('-').is_some_and(|letters| {
            !letters.is_empty() && letters.chars().all(|c| "neE".contains(c))
        })
    };
    let words: Vec<String> = args.iter().skip_while(is_option).cloned().collect();
    let text = words.join(" ");
    // エスケープと書式は開かない。
    // zsh の `echo -` は `-` を出さない。
    if name == "printf" || text.contains('\\') || words.first().is_some_and(|word| word == "-") {
        return Stream::default();
    }
    Stream {
        items: Some(vec![text.clone()]),
        data: false,
        text: Some(text),
    }
}
