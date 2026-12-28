use super::*;
use crate::core::{
    CLAUDE_JSON, FolderCheck, MAX_CONCURRENT_LISTS, ProblemKey, find_offer, outcome_text,
    plugin_sections,
};
use crate::plugin_cli::{self, Action, Failure, LspOffer, RecommendationOff};
use serde_json::json;

/// 作業フォルダを持つエージェントが 1 つあるアプリ（接続は、つながらない OpenAI 互換 API。使わない）。
fn app_in(folder: &Path) -> TanacodeApp {
    let settings = Settings {
        provider: Some("compatible".to_owned()),
        connections: vec![ConnectionProfile {
            id: "compatible".to_owned(),
            name: "Example".to_owned(),
            kind: ProviderKind::Compatible,
            base_url: "https://example.com/v1".to_owned(),
            claude_dir: String::new(),
            color: crate::settings::ProfileColor::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        }],
        model: Some("example-model".to_owned()),
        workspace: Some(folder.to_path_buf()),
        ..Settings::default()
    };
    TanacodeApp::with_settings(&egui::Context::default(), settings, true)
}

/// 引数を書き出し、決めた答えを返す偽の `claude`。
#[cfg(unix)]
fn fake_cli(dir: &Path, stdout: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("claude");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat <<'EOF'\n{stdout}\nEOF\n",
        dir.join("log").display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// 仕事が全部終わるまで（最大 10 秒）受け続けます。
fn settle(app: &mut TanacodeApp) {
    let started = std::time::Instant::now();
    loop {
        app.on_core(Core::poll_plugin_jobs);
        let waiting = app.core.plugins.busy()
            || app
                .core
                .agents
                .iter()
                .any(|agent| agent.lsp_recommendation.job.is_some());
        if !waiting || started.elapsed() > Duration::from_secs(10) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn install(plugin: &str) -> Action {
    Action {
        plugin: plugin.to_owned(),
        accept: None,
    }
}

fn notices(app: &TanacodeApp) -> Vec<(String, NoticeKind)> {
    app.agent()
        .items
        .iter()
        .filter_map(|item| match item {
            ChatItem::Notice { text, kind } => Some((text.clone(), *kind)),
            _ => None,
        })
        .collect()
}

/// 偽の CLI が書き出した引数の行と、それを動かした作業フォルダ。
#[cfg(unix)]
fn fake_cli_logging_folder(dir: &Path, stdout: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("claude");
    let script = format!(
        "#!/bin/sh\nprintf '%s | %s\\n' \"$*\" \"$(pwd -P)\" >> '{}'\ncat <<'EOF'\n{stdout}\nEOF\n",
        dir.join("log").display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// 2 つ目のエージェント（別の作業フォルダ）を足し、その番号を返します。
fn add_agent(app: &mut TanacodeApp, folder: &Path) -> usize {
    let id = app.core.agents.len() as u64 + 100;
    let agent = Agent::new(id, "other".to_owned(), Some(folder.to_path_buf()));
    app.core.agents.push(agent);
    app.core.agents.len() - 1
}

#[cfg(unix)]
#[test]
fn 入れられたら_tanacode_ex_の文を出し_プラグインと一覧を読み直す() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let mut app = app_in(&folder);
    let ok = json!({"command": "install", "outcome": "ok", "message": "Installed x@m"});
    app.core.plugins.fixed_cli = Some(fake_cli(dir.path(), &ok.to_string()));
    let index = app.current();
    let target = app.core.plugin_target(index).unwrap();
    app.on_core(|core| core.start_plugin_action(target.clone(), install("x@m")));
    assert!(app.core.plugins.busy());
    settle(&mut app);
    let done = app
        .core
        .l
        .t("plugin_done_install")
        .replace("{plugin}", "x@m");
    assert!(app.toasts.texts().contains(&done.as_str()));
    assert!(
        notices(&app)
            .iter()
            .any(|(text, kind)| *kind == NoticeKind::Info
                && text.contains("プラグインを再読み込みしました"))
    );
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines,
        [
            "plugin install --scope user --json -- x@m",
            "plugin list --json"
        ]
    );
}

#[cfg(unix)]
#[test]
fn 見せただけのコマンドは頼んだエージェントに付け_許したら頼んだフォルダで頼み直す() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let mut app = app_in(&first);
    let shown = json!({"command": "install", "outcome": "failed", "message": "Command shown only",
                       "shownCommand": {"sha256": "abc123", "command": "./setup.sh"}});
    app.core.plugins.fixed_cli = Some(fake_cli_logging_folder(dir.path(), &shown.to_string()));
    let a = app.current();
    let target = app.core.plugin_target(a).unwrap();
    app.on_core(|core| core.start_plugin_action(target.clone(), install("x@m")));
    // 動いている間に、別の作業フォルダのエージェントに替える。
    let b = add_agent(&mut app, &second);
    app.select_agent(b);
    settle(&mut app);
    // 確認は頼んだエージェント（A）に付き、B には付かない。
    assert!(app.core.agents[b].plugin_commands.is_empty());
    let pending = app.core.agents[a].plugin_commands[0].clone();
    assert_eq!(pending.target, target);
    assert_eq!(pending.shown.sha256, "abc123");
    // 確認を待つ間は「できませんでした」を会話に出さない。
    assert!(!app.core.agents[a].items.iter().any(|item| matches!(
        item,
        ChatItem::Notice {
            kind: NoticeKind::Error,
            ..
        }
    )));
    // B の欄にいても、A の確認に答えると A のフォルダで動く。
    app.on_core(|core| core.answer_plugin_command(a, 0, true));
    settle(&mut app);
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    let last = log.lines().last().unwrap();
    assert_eq!(
        last,
        format!(
            "plugin install --scope user --accept-command abc123 --json -- x@m | {}",
            first.canonicalize().unwrap().display()
        )
    );
}

#[cfg(unix)]
#[test]
fn 頼んだエージェントをアーカイブしたら_確認は捨てて知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let shown = json!({"command": "install", "outcome": "failed", "message": "shown",
                       "shownCommand": {"sha256": "abc123"}});
    app.core.plugins.fixed_cli = Some(fake_cli(dir.path(), &shown.to_string()));
    let a = app.current();
    let target = app.core.plugin_target(a).unwrap();
    // 確認が付いたあとにアーカイブする。
    app.on_core(|core| core.start_plugin_action(target.clone(), install("x@m")));
    settle(&mut app);
    assert_eq!(app.core.agents[a].plugin_commands.len(), 1);
    app.on_core(|core| core.drop_plugin_commands(a));
    assert!(app.core.agents[a].plugin_commands.is_empty());
    let dropped = app
        .core
        .l
        .t("plugin_command_dropped")
        .replace("{plugin}", "x@m");
    assert!(app.toasts.texts().contains(&dropped.as_str()));
    // 動いている間にアーカイブしたら、答えが届いたときに捨てて知らせる。
    app.on_core(|core| core.start_plugin_action(target, install("y@m")));
    app.core.agents[a].archived = true;
    settle(&mut app);
    assert!(app.core.agents[a].plugin_commands.is_empty());
    let dropped = app
        .core
        .l
        .t("plugin_command_dropped")
        .replace("{plugin}", "y@m");
    assert!(app.toasts.texts().contains(&dropped.as_str()));
}

#[cfg(unix)]
#[test]
fn 動いている間にアーカイブして_答えが届く前に戻しても_確認は付けない() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let shown = json!({"command": "install", "outcome": "failed", "message": "shown",
                       "shownCommand": {"sha256": "abc123"}});
    app.core.plugins.fixed_cli = Some(fake_cli(dir.path(), &shown.to_string()));
    let a = app.current();
    let target = app.core.plugin_target(a).unwrap();
    app.on_core(|core| core.start_plugin_action(target, install("x@m")));
    // アーカイブ（確認を捨てる道）して、答えが届く前に戻す。
    app.core.agents[a].archived = true;
    app.on_core(|core| core.drop_plugin_commands(a));
    app.core.agents[a].archived = false;
    settle(&mut app);
    assert!(app.core.agents[a].plugin_commands.is_empty());
    let dropped = app
        .core
        .l
        .t("plugin_command_dropped")
        .replace("{plugin}", "x@m");
    assert!(app.toasts.texts().contains(&dropped.as_str()));
}

