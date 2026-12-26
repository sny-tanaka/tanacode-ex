//! Codex CLI のアダプター。ChatGPT のアカウント（プラン）で、OpenAI のモデルを動かすためのものです。
//!
//! 利用者が自分で入れてログインした `codex` を、手を加えずにそのまま起動します（ChatGPT のアプリに同梱のものも探します）。
//! tanacode-ex はログイン情報を預からず、読まず、渡しもしません。どのログインを使うかは CLI が自分で決めます。
//!
//! Codex は自分でエージェントのループを回すので、Claude Code と同じく、1 回の依頼を丸ごと任せます。
//! 依頼は `codex app-server` に頼み（`codex_app`）、コマンドとファイルの書き換えは Codex の組み込みを使わせます。動かす
//! 前に必ず共通 Runtime の確認を通します（`codex_tools`）。組み込みに無いツールは、手元の MCP サーバー（`mcp_server`）で
//! 渡します。ブラウザ・コンピューターの操作・プラグインなどの、ほかの組み込みは止めます。
//!
//! app-server が使えない CLI では `codex exec --json` の出力（JSON Lines）と設定の上書き（`-c`）で動かします（このファイル）。
//! exec は確認を返せないので、組み込みのコマンドを切り、切れないファイルの書き換え（apply_patch）はサンドボックスを読み取り
//! 専用にして書き込めなくし、tanacode-ex の Tool Registry を全部渡します。

use super::{
    CliStatus, Connection, ContextReport, OwnLoop,
    cli::{
        PROBE_TIMEOUT, PrivateDir, base_command, compose, find_with_login_shell, keep_tail,
        shell_quote, write_private,
    },
    mcp_server,
};
use crate::{
    aside::{Aside, AsideKind, Seen},
    handover::Cause,
    runtime::{Handover, Message, ToolCall, UiEvent},
    shell_path, tools,
};
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// モデルを指定せず、CLI とアカウントの既定のモデルに任せる選択肢。
pub(super) const DEFAULT_MODEL: &str = "default";
/// 利用者の確認待ちで止まっている間も、CLI がツールの呼び出しを打ち切らないようにする時間（秒）。
pub(super) const TOOL_TIMEOUT_SECS: u64 = 24 * 60 * 60;
/// MCP サーバーの合言葉を CLI に渡す環境変数（設定には値を書かず、変数の名前だけを書く）。
pub(super) const TOKEN_ENV: &str = "TANACODE_EX_MCP_TOKEN";
/// Codex が自分で足す、サンドボックスと確認の説明（`<permissions instructions>`）を入れるかの設定。
/// `developer_instructions` より後ろに「読むことだけを許す・確認はできない」とだけ入り、モデルが tanacode-ex のツールまで
/// 使えないと読むので、切って [`developer_instructions`] で説明する。文を外すだけで、読み取り専用のサンドボックスは変わらない。
pub(super) const PERMISSIONS_NOTE: &str = "include_permissions_instructions";
/// 切る Codex の機能。どれも tanacode-ex の確認を通らずに、コマンドの実行・画面やブラウザの操作・外部とのやり取りをするもの。
/// ツールを呼ぶための JavaScript の実行の場（`code_mode_host`）は、MCP のツールもそこから呼ばれるので切らない。
pub(super) const DISABLED_FEATURES: [&str; 16] = [
    "shell_tool",
    "unified_exec",
    "view_image",
    "apps",
    "plugins",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "image_generation",
    "goals",
    "sleep_tool",
    "tool_suggest",
    "hooks",
    "multi_agent",
    "defer_goal_tools",
];
const LOGIN_HINT: &str =
    "設定の「接続」で、この接続の「ログイン」を押してログインしてから、もう一度送信してください。";
/// ChatGPT のアプリに同梱されている Codex CLI の、アプリの中の場所。
const BUNDLED: &str = "Contents/Resources/codex-cli/bin/codex";

/// ログインシェルまで使って探した結果。`None` はまだ探していない、`Some(None)` は見つからなかった。
static DETECTED: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

fn file_name() -> &'static str {
    if cfg!(windows) { "codex.exe" } else { "codex" }
}

