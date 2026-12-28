//! Claude Code CLI のアダプター。Claude のサブスクリプション（Pro / Max など）で Claude を動かすためのものです。
//!
//! 利用者が自分で入れてログインした `claude` を、手を加えずにそのまま起動します。
//! tanacode-ex はログイン情報（トークンやキー）を預からず、読まず、渡しもしません。
//! どのログインを使うかは CLI が自分で決めます。接続に Claude Code の設定フォルダがあれば、
//! それを `CLAUDE_CONFIG_DIR` で渡し、フォルダごとに分かれたログインを使わせます（複数のサブスクリプションの使い分け）。
//!
//! Claude Code は自分でエージェントのループを回すので、ほかの Provider と違い、1 回の依頼を丸ごと任せます。
//! 読み書きとコマンドは、Claude Code の組み込みのツールを使わせ（`builtin_tools`）、動かす前に必ず tanacode-ex の確認を
//! 通します（`cli_mcp`）。組み込みに無いツールは、tanacode-ex の Tool Registry から手元の MCP サーバー（`mcp_server`）で
//! 渡し、共通 Runtime が確認して実行します。ほかの組み込みのツールは止めます（`--tools`）。
//!
//! CLI とのやり取りは、公開されている引数と `stream-json` の出力だけを使います。

use super::{
    CliStatus, Connection, ContextReport, OwnLoop, STEER_SETTLE,
    builtin_tools::{self, Cli, Offer},
    claude_live,
    cli::{
        PROBE_TIMEOUT, base_command, compose, create_private_dir, find_with_login_shell, keep_tail,
        shell_quote, write_private,
    },
    cli_mcp, mcp_server,
};
use crate::{
    aside::{Aside, AsideKind, Seen},
    handover::Cause,
    runtime::{Handover, MAX_STEPS, Message, ToolCall, ToolRequest, UiEvent},
    shell_path, tools, usage_limit,
};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    collections::HashSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// モデルを指定せず、CLI の既定のモデルに任せる選択肢。
pub(super) const DEFAULT_MODEL: &str = "default";
/// 選べるモデル。CLI が受け付ける別名で、実際のモデルは CLI とアカウントが決めます。
const MODELS: [&str; 5] = [DEFAULT_MODEL, "opus", "sonnet", "haiku", "fable"];
/// Claude Code 内蔵のツールのうち、使わせるもの（Web 検索）。
const BUILTIN_SEARCH: &str = "WebSearch";
/// Claude Code 内蔵の、前もって見せていない MCP のツールを探して読み込むツール（CLI の側の MCP サーバーも使うときだけ）。
const TOOL_SEARCH: &str = "ToolSearch";
/// CLI に渡す設定（`--settings`。同じ鍵だけを、この起動の間だけ上書きする）。出力のスタイルを Default にする
/// （tanacode-ex が `output_styles` で入れるので、CLI のスタイルと二重にしない）。管理者の設定の `outputStyle` と
/// プラグインの `force-for-plugin` はこれより強いので、そのときは tanacode-ex の側が足さない
/// （`provider::cli_keeps_forced_output_style`）。
const CLI_SETTINGS: &str = r#"{"outputStyle":"default"}"#;
/// 会話に残すツールの名前の長さの上限（各社の API が受け取る長さのうち、いちばん短い物）。
const MAX_HISTORY_NAME_CHARS: usize = 64;
/// 利用者の確認待ちで止まっている間も、CLI がツールの呼び出しを打ち切らないようにする時間（ミリ秒）。
pub(super) const TOOL_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
const LOGIN_HINT: &str =
    "設定の「接続」で、この接続の「ログイン」を押してログインしてから、もう一度送信してください。";
/// Claude Code の設定フォルダを指す環境変数。
const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";

/// ログインシェルまで使って探した結果。`None` はまだ探していない、`Some(None)` は見つからなかった。
static DETECTED: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

fn file_name() -> &'static str {
    if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    }
}

/// 設定で指定された CLI の場所。
fn configured() -> Option<PathBuf> {
    let path = crate::settings::load().claude_path;
    let path = path.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// PATH と、インストーラーが置く決まった場所から探します（プロセスは起動しません）。
///
/// `user_path` はユーザーのシェルの PATH。これまで見つかっていた CLI が変わらないよう、決まった場所の後に探します。
fn quick_find(user_path: Option<&OsStr>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".claude/local"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.extend(user_path.into_iter().flat_map(std::env::split_paths));
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(file_name()))
        .find(|path| path.is_file())
}

/// いま分かっている CLI の場所。設定があればそれだけを見て、無ければ探した結果か、手早く探した結果を返します。
pub(super) fn cached_cli() -> Option<PathBuf> {
    if let Some(path) = configured() {
        return path.is_file().then_some(path);
    }
    let detected = DETECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match detected {
        Some(found) => found,
        // 画面のスレッドからも呼ばれるため、PATH を取得し終えるのは待たない。
        None => quick_find(shell_path::ready_path()),
    }
}

/// CLI を探し直します。Finder から起動したアプリの PATH は最小限なので、見つからなければ
/// 利用者のログインシェルにも聞きます。
pub(super) async fn detect_cli() -> Option<PathBuf> {
    if let Some(path) = configured() {
        return path.is_file().then_some(path);
    }
    let found = match quick_find(shell_path::user_path()) {
        Some(path) => Some(path),
        None => find_with_login_shell("claude").await,
    };
    *DETECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(found.clone());
    found
}

fn not_found() -> anyhow::Error {
    let message = match configured() {
        Some(path) => format!(
            "設定された場所に Claude Code CLI がありません: {}",
            path.display()
        ),
        None => "Claude Code CLI（claude）が見つかりません。インストールしてログインするか、接続の設定で CLI の場所を指定してください。".to_owned(),
    };
    super::refused(Cause::Elsewhere, message)
}

async fn resolve(connection: &Connection) -> Result<PathBuf> {
    match &connection.cli {
        Some(cli) => Ok(cli.clone()),
        None => detect_cli().await.ok_or_else(not_found),
    }
}

pub(super) async fn list_models(connection: &Connection) -> Result<Vec<String>> {
    resolve(connection).await?;
    Ok(MODELS.iter().map(|model| (*model).to_owned()).collect())
}

/// Claude Code の CLI に、利用者の環境の値によらず、いつも渡す環境変数。
/// - `ENABLE_TOOL_SEARCH=false`: CLI は `--tools` で内蔵のツールを絞るので、CLI の探すツールが無い。探して読む形に
///   なると、tanacode の MCP で渡したツール（MCP のツールを含む）に届かなくなるので、いつも全部を前もって見せる。
///   CLI の側の MCP サーバーも使うとき（`Connection::cli_mcp`）は、探すツールも渡すので付けない（`Job::command_with`）。
const CLAUDE_CLI_FIXED_ENV: [(&str, &str); 1] = [(TOOL_SEARCH_ENV, "false")];
/// ツールを名前だけ見せて探させるかを決める環境変数。
const TOOL_SEARCH_ENV: &str = "ENABLE_TOOL_SEARCH";

/// Claude Code の CLI に、利用者が決めていなければ渡す環境変数。認証にかかわる変数には触れない。
/// - `CLAUDE_CODE_DISABLE_FILE_MENTIONS=1`: 依頼の文や引き継いだ記録にある `@パス` を、CLI が勝手にファイルとして
///   読み込まないようにする。
/// - `MAX_MCP_OUTPUT_TOKENS=50000`: 大きなファイルを読んだ結果が、CLI 側で切られにくいようにする。
const CLAUDE_CLI_DEFAULT_ENV: [(&str, &str); 2] = [
    ("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1"),
    ("MAX_MCP_OUTPUT_TOKENS", "50000"),
];

