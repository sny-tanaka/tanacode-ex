//! 取り消せない操作のコマンド・開発の道具・ほかのコマンドを動かすコマンドの表と、名前や URL の見分け方。

use super::UNKNOWN;
use crate::irreversible::Irreversible::{
    self, DeleteData, Deploy, Payment, Publish, ReadSecret, RewriteRemote, SendFile,
};

/// 引数の値が分からなくても何も変えないコマンド。
pub(super) const TOLERANT: [&str; 21] = [
    "echo", "printf", "test", "[", "[[", "true", "false", ":", "exit", "return", "break",
    "continue", "shift", "sleep", "wait", "read", "export", "local", "declare", "typeset",
    "readonly",
];

/// シェルが自分で書き換えるか代入を受け付けない変数。代入した値のままとは限らない。
pub(super) const SHELL_VARIABLES: [&str; 26] = [
    "_",
    "PWD",
    "OLDPWD",
    "REPLY",
    "MATCH",
    "MBEGIN",
    "MEND",
    "match",
    "RANDOM",
    "SRANDOM",
    "SECONDS",
    "LINENO",
    "UID",
    "EUID",
    "GID",
    "EGID",
    "PPID",
    "BASHPID",
    "OPTARG",
    "OPTIND",
    "HISTCMD",
    "FUNCNAME",
    "EPOCHSECONDS",
    "status",
    "path",
    "argv",
];

/// 今のシェルの中で動き、前に付けた代入が後ろまで残るシェルのある組み込みのコマンド。
pub(super) const BUILTINS: [&str; 21] = [
    "eval", "source", ".", "builtin", "command", "exec", "read", "export", "local", "declare",
    "typeset", "readonly", "unset", "set", "trap", "cd", "pushd", "popd", ":", "shift", "noglob",
];

/// 後ろのコマンドを今のシェルの中で動かすコマンド。
pub(super) const IN_SHELL: [&str; 2] = ["time", "builtin"];

/// フォルダを消すことも移すことも無いコマンド（読むだけのコマンドは `readers`、git は `git` で決める）。
pub(super) const KEEPS_FOLDERS: [&str; 43] = [
    "echo", "printf", "test", "[", "[[", "true", "false", ":", "exit", "return", "break",
    "continue", "shift", "read", "export", "local", "declare", "typeset", "readonly", "cd",
    "pushd", "popd", "pwd", "set", "unset", "shopt", "eval", "awk", "jq", "sed", "mktemp", "mkdir",
    "touch", "tee", "cp", "curl", "gh", "ps", "env", "printenv", "git", "xargs", "find",
];

/// リポジトリのコードを動かす普段の開発の道具。
pub(super) const DEV_TOOLS: &[&str] = &[
    "make",
    "gmake",
    "just",
    "task",
    "rake",
    "gradle",
    "gradlew",
    "mvn",
    "mvnw",
    "ninja",
    "cmake",
    "ctest",
    "meson",
    "xcodebuild",
    "swift",
    "swiftc",
    "swiftlint",
    "swiftformat",
    "rustc",
    "rustfmt",
    "pytest",
    "ruff",
    "black",
    "isort",
    "mypy",
    "pyright",
    "flake8",
    "pylint",
    "tox",
    "nox",
    "tsc",
    "tsx",
    "ts-node",
    "eslint",
    "prettier",
    "biome",
    "oxlint",
    "vitest",
    "jest",
    "mocha",
    "playwright",
    "vite",
    "next",
    "webpack",
    "rollup",
    "esbuild",
    "tsup",
    "turbo",
    "nx",
    "storybook",
    "stylelint",
    "markdownlint",
    "markdownlint-cli2",
    "rspec",
    "rubocop",
    "phpunit",
    "phpstan",
    "golangci-lint",
    "gofmt",
    "goimports",
    "staticcheck",
    "clang",
    "clang-format",
    "clang-tidy",
    "gcc",
    "cc",
    "g++",
    "clang++",
    "ktlint",
    "detekt",
    "shellcheck",
    "shfmt",
    "actionlint",
    "yamllint",
    "hadolint",
    "taplo",
    "typos",
    "vue-tsc",
    "svelte-check",
    "astro",
    "lint-staged",
    "knip",
    "cspell",
    "flutter",
    "javac",
    "protoc",
    "pre-commit",
    "tokei",
    "cloc",
];