/// PATH と、インストーラーが置く決まった場所と、ChatGPT のアプリの中から探します（プロセスは起動しません）。
///
/// `user_path` はユーザーのシェルの PATH。これまで見つかっていた CLI が変わらないよう、決まった場所の後に探します。
fn quick_find(user_path: Option<&OsStr>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    if let Some(home) = &home {
        dirs.push(home.join(".local/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.extend(user_path.into_iter().flat_map(std::env::split_paths));
    let installed = dirs
        .into_iter()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(file_name()))
        .find(|path| path.is_file());
    if installed.is_some() {
        return installed;
    }
    let mut apps = vec![PathBuf::from("/Applications/ChatGPT.app")];
    if let Some(home) = &home {
        apps.push(home.join("Applications/ChatGPT.app"));
    }
    apps.into_iter()
        .map(|app| app.join(BUNDLED))
        .find(|path| path.is_file())
}

/// いま分かっている CLI の場所。探した結果か、手早く探した結果を返します。
pub(super) fn cached_cli() -> Option<PathBuf> {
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

/// CLI を探し直します。見つからなければ利用者のログインシェルにも聞きます。
pub(super) async fn detect_cli() -> Option<PathBuf> {
    let found = match quick_find(shell_path::user_path()) {
        Some(path) => Some(path),
        None => find_with_login_shell("codex").await,
    };
    *DETECTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(found.clone());
    found
}

pub(super) async fn resolve(connection: &Connection) -> Result<PathBuf> {
    match &connection.cli {
        Some(cli) => Ok(cli.clone()),
        None => detect_cli().await.ok_or_else(|| {
            super::refused(
                Cause::Elsewhere,
                "Codex CLI（codex）が見つかりません。ChatGPT アプリか Codex CLI をインストールして、ログインしてください。",
            )
        }),
    }
}

/// 選べるモデル。CLI のモデルの一覧（`codex debug models`）のうち、一覧に出すものを、CLI の並びのまま返します。
/// 一覧を読めなくても、CLI の既定のモデルでは動かせます。
pub(super) async fn list_models(connection: &Connection) -> Result<Vec<String>> {
    let cli = resolve(connection).await?;
    let mut models = vec![DEFAULT_MODEL.to_owned()];
    if let Some(text) = probe(&cli, &["debug", "models"])
        .await
        .map(|out| out.stdout)
    {
        models.extend(listed_models(&text));
    }
    Ok(models)
}

/// `codex debug models` の出力から、一覧に出すモデルの名前を、優先の順に取り出します。
fn listed_models(text: &str) -> Vec<String> {
    let Ok(catalog) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let mut models: Vec<(i64, String)> = catalog["models"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .filter(|model| model["visibility"] == "list")
                .filter_map(|model| {
                    let slug = model["slug"].as_str()?.trim();
                    (!slug.is_empty() && slug != DEFAULT_MODEL).then(|| {
                        (
                            model["priority"].as_i64().unwrap_or(i64::MAX),
                            slug.to_owned(),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by_key(|(priority, _)| *priority);
    models.into_iter().map(|(_, slug)| slug).collect()
}

/// ログインするコマンド。ターミナルのシェルに打ち込むので、パスはシェルの引用符で囲みます。
pub(super) fn login_command() -> String {
    let cli = cached_cli()
        .map(|path| shell_quote(&path.to_string_lossy()))
        .unwrap_or_else(|| "codex".to_owned());
    format!("{cli} login")
}

struct ProbeOutput {
    stdout: String,
    /// 標準出力と標準エラーを合わせたもの（`login status` は標準エラーに書くことがある）。
    all: String,
    success: bool,
}

/// 短いコマンドを動かして出力を返します。
async fn probe(cli: &Path, args: &[&str]) -> Option<ProbeOutput> {
    let mut command = base_command(cli);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Some(ProbeOutput {
        all: format!("{stdout}\n{stderr}"),
        stdout,
        success: output.status.success(),
    })
}

/// CLI の場所・版・ログインの状態。画面に出すためのもので、ログイン情報そのものは読みません。
pub(super) async fn status() -> CliStatus {
    let Some(path) = detect_cli().await else {
        return CliStatus::default();
    };
    let version = probe(&path, &["--version"])
        .await
        .and_then(|out| out.stdout.lines().next().map(str::to_owned))
        .filter(|line| !line.is_empty());
    let login = probe(&path, &["login", "status"]).await;
    let (logged_in, auth_method) = match &login {
        Some(out) => {
            let method = auth_method(&out.all);
            (
                Some(out.success && method != "none"),
                Some(method.to_owned()),
            )
        }
        None => (None, None),
    };
    CliStatus {
        path: Some(path),
        version,
        logged_in,
        auth_method,
    }
}

/// `codex login status` の文から、ログインの方法を読み取ります（`chatgpt`・`api_key`・`none`・`unknown`）。
fn auth_method(text: &str) -> &'static str {
    let lower = text.to_lowercase();
    if lower.contains("not logged in") {
        "none"
    } else if lower.contains("chatgpt") {
        "chatgpt"
    } else if lower.contains("api key") {
        "api_key"
    } else {
        "unknown"
    }
}

/// 1 回の依頼を Codex に任せます。前の依頼の続きなら同じ会話を再開し、再開できなければ新しく始めます。
pub(super) async fn run(connection: &Connection, model: &str, run: OwnLoop<'_>) -> Result<String> {
    let OwnLoop {
        workspace,
        system,
        label,
        history,
        images,
        tools,
        tx,
        requests,
        steers: _,
        mut session,
        context,
        // 置き場がある（親の会話）ときは `codex_app` が app-server で受けるので、ここに来るのは置き場の無い依頼だけ。
        live: _,
        handover,
    } = run;
    let cli = resolve(connection).await?;
    let Some(prompt) = history
        .last()
        .and_then(Message::user_text)
        .map(str::to_owned)
    else {
        return Err(anyhow!("依頼がありません。"));
    };
    let earlier = history.len() - 1;
    let server = mcp_server::start(
        tools,
        requests,
        super::tool_files(crate::ProviderKind::Codex),
    )
    .await?;
    let files = PrivateDir::create()?;
    let image_paths = write_images(&files, "image", images)?;
    let job = Job {
        cli: &cli,
        model,
        workspace,
        server: Some(&server),
        instructions: &developer_instructions(system),
        label,
        // 親の会話だけを CLI に残す。子エージェントの会話は残さない。
        persist: session.is_some(),
        images: &image_paths,
        web_search: connection.builtins.web_search,
        effort: connection.effort.as_deref(),
        handover,
    };
    // 知らない出来事は、始め直しても依頼の間で 1 回だけ出す。
    let seen = Seen::default();
    let resume = session.as_deref().and_then(|id| id.clone());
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
            Ok(done) => return Ok(finish(done, &mut session, context)),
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
        Ok(done) => Ok(finish(done, &mut session, context)),
        Err(failure) => Err(failure.error),
    }
}

/// 添付の画像を、CLI に渡すファイルにします（`-i` はファイルの場所を受け取る）。`stem` は名前の頭。
pub(super) fn write_images(
    dir: &PrivateDir,
    stem: &str,
    images: &[crate::attachment::Image],
) -> Result<Vec<PathBuf>> {
    images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let extension = match image.media_type {
                "image/jpeg" => "jpg",
                "image/gif" => "gif",
                "image/webp" => "webp",
                _ => "png",
            };
            let path = dir.path.join(format!("{stem}-{index}.{extension}"));
            write_private(&path, &image.data)?;
            Ok(path)
        })
        .collect()
}

fn forget(session: &mut Option<&mut Option<String>>) {
    if let Some(slot) = session {
        **slot = None;
    }
}

pub(super) fn finish(
    done: Done,
    session: &mut Option<&mut Option<String>>,
    context: Option<&ContextReport>,
) -> String {
    if let (Some(report), Some(thread)) = (context, done.session_id.as_deref())
        && let Some(usage) = codex_home().and_then(|home| rollout_usage(&home, thread))
    {
        report
            .window
            .store(usage.window.unwrap_or(0), Ordering::Relaxed);
        report
            .tokens
            .store(usage.tokens.unwrap_or(0), Ordering::Relaxed);
    }
    // プランの利用枠も、同じ記録から読む（ChatGPT のログインのときだけ載る）。
    if let Some(thread) = done.session_id.as_deref()
        && let Some(file) =
            codex_home().and_then(|home| find_rollout(&home.join("sessions"), thread))
    {
        crate::usage_limit::update_codex(&file);
    }
    if let Some(slot) = session {
        **slot = done.session_id;
    }
    done.answer
}

/// Codex の記録の置き場（`CODEX_HOME`、無ければ `~/.codex`）。
pub(crate) fn codex_home() -> Option<PathBuf> {
    // テストでは、利用者の記録（`~/.codex`）を読まない。
    if cfg!(test) {
        return None;
    }
    std::env::var_os("CODEX_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".codex"))
        })
}

/// Codex の記録から読んだ、コンテキストの大きさと使った量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RolloutUsage {
    /// CLI がモデルのコンテキストの大きさとして使っている値（`model_context_window`）。
    window: Option<usize>,
    /// 最後のモデルの応答の時点の量（`last_token_usage.total_tokens`）。
    tokens: Option<usize>,
}

/// `codex exec --json` の出力には大きさが載らないので、CLI が会話ごとに書く記録
/// （`sessions/年/月/日/rollout-…-<会話の ID>.jsonl`）から、最後の `token_count` を読みます。
fn rollout_usage(home: &Path, thread: &str) -> Option<RolloutUsage> {
    let file = find_rollout(&home.join("sessions"), thread)?;
    let text = std::fs::read_to_string(file).ok()?;
    let mut usage = RolloutUsage::default();
    for line in text.lines() {
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if line["type"] != "event_msg" {
            continue;
        }
        let payload = &line["payload"];
        let number = |value: &Value| {
            value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| *value > 0)
        };
        match payload["type"].as_str() {
            Some("task_started") => {
                usage.window = number(&payload["model_context_window"]).or(usage.window);
            }
            Some("token_count") => {
                let info = &payload["info"];
                usage.window = number(&info["model_context_window"]).or(usage.window);
                usage.tokens = number(&info["last_token_usage"]["total_tokens"]).or(usage.tokens);
            }
            _ => {}
        }
    }
    (usage != RolloutUsage::default()).then_some(usage)
}

/// 会話の ID で終わる記録のファイルを、新しい日付のフォルダから探します。
fn find_rollout(sessions: &Path, thread: &str) -> Option<PathBuf> {
    let suffix = format!("-{thread}.jsonl");
    let sorted = |dir: &Path| -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        entries.reverse();
        entries
    };
    for year in sorted(sessions).into_iter().filter(|path| path.is_dir()) {
        for month in sorted(&year).into_iter().filter(|path| path.is_dir()) {
            for day in sorted(&month).into_iter().filter(|path| path.is_dir()) {
                let found = sorted(&day).into_iter().find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
                });
                if found.is_some() {
                    return found;
                }
            }
        }
    }
    None
}

pub(super) struct Done {
    pub(super) answer: String,
    pub(super) session_id: Option<String>,
}