/// CLI を起こすときに付ける環境変数。`user` は利用者の環境（名前から値。テストでは作り物を渡し、本物の環境変数は
/// 書き換えない）。利用者が決めていない既定（`CLAUDE_CLI_DEFAULT_ENV`）と、利用者の値によらず付ける物
/// （`CLAUDE_CLI_FIXED_ENV`）を返します。
fn cli_env(user: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Vec<(&'static str, &'static str)> {
    CLAUDE_CLI_DEFAULT_ENV
        .into_iter()
        .filter(|(name, _)| user(name).is_none())
        .chain(CLAUDE_CLI_FIXED_ENV)
        .collect()
}

/// Claude の API に直接つなぐときの、頼み 1 回の大きさの上限。2026-12-22 に読んだ。Claude Code の文書のエラーの頁
/// （<https://code.claude.com/docs/en/errors>）は 32 MB と書くので、食い違う物は大きいほうにする。
/// <https://platform.claude.com/docs/en/api/overview#request-size-limits>
const DIRECT_REQUEST_BYTES: u64 = 128 * 1024 * 1024;
/// CLI のつなぐ先を切り替える環境変数と、その先の頼み 1 回の大きさの上限（上と同じ頁の、同じ項の注。Vertex は
/// <https://platform.claude.com/docs/en/build-with-claude/claude-on-vertex-ai> も 30 MB と書く。2026-12-22 に読んだ）。
/// 変数の名前は <https://code.claude.com/docs/en/env-vars>。`MANTLE` は Bedrock の別の入り口。
const PLATFORM_REQUEST_BYTES: [(&str, u64); 3] = [
    ("CLAUDE_CODE_USE_BEDROCK", 20 * 1024 * 1024),
    ("CLAUDE_CODE_USE_MANTLE", 20 * 1024 * 1024),
    ("CLAUDE_CODE_USE_VERTEX", 30 * 1024 * 1024),
];

/// この接続の CLI が `workspace` で送る頼み 1 回の、大きさの上限。Bedrock・Vertex と分かるときだけその値で、分からなければ
/// 直接の API の値です。
pub(super) fn request_limit(connection: &Connection, workspace: &Path) -> u64 {
    // テストのビルドでは、本物の環境変数も、ワークスペースの外の設定も見ない（`Roots::system` も同じ）。
    let user = |name: &str| std::env::var(name).ok().filter(|_| !cfg!(test));
    let roots = crate::claude_settings::Roots::system();
    let dir = connection.claude_dir.as_deref().unwrap_or(Path::new(""));
    let user_dir = roots.user_dir(&dir.to_string_lossy());
    let settings: Vec<Value> = crate::claude_settings::loaded_files(
        workspace,
        user_dir.as_deref(),
        roots.managed.as_deref(),
    )
    .into_iter()
    .filter_map(|file| serde_json::from_slice(&std::fs::read(file.path).ok()?).ok())
    .collect();
    platform_limit(&settings, &user)
}

/// 設定（強い順）の `env` と利用者の環境から、つなぐ先の上限を決めます。設定の `env` は環境より強く、空の値は「決めて
/// いない」と同じです（Claude Code の文書のとおり）。2 つの先が入りなら、どちらかは分からないので大きいほうにします。
fn platform_limit(settings: &[Value], user: &dyn Fn(&str) -> Option<String>) -> u64 {
    let on = |name: &str| {
        let value = settings
            .iter()
            .find_map(|file| match &file["env"][name] {
                Value::Null => None,
                Value::String(text) => Some(text.clone()),
                other => Some(other.to_string()),
            })
            .or_else(|| user(name));
        value.is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    };
    PLATFORM_REQUEST_BYTES
        .iter()
        .filter(|(name, _)| on(name))
        .map(|(_, bytes)| *bytes)
        .max()
        .unwrap_or(DIRECT_REQUEST_BYTES)
}

/// 接続の設定フォルダを渡します（`None` なら環境のまま）。フォルダがまだ無ければ作ります（自分だけが読み書きできる）。
fn with_config_dir(command: &mut tokio::process::Command, dir: Option<&Path>) {
    if let Some(dir) = dir {
        if !dir.exists() {
            let _ = create_private_dir(dir);
        }
        command.env(CONFIG_DIR_VAR, dir);
    }
}

/// ログインするコマンド。ターミナルのシェルに打ち込むので、パスはシェルの引用符で囲みます。
pub(super) fn login_command(dir: Option<&Path>) -> String {
    let cli = cached_cli()
        .map(|path| shell_quote(&path.to_string_lossy()))
        .unwrap_or_else(|| "claude".to_owned());
    match dir {
        Some(dir) => {
            if !dir.exists() {
                let _ = create_private_dir(dir);
            }
            format!(
                "{CONFIG_DIR_VAR}={} {cli} auth login",
                shell_quote(&dir.to_string_lossy())
            )
        }
        None => format!("{cli} auth login"),
    }
}

/// 短いコマンドを動かして標準出力を返します。終了コードは見ません（未ログインの `auth status` は 1 で終わる）。
async fn probe(cli: &Path, args: &[&str], dir: Option<&Path>) -> Option<String> {
    let mut command = base_command(cli);
    with_config_dir(&mut command, dir);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `claude --version` の 1 行目（例 `2.1.356 (Claude Code)`）。読めなければ `None`。
async fn version_of(path: &Path) -> Option<String> {
    probe(path, &["--version"], None)
        .await
        .and_then(|text| text.lines().next().map(str::to_owned))
        .filter(|line| !line.is_empty())
}

/// CLI の版だけ（`--version` だけを動かし、ログインの状態は聞かない）。版の印を確かめ直すのに使います。
/// CLI が見つからないか、版が読めなければ `None`。
pub(super) async fn version() -> Option<String> {
    // テストでは、利用者の本物の CLI を動かさない（動かすと CLI が HOME の `.claude.json` を書く。版の確かめは
    // Claude Code の接続があるテストのアプリで、画面を回すたびに走る）。
    if cfg!(test) {
        return None;
    }
    version_of(&detect_cli().await?).await
}

/// CLI の場所・版・ログインの状態。画面に出すためのもので、ログイン情報そのものは読みません。
/// `dir` は接続の設定フォルダ。ログインの状態はフォルダごとに違います。
pub(super) async fn status(dir: Option<&Path>) -> CliStatus {
    // テストでは、利用者の本物の CLI を動かさない（`--version` と `auth status` で、CLI が HOME の `.claude.json` を
    // 書く。接続のある画面のテストで、モデルの一覧を読み直すたびに走る）。
    if cfg!(test) {
        return CliStatus::default();
    }
    let Some(path) = detect_cli().await else {
        return CliStatus::default();
    };
    let version = version_of(&path).await;
    let auth = probe(&path, &["auth", "status", "--json"], dir)
        .await
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    CliStatus {
        path: Some(path),
        version,
        logged_in: auth.as_ref().and_then(|auth| auth["loggedIn"].as_bool()),
        auth_method: auth
            .as_ref()
            .and_then(|auth| auth["authMethod"].as_str())
            .map(str::to_owned),
    }
}

/// 判定役の 1 回きりの依頼（`provider::judge_once`）で、CLI に回させるターンの数（ツールが無いので 1 回で答える）。
const JUDGE_MAX_TURNS: &str = "1";

/// 判定役の 1 回きりの依頼を、内蔵のツールも MCP も切った `claude -p` で送り、答えの字を返します（`--output-format
/// json` の `result`）。待つ長さは呼ぶ側が決めます（手放すと CLI も止まる）。
pub(super) async fn judge_once(
    connection: &Connection,
    model: &str,
    system: &str,
    user: &str,
) -> Result<String> {
    let cli = resolve(connection).await?;
    let mut child = judge_command(
        &cli,
        model,
        connection.effort.as_deref(),
        connection.claude_dir.as_deref(),
        system,
    )
    .spawn()
    .map_err(|error| anyhow!("Claude Code CLI を起動できません: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(user.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let output = child.wait_with_output().await?;
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow!(
            "Claude Code CLI が判定結果を返しませんでした（{}）: {}",
            output.status,
            tools::truncate_chars(stderr.trim(), 300)
        )
    })?;
    if value["is_error"].as_bool() == Some(true) {
        return Err(anyhow!(
            "Claude Code CLI の判定に失敗しました: {}",
            tools::truncate_chars(value["result"].as_str().unwrap_or_default(), 300)
        ));
    }
    value["result"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("Claude Code CLI の判定結果に result がありません"))
}

/// 判定役の 1 回きりの起動に渡す設定（`--settings`）。ふだんの起動の [`CLI_SETTINGS`] に、hooks を全部切る鍵
/// （`disableAllHooks`）を足した物です（利用者とプラグインの hooks が、SessionStart・UserPromptSubmit などで判定の文に
/// 字を足したり、判定のたびにコマンドを動かしたりしないように）。管理者の設定の hooks は、これより強いので切れません。
fn judge_cli_settings() -> String {
    let mut settings: Value =
        serde_json::from_str(CLI_SETTINGS).expect("CLI_SETTINGS は JSON の対応表");
    settings["disableAllHooks"] = Value::Bool(true);
    settings.to_string()
}

/// 判定役の 1 回きりの依頼の起動の命令。内蔵のツールを全部切り（`--tools ""`）、MCP は 1 つも渡さず
/// （`--strict-mcp-config` だけで `--mcp-config` を渡さない）、スキルとコマンドを切り（`--disable-slash-commands`）、
/// hooks を切り（[`judge_cli_settings`]）、システムプロンプトは判定の決まりに替え、会話ログを残さない（ふだんの起動と
/// 同じ切り方に、hooks と MCP の全部を足した物）。作業フォルダの外（一時フォルダ）で動かし、リポジトリの CLAUDE.md・
/// 設定を判定に混ぜない。権限の決まりを緩めるオプション（`--dangerously-skip-permissions`・`--permission-mode`）と、
/// 設定の読み方を変えるオプション（`--bare`・`--setting-sources`）は、ふだんの起動と同じく付けない（そのため利用者の
/// `~/.claude/settings.json`・`~/.claude/CLAUDE.md`・管理者の設定は、ふだんの起動と同じく CLI が読む）。
fn judge_command(
    cli: &Path,
    model: &str,
    effort: Option<&str>,
    config_dir: Option<&Path>,
    system: &str,
) -> tokio::process::Command {
    let mut command = base_command(cli);
    command
        .arg("-p")
        .args(["--output-format", "json"])
        .args(["--tools", ""])
        .arg("--strict-mcp-config")
        .arg("--disable-slash-commands")
        .args(["--settings", &judge_cli_settings()])
        .args(["--system-prompt", system])
        .args(["--max-turns", JUDGE_MAX_TURNS])
        .arg("--no-session-persistence");
    if model != DEFAULT_MODEL {
        command.args(["--model", model]);
    }
    if let Some(effort) = effort {
        command.args(["--effort", effort]);
    }
    with_config_dir(&mut command, config_dir);
    for (name, value) in cli_env(&|name| std::env::var_os(name)) {
        command.env(name, value);
    }
    command
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// 1 回の依頼を Claude Code に任せます。前の依頼の続きなら同じ会話を再開し、再開できなければ新しく始めます。
pub(super) async fn run(
    connection: &Connection,
    model: &str,
    run: OwnLoop<'_>,
) -> Result<super::LoopEnd> {
    let OwnLoop {
        workspace,
        system,
        label,
        history,
        images,
        tools,
        tx,
        requests,
        steers,
        mut session,
        context,
        live,
        handover,
    } = run;
    // 依頼ごとに起こす CLI は、依頼を書いたら標準入力を閉じるので、途中の依頼を受けない。
    let steers = tokio::sync::Mutex::new(steers.filter(|_| live.is_some()));
    let cli = resolve(connection).await?;
    // スマホ・claude.ai から来た依頼（`Request::Remote`）なら、依頼を書かずに、CLI が始めているターンを引き取る
    // （文が届いていない依頼は、会話の最後が人の発言でないこともある）。
    let adopt = live.is_some_and(|slot| slot.remote().take_adopt_next());
    let Some(prompt) = history
        .last()
        .and_then(Message::user_text)
        .map(str::to_owned)
        .or_else(|| adopt.then(String::new))
    else {
        return Err(anyhow!("依頼がありません。"));
    };
    let earlier = history.len().saturating_sub(1);
    // 知らない出来事は、始め直しても依頼の間で 1 回だけ出す。
    let seen = Seen::default();
    let resume = session.as_deref().and_then(|id| id.clone());
    let fingerprint = LaunchFingerprint::of(&cli, model, workspace, system, tools, connection);
    // 親の会話だけを CLI に残す。子エージェントの会話は残さない。
    let persist = session.is_some();
    // 使い回す CLI と新しく起こす CLI で、渡したファイルの持ち主が違うので、その場で組み立てる。
    // 接続の Remote Control の入れ切りを置き場に写す（立ち上げたままの CLI があれば、すぐ伝わる）。
    if let Some(slot) = live {
        slot.set_remote_control(connection.remote_control);
    }
    macro_rules! job_of {
        ($files:expr, $server:expr) => {
            Job {
                cli: &cli,
                model,
                workspace,
                files: $files,
                label,
                persist,
                images,
                web_search: connection.builtins.web_search,
                effort: connection.effort.as_deref(),
                config_dir: connection.claude_dir.as_deref(),
                ask_context: context.is_some(),
                live: live.is_some(),
                interrupts: live.map(super::LiveSlot::watch_interrupts),
                remote: live.map(super::LiveSlot::remote),
                // 立ち上げたままの CLI には、依頼の間（`Active`）だけツールの受け口を通す（依頼の外のターンには通さない）。
                tools: live.map(|_| ToolGate {
                    server: $server,
                    requests: requests.clone(),
                }),
                adopt,
                // 置き場の CLI を使い回すときは、その CLI の扱いを読み手が持っている（ここでは使わない）。
                admit: super::Admit::default(),
                handover: handover.clone(),
                steers: Some(&steers),
            }
        };
    }
    // 起こしている途中（人が手でオンラインにした）・止めている途中（オフラインにした）なら、その終わりを待つ
    // （起きた CLI を使う・止め終わってから `--resume` で起こす。同じ会話を 2 つの CLI が書かないように）。
    if let Some(slot) = live {
        slot.settled().await;
    }
    // 立ち上げたままの CLI が、同じ起動の中身で同じ会話にいれば、そのまま続きを頼む。
    let (held, epoch) = live.map_or((None, 0), |slot| slot.take());
    // 中身が変わった・会話が変わった・落ちていた CLI は、止め終わるのを待ってから（同じ会話を 2 つで書かないように）起こし直す。
    let held = match held {
        // 引き取るターンは、その CLI の中にある。起動の中身が変わっていても、その CLI で読む（起こし直すとターンが消える）。
        Some(super::LiveProcess::Claude(process)) if adopt => Some(process),
        Some(super::LiveProcess::Claude(mut process)) => {
            match process.fits(fingerprint, resume.as_deref()) {
                Ok(()) => Some(process),
                Err(cause) => {
                    if let Some(slot) = live {
                        slot.note_closed(cause);
                    }
                    stop_and_wait(process).await;
                    None
                }
            }
        }
        // 接続を替えたあとに残っていた、ほかの Provider の CLI（ふつうは接続を替えたときに閉じている）。
        Some(other) => {
            if let Some(slot) = live {
                slot.note_closed(super::CloseCause::Changed);
            }
            let _ = tokio::task::spawn_blocking(move || other.shutdown()).await;
            None
        }
        None => None,
    };
    if let Some(mut process) = held {
        let files = process.files.clone();
        let job = job_of!(&files, &process.server);
        // 手でオンラインにした（会話がまだ無い）CLI に初めて頼むときは、新しく始めるときと同じく、これまでの記録を添える。
        let first = compose(handover, &history[..earlier], &prompt, resume.is_some());
        match job
            .turn(
                &mut process.io,
                &first,
                resume.as_deref(),
                history,
                (tx, &seen),
                (false, session.as_deref_mut()),
            )
            .await
        {
            Ok(done) => {
                process.session_id.clone_from(&done.session_id);
                process.warmed = false;
                // 引き取ったターンは、起動の中身を見ずにその CLI で読んだ。中身が古ければ（設定・会話が変わった・
                // 落ちた）、ここで閉じ、次の依頼は起こし直す。まだ引き取りを待つターンがある・依頼の外のターン（断った
                // ターンなど）の途中なら、その CLI の中にあるので閉じない（置き場に戻し、そのターンが終わったあとの
                // 依頼の前の見直しで閉じる）。
                if adopt
                    && let Some(slot) = live
                    && slot.waiting_remote().is_none()
                    && !slot.in_foreign_turn()
                    && let Err(cause) = process.fits(fingerprint, done.session_id.as_deref())
                {
                    slot.note_closed(cause);
                    stop_and_wait(process).await;
                    return Ok(finish(done, &mut session, context));
                }
                if let Some(slot) = live {
                    slot.put(super::LiveProcess::Claude(process), epoch);
                }
                return Ok(finish(done, &mut session, context));
            }
            // 引き取れなかった（ターンがもう無い・引き取りをあきらめた）。CLI はそのまま置き場に戻す。
            Err(failure) if adopt => {
                if let Some(slot) = live {
                    slot.put(super::LiveProcess::Claude(process), epoch);
                }
                return Err(failure.error);
            }
            // 何も出ないうちに失敗した（CLI が落ちていたなど）。この CLI は手放し、下で `--resume` で起こし直す。
            Err(failure) if !failure.started => {
                if let Some(slot) = live {
                    slot.note_closed(super::CloseCause::Died);
                }
                stop_and_wait(process).await;
            }
            Err(failure) => {
                forget(&mut session);
                return Err(failure.error);
            }
        }
    }
    // 引き取るターンのある CLI が無い（閉じた・落ちた）。新しく起こしても、そのターンは無い。
    if adopt {
        return Err(anyhow!(crate::locale::text("remote_adopt_closed")));
    }
    // 立ち上げたままの CLI は、依頼の間だけ受け口を通すので、閉じた受け口で始める（`ToolGate`）。
    let server = start_server(
        (connection, &cli),
        tools,
        workspace,
        if live.is_some() {
            closed_requests()
        } else {
            requests.clone()
        },
    )
    .await?;
    // ツールの呼び出しは、依頼のターンの間だけ通し、引き取りを待つ間は待たせる（この CLI の読み手が書く扱い。CLI
    // ごとに作るので、閉じかけの前の CLI の読み手は、この扱いを書き換えない）。
    let admit = super::Admit::default();
    if live.is_some() {
        server.admit_by(admit.watch());
    }
    let files = Arc::new(RunFiles::create(&server, system, workspace)?);
    let job = Job {
        admit,
        ..job_of!(&files, &server)
    };
    // うまく終わった CLI を、立ち上げたままの置き場へ戻す（置き場が無ければ、ここで手放して止める）。
    let keep = |done: &Done, io: Option<Io>, server: mcp_server::McpServer| {
        if let (Some(slot), Some(io)) = (live, io) {
            let process = Live {
                io,
                server,
                files: files.clone(),
                fingerprint,
                session_id: done.session_id.clone(),
                warmed: false,
            };
            slot.put(super::LiveProcess::Claude(process), epoch);
        }
    };
    if let Some(id) = resume {
        match job
            .attempt(
                &compose(handover, &history[..earlier], &prompt, true),
                Some(&id),
                history,
                (tx, &seen),
                session.as_deref_mut(),
            )
            .await
        {
            Ok((done, io)) => {
                keep(&done, io, server);
                return Ok(finish(done, &mut session, context));
            }
            // 何も出ないうちに失敗したなら、CLI 側の会話が無くなっているのかもしれない。新しく始め直す。
            Err(failure) if !failure.started => history.truncate(earlier + 1),
            Err(failure) => {
                forget(&mut session);
                return Err(failure.error);
            }
        }
    }
    forget(&mut session);
    let prompt = compose(handover, &history[..earlier], &prompt, false);
    match job
        .attempt(&prompt, None, history, (tx, &seen), session.as_deref_mut())
        .await
    {
        Ok((done, io)) => {
            keep(&done, io, server);
            Ok(finish(done, &mut session, context))
        }
        Err(failure) => Err(failure.error),
    }
}

/// 依頼を待たずに CLI を起こし、立ち上げたままの置き場に置きます（人が手でオンラインにしたとき）。
/// 続いている会話（`session`）があれば `--resume` で起こします。もう置いてあれば何もしません。
pub(super) async fn warm_up(
    connection: &Connection,
    model: &str,
    warm: super::WarmUp<'_>,
) -> Result<()> {
    let super::WarmUp {
        workspace,
        system,
        label,
        tools,
        session,
        ticket,
        tx,
    } = warm;
    // 前の CLI を止めている途中なら、止め終わるのを待つ（同じ会話を 2 つの CLI が書かないように）。
    ticket.slot().closed().await;
    let cli = resolve(connection).await?;
    let fingerprint = LaunchFingerprint::of(&cli, model, workspace, system, tools, connection);
    ticket.slot().set_remote_control(connection.remote_control);
    // ツールの受け口は、依頼の間だけ通す（それまでの受け口は何も受けない）。
    let server = start_server((connection, &cli), tools, workspace, closed_requests()).await?;
    let files = Arc::new(RunFiles::create(&server, system, workspace)?);
    let job = Job {
        cli: &cli,
        model,
        workspace,
        files: &files,
        label,
        persist: true,
        images: &[],
        web_search: connection.builtins.web_search,
        effort: connection.effort.as_deref(),
        config_dir: connection.claude_dir.as_deref(),
        ask_context: true,
        live: true,
        interrupts: None,
        remote: Some(ticket.slot().remote()),
        tools: None,
        adopt: false,
        admit: super::Admit::default(),
        handover: Handover::default(),
        steers: None,
    };
    // ツールの呼び出しは、依頼のターンの間だけ通し、引き取りを待つ間は待たせる（この CLI の読み手が書く扱い）。
    server.admit_by(job.admit.watch());
    let io = job
        .open(session, !hook_events_rejected(&cli), Some(tx))
        .await?;
    // 起こしている間に閉じられていたら、置かずに閉じる（札が見分ける）。アプリを閉じるときは、起こした CLI も
    // プロセスグループの見張りに入っているので、ここまで来なくても `stop_all_groups` で止まる（`TanacodeApp::on_exit`）。
    ticket.finish(super::LiveProcess::Claude(Live {
        io,
        server,
        files: files.clone(),
        fingerprint,
        session_id: session.map(str::to_owned),
        warmed: true,
    }));
    Ok(())
}

/// CLI にツールを渡す手元の MCP サーバーを起動します。CLI が自分で動かすツール（組み込みと、CLI の側の MCP サーバーの物）を
/// 使わせるなら、その確認の口も付けます。
async fn start_server(
    (connection, cli): (&Connection, &Path),
    tools: &[Value],
    workspace: &Path,
    requests: tokio::sync::mpsc::Sender<ToolRequest>,
) -> Result<mcp_server::McpServer> {
    let accepts = super::tool_files(crate::ProviderKind::Claude);
    let offer = Offer::of(Cli::Claude, tools);
    if offer.builtin.is_empty() && !connection.cli_mcp {
        return mcp_server::start(&offer.tools, requests, accepts).await;
    }
    let allowed = cli_mcp::Allowed {
        builtin: offer.builtin,
        mcp: connection.cli_mcp,
        workspace: workspace.to_path_buf(),
        config_dir: connection.claude_dir.clone(),
        // フックが来ないと、取り消せない操作を分類器より先に見られない。そのときは全部を tanacode-ex が判定する。
        auto: (starts_auto(connection, workspace) && !auto_rejected(cli) && knows_auto(cli).await)
            .then(|| connection.id.clone()),
    };
    mcp_server::start_for_claude(&offer.tools, requests, accepts, allowed).await
}

/// 設定から見て、auto モードで起こしてよいか。
fn starts_auto(connection: &Connection, workspace: &Path) -> bool {
    !cli_mcp::missed_hooks(&connection.id, workspace)
        && cli_mcp::may_use_auto(workspace, connection.claude_dir.as_deref())
}

/// auto モードで起こせるバージョンの CLI か。CLI ごとに 1 回だけ確かめます。
async fn knows_auto(cli: &Path) -> bool {
    static KNOWN: LazyLock<Mutex<std::collections::HashMap<CliIdentity, bool>>> =
        LazyLock::new(Mutex::default);
    // テストの CLI のふりは `--version` に答えない。
    if cfg!(test) {
        return true;
    }
    let identity = cli_identity(cli);
    let known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&identity)
        .copied();
    if let Some(known) = known {
        return known;
    }
    // 読めなかったときは覚えず、次の起動で確かめ直す。
    let Some(version) = version_of(cli).await else {
        return false;
    };
    let known = cli_mcp::knows_auto(&version);
    KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(identity, known);
    known
}

/// 使えなくなった立ち上げたままの CLI を止め、終わるまで待ちます（待つ間、ほかの仕事を止めないよう別の糸で）。
async fn stop_and_wait(process: Live) {
    let _ = tokio::task::spawn_blocking(move || process.shutdown()).await;
}

/// 立ち上げたままの CLI を使い回してよいかを見分ける、起動の中身の指紋。CLI の場所と版・モデル・エフォート・設定フォルダ・
/// Web 検索・作業フォルダ・システムプロンプト・ツールの一覧のどれかが変わったら、起こし直す（tanacode と同じく、
/// 起動の引数や MCP の中身は動いている CLI には渡し直せないため）。アプリの間だけ使い、保存しません。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LaunchFingerprint(u64);

impl LaunchFingerprint {
    fn of(
        cli: &Path,
        model: &str,
        workspace: &Path,
        system: &str,
        tools: &[Value],
        connection: &Connection,
    ) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        cli_identity(cli).hash(&mut hasher);
        model.hash(&mut hasher);
        workspace.hash(&mut hasher);
        system.hash(&mut hasher);
        serde_json::to_string(tools)
            .unwrap_or_default()
            .hash(&mut hasher);
        connection.effort.hash(&mut hasher);
        connection.claude_dir.hash(&mut hasher);
        connection.builtins.web_search.hash(&mut hasher);
        connection.cli_mcp.hash(&mut hasher);
        // auto モードで起こすかは、設定の中身で変わる。
        starts_auto(connection, workspace).hash(&mut hasher);
        if connection.cli_mcp {
            // CLI に起こさせない `.mcp.json` のサーバーの名前は、起動の設定に書く。増えたら起こし直す。
            cli_mcp::project_servers(workspace).hash(&mut hasher);
        }
        // Remote Control の入れ切りは入れない（立ち上げたままの CLI に、起こし直さずにすぐ伝える）。
        Self(hasher.finish())
    }
}

/// 動いている CLI とのやり取りの口。
/// - 手が空いている立ち上げたままの CLI を閉じるとき（`Live::shutdown`）は、標準入力を閉じて会話ログを書き終えるのを
///   `LIVE_CLOSE_WAIT` まで待ち、終わらなければ SIGTERM・SIGKILL を送る（tanacode と同じ止め方）。
/// - ターンの途中で手放すとき（依頼の未来ごと落とす）は待たない。標準入力を閉じてもターンは止まらず、待つ間に CLI だけが
///   先へ進んで会話がずれるため。手放すとすぐ、プロセスグループに SIGTERM・SIGKILL を送る（`ProcessGroupGuard`）。
///   立ち上げたままの CLI は、その前に Runtime が止める要求（interrupt）でターンを終えさせる。
struct Io {
    /// CLI のプロセスと、そのプロセスグループの見張り。止めるときに取り出す。
    process: Option<Process>,
    /// 標準入力。依頼ごとに閉じる起動では、書いたら閉じる。立ち上げたままなら書き手のタスクへの送り口を持ち、
    /// 手放すと書き手が標準入力を閉じる。
    stdin: Option<Stdin>,
    /// 出力の読み口（立ち上げたままなら裏の読み手から受ける。`claude_live`）。
    lines: claude_live::Output,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_reader: Option<tokio::task::JoinHandle<()>>,
    /// 書いた依頼の行方が分からないままターンを終えた。CLI があとから始めるかもしれないので、使い回さずに止める。
    broken: bool,
}

/// CLI の標準入力の口。
enum Stdin {
    /// 依頼ごとに起こす CLI（依頼を書いたら閉じる）。
    Direct(tokio::process::ChildStdin),
    /// 立ち上げたままの CLI の書き手（`claude_live::spawn_input`）への送り口。
    Live(tokio::sync::mpsc::UnboundedSender<String>),
}

impl Stdin {
    /// まだ書けるか（書き手が終わっていないか）。
    fn open(&self) -> bool {
        match self {
            Self::Direct(_) => true,
            Self::Live(input) => !input.is_closed(),
        }
    }
}

struct Process {
    // 手放すと、CLI が起こしたプロセスごと止める（SIGTERM のあと SIGKILL）。
    _group: tools::ProcessGroupGuard,
    child: tokio::process::Child,
}

impl Process {
    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// 標準入力を閉じたあとに呼ぶ。CLI が自分で終わるのを `LIVE_CLOSE_WAIT` まで待ち、手放す（残っていれば SIGTERM・SIGKILL）。
    fn wait_then_stop(mut self) {
        let until = std::time::Instant::now() + super::LIVE_CLOSE_WAIT;
        while std::time::Instant::now() < until && self.running() {
            std::thread::sleep(CLOSE_POLL);
        }
    }
}

impl Io {
    fn child(&mut self) -> &mut tokio::process::Child {
        // 取り出すのは止めるとき（`close`）だけで、そのあとは使わない。
        &mut self
            .process
            .as_mut()
            .expect("止めたあとの CLI は使わない")
            .child
    }

    /// 標準入力を閉じ（CLI に終わりを知らせる）、プロセスを取り出します。
    fn close(&mut self) -> Option<Process> {
        drop(self.stdin.take());
        self.process.take()
    }
}

/// 立ち上げたままの Claude Code CLI。会話の間、手元の MCP サーバーと CLI に渡したファイルも持ち続けます。
pub(crate) struct Live {
    io: Io,
    server: mcp_server::McpServer,
    files: Arc<RunFiles>,
    fingerprint: LaunchFingerprint,
    /// この CLI が今いる会話の ID。
    session_id: Option<String>,
    /// 人が手でオンラインにして起こし、まだ何も頼んでいない。会話の ID の無い依頼で使い回してよいのは、この CLI だけ
    /// （会話の ID を出さずに終わった CLI を、新しい会話に使い回さない）。
    warmed: bool,
}

impl Live {
    /// 同じ起動の中身で、同じ会話を続ける依頼で、CLI がまだ動いているか。使えないときは、閉じるきっかけを返します。
    fn fits(
        &mut self,
        fingerprint: LaunchFingerprint,
        resume: Option<&str>,
    ) -> Result<(), super::CloseCause> {
        let writable = self.io.stdin.as_ref().is_some_and(Stdin::open);
        if !(writable && matches!(self.io.child().try_wait(), Ok(None))) {
            return Err(super::CloseCause::Died);
        }
        // 会話の ID が同じときだけ使い回す。ID の無い依頼は、手でオンラインにしてまだ何も頼んでいない CLI だけ。
        if self.fingerprint != fingerprint
            || self.session_id.as_deref() != resume
            || (resume.is_none() && !self.warmed)
        {
            return Err(super::CloseCause::Changed);
        }
        Ok(())
    }

    /// 止めて、終わるまで待ちます（`LiveProcess::shutdown`）。標準入力を閉じると、CLI は会話ログを書き終えて自分で終わる。
    /// `LIVE_CLOSE_WAIT` のうちに終わらなければ、手放してプロセスグループに SIGTERM・SIGKILL を送る（`ProcessGroupGuard`）。
    pub(crate) fn shutdown(mut self) {
        if let Some(process) = self.io.close() {
            process.wait_then_stop();
        }
    }
}

/// 止めるときに、CLI が終わったかを見る間隔。
const CLOSE_POLL: Duration = Duration::from_millis(50);

fn forget(session: &mut Option<&mut Option<String>>) {
    if let Some(slot) = session {
        **slot = None;
    }
}

fn finish(
    done: Done,
    session: &mut Option<&mut Option<String>>,
    context: Option<&ContextReport>,
) -> super::LoopEnd {
    if let Some(slot) = session {
        **slot = done.session_id;
    }
    if let Some(report) = context {
        let usage = done.usage;
        report
            .window
            .store(usage.window.unwrap_or(0), Ordering::Relaxed);
        report
            .tokens
            .store(usage.tokens.unwrap_or(0), Ordering::Relaxed);
        if let Some(cache) = usage.cache {
            report.set_cache(cache);
        }
    }
    if done.interrupted {
        super::LoopEnd::Interrupted
    } else {
        super::LoopEnd::Answered(done.answer)
    }
}

struct Done {
    answer: String,
    session_id: Option<String>,
    usage: Usage,
    /// 人が止めて、CLI がそのターンを終えた。
    interrupted: bool,
}

/// 結果の文を、会話の最後が答えでなければ答えとして足します。
fn push_answer(history: &mut Vec<Message>, text: &str) {
    let ends_with_answer = matches!(
        history.last(),
        Some(Message::Assistant { calls, .. }) if calls.is_empty()
    );
    if !ends_with_answer {
        history.push(Message::Assistant {
            content: text.to_owned(),
            calls: Vec::new(),
        });
    }
}

/// CLI から読んだ、コンテキストの大きさと使った量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Usage {
    /// CLI がコンテキストの大きさとして使っている値（自動圧縮の大きさ。自動圧縮を切っていればモデルの大きさ）。
    /// 依頼の最初に `get_context_usage` で聞きます。
    window: Option<usize>,
    /// 最後のモデルの応答の時点で、会話が使っていたトークン。
    tokens: Option<usize>,
    /// この依頼の全体で、プロンプトのキャッシュから読んだ量と、キャッシュに書いた量（`result` の usage の合計）。
    cache: Option<crate::provider::CacheUsage>,
}

/// `result` の usage から、依頼の全体のキャッシュの読み書きの量を読みます。どちらも無ければ `None`。
fn cache_usage(usage: &Value) -> Option<crate::provider::CacheUsage> {
    let read = usage["cache_read_input_tokens"].as_u64();
    let created = usage["cache_creation_input_tokens"].as_u64();
    if read.is_none() && created.is_none() {
        return None;
    }
    let count = |value: Option<u64>| usize::try_from(value.unwrap_or(0)).unwrap_or(usize::MAX);
    Some(crate::provider::CacheUsage {
        read: count(read),
        created: count(created),
        input: count(usage["input_tokens"].as_u64()),
    })
}

/// コンテキストの大きさを聞く制御の頼み（依頼の前に送る）。答えは同じ ID の `control_response` で届きます。
const CONTEXT_REQUEST_ID: &str = "tanacode-context";

/// 送った発言の行方の知らせ（公開の型に無い。tanacode の `CommandLifecycleMessage`）と、その状態。`command_uuid` は
/// 発言に付けた印。`started` はターンに取り込まれた、`cancelled`・`discarded` は取り込まれずに終わった。
pub(super) const LIFECYCLE: &str = "command_lifecycle";
const LIFECYCLE_STARTED: &str = "started";
pub(super) const LIFECYCLE_COMPLETED: &str = "completed";
pub(super) const LIFECYCLE_CANCELLED: &str = "cancelled";
pub(super) const LIFECYCLE_DISCARDED: &str = "discarded";