/// タスクの名前を引数に取る道具。
pub(super) const TASK_RUNNERS: [&str; 11] = [
    "make", "gmake", "just", "task", "rake", "gradle", "gradlew", "mvn", "mvnw", "turbo", "nx",
];

/// 取り消せない操作のコマンド（プログラムの名前・引数の中で続けて現れる語・種類）。語が空ならいつも当てる。
/// `git`・`curl`・`rm` のように引数で働きが分かれる物はそれぞれの調べ方が決める。
pub(super) const IRREVERSIBLE: &[(&str, &[&str], Irreversible)] = &[
    ("npm", &["publish"], Publish),
    ("npm", &["unpublish"], Publish),
    ("npm", &["deprecate"], Publish),
    ("npm", &["dist-tag"], Publish),
    ("npm", &["access"], Publish),
    ("npm", &["owner"], Publish),
    ("pnpm", &["publish"], Publish),
    ("yarn", &["publish"], Publish),
    ("yarn", &["npm", "publish"], Publish),
    ("bun", &["publish"], Publish),
    ("deno", &["publish"], Publish),
    ("cargo", &["publish"], Publish),
    ("flutter", &["pub", "publish"], Publish),
    ("dart", &["pub", "publish"], Publish),
    ("swift", &["package-registry", "publish"], Publish),
    ("cargo", &["yank"], Publish),
    ("cargo", &["owner"], Publish),
    ("cargo", &["release"], Publish),
    ("gem", &["push"], Publish),
    ("gem", &["yank"], Publish),
    ("twine", &["upload"], Publish),
    ("poetry", &["publish"], Publish),
    ("uv", &["publish"], Publish),
    ("flit", &["publish"], Publish),
    ("hatch", &["publish"], Publish),
    ("docker", &["push"], Publish),
    ("podman", &["push"], Publish),
    ("nerdctl", &["push"], Publish),
    ("buildah", &["push"], Publish),
    ("crane", &["push"], Publish),
    ("oras", &["push"], Publish),
    ("skopeo", &["copy"], Publish),
    ("dropdb", &[], DeleteData),
    ("mysqladmin", &["drop"], DeleteData),
    ("prisma", &["migrate", "reset"], DeleteData),
    ("rails", &["db:drop"], DeleteData),
    ("rake", &["db:drop"], DeleteData),
    ("helm", &["push"], Publish),
    ("mvn", &["deploy"], Publish),
    ("mvnw", &["deploy"], Publish),
    ("pod", &["trunk", "push"], Publish),
    ("vsce", &["publish"], Publish),
    ("ovsx", &["publish"], Publish),
    ("dotnet", &["nuget", "push"], Publish),
    ("changeset", &["publish"], Publish),
    ("lerna", &["publish"], Publish),
    ("goreleaser", &["release"], Publish),
    ("release-it", &[], Publish),
    ("semantic-release", &[], Publish),
    ("gh", &["release", "create"], Publish),
    ("gh", &["release", "upload"], Publish),
    ("gh", &["release", "edit"], Publish),
    ("gh", &["repo", "edit"], Publish),
    ("gh", &["release", "delete"], RewriteRemote),
    ("gh", &["repo", "delete"], RewriteRemote),
    ("gh", &["repo", "archive"], RewriteRemote),
    ("gh", &["gist", "create"], SendFile),
    ("gh", &["auth", "token"], ReadSecret),
    ("vercel", &["deploy"], Deploy),
    ("vercel", &["promote"], Deploy),
    ("vercel", &["remove"], Deploy),
    ("netlify", &["deploy"], Deploy),
    ("wrangler", &["deploy"], Deploy),
    ("wrangler", &["publish"], Deploy),
    ("wrangler", &["delete"], Deploy),
    ("firebase", &["deploy"], Deploy),
    ("fly", &["deploy"], Deploy),
    ("flyctl", &["deploy"], Deploy),
    ("railway", &["up"], Deploy),
    ("heroku", &["releases:rollback"], Deploy),
    ("heroku", &["apps:destroy"], Deploy),
    ("kubectl", &["apply"], Deploy),
    ("kubectl", &["delete"], Deploy),
    ("kubectl", &["create"], Deploy),
    ("kubectl", &["replace"], Deploy),
    ("kubectl", &["patch"], Deploy),
    ("kubectl", &["scale"], Deploy),
    ("kubectl", &["rollout"], Deploy),
    ("kubectl", &["get", "secret"], ReadSecret),
    ("kubectl", &["get", "secrets"], ReadSecret),
    ("helm", &["install"], Deploy),
    ("helm", &["upgrade"], Deploy),
    ("helm", &["uninstall"], Deploy),
    ("terraform", &["apply"], Deploy),
    ("terraform", &["destroy"], Deploy),
    ("tofu", &["apply"], Deploy),
    ("tofu", &["destroy"], Deploy),
    ("pulumi", &["up"], Deploy),
    ("pulumi", &["destroy"], Deploy),
    ("cdk", &["deploy"], Deploy),
    ("cdk", &["destroy"], Deploy),
    ("sam", &["deploy"], Deploy),
    ("serverless", &["deploy"], Deploy),
    ("sls", &["deploy"], Deploy),
    ("ansible-playbook", &[], Deploy),
    ("eb", &["deploy"], Deploy),
    ("cap", &["production"], Deploy),
    ("supabase", &["db", "push"], Deploy),
    ("supabase", &["functions", "deploy"], Deploy),
    ("prisma", &["migrate", "deploy"], Deploy),
    ("eas", &["submit"], Publish),
    ("eas", &["update"], Deploy),
    ("xcrun", &["altool"], Publish),
    ("xcrun", &["notarytool", "submit"], SendFile),
    ("aws", &["s3", "rm"], Deploy),
    ("aws", &["s3", "rb"], Deploy),
    ("stripe", &["create"], Payment),
    ("stripe", &["update"], Payment),
    ("stripe", &["cancel"], Payment),
    ("stripe", &["confirm"], Payment),
    ("stripe", &["capture"], Payment),
    ("stripe", &["pay"], Payment),
    ("stripe", &["post"], Payment),
    ("stripe", &["delete"], Payment),
    ("security", &["find-generic-password"], ReadSecret),
    ("security", &["find-internet-password"], ReadSecret),
    ("security", &["dump-keychain"], ReadSecret),
    ("security", &["export"], ReadSecret),
    ("op", &["read"], ReadSecret),
    ("op", &["item", "get"], ReadSecret),
    ("op", &["document", "get"], ReadSecret),
    ("pass", &["show"], ReadSecret),
    ("vault", &["read"], ReadSecret),
    ("vault", &["kv", "get"], ReadSecret),
    ("gcloud", &["auth", "print-access-token"], ReadSecret),
    ("gcloud", &["secrets", "versions", "access"], ReadSecret),
    ("aws", &["secretsmanager", "get-secret-value"], ReadSecret),
    ("aws", &["configure", "get"], ReadSecret),
    ("aws", &["configure", "export-credentials"], ReadSecret),
    ("git", &["credential", "fill"], ReadSecret),
    ("gpg", &["--export-secret-keys"], ReadSecret),
];