pub(super) struct Failure {
    pub(super) error: anyhow::Error,
    /// モデルが何か出したあとの失敗か。
    pub(super) started: bool,
}

/// Codex の既定の指示のあとに、developer の発言として足す文。tanacode-ex の指示と、ツールの見え方を伝えます。
///
/// 読み取り専用なのも、使ってはいけないのも、Codex 内蔵のツールだけだとはっきり書く。広く書くと、モデルが
/// 「作業フォルダに書けない」「チャンネルにエージェントを足せない」と読み、渡してあるツールを使わずに自分でやめる。
pub(super) fn developer_instructions(system: &str) -> String {
    let server = mcp_server::SERVER_NAME;
    format!(
        "{system}\n\
         You are running inside tanacode-ex through the Codex CLI. The tools named above are tanacode-ex tools. \
         They come from the MCP server `{server}`, so their full names look like `mcp__{server}__read_workspace_file`.\n\
         - Codex's own shell, browser, computer-use and plugin tools are turned off here, and Codex's own sandbox is read-only on purpose. \
         That limits only Codex's built-in tools: `apply_patch` always fails, so do not use it. \
         It does not make the workspace read-only for you.\n\
         - The tanacode-ex tools run outside that sandbox. You may change files and run commands with the ones you are given, \
         such as `mcp__{server}__edit_workspace_file`, `mcp__{server}__write_workspace_file` and `mcp__{server}__run_command`.\n\
         - tanacode-ex checks every call to its tools and asks the user when approval is needed. Codex's approval policy (`never`) is not about them. \
         The instructions above still decide what you should and should not do, but do not give up on a step because the environment \
         looks read-only or approval looks unavailable: call the tool and go by its result.\n\
         - Do not use Codex's built-in sub-agent tools (such as `spawn_agent`, `send_message` and `followup_task`). \
         This is only about Codex's built-in tools. When you are given tanacode-ex tools that create, message, mention or delegate to agents \
         (such as `mcp__{server}__create_agent`, `mcp__{server}__post_message` and `mcp__{server}__delegate_task`), you may use them as their descriptions say.\n",
    )
}

/// `-c` に渡す、TOML の文字列。JSON の文字列の書き方は TOML の基本の文字列としても読めます。
fn toml_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

/// 会話もツールも持たない 1 回きりの依頼（`provider::judge_once`）。`codex exec` を、内蔵のツールを切り、サンドボックスを
/// 読み取り専用、確認なし（求めたら失敗）にして、MCP を 1 つもつながずに動かします。シェルと画像を見るツールが無いので
/// この Mac のファイルは読めません。会話は残さず、一時フォルダで動かしてリポジトリの指示（AGENTS.md）を混ぜません。
pub(super) async fn judge_once(
    connection: &Connection,
    model: &str,
    system: &str,
    user: &str,
) -> Result<String> {
    let cli = resolve(connection).await?;
    let files = PrivateDir::create()?;
    let handover = Handover::default();
    let job = Job {
        cli: &cli,
        model,
        workspace: &files.path,
        server: None,
        instructions: system,
        label: "",
        persist: false,
        images: &[],
        web_search: false,
        effort: connection.effort.as_deref(),
        handover: &handover,
    };
    // 流れる文字は画面に出さない。
    let (tx, _) = crate::wake::channel();
    let mut history = Vec::new();
    job.attempt(user, None, &mut history, (&tx, &Seen::default()), None)
        .await
        .map(|done| done.answer)
        .map_err(|failure| failure.error)
}

struct Job<'a> {
    cli: &'a Path,
    model: &'a str,
    workspace: &'a Path,
    /// tanacode-ex のツールを渡すサーバー。判定の依頼では渡さない。
    server: Option<&'a mcp_server::McpServer>,
    instructions: &'a str,
    label: &'a str,
    persist: bool,
    /// 依頼に添えた画像のファイル。
    images: &'a [PathBuf],
    /// 内蔵の Web 検索を使わせるか（エージェントの設定）。
    web_search: bool,
    /// エフォート（`model_reasoning_effort`）。`None` なら CLI とモデルの既定。
    effort: Option<&'a str>,
    /// 依頼とツールの結果が CLI に渡ったかの控え。
    handover: &'a Handover,
}

