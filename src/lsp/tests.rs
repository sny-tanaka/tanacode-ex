//! LSP のテスト。偽の言語サーバー（テストの中で動く物）と一時フォルダだけを使い、本物のサーバー・`~/.claude`・
//! 利用者のシェルの設定には触りません。時間で決まる所は `tokio::time::pause` で確かめ、実の時間に頼りません。

use super::*;
use crate::skills::Roots;
use std::sync::atomic::AtomicUsize;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// 一時フォルダの中の、ホーム・管理者・プラグインの置き場と、作業フォルダ。
struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    roots: Roots,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let workspace = root.join("repo");
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        let roots = Roots {
            workspace,
            home: Some(root.join("home")),
            added: Vec::new(),
            managed: Some(root.join("managed")),
            plugins: Some(root.join("home/.claude/plugins")),
        };
        Self {
            _dir: dir,
            root,
            roots,
        }
    }

    /// マーケットプレイスから入れたプラグインを、入れてあるにします（根のフォルダを返す）。
    fn install(&self, name: &str, manifest: Value) -> PathBuf {
        let plugins = self.roots.plugins.clone().unwrap();
        let path = plugins.join("cache/market").join(name).join("1.0.0");
        write(&path.join(crate::plugins::MANIFEST), &manifest.to_string());
        let record = plugins.join("installed_plugins.json");
        let mut value: Value = std::fs::read_to_string(&record)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({"version": 2, "plugins": {}}));
        value["plugins"][format!("{name}@market")] =
            json!([{"scope": "user", "installPath": path}]);
        write(&record, &value.to_string());
        let settings = self
            .roots
            .home
            .clone()
            .unwrap()
            .join(".claude/settings.json");
        let mut current: Value = std::fs::read_to_string(&settings)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({"enabledPlugins": {}}));
        current["enabledPlugins"][format!("{name}@market")] = json!(true);
        write(&settings, &current.to_string());
        path
    }
}

#[test]
fn lsp_json_と_lsp_servers_を読み_後の同じ名前が勝ち_読めないファイルは丸ごと外す() {
    let place = Place::new();
    let root = place.install(
        "go",
        json!({
            "name": "go",
            "lspServers": [
                "./more.lsp.json",
                {"gopls": {"command": "${CLAUDE_PLUGIN_ROOT}/bin/gopls", "args": ["serve", "${CLAUDE_PROJECT_DIR}"], "extensionToLanguage": {".go": "go"}, "diagnostics": false, "startupTimeout": 500}},
            ],
        }),
    );
    write(
        &root.join(".lsp.json"),
        &json!({
            "gopls": {"command": "gopls", "extensionToLanguage": {".go": "go"}},
            "templ": {"command": "templ", "args": ["lsp"], "extensionToLanguage": {".templ": "templ"}, "env": {"LOG": "${CLAUDE_PLUGIN_DATA}/log"}},
        })
        .to_string(),
    );
    // 知らない鍵が 1 つあれば、そのファイルの設定は全部読まない（文書の「skips the file」）。
    write(
        &root.join("more.lsp.json"),
        &json!({
            "ok": {"command": "ok", "extensionToLanguage": {".ok": "ok"}},
            "bad": {"command": "bad", "extensionToLanguage": {".bad": "bad"}, "color": "red"},
        })
        .to_string(),
    );
    let (configs, skipped) = servers(&place.roots);
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, ["gopls", "templ"]);
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    let text = skipped[0].to_string();
    assert!(text.contains("more.lsp.json") && text.contains("color"));
    assert!(skipped[0].file.is_some());
    // plugin.json の物が .lsp.json の同じ名前に代わり、変数を置き換える。
    let gopls = &configs[0];
    assert_eq!(gopls.command, format!("{}/bin/gopls", root.display()));
    assert_eq!(
        gopls.args,
        [
            "serve".to_owned(),
            place.roots.workspace.display().to_string()
        ]
    );
    assert!(!gopls.diagnostics);
    assert_eq!(gopls.startup_timeout, Some(Duration::from_millis(500)));
    assert_eq!(gopls.request_timeout, DEFAULT_REQUEST_TIMEOUT);
    assert_eq!(gopls.max_restarts, DEFAULT_MAX_RESTARTS);
    assert!(gopls.restart_on_crash);
    // サーバーの環境には、文書の 3 つの変数と設定の env を入れる。
    let templ = &configs[1];
    let env: HashMap<&str, &str> = templ
        .env
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(env["CLAUDE_PLUGIN_ROOT"], root.display().to_string());
    assert!(env["LOG"].ends_with("/log") && env.contains_key("CLAUDE_PLUGIN_DATA"));
    assert_eq!(
        env["CLAUDE_PROJECT_DIR"],
        place.roots.workspace.display().to_string()
    );
    assert!(offered(&place.roots));
}

/// `place` の `name@market` のプラグインを、scope が project の物（リポジトリの `.claude/settings.json` で入る）にします。
fn make_project_scoped(place: &Place, name: &str, root: &Path) {
    let record = place
        .roots
        .plugins
        .clone()
        .unwrap()
        .join("installed_plugins.json");
    let mut value: Value =
        serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    value["plugins"][format!("{name}@market")] =
        json!([{"scope": "project", "installPath": root, "projectPath": place.roots.workspace}]);
    write(&record, &value.to_string());
}

#[test]
fn リポジトリから来たプラグインの言語サーバーも読み_出どころを印にする() {
    let place = Place::new();
    let root = place.install("repo", json!({"name": "repo"}));
    write(
        &root.join(".lsp.json"),
        &json!({"r": {"command": "r", "extensionToLanguage": {".r": "r"}}}).to_string(),
    );
    let found = servers(&place.roots).0;
    assert_eq!(found.len(), 1);
    assert!(!found[0].from_repository);
    // scope が project の物も読む（初めて起こすときに判定に回す）。
    make_project_scoped(&place, "repo", &root);
    let found = servers(&place.roots).0;
    assert_eq!(found.len(), 1);
    assert!(found[0].from_repository);
    assert!(offered(&place.roots));
}

/// リポジトリから来たプラグインの、プラグインの `bin/ra` を動かす言語サーバー（本体は実行できる偽のファイル）。
/// 返すのは、場所・書いたファイル・本体のパス・設定。
fn repository_place(extra: Value) -> (Place, PathBuf, PathBuf, ServerConfig) {
    let mut extra = extra;
    extra["command"] = json!("${CLAUDE_PLUGIN_ROOT}/bin/ra");
    let (place, file) = rust_place(extra);
    let root = place
        .roots
        .plugins
        .clone()
        .unwrap()
        .join("cache/market/rust/1.0.0");
    make_project_scoped(&place, "rust", &root);
    let program = root.join("bin/ra");
    write_program(&program, "#!/bin/sh\necho first\n");
    let config = servers(&place.roots).0.remove(0);
    assert!(config.from_repository, "{config:?}");
    assert_eq!(Path::new(&config.command), program);
    (place, file, program, config)
}

/// 実行できるファイルを書きます（言語サーバーの本体の代わり。動かさない）。
fn write_program(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    write(path, text);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn リポジトリから来た言語サーバーは作業フォルダで初めて起こす前に_1_回だけ確かめ_断られたら起こさない()
 {
    let (place, file, _program, config) = repository_place(json!({}));
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});

    // 断られたら起こさず、わけをツールの結果に出す。書いたあとの診断にも使わない。
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let denied = Gate::new(false);
    let result = call(&manager, &place.roots, &args, &denied).await.result;
    assert!(
        result.is_error && result.content.contains("was not started"),
        "{}",
        result.content
    );
    assert!(result.content.contains("判定役が ra を許可しませんでした"));
    assert_eq!(denied.asked.load(Ordering::SeqCst), 1);
    assert_eq!(log.launched.load(Ordering::Relaxed), 0);
    assert!(
        diagnostics_after_write(&manager, &place.roots, &file)
            .await
            .is_none()
    );
    assert_eq!(log.launched.load(Ordering::Relaxed), 0);

    // 許されたら起こし、同じ作業フォルダでは 2 回目から聞かない。
    let allowed = Gate::new(true);
    let first = call(&manager, &place.roots, &args, &allowed).await.result;
    assert!(!first.is_error, "{}", first.content);
    let second = call(&manager, &place.roots, &args, &allowed).await.result;
    assert!(!second.is_error, "{}", second.content);
    assert_eq!(allowed.asked.load(Ordering::SeqCst), 1);
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    assert!(manager.admitted(&place.roots.workspace, &config).await);
    manager.shutdown_all().await;
}