#[cfg(unix)]
#[test]
fn 確認が付いたあとでフォルダが変わったら_動かさずに捨てて知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let mut app = app_in(&first);
    let shown = json!({"command": "install", "outcome": "failed", "message": "shown",
                       "shownCommand": {"sha256": "abc123"}});
    app.core.plugins.fixed_cli = Some(fake_cli(dir.path(), &shown.to_string()));
    let a = app.current();
    let target = app.core.plugin_target(a).unwrap();
    app.on_core(|core| core.start_plugin_action(target, install("x@m")));
    settle(&mut app);
    assert_eq!(app.core.agents[a].plugin_commands.len(), 1);
    // 作業フォルダが変わった。許しても動かさない（入力欄の上と欄の、どちらにも出さない）。
    app.core.agents[a].workspace = Some(second.clone());
    app.on_core(|core| core.answer_plugin_command(a, 0, true));
    assert!(!app.core.plugins.busy(), "動かさない");
    assert!(app.core.agents[a].plugin_commands.is_empty());
    let dropped = app
        .core
        .l
        .t("plugin_command_dropped")
        .replace("{plugin}", "x@m");
    assert!(app.toasts.texts().contains(&dropped.as_str()));
    // 答える前でも、毎フレームの見直しで捨てる。
    app.core.agents[a].workspace = Some(first.clone());
    let target = app.core.plugin_target(a).unwrap();
    app.on_core(|core| core.start_plugin_action(target, install("y@m")));
    settle(&mut app);
    assert_eq!(app.core.agents[a].plugin_commands.len(), 1);
    app.core.agents[a].added_folders.push(second);
    app.on_core(Core::poll_plugin_jobs);
    assert!(app.core.agents[a].plugin_commands.is_empty());
}