/// 取り消せない操作の表に当たりうるコマンドの、Claude Code の許可の決まりでの書き方（`git *push*` など）。引数の順と
/// 間のオプションによらず当たるよう、広めに書きます。
pub(crate) fn irreversible_patterns() -> std::collections::BTreeSet<String> {
    // 表の外で見分ける物（強制 push・フォルダの外の削除・ファイルの送信）。
    let others = ["git *push*", "rm *", "scp *", "rsync *", "curl *@*"];
    IRREVERSIBLE
        .iter()
        .flat_map(|(program, words, _)| {
            if words.is_empty() {
                vec![(*program).to_owned(), format!("{program} *")]
            } else {
                vec![format!("{program} *{}*", words.join("*"))]
            }
        })
        .chain(others.map(str::to_owned))
        .collect()
}

/// クラウドの資源を扱うコマンド。
const CLOUDS: [&str; 16] = [
    "aws",
    "gcloud",
    "gsutil",
    "az",
    "doctl",
    "hcloud",
    "oci",
    "eksctl",
    "firebase",
    "heroku",
    "fly",
    "flyctl",
    "supabase",
    "netlify",
    "vercel",
    "linode-cli",
];

/// クラウドの資源を消すコマンドか（`aws rds delete-db-instance`・`gcloud sql instances delete` など）。
pub(super) fn deletes_cloud(name: &str, plain: &[String]) -> bool {
    const DELETES: [&str; 8] = [
        "delete",
        "destroy",
        "terminate",
        "purge",
        "drop",
        "deregister",
        "rm",
        "rb",
    ];
    // 後ろの引数は資源の名前。
    let depth = if name == "aws" { 2 } else { 5 };
    CLOUDS.contains(&name)
        && plain.iter().take(depth).any(|arg| {
            crate::irreversible::words(arg)
                .iter()
                .any(|word| DELETES.contains(&word.as_str()))
        })
}

