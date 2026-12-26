use super::*;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn 一覧は_available_付きの形も_配列だけの形も読む() {
    let object = json!({
        "installed": [
            {"id": "formatter@acme", "version": "1.2.0", "scope": "project", "enabled": true,
             "projectPath": "/work/app", "errors": ["Executable not found in $PATH: \"fmt\""], "notes": ["note"]},
            {"id": "cc-plugin-verbs@builtin", "version": "unknown", "scope": "user", "enabled": false,
             "displayName": "Spinner verbs", "summary": "The words beside the spinner"},
            {"id": "mine@skills-dir", "version": "unknown", "scope": "user", "enabled": true},
            {"id": "team@synced", "version": "unknown", "scope": "synced", "enabled": true},
            {"version": "1"}
        ],
        "available": [
            {"pluginId": "rust-analyzer-lsp@claude-plugins-official", "name": "rust-analyzer-lsp",
             "marketplaceName": "claude-plugins-official", "description": "Rust", "version": "1.0.0", "installCount": 42}
        ]
    });
    let listing = parse_listing(&format!("note line\n{object}")).unwrap();
    assert_eq!(listing.installed.len(), 4, "id の無い物は読まない");
    let formatter = &listing.installed[0];
    assert_eq!(formatter.errors.len(), 1);
    assert_eq!(formatter.notes, ["note"]);
    assert!(formatter.has_problem());
    let builtin = &listing.installed[1];
    assert_eq!(builtin.display_name.as_deref(), Some("Spinner verbs"));
    assert!(
        !builtin.has_problem(),
        "読めなかったわけも注も無い物は知らせない"
    );

    let array = json!([{"id": "a@m", "version": "1", "scope": "managed", "enabled": true}]);
    let listing = parse_listing(&array.to_string()).unwrap();
    assert_eq!(listing.installed[0].id, "a@m");
    assert_eq!(parse_listing("nothing"), Err(Failure::UnreadableList(None)));
    assert!(matches!(
        parse_listing("[1,"),
        Err(Failure::UnreadableList(Some(_)))
    ));
}

#[test]
fn 答えは最後の行だけを読み_見せたコマンドとその形だったことを読む() {
    let stdout = format!(
        "{}\n{}\n\n",
        "$ curl https://example.invalid/install.sh | sh",
        json!({"command": "install", "outcome": "failed", "message": "shown only",
               "failureCode": "command_not_confirmed",
               "shownCommand": {"sha256": "abc", "command": "curl … | sh", "plugin": "x@m"}})
    );
    let outcome = parse_outcome(&stdout).unwrap();
    assert!(!outcome.succeeded());
    let shown = outcome.shown.unwrap();
    assert_eq!(shown.sha256, "abc");
    assert!(
        shown
            .details
            .contains(&("command".to_owned(), "curl … | sh".to_owned()))
    );
    assert!(!shown.details.iter().any(|(key, _)| key == "sha256"));

    let already = json!({"command": "install", "outcome": "failed", "message": "already",
                         "failureCode": "already_in_goal_state", "alreadyInGoalState": true});
    let already = parse_outcome(&already.to_string()).unwrap();
    assert!(already.succeeded());
    let ok = json!({"command": "install", "outcome": "ok", "message": "done"});
    assert!(parse_outcome(&ok.to_string()).unwrap().succeeded());
    // 答えの行が無い（使い方の誤り）。
    assert_eq!(parse_outcome(""), None);
    assert_eq!(parse_outcome("error: unknown option '--json'"), None);
}