#[cfg(unix)]
#[test]
fn 同じ確認は置き換え_仕事が動く間は許しても動かさない() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let shown = json!({"command": "install", "outcome": "failed", "message": "shown",
                       "shownCommand": {"sha256": "abc123"}});
    app.core.plugins.fixed_cli = Some(fake_cli(dir.path(), &shown.to_string()));
    let a = app.current();
    let target = app.core.plugin_target(a).unwrap();
    app.on_core(|core| core.start_plugin_action(target.clone(), install("x@m")));
    app.on_core(|core| core.start_plugin_action(target.clone(), install("x@m")));
    settle(&mut app);
    assert_eq!(app.core.agents[a].plugin_commands.len(), 1, "同じ物は 1 つ");
    // 別の仕事が動いている間は、許しても動かさずに残す。
    app.on_core(|core| core.start_plugin_action(target.clone(), install("z@m")));
    assert!(app.core.plugin_busy_for(&target.agent));
    let before = app.core.plugins.jobs.len();
    app.on_core(|core| core.answer_plugin_command(a, 0, true));
    assert_eq!(app.core.plugins.jobs.len(), before);
    assert_eq!(app.core.agents[a].plugin_commands[0].action.plugin, "x@m");
    settle(&mut app);
}

#[test]
fn 答えの文は_tanacode_ex_の物で_cli_の文はわけとして添える() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(dir.path());
    let l = &app.core.l;
    let outcome =
        |value: serde_json::Value| Ok(plugin_cli::parse_outcome(&value.to_string()).unwrap());
    let (ok, text, _) = outcome_text(
        l,
        &install("x@m"),
        &outcome(json!({"outcome": "failed", "message": "marketplace not found"})),
    );
    assert!(!ok);
    assert!(text.starts_with(&l.t("plugin_failed_install").replace("{plugin}", "x@m")));
    assert!(
        text.ends_with(
            &l.t("plugin_reason")
                .replace("{reason}", "marketplace not found")
        )
    );
    let (ok, text, _) = outcome_text(
        l,
        &install("x@m"),
        &outcome(json!({"outcome": "failed", "message": "already",
                        "failureCode": "already_in_goal_state", "alreadyInGoalState": true})),
    );
    assert!(ok);
    assert_eq!(text, l.t("plugin_done_install").replace("{plugin}", "x@m"));
    let (ok, text, _) = outcome_text(
        l,
        &install("x@m"),
        &Err(CliError::Failed(Failure::TimedOut(600))),
    );
    assert!(!ok);
    assert!(text.contains("600"));
    assert!(text.starts_with(&l.t("plugin_failed_install").replace("{plugin}", "x@m")));
}