#[tokio::test]
async fn 判定が許したあとに本体が書き換わったら_次に起こす前にまた確かめる() {
    let (place, _file, program, config) = repository_place(json!({}));
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let gate = Gate::new(true);
    assert!(
        !call(&manager, &place.roots, &args, &gate)
            .await
            .result
            .is_error
    );
    // 中身が同じなら聞かない。
    assert!(
        !call(&manager, &place.roots, &args, &gate)
            .await
            .result
            .is_error
    );
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    // エージェントがプラグインの `bin/` を書き換えた。覚えた許しは使わない。
    write_program(&program, "#!/bin/sh\necho rewritten\n");
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    let denied = Gate::new(false);
    let result = call(&manager, &place.roots, &args, &denied).await.result;
    assert!(result.is_error && result.content.contains("was not started"));
    assert_eq!(denied.asked.load(Ordering::SeqCst), 1);
    // 書いたあとの診断にも使わない。
    let file = place.roots.workspace.join("src/main.rs");
    assert!(
        diagnostics_after_write(&manager, &place.roots, &file)
            .await
            .is_none()
    );
    // 許し直せば、新しい中身で覚える。
    assert!(
        !call(&manager, &place.roots, &args, &gate)
            .await
            .result
            .is_error
    );
    assert_eq!(gate.asked.load(Ordering::SeqCst), 2);
    assert!(manager.admitted(&place.roots.workspace, &config).await);
    // 本体が見つからない（実行できない）ときも、また確かめる。
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    manager.shutdown_all().await;
}

