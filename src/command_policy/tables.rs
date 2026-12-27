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
    ("kubectl", &["set"], Deploy),
    ("kubectl", &["edit"], Deploy),
    ("kubectl", &["autoscale"], Deploy),
    ("kubectl", &["drain"], Deploy),
    ("aws", &["update-service"], Deploy),
    ("aws", &["create-deployment"], Deploy),
    ("aws", &["start-deployment"], Deploy),
    ("aws", &["update-function-code"], Deploy),
    ("aws", &["update-stack"], Deploy),
    ("aws", &["create-stack"], Deploy),
    ("aws", &["execute-change-set"], Deploy),
    ("aws", &["cloudformation", "deploy"], Deploy),
    ("gcloud", &["deploy"], Deploy),
    ("az", &["deploy"], Deploy),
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

/// コマンドの引数から、オプションとその値を除いた語。サブコマンドを見る所はどれもこれを使います。
///
/// 値を取ると分かっているオプション（[`valued_options`]）の値は除きます。知らないオプションの次の語は、値かもしれない語と
/// して残し、[`Words::has`] では飛ばしても当てても数えます。
pub(super) struct Words(Vec<(String, bool)>);

/// 見る語の数の上限。
const MAX_SUBCOMMANDS: usize = 40;

impl Words {
    pub fn of(name: &str, args: &[String]) -> Self {
        let valued = valued_options(name);
        let mut words = Vec::new();
        let mut maybe = false;
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if words.len() >= MAX_SUBCOMMANDS {
                break;
            }
            if arg == "--export-secret-keys" || !arg.starts_with('-') || arg == "-" {
                words.push((arg.clone(), std::mem::take(&mut maybe)));
            } else if valued.contains(&arg.as_str()) {
                let _ = rest.next();
                maybe = false;
            } else {
                maybe = arg != "--" && !arg.contains('=');
            }
        }
        Self(words)
    }

    /// `sub` の語が、間に値かもしれない語だけを挟んで順に現れるか。
    pub fn has(&self, sub: &[&str]) -> bool {
        (0..self.0.len()).any(|start| {
            let mut at = start;
            sub.iter().enumerate().all(|(nth, wanted)| {
                while nth > 0
                    && self
                        .0
                        .get(at)
                        .is_some_and(|(word, maybe)| *maybe && !word.eq_ignore_ascii_case(wanted))
                {
                    at += 1;
                }
                let found = self
                    .0
                    .get(at)
                    .is_some_and(|(word, _)| word.eq_ignore_ascii_case(wanted));
                at += 1;
                found
            })
        })
    }

    /// 値かもしれない語を除いた語。
    pub fn sure(&self) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(_, maybe)| !maybe)
            .map(|(word, _)| word.as_str())
            .collect()
    }

    pub fn all(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(word, _)| word.as_str())
    }

    /// 確かな語が `depth` 個になるまでの語。後ろは資源の名前。
    fn leading(&self, depth: usize) -> impl Iterator<Item = &str> {
        let mut sure = 0;
        self.0
            .iter()
            .take_while(move |(_, maybe)| {
                let within = sure < depth;
                sure += usize::from(!maybe);
                within
            })
            .map(|(word, _)| word.as_str())
    }
}