#[test]
fn cli_が無ければ要ると出す() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let index = app.current();
    let target = app.core.plugin_target(index).unwrap();
    app.on_core(|core| core.start_folder_check(target.workspace.clone(), Vec::new()));
    settle(&mut app);
    assert_eq!(
        app.core.plugins.folders[&target.workspace].listing,
        Some(Err(CliError::Missing))
    );
    app.on_core(|core| core.start_plugin_action(target.clone(), install("x@m")));
    settle(&mut app);
    // 入れるときは、読むときと別の文（入れるのに要る）を会話に出す。
    let missing = app.core.l.t("plugin_install_cli_missing");
    assert_ne!(missing, app.core.l.t("plugin_cli_missing"));
    assert!(
        notices(&app).contains(&(missing, NoticeKind::Error)),
        "入れられなかったわけは会話に出す"
    );
}

fn listing_of(value: serde_json::Value) -> plugin_cli::Listing {
    plugin_cli::parse_listing(&value.to_string()).unwrap()
}

/// 読み終えた 1 つの作業フォルダ（テスト用）。
fn folder_with(
    agents: &[&str],
    listing: serde_json::Value,
    skipped: Vec<crate::lsp::SkippedSource>,
) -> FolderCheck {
    let mut folder = FolderCheck::default();
    folder.agents = agents.iter().map(|name| (*name).to_owned()).collect();
    folder.listing = Some(Ok(listing_of(listing)));
    folder.skipped = skipped;
    folder
}

fn source(plugin: &str, user: bool, reason: &str) -> crate::lsp::SkippedSource {
    crate::lsp::SkippedSource {
        plugin: plugin.to_owned(),
        user,
        file: None,
        reason: reason.to_owned(),
    }
}

#[test]
fn 知らせは作業フォルダごとに読めなかった物だけを出し_自分の置き場の物は_1_か所() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    // 何も無い: どの区切りも空（欄は「ありません」を出す）。
    app.core.plugins.folders.insert(
        a.clone(),
        folder_with(
            &["coder"],
            json!([{"id": "ok@m", "scope": "user"}]),
            Vec::new(),
        ),
    );
    let sections = plugin_sections(&app.core.l, &app.core.plugins);
    assert!(sections.iter().all(|section| section.problems.is_empty()));
    // 自分の置き場の物（同じ物が 2 つのフォルダに出る）は最初の区切りに 1 つだけ、プロジェクトの物はフォルダごと。
    let shared = json!({"id": "mine@m", "scope": "user", "errors": ["Executable not found"]});
    app.core.plugins.folders.insert(
        a.clone(),
        folder_with(
            &["coder", "reviewer"],
            json!([shared, {"id": "proj@m", "scope": "project",
                    "errors": ["broken"], "notes": ["old version"]}]),
            vec![
                source("go@m", true, "unknown key"),
                source("p@m", false, "bad"),
            ],
        ),
    );
    app.core.plugins.folders.insert(
        b.clone(),
        folder_with(
            &["designer"],
            json!([shared, {"id": "v@builtin", "displayName": "Verbs", "notes": ["note only"]}]),
            vec![source("go@m", true, "unknown key")],
        ),
    );
    let sections = plugin_sections(&app.core.l, &app.core.plugins);
    assert_eq!(sections[0].place, SectionPlace::User);
    let user: Vec<&str> = sections[0]
        .problems
        .iter()
        .map(|p| p.subject.as_str())
        .collect();
    // 組み込みの物も、どのフォルダでも同じ物の側。
    assert_eq!(
        user,
        [app.core.l.t("plugins_errors").as_str(), "mine@m", "Verbs"]
    );
    assert_eq!(sections[0].problems[0].lines.len(), 1, "同じ物は 1 つ");
    assert_eq!(
        sections[1].place,
        SectionPlace::Folder {
            workspace: a.clone(),
            agents: vec!["coder".to_owned(), "reviewer".to_owned()]
        }
    );
    let in_a: Vec<&str> = sections[1]
        .problems
        .iter()
        .map(|p| p.subject.as_str())
        .collect();
    assert_eq!(in_a, [app.core.l.t("plugins_errors").as_str(), "proj@m"]);
    let proj = &sections[1].problems[1].lines;
    assert_eq!(proj[0].level, ProblemLevel::Error);
    assert_eq!(
        proj[0].key,
        Some(ProblemKey::PluginError {
            folder: Some(a.clone()),
            plugin: "proj@m".to_owned(),
            reason: "broken".to_owned()
        })
    );
    assert_eq!(
        (proj[1].level, proj[1].key.clone()),
        (ProblemLevel::Note, None)
    );
    // b にあるのは、どのフォルダでも同じ物だけ。
    assert!(sections[2].problems.is_empty());
    assert!(
        sections[0].problems[2]
            .lines
            .iter()
            .all(|line| line.key.is_none()),
        "注だけの物は鍵を持たない"
    );
    // 管理者の置き場の物も同じ側。CLI が無いことは、最初の区切りに 1 回だけ。
    let mut missing = FolderCheck::default();
    missing.listing = Some(Err(CliError::Missing));
    app.core.plugins.folders.insert(a.clone(), missing);
    let mut missing = FolderCheck::default();
    missing.listing = Some(Err(CliError::Missing));
    app.core.plugins.folders.insert(b.clone(), missing);
    let sections = plugin_sections(&app.core.l, &app.core.plugins);
    assert_eq!(sections[0].failure, Some(CliError::Missing));
    assert!(
        sections[1..]
            .iter()
            .all(|section| section.failure.is_none())
    );
    let managed = listing_of(json!([{"id": "corp@m", "scope": "managed", "errors": ["x"]}]));
    assert!(managed.installed[0].shared);
}