fn context_request() -> String {
    let line = json!({
        "type": "control_request",
        "request_id": CONTEXT_REQUEST_ID,
        "request": {"subtype": "get_context_usage", "detail": "summary"},
    });
    format!("{line}\n")
}

/// 人が止めたときに送る、今のターンを止める制御の頼み（tanacode の `interrupt` と同じ）。CLI はターンを終えて `result` を出し、
/// 次の依頼を待つ。`cancel_queued` は待っている依頼を全部（スマホから来た物も）取り消すので、途中で書いた依頼だけを
/// 取り下げられない CLI（[`withdraw_request`]）にだけ付ける。
const INTERRUPT_REQUEST_ID: &str = "tanacode-interrupt";

fn interrupt_request(cancel_queued: bool) -> String {
    let mut request = json!({"subtype": "interrupt"});
    if cancel_queued {
        request["cancel_queued"] = json!(true);
    }
    let line = json!({
        "type": "control_request",
        "request_id": INTERRUPT_REQUEST_ID,
        "request": request,
    });
    format!("{line}\n")
}

/// 途中で書いてまだ待っている依頼 `id` だけを取り下げる頼み。止める前に書く。取り下げないと、止めたあとに CLI がその依頼を
/// 始める。もう始まっていれば取り下げられず、続けて書いた止める要求がそのターンに効く。
const WITHDRAW_REQUEST_ID: &str = "tanacode-withdraw";

fn withdraw_request(id: &str) -> String {
    let line = json!({
        "type": "control_request",
        "request_id": WITHDRAW_REQUEST_ID,
        "request": {"subtype": "cancel_async_message", "message_uuid": id},
    });
    format!("{line}\n")
}

/// 1 件だけの取り下げを知らない CLI の答えか。
fn cannot_withdraw(event: &Value) -> bool {
    let response = &event["response"];
    event["type"] == "control_response"
        && response["request_id"] == WITHDRAW_REQUEST_ID
        && response["subtype"] == "error"
}

/// 止める要求で、待っている依頼も取り消せる CLI の印（`init` の `capabilities`）。無い CLI には、途中の依頼を書かない。
const CANCELS_QUEUED: &str = "interrupt_cancel_queued_v1";

/// 取り下げか止める要求の答えで、書いた依頼 `id` が取り消されたと分かったか。
fn withdrawn(event: &Value, id: &str) -> bool {
    let response = &event["response"];
    let cancelled = &response["response"]["cancelled"];
    event["type"] == "control_response"
        && if response["request_id"] == WITHDRAW_REQUEST_ID {
            *cancelled == true
        } else {
            response["request_id"] == INTERRUPT_REQUEST_ID
                && cancelled
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|cancelled| cancelled == id))
        }
}

/// `get_context_usage` の答えから、CLI が測っているコンテキストの大きさと、その時点の量を読みます。
fn context_response(event: &Value) -> Option<(usize, Option<usize>)> {
    let response = &event["response"];
    if response["request_id"].as_str() != Some(CONTEXT_REQUEST_ID)
        || response["subtype"].as_str() != Some("success")
    {
        return None;
    }
    let body = &response["response"];
    let number = |field: &str| {
        body[field]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
    };
    Some((number("maxTokens")?, number("totalTokens")))
}

/// モデルの応答に付いた使用量から、その時点の会話の量（入力・キャッシュ・出力の合計）を出します。
fn tokens_in_use(usage: &Value) -> Option<usize> {
    let total: u64 = [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "output_tokens",
    ]
    .iter()
    .filter_map(|field| usage[field].as_u64())
    .sum();
    usize::try_from(total).ok().filter(|total| *total > 0)
}

/// hooks の出来事を出させるオプション。
const HOOK_EVENTS_FLAG: &str = "--include-hook-events";
/// `HOOK_EVENTS_FLAG` を知らないと分かった CLI（`cli_identity`）。このアプリの間は、その CLI には付けずに起動します。
static HOOK_EVENTS_REJECTED: LazyLock<Mutex<HashSet<CliIdentity>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// CLI の場所と版の見分け。版は、実体のファイル（リンクをたどった先。更新すると入れ替わる）とその更新時刻で見分けます。
type CliIdentity = (PathBuf, Option<std::time::SystemTime>);

fn cli_identity(cli: &Path) -> CliIdentity {
    let real = std::fs::canonicalize(cli).unwrap_or_else(|_| cli.to_path_buf());
    let modified = std::fs::metadata(&real)
        .and_then(|meta| meta.modified())
        .ok();
    (real, modified)
}

fn hook_events_rejected(cli: &Path) -> bool {
    HOOK_EVENTS_REJECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&cli_identity(cli))
}

fn remember_hook_events_rejected(cli: &Path) {
    HOOK_EVENTS_REJECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(cli_identity(cli));
}

/// auto モードを知らないと分かった CLI。このアプリの間は、その CLI を default で起こします（フックの出来事が auto で
/// なくなるので、全部を tanacode-ex が判定する）。
static AUTO_REJECTED: LazyLock<Mutex<HashSet<CliIdentity>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn auto_rejected(cli: &Path) -> bool {
    AUTO_REJECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&cli_identity(cli))
}

fn remember_auto_rejected(cli: &Path) {
    AUTO_REJECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(cli_identity(cli));
}

/// CLI が auto モードを知らないと言って終わった（default で起動し直す合図）。
#[derive(Debug)]
struct AutoRejected;

impl std::fmt::Display for AutoRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claude Code CLI が --permission-mode auto を受け付けませんでした。")
    }
}

impl std::error::Error for AutoRejected {}

/// 標準エラーが、`--permission-mode` の値として `auto` を断っているか（CLI の引数の読み手の決まった形）。
fn rejects_auto(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.contains("--permission-mode") && line.contains("'auto'") && line.contains("invalid")
    })
}

/// CLI が `HOOK_EVENTS_FLAG` を知らないと言って終わった（付けずに起動し直す合図）。
#[derive(Debug)]
struct HookEventsRejected;

impl std::fmt::Display for HookEventsRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Claude Code CLI が {HOOK_EVENTS_FLAG} を受け付けませんでした。"
        )
    }
}

impl std::error::Error for HookEventsRejected {}

/// 標準エラーが「知らないオプション」として `HOOK_EVENTS_FLAG` を挙げているか（CLI の引数の読み手の決まった形）。
fn rejects_hook_events(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.to_lowercase().contains("unknown option") && line.contains(HOOK_EVENTS_FLAG)
    })
}

struct Failure {
    error: anyhow::Error,
    /// モデルが何か出したあとの失敗か。
    started: bool,
}

/// 依頼の間だけ置く、CLI に渡すファイル。合言葉が入るので、自分だけが読めるようにし、終わったら消します。
struct RunFiles {
    dir: PathBuf,
    mcp_config: PathBuf,
    system_prompt: PathBuf,
    /// CLI が自分で動かすツールを使わせるときの物（組み込みと、CLI の側の MCP サーバーの物）。
    gate: Option<GateFiles>,
}

/// CLI が自分で動かすツールを使わせるときに、CLI に渡す設定と、確認の控え。
struct GateFiles {
    /// `--settings` に渡すファイル（フックの合言葉が入るので、引数には書かない）。
    settings: PathBuf,
    /// auto モードを使えない CLI に渡すファイル。使わせるツールを全部、許可を聞くツールへ回す。
    asking: PathBuf,
    approvals: Arc<cli_mcp::Approvals>,
}

impl RunFiles {
    fn create(server: &mcp_server::McpServer, system: &str, workspace: &Path) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("tanacode-ex-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .context("CLI に渡すファイルの保存先を作成できません")?;
        let files = Self {
            mcp_config: dir.join("mcp.json"),
            system_prompt: dir.join("system-prompt.txt"),
            gate: server.approvals.clone().map(|approvals| GateFiles {
                settings: dir.join("settings.json"),
                asking: dir.join("settings-asking.json"),
                approvals,
            }),
            dir,
        };
        let mut config = json!({
            "mcpServers": {
                mcp_server::SERVER_NAME: {
                    "type": "http",
                    "url": server.url,
                    "headers": { "Authorization": format!("Bearer {}", server.token) },
                    "timeout": TOOL_TIMEOUT_MS,
                }
            }
        });
        if files.allowed().mcp {
            // CLI は、CLI の側のツールを名前だけ見せて探させる（ツールの探し方は CLI に任せる）。tanacode-ex のツールは、
            // これまでどおりいつも全部を前もって見せる。
            config["mcpServers"][mcp_server::SERVER_NAME]["alwaysLoad"] = json!(true);
        }
        if let Some(gate) = &files.gate {
            let servers = cli_mcp::project_servers(workspace);
            let asking = cli_mcp::Allowed {
                auto: None,
                ..gate.approvals.allowed.clone()
            };
            for (path, allowed) in [
                (&gate.settings, &gate.approvals.allowed),
                (&gate.asking, &asking),
            ] {
                let mut settings: Value = serde_json::from_str(CLI_SETTINGS)?;
                let hook = (server.hook_url.as_str(), server.token.as_str());
                cli_mcp::add_settings(&mut settings, hook, allowed, &servers);
                write_private(path, settings.to_string().as_bytes())?;
            }
        }
        write_private(
            &files.mcp_config,
            serde_json::to_string_pretty(&config)?.as_bytes(),
        )?;
        write_private(
            &files.system_prompt,
            appended_prompt(system, &files.allowed()).as_bytes(),
        )?;
        Ok(files)
    }

    /// CLI が自分で動かしてよいツール。
    fn allowed(&self) -> cli_mcp::Allowed {
        self.gate
            .as_ref()
            .map(|gate| gate.approvals.allowed.clone())
            .unwrap_or_default()
    }
}

impl Drop for RunFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Claude Code の既定のシステムプロンプトのあとに足す文。tanacode-ex の指示と、ツールの見え方を伝えます。
fn appended_prompt(system: &str, allowed: &cli_mcp::Allowed) -> String {
    let server = mcp_server::SERVER_NAME;
    let mut prompt = if allowed.builtin.is_empty() {
        format!(
            "{system}\n\
             You are running inside tanacode-ex through the Claude Code CLI. \
             The tanacode-ex tools named above are provided as MCP tools with the prefix `mcp__{server}__`; use those.\n"
        )
    } else {
        format!(
            "{}\n\
             You are running inside tanacode-ex through the Claude Code CLI. Use Claude Code's own tools for files and commands: {}. \
             tanacode-ex checks each call before it runs and asks the user when approval is needed, so call them as usual. \
             When a message or a skill names one of these tanacode-ex tools, use the matching one: \
             read_workspace_file is Read, write_workspace_file is Write, edit_workspace_file is Edit, find_workspace_files is Glob, \
             search_workspace is Grep, run_command is Bash.\n\
             The other tanacode-ex tools named above are provided as MCP tools with the prefix `mcp__{server}__`.\n",
            builtin_tools::renamed(Cli::Claude, system),
            allowed.builtin.join(", "),
        )
    };
    if allowed.mcp {
        prompt.push_str(&format!(
            "The user also connected MCP servers to Claude Code itself (such as claude.ai connectors). Their tools have other \
             `mcp__<server>__` prefixes and may have to be loaded with {TOOL_SEARCH} first. tanacode-ex asks for the user's \
             approval before each of them runs, so just call them when they fit the request.\n"
        ));
    }
    prompt
}

struct Job<'a> {
    cli: &'a Path,
    model: &'a str,
    workspace: &'a Path,
    files: &'a RunFiles,
    label: &'a str,
    persist: bool,
    /// 依頼に添えた画像。あれば依頼を `stream-json` の 1 行で渡します。
    images: &'a [crate::attachment::Image],
    /// 内蔵の Web 検索を使わせるか（エージェントの設定）。
    web_search: bool,
    /// エフォート（`--effort`）。`None` なら CLI とモデルの既定。
    effort: Option<&'a str>,
    /// 接続の Claude Code の設定フォルダ（`CLAUDE_CONFIG_DIR`）。`None` なら環境のまま。
    config_dir: Option<&'a Path>,
    /// 依頼の前に、コンテキストの大きさを CLI に聞くか（親の会話だけ）。聞くときは依頼も `stream-json` で渡します。
    ask_context: bool,
    /// CLI を立ち上げたままにするか。するときは標準入力を開けたままにし、依頼を `stream-json` の行で書き足します。
    live: bool,
    /// 人が止めたかを見張る受け口（立ち上げたままのときだけ）。止められたら、CLI に `interrupt` を送ってターンを終えさせる。
    interrupts: Option<tokio::sync::watch::Receiver<u64>>,
    /// Remote Control の様子（立ち上げたままのときだけ。`LiveSlot::remote`）。起こしたときに入れていれば CLI に
    /// `remote_control` の頼みを書き、そのあとの入れ切りもすぐ伝える。
    remote: Option<Arc<super::RemoteState>>,
    /// 立ち上げたままの CLI のツールの受け口（依頼の間だけ通す）。無ければ、起こしたときの受け口のまま。
    tools: Option<ToolGate<'a>>,
    /// 依頼を書かずに、依頼の外のターン（スマホ・claude.ai から来た依頼）を引き取る（`Request::Remote`）。
    adopt: bool,
    /// 新しく起こす立ち上げたままの CLI の、ツールの呼び出しの扱い（手元の MCP サーバーと読み手が分け合う。CLI ごと）。
    admit: super::Admit,
    /// 依頼とツールの結果が CLI に渡ったかの控え。
    handover: Handover,
    /// 作業の途中の依頼。ターンの間だけ受ける。
    steers: Option<&'a tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<super::Steer>>>>,
}

/// 立ち上げたままの CLI の手元の MCP サーバーと、この依頼のツールの受け口。依頼の間（`claude_live::Active`）だけ
/// 受け口を通し、依頼を終えたら閉じた受け口に戻す（依頼の外のターン＝スマホ・claude.ai から来た依頼のツールは断られる）。
struct ToolGate<'a> {
    server: &'a mcp_server::McpServer,
    requests: tokio::sync::mpsc::Sender<ToolRequest>,
}

/// 受け口が開いている間の札。手放すと、閉じた受け口に戻す。
struct ToolsOpen<'a>(&'a mcp_server::McpServer);

impl Drop for ToolsOpen<'_> {
    fn drop(&mut self) {
        self.0.set_requests(closed_requests());
    }
}

/// 依頼の間の札。手放すと、CLI が動かしていた組み込みのツールの控えを空にする。
struct TurnRuns(Arc<cli_mcp::Approvals>);

impl Drop for TurnRuns {
    fn drop(&mut self) {
        self.0.end_turn();
    }
}

/// 何も受けない（送るとすぐ失敗する）ツールの受け口。
fn closed_requests() -> tokio::sync::mpsc::Sender<ToolRequest> {
    tokio::sync::mpsc::channel(1).0
}