/// サブコマンドの前に来ることのある、値を取るオプション。
fn valued_options(name: &str) -> &'static [&'static str] {
    match name {
        "aws" => &[
            "--profile",
            "--region",
            "--output",
            "--endpoint-url",
            "--ca-bundle",
            "--color",
            "--query",
            "--cli-read-timeout",
            "--cli-connect-timeout",
            "--cli-binary-format",
        ],
        "gcloud" | "gsutil" | "bq" => &[
            "--project",
            "--account",
            "--configuration",
            "--format",
            "--verbosity",
            "--impersonate-service-account",
            "--region",
            "--zone",
            "--billing-project",
        ],
        "az" => &[
            "--subscription",
            "--output",
            "-o",
            "--query",
            "--resource-group",
            "-g",
            "--name",
            "-n",
        ],
        "kubectl" => &[
            "-n",
            "--namespace",
            "--context",
            "--cluster",
            "--user",
            "--kubeconfig",
            "-s",
            "--server",
            "--token",
            "--as",
            "--as-group",
            "--request-timeout",
            "--cache-dir",
            "-f",
            "--filename",
            "-l",
            "--selector",
            "-o",
            "--output",
            "-c",
            "--container",
        ],
        "helm" => &[
            "-n",
            "--namespace",
            "--kube-context",
            "--kubeconfig",
            "-f",
            "--values",
            "--set",
            "--version",
        ],
        "docker" | "podman" | "nerdctl" => &[
            "-H",
            "--host",
            "--context",
            "--config",
            "--log-level",
            "-f",
            "--file",
            "-p",
            "--project-name",
            "--profile",
            "--env-file",
            "--project-directory",
        ],
        "gh" => &["-R", "--repo", "--hostname"],
        "git" => &[
            "-C",
            "-c",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--super-prefix",
        ],
        "npm" => &["--prefix", "-w", "--workspace", "--registry"],
        "pnpm" => &["-C", "--dir", "-F", "--filter"],
        "yarn" => &["--cwd"],
        "cargo" => &["--manifest-path", "--config", "-Z", "--color", "-C"],
        "vercel" => &["--token", "-t", "--scope", "-S", "--cwd"],
        "netlify" => &["--auth", "--site", "-s"],
        "firebase" => &["-P", "--project", "--token"],
        "heroku" | "fly" | "flyctl" => &["-a", "--app", "-c", "--config", "-r", "--remote"],
        "wrangler" => &["-c", "--config", "-e", "--env", "--cwd"],
        "doctl" => &["-t", "--access-token", "-c", "--config", "--context", "-o"],
        "stripe" => &["--api-key", "-p", "--project-name", "--config"],
        _ => &[],
    }
}

/// 接続先が、コマンドの文から手元の物だと分かるか（kind・minikube・LocalStack・手元のレジストリなど）。
pub(super) fn targets_local(name: &str, args: &[String]) -> bool {
    let value_of = |options: &[&str]| {
        args.iter().enumerate().find_map(|(at, arg)| {
            if options.contains(&arg.as_str()) {
                return args.get(at + 1).map(String::as_str);
            }
            let (option, value) = arg.split_once('=')?;
            options.contains(&option).then_some(value)
        })
    };
    let local_url = |text: &str| site(text) == Site::Local;
    match name {
        "kubectl" | "helm" => {
            value_of(&["--context", "--kube-context"]).is_some_and(is_local_cluster)
                || value_of(&["-s", "--server"]).is_some_and(local_url)
        }
        "aws" => value_of(&["--endpoint-url"]).is_some_and(local_url),
        "docker" | "podman" | "nerdctl" => {
            let words = Words::of(name, args);
            let images: Vec<&str> = words
                .sure()
                .into_iter()
                .filter(|word| word.contains('/'))
                .collect();
            !images.is_empty() && images.iter().all(|image| local_url(image))
        }
        _ => false,
    }
}

/// 手元で動く Kubernetes の、決まった名前の context か。
fn is_local_cluster(context: &str) -> bool {
    const NAMES: [&str; 8] = [
        "minikube",
        "docker-desktop",
        "docker-for-desktop",
        "rancher-desktop",
        "orbstack",
        "colima",
        "microk8s",
        "kind",
    ];
    NAMES.contains(&context) || context.starts_with("kind-") || context.starts_with("k3d-")
}

/// 取り消せない操作の表に当たりうるコマンドか（コンテナの中で動くコマンドを探すとき）。
pub(super) fn may_be_irreversible(name: &str) -> bool {
    COMMAND_STARTS.contains(&name)
        || DATABASES.contains(&name)
        || CLOUDS.contains(&name)
        || IRREVERSIBLE.iter().any(|(program, _, _)| *program == name)
}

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
        .chain(CLOUDS.iter().flat_map(|name| {
            ["delete", "destroy", "terminate"].map(|word| format!("{name} *{word}*"))
        }))
        .chain(DATABASES.iter().map(|name| format!("{name} *")))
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
pub(super) fn deletes_cloud(name: &str, words: &Words) -> bool {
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
    if !CLOUDS.contains(&name) {
        return false;
    }
    // aws の操作は `delete-…` の形で、ほかは `apps:destroy` か 1 つの語。
    let (depth, cut) = if name == "aws" { (2, '-') } else { (5, ':') };
    words.leading(depth).any(|word| {
        word.split(cut).any(|part| {
            DELETES
                .iter()
                .any(|delete| part.eq_ignore_ascii_case(delete))
        })
    })
}