#[test]
fn 右下の知らせは鍵で見分けて_新しい物を_1_回だけ_全部のフォルダの分を出す() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    let bad = json!({"id": "bad@m", "scope": "project", "errors": ["Executable not found"]});
    app.core
        .plugins
        .folders
        .insert(a.clone(), folder_with(&["coder"], json!([bad]), Vec::new()));
    app.on_core(Core::notify_new_plugin_problems);
    assert_eq!(app.toasts.texts().len(), 1);
    let key_a = ProblemKey::PluginError {
        folder: Some(a.clone()),
        plugin: "bad@m".to_owned(),
        reason: "Executable not found".to_owned(),
    };
    assert!(app.core.plugins.notified.contains(&key_a));
    // 表示名や言語が変わっても（字が変わっても）、鍵が同じなら二度出さない。
    app.core.plugins.folders.insert(
        a.clone(),
        folder_with(
            &["coder"],
            json!([{"id": "bad@m", "displayName": "Bad", "scope": "project",
                    "errors": ["Executable not found"]}]),
            Vec::new(),
        ),
    );
    app.on_core(Core::notify_new_plugin_problems);
    assert_eq!(app.toasts.texts().len(), 1);
    // 別の作業フォルダの、同じ字のわけは別の物として出す（取りこぼさない）。注だけの物は出さない。
    app.core.plugins.folders.insert(
        b.clone(),
        folder_with(
            &["designer"],
            json!([bad, {"id": "n@m", "notes": ["note only"]}]),
            Vec::new(),
        ),
    );
    app.on_core(Core::notify_new_plugin_problems);
    assert_eq!(app.toasts.texts().len(), 2);
    assert!(
        app.core
            .plugins
            .notified
            .contains(&ProblemKey::PluginError {
                folder: Some(b.clone()),
                plugin: "bad@m".to_owned(),
                reason: "Executable not found".to_owned(),
            })
    );
    assert_eq!(app.core.plugins.notified.len(), 2, "注は鍵を持たない");
}