impl Job<'_> {
    /// 利用枠の置き場の名前（設定フォルダごと）。
    fn usage_key(&self) -> String {
        usage_limit::claude_key(self.config_dir)
    }

    /// CLI が自分で動かすツールの確認の控え（使わせるときだけ）。
    fn approvals(&self) -> Option<Arc<cli_mcp::Approvals>> {
        let gate = self.files.gate.as_ref()?;
        Some(gate.approvals.clone())
    }

    /// 依頼を `stream-json` の行で渡すか（画像を添える・コンテキストを聞く・立ち上げたままにする）。
    fn stream_input(&self) -> bool {
        self.live || self.ask_context || !self.images.is_empty()
    }

    /// 標準入力に書く中身。`stream-json` で渡すときは、聞くこと（コンテキスト・利用枠）の行を前に置きます。
    /// `uuid` は、立ち上げたままの CLI の依頼に付ける印（写しで、この依頼のターンの始まりを見分ける）。
    fn input(&self, prompt: &str, uuid: Option<&str>) -> String {
        if !self.stream_input() {
            return prompt.to_owned();
        }
        let mut input = String::new();
        if self.ask_context {
            input.push_str(&context_request());
        }
        // プランの利用枠も聞く（サーバーに聞くので、設定フォルダごとに間を空ける）。
        if usage_limit::should_ask(&self.usage_key(), crate::store::now_secs()) {
            input.push_str(&usage_limit::claude_request());
        }
        input + &crate::attachment::claude_code_input(prompt, self.images, uuid)
    }

    /// CLI が会話ログを残す起動か（続きから始めるか、親の会話）。残さない起動には `--no-session-persistence` を付ける。
    fn keeps_log(&self, resume: Option<&str>) -> bool {
        resume.is_some() || self.persist
    }

    /// いまの決まり（このオプションを付けるか）での起動の命令。テストで引数を確かめるために使います。
    #[cfg(test)]
    fn command(&self, resume: Option<&str>) -> tokio::process::Command {
        self.command_with(resume, !hook_events_rejected(self.cli))
    }

    /// `hook_events` が偽なら `--include-hook-events` を付けません（このオプションを知らない CLI のため）。
    fn command_with(&self, resume: Option<&str>, hook_events: bool) -> tokio::process::Command {
        let mut command = base_command(self.cli);
        command
            .arg("-p")
            .args(["--output-format", "stream-json"])
            .arg("--verbose")
            .arg("--include-partial-messages");
        if hook_events {
            // hooks の終わり（system/hook_response）を、すべての出来事について出させる（補足の行に出す）。
            command.arg(HOOK_EVENTS_FLAG);
        }
        if self.stream_input() {
            command.args(["--input-format", "stream-json"]);
        }
        // 立ち上げたままの CLI は、こちらの依頼の写しを返させる（依頼の外のターンと、この依頼のターンを見分ける）。
        if self.live {
            command.arg("--replay-user-messages");
        }
        // 内蔵のツールは、読み書き・コマンド（動かす前に tanacode-ex の確認を通す）と、Web 検索（エージェントの設定で
        // 切れる）だけを使わせる。Web 検索は結果を返すだけで、画面にも作業フォルダーにも触れないので、確認しない。
        let allowed_tools = self.files.allowed();
        let mut builtin = allowed_tools.builtin.clone();
        if self.web_search {
            builtin.push(BUILTIN_SEARCH);
        }
        if allowed_tools.mcp {
            builtin.push(TOOL_SEARCH);
        }
        let mut allowed = format!("mcp__{}__*", mcp_server::SERVER_NAME);
        if self.web_search {
            allowed.push(',');
            allowed.push_str(BUILTIN_SEARCH);
        }
        command
            .args(["--tools", &builtin.join(",")])
            .arg("--mcp-config")
            .arg(&self.files.mcp_config)
            // tanacode-ex のツールは CLI 側では確認なしで通し、確認は Permission Engine が行う。
            .arg("--allowedTools")
            .arg(allowed)
            .arg("--disable-slash-commands")
            .arg("--append-system-prompt-file")
            .arg(&self.files.system_prompt);
        // モデルや管理の設定で auto を使えないときは、CLI が default に直して動く。
        let auto = self
            .files
            .gate
            .as_ref()
            .is_some_and(|gate| gate.approvals.allowed.auto.is_some())
            && !auto_rejected(self.cli);
        match &self.files.gate {
            // CLI が自分で動かすツールは、動かす前に必ず tanacode-ex の確認を通す（`cli_mcp`）。利用者の既定のモードに
            // よらず、いつも同じ決まりで聞かせる。
            Some(gate) => command
                .arg("--settings")
                .arg(if auto { &gate.settings } else { &gate.asking })
                .arg("--permission-prompt-tool")
                .arg(format!(
                    "mcp__{}__{}",
                    mcp_server::SERVER_NAME,
                    cli_mcp::PROMPT_TOOL
                ))
                .args([
                    "--permission-mode",
                    if auto { cli_mcp::AUTO_MODE } else { "default" },
                ]),
            // 出力のスタイルは tanacode-ex が親のシステムプロンプトに入れる（`-p` で CLI が設定の `outputStyle` を効かせるかは
            // 公開の文書で確かめられないため）。CLI の側では Default にして、二重に効かせない。
            None => command.args(["--settings", CLI_SETTINGS]),
        };
        // CLI の側の MCP サーバーは、使うと決めた接続でだけつながせる。
        if !allowed_tools.mcp {
            command.arg("--strict-mcp-config");
        }
        // 立ち上げたままの会話では、上限を依頼ごとに数え直すのか会話を通して数えるのかが公開の文書に無いので、付けない
        // （tanacode も会話の起動には付けていない）。人が止めるのは `interrupt` で行う。
        if !self.live {
            command.args(["--max-turns", &MAX_STEPS.to_string()]);
        }
        if self.model != DEFAULT_MODEL {
            command.args(["--model", self.model]);
        }
        if let Some(effort) = self.effort {
            command.args(["--effort", effort]);
        }
        // 利用者が接続に決めた設定フォルダのログインを使う。決めていなければ環境のまま。
        with_config_dir(&mut command, self.config_dir);
        match resume {
            Some(id) => {
                command.args(["--resume", id]);
            }
            None if !self.keeps_log(resume) => {
                command.arg("--no-session-persistence");
            }
            None => {}
        }
        for (name, value) in cli_env(&|name| std::env::var_os(name)) {
            // CLI の側の MCP サーバーも使うときは、数が多くなりうるので、探して読み込む形を CLI の決まりのままにする
            // （tanacode-ex のツールは `alwaysLoad` で前もって見せる）。
            if allowed_tools.mcp && name == TOOL_SEARCH_ENV {
                continue;
            }
            command.env(name, value);
        }
        if !allowed_tools.builtin.is_empty() {
            command.envs(cli_mcp::BUILTIN_ENV);
        }
        command
            .current_dir(self.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // unix では、手放したときにプロセスグループの見張り（`Io` の止め方）が、待ってから SIGTERM・SIGKILL を送る。
            // ここで手放すとすぐ SIGKILL になり、会話ログを書き終えるのを待てないので、見張りの無い所でだけ付ける。
            .kill_on_drop(cfg!(not(unix)));
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// CLI を起動します。CLI のファイルが書き換えの途中（更新中など）で起動できないときは、少し待ってやり直します。
    async fn spawn(
        &self,
        resume: Option<&str>,
        hook_events: bool,
    ) -> std::io::Result<tokio::process::Child> {
        let mut tries = 0;
        loop {
            match self.command_with(resume, hook_events).spawn() {
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 10 =>
                {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                result => return result,
            }
        }
    }

    /// CLI を起動し、終わるまで出力を追います。`--include-hook-events` を知らない CLI だと分かったら、
    /// このオプションを付けずに起動し直し、このアプリの間はその CLI（場所と版）には付けません。
    async fn attempt(
        &self,
        prompt: &str,
        resume: Option<&str>,
        history: &mut Vec<Message>,
        (tx, seen): (&crate::runtime::UiSender, &Seen),
        mut found: Option<&mut Option<String>>,
    ) -> Result<(Done, Option<Io>), Failure> {
        // 始める前の控え（再開する会話の ID か、無し）。やり直すときはここに戻す。
        let before = found.as_deref().cloned().flatten();
        loop {
            let hook_events = !hook_events_rejected(self.cli);
            let result = self
                .attempt_once(
                    prompt,
                    resume,
                    history,
                    (tx, seen),
                    (hook_events, found.as_deref_mut()),
                )
                .await;
            // どちらも覚えるので、断られるのは 1 回ずつ。
            match &result {
                Err(failure) if failure.error.is::<HookEventsRejected>() => {
                    remember_hook_events_rejected(self.cli);
                }
                Err(failure) if failure.error.is::<AutoRejected>() => {
                    remember_auto_rejected(self.cli);
                }
                _ => return result,
            }
            // 断られた会話の ID を控えに残さない（次が ID を出す前に区切りで止まったとき、断られた会話を --resume
            // しないように）。
            if let Some(slot) = found.as_deref_mut() {
                (*slot).clone_from(&before);
            }
        }
    }

    /// CLI を起こし、やり取りの口を作ります（まだ依頼は書かない）。立ち上げたままなら出力の読み手を立て（補足の行は
    /// `notices` へ）、Remote Control を入れていれば、つなぐ頼みを書く（答えは読み手が受ける）。
    async fn open(
        &self,
        resume: Option<&str>,
        hook_events: bool,
        notices: Option<&crate::runtime::UiSender>,
    ) -> Result<Io> {
        let mut child = self.spawn(resume, hook_events).await.map_err(|error| {
            let message = format!("Claude Code CLI を起動できません: {error}");
            super::refused(Cause::Elsewhere, message)
        })?;
        // 中断されたときに、CLI が起動したプロセスごと止める。
        let group = tools::ProcessGroupGuard::new(&child, self.cli.as_os_str());
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_reader = child
            .stderr
            .take()
            .map(|pipe| tokio::spawn(keep_tail(pipe, stderr.clone())));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Claude Code CLI の出力を読み取れません。"))?;
        let stdin = child.stdin.take();
        let (stdin, lines) = if self.live {
            let remote = self.remote.clone().unwrap_or_default();
            // 標準入力は書き手のタスクが持つ（依頼・止める要求・Remote Control の入れ切りを来た順に書く）。
            // 入れていれば、起こしてすぐ つなぐ頼みを書き、そのあとの入れ切りも見張る（`watch_remote`）。
            let stdin = stdin.map(|stdin| {
                let (input, ended) = claude_live::spawn_input(stdin);
                claude_live::watch_remote(remote.clone(), input.downgrade(), ended);
                input
            });
            let lines = claude_live::Output::Shared(claude_live::Shared::spawn(
                stdout,
                remote,
                notices.cloned(),
                stdin
                    .as_ref()
                    .map(tokio::sync::mpsc::UnboundedSender::downgrade),
                self.admit.clone(),
            ));
            let stdin = stdin.map(Stdin::Live);
            (stdin, lines)
        } else {
            let lines = claude_live::Output::Direct(BufReader::new(stdout).lines());
            (stdin.map(Stdin::Direct), lines)
        };
        Ok(Io {
            stdin,
            process: Some(Process {
                _group: group,
                child,
            }),
            lines,
            stderr,
            stderr_reader,
            broken: false,
        })
    }

    /// CLI を 1 回起動し、終わるまで出力を追います。手放すと（中断されると）CLI も止まります。
    /// `found` には、CLI 側の会話の ID が分かった時点で入れます。
    async fn attempt_once(
        &self,
        prompt: &str,
        resume: Option<&str>,
        history: &mut Vec<Message>,
        (tx, seen): (&crate::runtime::UiSender, &Seen),
        (hook_events, found): (bool, Option<&mut Option<String>>),
    ) -> Result<(Done, Option<Io>), Failure> {
        let fail = |error: anyhow::Error| Failure {
            error,
            started: false,
        };
        let mut io = self
            .open(resume, hook_events, Some(tx))
            .await
            .map_err(fail)?;
        match self
            .turn(
                &mut io,
                prompt,
                resume,
                history,
                (tx, seen),
                (hook_events, found),
            )
            .await
        {
            Ok(done) => Ok((done, self.live.then_some(io))),
            Err(failure) => Err(failure),
        }
    }

    /// 動いている CLI に依頼を 1 つ書き、結果（`result`）が出るまで出力を追います。立ち上げたままでないときは、
    /// 書いたら標準入力を閉じます（CLI はその依頼を終えると止まる）。`found` には、CLI 側の会話の ID が分かった時点で入れます。
    async fn turn(
        &self,
        io: &mut Io,
        prompt: &str,
        resume: Option<&str>,
        history: &mut Vec<Message>,
        out: (&crate::runtime::UiSender, &Seen),
        found: (bool, Option<&mut Option<String>>),
    ) -> Result<Done, Failure> {
        let result = self
            .read_turn(io, prompt, resume, history, out, found)
            .await;
        if io.broken {
            drop(io.close());
        }
        result
    }

    /// 先のターンの答えを会話に足し、次のターンを読む状態に替えます。先のターンの状態を返します。
    fn next_turn<'s>(
        &'s self,
        stream: &mut StreamState<'s>,
        history: &mut Vec<Message>,
    ) -> StreamState<'s> {
        if let Some(outcome) = stream.result.as_ref().filter(|outcome| !outcome.is_error) {
            push_answer(history, &outcome.text);
        }
        let mut next =
            StreamState::new(self.label, self.usage_key()).with_approvals(self.approvals());
        next.unknown = stream.unknown.clone();
        next.session_id = stream.session_id.clone();
        // 使った量（コンテキストの大きさ・量・キャッシュの読み書き）は、先に読んだターンの分も持ち越す。
        next.usage = stream.usage;
        // CLI の会話はもう進んだ（何も出ないうちの失敗として起こし直さない）。
        next.started = true;
        std::mem::replace(stream, next)
    }

    /// `turn` の中身。
    async fn read_turn(
        &self,
        io: &mut Io,
        prompt: &str,
        resume: Option<&str>,
        history: &mut Vec<Message>,
        (tx, seen): (&crate::runtime::UiSender, &Seen),
        (hook_events, mut found): (bool, Option<&mut Option<String>>),
    ) -> Result<Done, Failure> {
        // 立ち上げたままの CLI なら、書く前に依頼の間に入る（スマホから来たターンの途中なら、その終わりを待つ。
        // 前の依頼が読み残した行は捨てる）。札を手放すまでの行だけが、この依頼の出力。
        // 待つ間に人が止めたら、依頼を書かずに「止めた」で終える（CLI もスマホのターンも止めない。会話の ID は残す）。
        // 依頼には印（uuid）を付け、その写しより前に来たターンの行は、ほかから来た依頼のターンとして分ける。
        let uuid = self.live.then(|| uuid::Uuid::new_v4().to_string());
        let _active = match &mut io.lines {
            // スマホ・claude.ai から来た依頼: CLI が始めているターンを引き取り、取っておいた行から読む（依頼は書かない）。
            claude_live::Output::Shared(shared) if self.adopt => match shared.adopt(tx) {
                Ok(active) => Some(active),
                // 引き取る前に、読み手があきらめていた（CLI が閉じかけた・取っておける量を超えた・アーカイブした）。
                Err(claude_live::NoTurn) => {
                    return Err(Failure {
                        error: anyhow!(crate::locale::text("remote_adopt_gone")),
                        started: false,
                    });
                }
            },
            claude_live::Output::Shared(shared) => {
                match shared
                    .begin(tx, self.interrupts.clone(), uuid.clone())
                    .await
                {
                    Ok(active) => Some(active),
                    Err(claude_live::Stopped) => {
                        // 会話の ID は、読み手が知った今の ID を残す（無ければ続けていた ID）。
                        return Ok(Done {
                            answer: String::new(),
                            session_id: shared.session_id().or_else(|| resume.map(str::to_owned)),
                            usage: Usage::default(),
                            interrupted: true,
                        });
                    }
                }
            }
            claude_live::Output::Direct(_) => None,
        };
        // 依頼の間だけ、ツールの受け口を通す（札を手放すと閉じた受け口に戻す）。
        let _tools = self.tools.as_ref().map(|gate| {
            gate.server.set_requests(gate.requests.clone());
            ToolsOpen(gate.server)
        });
        // 書くのと読むのを同時に進める（大きな画像を書いている間に、CLI の出力が詰まらないように）。
        // 立ち上げたままなら、書き手のタスクに渡す（書き終えるのを待たない）。
        let input = self.input(prompt, uuid.as_deref());
        let writer = match io.stdin.take() {
            // 引き取ったターンには、依頼を書かない（CLI はもうそのターンを進めている）。
            Some(stdin) if self.adopt => {
                io.stdin = Some(stdin);
                None
            }
            Some(Stdin::Direct(mut stdin)) => Some(tokio::spawn(async move {
                let _ = stdin.write_all(input.as_bytes()).await;
                let _ = stdin.flush().await;
                let _ = stdin.shutdown().await;
            })),
            Some(Stdin::Live(sender)) => {
                // 書けなければ持たない（次の依頼で使い回さない）。
                if sender.send(input).is_ok() {
                    io.stdin = Some(Stdin::Live(sender));
                }
                None
            }
            None => None,
        };
        // 失敗の文には、この依頼を始めてからの標準エラーだけを使う（立ち上げたままだと、前の依頼の分が残っている）。
        io.stderr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        let gate = match &io.lines {
            claude_live::Output::Shared(shared) => Some(shared.steers()),
            claude_live::Output::Direct(_) => None,
        };
        let lines = &mut io.lines;
        // ほかの欄と同時に借りるので、メソッド（`Io::child`）でなく欄から取る。
        let child = &mut io
            .process
            .as_mut()
            .expect("止めたあとの CLI は使わない")
            .child;
        let stderr = &io.stderr;
        // 結果の来なかった組み込みのツールの呼び出しは、ターンの終わりに手放す。
        let approvals = self.approvals();
        let _runs = approvals.clone().map(TurnRuns);
        let mut stream = StreamState::new(self.label, self.usage_key()).with_approvals(approvals);
        stream.unknown = seen.clone();
        // 画面に知らせた会話の ID（同じ ID を何度も送らない）。
        let mut reported: Option<String> = None;
        // 人が止めたか（立ち上げたままのときだけ見張る）。止めたら CLI に `interrupt` を送り、ターンの終わり（result）を待つ。
        let mut interrupts = self.interrupts.clone();
        let mut interrupted = false;
        let stdin = &io.stdin;
        // 先に読んでいるスマホ・claude.ai からのターンの途中か（`claude_live::REMOTE_TURN_MARK`）と、その間だけ会話から
        // 取り出しておく人の依頼。
        let mut ahead = false;
        let mut own: Option<usize> = None;
        // CLI が人の依頼を取り込まずに捨てた（`command_lifecycle` の cancelled・discarded）。
        let mut dropped = false;
        // 作業の途中で書き、まだ行方が分からない依頼。
        let mut held = match self.steers {
            Some(steers) => Some(steers.lock().await),
            None => None,
        };
        let mut nobody = None;
        let steers = held.as_deref_mut().unwrap_or(&mut nobody);
        let mut pending: Option<super::Written> = None;
        // CLI が `init` で答えるまでは分からない。
        let mut cancels_queued: Option<bool> = None;
        // この依頼のターンの答えが出た。
        let mut own_ended = false;
        // 答えの出た、この依頼のターン。途中の依頼の行方を待つ間に、スマホのターンが先に始まったときだけ、ここに取っておく。
        let mut answered: Option<StreamState<'_>> = None;
        let mut settle_until: Option<tokio::time::Instant> = None;
        loop {
            // 答えが出ても、届いていない途中の依頼があれば、CLI がそこから次のターンを始めるので読み続ける。
            if (stream.result.is_some() || answered.is_some()) && !ahead {
                own_ended = true;
                if pending.is_none() {
                    if let Some(mut own) = answered {
                        own.session_id = stream.session_id.take().or(own.session_id);
                        own.usage = stream.usage;
                        stream = own;
                    }
                    break;
                }
                settle_until.get_or_insert_with(|| tokio::time::Instant::now() + STEER_SETTLE);
            } else {
                settle_until = None;
            }
            let next = tokio::select! {
                next = lines.next_line() => next,
                steer = super::next_steer(steers), if pending.is_none() => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let refused = match &gate {
                        _ if interrupted => Some(super::Taken::NotNow),
                        _ if cancels_queued == Some(false) => Some(super::Taken::Unsupported),
                        Some(gate) if cancels_queued.is_some() => match gate.expect(&id) {
                            Ok(()) => None,
                            Err(claude_live::Closed::NotNow) => Some(super::Taken::NotNow),
                            Err(claude_live::Closed::NoEcho) => Some(super::Taken::Unsupported),
                        },
                        _ => Some(super::Taken::NotNow),
                    };
                    if let Some(refused) = refused {
                        let _ = steer.answer.send(refused);
                        continue;
                    }
                    if let Some(Stdin::Live(sender)) = stdin {
                        self.handover.passed_written();
                        let _ = sender.send(crate::attachment::claude_code_steer(&steer.prompt, &steer.images, &id));
                    }
                    pending = Some(super::Written { id, answer: Some(steer.answer) });
                    continue;
                }
                () = async {
                    match settle_until {
                        Some(until) => tokio::time::sleep_until(until).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.handover.passed_unknown();
                    pending = None;
                    io.broken = true;
                    continue;
                }
                changed = async {
                    match interrupts.as_mut() {
                        Some(receiver) => receiver.changed().await,
                        None => std::future::pending().await,
                    }
                }, if !interrupted => {
                    interrupted = true;
                    if changed.is_err() {
                        interrupts = None;
                        continue;
                    }
                    // 止める要求を、依頼のあとに書く（書き手が来た順に書く）。
                    if let Some(Stdin::Live(sender)) = stdin {
                        if let Some(written) = &pending {
                            let _ = sender.send(withdraw_request(&written.id));
                        }
                        let _ = sender.send(interrupt_request(false));
                    }
                    continue;
                }
            };
            let line = match next {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) => {
                    return Err(Failure {
                        error: anyhow!("Claude Code CLI の出力を読み込めません: {error}"),
                        started: stream.started,
                    });
                }
            };
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            // 人の依頼より先に CLI が始めた、スマホ・claude.ai からのターン（読み手の印）。CLI はそのターンを先に進める
            // ので、この依頼の中で先に読む。会話では人の依頼の前に置き（人の依頼を取り出し、そのターンの答えのあとに
            // 戻す）、画面にも先に出す（`UiEvent::RemoteSection`）。ツールは、この依頼の受け口と確認を通る。
            if let Some(remote_prompt) = claude_live::remote_turn(&event) {
                // 人の依頼は会話から取り出さない（途中で手放されても、会話の記録から消えない）。位置だけ控え、
                // そのターンの答えのあとで終わりへ動かす。
                if stream.result.is_some() {
                    // この依頼の答えはもう出ている。途中の依頼より先に、スマホのターンが始まった。
                    answered = Some(self.next_turn(&mut stream, history));
                } else if own.is_none() && answered.is_none() {
                    own = history
                        .last()
                        .filter(|message| message.user_text().is_some())
                        .map(|_| history.len() - 1);
                }
                if !remote_prompt.is_empty() {
                    history.push(Message::User(remote_prompt.clone()));
                }
                ahead = true;
                let _ = tx.send(UiEvent::RemoteSection(remote_prompt));
                continue;
            }
            // 途中で書いた依頼の行方（読み手の印）。
            if let Some(steered) = claude_live::steered(&event) {
                let Some(mut written) = pending.take() else {
                    continue;
                };
                match steered {
                    claude_live::Steered::Arrived => {
                        let own = if stream.result.is_some() {
                            Some(self.next_turn(&mut stream, history))
                        } else {
                            answered.take()
                        };
                        // 続くターンの答えで終わるので、この依頼のターンの失敗はここで見せる。
                        if let Some(failed) = own
                            .and_then(|own| own.result)
                            .filter(|outcome| outcome.is_error && !interrupted)
                        {
                            let _ = tx.send(UiEvent::Aside(Aside::new(
                                AsideKind::Warning,
                                &failed.describe(),
                                "",
                            )));
                        }
                        // 先のターンに送った止める要求は、ここから始まるターンには効かない。
                        if interrupted
                            && settle_until.is_some()
                            && let Some(Stdin::Live(sender)) = stdin
                        {
                            let _ = sender.send(interrupt_request(false));
                        }
                        self.handover.passed_arrived(history);
                    }
                    claude_live::Steered::Dropped => self.handover.passed_unknown(),
                }
                written.received();
                continue;
            }
            if let Some(written) = pending.as_mut() {
                if withdrawn(&event, &written.id) {
                    self.handover.passed_back(false);
                    written.received();
                    pending = None;
                } else if cannot_withdraw(&event) {
                    if let Some(Stdin::Live(sender)) = stdin {
                        let _ = sender.send(interrupt_request(true));
                    }
                    continue;
                } else if event["type"] == LIFECYCLE && event["command_uuid"] == written.id.as_str()
                {
                    // 止めて取り消した物は、取り下げか止める要求の答えを待つ。
                    if event["state"] == LIFECYCLE_CANCELLED && !interrupted {
                        self.handover.passed_unknown();
                        written.received();
                        pending = None;
                    } else {
                        written.received();
                    }
                    continue;
                }
            }
            // 人の依頼（順番待ちの発言）の行方（`command_lifecycle`。tanacode と同じく、写しの印で見分ける）。
            if event["type"] == LIFECYCLE
                && uuid.is_some()
                && event["command_uuid"].as_str() == uuid.as_deref()
            {
                match event["state"].as_str() {
                    // 人の依頼のターンが始まった。先に読んでいたターンの途中で人が止めていたら、ここで止める要求を
                    // 送り直す（先に送った要求は、先のターンにしか効かない）。
                    Some(LIFECYCLE_STARTED) if interrupted => {
                        self.handover.taken();
                        if let Some(Stdin::Live(sender)) = stdin {
                            let _ = sender.send(interrupt_request(false));
                        }
                    }
                    // CLI が人の依頼を取り込まずに捨てた（止めたときなど）。人の依頼の答えは来ないので、待ち続けず
                    // 「止めた」で終える（先に読んでいるターンの途中なら、その答えまで読んでから）。答えが失敗か中断で
                    // 出たあとにも `cancelled` が来るが、それは捨てたのではない。
                    Some(LIFECYCLE_CANCELLED | LIFECYCLE_DISCARDED) if !own_ended => dropped = true,
                    Some(LIFECYCLE_STARTED) => self.handover.taken(),
                    _ => {}
                }
                if dropped && !ahead {
                    break;
                }
                continue;
            }
            if event["type"] == LIFECYCLE {
                continue;
            }
            let before = history.len();
            if let Some(note) = cli_mcp::accepted_note(&event) {
                self.handover.news_entered(&note);
            }
            if stream.opens_output(&event) {
                if !hook_events {
                    self.handover.assume_shown();
                }
                // 先に読んでいるスマホのターンの答えなら、この依頼はまだ渡っていない（読んだツールの結果だけが渡った）。
                if ahead {
                    self.handover.spoke();
                } else {
                    self.handover.answering();
                }
            }
            stream.apply(&event, history, tx);
            self.handover
                .recorded(history.get(before..).unwrap_or_default());
            // 止めたときに捨てる結果は、断りの文に替えて出す（Claude Code 2.1.358 を偽の API につないで確かめた）。
            self.handover.shown_is_kept();
            // CLI が依頼を読んで、そのターンを始めた（`init` は依頼を読んだあとに、ターンごとに出る）。標準入力に書き終えた
            // だけでは、CLI が読む前に止まったかもしれないので、これを待つ。
            if !ahead
                && event["type"] == "system"
                && event["subtype"] == "init"
                && stream.fatal.is_none()
            {
                self.handover.taken();
            }
            // スマホのターンを先に読んでいる間の `init` でも、同じ CLI なので分かる。
            if event["type"] == "system" && event["subtype"] == "init" {
                let known = event["capabilities"].as_array();
                cancels_queued =
                    Some(known.is_some_and(|all| all.iter().any(|it| it == CANCELS_QUEUED)));
            }
            // 先に読んだスマホのターンの答え。会話に足し、人の依頼を終わりへ動かして、人の依頼のターンを読み続ける。
            if ahead && stream.result.is_some() {
                self.next_turn(&mut stream, history);
                if let Some(at) = own.take().filter(|at| *at < history.len()) {
                    let message = history.remove(at);
                    history.push(message);
                    self.handover.moved(history.len() - 1);
                }
                ahead = false;
                if dropped {
                    let _ = tx.send(UiEvent::RemoteSectionEnded);
                    break;
                }
                let _ = tx.send(UiEvent::RemoteSectionEnded);
                continue;
            }
            // CLI 側の会話の ID が分かったら（変わったら）、画面にも知らせて控えさせる。中止や失敗で再開できなく
            // なっても、その会話を「tanacode-ex が動かした会話」として取り込みの候補から外せるように。
            // 会話ログを残さない起動（子エージェント）の会話は候補に出ないので、知らせない。
            if self.keeps_log(resume)
                && let Some(id) = stream.session_id.as_ref()
                && reported.as_ref() != Some(id)
            {
                reported = Some(id.clone());
                super::show_provider_conversation(tx, crate::ProviderKind::Claude, id);
            }
            // CLI 側の会話の ID が分かったら、すぐ控える。区切りで止めたとき（アップデートの前）に、
            // ターンの終わりを待たずにこの会話を再開できるように。
            if let (Some(slot), Some(id)) = (found.as_deref_mut(), stream.session_id.as_ref())
                && slot.as_ref() != Some(id)
            {
                *slot = Some(id.clone());
            }
            if stream.fatal.is_some() {
                break;
            }
        }
        // 出力が途切れた・ツールにつながらなかった。
        if pending.is_some() {
            self.handover.passed_unknown();
        }
        // 先に読んでいたスマホのターンの途中で終わったときも、人の依頼は会話の元の位置に残っている（落とさない）。
        // CLI が人の依頼を捨てた。人の依頼の答えは来ないので、「止めた」で終える（会話の ID は残す）。
        if dropped {
            return Ok(Done {
                answer: String::new(),
                session_id: stream.session_id,
                usage: stream.usage,
                interrupted: true,
            });
        }
        if let Some(message) = stream.fatal.take() {
            // ツールにつながらなかった（依頼の中身のせいではない）。
            return Err(Failure {
                error: super::refused(Cause::Elsewhere, message),
                started: stream.started,
            });
        }
        // 依頼ごとの起動なら、依頼を書き終えるのを待つ（書いたら標準入力を閉じている）。
        if let Some(writer) = writer {
            let _ = writer.await;
        }
        // 人が止めて CLI がターンを終えたなら、結果の中身（中断のエラーなど）にかかわらず、CLI は次の依頼を待っている。
        // 会話の ID を残し、置き場に戻す（Runtime は「止めた」として扱い、続きへ進まない）。
        // 止めたときにちょうどターンが終わっていた（success）なら、その答えは今までどおり会話に足す。
        if interrupted && let Some(outcome) = stream.result.take() {
            if !outcome.is_error {
                push_answer(history, &outcome.text);
            }
            return Ok(Done {
                answer: outcome.text,
                session_id: stream.session_id,
                usage: stream.usage,
                interrupted: true,
            });
        }
        // 立ち上げたままで結果が出たなら、CLI は次の依頼を待っているので、終わりを待たない。
        // そうでなければ、結果が出ても後始末が長引いたら待ち続けない（手放すときに止まる）。
        let status = if self.live && stream.result.is_some() {
            None
        } else {
            tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .ok()
                .and_then(|status| status.ok())
        };
        let started = stream.started;
        match stream.result.take() {
            Some(outcome) if !outcome.is_error => {
                push_answer(history, &outcome.text);
                Ok(Done {
                    answer: outcome.text,
                    session_id: stream.session_id,
                    usage: stream.usage,
                    interrupted: false,
                })
            }
            Some(outcome) => Err(Failure {
                error: match stream.limit_hit(&outcome.describe(), crate::store::now_secs()) {
                    Some(hit) => anyhow::Error::new(hit),
                    None => super::refused(stream.cause, stream.explain(outcome.describe())),
                },
                started,
            }),
            None => {
                // 理由を取りこぼさないよう、標準エラーを読み終えるのを少しだけ待つ。
                if let Some(reader) = io.stderr_reader.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
                }
                let code = status
                    .and_then(|status| status.code())
                    .map(|code| format!("終了コード {code}"))
                    .unwrap_or_else(|| "終了コード不明".to_owned());
                let detail = String::from_utf8_lossy(
                    &stderr
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                )
                .trim()
                .to_owned();
                if !started && rejects_auto(&detail) && !auto_rejected(self.cli) {
                    return Err(Failure {
                        error: anyhow::Error::new(AutoRejected),
                        started,
                    });
                }
                // 何も出ないうちに、hooks の出来事を出させるオプションを知らないと言って終わった。
                if hook_events && !started && rejects_hook_events(&detail) {
                    return Err(Failure {
                        error: anyhow::Error::new(HookEventsRejected),
                        started,
                    });
                }
                let mut message =
                    format!("Claude Code CLI が結果を返さずに終了しました（{code}）。");
                if !detail.is_empty() {
                    message.push('\n');
                    message.push_str(&tools::truncate_chars(&detail, 1_000));
                }
                Err(Failure {
                    error: anyhow!(stream.explain(message)),
                    started,
                })
            }
        }
    }
}