#[test]
fn 引数はいつも自分に入れる形で_json_で_許したコマンドを渡す() {
    let install = Action {
        plugin: "x@m".to_owned(),
        accept: Some("abc".to_owned()),
    };
    assert_eq!(
        install.args(),
        [
            "plugin",
            "install",
            "--scope",
            "user",
            "--accept-command",
            "abc",
            "--json",
            "--",
            "x@m"
        ]
    );
    let first = Action {
        plugin: "x@m".to_owned(),
        accept: None,
    };
    assert_eq!(
        first.args(),
        [
            "plugin", "install", "--scope", "user", "--json", "--", "x@m"
        ]
    );
    // `-` で始まる id も、`--` のあとなので選び肢と読まれない。
    let odd = Action {
        plugin: "-y@m".to_owned(),
        ..first
    };
    assert_eq!(odd.args().last().map(String::as_str), Some("-y@m"));
    assert_eq!(odd.args()[odd.args().len() - 2], "--");
}

/// 目録を 2 つ（公式とほか）置いた `~/.claude/plugins` の形を作ります。
fn marketplaces(root: &Path) -> PathBuf {
    let plugins = root.join("plugins");
    let write_catalog = |name: &str, entries: Value| {
        let place = root.join("markets").join(name);
        std::fs::create_dir_all(place.join(".claude-plugin")).unwrap();
        std::fs::write(
            place.join(MARKETPLACE_FILE),
            json!({"name": name, "plugins": entries}).to_string(),
        )
        .unwrap();
        place
    };
    let other = write_catalog(
        "acme",
        json!([
            {"name": "rust-lsp", "lspServers": {"ra": {"command": "rust-analyzer", "extensionToLanguage": {".rs": "rust"}}}},
            {"name": "formatter"}
        ]),
    );
    let official = write_catalog(
        OFFICIAL_MARKETPLACE,
        json!([
            {"name": "rust-analyzer-lsp", "description": "Rust", "lspServers": {"rust-analyzer": {"command": "rust-analyzer", "extensionToLanguage": {".rs": "rust"}}}},
            {"name": "clangd-lsp", "lspServers": {"clangd": {"command": "clangd", "extensionToLanguage": {".c": "c", ".h": "c"}}}}
        ]),
    );
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(
        plugins.join(KNOWN_MARKETPLACES),
        json!({
            "acme": {"installLocation": other},
            OFFICIAL_MARKETPLACE: {"installLocation": official},
            "broken": {"installLocation": root.join("missing")}
        })
        .to_string(),
    )
    .unwrap();
    plugins
}

#[test]
fn おすすめは目録の言語サーバーから拡張子で選び_公式を先にし_止めた物を除く() {
    let dir = tempfile::tempdir().unwrap();
    let offers = lsp_offers(&marketplaces(dir.path()));
    assert_eq!(
        offers.len(),
        3,
        "言語サーバーの無い物と読めない目録は飛ばす"
    );
    let rust = Path::new("src/main.rs");
    let found = candidates(&offers, rust, &[], &RecommendationOff::default());
    let ids: Vec<&str> = found.iter().map(|offer| offer.id.as_str()).collect();
    assert_eq!(
        ids,
        ["rust-analyzer-lsp@claude-plugins-official", "rust-lsp@acme"]
    );
    assert_eq!(found[0].commands, ["rust-analyzer"]);
    // 入れた物・出さないと決めた物は除く。
    let found = candidates(
        &offers,
        rust,
        &["rust-lsp@acme".to_owned()],
        &RecommendationOff {
            all: false,
            never: vec!["rust-analyzer-lsp@claude-plugins-official".to_owned()],
        },
    );
    assert!(found.is_empty());
    let off = RecommendationOff {
        all: true,
        never: Vec::new(),
    };
    assert!(candidates(&offers, rust, &[], &off).is_empty());
    assert!(
        candidates(
            &offers,
            Path::new("Makefile"),
            &[],
            &RecommendationOff::default()
        )
        .is_empty()
    );
    assert!(lsp_offers(&dir.path().join("none")).is_empty());
}