#[test]
fn reload_plugins_で会話に出した言語サーバーの設定は_右下で二度出さない() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let workspace = app.agent().workspace.clone().unwrap();
    app.core.plugins.folders.insert(
        workspace.clone(),
        folder_with(
            &["coder"],
            json!([{"id": "bad@m", "scope": "project", "errors": ["broken"]}]),
            vec![source("p@m", false, "unknown key")],
        ),
    );
    app.on_core(|core| core.mark_plugin_problems_notified(&workspace));
    app.on_core(Core::notify_new_plugin_problems);
    // 言語サーバーの設定は出さず、CLI のわけ（会話に出していない）は出す。
    let texts = app.toasts.texts();
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains("broken") && !texts[0].contains("unknown key"));
}

#[cfg(unix)]
#[test]
fn 読み直すのは作業フォルダの組が変わったときだけで_切り替えでは読まない() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let mut app = app_in(&first);
    app.core.plugins.fixed_cli = Some(fake_cli_logging_folder(dir.path(), "[]"));
    let log = || {
        std::fs::read_to_string(dir.path().join("log"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    // 起動: 1 つのフォルダを読む。
    app.on_core(Core::ensure_plugin_check);
    settle(&mut app);
    assert_eq!(log(), 1);
    // エージェントを足す（新しいフォルダ）: そのフォルダだけ読む。
    let b = add_agent(&mut app, &second);
    app.on_core(Core::ensure_plugin_check);
    settle(&mut app);
    assert_eq!(log(), 2);
    assert_eq!(app.core.plugins.folders.len(), 2);
    // 切り替えただけでは読まない。
    app.select_agent(b);
    app.on_core(Core::ensure_plugin_check);
    settle(&mut app);
    assert_eq!(log(), 2);
    // アーカイブすると、そのフォルダの結果を捨てる。
    app.core.agents[b].archived = true;
    app.on_core(Core::ensure_plugin_check);
    assert_eq!(app.core.plugins.folders.len(), 1);
    // 同じフォルダの読み直しは重ねない（前の仕事を止めて、1 つだけ待つ）。
    app.on_core(|core| core.start_folder_check(first.clone(), Vec::new()));
    app.on_core(|core| core.start_folder_check(first.clone(), Vec::new()));
    assert!(app.core.plugins.folders[&first].pending.is_some());
    settle(&mut app);
    assert!(matches!(
        app.core.plugins.folders[&first].listing,
        Some(Ok(_))
    ));
}

/// 引数を書き出し、少し待ってから空の一覧を返す偽の `claude`（読んでいる最中を作る）。
#[cfg(unix)]
fn slow_cli(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("claude");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$(pwd -P)\" >> '{}'\nsleep 0.3\necho '[]'\n",
        dir.join("log").display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn 同時に読むのは上限までで_残りは順に流し_外れたフォルダは列から外す() {
    let dir = tempfile::tempdir().unwrap();
    let folders: Vec<PathBuf> = (0..4).map(|n| dir.path().join(format!("f{n}"))).collect();
    for folder in &folders {
        std::fs::create_dir_all(folder).unwrap();
    }
    let mut app = app_in(&folders[0]);
    app.core.plugins.fixed_cli = Some(slow_cli(dir.path()));
    for folder in &folders[1..] {
        add_agent(&mut app, folder);
    }
    app.on_core(Core::ensure_plugin_check);
    let running = |app: &TanacodeApp| {
        app.core
            .plugins
            .folders
            .values()
            .filter(|folder| folder.pending.is_some())
            .count()
    };
    assert_eq!(running(&app), MAX_CONCURRENT_LISTS);
    assert_eq!(app.core.plugins.folders.len(), 4);
    // 待っている間に、まだ始めていないフォルダ（最後）を使うエージェントをアーカイブする。
    let last = app.core.agents.len() - 1;
    app.core.agents[last].archived = true;
    app.on_core(Core::ensure_plugin_check);
    assert!(!app.core.plugins.folders.contains_key(&folders[3]));
    settle(&mut app);
    // 残りの 3 つだけを読み、外したフォルダは動かさない。
    let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
    assert_eq!(log.lines().count(), 3);
    assert!(!log.contains(&folders[3].canonicalize().unwrap().display().to_string()));
}

#[cfg(unix)]
#[test]
fn 読んでいる最中にアーカイブ_フォルダを変えたら_答えは入らない() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second, third) = (
        dir.path().join("first"),
        dir.path().join("second"),
        dir.path().join("third"),
    );
    for folder in [&first, &second, &third] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let mut app = app_in(&first);
    app.core.plugins.fixed_cli = Some(slow_cli(dir.path()));
    let b = add_agent(&mut app, &second);
    app.on_core(Core::ensure_plugin_check);
    assert!(app.core.plugins.folders[&second].pending.is_some());
    // 読んでいる最中にアーカイブ: そのフォルダの結果は捨て、答えが届いても入らない。
    app.core.agents[b].archived = true;
    app.on_core(Core::ensure_plugin_check);
    settle(&mut app);
    assert!(!app.core.plugins.folders.contains_key(&second));
    // 読んでいる最中にフォルダを変える: 前のフォルダには入らず、新しいフォルダを読む。
    app.on_core(|core| core.start_folder_check(first.clone(), Vec::new()));
    let a = app.current();
    app.core.agents[a].workspace = Some(third.clone());
    app.on_core(Core::ensure_plugin_check);
    settle(&mut app);
    assert!(!app.core.plugins.folders.contains_key(&first));
    assert!(matches!(
        app.core.plugins.folders[&third].listing,
        Some(Ok(_))
    ));
}

#[test]
fn 追加フォルダが変われば別の先として読み直す() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let index = app.current();
    let before = app.core.plugin_target(index).unwrap();
    app.core.agents[index]
        .added_folders
        .push(dir.path().join("extra"));
    let after = app.core.plugin_target(index).unwrap();
    assert_ne!(before, after);
    assert_eq!(after.added, [dir.path().join("extra")]);
}