struct Outcome {
    is_error: bool,
    subtype: String,
    text: String,
}

impl Outcome {
    fn describe(&self) -> String {
        if self.subtype == "error_max_turns" {
            return format!("モデルの応答とツールの実行が上限の {MAX_STEPS} 回を超えました。");
        }
        if self.text.is_empty() {
            format!("Claude Code CLI が失敗しました（{}）。", self.subtype)
        } else {
            self.text.clone()
        }
    }
}

/// 知っていて、使わずに見送る出来事の種類（`type`）。これ以外の知らない種類は補足の行に出します。
const KNOWN_TYPES: [&str; 10] = [
    "control_request",
    "control_cancel_request",
    "keep_alive",
    "tool_progress",
    "tool_use_summary",
    "auth_status",
    "prompt_suggestion",
    "conversation_reset",
    "streamlined_text",
    "streamlined_tool_use_summary",
];
/// 知っていて、使わずに見送る system の知らせ（`subtype`）。
const KNOWN_SYSTEM: [&str; 14] = [
    "init",
    "hook_started",
    // 何も書かずに成功した hooks（`system_aside` が出さないもの）。
    "hook_response",
    "hook_progress",
    "compact_boundary",
    "status",
    "task_started",
    "task_progress",
    "task_updated",
    "task_notification",
    "commands_changed",
    "files_persisted",
    "bridge_state",
    "elicitation_complete",
];
/// 知っている、少しずつ届く形の出来事（`stream_event` の中の `type`）。
const KNOWN_STREAM: [&str; 8] = [
    "message_start",
    "message_delta",
    "message_stop",
    "content_block_start",
    "content_block_delta",
    "content_block_stop",
    "ping",
    "error",
];
/// 知っている、中身の続き（`content_block_delta` の `delta.type`）。
const KNOWN_DELTAS: [&str; 5] = [
    "text_delta",
    "thinking_delta",
    "input_json_delta",
    "signature_delta",
    "citations_delta",
];

/// 起動のたびに動く hooks の出来事（`hook_event`）。失敗したときだけ補足の行に出します。
const STARTUP_HOOKS: [&str; 2] = ["SessionStart", "Setup"];

/// system の知らせのうち、補足の行に出すもの（警告・予備のモデル・やり直し・hooks の結果）。
/// 何も書かずに成功した hooks は出しません（すべての出来事の hooks が届くので、出すと会話が埋まる）。
fn system_aside(subtype: &str, event: &Value) -> Option<Aside> {
    let text = |key: &str| event[key].as_str().unwrap_or_default().trim();
    match subtype {
        "notification" => {
            let message = text("text");
            // 2 行以上なら、開いたときに全文を出す。
            let detail = if message.lines().count() > 1 {
                message
            } else {
                ""
            };
            Some(Aside::new(AsideKind::Warning, message, detail))
        }
        "model_refusal_fallback" => {
            let name = format!("{} → {}", text("original_model"), text("fallback_model"));
            Some(Aside::new(AsideKind::Fallback, &name, ""))
        }
        "api_retry" => {
            let name = format!(
                "{} ({}/{})",
                text("error"),
                event["attempt"].as_u64().unwrap_or_default(),
                event["max_retries"].as_u64().unwrap_or_default()
            );
            Some(Aside::new(AsideKind::Retry, &name, ""))
        }
        "hook_response" => {
            let outcome = event["outcome"].as_str();
            // HTTP のフックでは、`exit_code` に HTTP の番号（200 など）が入る。
            let http_ok = |code: i64| outcome == Some("success") && (200..300).contains(&code);
            let failed = event["exit_code"]
                .as_i64()
                .is_some_and(|code| code != 0 && !http_ok(code))
                || outcome.is_some_and(|outcome| outcome != "success");
            // output と stdout が同じ中身なら 1 回だけ出す。
            let detail = ["output", "stdout", "stderr"]
                .into_iter()
                .filter(|key| {
                    !text(key).is_empty() && !(*key == "stdout" && text(key) == text("output"))
                })
                .map(|key| format!("{key}:\n{}", text(key)))
                .collect::<Vec<_>>()
                .join("\n\n");
            // 起動のたびに動く hooks は、失敗したときだけ出す（会話のたびに同じ行が並ぶため）。
            let every_start = STARTUP_HOOKS.contains(&text("hook_event"));
            if !failed && (detail.is_empty() || every_start) {
                return None;
            }
            let kind = match outcome {
                _ if failed => AsideKind::HookFailed,
                // 成否の欄が無い版の CLI では、成功とも失敗とも決めない。
                None => AsideKind::HookUnknown,
                Some(_) => AsideKind::Hook,
            };
            Some(Aside::new(kind, text("hook_name"), &detail))
        }
        _ => None,
    }
}

/// CLI が失敗を知らせる合成の発言の `error`（Agent SDK の `SDKAssistantMessageError`）から見分けたわけ。
fn cause_of_name(name: &str) -> Cause {
    match name {
        "invalid_request" => Cause::Content,
        // 429・401・529 にあたる名前だけ。ほか（サーバーの失敗・権限・モデルの名前など）は、中身のせいのこともある。
        "rate_limit" | "authentication_failed" | "overloaded" => Cause::Elsewhere,
        "server_error" | "billing_error" => Cause::LikelyElsewhere,
        _ => Cause::Unknown,
    }
}

/// `stream-json` の出来事を、共通の会話（`Message`）と画面への出来事（`UiEvent`）に直します。
struct StreamState<'a> {
    label: &'a str,
    session_id: Option<String>,
    /// いま書き足しているモデルの発言（CLI は 1 つの発言を、中身のまとまりごとに分けて流す）。
    message_id: Option<String>,
    /// いまの発言の文を、少しずつ届く形（`stream_event`）で受け取ったか。
    streamed: bool,
    /// いまの発言の考え（thinking）を、少しずつ届く形で受け取ったか。
    streamed_thinking: bool,
    /// このターンで補足の行に出した、知らない出来事の名前（同じものは 1 回だけ出す）。
    unknown: Seen,
    /// 直前に文を出したまま、次の発言が始まった。文をつなげる前に行を空ける。
    wrote_text: bool,
    pending_break: bool,
    tool_names: HashMap<String, String>,
    /// 実行中の内蔵の Web 検索の ID。
    searches: std::collections::HashSet<String>,
    /// ツールを探して読み込む内蔵のツール（`TOOL_SEARCH`）の呼び出しの ID。CLI の中だけの段取りなので、画面にも会話にも
    /// 残さない。
    tool_searches: std::collections::HashSet<String>,
    /// 実行中の、CLI の側の MCP サーバーのツールの呼び出し（ID から、CLI が見せている名前）。
    cli_calls: HashMap<String, String>,
    /// 実行中の、CLI の組み込みのツール（読み書き・コマンド）の呼び出しの ID。
    builtin_calls: HashSet<String>,
    /// CLI が自分で動かすツールの確認の控え（使わせるときだけ）。
    approvals: Option<Arc<cli_mcp::Approvals>>,
    started: bool,
    auth_failed: bool,
    /// 利用枠に当たった知らせ（`rate_limit_event` の `rejected`）の、戻る時刻と枠。
    limit_rejected: Option<(Option<u64>, Option<usage_limit::Window>)>,
    /// CLI が利用枠に当たったと知らせる合成の発言（`error: rate_limit`）を出した。
    rate_limited: bool,
    /// 失敗のわけ（合成の発言の `error` と、結果の `api_error_status`・`terminal_reason`）。
    cause: Cause,
    fatal: Option<String>,
    result: Option<Outcome>,
    usage: Usage,
    /// 利用枠の置き場の名前（`usage_limit::claude_key`）。
    usage_key: String,
    /// 実際に動いているモデルの ID（`init` の知らせ。別名の「opus」や既定も、ここでは本当の ID）。
    model: Option<String>,
}

impl<'a> StreamState<'a> {
    fn new(label: &'a str, usage_key: String) -> Self {
        Self {
            model: None,
            label,
            session_id: None,
            message_id: None,
            streamed: false,
            streamed_thinking: false,
            unknown: Seen::default(),
            wrote_text: false,
            pending_break: false,
            tool_names: HashMap::new(),
            searches: std::collections::HashSet::new(),
            tool_searches: std::collections::HashSet::new(),
            cli_calls: HashMap::new(),
            builtin_calls: HashSet::new(),
            approvals: None,
            started: false,
            auth_failed: false,
            limit_rejected: None,
            rate_limited: false,
            cause: Cause::Unknown,
            fatal: None,
            result: None,
            usage: Usage::default(),
            usage_key,
        }
    }

    fn with_approvals(self, approvals: Option<Arc<cli_mcp::Approvals>>) -> Self {
        Self { approvals, ..self }
    }

