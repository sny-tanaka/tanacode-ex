//! git のコマンド。
//!
//! 読むだけの物・コミット・ブランチの作成と切り替え・自分のブランチへの通常の push は安全とします。強制 push とリモートの
//! ブランチの削除は人に聞きます。git は長いオプションの省略（`--forc`）を受け付けるため、先頭の一致でも見ます。

use super::options::{Options, short};
use super::{CURRENT_BRANCH, Checker, ITEM, NUMBER, Role, State, Stream, known};
use crate::delegation::{self, CommandRisk, RiskyCommand, SensitivePath};
use crate::irreversible::Irreversible;

/// 読むだけの git のコマンドで許す長いオプション。書き出す `--output` と、ほかの道具を動かす `--ext-diff`・
/// `--textconv`・`--open-files-in-pager` は入れない。
const READING: Options = Options {
    short: "0123456789abcdefghiklmnopqrstuvwzABCDEFGHILMNPRSTUVWXYZ",
    valued: "",
    long: &[
        "--abbrev-commit",
        "--abbrev-ref",
        "--abbrev=",
        "--absolute-git-dir",
        "--after=",
        "--ahead-behind",
        "--all",
        "--always",
        "--author=",
        "--batch",
        "--batch-check",
        "--before=",
        "--branch",
        "--branches=",
        "--cached",
        "--check",
        "--cherry-pick",
        "--color=",
        "--contains=",
        "--count=",
        "--color-words",
        "--dirty",
        "--exit-code",
        "--no-index",
        "--remotes",
        "--date-order",
        "--date=",
        "--decorate=",
        "--deleted",
        "--diff-filter=",
        "--error-unmatch",
        "--exclude-standard",
        "--first-parent",
        "--find-renames=",
        "--follow",
        "--format=",
        "--full-name",
        "--fuzzy=",
        "--get",
        "--get-all",
        "--get-regexp",
        "--git-common-dir",
        "--git-dir",
        "--git-path",
        "--graph",
        "--grep=",
        "--heads",
        "--histogram",
        "--ignore-all-space",
        "--ignore-space-change",
        "--ignored=",
        "--is-ancestor",
        "--is-inside-work-tree",
        "--left-right",
        "--line-porcelain",
        "--list",
        "--long",
        "--max-count=",
        "--merge-base",
        "--merged=",
        "--merges",
        "--minimal",
        "--modified",
        "--name-only",
        "--name-status",
        "--no-abbrev",
        "--no-ahead-behind",
        "--no-color",
        "--no-contains=",
        "--no-ext-diff",
        "--no-merged=",
        "--no-merges",
        "--no-patch",
        "--no-renames",
        "--no-textconv",
        "--numstat",
        "--oneline",
        "--others",
        "--patch",
        "--patience",
        "--points-at=",
        "--porcelain=",
        "--pretty=",
        "--quiet",
        "--refs",
        "--reverse",
        "--short=",
        "--shortstat",
        "--show-current",
        "--show-origin",
        "--show-prefix",
        "--show-toplevel",
        "--since=",
        "--sort=",
        "--staged",
        "--stage",
        "--stat=",
        "--summary",
        "--symbolic",
        "--symbolic-full-name",
        "--tags=",
        "--topo-order",
        "--unified=",
        "--unmerged",
        "--until=",
        "--untracked-files=",
        "--verbose",
        "--verify",
        "--word-diff=",
        "--word-regexp",
    ],
    long_valued: &[],
};

/// いつも読むだけの git のコマンド。
const READERS: [&str; 26] = [
    "status",
    "diff",
    "log",
    "show",
    "blame",
    "rev-parse",
    "rev-list",
    "ls-files",
    "ls-tree",
    "ls-remote",
    "merge-base",
    "describe",
    "cat-file",
    "shortlog",
    "grep",
    "for-each-ref",
    "name-rev",
    "count-objects",
    "check-ignore",
    "check-attr",
    "diff-tree",
    "diff-index",
    "range-diff",
    "whatchanged",
    "show-ref",
    "version",
];