fn offer(id: &str) -> LspOffer {
    LspOffer {
        id: id.to_owned(),
        marketplace: "m".to_owned(),
        description: None,
        extensions: vec![".rs".to_owned()],
        commands: vec!["rust-analyzer".to_owned()],
    }
}

#[test]
fn おすすめの答えは_止める決めを_tanacode_ex_の設定に書く() {
    use crate::core::RecommendAction;
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let index = app.current();
    let path = dir.path().join("main.rs");
    let show = |app: &mut TanacodeApp| {
        app.core.agents[index].lsp_recommendation.offer = Some((offer("a@m"), path.clone()));
    };
    show(&mut app);
    app.on_core(|core| {
        core.answer_lsp_recommendation(index, offer("a@m"), RecommendAction::NotNow)
    })
    .unwrap();
    assert!(app.core.agents[index].lsp_recommendation.offer.is_none());
    assert!(app.core.settings.lsp_recommendation_never.is_empty());
    show(&mut app);
    app.on_core(|core| core.answer_lsp_recommendation(index, offer("a@m"), RecommendAction::Never))
        .unwrap();
    assert!(app.core.settings.lsp_recommendation_never.contains("a@m"));
    assert!(!app.core.settings.lsp_recommendation_off);
    show(&mut app);
    app.on_core(|core| {
        core.answer_lsp_recommendation(index, offer("a@m"), RecommendAction::DisableAll)
    })
    .unwrap();
    assert!(app.core.settings.lsp_recommendation_off);
    assert!(app.core.agents[index].lsp_recommendation.offer.is_none());
    // 全部止めたら、書いたファイルが受け持たれていなくても調べない。
    app.on_core(|core| core.consider_lsp_recommendation(index, &path));
    assert!(app.core.agents[index].lsp_recommendation.job.is_none());
}

#[test]
fn 同じ拡張子は一度だけ調べ_出したあとは調べない() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let index = app.current();
    let path = dir.path().join("main.rs");
    app.on_core(|core| core.consider_lsp_recommendation(index, &path));
    assert!(app.core.agents[index].lsp_recommendation.job.is_some());
    settle(&mut app);
    // テストのビルドはプラグインのフォルダを読まないので、勧める物は無い。
    assert!(app.core.agents[index].lsp_recommendation.offer.is_none());
    app.on_core(|core| core.consider_lsp_recommendation(index, &path));
    assert!(
        app.core.agents[index].lsp_recommendation.job.is_none(),
        "もう調べた"
    );
    app.core.agents[index].lsp_shown = true;
    app.on_core(|core| core.consider_lsp_recommendation(index, &dir.path().join("lib.c")));
    assert!(
        app.core.agents[index].lsp_recommendation.job.is_none(),
        "出したあと"
    );
    app.core.agents[index].lsp_shown = false;
    app.on_core(|core| core.consider_lsp_recommendation(index, &dir.path().join("Makefile")));
    assert!(
        app.core.agents[index].lsp_recommendation.job.is_none(),
        "拡張子が無い"
    );
}