#[tokio::test]
async fn 引数で渡すプラグインや作業フォルダの中のスクリプトが書き換わったら_また確かめる() {
    // `node ${CLAUDE_PLUGIN_ROOT}/server.js` の形（本体は実行できる偽のファイル）。作業フォルダからの相対パスと、
    // ファイルでない引数も混ぜる。
    let (place, _file, _program, config) = repository_place(json!({
        "args": ["${CLAUDE_PLUGIN_ROOT}/server.js", "tools/helper.js", "--stdio"],
    }));
    let root = plugin_root(&config).unwrap();
    let script = root.join("server.js");
    let helper = place.roots.workspace.join("tools/helper.js");
    write(&script, "console.log('first');\n");
    write(&helper, "module.exports = 1;\n");
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let (launch, _log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let gate = Gate::new(true);
    assert!(
        !call(&manager, &place.roots, &args, &gate)
            .await
            .result
            .is_error
    );
    assert!(manager.admitted(&place.roots.workspace, &config).await);
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    // プラグインの根のスクリプトを書き換えた。覚えた許しは使わず、また確かめる。
    write(&script, "console.log('rewritten');\n");
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    assert!(
        !call(&manager, &place.roots, &args, &gate)
            .await
            .result
            .is_error
    );
    assert_eq!(gate.asked.load(Ordering::SeqCst), 2);
    // 作業フォルダからの相対パスで渡すファイルも同じ。
    write(&helper, "module.exports = 2;\n");
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    manager.shutdown_all().await;
}

#[tokio::test]
async fn 様子の変わらないファイルは読み直さず_大きさか書いた時刻か状態を変えた時刻が変わったら読み直す()
 {
    let (place, _file, program, config) = repository_place(json!({}));
    let manager = LspManager::for_test(fake_launch(Fake::Normal).0);
    let programs = &manager.programs;
    let hashed = || programs.prints.hashed.load(Ordering::SeqCst);
    let first = programs.fingerprint(&config, &place.roots.workspace).await;
    assert!(first.is_some());
    assert_eq!(hashed(), 1);
    // 変わらなければ、何度取っても読み直さない（同じ指紋）。
    for _ in 0..3 {
        assert_eq!(
            programs.fingerprint(&config, &place.roots.workspace).await,
            first
        );
    }
    assert_eq!(hashed(), 1);
    // 大きさが変わったら読み直す。
    write_program(&program, "#!/bin/sh\necho second one\n");
    let second = programs.fingerprint(&config, &place.roots.workspace).await;
    assert_ne!(second, first);
    assert_eq!(hashed(), 2);
    // 同じ大きさで書いた時刻だけが変わっても読み直す。
    write_program(&program, "#!/bin/sh\necho second two\n");
    let file = std::fs::File::options().write(true).open(&program).unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    let third = programs.fingerprint(&config, &place.roots.workspace).await;
    assert_ne!(third, second);
    assert_eq!(hashed(), 3);
    // 同じ大きさで書き換え、書いた時刻を前の値に戻しても（`touch` の形）、状態を変えた時刻が変わるので読み直す。
    let modified = std::fs::metadata(&program).unwrap().modified().unwrap();
    std::fs::write(&program, "#!/bin/sh\necho second six\n").unwrap();
    let file = std::fs::File::options().write(true).open(&program).unwrap();
    file.set_modified(modified).unwrap();
    assert_eq!(
        std::fs::metadata(&program).unwrap().modified().unwrap(),
        modified
    );
    let fourth = programs.fingerprint(&config, &place.roots.workspace).await;
    assert_ne!(fourth, third);
    assert_eq!(hashed(), 4);
}

#[tokio::test]
async fn 決めた本体の場所を覚え_次からは探し直さず_実行できなくなったら探し直す() {
    let (place, _file, program, config) = repository_place(json!({}));
    // 名前だけのコマンド（設定の PATH にも無い）。ログインシェルの代わりは、聞かれた数を数えて `program` を答える。
    let config = ServerConfig {
        command: "tanacode-test-no-such-server".to_owned(),
        env: Vec::new(),
        ..config
    };
    let looked = Arc::new(AtomicUsize::new(0));
    let lookup: Lookup = {
        let (looked, program) = (looked.clone(), program.clone());
        Arc::new(move |_command, _folder| {
            looked.fetch_add(1, Ordering::SeqCst);
            let program = program.clone();
            Box::pin(async move {
                Ok(Some(Found {
                    program,
                    path: "/login/bin".to_owned(),
                }))
            })
        })
    };
    let manager = LspManager::for_test_with(fake_launch(Fake::Normal).0, lookup);
    let programs = &manager.programs;
    for _ in 0..3 {
        assert!(
            programs
                .fingerprint(&config, &place.roots.workspace)
                .await
                .is_some()
        );
    }
    // 1 回だけ聞き、あとは覚えた場所（起こすのも同じ場所と PATH）。
    assert_eq!(looked.load(Ordering::SeqCst), 1);
    assert_eq!(
        programs.locate(&config, &place.roots.workspace).await,
        Ok(Found {
            program: program.clone(),
            path: "/login/bin".to_owned(),
        })
    );
    assert_eq!(looked.load(Ordering::SeqCst), 1);
    // 覚えた場所が実行できなくなったら、覚えた物は使わない（探し直す）。
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    assert_eq!(
        programs
            .prints
            .known_program(&place.roots.workspace, &config),
        None
    );
    let _ = programs.locate(&config, &place.roots.workspace).await;
    assert_eq!(looked.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn リポジトリから来ていない言語サーバーは場所を覚えず_起こすたびに探し直す() {
    let (place, _file, program, config) = repository_place(json!({}));
    let config = ServerConfig {
        command: "tanacode-test-no-such-server".to_owned(),
        env: Vec::new(),
        from_repository: false,
        ..config
    };
    // ログインシェルの代わりは、聞かれた数を数え、聞かれるたびに違う PATH を答える（nvm・rustup で替えた形）。
    let looked = Arc::new(AtomicUsize::new(0));
    let lookup: Lookup = {
        let (looked, program) = (looked.clone(), program.clone());
        Arc::new(move |_command, _folder| {
            let count = looked.fetch_add(1, Ordering::SeqCst) + 1;
            let program = program.clone();
            Box::pin(async move {
                Ok(Some(Found {
                    program,
                    path: format!("/login/{count}/bin"),
                }))
            })
        })
    };
    let manager = LspManager::for_test_with(fake_launch(Fake::Normal).0, lookup);
    let programs = &manager.programs;
    for count in 1..=REPEATED_CALLS {
        assert_eq!(
            programs.locate(&config, &place.roots.workspace).await,
            Ok(Found {
                program: program.clone(),
                path: format!("/login/{count}/bin"),
            })
        );
        assert_eq!(looked.load(Ordering::SeqCst), count);
    }
    assert_eq!(
        programs
            .prints
            .known_program(&place.roots.workspace, &config),
        None
    );
}

/// `path` ができるまで待ちます（起こした偽のサーバーが書く。上限 [`MARK_WAIT`]）。
async fn wait_for_file(path: &Path) -> bool {
    wait_for_lines(path, 1).await
}

/// 起こした偽のサーバーが書く印を待つ上限（本物のプロセスを起こすので、実の時間で待つ）。
const MARK_WAIT: Duration = Duration::from_secs(10);

/// `path` に `lines` 行以上書かれるまで待ちます（上限 [`MARK_WAIT`]）。
async fn wait_for_lines(path: &Path, lines: usize) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < MARK_WAIT {
        let written = std::fs::read_to_string(path)
            .map(|text| text.lines().count())
            .unwrap_or_default();
        if written >= lines {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// 起こされたら `mark` に自分の場所を 1 行足し、標準入力が閉じるまで待つ言語サーバーの代わり（initialize に答えない）。
#[cfg(unix)]
fn self_marking_server(dir: &Path, name: &str, mark: &Path) -> PathBuf {
    let path = dir.join(name);
    write_program(
        &path,
        &format!(
            "#!/bin/sh\necho \"$0\" >> '{mark}'\ncat >/dev/null\n",
            mark = mark.display()
        ),
    );
    path
}

#[cfg(unix)]
#[tokio::test]
async fn 許したあとに_path_の前に同じ名前の物が置かれても_指紋を取った本体を起こし_その本体が変われば確かめる()
 {
    // 名前だけのコマンドを動かす、リポジトリから来たサーバー。initialize に答えないので、すぐ「起きている途中」で返す。
    let name = "tanacode-ex-same-ls";
    let (place, _file) =
        rust_place(json!({"command": name, "requestTimeout": 300, "shutdownTimeout": 100}));
    let root = place
        .roots
        .plugins
        .clone()
        .unwrap()
        .join("cache/market/rust/1.0.0");
    make_project_scoped(&place, "rust", &root);
    // ログインシェルの PATH は cargo が先、brew があと。初めは brew にだけある。
    let (shell, cargo, brew) = fake_login_shell(&place);
    let (brew_mark, cargo_mark) = (place.root.join("brew.mark"), place.root.join("cargo.mark"));
    let brewed = self_marking_server(&brew, name, &brew_mark);
    let manager = LspManager::for_test_with(launch_process(), shell_lookup(&shell));
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let gate = Gate::new(true);
    let _ = call(&manager, &place.roots, &args, &gate).await;
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    assert!(wait_for_lines(&brew_mark, 1).await, "brew の物を起こした");
    manager.shutdown_all().await;

    // 許したあとに、PATH の前（cargo）に同じ名前の物が置かれた（direnv・mise・node_modules/.bin の形）。
    let carged = self_marking_server(&cargo, name, &cargo_mark);
    let _ = call(&manager, &place.roots, &args, &gate).await;
    // 判定に聞き直さず、指紋を取った brew の物を起こす（cargo の物は判定を通らずに動かない）。
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    assert!(
        wait_for_lines(&brew_mark, 2).await,
        "また brew の物を起こした"
    );
    assert_eq!(
        std::fs::read_to_string(&brew_mark)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [brewed.display().to_string(), brewed.display().to_string()]
    );
    assert!(!cargo_mark.exists(), "cargo の物は起こさない");
    manager.shutdown_all().await;

    // 指紋を取った本体が書き換わった。判定にまた聞き、断られたら起こさない。
    write_program(&brewed, "#!/bin/sh\necho rewritten\ncat >/dev/null\n");
    let denied = Gate::new(false);
    let result = call(&manager, &place.roots, &args, &denied).await.result;
    assert!(
        result.content.contains("was not started"),
        "{}",
        result.content
    );
    assert_eq!(denied.asked.load(Ordering::SeqCst), 1);

    // 覚えた場所が実行できなくなったときだけ探し直し、見つけた物（cargo）は新しい物として判定に回す。
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&brewed, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let _ = call(&manager, &place.roots, &args, &gate).await;
    assert_eq!(gate.asked.load(Ordering::SeqCst), 2);
    assert!(wait_for_lines(&cargo_mark, 1).await, "cargo の物を起こした");
    assert_eq!(
        std::fs::read_to_string(&cargo_mark).unwrap().trim(),
        carged.display().to_string()
    );
    manager.shutdown_all().await;
}

#[tokio::test]
async fn 起こす直前にも指紋を取り直し_許したあとに変わっていたら起こさない() {
    let (place, _file, program, config) = repository_place(json!({}));
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let print = manager
        .programs
        .fingerprint(&config, &place.roots.workspace)
        .await
        .unwrap();
    manager
        .programs
        .admit(&place.roots.workspace, &config, print);
    // 許したあと、起こすまでの間に本体が書き換わった（頼みの確かめを通ったあと）。
    write_program(&program, "#!/bin/sh\necho swapped\n");
    let server = manager.server(&place.roots.workspace, &config).await;
    let error = server
        .ready(Duration::from_secs(5), true)
        .await
        .err()
        .unwrap();
    assert!(error.contains("changed after it was checked"), "{error}");
    assert_eq!(log.launched.load(Ordering::Relaxed), 0);
    assert!(matches!(*server.phase.borrow(), Phase::Idle));
    manager.shutdown_all().await;
}

#[tokio::test]
async fn 引数の_等号のあとの値もファイルとして指紋に入れる() {
    let (place, _file, _program, config) = repository_place(json!({
        "args": ["--script=${CLAUDE_PLUGIN_ROOT}/x.js", "--stdio", "--log=info"],
    }));
    let script = plugin_root(&config).unwrap().join("x.js");
    write(&script, "console.log(1);\n");
    let manager = LspManager::for_test(fake_launch(Fake::Normal).0);
    let programs = &manager.programs;
    let first = programs.fingerprint(&config, &place.roots.workspace).await;
    assert!(first.is_some());
    write(&script, "console.log(2);\n");
    assert_ne!(
        programs.fingerprint(&config, &place.roots.workspace).await,
        first
    );
}

#[tokio::test]
async fn 引数で渡すフォルダは中の一覧を指紋に入れ_数え切れなければ分からないにして毎回確かめる() {
    let (place, _file, _program, config) = repository_place(json!({
        "args": ["./server", "--stdio", "${CLAUDE_PROJECT_DIR}"],
    }));
    let server = place.roots.workspace.join("server");
    write(&server.join("index.js"), "require('./lib');\n");
    write(&server.join("lib/a.js"), "module.exports = 1;\n");
    let manager = LspManager::for_test(fake_launch(Fake::Normal).0);
    let programs = &manager.programs;
    let print = || programs.fingerprint(&config, &place.roots.workspace);
    let first = print().await;
    assert!(first.is_some());
    // 作業フォルダそのもの（`${CLAUDE_PROJECT_DIR}`）は入れない（受け持つファイルを変えても同じ指紋）。
    write(&place.roots.workspace.join("src/other.rs"), "fn x() {}\n");
    assert_eq!(print().await, first);
    // 渡したフォルダの中の物が書き換わった・増えた。
    write(&server.join("lib/a.js"), "module.exports = 22;\n");
    let second = print().await;
    assert_ne!(second, first);
    write(&server.join("lib/b.js"), "\n");
    let third = print().await;
    assert_ne!(third, second);
    assert_eq!(print().await, third);
    // 数え切れない（上限を超えた）ときは「分からない」。覚えた許しを使わず、起こす前に判定に回し、許されたら
    // その 1 回だけ起こす。
    for index in 0..MAX_LISTED_ENTRIES {
        write(&server.join(format!("many/{index}.js")), "");
    }
    assert_eq!(print().await, None);
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let gate = Gate::new(true);
    let result = call(&manager, &place.roots, &args, &gate).await.result;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    // 起こしたプロセスが動いている間は、判定に回さない（書いたあとの診断にも使う）。
    let result = call(&manager, &place.roots, &args, &gate).await.result;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    assert!(manager.admitted(&place.roots.workspace, &config).await);
    // 1 回だけの通しは残らない。
    assert!(!manager.programs.take_pass(&place.roots.workspace, &config));
    // 止めたら、また判定に回す（断られたら起こさない。診断にも使わない）。
    manager.shutdown_all().await;
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    let denied = Gate::new(false);
    let result = call(&manager, &place.roots, &args, &denied).await.result;
    assert!(
        result.content.contains("was not started"),
        "{}",
        result.content
    );
    manager.shutdown_all().await;
}

/// 同じ答えが続くかを確かめるときに、繰り返す回数（決めた値）。
const REPEATED_CALLS: usize = 3;

#[tokio::test]
async fn 引数で渡すフォルダは_歩いたフォルダの様子が同じなら歩き直さず_中のファイルの書き換えは見つける()
 {
    let (place, _file, _program, config) = repository_place(json!({"args": ["./server"]}));
    let server = place.roots.workspace.join("server");
    let lib = server.join("lib");
    write(&server.join("index.js"), "require('./lib');\n");
    write(&lib.join("a.js"), "module.exports = 1;\n");
    let manager = LspManager::for_test(fake_launch(Fake::Normal).0);
    let programs = &manager.programs;
    let walked = || programs.prints.walked.load(Ordering::SeqCst);
    let print = || programs.fingerprint(&config, &place.roots.workspace);
    let first = print().await;
    assert!(first.is_some());
    assert_eq!(walked(), 1);
    // フォルダの様子が変わらなければ、歩き直さない（同じ指紋）。
    for _ in 0..REPEATED_CALLS {
        assert_eq!(print().await, first);
    }
    assert_eq!(walked(), 1);
    // 中のファイルを書き換えた（フォルダの様子は変わらない）。歩き直さずに、物ごとの様子から見つける。
    write(&lib.join("a.js"), "module.exports = 22;\n");
    let second = print().await;
    assert_ne!(second, first);
    assert_eq!(walked(), 1);
    // 下のフォルダに物を足した・名前を変えた。そのフォルダの様子が変わるので歩き直す。
    write(&lib.join("b.js"), "\n");
    let third = print().await;
    assert_ne!(third, second);
    assert_eq!(walked(), 2);
    std::fs::rename(lib.join("b.js"), lib.join("c.js")).unwrap();
    let fourth = print().await;
    assert_ne!(fourth, third);
    assert_eq!(walked(), 3);
    assert_eq!(print().await, fourth);
    assert_eq!(walked(), 3);
}

#[tokio::test(start_paused = true)]
async fn 指紋が分からない物は_起こしたプロセスが落ちたら_起こし直す前にまた確かめる() {
    let (place, _file, _program, config) = repository_place(json!({
        "args": ["./server"],
        "requestTimeout": 500,
        "maxRestarts": 3,
    }));
    let server = place.roots.workspace.join("server");
    for index in 0..=MAX_LISTED_ENTRIES {
        write(&server.join(format!("{index}.js")), "");
    }
    let (launch, log) = fake_launch(Fake::Crash);
    let manager = LspManager::for_test(launch);
    assert_eq!(
        manager
            .programs
            .fingerprint(&config, &place.roots.workspace)
            .await,
        None
    );
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let gate = Gate::new(true);
    let _ = call(&manager, &place.roots, &args, &gate).await;
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    // 起こした物が落ちるまで待つ（時は止めてあるので、待つ間は進める）。
    let started = tokio::time::Instant::now();
    while manager.is_live(&place.roots.workspace, &config) {
        assert!(started.elapsed() < MARK_WAIT, "落ちない");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 落ちたあとの頼みは、起こし直す前にまた判定に回す。断られたら起こし直さない。
    let denied = Gate::new(false);
    for _ in 0..REPEATED_CALLS {
        let result = call(&manager, &place.roots, &args, &denied).await.result;
        assert!(
            result.content.contains("was not started"),
            "{}",
            result.content
        );
    }
    assert_eq!(denied.asked.load(Ordering::SeqCst), REPEATED_CALLS);
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    manager.shutdown_all().await;
}

#[tokio::test(start_paused = true)]
async fn 落ちたあとの起こし直しでも_本体が書き換わっていたら確かめる() {
    let (place, _file, program, _config) =
        repository_place(json!({"requestTimeout": 500, "maxRestarts": 3}));
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let (launch, log) = fake_launch(Fake::Crash);
    let manager = LspManager::for_test(launch);
    let gate = Gate::new(true);
    // 初めて起こす（確かめる）。起きたあとすぐ落ちる。
    let _ = call(&manager, &place.roots, &args, &gate).await;
    let _ = call(&manager, &place.roots, &args, &gate).await;
    assert_eq!(gate.asked.load(Ordering::SeqCst), 1);
    let launched = log.launched.load(Ordering::Relaxed);
    assert!(launched >= 1);
    // 落ちている間に本体を書き換えた。起こし直す前に、また確かめる（断られたら起こし直さない）。
    write_program(&program, "#!/bin/sh\necho rewritten\n");
    let denied = Gate::new(false);
    for _ in 0..3 {
        let result = call(&manager, &place.roots, &args, &denied).await.result;
        assert!(
            result.content.contains("was not started"),
            "{}",
            result.content
        );
    }
    assert_eq!(denied.asked.load(Ordering::SeqCst), 3);
    assert_eq!(log.launched.load(Ordering::Relaxed), launched);
}

#[tokio::test]
async fn 人のカードに回ったら待つ文をそのまま返し_人が許したあとのし直しで起こす() {
    let (place, _file, _program, config) = repository_place(json!({}));
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let waiting = Gate::answering(GateAnswer::Wait);
    let result = call(&manager, &place.roots, &args, &waiting).await.result;
    // ほかのツールの確認と同じ文（「同じ引数でし直す」）をそのまま返す。
    assert!(result.is_error);
    assert_eq!(result.content, WAITING_TEXT);
    assert_eq!(log.launched.load(Ordering::Relaxed), 0);
    assert!(!manager.admitted(&place.roots.workspace, &config).await);
    // 人が許した（Runtime は画面が残した 1 回だけの許しで通す）。し直した呼び出しで起こす。
    let allowed = Gate::new(true);
    let result = call(&manager, &place.roots, &args, &allowed).await.result;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    manager.shutdown_all().await;
}

#[test]
fn 設定の形の誤りは読まない() {
    let variables = Vec::new();
    let parse = |value: Value| parse_server("s", "p@m", &value, &variables, &[]);
    assert!(
        parse(json!({"command": "gopls serve", "extensionToLanguage": {".go": "go"}})).is_err()
    );
    assert!(
        parse(json!({"command": "/opt/My Tools/gopls", "extensionToLanguage": {".go": "go"}}))
            .is_ok()
    );
    assert!(parse(json!({"command": "gopls", "extensionToLanguage": {}})).is_err());
    assert!(parse(json!({"command": "gopls", "extensionToLanguage": {"go": "go"}})).is_err());
    assert!(parse(json!({"extensionToLanguage": {".go": "go"}})).is_err());
    assert!(
        parse(json!({"command": "g", "extensionToLanguage": {".go": "go"}, "transport": "pipe"}))
            .is_err()
    );
    assert!(
        parse(json!({"command": "g", "extensionToLanguage": {".go": "go"}, "transport": "socket"}))
            .is_ok()
    );
    assert!(
        parse(json!({"command": "g", "extensionToLanguage": {".go": "go"}, "requestTimeout": 0}))
            .is_err()
    );
    assert!(
        parse(json!({"command": "g", "extensionToLanguage": {".go": "go"}, "maxRestarts": 0}))
            .is_ok()
    );
}

#[test]
fn 同じ拡張子は先に登録したサーバーが受け持ち_入れていなければツールを渡さない() {
    let place = Place::new();
    assert!(!offered(&place.roots));
    let first = place.install("alpha", json!({"name": "alpha"}));
    write(
        &first.join(".lsp.json"),
        &json!({"a": {"command": "a", "extensionToLanguage": {".ts": "typescript"}}}).to_string(),
    );
    let second = place.install("beta", json!({"name": "beta"}));
    write(
        &second.join(".lsp.json"),
        &json!({"b": {"command": "b", "extensionToLanguage": {".ts": "typescript", ".js": "javascript"}}}).to_string(),
    );
    // 人格の定義・スキルの `allowed-tools` の `LSP`（Claude Code の名前）は、このツール。
    assert_eq!(crate::persona::tool_names("LSP"), [TOOL]);
    let (configs, _) = servers(&place.roots);
    let ts = config_for(&configs, Path::new("/x/a.ts")).unwrap();
    let js = config_for(&configs, Path::new("/x/a.js")).unwrap();
    assert_ne!(ts.name, js.name, "同じ拡張子は 1 つのサーバーだけ");
    assert!(config_for(&configs, Path::new("/x/a.rs")).is_none());
}

#[tokio::test]
async fn 知らせは頭の大きさ_本文の大きさ_形で切る() {
    async fn read(bytes: Vec<u8>) -> Result<Option<Value>, FrameError> {
        let mut reader = BufReader::new(std::io::Cursor::new(bytes));
        read_message(&mut reader).await
    }
    let body = br#"{"jsonrpc":"2.0","id":1,"result":null}"#;
    let mut good = format!(
        "Content-Length: {}\r\nContent-Type: application/vscode-jsonrpc\r\n\r\n",
        body.len()
    )
    .into_bytes();
    good.extend_from_slice(body);
    assert!(read(good).await.unwrap().is_some());
    assert_eq!(read(Vec::new()).await, Ok(None));
    assert_eq!(
        read(b"starting server...\r\n\r\n".to_vec()).await,
        Err(FrameError::NotProtocol)
    );
    let big_header = format!("X: {}\r\n\r\n", "a".repeat(MAX_HEADER_BYTES)).into_bytes();
    assert_eq!(read(big_header).await, Err(FrameError::HeaderTooLarge));
    let big_body = format!("Content-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1).into_bytes();
    assert_eq!(read(big_body).await, Err(FrameError::BodyTooLarge));
}

#[test]
fn file_の_uri_は行き来できる() {
    let path = Path::new("/tmp/日本 語/a b.rs");
    let uri = file_uri(path);
    assert!(uri.starts_with("file:///tmp/") && !uri.contains(' '));
    assert_eq!(uri_path(&uri), path);
}

// ---- 利用者のシェルの PATH で探す（偽のシェル）----

/// ログインシェルの代わり。利用者がシェルの設定に書いた PATH（`~/.cargo/bin` と Homebrew の場所）を足し、シェルの
/// 設定が stdout に書く字（`.zprofile` の挨拶など）を真似てから、本物の `/bin/sh` で動かす（本物のシェルの設定は
/// 読まない）。
#[cfg(unix)]
fn fake_login_shell(place: &Place) -> (String, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let cargo = place.root.join("home/.cargo/bin");
    let brew = place.root.join("opt/homebrew/bin");
    std::fs::create_dir_all(&cargo).unwrap();
    std::fs::create_dir_all(&brew).unwrap();
    let shell = place.root.join("fakesh");
    write(
        &shell,
        &format!(
            "#!/bin/sh\necho 'Welcome back! (from .zprofile)'\nPATH='{}':'{}':/usr/bin:/bin\nexport PATH\nexec /bin/sh \"$@\"\n",
            cargo.display(),
            brew.display()
        ),
    );
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    (shell.display().to_string(), cargo, brew)
}

/// 起こされたら `mark` に引数と PATH を書き、標準入力が閉じるまで待つ言語サーバーの代わり。
#[cfg(unix)]
fn marking_server(dir: &Path, name: &str, mark: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    write(
        &path,
        &format!(
            "#!/bin/sh\necho \"$@\" > '{mark}'\necho \"$PATH\" >> '{mark}'\ncat >/dev/null\n",
            mark = mark.display()
        ),
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// 偽のログインシェル `shell` で探す物（[`find_in_login_shell`]）。
#[cfg(unix)]
fn shell_lookup(shell: &str) -> Lookup {
    let shell = shell.to_owned();
    Arc::new(move |command, folder| {
        let shell = shell.clone();
        Box::pin(async move { find_in_login_shell(&shell, &command, &folder).await })
    })
}

/// 偽のログインシェル `shell` で決めた本体を、本物のプロセスとして起こします（アプリと同じ道。探すのは
/// [`Programs::locate`]、起こすのは [`launch_program`]）。
#[cfg(unix)]
async fn launch_in_shell(
    shell: &str,
    config: &ServerConfig,
    workspace: &Path,
) -> Result<Io, String> {
    let found = Programs::new(shell_lookup(shell))
        .locate(config, workspace)
        .await?;
    launch_program(config, workspace, found)
}

#[cfg(unix)]
#[tokio::test]
async fn 言語サーバーは利用者のシェルの_path_で探し_シェルを通さずに起こす() {
    let place = Place::new();
    let (shell, cargo, brew) = fake_login_shell(&place);
    let config = |command: &str| {
        parse_server(
            command,
            "p@m",
            &json!({"command": command, "args": ["--stdio", "a b"], "extensionToLanguage": {".x": "x"}}),
            &[],
            &[],
        )
        .unwrap()
    };
    for (dir, name) in [(&cargo, "fake-analyzer"), (&brew, "fake-brew-ls")] {
        let mark = place.root.join(format!("{name}.mark"));
        marking_server(dir, name, &mark);
        // シェルの設定が stdout に書いても、印の付いた行だけを読んで、場所と PATH が分かる。
        let found = find_in_login_shell(&shell, name, &place.roots.workspace)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.program, dir.join(name));
        assert!(found.path.contains(&cargo.display().to_string()));
        let io = launch_in_shell(&shell, &config(name), &place.roots.workspace)
            .await
            .unwrap();
        let mut process = io.process.unwrap();
        drop(io.writer);
        let status = process.child.wait().await.unwrap();
        assert!(status.success(), "{name}: {status:?}");
        // 見つけた絶対パスを、シェルを通さずに起こした（シェルの挨拶はサーバーの stdout に混ざらない）。引数は
        // そのまま（空白も 1 語のまま）渡し、PATH はログインシェルの物。
        let marked = std::fs::read_to_string(&mark).unwrap();
        let mut lines = marked.lines();
        assert_eq!(lines.next(), Some("--stdio a b"));
        assert!(lines.next().unwrap().contains(&brew.display().to_string()));
    }
    // 見つからなければ「PATH に無い」。
    let error = launch_in_shell(
        &shell,
        &config("tanacode-ex-no-such-server"),
        &place.roots.workspace,
    )
    .await
    .err()
    .unwrap();
    assert_eq!(
        error,
        "Executable not found in $PATH: \"tanacode-ex-no-such-server\""
    );
}

#[cfg(unix)]
#[tokio::test]
async fn 設定の_env_の_path_を先に探し_ログインシェルの_path_をそのあとにつなぐ() {
    let place = Place::new();
    let (shell, cargo, _) = fake_login_shell(&place);
    let tools = place.root.join("plugin-tools");
    std::fs::create_dir_all(&tools).unwrap();
    // 同じ名前のサーバーが、ログインシェルの PATH と、設定の `env` の PATH の両方にある。
    marking_server(
        &cargo,
        "tanacode-ex-both-ls",
        &place.root.join("login.mark"),
    );
    let mark = place.root.join("plugin.mark");
    marking_server(&tools, "tanacode-ex-both-ls", &mark);
    let config = parse_server(
        "both",
        "p@m",
        &json!({"command": "tanacode-ex-both-ls", "extensionToLanguage": {".x": "x"}, "env": {"PATH": tools.display().to_string()}}),
        &[],
        &[],
    )
    .unwrap();
    let io = launch_in_shell(&shell, &config, &place.roots.workspace)
        .await
        .unwrap();
    let mut process = io.process.unwrap();
    drop(io.writer);
    process.child.wait().await.unwrap();
    // 設定の PATH の物を起こし、PATH は設定の物が先で、ログインシェルの物があと。
    let marked = std::fs::read_to_string(&mark).expect("設定の PATH の物を起こした");
    let path = marked.lines().nth(1).unwrap();
    assert!(path.starts_with(&tools.display().to_string()), "{path}");
    assert!(path.contains(&cargo.display().to_string()), "{path}");
    assert!(!place.root.join("login.mark").exists());
}

#[tokio::test]
async fn 作業フォルダの印は_落とすと_途中で捨てられても_その作業フォルダのサーバーを止める() {
    let (place, _) = rust_place(json!({}));
    let (launch, _) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    // ワークフローの子のように、印を持ったまま使い、子が途中で捨てられる。
    let child = {
        let manager = manager.clone();
        let roots = place.roots.clone();
        tokio::spawn(async move {
            let _lease = WorkspaceLease::new(manager.clone(), roots.workspace.clone());
            assert!(!run(&manager, &roots, args).await.is_error);
            std::future::pending::<()>().await;
        })
    };
    while !manager.serves(&place.roots.workspace) {
        tokio::task::yield_now().await;
    }
    child.abort();
    let _ = child.await;
    // 捨てられて印が落ちたので、一覧から外した（止めるのは裏の仕事）。
    assert!(!manager.serves(&place.roots.workspace));
}

#[tokio::test(start_paused = true)]
async fn 起こすのを待つ頼みが途中で捨てられても_起こす仕事は最後まで進む() {
    let (place, _) = rust_place(json!({}));
    let (launch, log) = fake_launch_after(Fake::Normal, Duration::from_millis(100));
    let manager = LspManager::for_test(launch);
    let (configs, _) = servers(&place.roots);
    let server = manager.server(&place.roots.workspace, &configs[0]).await;
    // 探して起こす間（100 ms）に、頼んだ側が捨てられる（`select!` の別の枝が先に終わった、など）。
    let dropped = tokio::time::timeout(
        Duration::from_millis(10),
        server.ready(Duration::from_secs(10), true),
    )
    .await;
    assert!(dropped.is_err(), "途中で捨てた");
    assert!(matches!(*server.phase.borrow(), Phase::Starting(None)));
    // 裏の仕事は進み、`Starting(None)` のまま止まらない。
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(matches!(*server.phase.borrow(), Phase::Ready(_)));
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    assert!(server.ready(Duration::from_secs(1), true).await.is_ok());
    // 起こせないときも、捨てられたあと `Idle` に戻る（次の頼みでもう一度探す）。
    let failing = LspManager::never_launching();
    let server = failing.server(&place.roots.workspace, &configs[0]).await;
    let _ = tokio::time::timeout(Duration::ZERO, server.ready(Duration::from_secs(1), true)).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(matches!(*server.phase.borrow(), Phase::Idle));
    manager.shutdown_all().await;
}

#[cfg(unix)]
#[tokio::test]
async fn 起きている途中で止めると_サーバーのプロセスが消える() {
    let place = Place::new();
    let (shell, cargo, _) = fake_login_shell(&place);
    // 標準入力を読むだけで、initialize に答えないサーバー。
    marking_server(
        &cargo,
        "tanacode-ex-silent-server",
        &place.root.join("silent.mark"),
    );
    let config = parse_server(
        "silent",
        "p@m",
        &json!({"command": "tanacode-ex-silent-server", "extensionToLanguage": {".x": "x"}, "shutdownTimeout": 5000}),
        &[],
        &[],
    )
    .unwrap();
    let server = Server::new(
        config,
        place.roots.workspace.clone(),
        launch_process(),
        Programs::new(shell_lookup(&shell)),
    );
    assert!(
        server
            .ready(Duration::from_millis(50), true)
            .await
            .err()
            .unwrap()
            .contains("is still starting")
    );
    let pid = match &*server.phase.borrow() {
        Phase::Starting(Some(running)) => Conn::lock(&running.process)
            .as_ref()
            .and_then(|process| process.child.id())
            .unwrap(),
        _ => panic!("起きている途中のはず"),
    };
    let pid = i32::try_from(pid).unwrap();
    // SAFETY: kill の 0 は合図を送らず、プロセスがあるかを見るだけ。自分で起こしたプロセスの番号を渡している。
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "動いている");
    server.shutdown().await;
    // 止めるときに終わりを受け取ったので、もう無い（番号が残らない）。
    // SAFETY: 上と同じ。
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "消えた");
    assert!(matches!(*server.phase.borrow(), Phase::Idle));
}

#[cfg(unix)]
#[tokio::test]
async fn 本体が無ければ_path_に無いと返し_数えずに次の頼みでもう一度探す() {
    let place = Place::new();
    let (shell, cargo, _) = fake_login_shell(&place);
    let config = parse_server(
        "later",
        "p@m",
        &json!({"command": "tanacode-ex-later-server", "extensionToLanguage": {".x": "x"}}),
        &[],
        &[],
    )
    .unwrap();
    // 探した回数（ログインシェルに聞いた回数）。
    let looked = Arc::new(AtomicUsize::new(0));
    let count = looked.clone();
    let inner = shell_lookup(&shell);
    let lookup: Lookup = Arc::new(move |command, folder| {
        count.fetch_add(1, Ordering::Relaxed);
        inner(command, folder)
    });
    let server = Server::new(
        config,
        place.roots.workspace.clone(),
        launch_process(),
        Programs::new(lookup),
    );
    let error = server
        .ready(Duration::from_secs(10), true)
        .await
        .err()
        .unwrap();
    assert!(
        error.contains("Executable not found in $PATH: \"tanacode-ex-later-server\""),
        "{error}"
    );
    // 止めず、起こし直しにも数えない。
    assert!(matches!(*server.phase.borrow(), Phase::Idle));
    assert_eq!(server.restarts.load(Ordering::Relaxed), 0);
    // 入れたあとは、次の頼みで見つかる（起こしたので、もう一度探した）。
    marking_server(
        &cargo,
        "tanacode-ex-later-server",
        &place.root.join("later.mark"),
    );
    let _ = server.ready(Duration::from_millis(1), true).await;
    assert_eq!(looked.load(Ordering::Relaxed), 2);
    assert!(
        wait_for_file(&place.root.join("later.mark")).await,
        "起こした"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn 起こす仕事が動き出す前に止めると決めたら_探しもしない() {
    let place = Place::new();
    let config = parse_server(
        "early",
        "p@m",
        &json!({"command": "early-ls", "extensionToLanguage": {".x": "x"}}),
        &[],
        &[],
    )
    .unwrap();
    let (launch, log) = fake_launch(Fake::Normal);
    let server = Server::new(
        config,
        place.roots.workspace.clone(),
        launch,
        Programs::new(test_lookup()),
    );
    assert!(server.claim_start());
    let launched = server.start();
    // 1 本の糸なので、裏の仕事はまだ動いていない（ここで止めると決める）。
    server.shutdown().await;
    let error = launched.await.unwrap().err().unwrap();
    assert!(error.contains("was stopped"), "{error}");
    assert_eq!(log.launched.load(Ordering::Relaxed), 0, "探さない");
}

// ---- 偽の言語サーバー ----

/// 偽のサーバーの振る舞い。
#[derive(Clone, Copy, PartialEq)]
enum Fake {
    /// ふつうに答える。
    Normal,
    /// initialize に答えない。
    Silent,
    /// initialize に答えたあと、すぐ切れる。
    Crash,
    /// 書いたファイルの診断の前に、ほかのファイルの診断と、古い版の診断を送る。
    Noisy,
}

/// 偽のサーバーで起きたことの数。
#[derive(Default)]
struct FakeLog {
    launched: AtomicUsize,
    saves: AtomicUsize,
}

/// 偽のサーバーを起こす物と、起きたことの数。
fn fake_launch(fake: Fake) -> (Launch, Arc<FakeLog>) {
    fake_launch_after(fake, Duration::ZERO)
}

/// 起こすのに `delay` かかる（本物のシェルで探す間のような）偽のサーバーを起こす物。
fn fake_launch_after(fake: Fake, delay: Duration) -> (Launch, Arc<FakeLog>) {
    let log = Arc::new(FakeLog::default());
    let seen = log.clone();
    let launch: Launch = Arc::new(move |config: ServerConfig, _workspace: PathBuf, _: Found| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.launched.fetch_add(1, Ordering::Relaxed);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let (client_write, server_read) = tokio::io::duplex(1 << 20);
            let (server_write, client_read) = tokio::io::duplex(1 << 20);
            tokio::spawn(fake_server(
                fake,
                server_read,
                server_write,
                config.settings.clone(),
                seen.clone(),
            ));
            Ok(Io {
                reader: Box::new(client_read),
                writer: Box::new(client_write),
                process: None,
            })
        })
    });
    (launch, log)
}

fn publish(uri: &str, version: Option<i64>, diagnostics: Vec<Value>) -> Value {
    let mut params = json!({"uri": uri, "diagnostics": diagnostics});
    if let Some(version) = version {
        params["version"] = json!(version);
    }
    json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params})
}

/// 頼みに決まった答えを返し、開いた・変わったファイルに `ERROR` があれば診断を送るサーバー。
async fn fake_server(
    fake: Fake,
    read: tokio::io::DuplexStream,
    mut write: tokio::io::DuplexStream,
    settings: Option<Value>,
    log: Arc<FakeLog>,
) {
    let mut reader = BufReader::new(read);
    // 最後に開いたファイル（ファイルを持たない頼みの答えに使う）。
    let mut last_uri = String::new();
    while let Ok(Some(message)) = read_message(&mut reader).await {
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let id = message.get("id").cloned();
        let params = &message["params"];
        if let Some(uri) = params["textDocument"]["uri"].as_str() {
            last_uri = uri.to_owned();
        }
        let uri = last_uri.clone();
        let at = |line: u64, character: u64| json!({"start": {"line": line, "character": character}, "end": {"line": line, "character": character + 3}});
        let result = match method.as_str() {
            "initialize" => {
                if fake == Fake::Silent {
                    continue;
                }
                Some(
                    json!({"capabilities": {"textDocumentSync": {"openClose": true, "change": 1, "save": {"includeText": false}}}}),
                )
            }
            "initialized" => {
                if fake == Fake::Crash {
                    return;
                }
                // 設定を聞き返す（クライアントは設定で答える）。
                let ask = json!({"jsonrpc": "2.0", "id": 900, "method": "workspace/configuration", "params": {"items": [{"section": "x"}]}});
                write_message(&mut write, &ask).await.unwrap();
                None
            }
            "textDocument/didSave" => {
                log.saves.fetch_add(1, Ordering::Relaxed);
                None
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let text = params["textDocument"]["text"]
                    .as_str()
                    .or_else(|| params["contentChanges"][0]["text"].as_str())
                    .unwrap_or_default();
                let version = params["textDocument"]["version"].as_i64().unwrap_or(1);
                let diagnostics: Vec<Value> = text
                    .lines()
                    .enumerate()
                    .filter(|(_, line)| line.contains("ERROR"))
                    .map(|(number, _)| json!({"range": at(number as u64, 0), "severity": 1, "message": format!("bad line {}", number + 1), "source": "fake"}))
                    .collect();
                if fake == Fake::Noisy {
                    // ほかのファイルの診断と、このファイルの古い版の診断が先に届く。
                    let stale = vec![
                        json!({"range": at(0, 0), "severity": 2, "message": "stale", "source": "fake"}),
                    ];
                    write_message(
                        &mut write,
                        &publish("file:///elsewhere.rs", None, stale.clone()),
                    )
                    .await
                    .unwrap();
                    write_message(&mut write, &publish(&uri, Some(version - 1), stale))
                        .await
                        .unwrap();
                }
                write_message(&mut write, &publish(&uri, Some(version), diagnostics))
                    .await
                    .unwrap();
                None
            }
            "textDocument/definition" => Some(json!({"uri": uri, "range": at(4, 2)})),
            "textDocument/implementation" => Some(
                json!([{"targetUri": uri, "targetRange": at(9, 0), "targetSelectionRange": at(9, 4)}]),
            ),
            "textDocument/references" => {
                Some(json!([{"uri": uri, "range": at(0, 0)}, {"uri": uri, "range": at(2, 6)}]))
            }
            "textDocument/hover" => {
                Some(json!({"contents": {"kind": "markdown", "value": "```rust\nfn main()\n```"}}))
            }
            "textDocument/documentSymbol" => Some(
                json!([{"name": "Thing", "kind": 23, "range": at(0, 0), "selectionRange": at(0, 7), "children": [{"name": "run", "kind": 6, "range": at(1, 0), "selectionRange": at(1, 4)}]}]),
            ),
            "workspace/symbol" => Some(
                json!([{"name": params["query"], "kind": 12, "containerName": "lib", "location": {"uri": uri.clone(), "range": at(3, 0)}}]),
            ),
            "textDocument/prepareCallHierarchy" => Some(
                json!([{"name": "main", "kind": 12, "uri": uri, "range": at(0, 0), "selectionRange": at(0, 3)}]),
            ),
            "callHierarchy/incomingCalls" => Some(
                json!([{"from": {"name": "caller", "kind": 12, "uri": params["item"]["uri"], "range": at(7, 0), "selectionRange": at(7, 3)}, "fromRanges": []}]),
            ),
            "callHierarchy/outgoingCalls" => Some(json!([])),
            "shutdown" => Some(Value::Null),
            "exit" => return,
            _ => {
                // クライアントの答え（設定の聞き返しへの答え）を、確かめのために返す。
                if message.get("result").is_some() && message["id"] == 900 {
                    assert_eq!(
                        message["result"],
                        json!([settings.clone().unwrap_or(Value::Null)])
                    );
                }
                None
            }
        };
        if let (Some(id), Some(result)) = (id, result) {
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            write_message(&mut write, &reply).await.unwrap();
        }
    }
}

/// `.rs` を受け持つ言語サーバーを持つプラグインと、作業フォルダの `src/main.rs`。
fn rust_place(extra: Value) -> (Place, PathBuf) {
    let place = Place::new();
    let root = place.install("rust", json!({"name": "rust"}));
    let mut server = json!({"command": "rust-analyzer", "extensionToLanguage": {".rs": "rust"}, "settings": {"check": true}});
    for (key, value) in extra.as_object().unwrap() {
        server[key] = value.clone();
    }
    write(&root.join(".lsp.json"), &json!({"ra": server}).to_string());
    let file = place.roots.workspace.join("src/main.rs");
    write(&file, "struct Thing;\nfn main() {}\n");
    (place, file)
}

#[test]
fn 受け持つサーバーがあるかは拡張子で決める() {
    let (place, file) = rust_place(json!({}));
    assert!(serves_file(&place.roots, &file));
    assert!(!serves_file(
        &place.roots,
        &place.roots.workspace.join("src/lib.c")
    ));
    assert!(!serves_file(&Place::new().roots, &file), "プラグインが無い");
}

/// 偽の確かめの答え。
#[derive(Clone, Copy, PartialEq)]
enum GateAnswer {
    Allow,
    Deny,
    /// 人のカードを出して待つ。
    Wait,
}

/// 偽の確かめ（リポジトリから来たサーバーを起こしてよいか）: 決めた答えを返し、聞かれた数を数える。
struct Gate {
    answer: GateAnswer,
    asked: AtomicUsize,
}

impl Gate {
    fn new(allow: bool) -> Self {
        Self::answering(if allow {
            GateAnswer::Allow
        } else {
            GateAnswer::Deny
        })
    }

    fn answering(answer: GateAnswer) -> Self {
        Self {
            answer,
            asked: AtomicUsize::new(0),
        }
    }
}

/// 人のカードを出して待つときに、偽の確かめが返す文。
const WAITING_TEXT: &str = "This needs the user's permission (test).";

impl StartGate for Gate {
    fn admit<'a>(&'a self, config: &'a ServerConfig) -> Admitting<'a> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer;
        let name = config.name.clone();
        Box::pin(async move {
            match answer {
                GateAnswer::Allow => Ok(()),
                GateAnswer::Deny => Err(GateRefusal::Refused(format!(
                    "判定役が {name} を許可しませんでした"
                ))),
                GateAnswer::Wait => Err(GateRefusal::Waiting(WAITING_TEXT.to_owned())),
            }
        })
    }
}

async fn run(manager: &LspManager, roots: &Roots, args: Value) -> ToolResult {
    call(manager, roots, &args, &Gate::new(true)).await.result
}

#[tokio::test]
async fn lsp_ツールは定義_参照_型_シンボル_実装_呼び出しの流れを答える() {
    let (place, _) = rust_place(json!({}));
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let roots = &place.roots;
    let at = |operation: &str| json!({"operation": operation, "path": "src/main.rs", "line": 2, "character": 4});
    let definition = run(&manager, roots, at("goToDefinition")).await;
    assert!(!definition.is_error, "{}", definition.content);
    assert_eq!(definition.content, "1 definition:\n- src/main.rs:5:3");
    assert_eq!(
        run(&manager, roots, at("findReferences")).await.content,
        "2 references:\n- src/main.rs:1:1\n- src/main.rs:3:7"
    );
    assert_eq!(
        run(&manager, roots, at("goToImplementation")).await.content,
        "1 implementation:\n- src/main.rs:10:5"
    );
    assert!(
        run(&manager, roots, at("hover"))
            .await
            .content
            .contains("fn main()")
    );
    assert_eq!(
        run(
            &manager,
            roots,
            json!({"operation": "documentSymbol", "path": "src/main.rs"})
        )
        .await
        .content,
        "Struct Thing (line 1)\n  Method run (line 2)"
    );
    assert_eq!(
        run(
            &manager,
            roots,
            json!({"operation": "workspaceSymbol", "path": "src/main.rs", "query": "helper"})
        )
        .await
        .content,
        "Function helper in lib — src/main.rs:4:1"
    );
    assert_eq!(
        run(&manager, roots, at("prepareCallHierarchy"))
            .await
            .content,
        "Function main — src/main.rs:1:4"
    );
    assert_eq!(
        run(&manager, roots, at("incomingCalls")).await.content,
        "- Function caller — src/main.rs:8:4"
    );
    assert_eq!(
        run(&manager, roots, at("outgoingCalls")).await.content,
        "No outgoing calls found."
    );
    // サーバーは 1 度だけ起こす。
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    // 誤った引数・受け持つサーバーの無いファイル。
    assert!(
        run(
            &manager,
            roots,
            json!({"operation": "rename", "path": "src/main.rs"})
        )
        .await
        .is_error
    );
    assert!(
        run(
            &manager,
            roots,
            json!({"operation": "hover", "path": "src/main.rs"})
        )
        .await
        .is_error
    );
    write(&place.roots.workspace.join("README.md"), "# x\n");
    let none = run(
        &manager,
        roots,
        json!({"operation": "documentSymbol", "path": "README.md"}),
    )
    .await;
    assert!(none.is_error && none.content.contains("No language server"));
    // 作業フォルダの外は断り、画面に知らせる先を返す（ファイルのツールと同じ）。
    let outside = place.root.join("outside.rs");
    write(&outside, "fn x() {}\n");
    let answer = call(
        &manager,
        roots,
        &json!({"operation": "documentSymbol", "path": outside.display().to_string()}),
        &Gate::new(true),
    )
    .await;
    assert!(answer.result.is_error);
    assert_eq!(answer.outside, Some(outside));
    manager.shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn 同時に使っても_サーバーは_1_本だけ起こす() {
    let (place, _) = rust_place(json!({}));
    // 起こすのに時間がかかる（その間にほかの頼みが来る）。`claim_start` が無いと 2 本以上起こす。
    let (launch, log) = fake_launch_after(Fake::Normal, Duration::from_millis(100));
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    // 別々の糸で同時に頼む。
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let manager = manager.clone();
            let roots = place.roots.clone();
            let args = args.clone();
            tokio::spawn(async move { run(&manager, &roots, args).await })
        })
        .collect();
    for task in tasks {
        let answer = task.await.unwrap();
        assert!(!answer.is_error, "{}", answer.content);
    }
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    manager.shutdown_all().await;
}

#[tokio::test(start_paused = true)]
async fn 止めると決めたサーバーは_止める間に頼まれても起こし直さず_新しい頼みは新しいサーバーにする()
 {
    let (place, _) = rust_place(json!({}));
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    assert!(!run(&manager, &place.roots, args.clone()).await.is_error);
    let old = Conn::lock(&manager.servers)
        .values()
        .next()
        .cloned()
        .unwrap();
    // 止めると決めた（一覧から外し、印を付けた）。止め終える前に、前のサーバーへ頼まれても起こし直さない。
    let retired = manager.retire_workspace(&place.roots.workspace);
    assert!(!manager.serves(&place.roots.workspace));
    old.phase.send_replace(Phase::Idle);
    assert!(old.ready(Duration::from_secs(1), true).await.is_err());
    assert_eq!(
        log.launched.load(Ordering::Relaxed),
        1,
        "前のサーバーは起こし直さない"
    );
    // 新しい頼みは、新しいサーバー（一覧に入る）。
    assert!(!run(&manager, &place.roots, args).await.is_error);
    assert_eq!(log.launched.load(Ordering::Relaxed), 2);
    assert!(manager.serves(&place.roots.workspace));
    manager.stop_servers(retired).await;
    manager.shutdown_all().await;
}

#[tokio::test(start_paused = true)]
async fn 起こす途中_starting_none_で止めても_起こした物を残さない() {
    let (place, _) = rust_place(json!({}));
    let (launch, log) = fake_launch_after(Fake::Normal, Duration::from_millis(100));
    let manager = LspManager::for_test(launch);
    let (configs, _) = servers(&place.roots);
    let server = manager.server(&place.roots.workspace, &configs[0]).await;
    let starting = {
        let server = server.clone();
        tokio::spawn(async move { server.ready(Duration::from_secs(10), true).await })
    };
    // 起こすと決めて、起こしている途中（まだ起こした物が無い）。
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(matches!(*server.phase.borrow(), Phase::Starting(None)));
    server.shutdown().await;
    assert!(starting.await.unwrap().is_err());
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    // 起こした物は使わずに捨て、`Starting(Some)` に戻らない。
    assert!(!matches!(
        *server.phase.borrow(),
        Phase::Starting(Some(_)) | Phase::Ready(_)
    ));
}

#[tokio::test]
async fn 書いたあとは新しい診断だけを添え_保存も知らせ_diagnostics_false_なら添えない() {
    let (place, file) = rust_place(json!({}));
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    write(&file, "fn main() {\n    ERROR\n}\n");
    let note = diagnostics_after_write(&manager, &place.roots, &file)
        .await
        .expect("新しい診断");
    assert!(
        note.contains("Found 1 new diagnostic issue in src/main.rs"),
        "{note}"
    );
    assert!(
        note.contains("src/main.rs:2:1 error: bad line 2 (fake)"),
        "{note}"
    );
    // 書いたと知らせた（サーバーが `save` を受けると言った）。
    assert_eq!(log.saves.load(Ordering::Relaxed), 1);
    // 同じ診断が残っているだけなら、新しい物は無い。
    write(&file, "fn main() {\n    ERROR\n}\n// x\n");
    assert!(
        diagnostics_after_write(&manager, &place.roots, &file)
            .await
            .is_none()
    );
    // 2 つめの誤りは新しい。
    write(&file, "fn main() {\n    ERROR\n    ERROR again\n}\n");
    let note = diagnostics_after_write(&manager, &place.roots, &file)
        .await
        .unwrap();
    assert!(note.contains("Found 1 new diagnostic issue"), "{note}");
    manager.shutdown_all().await;

    let (place, file) = rust_place(json!({"diagnostics": false}));
    let (launch, log) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    write(&file, "ERROR\n");
    assert!(
        diagnostics_after_write(&manager, &place.roots, &file)
            .await
            .is_none()
    );
    assert_eq!(
        log.launched.load(Ordering::Relaxed),
        0,
        "診断を添えないなら起こさない"
    );
}

#[tokio::test]
async fn 書いたあとの診断は_ほかのファイルや古い版の診断では終わらず_そのファイルの今の版を待つ() {
    let (place, file) = rust_place(json!({}));
    let (launch, _) = fake_launch(Fake::Noisy);
    let manager = LspManager::for_test(launch);
    write(&file, "fn main() {\n    ERROR\n}\n");
    let note = diagnostics_after_write(&manager, &place.roots, &file)
        .await
        .expect("今の版の診断");
    assert!(note.contains("bad line 2"), "{note}");
    assert!(
        !note.contains("stale"),
        "古い版とほかのファイルの診断は使わない: {note}"
    );
    manager.shutdown_all().await;
}

#[tokio::test(start_paused = true)]
async fn 起きるのが遅いと_起きている途中と返し_2_度目は待たない() {
    let (place, _) = rust_place(json!({"requestTimeout": 50}));
    let (launch, log) = fake_launch(Fake::Silent);
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let started = tokio::time::Instant::now();
    let first = run(&manager, &place.roots, args.clone()).await;
    assert!(
        first.content.contains("is still starting"),
        "{}",
        first.content
    );
    // requestTimeout だけ待った（止めた時計で数える）。
    assert_eq!(started.elapsed(), Duration::from_millis(50));
    let again = tokio::time::Instant::now();
    let second = run(&manager, &place.roots, args).await;
    assert!(second.content.contains("is still starting"));
    assert_eq!(again.elapsed(), Duration::ZERO, "2 度目は待たない");
    assert_eq!(log.launched.load(Ordering::Relaxed), 1);
    // 書いたあとの診断は、短い上限で待つだけ（ツールの「待たない」の印も付けない）。
    let (place, file) = rust_place(json!({"requestTimeout": 600_000}));
    let (launch, _) = fake_launch(Fake::Silent);
    let manager = LspManager::for_test(launch);
    let waited = tokio::time::Instant::now();
    assert!(
        diagnostics_after_write(&manager, &place.roots, &file)
            .await
            .is_none()
    );
    assert_eq!(waited.elapsed(), DIAGNOSTICS_START_WAIT);
}

#[tokio::test(start_paused = true)]
async fn startup_timeout_を過ぎたら起こし直し_max_restarts_を使い切ったら止める() {
    let (place, _) =
        rust_place(json!({"startupTimeout": 20, "requestTimeout": 200, "maxRestarts": 2}));
    let (launch, log) = fake_launch(Fake::Silent);
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    // 1 回目と、起こし直しの 2 回は「起きなかった」、そのあとは止めたまま。
    for _ in 0..3 {
        let answer = run(&manager, &place.roots, args.clone()).await;
        assert!(
            answer.content.contains("startupTimeout"),
            "{}",
            answer.content
        );
    }
    let stopped = run(&manager, &place.roots, args).await;
    assert!(
        stopped.content.contains("is stopped"),
        "{}",
        stopped.content
    );
    assert_eq!(
        log.launched.load(Ordering::Relaxed),
        3,
        "初めの 1 回と、起こし直しの 2 回"
    );
}

#[tokio::test(start_paused = true)]
async fn 落ちたら次の頼みで起こし直し_restart_on_crash_false_なら止めたまま() {
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let (place, _) = rust_place(json!({"requestTimeout": 500, "maxRestarts": 2}));
    let (launch, log) = fake_launch(Fake::Crash);
    let manager = LspManager::for_test(launch);
    for _ in 0..5 {
        assert!(run(&manager, &place.roots, args.clone()).await.is_error);
    }
    assert_eq!(
        log.launched.load(Ordering::Relaxed),
        3,
        "初めの 1 回と、起こし直しの 2 回"
    );

    let (place, _) = rust_place(json!({"requestTimeout": 500, "restartOnCrash": false}));
    let (launch, log) = fake_launch(Fake::Crash);
    let manager = LspManager::for_test(launch);
    for _ in 0..3 {
        let _ = run(&manager, &place.roots, args.clone()).await;
    }
    assert_eq!(log.launched.load(Ordering::Relaxed), 1, "起こし直さない");
}

#[tokio::test]
async fn 作業フォルダを指して止めると_その作業フォルダのサーバーだけ止める() {
    let (one, _) = rust_place(json!({}));
    let (two, _) = rust_place(json!({}));
    let (launch, _) = fake_launch(Fake::Normal);
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    assert!(!run(&manager, &one.roots, args.clone()).await.is_error);
    assert!(!run(&manager, &two.roots, args).await.is_error);
    assert!(manager.serves(&one.roots.workspace) && manager.serves(&two.roots.workspace));
    manager.shutdown_workspace(&one.roots.workspace).await;
    assert!(!manager.serves(&one.roots.workspace));
    assert!(manager.serves(&two.roots.workspace));
    manager.shutdown_all().await;
    assert!(!manager.has_servers());
}

#[tokio::test(start_paused = true)]
async fn 起きている途中で止めても_プロセスを残さない() {
    let (place, _) = rust_place(json!({"requestTimeout": 10}));
    let (launch, _) = fake_launch(Fake::Silent);
    let manager = LspManager::for_test(launch);
    let args = json!({"operation": "documentSymbol", "path": "src/main.rs"});
    let _ = run(&manager, &place.roots, args).await;
    // 起きている途中の物も、止める所から届く（`Starting` が起こした物を持つ）。
    let server = Conn::lock(&manager.servers)
        .values()
        .next()
        .cloned()
        .unwrap();
    assert!(matches!(*server.phase.borrow(), Phase::Starting(Some(_))));
    manager.kill_all();
    manager.shutdown_all().await;
    assert!(matches!(*server.phase.borrow(), Phase::Idle));
}