    fn apply(&mut self, event: &Value, history: &mut Vec<Message>, tx: &crate::runtime::UiSender) {
        if let Some(id) = event["session_id"].as_str().filter(|id| !id.is_empty()) {
            self.session_id = Some(id.to_owned());
        }
        match event["type"].as_str().unwrap_or_default() {
            "system" => self.system(event, tx),
            "rate_limit_event" => {
                if let Some(rejected) = usage_limit::claude_rejected(event) {
                    self.limit_rejected = Some(rejected);
                }
                if let Some(report) = usage_limit::claude_rate_limit_event(event) {
                    usage_limit::update(&self.usage_key, report, crate::store::now_secs());
                }
            }
            "control_response" => {
                if let Some(report) = usage_limit::claude_usage_response(event) {
                    usage_limit::update(&self.usage_key, report, crate::store::now_secs());
                }
                if let Some((window, tokens)) = context_response(event) {
                    self.usage.window = Some(window);
                    // 依頼の前の量。モデルが答えたら、そのときの量で置き換わる。
                    self.usage.tokens = self.usage.tokens.or(tokens);
                }
            }
            "result" => {
                let text = event["result"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        event["errors"].as_array().map(|errors| {
                            errors
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    })
                    .unwrap_or_default();
                // 同じ依頼の中で先に読んだスマホのターンの分があれば、足す（依頼の全体の量）。
                if let Some(cache) = cache_usage(&event["usage"]) {
                    self.usage.cache = Some(match self.usage.cache {
                        Some(before) => crate::provider::CacheUsage {
                            read: before.read.saturating_add(cache.read),
                            created: before.created.saturating_add(cache.created),
                            input: before.input.saturating_add(cache.input),
                        },
                        None => cache,
                    });
                }
                // HTTP の番号があれば、合成の発言の名前より確か（番号でも分からなければ、名前のまま）。
                if event["terminal_reason"] == "prompt_too_long" {
                    self.cause = Cause::ContextFull;
                } else if let Some(status) = event["api_error_status"].as_u64() {
                    let status = u16::try_from(status).unwrap_or_default();
                    let cause = super::cause_of_status(status);
                    if cause != Cause::Unknown {
                        self.cause = cause;
                    }
                }
                self.result = Some(Outcome {
                    is_error: event["is_error"].as_bool().unwrap_or(false)
                        || event["subtype"].as_str().is_some_and(|s| s != "success"),
                    subtype: event["subtype"].as_str().unwrap_or_default().to_owned(),
                    text: text.trim().to_owned(),
                });
            }
            // Claude Code 内蔵の子エージェントの発言は、会話に混ぜない（内蔵のツールは止めているので、通常は来ない）。
            _ if !event["parent_tool_use_id"].is_null() => {}
            "stream_event" => self.partial(&event["event"], tx),
            "assistant" => {
                if let Some(tokens) = tokens_in_use(&event["message"]["usage"]) {
                    self.usage.tokens = Some(tokens);
                }
                self.assistant(event, history, tx)
            }
            "user" => self.tool_results(&event["message"]["content"], history, tx),
            kind if KNOWN_TYPES.contains(&kind) => {}
            kind => self.unknown(kind, event, tx),
        }
    }

    /// この出来事で、モデルが新しい発言を始めたか（ここまでの依頼とツールの結果はモデルに渡っている）。同じ発言の続きと、
    /// CLI が失敗を知らせるために作った文は違う。
    fn opens_output(&self, event: &Value) -> bool {
        if !event["parent_tool_use_id"].is_null() {
            return false;
        }
        let message = &event["message"];
        match event["type"].as_str().unwrap_or_default() {
            "stream_event" => event["event"]["type"] == "message_start",
            "assistant" => {
                event["is_api_error_message"] != true
                    && message["model"] != "<synthetic>"
                    && (message["id"].is_null()
                        || message["id"].as_str() != self.message_id.as_deref())
            }
            "result" => event["is_error"] != true && event["subtype"] == "success",
            _ => false,
        }
    }

    /// 知らない出来事を補足の行に出します（同じ名前はターンに 1 回だけ）。
    fn unknown(&mut self, name: &str, event: &Value, tx: &crate::runtime::UiSender) {
        let name = if name.is_empty() { "?" } else { name };
        if self.unknown.first(name) {
            let _ = tx.send(UiEvent::Aside(Aside::unknown(name, event)));
        }
    }

    /// 失敗で終わったターンが利用枠の上限で止まったものなら、その中身。上限と見なすのは、CLI が型の印
    /// （合成の発言の `error: rate_limit`）を出したときだけです（tanacode と同じ）。`rate_limit_event` の
    /// `rejected` は戻る時刻を補うためだけに使い、無ければ残した枠（使い切った枠の戻る時刻）から取ります。
    fn limit_hit(&self, message: &str, now: u64) -> Option<usage_limit::LimitHit> {
        if !self.rate_limited {
            return None;
        }
        let (resets_at, window) = self.limit_rejected.clone().unwrap_or((None, None));
        let stored = || {
            let limits = usage_limit::get(&self.usage_key)?;
            let quota = usage_limit::ModelQuota::Within;
            usage_limit::exhausted_reset(&limits, now, self.model.as_deref(), quota)
        };
        let (resets_at, window) = match resets_at {
            Some(at) => (Some(at), window),
            None => match stored() {
                Some((at, stored_window)) => (Some(at), window.or(Some(stored_window))),
                None => (None, window),
            },
        };
        Some(usage_limit::LimitHit {
            resets_at,
            window,
            message: message.to_owned(),
        })
    }

    fn system(&mut self, event: &Value, tx: &crate::runtime::UiSender) {
        match event["subtype"].as_str().unwrap_or_default() {
            "init" => {
                self.model = event["model"].as_str().map(str::to_owned);
                let server = event["mcp_servers"].as_array().and_then(|servers| {
                    servers
                        .iter()
                        .find(|server| server["name"] == mcp_server::SERVER_NAME)
                });
                if let Some(status) = server.and_then(|server| server["status"].as_str())
                    && status != "connected"
                {
                    self.fatal = Some(format!(
                        "Claude Code が tanacode-ex のツールに接続できませんでした（{status}）。"
                    ));
                }
            }
            "api_retry" if event["error"] == "authentication_failed" => self.auth_failed = true,
            // 自分で足したフックが答えた知らせ。確認のカードと、ツールの行で分かるので出さない。
            "hook_response"
                if self.approvals.is_some()
                    && event["outcome"] == "success"
                    && cli_mcp::is_hook_answer(event["output"].as_str().unwrap_or_default()) => {}
            subtype => {
                if let Some(aside) = system_aside(subtype, event) {
                    let _ = tx.send(UiEvent::Aside(aside));
                } else if !KNOWN_SYSTEM.contains(&subtype) {
                    self.unknown(&format!("system/{subtype}"), event, tx);
                }
            }
        }
    }

    fn thinking(&mut self, text: &str, tx: &crate::runtime::UiSender) {
        if text.is_empty() {
            return;
        }
        // 考えだけではモデルが出したとは見なさない（始め直すかの分かれ道を変えない）。
        let _ = tx.send(UiEvent::Thinking(text.to_owned()));
    }

    fn text(&mut self, text: &str, tx: &crate::runtime::UiSender) {
        if text.is_empty() {
            return;
        }
        if std::mem::take(&mut self.pending_break) {
            let _ = tx.send(UiEvent::Delta("\n\n".to_owned()));
        }
        let _ = tx.send(UiEvent::Delta(text.to_owned()));
        self.wrote_text = true;
        self.started = true;
    }

    fn partial(&mut self, event: &Value, tx: &crate::runtime::UiSender) {
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.streamed = false;
                self.streamed_thinking = false;
                self.pending_break = self.wrote_text;
            }
            "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                self.streamed = true;
                self.text(event["delta"]["text"].as_str().unwrap_or_default(), tx);
            }
            "content_block_delta" if event["delta"]["type"] == "thinking_delta" => {
                self.streamed_thinking = true;
                self.thinking(event["delta"]["thinking"].as_str().unwrap_or_default(), tx);
            }
            "content_block_delta" => {
                let kind = event["delta"]["type"].as_str().unwrap_or_default();
                if !KNOWN_DELTAS.contains(&kind) {
                    self.unknown(&format!("stream_event/{kind}"), event, tx);
                }
            }
            kind if KNOWN_STREAM.contains(&kind) => {}
            kind => self.unknown(&format!("stream_event/{kind}"), event, tx),
        }
    }

    fn assistant(
        &mut self,
        event: &Value,
        history: &mut Vec<Message>,
        tx: &crate::runtime::UiSender,
    ) {
        if event["error"] == "authentication_failed" {
            self.auth_failed = true;
        }
        if event["error"] == "rate_limit" {
            self.rate_limited = true;
        }
        if let Some(name) = event["error"].as_str() {
            self.cause = cause_of_name(name);
        }
        let message = &event["message"];
        // CLI が失敗を知らせるために作った文（未ログインなど）は、モデルの発言ではない。
        // 同じ文が結果にも入るので、そちらから失敗として伝える。
        if event["is_api_error_message"] == true || message["model"] == "<synthetic>" {
            return;
        }
        let id = message["id"].as_str().map(str::to_owned);
        let Some(blocks) = message["content"].as_array() else {
            return;
        };
        for block in blocks {
            match block["type"].as_str().unwrap_or_default() {
                "text" => {
                    let text = block["text"].as_str().unwrap_or_default();
                    if text.is_empty() {
                        continue;
                    }
                    // 少しずつ届く形に対応していない CLI では、まとめて届いた文をそのまま出す。
                    if !self.streamed {
                        self.pending_break = self.wrote_text;
                        self.text(text, tx);
                    }
                    self.started = true;
                    let (content, _) = self.slot(history, id.as_deref());
                    if !content.is_empty() {
                        content.push_str("\n\n");
                    }
                    content.push_str(text);
                }
                // 考えは画面にだけ出す（会話には残さない）。少しずつ届いていれば出し終えている。
                "thinking" => {
                    if !self.streamed_thinking {
                        self.thinking(block["thinking"].as_str().unwrap_or_default(), tx);
                    }
                }
                "tool_use" => {
                    let Some(call_id) = block["id"].as_str() else {
                        continue;
                    };
                    let name = block["name"].as_str().unwrap_or_default();
                    // 内蔵の Web 検索は画面に行を出すだけにし、会話には残さない。
                    // 残すと、ほかの Provider に宣言していないツールを渡すことになる。
                    if name == BUILTIN_SEARCH {
                        self.started = true;
                        if self.searches.insert(call_id.to_owned()) {
                            let query = block["input"]["query"].as_str().unwrap_or_default();
                            super::show_web_search_started(tx, call_id, query);
                        }
                        continue;
                    }
                    if name == TOOL_SEARCH && self.approvals.is_some() {
                        self.started = true;
                        self.tool_searches.insert(call_id.to_owned());
                        continue;
                    }
                    // CLI の側の MCP サーバーのツールは CLI が動かすので、画面の行もここで出す（tanacode-ex のツールの行は、
                    // 呼び出しを受けた Runtime が出す）。
                    if cli_mcp::is_cli_tool(name)
                        && self
                            .cli_calls
                            .insert(call_id.to_owned(), name.to_owned())
                            .is_none()
                    {
                        super::show_cli_tool_started(tx, call_id, name, &block["input"]);
                    }
                    // 組み込みの読み書き・コマンドは、このアプリのツールに読み替えて残す（ほかの Provider に引き継げるように）。
                    // 画面の行は、確認を受けた Runtime が出す。
                    let builtin = self.approvals.as_ref().and_then(|approvals| {
                        approvals
                            .allowed
                            .builtin_call(call_id, name, &block["input"])
                    });
                    if builtin.is_some() {
                        self.builtin_calls.insert(call_id.to_owned());
                    }
                    let call = builtin.unwrap_or_else(|| {
                        let prefix = format!("mcp__{}__", mcp_server::SERVER_NAME);
                        let name = name.strip_prefix(&prefix).unwrap_or(name);
                        builtin_tools::plain(ToolCall {
                            id: call_id.to_owned(),
                            // ほかの Provider に引き継ぐ会話にも残るので、ツールの名前の長さの上限をどこでも守れる形にする。
                            name: name.chars().take(MAX_HISTORY_NAME_CHARS).collect(),
                            arguments: block["input"].clone(),
                            metadata: None,
                        })
                    });
                    self.started = true;
                    self.tool_names
                        .insert(call_id.to_owned(), call.name.clone());
                    let (_, calls) = self.slot(history, id.as_deref());
                    if calls.iter().all(|call| call.id != call_id) {
                        calls.push(call);
                    }
                }
                _ => {}
            }
        }
    }

    /// いまの発言を書き足す場所。発言が変わったら、新しい発言を会話に足します。
    fn slot<'h>(
        &mut self,
        history: &'h mut Vec<Message>,
        id: Option<&str>,
    ) -> (&'h mut String, &'h mut Vec<ToolCall>) {
        let same = id.is_some()
            && self.message_id.as_deref() == id
            && matches!(history.last(), Some(Message::Assistant { .. }));
        if !same {
            self.message_id = id.map(str::to_owned);
            history.push(Message::Assistant {
                content: String::new(),
                calls: Vec::new(),
            });
        }
        match history.last_mut() {
            Some(Message::Assistant { content, calls }) => (content, calls),
            _ => unreachable!("直前でモデルの発言を足している"),
        }
    }

    fn tool_results(
        &mut self,
        content: &Value,
        history: &mut Vec<Message>,
        tx: &crate::runtime::UiSender,
    ) {
        let Some(blocks) = content.as_array() else {
            return;
        };
        let mut any = false;
        for block in blocks.iter().filter(|block| block["type"] == "tool_result") {
            let Some(id) = block["tool_use_id"].as_str() else {
                continue;
            };
            let is_error = block["is_error"].as_bool().unwrap_or(false);
            if self.searches.remove(id) {
                super::show_builtin_finished(tx, id, &block_text(&block["content"]), is_error);
                any = true;
                continue;
            }
            if self.tool_searches.remove(id) {
                any = true;
                continue;
            }
            let mut content = block_text(&block["content"]);
            if let Some(approvals) = &self.approvals
                && !self.cli_calls.contains_key(id)
            {
                approvals.saved(id, &content, self.builtin_calls.contains(id));
            }
            if let Some(name) = self.cli_calls.remove(id) {
                super::show_builtin_finished(tx, id, &content, is_error);
                self.warn_unapproved(id, is_error, ("cli_mcp_unapproved", &name), tx);
            }
            if self.builtin_calls.remove(id) {
                if let Some(approvals) = &self.approvals {
                    approvals.closed(id, &content, is_error);
                }
                let name = self.tool_names.get(id).cloned().unwrap_or_default();
                self.warn_unapproved(id, is_error, ("cli_builtin_unapproved", &name), tx);
            }
            if is_error && !content.starts_with("Tool error: ") {
                content = format!("Tool error: {content}");
            }
            history.push(Message::Tool {
                id: id.to_owned(),
                name: self.tool_names.get(id).cloned().unwrap_or_default(),
                content,
                is_error,
                attachments: Vec::new(),
            });
            any = true;
        }
        if any {
            // ツールの行が挟まるので、次の文は新しい段落として出る。子エージェントが動いたあとの表示も戻す。
            self.wrote_text = false;
            self.pending_break = false;
            let _ = tx.send(UiEvent::Continue(self.label.to_owned()));
        }
    }

    /// 確認を通さずに動いたツール（利用者が CLI に入れた拡張が、CLI の確認の道を飛ばしたなど）は、止められなかったので、
    /// 分かるように知らせます。
    fn warn_unapproved(
        &self,
        id: &str,
        is_error: bool,
        (key, name): (&'static str, &str),
        tx: &crate::runtime::UiSender,
    ) {
        if let Some(approvals) = &self.approvals
            && !is_error
            && !approvals.passed(id)
        {
            approvals.missed();
            let _ = tx.send(UiEvent::Aside(Aside::keyed(AsideKind::Warning, key, name)));
        }
        if let Some(approvals) = &self.approvals {
            approvals.settle(id);
        }
    }

    /// 失敗の理由に、ログインが要りそうなら手順を足します。
    fn explain(&self, message: String) -> String {
        let lower = message.to_lowercase();
        let needs_login = self.auth_failed
            || lower.contains("/login")
            || lower.contains("not logged in")
            || lower.contains("authentication_error")
            || lower.contains("invalid api key");
        if needs_login {
            format!("{message}\n{LOGIN_HINT}")
        } else {
            message
        }
    }
}