/// 通常の push の先にできない共有のブランチ（判定に回す）。
const SHARED_BRANCHES: [&str; 8] = [
    "main",
    "master",
    "develop",
    "trunk",
    "production",
    "prod",
    "staging",
    "gh-pages",
];

/// 動き方を変えない `-c` の設定の名前。
const HARMLESS_SETTINGS: [&str; 6] = [
    "color.ui",
    "core.quotepath",
    "core.quotePath",
    "user.name",
    "user.email",
    "init.defaultBranch",
];

/// フォルダを消さず、リンクも増やさない git のコマンド。
const KEEPS_FILES: [&str; 7] = ["add", "commit", "push", "fetch", "branch", "tag", "remote"];

impl Checker<'_> {
    pub(super) fn git(&mut self, outer: &mut State, args: &[String], stdin: &Stream) -> Stream {
        let mut state = outer.clone();
        let mut at = 0;
        while let Some(option) = args.get(at).filter(|arg| arg.starts_with('-')) {
            at += 1;
            match option.as_str() {
                "-C" => {
                    let folder = args.get(at).cloned().unwrap_or_default();
                    at += 1;
                    self.change_folder(&mut state, std::slice::from_ref(&folder));
                    // 移れなければ git は何もしない。
                    self.failure = None;
                }
                "-c" => {
                    let setting = args.get(at).map_or("", String::as_str);
                    at += 1;
                    let name = setting.split('=').next().unwrap_or_default();
                    if !HARMLESS_SETTINGS.contains(&name) && setting != "core.pager=cat" {
                        self.ask_judge(CommandRisk::UnsafeOption);
                    }
                }
                "--no-pager" | "-P" | "--no-optional-locks" | "--version" | "--help" => {}
                _ => {
                    self.ask_judge(CommandRisk::UnsafeOption);
                    if ["--git-dir", "--work-tree", "--namespace"].contains(&option.as_str()) {
                        at += 1;
                    }
                }
            }
        }
        self.certain = false;
        let Some((sub, args)) = args.get(at..).and_then(<[String]>::split_first) else {
            return Stream::data();
        };
        let sub = sub.to_lowercase();
        self.kind = format!("git {sub}");
        if !["init", "clone", "version"].contains(&sub.as_str()) && !self.git_ready(&state) {
            self.ask_judge(CommandRisk::NoGitDir);
        }
        if READERS.contains(&sub.as_str()) {
            return self.git_read(&state, &sub, args);
        }
        self.changes = true;
        // ほかのリポジトリのファイルと履歴を変えない。
        const LOOKS: [&str; 6] = ["branch", "remote", "config", "tag", "reflog", "worktree"];
        if !LOOKS.contains(&sub.as_str()) {
            self.at_work(&state);
        }
        self.git_change(&state, &sub, args, stdin);
        if !KEEPS_FILES.contains(&sub.as_str()) {
            self.touched = true;
            let creates = args
                .iter()
                .any(|arg| ["-b", "-c", "--create"].contains(&arg.as_str()));
            self.updated |= !creates;
        }
        let elsewhere = state.cwds != outer.cwds;
        match sub.as_str() {
            "branch" if args.iter().any(|arg| arg == "--show-current") => {
                self.current_branch(&state)
            }
            // 後ろの部分で今いるブランチ。
            "checkout" | "switch" => {
                let created = args
                    .iter()
                    .position(|arg| {
                        ["-b", "-c", "-B", "-C", "--create", "--orphan"].contains(&arg.as_str())
                    })
                    .and_then(|at| args.get(at + 1));
                let named = created.or_else(|| args.iter().find(|arg| !arg.starts_with('-')));
                let values = named
                    .filter(|name| known(name) && !elsewhere)
                    .map(|name| vec![name.clone()]);
                // 切り替えに失敗すると、今のブランチに残る。
                if !outer.vars.contains_key(CURRENT_BRANCH) {
                    let current = self.current_branch(&state).items;
                    outer.vars.insert(CURRENT_BRANCH.to_owned(), current);
                }
                self.failure = Some(outer.clone());
                outer.vars.insert(CURRENT_BRANCH.to_owned(), values);
                Stream::data()
            }
            // 今のブランチの名前を変えるか、別のブランチへ移る。
            "branch" | "rebase"
                if args.iter().any(|arg| {
                    arg == "--move"
                        || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('m'))
                }) || (sub == "rebase"
                    && args.iter().filter(|arg| !arg.starts_with('-')).count() > 1) =>
            {
                outer.vars.insert(CURRENT_BRANCH.to_owned(), None);
                Stream::data()
            }
            _ => Stream::data(),
        }
    }

    fn git_ready(&self, state: &State) -> bool {
        state
            .cwds
            .as_ref()
            .is_some_and(|cwds| cwds.iter().all(|cwd| self.around.git_ready(cwd)))
    }

    fn git_read(&mut self, state: &State, sub: &str, args: &[String]) -> Stream {
        let split = READING.split(args);
        self.check_split(&split);
        // 外のファイルどうしも比べて中身を出す。
        if sub == "diff" {
            for path in &split.rest {
                // `origin/main` のようなブランチの名前はパスではない。
                let is_path = path.starts_with(['/', '~'])
                    || path.split('/').any(|part| part == "..")
                    || !known(path)
                    || state.cwds.as_ref().is_none_or(|cwds| {
                        cwds.iter()
                            .any(|cwd| cwd.join(path).symlink_metadata().is_ok())
                    });
                if is_path {
                    self.path(state, path, Role::Read);
                }
            }
        }
        // 引数をそのまま出すことと、パスを出すオプションがあるので、決まった形だけを追う。
        let head = matches!(split.rest.as_slice(), [only] if only == "HEAD");
        let no_message = split
            .value(&["--format", "--pretty"])
            .is_some_and(|format| ["", "format:"].contains(&format.as_str()));
        match sub {
            "rev-parse" if split.only(&["--show-toplevel"]) && split.rest.is_empty() => {
                let tops: Option<Vec<String>> = state.cwds.as_ref().and_then(|cwds| {
                    cwds.iter()
                        .map(|cwd| {
                            let real = std::fs::canonicalize(cwd).ok()?;
                            let top = self.around.git_top(&real)?;
                            Some(top.to_string_lossy().into_owned())
                        })
                        .collect()
                });
                tops.map_or_else(Stream::data, Stream::items)
            }
            "rev-parse" if split.only(&["--abbrev-ref"]) && head => self.current_branch(state),
            "rev-parse"
                if (head || split.has("--verify"))
                    && split.only(&["--short", "--verify", "--quiet", "-q"]) =>
            {
                Stream::token()
            }
            "merge-base" | "describe" => Stream::token(),
            "rev-list"
                if split.only(&[
                    "--count",
                    "--all",
                    "--max-count",
                    "-n",
                    "--reverse",
                    "--first-parent",
                    "--no-merges",
                    "--merges",
                ]) =>
            {
                Stream::token()
            }
            "ls-files" if !split.has("--format") && !split.has_value(&["--format"]) => {
                Stream::items(vec![ITEM.to_owned()])
            }
            "diff" if split.has("--name-only") => Stream::items(vec![ITEM.to_owned()]),
            // `HEAD:ファイル` は中身を出す。
            "show" | "log"
                if split.has("--name-only")
                    && no_message
                    && !split.rest.iter().any(|arg| arg.contains(':')) =>
            {
                Stream::items(vec![ITEM.to_owned()])
            }
            _ => Stream::data(),
        }
    }

    fn current_branch(&self, state: &State) -> Stream {
        if self.branch_lost {
            return Stream::data();
        }
        if let Some(values) = state.vars.get(CURRENT_BRANCH) {
            return values.clone().map_or_else(Stream::data, Stream::items);
        }
        let branches: Option<Vec<String>> = state.cwds.as_ref().and_then(|cwds| {
            cwds.iter()
                .map(|cwd| self.around.branch(cwd))
                .collect::<Option<Vec<_>>>()
        });
        branches.map_or_else(Stream::data, Stream::items)
    }

    fn git_change(&mut self, state: &State, sub: &str, args: &[String], stdin: &Stream) {
        let rewrite = CommandRisk::Known(RiskyCommand::GitRewrite);
        let first = args.first().map_or("", String::as_str);
        match sub {
            "push" => self.push(state, args),
            "add" => {
                let split = Options {
                    long: &[
                        "--all",
                        "--update",
                        "--force",
                        "--intent-to-add",
                        "--dry-run",
                    ],
                    ..short("AuvnNf", "")
                }
                .split(args);
                self.check_split(&split);
            }
            "commit" => {
                let split = Options {
                    long: &[
                        "--amend",
                        "--no-edit",
                        "--all",
                        "--quiet",
                        "--allow-empty",
                        "--allow-empty-message",
                        "--signoff",
                        "--no-gpg-sign",
                        "--verbose",
                        "--only",
                        "--dry-run",
                    ],
                    long_valued: &["--message", "--file", "--author", "--date", "--fixup"],
                    ..short("aqsveo", "mFcC")
                }
                .split(args);
                self.check_split(&split);
                for file in split.all(&["-F", "--file"]) {
                    self.path(state, file, Role::Read);
                }
            }
            "branch" => self.branch(args),
            "checkout" | "switch" => self.switch(state, args),
            "stash" => {
                if ![
                    "", "list", "show", "push", "pop", "apply", "save", "-u", "-m",
                ]
                .contains(&first)
                {
                    self.ask_judge(rewrite);
                }
            }
            "fetch" | "pull" => {
                let split = Options {
                    long: &[
                        "--all",
                        "--prune",
                        "--tags",
                        "--no-tags",
                        "--depth=",
                        "--quiet",
                        "--dry-run",
                        "--unshallow",
                        "--verbose",
                        "--rebase=",
                        "--no-rebase",
                        "--ff-only",
                        "--ff",
                        "--no-ff",
                        "--no-edit",
                        "--autostash",
                    ],
                    ..short("apPtqvfr", "j")
                }
                .split(args);
                self.check_split(&split);
                self.repository(split.rest.first());
            }
            "merge" | "rebase" | "cherry-pick" | "revert" => {
                let split = Options {
                    long: &[
                        "--abort",
                        "--continue",
                        "--skip",
                        "--quit",
                        "--no-ff",
                        "--ff-only",
                        "--ff",
                        "--squash",
                        "--no-edit",
                        "--no-commit",
                        "--quiet",
                        "--autostash",
                        "--autosquash",
                        "--no-stat",
                    ],
                    long_valued: &["--onto", "--message"],
                    ..short("qnx", "m")
                }
                .split(args);
                // `cherry-pick -x` は元のコミットを書き添えるだけだが、`rebase -x` はコマンドを動かす。
                if split.strange || (sub == "rebase" && split.has("-x")) {
                    self.ask_judge(rewrite);
                }
            }
            "reset" => {
                let split = Options {
                    long: &["--soft", "--mixed", "--quiet"],
                    ..short("qN", "")
                }
                .split(args);
                if split.strange {
                    self.ask_judge(rewrite);
                }
            }
            "restore" => {
                let split = Options {
                    long: &["--staged"],
                    ..short("S", "")
                }
                .split(args);
                // 作業中の変更は戻せなくなる。
                if split.strange || !split.has_any(&["--staged", "-S"]) {
                    self.ask_judge(rewrite);
                }
            }
            "rm" => {
                let split = Options {
                    long: &["--cached", "--force", "--quiet", "--dry-run"],
                    ..short("rfqn", "")
                }
                .split(args);
                self.check_split(&split);
                for path in &split.rest {
                    self.path(state, path, Role::Delete);
                }
            }
            "mv" => {
                let split = short("fknv", "").split(args);
                self.check_split(&split);
                for path in &split.rest {
                    self.path(state, path, Role::Write);
                }
            }
            "tag" => {
                let split = Options {
                    long: &[
                        "--list",
                        "--annotate",
                        "--sort=",
                        "--contains=",
                        "--points-at=",
                    ],
                    long_valued: &["--message"],
                    ..short("lna0123456789", "m")
                }
                .split(args);
                if split.strange {
                    self.ask_judge(rewrite);
                }
            }
            "remote" => {
                let action = args.iter().find(|arg| !arg.starts_with('-'));
                if action.is_some_and(|action| !["show", "get-url"].contains(&action.as_str())) {
                    self.ask_judge(rewrite);
                }
            }
            "reflog" => {
                if !["", "show"].contains(&first) {
                    self.ask_judge(rewrite);
                }
            }
            "config" => {
                let split = READING.split(args);
                let reads = !split.strange
                    && (split.has_any(&["--get", "--get-all", "--get-regexp", "--list", "-l"])
                        || split.rest.len() == 1);
                // `-f` で別のファイルを設定として読める。
                for path in &split.rest {
                    self.path(state, path, Role::Read);
                }
                if !reads {
                    self.ask_judge(CommandRisk::SensitivePath(SensitivePath::GitConfig));
                } else if args.iter().any(|arg| arg.to_lowercase().contains("token")) {
                    self.ask_human(Irreversible::ReadSecret);
                }
            }
            "worktree" => match first {
                "list" => {}
                "add" => {
                    let split = short("fq", "bB").split(&args[1..]);
                    self.check_split(&split);
                    if let Some(path) = split.rest.first() {
                        self.path(state, path, Role::Write);
                    }
                }
                _ => self.refined(args),
            },
            "init" => {
                let split = Options {
                    long: &["--quiet"],
                    ..short("q", "b")
                }
                .split(args);
                self.check_split(&split);
                for path in &split.rest {
                    self.path(state, path, Role::Make);
                }
            }
            "clone" => {
                let split = Options {
                    long: &["--quiet", "--single-branch", "--no-tags", "--bare"],
                    long_valued: &["--depth", "--branch", "--filter"],
                    ..short("q", "b")
                }
                .split(args);
                self.check_split(&split);
                self.repository(split.rest.first());
                let folder = split.rest.get(1).map_or(ITEM, String::as_str);
                self.path(state, folder, Role::Write);
                self.fetched = true;
                self.moved = true;
            }
            "apply" => {
                let split = Options {
                    long: &[
                        "--check",
                        "--stat",
                        "--index",
                        "--cached",
                        "--3way",
                        "--reverse",
                    ],
                    long_valued: &["--whitespace"],
                    ..short("3Rv", "p")
                }
                .split(args);
                self.check_split(&split);
                for path in &split.rest {
                    self.path(state, path, Role::Read);
                }
                // 作業フォルダのファイルを書き換えない使い方。
                if split.has_any(&["--check", "--stat", "--cached"]) {
                    return;
                }
                let strips = split.value(&["-p"]).map_or(Some(1), |it| it.parse().ok());
                let input = "-".to_owned();
                let files = if split.rest.is_empty() {
                    std::slice::from_ref(&input)
                } else {
                    &split.rest
                };
                for file in files {
                    let text = if file == "-" {
                        stdin.text.clone()
                    } else {
                        self.patch_text(state, file)
                    };
                    self.patched(state, text.as_deref(), strips);
                }
            }
            // 消す物の一覧を出すだけ。
            "clean"
                if args.iter().all(|arg| {
                    ["-n", "--dry-run", "-d", "-x", "-nd", "-ndx"].contains(&arg.as_str())
                }) && args
                    .iter()
                    .any(|arg| arg == "--dry-run" || arg.starts_with("-n")) => {}
            // 作業中の変更・履歴・参照を捨てられる物。
            "clean" | "gc" | "prune" | "filter-branch" | "filter-repo" | "update-ref"
            | "symbolic-ref" | "read-tree" | "checkout-index" | "replace" => {
                self.ask_judge(rewrite);
            }
            "submodule" if first == "status" => {}
            "lfs" if ["ls-files", "status", "env"].contains(&first) => {}
            _ => self.ask_judge(CommandRisk::Unknown),
        }
    }

    /// 取ってくる先。`ext::` のような書き方はコマンドを動かす。
    fn repository(&mut self, name: Option<&String>) {
        if name.is_some_and(|name| name.contains("::") || name.starts_with('-')) {
            self.ask_judge(CommandRisk::Known(RiskyCommand::Network));
        }
    }

    /// worktree とブランチを消すコマンドを、だれの物かで分けて判定に回す。
    fn refined(&mut self, args: &[String]) {
        let own = self.around.own.as_ref();
        let refined = delegation::refine(RiskyCommand::GitRewrite, args, own);
        self.ask_judge(CommandRisk::Known(refined));
    }

    fn branch(&mut self, args: &[String]) {
        let split = Options {
            long: &[
                "--all",
                "--remotes",
                "--list",
                "--verbose",
                "--show-current",
                "--contains=",
                "--merged=",
                "--no-merged=",
                "--format=",
                "--sort=",
                "--no-color",
                "--track=",
                "--move",
                "--unset-upstream",
            ],
            long_valued: &["--set-upstream-to"],
            ..short("arlvtmq", "u")
        }
        .split(args);
        if split.strange {
            self.refined(args);
        }
    }

    fn switch(&mut self, state: &State, args: &[String]) {
        let split = Options {
            long: &[
                "--create",
                "--quiet",
                "--track=",
                "--detach",
                "--no-track",
                "--guess",
                "--orphan",
            ],
            ..short("qtd", "bc")
        }
        .split(args);
        // ファイルの名前なら、作業中の変更を捨てて元に戻す。
        let restores = args.iter().any(|arg| arg == "--")
            || split
                .rest
                .iter()
                .any(|name| name.starts_with(':') || name.contains(['*', '?', '[']))
            || split.rest.len() > 1 && split.value(&["-b", "-c"]).is_none()
            || split.rest.iter().any(|name| {
                state
                    .cwds
                    .iter()
                    .flatten()
                    .any(|cwd| cwd.join(name).exists())
            });
        if split.strange || restores {
            self.ask_judge(CommandRisk::Known(RiskyCommand::GitRewrite));
        }
    }

    fn push(&mut self, state: &State, args: &[String]) {
        let split = Options {
            long: &[
                "--set-upstream",
                "--quiet",
                "--verbose",
                "--progress",
                "--no-progress",
                "--porcelain",
                "--dry-run",
            ],
            ..short("uqvn", "")
        }
        .split(args);
        let rehearsal = split.has_any(&["--dry-run", "-n"])
            && !split.flags.iter().any(|flag| flag.starts_with("--no-d"));
        // 省略した長いオプションも同じ物として見る。
        let rewrites = split.flags.iter().any(|flag| {
            flag == "-f"
                || flag == "-d"
                || (flag.starts_with("--fo") && !flag.starts_with("--fol"))
                || flag.starts_with("--de")
                || flag.starts_with("--m")
                || flag.starts_with("--pru")
        }) || split.rest.iter().any(|spec| spec.starts_with('+'))
            || split.rest.iter().skip(1).any(|spec| spec.starts_with(':'));
        if rewrites && !rehearsal {
            self.ask_human(Irreversible::RewriteRemote);
        }
        self.check_split(&split);
        if rehearsal {
            return;
        }
        if split
            .rest
            .first()
            .is_some_and(|remote| super::tables::LIVE_REMOTES.contains(&remote.as_str()))
        {
            self.ask_human(Irreversible::Deploy);
        }
        let ordinary = CommandRisk::Known(RiskyCommand::GitPush);
        // 名前でなく場所を書いた送り先は、いつものリモートではない。
        if split
            .rest
            .first()
            .is_some_and(|remote| remote.contains([':', '/', '.']) || !known(remote))
        {
            self.ask_judge(ordinary);
        }
        let current = self.current_branch(state).items.unwrap_or_default();
        let mut targets: Vec<&str> = split
            .rest
            .iter()
            .skip(1)
            .map(|spec| spec.rsplit(':').next().unwrap_or_default())
            .collect();
        if targets.is_empty() {
            targets.push("HEAD");
        }
        for target in targets {
            let target = target.strip_prefix("refs/heads/").unwrap_or(target);
            let named: Vec<&str> = if target == "HEAD" {
                current.iter().map(String::as_str).collect()
            } else {
                vec![target]
            };
            let own = !named.is_empty()
                && named.iter().all(|name| {
                    current.iter().any(|current| current == name)
                        && !SHARED_BRANCHES.contains(name)
                        && *name != NUMBER
                });
            if !own {
                self.ask_judge(ordinary);
            }
        }
    }
}