/// 公式とほかのマーケットプレイスの目録を置いた `~/.claude/plugins` と、ホーム。
fn roots_with_marketplaces(dir: &Path) -> crate::skills::Roots {
    let plugins = dir.join("plugins");
    let catalog = |name: &str| {
        let place = dir.join("markets").join(name);
        std::fs::create_dir_all(place.join(".claude-plugin")).unwrap();
        std::fs::write(
            place.join(".claude-plugin/marketplace.json"),
            json!({"plugins": [{"name": format!("{name}-rust"), "lspServers": {"ra": {"command": "rust-analyzer", "extensionToLanguage": {".rs": "rust"}}}}]})
                .to_string(),
        )
        .unwrap();
        place
    };
    let acme = catalog("acme");
    let official = catalog(plugin_cli::OFFICIAL_MARKETPLACE);
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(
        plugins.join("known_marketplaces.json"),
        json!({"acme": {"installLocation": acme}, plugin_cli::OFFICIAL_MARKETPLACE: {"installLocation": official}})
            .to_string(),
    )
    .unwrap();
    crate::skills::Roots {
        workspace: dir.to_owned(),
        home: Some(dir.join("home")),
        plugins: Some(plugins),
        ..Default::default()
    }
}

#[tokio::test]
async fn おすすめは本体が_path_にある物だけで_claude_json_の決めも見る() {
    let dir = tempfile::tempdir().unwrap();
    let roots = roots_with_marketplaces(dir.path());
    let file = dir.path().join("src/main.rs");
    let official = format!(
        "{}-rust@{}",
        plugin_cli::OFFICIAL_MARKETPLACE,
        plugin_cli::OFFICIAL_MARKETPLACE
    );
    let found = find_offer(
        &roots,
        &file,
        RecommendationOff::default(),
        |command| async move { command == "rust-analyzer" },
    )
    .await;
    assert_eq!(found.map(|offer| offer.id), Some(official.clone()));
    // 本体が無ければ勧めない。
    let found = find_offer(&roots, &file, RecommendationOff::default(), |_| async {
        false
    })
    .await;
    assert!(found.is_none());
    // Claude Code で「このプラグインは出さない」にした物は飛ばす。
    std::fs::create_dir_all(dir.path().join("home")).unwrap();
    std::fs::write(
        dir.path().join("home").join(CLAUDE_JSON),
        json!({"lspRecommendationNeverPlugins": [official]}).to_string(),
    )
    .unwrap();
    let found = find_offer(&roots, &file, RecommendationOff::default(), |_| async {
        true
    })
    .await;
    assert_eq!(
        found.map(|offer| offer.id),
        Some("acme-rust@acme".to_owned())
    );
}

#[test]
fn 一覧を読んでいる間は_届くまで公開した結果を作り直さない() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let mut folder = FolderCheck::default();
    let (answer, receiver) = tokio::sync::oneshot::channel();
    let task = app.core.rt.spawn(std::future::pending::<()>());
    folder.pending = Some((task.abort_handle(), std::sync::Mutex::new(receiver)));
    let workspace = dir.path().join("reading");
    app.core.plugins.folders.insert(workspace.clone(), folder);
    let before = app.core.plugins.folders.revision();
    app.core.poll_plugin_jobs();
    assert_eq!(app.core.plugins.folders.revision(), before);
    answer.send(Err(CliError::Missing)).unwrap();
    app.core.poll_plugin_jobs();
    assert_ne!(app.core.plugins.folders.revision(), before);
    let read = &app.core.plugins.folders[&workspace];
    assert!(matches!(read.listing, Some(Err(CliError::Missing))));
    assert!(read.pending.is_none());
}