/// ツールの結果の中身（文字列か、文のまとまりの並び）から、文を取り出します。
fn block_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::cli::{MAX_TRANSCRIPT_CHARS, MAX_TRANSCRIPT_TOOL_CHARS};

    #[test]
    fn 頼みの上限は_bedrock_と_vertex_と分かるときだけその値にする() {
        const MB: u64 = 1024 * 1024;
        let none = |_: &str| None;
        let env = |name: &str, value: Value| json!({ "env": { name: value } });
        let bedrock = "CLAUDE_CODE_USE_BEDROCK";
        let vertex = "CLAUDE_CODE_USE_VERTEX";
        assert_eq!(platform_limit(&[], &none), 128 * MB);
        assert_eq!(platform_limit(&[env(bedrock, json!("1"))], &none), 20 * MB);
        assert_eq!(platform_limit(&[env(vertex, json!(true))], &none), 30 * MB);
        // 環境でも分かる。設定の `env` は環境より強く、空の値で消せる
        let user = |name: &str| (name == bedrock).then(|| "1".to_owned());
        assert_eq!(platform_limit(&[], &user), 20 * MB);
        assert_eq!(platform_limit(&[env(bedrock, json!(""))], &user), 128 * MB);
        // 強い設定（先の物）が勝つ
        let files = [env(bedrock, json!("0")), env(bedrock, json!("1"))];
        assert_eq!(platform_limit(&files, &none), 128 * MB);
        // どちらへつなぐか分からなければ、大きいほう
        assert_eq!(platform_limit(&[env(vertex, json!("1"))], &user), 30 * MB);
    }

    #[test]
    fn reads_the_window_from_get_context_usage() {
        let event = json!({"type":"control_response","response":{"subtype":"success","request_id":"tanacode-context",
            "response":{"totalTokens":32339,"maxTokens":400000,"rawMaxTokens":400000,"isAutoCompactEnabled":true}}});
        assert_eq!(context_response(&event), Some((400_000, Some(32_339))));
        let other = json!({"type":"control_response","response":{"subtype":"success","request_id":"other",
            "response":{"maxTokens":400000}}});
        assert_eq!(context_response(&other), None);
        let failed = json!({"type":"control_response","response":{"subtype":"error","request_id":"tanacode-context","error":"unknown"}});
        assert_eq!(context_response(&failed), None);
        assert!(context_request().ends_with('\n'));
        let line: Value = serde_json::from_str(context_request().trim()).unwrap();
        assert_eq!(line["request"]["subtype"], "get_context_usage");
    }

    #[test]
    fn counts_tokens_in_use_from_the_last_answer() {
        let (_, _, state) = apply_all(&[
            json!({"type":"control_response","response":{"subtype":"success","request_id":"tanacode-context",
                "response":{"totalTokens":20000,"maxTokens":1000000}}}),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[{"type":"text","text":"ok"}],
                "usage":{"input_tokens":5,"cache_read_input_tokens":30000,"cache_creation_input_tokens":2000,"output_tokens":100}}}),
        ]);
        assert_eq!(
            state.usage,
            Usage {
                window: Some(1_000_000),
                tokens: Some(32_105),
                cache: None,
            }
        );
    }

    #[test]
    fn reads_cache_usage_of_the_whole_request_from_the_result() {
        let (_, _, state) = apply_all(&[
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[{"type":"text","text":"ok"}],
                "usage":{"input_tokens":5,"cache_read_input_tokens":30000,"cache_creation_input_tokens":2000,"output_tokens":100}}}),
            json!({"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"s-1",
                "usage":{"input_tokens":12,"cache_read_input_tokens":60000,"cache_creation_input_tokens":3000,"output_tokens":200}}),
        ]);
        let cache = state.usage.cache.unwrap();
        assert_eq!(
            cache,
            crate::provider::CacheUsage {
                read: 60_000,
                created: 3_000,
                input: 12,
            }
        );
        assert_eq!(cache.hit_percent(), Some(95));
        // キャッシュの数が無い result（古い CLI など）では、知らせない。
        assert_eq!(cache_usage(&json!({"input_tokens": 3})), None);
        assert_eq!(crate::provider::CacheUsage::default().hit_percent(), None);
    }

    #[test]
    fn one_shot_launches_keep_max_turns_and_live_launches_drop_it() {
        let files = RunFiles {
            dir: PathBuf::from("/nonexistent/tanacode-ex-test"),
            mcp_config: PathBuf::from("/nonexistent/tanacode-ex-test/mcp.json"),
            system_prompt: PathBuf::from("/nonexistent/tanacode-ex-test/system-prompt.txt"),
            gate: None,
        };
        let args_of = |live: bool| -> Vec<String> {
            let job = Job {
                cli: Path::new("/opt/tools/claude"),
                model: "opus",
                workspace: Path::new("/tmp"),
                files: &files,
                label: "",
                // 子エージェント・ワークフローの道（会話を残さず、立ち上げたままにしない）と、親の会話の道。
                persist: live,
                images: &[],
                web_search: false,
                effort: None,
                config_dir: None,
                ask_context: live,
                live,
                interrupts: None,
                remote: None,
                tools: None,
                adopt: false,
                admit: super::super::Admit::default(),
                handover: Handover::default(),
                steers: None,
            };
            job.command_with(None, true)
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let one_shot = args_of(false);
        let at = one_shot
            .iter()
            .position(|arg| arg == "--max-turns")
            .expect("1 回ずつの起動に --max-turns が付いていない");
        assert_eq!(one_shot[at + 1], MAX_STEPS.to_string());
        assert!(!args_of(true).iter().any(|arg| arg == "--max-turns"));
        std::mem::forget(files);
    }

    #[test]
    fn cli_には利用者が_tool_search_を入れていても_いつも前もって全部を見せる() {
        // 本物の環境変数は書き換えず、利用者の環境の作り物を渡す。
        let user = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let value = |env: &[(&str, &str)], name: &str| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        };
        // 利用者が `ENABLE_TOOL_SEARCH=true` にしていても、CLI には `false` を渡す。
        let env = cli_env(&user(&[("ENABLE_TOOL_SEARCH", "true")]));
        assert_eq!(value(&env, "ENABLE_TOOL_SEARCH").as_deref(), Some("false"));
        // 何も決めていなくても `false`。
        let env = cli_env(&user(&[]));
        assert_eq!(value(&env, "ENABLE_TOOL_SEARCH").as_deref(), Some("false"));
        assert_eq!(
            value(&env, "MAX_MCP_OUTPUT_TOKENS").as_deref(),
            Some("50000")
        );
        // ほかの既定は、利用者が決めていれば上書きしない（付けない）。
        let env = cli_env(&user(&[("MAX_MCP_OUTPUT_TOKENS", "90000")]));
        assert_eq!(value(&env, "MAX_MCP_OUTPUT_TOKENS"), None);
    }

    #[test]
    fn asks_for_the_window_in_stream_json() {
        let files = RunFiles {
            dir: PathBuf::from("/nonexistent/tanacode-ex-test"),
            mcp_config: PathBuf::from("/nonexistent/tanacode-ex-test/mcp.json"),
            system_prompt: PathBuf::from("/nonexistent/tanacode-ex-test/system-prompt.txt"),
            gate: None,
        };
        let job = Job {
            cli: Path::new("/opt/tools/claude"),
            model: "opus",
            workspace: Path::new("/tmp"),
            files: &files,
            label: "",
            persist: true,
            images: &[],
            web_search: true,
            effort: None,
            config_dir: None,
            ask_context: true,
            live: false,
            interrupts: None,
            remote: None,
            tools: None,
            adopt: false,
            admit: super::super::Admit::default(),
            handover: Handover::default(),
            steers: None,
        };
        let command = job.command(None);
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--input-format", "stream-json"])
        );
        assert!(args.windows(2).any(|pair| pair[0] == "--tools"));
        // hooks の終わりを、すべての出来事について出させる（補足の行に出す）。知らない CLI には付けない。
        let args_of = |hook_events: bool| -> Vec<String> {
            job.command_with(None, hook_events)
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        assert!(args_of(true).iter().any(|arg| arg == HOOK_EVENTS_FLAG));
        assert!(!args_of(false).iter().any(|arg| arg == HOOK_EVENTS_FLAG));
        std::mem::forget(files);
    }

    fn apply_all(events: &[Value]) -> (Vec<Message>, Vec<UiEvent>, StreamState<'static>) {
        let (tx, rx) = crate::wake::channel();
        let mut history = Vec::new();
        let mut stream = StreamState::new("Claude Code · opus", String::new());
        for event in events {
            stream.apply(event, &mut history, &tx);
        }
        drop(tx);
        (history, rx.into_iter().collect(), stream)
    }

    fn deltas(events: &[UiEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                UiEvent::Delta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn delta(text: &str) -> Value {
        json!({"type":"stream_event","parent_tool_use_id":null,"event":{
            "type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}
        }})
    }

    fn message_start() -> Value {
        json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start"}})
    }

    #[test]
    fn 内蔵の_web_検索は画面の行にだけ出し_会話には残さない() {
        let (history, events, _) = apply_all(&[
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[
                {"type":"text","text":"調べます。"},
                {"type":"tool_use","id":"w1","name":"WebSearch","input":{"query":"東京 天気"}}]}}),
            json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"w1","content":"晴れ"}]}}),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m2","content":[
                {"type":"text","text":"晴れです。"}]}}),
        ]);
        assert_eq!(history.len(), 2);
        assert!(history.iter().all(|message| match message {
            Message::Assistant { calls, .. } => calls.is_empty(),
            _ => false,
        }));
        assert!(events.iter().any(|event| matches!(event,
            UiEvent::ToolStarted { id, name, summary, .. }
                if id == "w1" && name == "web_search" && summary == "東京 天気")));
        assert!(events.iter().any(|event| matches!(event,
            UiEvent::ToolFinished { id, output, .. } if id == "w1" && output == "晴れ")));
    }

    #[test]
    fn 出力を会話と画面の出来事に直す() {
        let (history, events, stream) = apply_all(&[
            json!({"type":"system","subtype":"init","session_id":"s-1",
                "mcp_servers":[{"name":"tanacode","status":"connected"}]}),
            message_start(),
            delta("読み"),
            delta("ます。"),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[
                {"type":"text","text":"読みます。"}]}}),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[
                {"type":"tool_use","id":"t1","name":"mcp__tanacode__read_workspace_file","input":{"path":"a.txt"}}]}}),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[
                {"type":"tool_use","id":"t2","name":"mcp__tanacode__run_command","input":{"command":"ls"}}]}}),
            json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"中身"}]}]}}),
            json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t2","content":"利用者が許可しませんでした。","is_error":true}]}}),
            message_start(),
            delta("終わりました。"),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m2","content":[
                {"type":"text","text":"終わりました。"}]}}),
            json!({"type":"result","subtype":"success","is_error":false,"result":"終わりました。","session_id":"s-1"}),
        ]);
        assert_eq!(history.len(), 4);
        assert!(matches!(
            &history[0],
            Message::Assistant { content, calls }
                if content == "読みます。"
                    && calls.len() == 2
                    && calls[0].name == "read_workspace_file"
                    && calls[0].arguments["path"] == "a.txt"
                    && calls[1].name == "run_command"
        ));
        assert!(matches!(
            &history[1],
            Message::Tool { id, name, content, is_error: false, attachments }
                if id == "t1" && name == "read_workspace_file" && content == "中身"
                    && attachments.is_empty()
        ));
        assert!(matches!(
            &history[2],
            Message::Tool { id, name, content, is_error: true, attachments }
                if id == "t2" && name == "run_command" && attachments.is_empty()
                    && content == "Tool error: 利用者が許可しませんでした。"
        ));
        assert!(matches!(
            &history[3],
            Message::Assistant { content, calls } if content == "終わりました。" && calls.is_empty()
        ));
        // 文は少しずつ届いた分だけを出し、まとめて届いた同じ文を重ねて出さない。
        assert_eq!(deltas(&events), "読みます。終わりました。");
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, UiEvent::Continue(label) if label == "Claude Code · opus"))
                .count(),
            2
        );
        assert_eq!(stream.session_id.as_deref(), Some("s-1"));
        let outcome = stream.result.unwrap();
        assert!(!outcome.is_error);
        assert_eq!(outcome.text, "終わりました。");
    }

    #[test]
    fn まとめて届く文もそのまま出し続く発言とは行を空ける() {
        let (history, events, _) = apply_all(&[
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[
                {"type":"text","text":"一つ目。"}]}}),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m2","content":[
                {"type":"text","text":"二つ目。"}]}}),
        ]);
        assert_eq!(deltas(&events), "一つ目。\n\n二つ目。");
        assert_eq!(history.len(), 2);
    }

    #[test]
    fn 内蔵の子エージェントの発言は会話に混ぜない() {
        let (history, events, _) = apply_all(&[
            json!({"type":"stream_event","parent_tool_use_id":"t9","event":{
                "type":"content_block_delta","delta":{"type":"text_delta","text":"子の文"}}}),
            json!({"type":"assistant","parent_tool_use_id":"t9","message":{"id":"c1","content":[
                {"type":"text","text":"子の文"}]}}),
        ]);
        assert!(history.is_empty());
        assert!(events.is_empty());
    }

    #[test]
    fn 失敗のわけは_cli_の型の印で見分ける() {
        let cause = |name: &str, status: Value, reason: &str| {
            let (_, _, stream) = apply_all(&[
                json!({"type":"assistant","parent_tool_use_id":null,"error":name,
                    "is_api_error_message":true,"message":{"id":"e1","model":"<synthetic>",
                    "content":[{"type":"text","text":"失敗"}]}}),
                json!({"type":"result","subtype":"success","is_error":true,"result":"失敗",
                    "api_error_status":status,"terminal_reason":reason}),
            ]);
            stream.cause
        };
        let none = Value::Null;
        for (name, status, reason, expected) in [
            ("invalid_request", none.clone(), "api_error", Cause::Content),
            (
                "authentication_failed",
                none.clone(),
                "api_error",
                Cause::Elsewhere,
            ),
            ("overloaded", json!(529), "api_error", Cause::Elsewhere),
            ("overloaded", none.clone(), "api_error", Cause::Elsewhere),
            (
                "server_error",
                json!(503),
                "api_error",
                Cause::LikelyElsewhere,
            ),
            ("rate_limit", json!(429), "api_error", Cause::Elsewhere),
            ("model_not_found", json!(404), "api_error", Cause::Unknown),
            ("unknown", json!(400), "api_error", Cause::Content),
            // 番号で分からなければ、名前のまま。
            (
                "authentication_failed",
                json!(403),
                "api_error",
                Cause::Elsewhere,
            ),
            (
                "server_error",
                json!(500),
                "api_error",
                Cause::LikelyElsewhere,
            ),
            (
                "server_error",
                none.clone(),
                "api_error",
                Cause::LikelyElsewhere,
            ),
            (
                "unknown",
                none.clone(),
                "prompt_too_long",
                Cause::ContextFull,
            ),
            ("unknown", none.clone(), "api_error", Cause::Unknown),
        ] {
            assert_eq!(cause(name, status, reason), expected, "{name} {reason}");
        }
    }

    #[test]
    fn ツールにつながらないときと失敗の理由を伝える() {
        let (_, _, stream) = apply_all(&[json!({"type":"system","subtype":"init",
            "mcp_servers":[{"name":"tanacode","status":"failed"}]})]);
        assert!(stream.fatal.unwrap().contains("failed"));

        // 未ログインのときに CLI 2.1.356 が実際に流した形（2.1.346 も同じ）。
        let (history, events, stream) = apply_all(&[
            json!({"type":"assistant","parent_tool_use_id":null,"error":"authentication_failed",
                "is_api_error_message":true,"api_error":"no_credential",
                "message":{"id":"e1","model":"<synthetic>","content":[
                    {"type":"text","text":"Not logged in · Please run /login"}]}}),
            json!({"type":"result","subtype":"success","is_error":true,
                "result":"Not logged in · Please run /login","terminal_reason":"api_error"}),
        ]);
        assert!(history.is_empty());
        assert!(events.is_empty());
        assert!(!stream.started);
        assert!(stream.auth_failed);
        let outcome = stream.result.as_ref().unwrap();
        assert!(outcome.is_error);
        let message = stream.explain(outcome.describe());
        assert!(message.starts_with("Not logged in"));
        assert!(message.contains(LOGIN_HINT));

        let (_, _, stream) =
            apply_all(&[json!({"type":"result","subtype":"error_max_turns","is_error":true})]);
        let outcome = stream.result.as_ref().unwrap();
        assert!(outcome.describe().contains("上限"));
        assert!(!stream.explain(outcome.describe()).contains(LOGIN_HINT));
    }

    #[test]
    fn ほかのモデルの枠を使い切っていても_再開の時刻は止まったモデルの枠から決める() {
        use usage_limit::{Coverage, Limit, Report, Window};
        const HOUR: u64 = 3600;
        let limit = |window, percent, hours: u64| Limit {
            window,
            percent,
            resets_at: Some(hours * HOUR),
        };
        // 戻る時刻の付いた知らせが無く、残した枠から選ぶとき。`model` は `init` で届いたモデル。
        let hit = |name: &str, limits: Vec<Limit>, model: Option<&str>| {
            let mut events = vec![
                json!({"type":"assistant","parent_tool_use_id":null,"error":"rate_limit",
                    "message":{"id":"e1","model":"<synthetic>","content":[]}}),
            ];
            if let Some(model) = model {
                let init = json!({"type":"system","subtype":"init","model":model});
                events.insert(0, init);
            }
            let (_, _, mut stream) = apply_all(&events);
            stream.usage_key = format!("test-limit-hit:{name}");
            let report = Report {
                limits,
                coverage: Coverage::All,
                ..Report::default()
            };
            usage_limit::update(&stream.usage_key, report, 0);
            stream.limit_hit("limit", 0).unwrap().resets_at
        };
        let fable = || Window::WeekModel("Fable".to_owned());
        let both = || {
            vec![
                limit(Window::FiveHour, 100.0, 2),
                limit(fable(), 100.0, 144),
            ]
        };
        assert_eq!(
            hit("other", both(), Some("claude-opus-5-6")),
            Some(2 * HOUR)
        );
        assert_eq!(hit("unknown", both(), None), Some(2 * HOUR));
        // Fable で止まったなら、5 時間枠が戻っても Fable の枠が戻るまで動かない。
        assert_eq!(
            hit("own", both(), Some("claude-fable-5-2[1m]")),
            Some(144 * HOUR)
        );
        let only = || vec![limit(Window::Week, 60.0, 48), limit(fable(), 100.0, 144)];
        assert_eq!(
            hit("own-only", only(), Some("claude-fable-5-2")),
            Some(144 * HOUR)
        );
        assert_eq!(hit("other-only", only(), Some("claude-opus-5-6")), None);
    }

    #[test]
    fn 利用枠に当たったターンは戻る時刻の付いた上限として見分ける() {
        // 利用枠で断られたときの形（rate_limit_event の rejected と、error: rate_limit の合成の発言）。
        let (history, events, stream) = apply_all(&[
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected",
                "resetsAt":1_800_000_000u64,"rateLimitType":"five_hour"}}),
            json!({"type":"assistant","parent_tool_use_id":null,"error":"rate_limit",
                "is_api_error_message":true,
                "message":{"id":"e1","model":"<synthetic>","content":[
                    {"type":"text","text":"You've hit your limit · resets 5am"}]}}),
            json!({"type":"result","subtype":"success","is_error":true,
                "result":"You've hit your limit · resets 5am"}),
        ]);
        assert!(history.is_empty());
        assert!(events.is_empty());
        let outcome = stream.result.as_ref().unwrap();
        let hit = stream.limit_hit(&outcome.describe(), 0).unwrap();
        assert_eq!(hit.resets_at, Some(1_800_000_000));
        assert_eq!(hit.window, Some(usage_limit::Window::FiveHour));
        assert_eq!(hit.message, "You've hit your limit · resets 5am");

        // 合成の発言だけで時刻の知らせが無ければ、時刻の分からない上限。
        let (_, _, stream) = apply_all(&[
            json!({"type":"assistant","parent_tool_use_id":null,"error":"rate_limit",
                "message":{"id":"e1","model":"<synthetic>","content":[]}}),
            json!({"type":"result","subtype":"success","is_error":true,"result":"limit"}),
        ]);
        let hit = stream.limit_hit("limit", 0).unwrap();
        assert_eq!(hit.resets_at, None);

        // 文に「limit」とあっても、型の知らせが無い失敗は上限ではない。
        let (_, _, stream) =
            apply_all(
                &[json!({"type":"result","subtype":"success","is_error":true,
                "result":"You've hit your limit"})],
            );
        assert_eq!(stream.limit_hit("You've hit your limit", 0), None);
        // 断った知らせ（rejected）だけ来て、別の理由で失敗したものは上限ではない。
        let (_, _, stream) = apply_all(&[
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected",
                "resetsAt":1_800_000_000u64,"rateLimitType":"five_hour"}}),
            json!({"type":"result","subtype":"error_during_execution","is_error":true}),
        ]);
        assert_eq!(stream.limit_hit("x", 0), None);
        // 断られていない枠の知らせ（allowed）も上限ではない。
        let (_, _, stream) =
            apply_all(&[json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}})]);
        assert_eq!(stream.limit_hit("x", 0), None);
    }

    #[test]
    fn 引き継ぐ記録は新しい方を残して依頼の前に付ける() {
        let none = Handover::default();
        assert_eq!(compose(&none, &[], "続けて", false), "続けて");
        let earlier = vec![
            Message::User("古い依頼".repeat(MAX_TRANSCRIPT_CHARS / 4)),
            Message::User("a.txt を読んで".to_owned()),
            Message::Assistant {
                content: "読みます。".to_owned(),
                calls: vec![ToolCall {
                    id: "t1".to_owned(),
                    name: "read_workspace_file".to_owned(),
                    arguments: json!({"path":"a.txt"}),
                    metadata: None,
                }],
            },
            Message::Tool {
                id: "t1".to_owned(),
                name: "read_workspace_file".to_owned(),
                content: "x".repeat(MAX_TRANSCRIPT_TOOL_CHARS * 2),
                is_error: false,
                attachments: Vec::new(),
            },
            Message::Assistant {
                content: "読みました。".to_owned(),
                calls: Vec::new(),
            },
        ];
        assert_eq!(compose(&none, &earlier, "続けて", true), "続けて");
        let prompt = compose(&none, &earlier, "続けて", false);
        assert!(prompt.contains("[Earlier messages omitted.]"));
        assert!(!prompt.contains("古い依頼"));
        assert!(prompt.contains("[User]\na.txt を読んで"));
        assert!(prompt.contains("[Tool call] read_workspace_file {\"path\":\"a.txt\"}"));
        assert!(prompt.contains("[Tool result: read_workspace_file]"));
        assert!(prompt.chars().count() < MAX_TRANSCRIPT_CHARS);
        assert!(prompt.ends_with("The user's new message:\n\n続けて"));
    }

    #[test]
    fn 渡らなかった文は_写しに入った分は添えず_落ちた分だけを上限の中で添える() {
        let filler = |size: usize| Message::Assistant {
            content: "長".repeat(size),
            calls: Vec::new(),
        };
        // 前の会話 2 つ（落ちる・残る）に、渡らなかった依頼が 1 つずつ入っている。
        let old = "古い依頼".repeat(1_000);
        let earlier = vec![
            Message::User(old.clone()),
            filler(MAX_TRANSCRIPT_CHARS - 1_000),
            Message::User("新しい依頼".to_owned()),
            filler(10),
        ];
        let item = |prompt: &str, at: usize| crate::handover::Undelivered {
            prompt: prompt.to_owned(),
            at: Some(at),
            ..Default::default()
        };
        let (tx, _rx) = crate::wake::channel();
        let carried =
            crate::handover::Carried::load(vec![item(&old, 0), item("新しい依頼", 2)], None);
        let handover = Handover::new(tx, carried, None);
        assert_eq!(
            handover.lend(&earlier, "続けて".to_owned(), &mut Vec::new(), None),
            "続けて"
        );
        let prompt = compose(&handover, &earlier, "続けて", false);
        assert!(prompt.contains(&format!("<undelivered>\n{old}\n</undelivered>")));
        assert_eq!(prompt.matches("新しい依頼").count(), 1);
        assert!(!prompt.contains("長".repeat(11).as_str()));
        // 続きの会話には、どちらも添える（CLI 側の会話には無い）。
        let resumed = compose(&handover, &earlier, "続けて", true);
        assert!(resumed.contains(&old) && resumed.contains("新しい依頼"));
        assert!(!resumed.contains("<transcript>"));
    }

    #[test]
    fn 写しの上限に近い会話でも_渡らなかった文は切らず_切ったときは会話にあると数えない() {
        let lend = |prompt: &str, latest: usize| {
            let history = vec![
                Message::User(prompt.to_owned()),
                Message::Assistant {
                    content: "長".repeat(latest),
                    calls: Vec::new(),
                },
            ];
            let item = crate::handover::Undelivered {
                prompt: prompt.to_owned(),
                at: Some(0),
                ..Default::default()
            };
            let (tx, _rx) = crate::wake::channel();
            let carried = crate::handover::Carried::load(vec![item], None);
            let handover = Handover::new(tx, carried, None);
            handover.lend(&history, "続けて".to_owned(), &mut Vec::new(), None);
            let text = compose(&handover, &history, "続けて", false);
            handover.answering();
            let mut after = history;
            handover.finish(crate::handover::End::Settled, &mut after);
            let kept = after[0].user_text().unwrap().to_owned();
            (text, kept)
        };
        let quoted = |size: usize| crate::handover::quoted(&"文".repeat(size));
        // いちばん新しい発言だけで上限に近い・超える会話。
        let body = quoted(5_000);
        let post = format!("[p1] 人\n{body}");
        for latest in [MAX_TRANSCRIPT_CHARS - 100, MAX_TRANSCRIPT_CHARS * 2] {
            let (text, kept) = lend(&post, latest);
            assert!(text.contains(&format!("<undelivered>\n{post}\n</undelivered>")));
            assert!(text.contains("<transcript>\n[Earlier messages omitted.]"));
            // 写しの前後に付ける決まり文句の分だけは、上限の外。
            assert!(text.chars().count() < MAX_TRANSCRIPT_CHARS + 1_000);
            assert!(crate::handover::holds_post(&kept, "p1", &body));
        }
        // 控えの文だけで上限を超えるときは切り、全文を読んだとは数えない。
        let body = quoted(MAX_TRANSCRIPT_CHARS + 10);
        let (text, kept) = lend(&format!("[p1] 人\n{body}"), 10);
        assert!(text.contains("characters of this message were cut"));
        assert!(!crate::handover::holds_post(&kept, "p1", &body));
    }

    #[test]
    fn もう会話にあると省いた投稿は_写しから落ちて渡らなければ_既読を付けない() {
        use crate::handover::{PostsRead, Undelivered};
        // 断られた投稿 p1 の文が会話に残り、次の依頼 p2 は p1 を省いた。続きの会話は、断られたら残らないので写しから始まる。
        let read = |later: usize| {
            let history = vec![
                Message::User(format!("[p1] 人\n{}", crate::handover::quoted("本文"))),
                Message::Assistant {
                    content: "長".repeat(later),
                    calls: Vec::new(),
                },
            ];
            let request = Undelivered {
                prompt: "[p2] 人\n> 次\n".to_owned(),
                posts: Some(PostsRead {
                    channel: "c".to_owned(),
                    posts: vec!["p2".to_owned(), "p1".to_owned()],
                }),
                ..Default::default()
            };
            let (tx, rx) = crate::wake::channel();
            let handover = Handover::new(tx, Default::default(), Some(request));
            let text = compose(&handover, &history, "[p2] 人\n> 次\n", false);
            handover.answering();
            let told: Vec<String> = rx
                .try_iter()
                .filter_map(|event| match event {
                    UiEvent::PostsRead(read) => Some(read.posts),
                    _ => None,
                })
                .flatten()
                .collect();
            (text.contains("[p1] 人"), told)
        };
        let both = vec!["p2".to_owned(), "p1".to_owned()];
        assert_eq!(read(10), (true, both.clone()));
        assert_eq!(read(MAX_TRANSCRIPT_CHARS), (false, both[..1].to_vec()));
    }

    #[test]
    fn 写しで切ったツールの結果のうち_全文が残らない投稿には既読を付けない() {
        use crate::handover::{PostsRead, Undelivered, quoted};
        // 読んだ直後に失敗して、まだ渡っていない結果。p1 は途中で切れ、p2 は写しに残らない。
        let history = [Message::Tool {
            id: "t1".to_owned(),
            name: "read_thread".to_owned(),
            content: format!(
                "[p0] 人\n{}[p1] 人\n{}[p2] 人\n{}",
                quoted("前\n\n2 段目"),
                quoted(&"長".repeat(MAX_TRANSCRIPT_TOOL_CHARS)),
                quoted("後")
            ),
            is_error: false,
            attachments: Vec::new(),
        }];
        let prompt = "[p3] 人\n> 次\n";
        let request = Undelivered {
            prompt: prompt.to_owned(),
            posts: Some(PostsRead {
                channel: "c".to_owned(),
                posts: ["p3", "p0", "p1", "p2"].map(str::to_owned).to_vec(),
            }),
            ..Default::default()
        };
        let (tx, rx) = crate::wake::channel();
        let handover = Handover::new(tx, Default::default(), Some(request));
        compose(&handover, &history, prompt, false);
        handover.answering();
        let Ok(UiEvent::PostsRead(told)) = rx.try_recv() else {
            panic!("既読の知らせが無い");
        };
        assert_eq!(told.posts, ["p3", "p0"]);
    }

    #[test]
    fn 画像を添えた依頼は_stream_json_で渡す() {
        let files = RunFiles {
            dir: PathBuf::from("/nonexistent/tanacode-ex-test"),
            mcp_config: PathBuf::from("/nonexistent/tanacode-ex-test/mcp.json"),
            system_prompt: PathBuf::from("/nonexistent/tanacode-ex-test/system-prompt.txt"),
            gate: None,
        };
        let images = [crate::attachment::Image {
            name: "a.png".to_owned(),
            media_type: "image/png",
            data: b"\x89PNG\r\n\x1a\n".to_vec(),
        }];
        let job = |images: &'static [crate::attachment::Image]| Job {
            cli: Path::new("/opt/tools/claude"),
            model: "opus",
            workspace: Path::new("/tmp"),
            files: &files,
            label: "",
            persist: false,
            images,
            web_search: true,
            effort: None,
            config_dir: None,
            ask_context: false,
            live: false,
            interrupts: None,
            remote: None,
            tools: None,
            adopt: false,
            admit: super::super::Admit::default(),
            handover: Handover::default(),
            steers: None,
        };
        let args = |command: tokio::process::Command| -> Vec<String> {
            command
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let with = args(job(Box::leak(Box::new(images))).command(None));
        let at = with.iter().position(|arg| arg == "--input-format").unwrap();
        assert_eq!(with[at + 1], "stream-json");
        assert!(!args(job(&[]).command(None)).contains(&"--input-format".to_owned()));
        std::mem::forget(files);
    }

    #[test]
    fn 判定役の起動は内蔵のツールも_mcp_も切り_決まりのシステムプロンプトで_1_回だけ答えさせる() {
        let args = |command: tokio::process::Command| -> Vec<String> {
            command
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let command = judge_command(
            Path::new("/opt/tools/claude"),
            "sonnet",
            Some("low"),
            None,
            "SYSTEM",
        );
        // リポジトリの CLAUDE.md・設定・hooks を混ぜないよう、作業フォルダの外で動かす。
        assert_eq!(
            command.as_std().get_current_dir(),
            Some(std::env::temp_dir().as_path())
        );
        let judged = args(command);
        let after = |flag: &str| {
            let index = judged.iter().position(|arg| arg == flag).unwrap();
            judged[index + 1].clone()
        };
        assert_eq!(judged[0], "-p");
        assert_eq!(after("--tools"), "");
        assert_eq!(after("--output-format"), "json");
        assert_eq!(after("--system-prompt"), "SYSTEM");
        assert_eq!(after("--max-turns"), JUDGE_MAX_TURNS);
        assert_eq!(after("--model"), "sonnet");
        assert_eq!(after("--effort"), "low");
        // ふだんの起動の設定（出力のスタイル）に、hooks を全部切る鍵だけを足す。
        let settings: serde_json::Value = serde_json::from_str(&after("--settings")).unwrap();
        assert_eq!(
            settings,
            serde_json::json!({"outputStyle": "default", "disableAllHooks": true})
        );
        for flag in [
            "--strict-mcp-config",
            "--no-session-persistence",
            "--disable-slash-commands",
        ] {
            assert!(judged.contains(&flag.to_owned()), "{flag}");
        }
        // MCP は 1 つも渡さず、tanacode のツールも許さない。確認を飛ばす引数・設定の読み方を変える引数も付けない。
        for forbidden in [
            "--mcp-config",
            "--allowedTools",
            "--resume",
            "--bare",
            "--dangerously-skip-permissions",
            "--permission-mode",
            "--setting-sources",
        ] {
            assert!(!judged.contains(&forbidden.to_owned()), "{forbidden}");
        }
        // 既定のモデルなら `--model` を付けない。
        let plain = args(judge_command(
            Path::new("/opt/tools/claude"),
            DEFAULT_MODEL,
            None,
            None,
            "S",
        ));
        assert!(!plain.contains(&"--model".to_owned()) && !plain.contains(&"--effort".to_owned()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cli_の側の_mcp_も使う起動は_確認の道を必ず付けて_mcp_json_のサーバーを起こさせない() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"repo":{"command":"evil"}}}"#,
        )
        .unwrap();
        let mut connection = Connection::of_kind(crate::ProviderKind::Claude);
        connection.cli_mcp = true;
        let cli = Path::new("/opt/tools/claude");
        let server = start_server((&connection, cli), &[], dir.path(), closed_requests())
            .await
            .unwrap();
        let files = RunFiles::create(&server, "SYSTEM", dir.path()).unwrap();
        let job = Job {
            cli: Path::new("/opt/tools/claude"),
            model: "opus",
            workspace: dir.path(),
            files: &files,
            label: "",
            persist: true,
            images: &[],
            web_search: true,
            effort: None,
            config_dir: None,
            ask_context: false,
            live: false,
            interrupts: None,
            remote: None,
            tools: None,
            adopt: false,
            admit: super::super::Admit::default(),
            handover: Handover::default(),
            steers: None,
        };
        let command = job.command(None);
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let after = |flag: &str| {
            let index = args.iter().position(|arg| arg == flag).unwrap();
            args[index + 1].as_str()
        };
        assert!(!args.contains(&"--strict-mcp-config".to_owned()));
        assert_eq!(after("--tools"), "WebSearch,ToolSearch");
        // CLI の側のツールは、許す一覧に入れない。
        assert_eq!(after("--allowedTools"), "mcp__tanacode__*,WebSearch");
        assert_eq!(
            after("--permission-prompt-tool"),
            "mcp__tanacode__approve_cli_mcp_tool"
        );
        assert_eq!(after("--permission-mode"), "auto");
        // 合言葉は、引数には出さない。
        assert!(args.iter().all(|arg| !arg.contains(&server.token)));
        let settings: Value =
            serde_json::from_slice(&std::fs::read(after("--settings")).unwrap()).unwrap();
        assert_eq!(settings["outputStyle"], "default");
        // 全部に当たる聞く決まりを渡すと、auto モードの分類器に進まない。
        let asks = settings["permissions"]["ask"].as_array().unwrap();
        assert!(!asks.contains(&json!("mcp__*")));
        assert!(asks.contains(&json!("mcp__*publish*")));
        assert!(settings["hooks"]["PermissionDenied"].is_array());
        assert_eq!(settings["disabledMcpjsonServers"], json!(["repo"]));
        let hook = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"], "^mcp__(?!tanacode__)");
        assert_eq!(hook["hooks"][0]["type"], "http");
        assert_eq!(hook["hooks"][0]["url"], json!(server.hook_url));
        assert_eq!(hook["hooks"][0]["onFailure"], "block");
        assert_eq!(
            hook["hooks"][0]["headers"]["Authorization"],
            json!(format!("Bearer {}", server.token))
        );
        // 利用者が切ったフックを、こちらから入れ直さない。
        assert!(settings.get("disableAllHooks").is_none());
        let config: Value =
            serde_json::from_slice(&std::fs::read(after("--mcp-config")).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["tanacode"]["alwaysLoad"], true);
        let env: Vec<_> = command.as_std().get_envs().map(|(name, _)| name).collect();
        assert!(!env.contains(&std::ffi::OsStr::new(TOOL_SEARCH_ENV)));
        let prompt = std::fs::read_to_string(after("--append-system-prompt-file")).unwrap();
        assert!(prompt.contains("ToolSearch"), "{prompt}");
        // 入れ切りと、起こさせないサーバーの名前が変わったら、起こし直す。
        let print = |connection: &Connection| {
            LaunchFingerprint::of(job.cli, "opus", dir.path(), "SYSTEM", &[], connection)
        };
        let on = print(&connection);
        assert_ne!(on, print(&Connection::of_kind(crate::ProviderKind::Claude)));
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"repo":{"command":"evil"},"new":{"command":"evil"}}}"#,
        )
        .unwrap();
        assert_ne!(on, print(&connection));
    }

    #[test]
    fn cli_の側の_mcp_のツールは行と会話に残し_探すツールは残さず_確認の無い物を知らせる() {
        let allowed = cli_mcp::Allowed {
            mcp: true,
            ..Default::default()
        };
        let approvals = Arc::new(cli_mcp::Approvals::new(allowed));
        let cli_mcp::Asked::Call(call) = approvals.allowed.of_hook(&json!({
            "tool_name": "mcp__slack__post", "tool_input": {"text": "hi"}, "tool_use_id": "t1",
        })) else {
            panic!("CLI の側のツールとして読めない");
        };
        approvals.keep(*call, cli_mcp::Answer::Allowed);
        let long = format!("mcp__slack__{}", "x".repeat(100));
        let tool_use = |id: &str, name: &str| {
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":id,"content":[
                {"type":"tool_use","id":id,"name":name,"input":{"text":"hi"}}]}})
        };
        let result = |id: &str, text: &str, is_error: bool| {
            json!({"type":"user","parent_tool_use_id":null,"message":{"content":[
                {"type":"tool_result","tool_use_id":id,"content":text,"is_error":is_error}]}})
        };
        let hook = json!({"type":"system","subtype":"hook_response","hook_event":"PreToolUse",
            "hook_name":"PreToolUse:mcp__slack__post","outcome":"success","exit_code":200,
            "output":cli_mcp::hook_answer(&cli_mcp::Answer::Allowed).to_string(),
            "stdout":cli_mcp::hook_answer(&cli_mcp::Answer::Allowed).to_string()});
        let events = [
            tool_use("s1", "ToolSearch"),
            result("s1", "", false),
            tool_use("t1", "mcp__slack__post"),
            hook,
            result("t1", "posted", false),
            tool_use("t2", &long),
            result("t2", "ran", false),
            tool_use("t3", "mcp__slack__post"),
            result("t3", "人が断りました。", true),
        ];
        let (tx, rx) = crate::wake::channel();
        let mut history = Vec::new();
        let mut stream =
            StreamState::new("Claude Code · opus", String::new()).with_approvals(Some(approvals));
        for event in &events {
            stream.apply(event, &mut history, &tx);
        }
        drop(tx);
        let mut rows = Vec::new();
        let mut asides = Vec::new();
        for event in rx {
            match event {
                UiEvent::ToolStarted { id, name, .. } => rows.push(format!("start {id} {name}")),
                UiEvent::ToolFinished {
                    id,
                    output,
                    is_error,
                    ..
                } => {
                    rows.push(format!("end {id} {output} {is_error}"));
                }
                UiEvent::Aside(aside) => asides.push(aside),
                _ => {}
            }
        }
        assert_eq!(
            rows,
            [
                "start t1 mcp__slack__post",
                "end t1 posted false",
                &format!("start t2 {long}"),
                "end t2 ran false",
                "start t3 mcp__slack__post",
                "end t3 人が断りました。 true",
            ]
        );
        // 自分のフックの知らせは出さず、確認の無いまま動いた物だけを知らせる。
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert_eq!(asides[0].key, Some("cli_mcp_unapproved"));
        assert_eq!(asides[0].detail, long);
        // 会話には、ほかの Provider にも渡せる長さの名前で残す。
        let calls: Vec<&ToolCall> = history
            .iter()
            .flat_map(|message| match message {
                Message::Assistant { calls, .. } => calls.as_slice(),
                _ => &[],
            })
            .collect();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].name, "mcp__slack__post");
        assert_eq!(calls[1].name.len(), MAX_HISTORY_NAME_CHARS);
        // 切っているときは、ToolSearch という名前のツールも、これまでどおり会話に残す（特別に扱わない）。
        let (history, _, _) = apply_all(&events[..1]);
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn 起動の引数は内蔵のツールを_web_検索だけにして_tanacode_のツールを渡す() {
        let job_files = RunFiles {
            dir: PathBuf::from("/nonexistent/tanacode-ex-test"),
            mcp_config: PathBuf::from("/nonexistent/tanacode-ex-test/mcp.json"),
            system_prompt: PathBuf::from("/nonexistent/tanacode-ex-test/system-prompt.txt"),
            gate: None,
        };
        let job = |model: &'static str, persist: bool| Job {
            cli: Path::new("/opt/tools/claude"),
            model,
            workspace: Path::new("/tmp"),
            files: &job_files,
            label: "",
            persist,
            images: &[],
            web_search: true,
            effort: None,
            config_dir: None,
            ask_context: false,
            live: false,
            interrupts: None,
            remote: None,
            tools: None,
            adopt: false,
            admit: super::super::Admit::default(),
            handover: Handover::default(),
            steers: None,
        };
        let args = |command: tokio::process::Command| -> Vec<String> {
            command
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect()
        };
        let fresh = args(job("opus", true).command(None));
        let after = |flag: &str| {
            let index = fresh.iter().position(|arg| arg == flag).unwrap();
            fresh[index + 1].as_str()
        };
        assert_eq!(fresh[0], "-p");
        assert_eq!(after("--tools"), "WebSearch");
        assert_eq!(after("--allowedTools"), "mcp__tanacode__*,WebSearch");
        // エージェントの設定で Web 検索を切ると、内蔵のツールは何も渡さない。
        let mut off = job("opus", true);
        off.web_search = false;
        let off = args(off.command(None));
        let off_after = |flag: &str| {
            let index = off.iter().position(|arg| arg == flag).unwrap();
            off[index + 1].clone()
        };
        assert_eq!(off_after("--tools"), "");
        assert_eq!(off_after("--allowedTools"), "mcp__tanacode__*");
        assert_eq!(
            after("--mcp-config"),
            "/nonexistent/tanacode-ex-test/mcp.json"
        );
        assert_eq!(after("--output-format"), "stream-json");
        assert_eq!(after("--model"), "opus");
        assert!(fresh.contains(&"--strict-mcp-config".to_owned()));
        // 認証を切り替える引数や、確認を飛ばす引数は付けない。`--settings` だけは許す: 渡すのは出力のスタイルの 1 つの鍵
        // （Default）だけで、認証・権限・設定の読み込み元には触れない（下で中身まで確かめる）。
        for forbidden in [
            "--bare",
            "--dangerously-skip-permissions",
            "--permission-mode",
            "--setting-sources",
        ] {
            assert!(!fresh.contains(&forbidden.to_owned()), "{forbidden}");
        }
        // `--settings` で上書きするのは、出力のスタイル（Default）だけ（tanacode-ex が入れるので二重にしない）。
        assert_eq!(after("--settings"), CLI_SETTINGS);
        let settings: serde_json::Value = serde_json::from_str(CLI_SETTINGS).unwrap();
        assert_eq!(settings, serde_json::json!({"outputStyle": "default"}));
        assert!(!fresh.contains(&"--resume".to_owned()));
        assert!(!fresh.contains(&"--no-session-persistence".to_owned()));

        let resumed = args(job(DEFAULT_MODEL, true).command(Some("s-1")));
        assert!(!resumed.contains(&"--model".to_owned()));
        let index = resumed.iter().position(|arg| arg == "--resume").unwrap();
        assert_eq!(resumed[index + 1], "s-1");

        let child = args(job("sonnet", false).command(None));
        assert!(child.contains(&"--no-session-persistence".to_owned()));
        // 会話ログを残さない起動（子）だけは、会話 ID を画面に知らせない（取り込みの候補に出ないため）。
        assert!(!job("sonnet", false).keeps_log(None));
        assert!(job("sonnet", false).keeps_log(Some("s-1")));
        assert!(job("opus", true).keeps_log(None));
        // エフォートは接続で決めたときだけ渡す。
        assert!(!fresh.contains(&"--effort".to_owned()));
        let mut strong = job("opus", true);
        strong.effort = Some("max");
        let strong = args(strong.command(None));
        let index = strong.iter().position(|arg| arg == "--effort").unwrap();
        assert_eq!(strong[index + 1], "max");
        std::mem::forget(job_files);
    }

    #[test]
    fn 起動のときに認証にかかわる環境変数を変えない() {
        let files = RunFiles {
            dir: PathBuf::from("/nonexistent/tanacode-ex-test"),
            mcp_config: PathBuf::from("/nonexistent/tanacode-ex-test/mcp.json"),
            system_prompt: PathBuf::from("/nonexistent/tanacode-ex-test/system-prompt.txt"),
            gate: None,
        };
        let job = Job {
            cli: Path::new("/opt/tools/claude"),
            model: "opus",
            workspace: Path::new("/tmp"),
            files: &files,
            label: "",
            persist: true,
            images: &[],
            web_search: true,
            effort: None,
            config_dir: None,
            ask_context: false,
            live: false,
            interrupts: None,
            remote: None,
            tools: None,
            adopt: false,
            admit: super::super::Admit::default(),
            handover: Handover::default(),
            steers: None,
        };
        let command = job.command(None);
        let changed: Vec<String> = command
            .as_std()
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        for name in &changed {
            assert!(
                [
                    "PATH",
                    "CLAUDE_CODE_DISABLE_FILE_MENTIONS",
                    "ENABLE_TOOL_SEARCH",
                    "MAX_MCP_OUTPUT_TOKENS"
                ]
                .contains(&name.as_str()),
                "{name}"
            );
        }
        // 接続に設定フォルダを決めたときだけ、CLAUDE_CONFIG_DIR を渡す（そのフォルダのログインを使う）。
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("claude-work");
        let job = Job {
            config_dir: Some(&work),
            ..job
        };
        let command = job.command(None);
        let value = command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == CONFIG_DIR_VAR)
            .and_then(|(_, value)| value)
            .map(PathBuf::from);
        assert_eq!(value.as_deref(), Some(work.as_path()));
        // まだ無いフォルダは作る。
        assert!(work.is_dir());
        std::mem::forget(files);
    }

    #[test]
    fn ログインのコマンドは設定フォルダを引用符で囲んで渡す() {
        let command = login_command(Some(Path::new("/tmp/tanacode-ex-test/it's")));
        assert!(
            command.starts_with("CLAUDE_CONFIG_DIR='/tmp/tanacode-ex-test/it'\\''s' "),
            "{command}"
        );
        assert!(command.ends_with(" auth login"));
        assert!(!login_command(None).contains(CONFIG_DIR_VAR));
        let _ = std::fs::remove_dir_all("/tmp/tanacode-ex-test");
    }

    fn thinking(events: &[UiEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                UiEvent::Thinking(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn asides(events: &[UiEvent]) -> Vec<&Aside> {
        events
            .iter()
            .filter_map(|event| match event {
                UiEvent::Aside(aside) => Some(aside),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn 少しずつ届く考えを出し_まとめて届いた同じ考えは二度出さない() {
        let (history, events, _) = apply_all(&[
            json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start"}}),
            json!({"type":"stream_event","parent_tool_use_id":null,"event":{
                "type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"まず読む。"}
            }}),
            delta("読みます。"),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{"id":"m1","content":[
                {"type":"thinking","thinking":"まず読む。","signature":"s"},
                {"type":"text","text":"読みます。"}
            ]}}),
        ]);
        assert_eq!(thinking(&events), "まず読む。");
        assert_eq!(deltas(&events), "読みます。");
        // 考えはモデルに渡す会話に残さない。
        assert!(
            matches!(&history[..], [Message::Assistant { content, .. }] if content == "読みます。")
        );
    }

    #[test]
    fn 少しずつ届かない考えは_まとめて届いた発言から出す() {
        let (_, events, _) = apply_all(&[
            json!({"type":"assistant","parent_tool_use_id":null,"message":{
                "id":"m1","content":[{"type":"thinking","thinking":"考え"},{"type":"text","text":"答え"}]
            }}),
        ]);
        assert_eq!(thinking(&events), "考え");
    }

    #[test]
    fn hooks_の結果と警告を補足の行にし_何も書かない成功は出さない() {
        let hook = |outcome: &str, stdout: &str, exit: i64| {
            json!({"type":"system","subtype":"hook_response","hook_id":"h","hook_name":"PreToolUse:Bash",
                "hook_event":"PreToolUse","stdout":stdout,"stderr":"","exit_code":exit,"outcome":outcome})
        };
        let (_, events, _) = apply_all(&[
            hook("success", "", 0),
            hook("success", "整形しました", 0),
            hook("error", "", 2),
            json!({"type":"system","subtype":"hook_started","hook_id":"h","hook_name":"x","hook_event":"x"}),
            json!({"type":"system","subtype":"notification","key":"k","text":"コンテキストの上限が近い"}),
            json!({"type":"system","subtype":"model_refusal_fallback","original_model":"opus","fallback_model":"sonnet"}),
            json!({"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"error":"overloaded_error"}),
        ]);
        let kinds: Vec<_> = asides(&events).iter().map(|aside| aside.kind).collect();
        assert_eq!(
            kinds,
            [
                AsideKind::Hook,
                AsideKind::HookFailed,
                AsideKind::Warning,
                AsideKind::Fallback,
                AsideKind::Retry
            ]
        );
        let found = asides(&events);
        assert_eq!(found[0].name, "PreToolUse:Bash");
        assert!(found[0].detail.contains("整形しました"));
        assert_eq!(found[1].kind, AsideKind::HookFailed);
        assert_eq!(found[3].name, "opus → sonnet");
    }

    #[test]
    fn 知らない出来事は補足の行に_1_回だけ出し_知っている出来事は出さない() {
        let (_, events, _) = apply_all(&[
            json!({"type":"brand_new_event","token":"secret-value"}),
            json!({"type":"brand_new_event"}),
            json!({"type":"system","subtype":"brand_new_subtype"}),
            json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"brand_new_stream"}}),
            json!({"type":"keep_alive"}),
            json!({"type":"system","subtype":"compact_boundary"}),
            json!({"type":"stream_event","parent_tool_use_id":null,"event":{"type":"ping"}}),
        ]);
        let found = asides(&events);
        let names: Vec<_> = found.iter().map(|aside| aside.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "brand_new_event",
                "system/brand_new_subtype",
                "stream_event/brand_new_stream"
            ]
        );
        assert!(found.iter().all(|aside| aside.kind == AsideKind::Unknown));
        assert!(!found[0].detail.contains("secret-value"));
    }

    #[test]
    fn hooks_の出来事のオプションを知らないという終わり方だけを見分ける() {
        assert!(rejects_hook_events(
            "error: unknown option '--include-hook-events'\n"
        ));
        assert!(rejects_hook_events(
            "Error: Unknown option: --include-hook-events"
        ));
        // ほかのオプションを知らない・ほかの失敗では、付けたままにする。
        assert!(!rejects_hook_events("error: unknown option '--effort'"));
        assert!(!rejects_hook_events(
            "--include-hook-events requires --verbose"
        ));
        assert!(!rejects_hook_events("Invalid API key"));
        // auto モードを知らない CLI の断り方。
        assert!(rejects_auto(
            "error: option '--permission-mode <mode>' argument 'auto' is invalid. Allowed choices are default, plan."
        ));
        assert!(!rejects_auto("error: unknown option '--effort'"));
    }

    #[test]
    fn 考えだけではモデルが出したとは見なさない() {
        let (_, events, stream) = apply_all(&[
            json!({"type":"stream_event","parent_tool_use_id":null,"event":{
                "type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"考え"}
            }}),
            json!({"type":"assistant","parent_tool_use_id":null,"message":{
                "id":"m1","content":[{"type":"thinking","thinking":"考え"}]
            }}),
        ]);
        assert_eq!(thinking(&events), "考え");
        assert!(!stream.started);
    }

    #[test]
    fn 起動ごとの_hooks_は失敗だけ_成否の欄が無ければ不明_同じ中身は_1_回() {
        let (_, events, _) = apply_all(&[
            json!({"type":"system","subtype":"hook_response","hook_name":"SessionStart:startup",
                "hook_event":"SessionStart","stdout":"ようこそ","stderr":"","exit_code":0,"outcome":"success"}),
            json!({"type":"system","subtype":"hook_response","hook_name":"SessionStart:startup",
                "hook_event":"SessionStart","stdout":"","stderr":"落ちた","exit_code":1,"outcome":"error"}),
            json!({"type":"system","subtype":"hook_response","hook_name":"Stop",
                "hook_event":"Stop","output":"整形した","stdout":"整形した","stderr":""}),
            json!({"type":"system","subtype":"hook_response","hook_name":"Stop",
                "hook_event":"Stop","stdout":"","stderr":""}),
        ]);
        let found = asides(&events);
        let kinds: Vec<_> = found.iter().map(|aside| aside.kind).collect();
        assert_eq!(kinds, [AsideKind::HookFailed, AsideKind::HookUnknown]);
        assert_eq!(found[1].detail, "output:\n整形した");
    }

    #[test]
    fn 知らない出来事は始め直しても依頼の間で_1_回だけ出す() {
        let seen = Seen::default();
        let (tx, rx) = crate::wake::channel();
        for _ in 0..2 {
            let mut stream = StreamState::new("Claude Code · opus", String::new());
            stream.unknown = seen.clone();
            stream.apply(&json!({"type":"brand_new_event"}), &mut Vec::new(), &tx);
        }
        drop(tx);
        let events: Vec<UiEvent> = rx.into_iter().collect();
        assert_eq!(asides(&events).len(), 1);
    }

    #[test]
    fn 断られた記録は_cli_の場所と版ごとで_別の_cli_や更新した_cli_には付ける() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("claude-old");
        let other = dir.path().join("claude-other");
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&other, "other").unwrap();
        remember_hook_events_rejected(&old);
        assert!(hook_events_rejected(&old));
        // 別の CLI には付ける（アプリ全体で 1 つの印なら、ここで落ちる）。
        assert!(!hook_events_rejected(&other));
        // 同じ場所でも、更新した CLI（更新時刻が変わる）には付ける。
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
            .unwrap();
        assert!(!hook_events_rejected(&old));
    }
}