/// データベースにつなぐコマンド。
pub(super) const DATABASES: [&str; 12] = [
    "psql",
    "mysql",
    "mariadb",
    "mongosh",
    "mongo",
    "redis-cli",
    "valkey-cli",
    "cockroach",
    "clickhouse-client",
    "sqlcmd",
    "bq",
    "snowsql",
];

/// データベースの中身を消す文が入っているか。
pub(super) fn deletes_rows(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let starts = |pair: &[&str]| {
        let first = pair[0].trim_start_matches(|c: char| !c.is_alphanumeric());
        first == "drop"
            || first == "truncate"
            || (first == "delete" && pair.get(1) == Some(&"from"))
    };
    (0..words.len()).any(|at| starts(&words[at..words.len().min(at + 2)]))
        || [
            "flushall",
            "flushdb",
            ".drop(",
            "dropdatabase",
            "deletemany",
            ".remove(",
        ]
        .iter()
        .any(|word| lower.contains(word))
}

/// fastlane のレーンが、テストやビルドだけの物か。
pub(super) fn harmless_lane(plain: &[String]) -> bool {
    const HARMLESS: [&str; 11] = [
        "test",
        "tests",
        "lint",
        "build",
        "scan",
        "gym",
        "check",
        "snapshot",
        "screenshots",
        "lanes",
        "list",
    ];
    const SENDS: [&str; 5] = ["deploy", "release", "upload", "submit", "publish"];
    let has = |list: &[&str]| {
        plain.iter().any(|arg| {
            crate::irreversible::words(arg)
                .iter()
                .any(|word| list.contains(&word.as_str()))
        })
    };
    has(&HARMLESS) && !has(&SENDS)
}

/// `heroku` のように、push するとそのまま反映されるリモートの名前。
pub(super) const LIVE_REMOTES: [&str; 6] =
    ["heroku", "dokku", "production", "prod", "live", "deploy"];

/// 後ろのコマンドを動かすコマンド。
pub(super) struct Wrapper {
    pub name: &'static str,
    /// 値を取らないオプション（`#` は数）。
    pub flags: &'static str,
    pub valued: &'static str,
    /// コマンドの前にある引数の数（時間など）。
    pub skip: usize,
}

const fn wrapper(
    name: &'static str,
    flags: &'static str,
    valued: &'static str,
    skip: usize,
) -> Wrapper {
    Wrapper {
        name,
        flags,
        valued,
        skip,
    }
}

pub(super) const WRAPPERS: [Wrapper; 12] = [
    wrapper("time", "p", "", 0),
    wrapper("nohup", "", "", 0),
    wrapper("nice", "#", "n", 0),
    wrapper("command", "p", "", 0),
    wrapper("builtin", "", "", 0),
    wrapper("exec", "c", "a", 0),
    wrapper("caffeinate", "dimsu", "t", 0),
    wrapper("stdbuf", "", "ioe", 0),
    wrapper("timeout", "v", "ks", 1),
    wrapper("gtimeout", "v", "ks", 1),
    wrapper("noglob", "", "", 0),
    wrapper("xcrun", "", "", 0),
];