impl Job<'_> {
    /// CLI に渡す引数（`exec` のあと）。テストで中身を確かめられるよう、コマンドとは分けて作ります。
    fn args(&self, resume: Option<&str>) -> Vec<String> {
        let mut args: Vec<String> = vec!["exec".into()];
        if resume.is_some() {
            args.push("resume".into());
        }
        args.extend(
            [
                "--json",
                "--skip-git-repo-check",
                // 利用者の config.toml（MCP サーバーやプラグインの設定）と、実行の決まりを読ませない。
                // ログインは設定とは別に保存されているので、そのまま使われる。
                "--ignore-user-config",
                "--ignore-rules",
            ]
            .map(String::from),
        );
        for feature in DISABLED_FEATURES {
            args.push("--disable".into());
            args.push(feature.into());
        }
        let server = mcp_server::SERVER_NAME;
        let mut config = vec![
            // 書き換えは tanacode-ex のツールと確認だけを通す。内蔵の apply_patch は読み取り専用で失敗させる。
            ("sandbox_mode".to_owned(), toml_string("read-only")),
            // Codex が自分で足す「読み取り専用」の説明は外す（理由は `PERMISSIONS_NOTE`）。サンドボックスはそのまま効く。
            (PERMISSIONS_NOTE.to_owned(), "false".to_owned()),
            // 確認は CLI では出さない（出しても答える人がいない）。tanacode-ex のツールの確認は Permission Engine が行う。
            ("approval_policy".to_owned(), toml_string("never")),
            (
                "developer_instructions".to_owned(),
                toml_string(self.instructions),
            ),
        ];
        match self.server {
            Some(running) => config.extend([
                (
                    format!("mcp_servers.{server}.url"),
                    toml_string(&running.url),
                ),
                (
                    format!("mcp_servers.{server}.bearer_token_env_var"),
                    toml_string(TOKEN_ENV),
                ),
                (
                    format!("mcp_servers.{server}.default_tools_approval_mode"),
                    toml_string("approve"),
                ),
                (
                    format!("mcp_servers.{server}.tool_timeout_sec"),
                    TOOL_TIMEOUT_SECS.to_string(),
                ),
                (format!("mcp_servers.{server}.required"), "true".to_owned()),
            ]),
            // 判定にユーザーの AGENTS.md の指示を混ぜない。
            None => config.push(("project_doc_max_bytes".to_owned(), "0".to_owned())),
        }
        if !self.web_search {
            config.push(("web_search".to_owned(), toml_string("disabled")));
        }
        if let Some(effort) = self.effort {
            config.push(("model_reasoning_effort".to_owned(), toml_string(effort)));
        }
        for (key, value) in config {
            args.push("-c".into());
            args.push(format!("{key}={value}"));
        }
        if self.model != DEFAULT_MODEL {
            args.push("--model".into());
            args.push(self.model.into());
        }
        if resume.is_none() && !self.persist {
            args.push("--ephemeral".into());
        }
        for image in self.images {
            args.push("--image".into());
            args.push(image.to_string_lossy().into_owned());
        }
        if let Some(id) = resume {
            args.push(id.into());
        }
        // 依頼は標準入力から読ませる（引数に載せると、長さの上限やプロセスの一覧から見えることを気にしなくてよい）。
        args.push("-".into());
        args
    }

    fn command(&self, resume: Option<&str>) -> tokio::process::Command {
        let mut command = base_command(self.cli);
        command
            .args(self.args(resume))
            .envs(self.server.map(|server| (TOKEN_ENV, &server.token)))
            .current_dir(self.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// CLI を 1 回起動し、終わるまで出力を追います。手放すと（中断されると）CLI も止まります。
    async fn attempt(
        &self,
        prompt: &str,
        resume: Option<&str>,
        history: &mut Vec<Message>,
        (tx, seen): (&crate::runtime::UiSender, &Seen),
        mut found: Option<&mut Option<String>>,
    ) -> Result<Done, Failure> {
        let fail = |error: anyhow::Error| Failure {
            error,
            started: false,
        };
        let mut child = self.command(resume).spawn().map_err(|error| {
            let message = format!("Codex CLI を起動できません: {error}");
            fail(super::refused(Cause::Elsewhere, message))
        })?;
        // 中断されたときに、CLI が起動したプロセスごと止める。
        let _group = tools::ProcessGroupGuard::new(&child, self.cli.as_os_str());
        if let Some(mut stdin) = child.stdin.take() {
            let prompt = prompt.to_owned();
            tokio::spawn(async move {
                let _ = stdin.write_all(prompt.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_reader = child
            .stderr
            .take()
            .map(|pipe| tokio::spawn(keep_tail(pipe, stderr.clone())));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| fail(anyhow!("Codex CLI の出力を読み取れません。")))?;
        let mut lines = BufReader::new(stdout).lines();
        let mut stream = StreamState::new(self.label);
        stream.unknown = seen.clone();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) => {
                    return Err(Failure {
                        error: anyhow!("Codex CLI の出力を読み込めません: {error}"),
                        started: stream.started,
                    });
                }
            };
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let before = history.len();
            match event["type"].as_str().unwrap_or_default() {
                // CLI が依頼を読んでターンを始めた。
                "turn.started" => self.handover.taken(),
                "turn.completed" => self.handover.answering(),
                kind @ ("item.started" | "item.completed")
                    if opens_output(&event["item"], kind == "item.completed") =>
                {
                    self.handover.answering();
                }
                _ => {}
            }
            stream.apply(&event, history, tx);
            let from = stream.recorded_from(before);
            self.handover
                .recorded(history.get(from..).unwrap_or_default());
            // CLI 側の会話の ID が分かったら、すぐ控える。区切りで止めたとき（アップデートの前）に、
            // ターンの終わりを待たずにこの会話を再開できるように。
            if let (Some(slot), Some(id)) = (found.as_deref_mut(), stream.thread_id.as_ref())
                && slot.as_ref() != Some(id)
            {
                *slot = Some(id.clone());
            }
            if stream.fatal.is_some() || stream.completed {
                break;
            }
        }
        let started = stream.started;
        if let Some(message) = stream.fatal.take() {
            let error = if stream.usage_limited {
                anyhow::Error::new(limit_hit(
                    message,
                    stream.thread_id.as_deref(),
                    self.model,
                    crate::store::now_secs(),
                ))
            } else {
                super::refused(stream.cause, explain(message))
            };
            return Err(Failure { error, started });
        }
        // 結果が出たら、後始末が長引いても待ち続けない（手放すときに止まる）。
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .ok()
            .and_then(|status| status.ok());
        if stream.completed {
            let answer = stream.answer();
            let ends_with_answer = matches!(
                history.last(),
                Some(Message::Assistant { calls, .. }) if calls.is_empty()
            );
            if !ends_with_answer {
                history.push(Message::Assistant {
                    content: answer.clone(),
                    calls: Vec::new(),
                });
            }
            return Ok(Done {
                answer,
                session_id: stream.thread_id,
            });
        }
        // 理由を取りこぼさないよう、標準エラーを読み終えるのを少しだけ待つ。
        if let Some(reader) = stderr_reader {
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
        .lines()
        // 依頼を標準入力から読むことの知らせは、理由ではない。
        .filter(|line| !line.starts_with("Reading additional input from stdin"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
        let mut message = format!("Codex CLI が結果を返さずに終了しました（{code}）。");
        if !detail.is_empty() {
            message.push('\n');
            message.push_str(&tools::truncate_chars(&detail, 1_000));
        }
        Err(Failure {
            error: anyhow!(explain(message)),
            started,
        })
    }
}

/// 失敗の理由に、ログインが要りそうなら手順を足します。
pub(super) fn explain(message: String) -> String {
    let lower = message.to_lowercase();
    let needs_login = lower.contains("not logged in")
        || lower.contains("codex login")
        || lower.contains("401")
        || lower.contains("unauthorized");
    if needs_login {
        format!("{message}\n{LOGIN_HINT}")
    } else {
        message
    }
}

/// 知っていて、使わずに見送る項目の種類（`item.type`。始まりだけ見送るものも含む）。
/// これ以外の知らない種類は補足の行に出します。
const KNOWN_ITEMS: [&str; 7] = [
    "agent_message",
    "reasoning",
    "error",
    "mcp_tool_call",
    "command_execution",
    "file_change",
    "todo_list",
];

/// この項目が、モデルが新しく出した物か（ここまでのツールの結果はモデルに渡っている）。ツールの終わりは、結果が会話に
/// 入っただけなので違う。設定の警告などの `error` はモデルの物ではない。
pub(super) fn opens_output(item: &Value, done: bool) -> bool {
    match item["type"].as_str().unwrap_or_default() {
        "agent_message" | "reasoning" => true,
        "mcp_tool_call" | "web_search" => !done,
        _ => false,
    }
}

/// `codex exec --json` の出来事を、共通の会話（`Message`）と画面への出来事（`UiEvent`）に直します。
pub(super) struct StreamState<'a> {
    label: &'a str,
    pub(super) thread_id: Option<String>,
    /// 直前に文を出した。次の文の前に行を空ける。
    wrote_text: bool,
    /// 実行中の内蔵の Web 検索の ID。
    searches: std::collections::HashSet<String>,
    /// 会話に足した tanacode-ex のツールの呼び出しの ID（始まりと終わりの両方で届くため）。
    calls: std::collections::HashSet<String>,
    /// 最後に会話へ足したツールの結果の場所（`recorded_from`）。
    result_at: Option<usize>,
    /// 最後の答え（`final_answer`）。無ければ最後の発言を答えにします。
    final_answer: Option<String>,
    last_message: Option<String>,
    pub(super) started: bool,
    pub(super) completed: bool,
    pub(super) fatal: Option<String>,
    /// 最後の失敗の知らせ（`fatal` と同じもの）が、プランの利用枠の上限によるものだった（`is_usage_limit`）。
    /// 知らせごとに置き換え、前の知らせの印を残しません。
    pub(super) usage_limited: bool,
    /// 最後の失敗の知らせのわけ（`cause_of_info`）。
    pub(super) cause: Cause,
    /// このターンで補足の行に出した、知らない出来事の名前（同じものは 1 回だけ出す）。
    pub(super) unknown: Seen,
}

/// ツールの結果を置く場所。呼び出しのある発言と、その結果の並びのすぐあと（コマンドを動かしたままモデルが次の発言に
/// 進んでいても、呼び出しと結果を離さない。離れた会話は、ほかの接続に引き継ぐと受け取られない）。
fn result_place(history: &[Message], id: &str) -> usize {
    let called = history.iter().rposition(|message| {
        matches!(message, Message::Assistant { calls, .. } if calls.iter().any(|call| call.id == id))
    });
    let Some(called) = called else {
        return history.len();
    };
    let results = history[called + 1..]
        .iter()
        .take_while(|message| matches!(message, Message::Tool { .. }))
        .count();
    called + 1 + results
}

impl<'a> StreamState<'a> {
    pub(super) fn new(label: &'a str) -> Self {
        Self {
            label,
            thread_id: None,
            wrote_text: false,
            searches: std::collections::HashSet::new(),
            calls: std::collections::HashSet::new(),
            result_at: None,
            final_answer: None,
            last_message: None,
            started: false,
            completed: false,
            fatal: None,
            usage_limited: false,
            cause: Cause::Unknown,
            unknown: Seen::default(),
        }
    }

    pub(super) fn answer(&self) -> String {
        self.final_answer
            .clone()
            .or_else(|| self.last_message.clone())
            .unwrap_or_default()
    }

    fn apply(&mut self, event: &Value, history: &mut Vec<Message>, tx: &crate::runtime::UiSender) {
        match event["type"].as_str().unwrap_or_default() {
            "thread.started" => {
                self.thread_id = event["thread_id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
            }
            "turn.completed" => self.completed = true,
            "turn.failed" => {
                self.usage_limited = is_usage_limit(&event["error"]);
                self.cause = cause_of_info(&event["error"]);
                self.fatal = Some(error_text(&event["error"]["message"]));
            }
            "error" => {
                self.usage_limited = is_usage_limit(event);
                self.cause = cause_of_info(event);
                self.fatal = Some(error_text(&event["message"]));
            }
            "item.started" => self.item(&event["item"], false, history, tx),
            "item.completed" => self.item(&event["item"], true, history, tx),
            "turn.started" | "item.updated" => {}
            kind => self.unknown(kind, event, tx),
        }
    }

    /// 知らない出来事を補足の行に出します（同じ名前はターンに 1 回だけ）。
    pub(super) fn unknown(&mut self, name: &str, event: &Value, tx: &crate::runtime::UiSender) {
        let name = if name.is_empty() { "?" } else { name };
        if self.unknown.first(name) {
            let _ = tx.send(UiEvent::Aside(Aside::unknown(name, event)));
        }
    }

    pub(super) fn item(
        &mut self,
        item: &Value,
        done: bool,
        history: &mut Vec<Message>,
        tx: &crate::runtime::UiSender,
    ) {
        let id = item["id"].as_str().unwrap_or_default();
        match item["type"].as_str().unwrap_or_default() {
            "agent_message" if done => {
                let text = item["text"].as_str().unwrap_or_default();
                if text.is_empty() {
                    return;
                }
                self.text(text, history, tx);
                if item["phase"] == "final_answer" {
                    self.final_answer = Some(text.to_owned());
                }
                self.last_message = Some(text.to_owned());
            }
            "mcp_tool_call" if item["server"] == mcp_server::SERVER_NAME => {
                self.tool_call(id, item, history);
                if done {
                    self.tool_result(id, item, history, tx);
                }
            }
            // 内蔵の Web 検索は画面に行を出すだけにし、会話には残さない（ほかの Provider に渡せないため）。
            "web_search" => {
                self.started = true;
                let call = item["call_id"].as_str().unwrap_or(id).to_owned();
                if self.searches.insert(call.clone()) {
                    let query = item["query"].as_str().unwrap_or_default();
                    super::show_web_search_started(tx, &call, query);
                }
                if done {
                    self.searches.remove(&call);
                    super::show_builtin_finished(tx, &call, "", false);
                    self.after_tool(tx);
                }
            }
            // 考え（reasoning）は画面にだけ出す（会話には残さない）。
            "reasoning" if done => {
                let text = item["text"].as_str().unwrap_or_default().trim();
                // 考えだけではモデルが出したとは見なさない（始め直すかの分かれ道を変えない）。
                if !text.is_empty() {
                    let _ = tx.send(UiEvent::Thinking(text.to_owned()));
                }
            }
            // 止まらない失敗の知らせ（設定の警告など）。止まる失敗は `error`・`turn.failed` で届く。
            "error" if done => {
                let message = item["message"].as_str().unwrap_or_default();
                let detail = if message.lines().count() > 1 {
                    message
                } else {
                    ""
                };
                let _ = tx.send(UiEvent::Aside(Aside::new(
                    AsideKind::Warning,
                    message,
                    detail,
                )));
            }
            kind if KNOWN_ITEMS.contains(&kind) => {}
            kind => self.unknown(&format!("item/{kind}"), item, tx),
        }
    }

    fn text(&mut self, text: &str, history: &mut Vec<Message>, tx: &crate::runtime::UiSender) {
        if self.wrote_text {
            let _ = tx.send(UiEvent::Delta("\n\n".to_owned()));
        }
        let _ = tx.send(UiEvent::Delta(text.to_owned()));
        self.wrote_text = true;
        self.started = true;
        match history.last_mut() {
            // 前の発言にツールの呼び出しが無ければ、同じ発言の続きとして書き足す。
            Some(Message::Assistant { content, calls }) if calls.is_empty() => {
                if !content.is_empty() {
                    content.push_str("\n\n");
                }
                content.push_str(text);
            }
            _ => history.push(Message::Assistant {
                content: text.to_owned(),
                calls: Vec::new(),
            }),
        }
    }

    /// tanacode-ex のツールの呼び出しを、会話に足します（始まりと終わりで 2 回届くので、1 回だけ）。
    fn tool_call(&mut self, id: &str, item: &Value, history: &mut Vec<Message>) {
        if id.is_empty() || !self.calls.insert(id.to_owned()) {
            return;
        }
        self.started = true;
        let call = called(id, item);
        match history.last_mut() {
            Some(Message::Assistant { calls, .. }) => calls.push(call),
            _ => history.push(Message::Assistant {
                content: String::new(),
                calls: vec![call],
            }),
        }
    }

    fn tool_result(
        &mut self,
        id: &str,
        item: &Value,
        history: &mut Vec<Message>,
        tx: &crate::runtime::UiSender,
    ) {
        let error = item["error"]["message"].as_str();
        let is_error = error.is_some()
            || item["status"] == "failed"
            || item["result"]["is_error"] == true
            || item["result"]["isError"] == true;
        let mut content = match error {
            Some(message) => message.to_owned(),
            None => item["result"]["content"]
                .as_array()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| block["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
        };
        if is_error && !content.starts_with("Tool error: ") {
            content = format!("Tool error: {content}");
        }
        let at = result_place(history, id);
        history.insert(
            at,
            Message::Tool {
                id: id.to_owned(),
                name: called(id, item).name,
                content,
                is_error,
                attachments: Vec::new(),
            },
        );
        self.result_at = Some(at);
        self.after_tool(tx);
    }

    /// 会話の長さが `before` のところから足した分の始まり。
    pub(super) fn recorded_from(&mut self, before: usize) -> usize {
        self.result_at.take().map_or(before, |at| at.min(before))
    }

    /// ツールの行が挟まるので、次の文は新しい段落として出る。子エージェントが動いたあとの表示も戻す。
    fn after_tool(&mut self, tx: &crate::runtime::UiSender) {
        self.wrote_text = false;
        let _ = tx.send(UiEvent::Continue(self.label.to_owned()));
    }
}

/// 項目の、tanacode-ex のツールの呼び出し（名前を変えて渡した口は、元のツールに戻す）。
fn called(id: &str, item: &Value) -> ToolCall {
    super::builtin_tools::plain(ToolCall {
        id: id.to_owned(),
        name: item["tool"].as_str().unwrap_or_default().to_owned(),
        arguments: item["arguments"].clone(),
        metadata: None,
    })
}

/// Codex の失敗の知らせ（`error` の出来事か `turn.failed` の `error`）が、プランの利用枠の上限によるものか。
/// 型の印（`codex_error_info: usage_limit_exceeded`）があればそれで、無い版では文（「usage limit」）で見分けます。
/// 文を見るのはこのアダプターの中だけです（共通 Runtime は `LimitHit` の型で受けます）。
pub(super) fn is_usage_limit(error: &Value) -> bool {
    // `codex exec --json` は snake_case、app-server（`codexErrorInfo`）は camelCase で載る。
    if error["codex_error_info"] == "usage_limit_exceeded"
        || error["codexErrorInfo"] == "usageLimitExceeded"
    {
        return true;
    }
    error["message"]
        .as_str()
        .is_some_and(|text| text.to_lowercase().contains("usage limit"))
}

/// Codex の失敗の知らせのわけ。型の印（app-server の `codexErrorInfo`。名前だけの字か、`{名前: {httpStatusCode}}`）で
/// 見分けます。`codex exec --json` の知らせは文だけなので、コンテキストの超過のほかは見分けられない（`Unknown`）とします。
pub(super) fn cause_of_info(error: &Value) -> Cause {
    let info = &error["codexErrorInfo"];
    let (name, detail) = match info {
        Value::String(name) => (name.as_str(), &Value::Null),
        Value::Object(fields) => match fields.iter().next() {
            Some((name, detail)) => (name.as_str(), detail),
            None => return Cause::Unknown,
        },
        _ => {
            // Codex の決まった文（「Codex ran out of room in the model's context window. …」）。
            let full = error["message"]
                .as_str()
                .is_some_and(|text| text.contains("ran out of room in the model's context window"));
            return if full {
                Cause::ContextFull
            } else {
                Cause::Unknown
            };
        }
    };
    if let Some(status) = detail["httpStatusCode"].as_u64() {
        return super::cause_of_status(u16::try_from(status).unwrap_or_default());
    }
    match name {
        "contextWindowExceeded" => Cause::ContextFull,
        "badRequest" | "cyberPolicy" | "bioPolicy" | "misalignmentPolicyViolation" => {
            Cause::Content
        }
        // 応答が無かった（番号が無い）・401・429 と利用枠・混雑（529 にあたる）だけ。
        "httpConnectionFailed"
        | "responseStreamConnectionFailed"
        | "serverOverloaded"
        | "unauthorized"
        | "rateLimitExceeded"
        | "usageLimitExceeded"
        | "sessionBudgetExceeded"
        | "apiKeySpendLimitExceeded"
        | "projectSpendLimitExceeded"
        | "organizationSpendLimitExceeded"
        | "gatewaySpendLimitExceeded" => Cause::Elsewhere,
        "internalServerError" | "responseStreamDisconnected" | "responseTooManyFailedAttempts" => {
            Cause::LikelyElsewhere
        }
        _ => Cause::Unknown,
    }
}

/// 利用枠の上限で止まったこと。戻る時刻は、その会話の記録に載った枠（無ければ前に残した枠）の、使い切った枠から取ります。
/// `model` は依頼したモデルです（ほかのモデルの別枠の時刻まで待たないように）。
pub(super) fn limit_hit(
    message: String,
    thread: Option<&str>,
    model: &str,
    now: u64,
) -> crate::usage_limit::LimitHit {
    use crate::usage_limit;
    if let Some(thread) = thread
        && let Some(file) =
            codex_home().and_then(|home| find_rollout(&home.join("sessions"), thread))
    {
        usage_limit::update_codex(&file);
    }
    let limits = usage_limit::get(usage_limit::CODEX_KEY).unwrap_or_default();
    limit_hit_from(message, &limits, model, now)
}

fn limit_hit_from(
    message: String,
    limits: &crate::usage_limit::Limits,
    model: &str,
    now: u64,
) -> crate::usage_limit::LimitHit {
    use crate::usage_limit::{self, ModelQuota};
    let model = (model != DEFAULT_MODEL).then_some(model);
    let exhausted = usage_limit::exhausted_reset(limits, now, model, ModelQuota::Separate);
    usage_limit::LimitHit {
        resets_at: exhausted.as_ref().map(|(at, _)| *at),
        window: exhausted.map(|(_, window)| window),
        message,
    }
}

pub(super) fn error_text(value: &Value) -> String {
    match value.as_str().map(str::trim) {
        Some(text) if !text.is_empty() => format!("Codex CLI が失敗しました: {text}"),
        _ => "Codex CLI が失敗しました。".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 大きさと量は会話の記録の最後の_token_count_から読む() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/12/14");
        std::fs::create_dir_all(&day).unwrap();
        let lines = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"abc"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_started","model_context_window":258400}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"token_count","info":null}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":90000},"last_token_usage":{"input_tokens":30000,"cached_input_tokens":20000,"output_tokens":500,"total_tokens":30500},"model_context_window":258400}}}"#,
        ];
        std::fs::write(
            day.join("rollout-2026-12-14T10-00-00-abc.jsonl"),
            lines.join("\n"),
        )
        .unwrap();
        std::fs::write(day.join("rollout-2026-12-14T09-00-00-other.jsonl"), "").unwrap();
        assert_eq!(
            rollout_usage(home.path(), "abc"),
            Some(RolloutUsage {
                window: Some(258_400),
                tokens: Some(30_500),
            })
        );
        assert_eq!(rollout_usage(home.path(), "missing"), None);
    }

    fn apply_all(events: &[Value]) -> (Vec<Message>, Vec<UiEvent>, StreamState<'static>) {
        let (tx, rx) = crate::wake::channel();
        let mut history = Vec::new();
        let mut stream = StreamState::new("Codex · default");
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

    fn mcp(id: &str, status: &str, result: Value, error: Value) -> Value {
        json!({"id": id, "type": "mcp_tool_call", "server": "tanacode", "tool": "read_workspace_file",
            "arguments": {"path": "README.md"}, "result": result, "error": error, "status": status})
    }

    #[test]
    fn 実際の_cli_の出力を_会話と画面の出来事に直す() {
        // codex-cli 0.177.4 が出した形（tanacode の MCP のツールを 1 回呼んで答えた）。
        let events = [
            json!({"type":"thread.started","thread_id":"01a273db-2bdd"}),
            json!({"type":"turn.started"}),
            json!({"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"読みます。","phase":"commentary"}}),
            json!({"type":"item.started","item": mcp("item_1", "in_progress", Value::Null, Value::Null)}),
            json!({"type":"item.completed","item": mcp("item_1", "completed",
                json!({"content":[{"type":"text","text":"中身"}],"structured_content":null}), Value::Null)}),
            json!({"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"中身でした。","phase":"final_answer"}}),
            json!({"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}),
        ];
        let (history, ui, stream) = apply_all(&events);
        assert!(stream.completed);
        assert_eq!(stream.thread_id.as_deref(), Some("01a273db-2bdd"));
        assert_eq!(stream.answer(), "中身でした。");
        assert_eq!(deltas(&ui), "読みます。中身でした。");
        assert_eq!(history.len(), 3);
        match &history[0] {
            Message::Assistant { content, calls } => {
                assert_eq!(content, "読みます。");
                assert_eq!(
                    calls.len(),
                    1,
                    "始まりと終わりで 2 回届いても、呼び出しは 1 つ"
                );
                assert_eq!(calls[0].name, "read_workspace_file");
                assert_eq!(calls[0].arguments, json!({"path": "README.md"}));
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(&history[1], Message::Tool { content, is_error: false, .. } if content == "中身")
        );
        assert!(
            matches!(&history[2], Message::Assistant { content, calls } if content == "中身でした。" && calls.is_empty())
        );
    }

    #[test]
    fn 動かしたまま次の発言に進んだツールの結果も_呼び出しのすぐあとに置く() {
        let result = |text: &str| json!({"content":[{"type":"text","text":text}]});
        let (history, _, _) = apply_all(&[
            json!({"type":"item.started","item": mcp("a", "in_progress", Value::Null, Value::Null)}),
            json!({"type":"item.started","item": mcp("b", "in_progress", Value::Null, Value::Null)}),
            json!({"type":"item.completed","item": mcp("b", "completed", result("b の結果"), Value::Null)}),
            json!({"type":"item.completed","item":{"id":"m","type":"agent_message","text":"待つ間に話します。"}}),
            json!({"type":"item.completed","item": mcp("a", "completed", result("a の結果"), Value::Null)}),
        ]);
        let shape: Vec<&str> = history
            .iter()
            .map(|message| match message {
                Message::Assistant { content, calls } if calls.is_empty() => content.as_str(),
                Message::Assistant { .. } => "呼び出し",
                Message::Tool { content, .. } => content.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            ["呼び出し", "b の結果", "a の結果", "待つ間に話します。"]
        );
    }

    #[test]
    fn ツールの失敗と_cli_の失敗を伝える() {
        let (history, _, _) = apply_all(&[json!({"type":"item.completed","item": mcp(
            "item_1", "failed", Value::Null, json!({"message": "断られました"}))})]);
        assert!(
            matches!(&history[1], Message::Tool { content, is_error: true, .. }
            if content == "Tool error: 断られました")
        );
        let (_, _, stream) =
            apply_all(&[json!({"type":"turn.failed","error":{"message":"401 Unauthorized"}})]);
        assert!(!stream.usage_limited);
        let fatal = stream.fatal.unwrap();
        assert!(explain(fatal).contains(LOGIN_HINT));
        // exec の知らせは文だけなので、わけは見分けられない。
        assert_eq!(stream.cause, Cause::Unknown);
    }

    #[test]
    fn 失敗のわけは_codex_error_info_の型で見分ける() {
        for (info, cause) in [
            (json!("badRequest"), Cause::Content),
            (json!("contextWindowExceeded"), Cause::ContextFull),
            (json!("serverOverloaded"), Cause::Elsewhere),
            (json!("modelNotFound"), Cause::Unknown),
            (json!("rateLimitExceeded"), Cause::Elsewhere),
            (json!("unauthorized"), Cause::Elsewhere),
            (json!("internalServerError"), Cause::LikelyElsewhere),
            (json!("brand_new"), Cause::Unknown),
            (Value::Null, Cause::Unknown),
            (
                json!({"httpConnectionFailed": {"httpStatusCode": 400}}),
                Cause::Content,
            ),
            (
                json!({"httpConnectionFailed": {"httpStatusCode": null}}),
                Cause::Elsewhere,
            ),
        ] {
            let error = json!({"message": "badRequest", "codexErrorInfo": info});
            assert_eq!(cause_of_info(&error), cause, "{error}");
        }
        let exec = json!({ "message": "Codex ran out of room in the model's context window. Start a new thread." });
        assert_eq!(cause_of_info(&exec), Cause::ContextFull);
    }

    #[test]
    fn 別枠を使い切っていても_再開の時刻は止まったモデルの枠から決める() {
        use crate::usage_limit::{Limit, Limits, Window};
        const HOUR: u64 = 3600;
        let limit = |window, percent, hours: u64| Limit {
            window,
            percent,
            resets_at: Some(hours * HOUR),
        };
        let hit = |limits: Vec<Limit>, model| {
            let limits = Limits {
                limits,
                ..Limits::default()
            };
            limit_hit_from("limit".to_owned(), &limits, model, 0).resets_at
        };
        let spark = || Window::WeekModel("GPT-5.3-Codex-Spark".to_owned());
        let both = || {
            vec![
                limit(Window::FiveHour, 100.0, 2),
                limit(Window::Week, 100.0, 48),
                limit(spark(), 100.0, 144),
            ]
        };
        // ほかのモデルなら、全体の枠（使い切った物のうち遅く戻る物）。別枠の 6 日後にはしない。
        assert_eq!(hit(both(), "gpt-5.3-codex"), Some(48 * HOUR));
        assert_eq!(hit(both(), DEFAULT_MODEL), Some(48 * HOUR));
        // 別枠のモデルなら、別枠だけで決まる（全体の枠が先に戻っても、後に戻っても）。
        assert_eq!(hit(both(), "gpt-5.3-codex-spark"), Some(144 * HOUR));
        let early = vec![limit(Window::Week, 100.0, 48), limit(spark(), 100.0, 3)];
        assert_eq!(hit(early, "gpt-5.3-codex-spark"), Some(3 * HOUR));
        // 全体の枠が残っていれば、ほかのモデルは「分からない」（短い待ちで試し直す）。モデルも分からなければ別枠。
        let only = || vec![limit(Window::FiveHour, 40.0, 2), limit(spark(), 100.0, 144)];
        assert_eq!(hit(only(), "gpt-5.3-codex"), None);
        assert_eq!(hit(only(), DEFAULT_MODEL), Some(144 * HOUR));
    }

    #[test]
    fn 利用枠の上限の失敗を見分ける() {
        let (_, _, stream) = apply_all(&[json!({"type":"error",
            "message":"You've hit your usage limit. Try again at 3:05 PM."})]);
        assert!(stream.usage_limited);
        let (_, _, stream) = apply_all(&[json!({"type":"turn.failed",
            "error":{"message":"limit","codex_error_info":"usage_limit_exceeded"}})]);
        assert!(stream.usage_limited);
        let (_, _, stream) = apply_all(&[json!({"type":"turn.failed",
            "error":{"message":"stream disconnected before completion"}})]);
        assert!(!stream.usage_limited);
        // あとから届いた上限でない知らせは、前の印を残さない（`fatal` と同じ知らせを見る）。
        let (_, _, stream) = apply_all(&[
            json!({"type":"error","message":"You've hit your usage limit."}),
            json!({"type":"error","message":"Reconnecting... 1/5"}),
        ]);
        assert!(!stream.usage_limited);
        assert!(stream.fatal.unwrap().contains("Reconnecting"));
    }

    #[test]
    fn ほかの_mcp_サーバーの呼び出しは会話に混ぜない() {
        let mut item = mcp("item_1", "completed", Value::Null, Value::Null);
        item["server"] = json!("other");
        let (history, _, _) = apply_all(&[json!({"type":"item.completed","item": item})]);
        assert!(history.is_empty());
    }

    #[test]
    fn モデルの一覧は一覧に出すものを優先の順に読む() {
        let text = json!({"models": [
            {"slug": "b", "visibility": "list", "priority": 4},
            {"slug": "hidden", "visibility": "hide", "priority": 1},
            {"slug": "a", "visibility": "list", "priority": 2},
        ]})
        .to_string();
        assert_eq!(listed_models(&text), vec!["a".to_owned(), "b".to_owned()]);
        assert!(listed_models("not json").is_empty());
    }

    #[test]
    fn ログインの状態を読み取る() {
        assert_eq!(auth_method("Logged in using ChatGPT"), "chatgpt");
        assert_eq!(
            auth_method("Logged in using an API key - sk-***"),
            "api_key"
        );
        assert_eq!(auth_method("Not logged in"), "none");
        assert_eq!(auth_method("???"), "unknown");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 会話の_id_は分かった時点で控え_ターンの途中で止めても残る() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // 会話が始まったことと、そのあとの出来事を 1 つ知らせ、あとは応答を書いている（眠っている）CLI のふり。
        let cli = dir.path().join("codex");
        std::fs::write(
            &cli,
            "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"thread-9\"}' '{\"type\":\"after.started\"}'\nexec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (requests, _) = tokio::sync::mpsc::channel(1);
        let server = mcp_server::start(&[], requests, crate::attachment::Accepts::Images)
            .await
            .unwrap();
        let job = Job {
            cli: &cli,
            model: "gpt-x",
            workspace: dir.path(),
            server: Some(&server),
            instructions: "",
            label: "Codex · gpt-x",
            persist: true,
            images: &[],
            web_search: false,
            effort: None,
            handover: &Handover::default(),
        };
        let (tx, rx) = crate::wake::channel();
        let mut history = Vec::new();
        let mut slot = None;
        // ターンの終わりを待たずに打ち切る（区切りで止めたのと同じく、途中で手放す）。
        let seen = Seen::default();
        let attempt = job.attempt("hi", None, &mut history, (&tx, &seen), Some(&mut slot));
        // 会話が始まった次の出来事が画面に届いたら、始まったことは読み終えている。
        let told = async {
            for _ in crate::test_wait::tries() {
                if rx.try_recv().is_ok() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("CLI の出来事が届かない");
        };
        tokio::select! {
            _ = attempt => panic!("CLI が先に終わりました"),
            () = told => {}
        }
        assert_eq!(slot.as_deref(), Some("thread-9"));
    }

    #[test]
    fn 読み取り専用と使ってはいけないのは内蔵のツールだけだと伝える() {
        let text = developer_instructions("SYSTEM");
        assert!(text.starts_with("SYSTEM\n"));
        // 書き換えとコマンドは、tanacode-ex のツールでしてよい。
        for tool in ["edit_workspace_file", "write_workspace_file", "run_command"] {
            assert!(text.contains(&format!("`mcp__tanacode__{tool}`")), "{tool}");
        }
        assert!(text.contains("limits only Codex's built-in tools"));
        assert!(text.contains("does not make the workspace read-only"));
        // 使ってはいけないのは内蔵の子エージェントのツールで、チャンネルのツールは使ってよい。
        assert!(text.contains("Do not use Codex's built-in sub-agent tools"));
        assert!(!text.contains("Do not spawn or message other agents"));
        for tool in ["create_agent", "post_message", "delegate_task"] {
            assert!(text.contains(&format!("`mcp__tanacode__{tool}`")), "{tool}");
        }
    }

    #[test]
    fn 内蔵のツールを止め_tanacode_ex_のツールだけを渡す引数を作る() {
        let (requests, _) = tokio::sync::mpsc::channel(1);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime
            .block_on(mcp_server::start(
                &[],
                requests,
                crate::attachment::Accepts::Images,
            ))
            .unwrap();
        let images = [PathBuf::from("/tmp/a.png")];
        let job = Job {
            cli: Path::new("/bin/codex"),
            model: "gpt-x",
            workspace: Path::new("/tmp"),
            server: Some(&server),
            instructions: "line1\n\"quoted\"",
            label: "Codex · gpt-x",
            persist: false,
            images: &images,
            web_search: false,
            effort: Some("high"),
            handover: &Handover::default(),
        };
        let args = job.args(None);
        let joined = args.join(" ");
        assert_eq!(args[0], "exec");
        assert_eq!(args.last().map(String::as_str), Some("-"));
        for feature in ["shell_tool", "computer_use", "plugins"] {
            assert!(
                joined.contains(&format!("--disable {feature}")),
                "{feature}"
            );
        }
        assert!(!joined.contains("--disable code_mode_host"));
        assert!(args.contains(&"sandbox_mode=\"read-only\"".to_owned()));
        assert!(args.contains(&"approval_policy=\"never\"".to_owned()));
        assert!(args.contains(&"include_permissions_instructions=false".to_owned()));
        assert!(args.contains(&format!("mcp_servers.tanacode.url=\"{}\"", server.url)));
        assert!(args.contains(&"web_search=\"disabled\"".to_owned()));
        assert!(args.contains(&"model_reasoning_effort=\"high\"".to_owned()));
        assert!(args.contains(&"developer_instructions=\"line1\\n\\\"quoted\\\"\"".to_owned()));
        assert!(args.contains(&"--ephemeral".to_owned()));
        assert!(joined.contains("--model gpt-x"));
        assert!(joined.contains("--image /tmp/a.png"));
        // 合言葉は引数に載せない（環境変数で渡す）。
        assert!(!joined.contains(&server.token));
        let resumed = job.args(Some("thread-1"));
        assert_eq!(&resumed[..2], ["exec", "resume"]);
        assert_eq!(&resumed[resumed.len() - 2..], ["thread-1", "-"]);
        assert!(!resumed.contains(&"--ephemeral".to_owned()));
    }

    /// CLI のふりをするスクリプトで、判定の依頼がツールも MCP も渡さず答えだけを返すことを確かめる。
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 判定の依頼はツールも_mcp_も渡さずに答えを返す() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("codex");
        let answer = r#"{"decision":"allow","reason":"ok"}"#;
        let events = [
            serde_json::json!({"type":"thread.started","thread_id":"t"}),
            serde_json::json!({"type":"turn.started"}),
            serde_json::json!({"type":"item.completed","item":{
                "id":"i","type":"agent_message","text":answer}}),
            serde_json::json!({"type":"turn.completed","usage":{}}),
        ];
        let events: Vec<String> = events.iter().map(Value::to_string).collect();
        std::fs::write(dir.path().join("events.txt"), events.join("\n") + "\n").unwrap();
        let script = r#"#!/bin/sh
here=$(dirname "$0")
printf '%s\n' "$@" > "$here/args.txt"
cat > "$here/stdin.txt"
cat "$here/events.txt"
"#;
        std::fs::write(&cli, script).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut connection = Connection::of_kind(crate::ProviderKind::Codex);
        connection.cli = Some(cli);
        let text = judge_once(&connection, DEFAULT_MODEL, "SYSTEM", "REQUEST")
            .await
            .unwrap();
        assert_eq!(text, answer);
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("stdin.txt"), "REQUEST");
        let args = read("args.txt");
        let lines: Vec<&str> = args.lines().collect();
        for wanted in [
            "shell_tool",
            "unified_exec",
            "view_image",
            "sandbox_mode=\"read-only\"",
            "approval_policy=\"never\"",
            "web_search=\"disabled\"",
            "developer_instructions=\"SYSTEM\"",
            "project_doc_max_bytes=0",
            "--ephemeral",
            "--ignore-user-config",
        ] {
            assert!(lines.contains(&wanted), "{wanted}: {args}");
        }
        assert!(!args.contains("mcp_servers"), "{args}");
        // 依頼の文は、プロセスの一覧から見える引数に載せない。
        assert!(!args.contains("REQUEST"));
    }

    #[test]
    fn 考えと止まらない失敗と知らない出来事を共通の出来事にする() {
        let (history, events, _) = apply_all(&[
            json!({"type":"turn.started"}),
            json!({"type":"item.completed","item":{"id":"r","type":"reasoning","text":"**Reading** the file"}}),
            json!({"type":"item.completed","item":{"id":"e","type":"error","message":"設定の警告"}}),
            json!({"type":"item.completed","item":{"id":"n","type":"brand_new_item"}}),
            json!({"type":"brand_new_event"}),
            json!({"type":"brand_new_event"}),
        ]);
        let thinking: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                UiEvent::Thinking(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thinking, ["**Reading** the file"]);
        let asides: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                UiEvent::Aside(aside) => Some((aside.kind, aside.name.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            asides,
            [
                (AsideKind::Warning, "設定の警告"),
                (AsideKind::Unknown, "item/brand_new_item"),
                (AsideKind::Unknown, "brand_new_event"),
            ]
        );
        assert!(history.is_empty());
    }

    #[test]
    fn 考えだけではモデルが出したとは見なさない() {
        let (_, events, stream) = apply_all(&[json!({"type":"item.completed","item":{
            "id":"r","type":"reasoning","text":"考え"
        }})]);
        assert!(matches!(&events[..], [UiEvent::Thinking(text)] if text == "考え"));
        assert!(!stream.started);
    }
}