/// `aws s3 cp` などが、この Mac のファイルを S3 へ写すか。
pub(super) fn sends_to_s3(words: &Words) -> bool {
    let copies = ["cp", "mv", "sync"]
        .iter()
        .any(|action| words.has(&["s3", action]));
    let paths = |all: Vec<&str>| -> Vec<String> {
        all.into_iter()
            .skip_while(|word| !["cp", "mv", "sync"].contains(word))
            .skip(1)
            .map(str::to_owned)
            .collect()
    };
    // 知らないオプションの後ろの語は、確かなパスが足りないときだけパスとみなす。
    let sure = paths(words.sure());
    let paths = if sure.len() >= 2 {
        sure
    } else {
        paths(words.all().collect())
    };
    let remote = |path: &String| path.starts_with("s3://");
    copies && paths.first().is_some_and(|path| !remote(path)) && paths.iter().any(remote)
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
pub(super) fn harmless_lane(words: &Words) -> bool {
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
        words.all().any(|arg| {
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
    if !GROUPED.contains(&name) {
        return name.to_owned();
    }
    // クラウドはサービスの名前と操作の 2 つで決まる。
    let depth = if CLOUDS.contains(&name) { 2 } else { 1 };
    let words = Words::of(name, args);
    std::iter::once(name)
        .chain(
            words
                .sure()
                .into_iter()
                .filter(|word| !word.contains(UNKNOWN))
                .take(depth),
        )
        .collect::<Vec<_>>()
        .join(" ")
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
    task_basis(name).map(|(kind, _)| kind)
}

/// [`task_effect`] の根拠が `release` の語だけか。リリースビルドの意味もあるので、スクリプトでは名前だけで決めない。
pub(super) fn only_release(name: &str) -> bool {
    matches!(task_basis(name), Some((_, true)))
}

/// [`task_effect`] の答えと、根拠が `release` の語だけかどうか。
fn task_basis(name: &str) -> Option<(Irreversible, bool)> {
    let words = crate::irreversible::words(name);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    // `build-release`・`check-deploy` のような、作るか調べるだけの物。
    if has(&[
        "check", "lint", "dry", "plan", "preview", "local", "verify", "status",
    ]) {
        None
    } else if has(&["publish"]) {
        Some((Publish, false))
    } else if has(&["deploy", "destroy", "rollout", "rollback", "ship"]) {
        Some((Deploy, false))
    } else if has(&[
        "build", "test", "tests", "assemble", "bundle", "start", "serve", "dev", "watch",
    ]) {
        None
    } else {
        let production = has(&["production", "prod"]);
        if has(&["release"]) {
            Some((Publish, !production))
        } else {
            production.then_some((Deploy, false))
        }
    }
}

/// 名前が 2 つ以上の語でできているか（`publish_with_images`・`build-and-deploy`）。[`task_effect`] が当てた語が名前の
/// 一部だけかを見分ける。`deploy.sh` は拡張子を除いて数え、空白や記号のある引数は名前とみなさない。
pub(super) fn effect_in_part(name: &str) -> bool {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    name.chars()
        .all(|c| c.is_alphanumeric() || ['_', '-', '.', ':'].contains(&c))
        && crate::irreversible::words(stem).len() > 1
}

/// タスクの働き。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// 取り消せない。
    Human(Irreversible),
    /// 名前だけでは決まらない。
    Judge,
}

/// コマンドの名前と引数が、取り消せない操作の表に当たるか。名前は小文字で渡す。
pub(super) fn irreversible_kind(name: &str, args: &[String]) -> Option<Irreversible> {
    let words = Words::of(name, args);
    // `kubectl rollout status` は様子を見るだけ。
    let looks = name == "kubectl"
        && (words.has(&["rollout", "status"]) || words.has(&["rollout", "history"]));
    IRREVERSIBLE
        .iter()
        .find(|(program, sub, _)| *program == name && (sub.is_empty() || words.has(sub)))
        .map(|(_, _, kind)| *kind)
        .or_else(|| deletes_cloud(name, &words).then_some(Irreversible::DeleteData))
        .or_else(|| {
            // `docker buildx build --push`。
            (["docker", "podman", "nerdctl", "buildah"].contains(&name)
                && args
                    .iter()
                    .any(|arg| arg == "--push" || arg == "--push=true"))
            .then_some(Irreversible::Publish)
        })
        .or_else(|| (name == "fastlane" && !harmless_lane(&words)).then_some(Irreversible::Deploy))
        .or_else(|| (name == "aws" && sends_to_s3(&words)).then_some(Irreversible::SendFile))
        .or_else(|| {
            // 引数なしの `vercel` は反映する。
            (name == "vercel"
                && (words.sure().is_empty() || args.iter().any(|arg| arg == "--prod")))
            .then_some(Irreversible::Deploy)
        })
        .filter(|_| !looks)
}

/// スクリプトのファイル名と引数の中で、公開や反映の根拠が `release` の語だけか。空白や記号のある引数は文かもしれず、
/// 公開の道具（`goreleaser release` など）は名前で決まるので、どちらもあれば違うとする。
pub(super) fn release_is_only_basis(name: &str, args: &[String]) -> bool {
    // 公開の道具は語ごとに残りの引数を読むので、多すぎるときは調べずに違うとする（人に聞く）。
    const MAX_ARGS: usize = 64;
    if args.len() > MAX_ARGS {
        return false;
    }
    let plain = |word: &str| {
        word.chars()
            .all(|c| c.is_alphanumeric() || "_-.:=/,@+~".contains(c))
    };
    let words: Vec<&str> = std::iter::once(name)
        .chain(args.iter().map(String::as_str))
        .collect();
    let tool = words.iter().enumerate().any(|(at, word)| {
        // 直接の実行と同じく、大文字と小文字を区別しない。
        let lower = word.to_lowercase();
        let base = lower.rsplit('/').next().unwrap_or_default();
        let program = [".js", ".mjs", ".cjs"]
            .iter()
            .find_map(|extension| base.strip_suffix(extension))
            .unwrap_or(base);
        program == "cargo-release" || irreversible_kind(program, &args[at..]).is_some()
    });
    !tool
        && words
            .iter()
            .all(|word| plain(word) && (task_effect(word).is_none() || only_release(word)))
}

/// `make`・`npm run` などのタスクの名前が、反映や公開を指すか。スクリプトのファイルの名前には使わない。
pub(super) fn runner_effect(name: &str) -> Option<Effect> {
    // 整形やパッチを当てる物と、手元の準備。
    const LOCAL: [&str; 12] = [
        "check", "lint", "dry", "plan", "preview", "local", "patch", "patches", "format", "fmt",
        "fix", "hooks",
    ];
    // 開発用のデータベースに当てることが多い物。
    const SCHEMA: [&str; 9] = [
        "db",
        "database",
        "schema",
        "migration",
        "migrations",
        "migrate",
        "prisma",
        "drizzle",
        "sql",
    ];
    if let Some(kind) = task_effect(name) {
        return Some(Effect::Human(kind));
    }
    let words = crate::irreversible::words(name);
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    let changes = has(&["apply", "push"]);
    if has(&LOCAL) {
        None
    } else if (changes && has(&SCHEMA)) || has(&["upload", "submit", "promote"]) {
        Some(Effect::Judge)
    } else {
        changes.then_some(Effect::Human(Deploy))
    }
}

/// タスクの後ろの引数が反映や公開を指すか（`npm run infra -- deploy`）。テストの名前を絞る引数などでは見ない。
pub(super) fn argument_effect(task: &str, args: &[String]) -> Option<Effect> {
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
    let is = |list: &[&str]| {
        args.iter()
            .find(|arg| list.contains(&arg.to_lowercase().as_str()))
    };
    if let Some(arg) = is(&["deploy", "publish", "destroy"]) {
        return task_effect(arg).map(Effect::Human);
    }
    is(&["apply", "push", "upload", "submit", "promote"]).map(|_| Effect::Judge)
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