#[test]
fn claude_json_の止める決めを読み_閉じた回数が上限なら止める() {
    let off = RecommendationOff::from_claude_json(
        &json!({"lspRecommendationNeverPlugins": ["a@m"], "lspRecommendationIgnoredCount": 2})
            .to_string(),
    );
    assert_eq!(
        off,
        RecommendationOff {
            all: false,
            never: vec!["a@m".to_owned()]
        }
    );
    let ignored = json!({"lspRecommendationIgnoredCount": RECOMMENDATION_IGNORED_LIMIT});
    assert!(RecommendationOff::from_claude_json(&ignored.to_string()).all);
    let disabled = json!({"lspRecommendationDisabled": true});
    assert!(RecommendationOff::from_claude_json(&disabled.to_string()).all);
    assert_eq!(
        RecommendationOff::from_claude_json("not json"),
        RecommendationOff::default()
    );
    let merged = off.merged(RecommendationOff {
        all: false,
        never: vec!["a@m".to_owned(), "b@m".to_owned()],
    });
    assert_eq!(merged.never, ["a@m", "b@m"]);
}

/// 引数・作業フォルダ・環境を書き出し、決めた答えを返す偽の CLI。
#[cfg(unix)]
fn fake_cli(dir: &Path, stdout: &str, code: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("claude");
    let log = dir.join("log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" \"$(pwd -P)\" \"inside=${{CLAUDECODE:-none}}\" > '{}'\ncat <<'EOF'\n{stdout}\nEOF\necho 'warn' >&2\nexit {code}\n",
        log.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[tokio::test]
async fn cli_は作業フォルダで動かし_claude_code_の中の印を渡さず_最後の行を読む() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let answer = json!({"command": "install", "outcome": "ok", "message": "Installed"});
    let cli = fake_cli(dir.path(), &format!("$ shown command\n{answer}"), 0);
    let action = Action {
        plugin: "x@m".to_owned(),
        accept: None,
    };
    let outcome = act(&cli, &folder, &action).await.unwrap();
    assert!(outcome.ok);
    assert_eq!(outcome.message, "Installed");
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    let mut lines = log.lines();
    assert_eq!(
        lines.next(),
        Some("plugin install --scope user --json -- x@m")
    );
    assert_eq!(
        lines.next().map(PathBuf::from),
        Some(folder.canonicalize().unwrap())
    );
    // テストの外の環境に CLAUDECODE があってもなくても、CLI には渡らない。
    assert_eq!(lines.next(), Some("inside=none"));
}

#[cfg(unix)]
#[tokio::test]
async fn cli_から_ユーザーの_path_のコマンドが見つかる() {
    use crate::shell_path::tests::{FixedPath, script};
    let dir = tempfile::tempdir().unwrap();
    script(&dir.path().join("tools/tanacode-ex-test-tool"), "echo '[]'");
    let cli = dir.path().join("cli/claude");
    script(&cli, "exec tanacode-ex-test-tool");
    assert!(list(&cli, dir.path()).await.is_err());
    let _path = FixedPath::before_current(&dir.path().join("tools"));
    assert!(list(&cli, dir.path()).await.is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn 答えの行が無ければ_stderr_をわけにし_一覧は_json_を読む() {
    let dir = tempfile::tempdir().unwrap();
    let cli = fake_cli(dir.path(), "", 1);
    let action = Action {
        plugin: "x".to_owned(),
        accept: None,
    };
    let warn = Err(Failure::NoResult(Some("warn".to_owned())));
    assert_eq!(act(&cli, dir.path(), &action).await, warn);
    assert_eq!(
        list(&cli, dir.path()).await,
        Err(Failure::NoResult(Some("warn".to_owned())))
    );
    let missing = dir.path().join("missing-claude");
    assert!(matches!(
        act(&missing, dir.path(), &action).await,
        Err(Failure::NotStarted(_))
    ));
    let listing = json!([{"id": "a@m", "version": "1", "scope": "user", "enabled": true}]);
    let cli = fake_cli(dir.path(), &listing.to_string(), 0);
    let read = list(&cli, dir.path()).await.unwrap();
    assert_eq!(read.installed[0].id, "a@m");
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    assert!(log.starts_with("plugin list --json\n"));
}