/// 知らないコマンドの引数の中で、別のコマンドの始まりとみなす名前。
pub(super) const COMMAND_STARTS: [&str; 24] = [
    "git",
    "rm",
    "npm",
    "pnpm",
    "yarn",
    "cargo",
    "gh",
    "docker",
    "kubectl",
    "terraform",
    "vercel",
    "wrangler",
    "firebase",
    "mv",
    "find",
    "sh",
    "bash",
    "zsh",
    "sudo",
    "curl",
    "make",
    "security",
    "op",
    "scp",
];

/// 最初の引数で働きが分かれるコマンド。
const GROUPED: [&str; 26] = [
    "git", "gh", "npm", "pnpm", "yarn", "bun", "cargo", "docker", "podman", "kubectl", "brew",
    "pip", "pip3", "go", "uv", "poetry", "bundle", "rustup", "aws", "gcloud", "az", "npx", "bunx",
    "uvx", "ssh", "xcrun",
];

/// 「このセッションで許可」の単位になるコマンドの種類。
pub(super) fn kind_of(name: &str, args: &[String]) -> String {
    let sub = args
        .iter()
        .find(|arg| !arg.starts_with('-') && !arg.contains(UNKNOWN))
        .filter(|_| GROUPED.contains(&name));
    match sub {
        Some(sub) => format!("{name} {sub}"),
        None => name.to_owned(),
    }
}

/// コマンドの動き方やコマンドを探す場所を変える変数か。動かすコマンドに渡るなら `exported`。
pub(super) fn changes_programs(name: &str, value: Option<&str>, exported: bool) -> bool {
    const EXACT: [&str; 26] = [
        "PATH",
        "HOME",
        "SHELL",
        "ENV",
        "BASH_ENV",
        "ZDOTDIR",
        "CDPATH",
        "PROMPT_COMMAND",
        "PAGER",
        "TMPDIR",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONSTARTUP",
        "PERL5LIB",
        "PERL5OPT",
        "RUBYOPT",
        "RUBYLIB",
        "RUSTC",
        "RUSTDOC",
        "MAKEFLAGS",
        "MAKEFILES",
        "EDITOR",
        "VISUAL",
        "IFS",
    ];
    const PREFIXES: [&str; 8] = [
        "GIT_",
        "LD_",
        "DYLD_",
        "NPM_CONFIG_",
        "GH_",
        "CURL_",
        "SSH_",
        "LESS",
    ];
    // 渡したコマンドの設定や代わりに動かすプログラムを指す名前。
    const SUFFIXES: [&str; 14] = [
        "_PATH", "_CONFIG", "_WRAPPER", "_RUNNER", "_LINKER", "_OPTS", "_OPTIONS", "_HOME",
        "_PRELOAD", "_PAGER", "_EDITOR", "_SHELL", "_COMMAND", "_PROXY",
    ];
    let harmless = match name {
        "PAGER" | "GIT_PAGER" | "GH_PAGER" => matches!(value, Some("cat" | "")),
        "GIT_TERMINAL_PROMPT" | "GIT_OPTIONAL_LOCKS" => true,
        "GIT_EDITOR" => value == Some("true"),
        _ => false,
    };
    let upper = name.to_uppercase();
    !harmless
        && (EXACT.contains(&upper.as_str())
            || PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
            || (exported && SUFFIXES.iter().any(|suffix| upper.ends_with(suffix))))
}

/// タスクやスクリプトの名前が反映や公開を指すか（`make deploy`・`npm run release` など）。
pub(super) fn task_effect(name: &str) -> Option<Irreversible> {
    let words = crate::irreversible::words(name);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    // `build-release`・`check-deploy` のような、作るか調べるだけの物。
    if has(&[
        "check", "lint", "dry", "plan", "preview", "local", "verify", "status",
    ]) {
        None
    } else if has(&["publish"]) {
        Some(Publish)
    } else if has(&["deploy", "destroy", "rollout", "rollback", "ship"]) {
        Some(Deploy)
    } else if has(&[
        "build", "test", "tests", "assemble", "bundle", "start", "serve", "dev", "watch",
    ]) {
        None
    } else if has(&["release"]) {
        Some(Publish)
    } else if has(&["production", "prod"]) {
        Some(Deploy)
    } else {
        None
    }
}

/// `make`・`npm run` などのタスクの名前が、反映や公開を指すか。スクリプトのファイルの名前には使わない。
pub(super) fn runner_effect(name: &str) -> Option<Irreversible> {
    // 整形やパッチを当てる物と、手元の準備。
    const LOCAL: [&str; 12] = [
        "check", "lint", "dry", "plan", "preview", "local", "patch", "patches", "format", "fmt",
        "fix", "hooks",
    ];
    let words = crate::irreversible::words(name);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    task_effect(name).or_else(|| (has(&["apply", "push"]) && !has(&LOCAL)).then_some(Deploy))
}

/// タスクの後ろの引数が反映や公開を指すか（`npm run infra -- deploy`）。テストの名前を絞る引数などでは見ない。
pub(super) fn argument_effect(task: &str, args: &[String]) -> Option<Irreversible> {
    const LOCAL: [&str; 8] = [
        "test",
        "tests",
        "lint",
        "check",
        "e2e",
        "unit",
        "format",
        "typecheck",
    ];
    let words = crate::irreversible::words(task);
    if words.iter().any(|word| LOCAL.contains(&word.as_str())) {
        return None;
    }
    args.iter()
        .filter(|arg| ["deploy", "publish", "destroy"].contains(&arg.to_lowercase().as_str()))
        .find_map(|arg| task_effect(arg))
}

/// つなぐ先。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Site {
    /// この Mac の中。
    Local,
    /// 公開のサイト。
    Public,
    /// 社内や家庭のネットワーク・読めない URL・秘密らしい値を含む URL・長すぎる URL。
    Unclear,
}

/// 取得だけなら判定に回さない URL の長さの上限（長い URL は中身を外へ送るのに使えるため）。
const MAX_PUBLIC_URL: usize = 1_000;

pub(crate) fn site(text: &str) -> Site {
    let with_scheme = if text.contains("://") {
        text.to_owned()
    } else {
        format!("http://{text}")
    };
    let Ok(url) = reqwest::Url::parse(&with_scheme) else {
        return Site::Unclear;
    };
    if text.contains(UNKNOWN) || !matches!(url.scheme(), "http" | "https") {
        return Site::Unclear;
    }
    let Some(host) = url.host_str().map(str::to_lowercase) else {
        return Site::Unclear;
    };
    let host = host.trim_start_matches('[').trim_end_matches([']', '.']);
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        if address.is_loopback() {
            return Site::Local;
        }
        if is_private(address) {
            return Site::Unclear;
        }
    } else if host == "localhost" || host.ends_with(".localhost") {
        return Site::Local;
    } else if !host.contains('.')
        || [".local", ".internal", ".lan", ".home", ".arpa", ".corp"]
            .iter()
            .any(|end| host.ends_with(end))
    {
        return Site::Unclear;
    }
    let secret = !url.username().is_empty()
        || url.password().is_some()
        || url
            .query_pairs()
            .any(|(name, _)| crate::masking::secret_name(&name));
    if secret || text.chars().count() > MAX_PUBLIC_URL {
        Site::Unclear
    } else {
        Site::Public
    }
}

fn is_private(address: std::net::IpAddr) -> bool {
    match address {
        std::net::IpAddr::V4(v4) => {
            let [first, second, ..] = v4.octets();
            v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                // 通信会社の共有アドレス（VPN でも使う）。
                || (first == 100 && second & 0xc0 == 64)
        }
        // 公開の物と見分けずに判定に回す。
        std::net::IpAddr::V6(_) => true,
    }
}
