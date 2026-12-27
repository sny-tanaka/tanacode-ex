//! Codex CLI を app-server（`codex app-server`）で動かす口。チャンネルのメンバー・マスター・1 対 1 のエージェントでは立ち
//! 上げたままにし、子エージェントとワークフローは依頼ごとに起こして閉じます。app-server を使えない CLI だけ、
//! `codex exec --json` で動かします（`codex.rs`）。
//!
//! app-server は標準入出力の JSON-RPC 2.0（1 行 1 通。`"jsonrpc"` の欄は付けない）で話します。公開の文書と
//! `codex-rs/app-server-protocol` の型（v2）に合わせ、使うのは次のものだけです。
//! - 頼み: `initialize`（と知らせ `initialized`）・`thread/start`・`thread/resume`・`turn/start`・`turn/interrupt`
//! - 知らせ: `item/started`・`item/completed`・`turn/started`・`turn/completed`・`error`
//! - 頼みの続き: `turn/steer`（断ったわけなどと、作業の途中の依頼を、動いているターンに届ける。依頼には
//!   `clientUserMessageId` を付け、同じ ID の `userMessage` の項目で会話に入ったと分かる）
//! - CLI からの頼み: 組み込みのコマンドと変更の確認は Runtime に回す（`codex_tools`）。ほかの確認・質問はすべて断る
//!
//! 設定の上書き（使わせないツールを切る・MCP サーバー・サンドボックス・確認の決まり）は、`thread/start`・
//! `thread/resume` の `config`・`sandbox`・`approvalPolicy` で渡します。項目は `codex exec --json` の出来事と同じ形に直して、
//! `codex.rs` の `StreamState` で読みます（会話と画面の出来事の作り方を 1 か所にする）。

use super::{
    Connection, ContextReport, LiveProcess, LoopEnd, OwnLoop, WarmTicket,
    builtin_tools::{Cli, Offer},
    cli::{PrivateDir, base_command, compose, keep_tail},
    codex::{
        DEFAULT_MODEL, DISABLED_FEATURES, Done, Failure, PERMISSIONS_NOTE, StreamState, TOKEN_ENV,
        TOOL_TIMEOUT_SECS, cause_of_info, developer_instructions, error_text, explain, finish,
        is_usage_limit, limit_hit, opens_output, resolve, write_images,
    },
    codex_tools::{self, Gate, Next},
    mcp_server,
};
use crate::{
    aside::{Aside, AsideKind, Seen},
    runtime::{Handover, Message, UiEvent},
    tools,
};
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// app-server に名乗るこのアプリの名前（`initialize` の `clientInfo` の `name` と `title`）。
const CLIENT_NAME: &str = "tanacode-ex";
/// CLI が終わってしまったときに添える、標準エラーの終わりの字数。
const ERROR_TAIL_CHARS: usize = 1_000;
/// JSON-RPC の「知らない頼み」の番号（CLI からの知らない頼みを断るとき）。
const METHOD_NOT_FOUND: i64 = -32601;
/// tanacode-ex 専用の `CODEX_HOME` のフォルダの名前（アプリのデータ領域の下）。
const HOME_DIR: &str = "codex-home";
/// 専用の `CODEX_HOME` から、利用者の `~/.codex` へシンボリックリンクでつなぐ物。ログイン（`auth.json`。CLI は
/// リンクの先を書き換えるので、トークンの更新も共有される）と、会話の記録（`thread/resume` が探す所。`codex exec` で
/// 作った会話を app-server で続けるため）。設定（`config.toml`）・決まり（`rules`）・指示（`AGENTS.md`）はつながない。
const SHARED_FILES: [&str; 1] = ["auth.json"];
const SHARED_DIRS: [&str; 2] = ["sessions", "archived_sessions"];
/// 止めるときに、CLI が終わったかを見る間隔。
const CLOSE_POLL: Duration = Duration::from_millis(50);
/// 知っていて使わない知らせ（ほかは補足の行に 1 回だけ出す）。
const KNOWN_NOTIFICATIONS: [&str; 11] = [
    "thread/started",
    "turn/started",
    "item/agentMessage/delta",
    "item/reasoning/textDelta",
    "item/reasoning/summaryTextDelta",
    "item/commandExecution/outputDelta",
    "item/commandExecution/terminalInteraction",
    "item/fileChange/outputDelta",
    "item/fileChange/patchUpdated",
    // 確認の頼みに答えた写しと、ターンの間の変更のまとめ（変更は、ファイルごとの行で見せる）。
    "serverRequest/resolved",
    "turn/diff/updated",
];

/// 立ち上げたままの Codex CLI（app-server）。会話の間、手元の MCP サーバーと渡したファイルの置き場も持ち続けます。
pub(crate) struct Live {
    io: Io,
    server: mcp_server::McpServer,
    files: PrivateDir,
    fingerprint: u64,
    /// この CLI が今いる会話（thread）の ID。
    thread_id: Option<String>,
    /// 人が手でオンラインにして起こし、新しく始めた会話がまだ空（何も頼んでいない）。ID の無い依頼と、続けたかった会話に
    /// 付けられなかった依頼で使い回してよいのは、この CLI だけ。最初の依頼に、これまでの記録を添える。
    blank: bool,
    /// 次の依頼の会話に出す補足の行（手でオンラインにして起こしたときの知らせ）。
    note: Option<Aside>,
    /// 組み込みのツールを、確認を通して使わせている会話か。
    builtin: bool,
}

/// app-server を使えなかった CLI。起動のたびに 1 回だけ試し、使えなければアプリを閉じるまで `codex exec` の道で動かす
/// （CLI ごとに覚える。替えた CLI はまた試す）。
static UNAVAILABLE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn unavailable(cli: &Path) -> bool {
    UNAVAILABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|known| known == cli)
}

fn mark_unavailable(cli: &Path) {
    let mut known = UNAVAILABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !known.iter().any(|path| path == cli) {
        known.push(cli.to_path_buf());
    }
}

/// app-server を使えなかったことを伝える、会話の補足の行（理由は詳しくの欄に）。
fn fallback_aside(error: &anyhow::Error) -> Aside {
    Aside::new(
        AsideKind::Warning,
        &crate::locale::text("codex_app_server_fallback"),
        &format!("{error:#}"),
    )
}

struct Io {
    process: Option<Process>,
    stdin: Option<tokio::process::ChildStdin>,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// 次の頼みの番号。
    next_id: u64,
    /// 専用の `CODEX_HOME` の一時フォルダ（テストのときだけ。CLI を手放すまで残す）。
    _home: HomeGuard,
}

struct Process {
    // 手放すと、CLI が起こしたプロセスごと止める（SIGTERM のあと SIGKILL）。
    _group: tools::ProcessGroupGuard,
    child: tokio::process::Child,
}

impl Live {
    /// 同じ起動の中身で、同じ会話を続ける依頼で、CLI がまだ動いているか（`claude_code::Live::fits` と同じ決まり）。
    fn fits(&mut self, fingerprint: u64, resume: Option<&str>) -> Result<(), super::CloseCause> {
        let running = self
            .io
            .process
            .as_mut()
            .is_some_and(|process| matches!(process.child.try_wait(), Ok(None)));
        if !(running && self.io.stdin.is_some()) {
            return Err(super::CloseCause::Died);
        }
        // 会話の ID が同じときだけ使い回す。空の会話を始めて待っている CLI（手でオンラインにした）は、ID の無い依頼でも、
        // 続けたかった会話に付けられなかった依頼でも、その空の会話で頼む。
        if self.fingerprint != fingerprint || (!self.blank && self.thread_id.as_deref() != resume) {
            return Err(super::CloseCause::Changed);
        }
        Ok(())
    }

    /// 止めて、終わるまで待ちます。標準入力を閉じると app-server は終わる。`LIVE_CLOSE_WAIT` のうちに終わらなければ、
    /// 手放してプロセスグループに SIGTERM・SIGKILL を送る（tanacode と同じ止め方）。
    pub(crate) fn shutdown(mut self) {
        drop(self.io.stdin.take());
        if let Some(mut process) = self.io.process.take() {
            let until = std::time::Instant::now() + super::LIVE_CLOSE_WAIT;
            while std::time::Instant::now() < until && matches!(process.child.try_wait(), Ok(None))
            {
                std::thread::sleep(CLOSE_POLL);
            }
        }
    }
}

/// 起動の中身の指紋。CLI・モデル・エフォート・Web 検索・作業フォルダ・システムプロンプト・ツールの一覧のどれかが変わったら、
/// 使い回さずに起こし直す（MCP の中身と会話の設定は、動いている CLI には渡し直せないため）。
fn fingerprint(
    cli: &Path,
    model: &str,
    workspace: &Path,
    system: &str,
    (tools, builtin): (&[Value], bool),
    connection: &Connection,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    cli.hash(&mut hasher);
    model.hash(&mut hasher);
    workspace.hash(&mut hasher);
    system.hash(&mut hasher);
    serde_json::to_string(tools)
        .unwrap_or_default()
        .hash(&mut hasher);
    connection.effort.hash(&mut hasher);
    connection.builtins.web_search.hash(&mut hasher);
    builtin.hash(&mut hasher);
    hasher.finish()
}

/// CLI に使わせる組み込みと、MCP で渡すツール。組み込みを確認に通せない CLI には、tanacode-ex のツールを全部渡す。
fn offer(cli: &Path, tools: &[Value]) -> Offer {
    if codex_tools::usable(cli) {
        Offer::of(Cli::Codex, tools)
    } else {
        Offer::all(tools)
    }
}

/// developer の発言として足す文。
fn instructions(system: &str, builtin: bool) -> String {
    if builtin {
        codex_tools::instructions(system)
    } else {
        developer_instructions(system)
    }
}

/// `thread/start`・`thread/resume` で渡す設定の上書き（`codex exec` の `-c`・`--disable` と同じ中身）。
fn config_overrides(
    server: &mcp_server::McpServer,
    builtin: bool,
    web_search: bool,
    effort: Option<&str>,
) -> Value {
    let name = mcp_server::SERVER_NAME;
    let mut config = serde_json::Map::new();
    for feature in DISABLED_FEATURES {
        let on = builtin && codex_tools::SHELL_FEATURES.contains(&feature);
        config.insert(format!("features.{feature}"), json!(on));
    }
    // 動いているコマンドへの入力は確認を通らないので、コマンドの標準入力をいつも閉じておく。
    config.insert(
        format!("features.{}", codex_tools::TTY_FEATURE),
        json!(false),
    );
    // Codex が自分で足す、サンドボックスと確認の説明だけを外す（`instructions` で説明する。決まりはそのまま効く）。
    config.insert(PERMISSIONS_NOTE.to_owned(), json!(false));
    config.insert(format!("mcp_servers.{name}.url"), json!(server.url));
    config.insert(
        format!("mcp_servers.{name}.bearer_token_env_var"),
        json!(TOKEN_ENV),
    );
    config.insert(
        format!("mcp_servers.{name}.default_tools_approval_mode"),
        json!("approve"),
    );
    config.insert(
        format!("mcp_servers.{name}.tool_timeout_sec"),
        json!(TOOL_TIMEOUT_SECS),
    );
    config.insert(format!("mcp_servers.{name}.required"), json!(true));
    if !web_search {
        config.insert("web_search".to_owned(), json!("disabled"));
    }
    if let Some(effort) = effort {
        config.insert("model_reasoning_effort".to_owned(), json!(effort));
    }
    Value::Object(config)
}

/// 会話を始める・続けるときの設定（`thread/start` と `thread/resume` で同じもの）。
struct ThreadSettings<'a> {
    workspace: &'a Path,
    model: &'a str,
    instructions: String,
    config: Value,
    /// 会話の記録を残すか（親の会話だけ）。
    persist: bool,
    /// 組み込みのツールを、確認を通して使わせるか。
    builtin: bool,
}

impl ThreadSettings<'_> {
    fn params(&self, resume: Option<&str>) -> Value {
        let mut params = json!({
            "cwd": self.workspace,
            // 組み込みを使わせないときは、内蔵の apply_patch を読み取り専用で失敗させる。使わせるときも読み取り専用で
            // 始め、書ける形は依頼ごとに渡す（`turn_params`。ここで書ける形にすると、Codex が作業フォルダを信頼した
            // ことにして、リポジトリの設定と決まりを読んでしまう）。
            "sandbox": "read-only",
            // 組み込みを使わせるときは、すべて確認を求めさせる。使わせないときは、CLI では確認を出さない
            // （tanacode-ex のツールの確認は Permission Engine が行う）。
            "approvalPolicy": if self.builtin { codex_tools::APPROVAL_POLICY } else { "never" },
            "config": self.config,
            "developerInstructions": self.instructions,
        });
        if self.model != DEFAULT_MODEL {
            params["model"] = json!(self.model);
        }
        match resume {
            Some(id) => params["threadId"] = json!(id),
            None => params["ephemeral"] = json!(!self.persist),
        }
        params
    }
}

/// tanacode-ex 専用の `CODEX_HOME` を用意して、その場所を返します。app-server には `codex exec` の
/// `--ignore-user-config`・`--ignore-rules` にあたる物が無いので、利用者の設定と決まりを置かないフォルダで起こす。
/// 作業フォルダの `.codex/config.toml` と決まりは、利用者の設定（`[projects]`）で信頼された作業フォルダでしか効かないので、
/// 設定の無いこのフォルダでは効かない（exec の `--ignore-user-config` と同じ）。
fn dedicated_home() -> Result<Home> {
    // テストでは、利用者のデータ領域と `~/.codex` に触れない（起こすたびの一時フォルダに置き、何もつながない）。
    #[cfg(test)]
    let (path, guard, user) = {
        let guard = tempfile::tempdir()?;
        (guard.path().join(HOME_DIR), guard, None::<PathBuf>)
    };
    #[cfg(not(test))]
    let (path, guard, user) = {
        let data = crate::settings::data_dir()
            .ok_or_else(|| anyhow!("アプリのデータ領域を特定できません。"))?;
        (data.join(HOME_DIR), (), super::codex::codex_home())
    };
    let blocked = prepare_home(&path, user.as_deref())?;
    Ok(Home {
        path,
        _guard: guard,
        blocked,
    })
}

/// 専用の `CODEX_HOME` を起こすたびに用意した結果。
struct Home {
    path: PathBuf,
    /// テストのときだけ持つ一時フォルダ（手放すと消える）。いつもは何も持たない。
    _guard: HomeGuard,
    /// リンクにできなかった物（専用のフォルダに本物のファイル・フォルダが残っている）。補足の行で知らせる。
    blocked: Vec<&'static str>,
}

#[cfg(test)]
type HomeGuard = tempfile::TempDir;
#[cfg(not(test))]
type HomeGuard = ();

/// リンクを張るときに、ほかの依頼と競り合って読み直す回数の上限（2 つが同時に同じ物を張っても、2 回目の読み直しで揃う）。
const LINK_ATTEMPTS: usize = 3;

/// 専用の `CODEX_HOME` のフォルダを作り、利用者の `~/.codex` の共有する物へリンクを張ります（`user` が無ければ張らない）。
/// 利用者の側は読むだけで、会話の記録のフォルダが無いときだけ空のフォルダを作る（CLI も初めの会話で作るフォルダ。
/// 無いままリンクを張ると、CLI がリンクの先に作れずに失敗する）。リンクにできなかった物の名前を返します。
/// ほかの依頼が同時に同じフォルダを用意していてもよい（「もうある」「無い」は読み直して続ける）。
fn prepare_home(home: &Path, user: Option<&Path>) -> Result<Vec<&'static str>> {
    std::fs::create_dir_all(home).map_err(|error| {
        anyhow!(
            "Codex のフォルダ（{}）を作成できません: {error}",
            home.display()
        )
    })?;
    let Some(user) = user.filter(|user| user.is_dir()) else {
        return Ok(Vec::new());
    };
    for dir in SHARED_DIRS {
        let target = user.join(dir);
        // 壊れたリンクなどで作れなければ、この依頼の失敗として知らせる（`create_dir_all` は、もうあるフォルダなら通る）。
        if !target.is_dir() {
            std::fs::create_dir_all(&target).map_err(|error| {
                anyhow!(
                    "Codex の会話の記録の保存先（{}）を作成できません: {error}",
                    target.display()
                )
            })?;
        }
    }
    let mut blocked = Vec::new();
    for name in SHARED_FILES.iter().chain(SHARED_DIRS.iter()) {
        let (target, at) = (user.join(name), home.join(name));
        match link(&target, &at).map_err(|error| {
            anyhow!("Codex のフォルダに {name} のリンクを作成できません: {error}")
        })? {
            Linked::Done => {}
            Linked::Blocked => blocked.push(*name),
        }
    }
    Ok(blocked)
}

/// リンクを張った結果。
#[derive(Debug, PartialEq, Eq)]
enum Linked {
    /// 張った（もう同じ先へのリンクだった）。
    Done,
    /// リンクでない物が置いてあり、触らなかった。
    Blocked,
}

/// `at` に `target` へのシンボリックリンクを張ります。もう同じ先へのリンクなら何もしない。前の先へのリンク
/// （利用者の `CODEX_HOME` を変えたとき）は張り直す。リンクでない物（CLI が作ったファイルなど）は触らない。
/// ほかの依頼が同時に張った・外したときは、読み直して続ける。
fn link(target: &Path, at: &Path) -> std::io::Result<Linked> {
    use std::io::ErrorKind;
    for _ in 0..LINK_ATTEMPTS {
        match std::fs::read_link(at) {
            Ok(current) if current == target => return Ok(Linked::Done),
            // 前の先へのリンク。外さずに、新しいリンクで置き換える（リンクの先には触れない）。
            Ok(_) => match replace_link(target, at) {
                Ok(()) => return Ok(Linked::Done),
                // 置き換える間に、ほかの依頼が張り直した・別の物にした。読み直す。
                Err(error) if error.kind() != ErrorKind::PermissionDenied => continue,
                Err(error) => return Err(error),
            },
            Err(_) => match at.symlink_metadata() {
                // 読んだあとに、ほかの依頼がリンクを張った。読み直す。
                Ok(meta) if meta.file_type().is_symlink() => continue,
                Ok(_) => return Ok(Linked::Blocked),
                Err(_) => {}
            },
        }
        match symlink(target, at) {
            // ほかの依頼が先に張った。読み直す。
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            result => return result.map(|()| Linked::Done),
        }
    }
    match std::fs::read_link(at) {
        Ok(current) if current == target => Ok(Linked::Done),
        _ => Err(std::io::Error::other(
            "ほかの依頼と競合したため、リンクを作成できません",
        )),
    }
}

/// 前の先へのリンク `at` を、`target` へのリンクに置き換えます。外す前に、もう一度今の先を確かめ（ほかの依頼がもう
/// 張り直していれば何もしない）、横に作った新しいリンクを名前の付け替えで重ねる（リンクが無くなる間を作らない）。
fn replace_link(target: &Path, at: &Path) -> std::io::Result<()> {
    if std::fs::read_link(at)? == target {
        return Ok(());
    }
    let name = at
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let staged = at.with_file_name(format!(".{name}.{}.link", uuid::Uuid::new_v4()));
    symlink(target, &staged)?;
    // 置き換える先がリンクのままのときだけ重ねる（リンクでない物になっていたら触らない）。
    let still_link = at
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    let result = if still_link {
        std::fs::rename(&staged, at)
    } else {
        Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
    };
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}

#[cfg(unix)]
fn symlink(target: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _at: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("シンボリックリンクを作成できません"))
}

/// `initialize` で名乗る中身。
pub(super) fn client_info() -> Value {
    json!({"clientInfo": {"name": CLIENT_NAME, "title": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION")}})
}

/// app-server を起こし、初めのあいさつ（`initialize`・`initialized`）を済ませます。
async fn spawn(cli: &Path, home: Home, workspace: &Path, token: &str) -> Result<Io> {
    let mut command = base_command(cli);
    command
        .arg("app-server")
        .env("CODEX_HOME", &home.path)
        .env(TOKEN_ENV, token)
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // unix では、手放したときにプロセスグループの見張りが止める（`claude_code::Job::command_with` と同じ）。
        .kill_on_drop(cfg!(not(unix)));
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| anyhow!("Codex CLI（app-server）を起動できません: {error}"))?;
    let group = tools::ProcessGroupGuard::new(&child, cli.as_os_str());
    let stderr = Arc::new(Mutex::new(Vec::new()));
    if let Some(pipe) = child.stderr.take() {
        tokio::spawn(keep_tail(pipe, stderr.clone()));
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Codex CLI の出力を読み取れません。"))?;
    let mut io = Io {
        stdin: child.stdin.take(),
        process: Some(Process {
            _group: group,
            child,
        }),
        lines: BufReader::new(stdout).lines(),
        stderr,
        next_id: 0,
        _home: home._guard,
    };
    io.request("initialize", client_info()).await?;
    io.send(&json!({"method": "initialized", "params": {}}))
        .await?;
    Ok(io)
}

impl Io {
    async fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("Codex CLI の入力が閉じています。"))?;
        stdin.write_all(format!("{message}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    /// 頼みを送り、その番号を返します（答えは呼んだ側が読む）。
    async fn start_request(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"id": id, "method": method, "params": params}))
            .await?;
        Ok(id)
    }

    /// 頼みを送り、その答えを待ちます（あいさつと会話の始まりだけ。待つ間の知らせは見送り、CLI からの頼みは断る）。
    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.start_request(method, params).await?;
        loop {
            let Some(message) = self.next_message().await? else {
                return Err(self.ended(method));
            };
            if message.get("method").is_some() {
                if message.get("id").is_some() {
                    self.decline(&message).await?;
                }
                continue;
            }
            if message["id"] != json!(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(anyhow::Error::new(RpcFailure::Rejected {
                    method: method.to_owned(),
                    code: error["code"].as_i64(),
                    message: error["message"].as_str().unwrap_or_default().to_owned(),
                }));
            }
            return Ok(message["result"].clone());
        }
    }

    async fn next_message(&mut self) -> Result<Option<Value>> {
        loop {
            let Some(line) = self.lines.next_line().await? else {
                return Ok(None);
            };
            if let Ok(message) = serde_json::from_str::<Value>(&line) {
                return Ok(Some(message));
            }
        }
    }

    /// CLI が終わってしまったときの失敗（標準エラーの終わりを添える）。
    fn ended(&self, what: &str) -> anyhow::Error {
        let detail = String::from_utf8_lossy(
            &self
                .stderr
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
        .trim()
        .to_owned();
        let mut message = format!("Codex CLI（app-server）が {what} の途中で終了しました。");
        if !detail.is_empty() {
            message.push('\n');
            message.push_str(&tools::truncate_chars(&detail, ERROR_TAIL_CHARS));
        }
        anyhow!(explain(message))
    }

    /// CLI からの頼み（確認・質問・ツールの呼び出し）を断ります。確認と実行は tanacode-ex の MCP サーバーを通るので、
    /// CLI の側では何も許さない。
    async fn decline(&mut self, request: &Value) -> Result<()> {
        self.send(&decline_reply(request)).await
    }
}

/// CLI からの頼みに返す、断りの返事（確認は decline、質問は答え無し、MCP の問い合わせは decline、ほかは知らない頼み）。
pub(super) fn decline_reply(request: &Value) -> Value {
    let id = request["id"].clone();
    match request["method"].as_str().unwrap_or_default() {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"id": id, "result": {"decision": "decline"}})
        }
        "item/tool/requestUserInput" => json!({"id": id, "result": {"answers": {}}}),
        "mcpServer/elicitation/request" => {
            json!({"id": id, "result": {"action": "decline", "content": null}})
        }
        method => {
            json!({"id": id, "error": {"code": METHOD_NOT_FOUND, "message": format!("{CLIENT_NAME} does not handle {method}")}})
        }
    }
}

/// app-server の項目（`ThreadItem`、camelCase）を、`codex exec --json` の項目（snake_case）の形に直します。
/// 直した項目は `StreamState::item` が読む（会話と画面の出来事の作り方を 1 か所にする）。
fn exec_item(item: &Value) -> Value {
    let mut item = item.clone();
    let kind = item["type"].as_str().unwrap_or_default().to_owned();
    let exec = match kind.as_str() {
        "agentMessage" => "agent_message",
        "mcpToolCall" => "mcp_tool_call",
        "webSearch" => "web_search",
        "commandExecution" => "command_execution",
        "fileChange" => "file_change",
        "plan" => "todo_list",
        "reasoning" => {
            // 考えは、要約（summary）があればそれを、無ければ中身（content）を 1 つの文にする。
            let join = |field: &str| {
                item[field].as_array().map(|parts| {
                    parts
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            };
            let text = join("summary")
                .filter(|text| !text.trim().is_empty())
                .or_else(|| join("content"))
                .unwrap_or_default();
            item["text"] = json!(text);
            "reasoning"
        }
        // 自分の発言の写しと、会話の圧縮の知らせは使わない。
        "userMessage" | "contextCompaction" => return Value::Null,
        other => return json!({"type": format!("app/{other}"), "item": item}),
    };
    item["type"] = json!(exec);
    item
}

/// 依頼（`turn/start`）の中身。組み込みを使わせるときは、確認を通したコマンドと変更を tanacode-ex のツールと同じ権限で
/// 動かさせ（サンドボックス無し）、確認の決まりも依頼ごとに言い直す。
fn turn_params(
    thread_id: &str,
    (input, client_id): (Value, &str),
    effort: Option<&str>,
    builtin: bool,
) -> Value {
    let mut params =
        json!({"threadId": thread_id, "input": input, "clientUserMessageId": client_id});
    if let Some(effort) = effort {
        params["effort"] = json!(effort);
    }
    if builtin {
        params["approvalPolicy"] = json!(codex_tools::APPROVAL_POLICY);
        params["sandboxPolicy"] = json!({"type": "dangerFullAccess"});
    }
    params
}

/// 1 回の依頼の終わり方。
enum TurnEnd {
    Completed(Done),
    /// 人が止めて、CLI がターンを終えた。
    Interrupted(Option<String>),
}

/// 会話（thread）で依頼を 1 つ頼み、ターンの終わり（`turn/completed`）まで出来事を読みます。
struct Turn<'a, 'b> {
    io: &'b mut Io,
    thread_id: &'b str,
    label: &'a str,
    /// 依頼するモデル（利用枠の上限で止まったとき、どの枠を待つかを決める）。
    model: &'a str,
    interrupts: Option<tokio::sync::watch::Receiver<u64>>,
    handover: &'a Handover,
    /// 組み込みのツールの確認（使わせるときだけ）。
    gate: Option<&'b mut Gate<'a>>,
    /// 作業の途中の依頼。
    steers: &'b mut Option<tokio::sync::mpsc::Receiver<super::Steer>>,
    /// 途中の依頼に添えた画像を置くフォルダ。
    files: &'b PrivateDir,
}

/// `model/list` で 1 回に受け取るモデルの数。
const MODEL_LIST_LIMIT: u32 = 1_000;

/// `turn/steer` で渡し、会話に入ったとまだ分からない途中の依頼。
struct Steering {
    /// 頼みの番号。
    rpc: Value,
    /// 受け付けの答えが来た。
    accepted: bool,
    written: super::Written,
}

/// `model/list` の答えから、モデルが画像を読めるか。失敗の答えなら `None`。一覧に無いモデルは、始めた依頼の画像と同じく
/// 読めるとみなします。
fn reads_images(reply: &Value, model: &str) -> Option<bool> {
    let models = reply["result"]["data"].as_array()?;
    let known = models
        .iter()
        .find(|item| item["model"] == model || item["id"] == model)
        .and_then(|item| item["inputModalities"].as_array());
    Some(known.is_none_or(|kinds| kinds.iter().any(|kind| kind == "image")))
}

/// 途中の依頼を渡せないと答えます。Runtime が待つのをやめていたら、順番待ちに戻します。
fn turn_down(steer: super::Steer, reason: super::Taken, handover: &Handover) {
    match steer.answer.send(reason) {
        Ok(()) => {}
        Err(super::Taken::NoImages | super::Taken::Later) => handover.passed_later(),
        Err(_) => handover.passed_back(false),
    }
}

/// モデルが画像を読めるかの確かめ（1 つのターンで 1 回だけ聞く）。読めないモデルに渡すと、Codex は画像だけを捨てて文を渡す。
#[derive(Default)]
struct ImageCheck {
    /// `model/list` を送った頼みの番号。
    rpc: Option<Value>,
    /// 答え。
    reads: Option<bool>,
    /// 答えを待っている依頼と、待つ期限。
    held: Option<(super::Steer, tokio::time::Instant)>,
}

impl ImageCheck {
    /// 待っている依頼の期限まで待ちます。待っていなければ終わりません。
    async fn expired(&self) {
        match &self.held {
            Some((_, until)) => tokio::time::sleep_until(*until).await,
            None => std::future::pending().await,
        }
    }
}

/// 途中の依頼を、動いているターン `turn` に足します。画像をファイルに置けなければ、文だけを渡さずに戻します。
async fn pass_steer(
    io: &mut Io,
    (thread_id, turn): (&str, &str),
    files: &PrivateDir,
    steer: super::Steer,
    handover: &Handover,
) -> Result<Option<Steering>> {
    let id = uuid::Uuid::new_v4().to_string();
    // 画像の場所はモデルにも伝わるので、ほかの依頼の画像で上書きしない名前にする。
    let Ok(images) = write_images(files, &format!("steer-{id}"), &steer.images) else {
        turn_down(steer, super::Taken::NotNow, handover);
        return Ok(None);
    };
    let params = json!({
        "threadId": thread_id,
        "expectedTurnId": turn,
        "clientUserMessageId": id,
        "input": turn_input(&steer.prompt, &images),
    });
    handover.passed_written();
    let rpc = io.start_request("turn/steer", params).await?;
    Ok(Some(Steering {
        rpc: json!(rpc),
        accepted: false,
        written: super::Written {
            id,
            answer: Some(steer.answer),
        },
    }))
}

/// 会話に入った人の発言の項目なら、こちらで付けた ID（付けていない・知らない CLI なら空）。
fn user_message(item: &Value) -> Option<&str> {
    (item["type"] == "userMessage").then(|| item["clientId"].as_str().unwrap_or_default())
}

/// ターンが終わったのに会話に入らなかった途中の依頼の行方を決めます。Codex は、止めると、受け付けただけの依頼を捨てます
/// （Codex CLI 0.180.0 の app-server を偽の API につないで確かめた）。
async fn settle(io: &mut Io, mut steering: Steering, interrupted: bool, handover: &Handover) {
    // ターンの終わりと行き違ったときは、受け付けたかの答えがあとから来る。
    let mut refused = false;
    if !steering.accepted {
        let answer = tokio::time::timeout(super::STEER_SETTLE, async {
            loop {
                match io.next_message().await {
                    Ok(Some(message)) if message["id"] == steering.rpc => {
                        return Some(message.get("error").is_none());
                    }
                    Ok(Some(message))
                        if message.get("method").is_some() && message.get("id").is_some() =>
                    {
                        let _ = io.decline(&message).await;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => return None,
                }
            }
        })
        .await;
        if let Ok(Some(accepted)) = answer {
            refused = !accepted;
            steering.accepted = accepted;
        }
    }
    if refused || (interrupted && steering.accepted) {
        handover.passed_back(false);
    } else {
        handover.passed_unknown();
    }
    steering.written.received();
}

impl Turn<'_, '_> {
    async fn run(
        self,
        input: Value,
        effort: Option<&str>,
        history: &mut Vec<Message>,
        (tx, seen): (&crate::runtime::UiSender, &Seen),
    ) -> Result<TurnEnd, Failure> {
        let Self {
            io,
            thread_id,
            label,
            model,
            mut interrupts,
            handover,
            mut gate,
            steers,
            files,
        } = self;
        let fail = |error: anyhow::Error, started: bool| Failure { error, started };
        let own_id = uuid::Uuid::new_v4().to_string();
        let params = turn_params(thread_id, (input, &own_id), effort, gate.is_some());
        let start_id = io
            .start_request("turn/start", params)
            .await
            .map_err(|error| fail(error, false))?;
        let mut stream = StreamState::new(label);
        stream.unknown = seen.clone();
        stream.thread_id = Some(thread_id.to_owned());
        let mut turn_id: Option<String> = None;
        // 人が止めた。ターンの番号が分かったら（分かっていれば すぐ）CLI に止める頼みを送る。
        let mut interrupted = false;
        let mut interrupt_sent = false;
        // 発言に付けた ID を項目に付けて返す CLI か（この依頼の発言の項目で分かる）。返さなければ、途中の依頼が届いたかを
        // 確かめられない。
        let mut echoes: Option<bool> = None;
        let mut steering: Option<Steering> = None;
        let mut check = ImageCheck::default();
        loop {
            if interrupted
                && !interrupt_sent
                && let Some(turn) = turn_id.as_deref()
            {
                interrupt_sent = true;
                let params = json!({"threadId": thread_id, "turnId": turn});
                io.start_request("turn/interrupt", params)
                    .await
                    .map_err(|error| fail(error, stream.started))?;
            }
            let message = tokio::select! {
                message = io.next_message() => message.map_err(|error| fail(error, stream.started))?,
                changed = async {
                    match interrupts.as_mut() {
                        Some(receiver) => receiver.changed().await,
                        None => std::future::pending().await,
                    }
                }, if !interrupted => {
                    if changed.is_ok() {
                        interrupted = true;
                    } else {
                        interrupts = None;
                    }
                    continue;
                }
                steer = super::next_steer(steers), if steering.is_none() && check.held.is_none() => {
                    let refused = match turn_id.as_deref() {
                        _ if echoes == Some(false) => super::Taken::Unsupported,
                        Some(turn) if echoes.is_some() && !interrupted => {
                            if steer.images.is_empty() || check.reads == Some(true) {
                                steering = pass_steer(io, (thread_id, turn), files, steer, handover)
                                    .await
                                    .map_err(|error| fail(error, stream.started))?;
                            } else if check.reads == Some(false) {
                                turn_down(steer, super::Taken::NoImages, handover);
                            } else if check.rpc.is_some() {
                                // もう聞いたが答えが無い。同じ作業の中では待ち直さない。
                                turn_down(steer, super::Taken::Later, handover);
                            } else {
                                let params = json!({"includeHidden": true, "limit": MODEL_LIST_LIMIT});
                                let rpc = io
                                    .start_request("model/list", params)
                                    .await
                                    .map_err(|error| fail(error, stream.started))?;
                                check.rpc = Some(json!(rpc));
                                let until = tokio::time::Instant::now() + super::IMAGE_CHECK_WAIT;
                                check.held = Some((steer, until));
                            }
                            continue;
                        }
                        _ => super::Taken::NotNow,
                    };
                    let _ = steer.answer.send(refused);
                    continue;
                }
                () = check.expired() => {
                    if let Some((steer, _)) = check.held.take() {
                        turn_down(steer, super::Taken::Later, handover);
                    }
                    continue;
                }
                next = async {
                    match gate.as_mut() {
                        Some(gate) => gate.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let (reply, text) = match (next, gate.as_mut()) {
                        (Next::Answer(answered), Some(gate)) => {
                            let rpc = answered.rpc.clone();
                            let refused = gate.answered(answered);
                            let decision = if refused.is_some() { "decline" } else { "accept" };
                            let reply = json!({"id": rpc, "result": {"decision": decision}});
                            (Some(reply), refused)
                        }
                        (Next::Note(text), _) => (None, Some(codex_tools::note(&text))),
                        _ => continue,
                    };
                    // 断ったわけは、断りの返事より先に届ける（モデルが次に読むときに、もう入っているように）。
                    if let (Some(text), Some(turn), false) = (text, turn_id.as_deref(), interrupted) {
                        let params = json!({
                            "threadId": thread_id,
                            "expectedTurnId": turn,
                            "input": [{"type": "text", "text": text}],
                        });
                        io.start_request("turn/steer", params)
                            .await
                            .map_err(|error| fail(error, stream.started))?;
                    }
                    if let Some(reply) = reply {
                        io.send(&reply)
                            .await
                            .map_err(|error| fail(error, stream.started))?;
                    }
                    continue;
                }
            };
            let Some(message) = message else {
                return Err(fail(io.ended("依頼"), stream.started));
            };
            let method = message["method"].as_str();
            match (method, message.get("id")) {
                // CLI からの頼み。組み込みのツールの確認は Runtime に回し、答えはあとで返す。
                (Some(_), Some(_)) if gate.as_mut().is_some_and(|gate| gate.ask(&message)) => {}
                (Some(_), Some(_)) => io
                    .decline(&message)
                    .await
                    .map_err(|error| fail(error, stream.started))?,
                // 頼みへの答え（`turn/start` の答えで、ターンの番号が分かる）。
                (None, Some(id)) => {
                    if *id == json!(start_id) {
                        if let Some(error) = message.get("error") {
                            let text = error["message"].as_str().unwrap_or_default();
                            let text = explain(format!("Codex CLI が依頼を拒否しました: {text}"));
                            // 管理者の決まりで、確認の決まりやサンドボックスを変えられないのかもしれない。
                            let error = if gate.is_some() {
                                anyhow::Error::new(codex_tools::Refused(text))
                            } else {
                                anyhow!(text)
                            };
                            return Err(fail(error, false));
                        }
                        // app-server が依頼を受け付けた。
                        handover.taken();
                        turn_id = message["result"]["turn"]["id"].as_str().map(str::to_owned);
                    } else if check.rpc.as_ref() == Some(id) {
                        check.reads = reads_images(&message, model);
                        if let Some((steer, _)) = check.held.take() {
                            match (check.reads, turn_id.as_deref()) {
                                _ if interrupted => {
                                    turn_down(steer, super::Taken::NotNow, handover);
                                }
                                (Some(true), Some(turn)) => {
                                    steering =
                                        pass_steer(io, (thread_id, turn), files, steer, handover)
                                            .await
                                            .map_err(|error| fail(error, stream.started))?;
                                }
                                (Some(false), _) => {
                                    turn_down(steer, super::Taken::NoImages, handover);
                                }
                                _ => turn_down(steer, super::Taken::Later, handover),
                            }
                        }
                    } else if let Some(mut sent) = steering.take_if(|sent| sent.rpc == *id) {
                        // ターンが先に終わっていた（足せないターンだった）なら、入っていない。
                        if message.get("error").is_some() {
                            handover.passed_back(false);
                            sent.written.received();
                        } else {
                            sent.written.received();
                            sent.accepted = true;
                            steering = Some(sent);
                        }
                    }
                }
                (Some(method), None) => {
                    let params = &message["params"];
                    match method {
                        "turn/started" => {
                            turn_id = turn_id
                                .or_else(|| params["turn"]["id"].as_str().map(str::to_owned));
                        }
                        "item/started" | "item/completed" => {
                            let done = method == "item/completed";
                            if let Some(id) = user_message(&params["item"]) {
                                echoes.get_or_insert(id == own_id);
                                // 組み込みのツールの添え書きも、会話に入ると人の発言の項目になる。受け付けの答えだけでは、
                                // 止めると捨てられる。
                                for part in
                                    params["item"]["content"].as_array().into_iter().flatten()
                                {
                                    handover
                                        .news_entered(part["text"].as_str().unwrap_or_default());
                                }
                                if done
                                    && let Some(mut sent) =
                                        steering.take_if(|sent| sent.written.id == id)
                                {
                                    handover.passed_arrived(history);
                                    sent.written.received();
                                }
                                continue;
                            }
                            // 組み込みのツールは、tanacode-ex のツールの呼び出しと同じ形で会話に残す。
                            if let Some((items, unapproved)) = gate
                                .as_mut()
                                .and_then(|gate| gate.item(&params["item"], done))
                            {
                                for item in items {
                                    if opens_output(&item, done) {
                                        handover.answering();
                                    }
                                    let before = history.len();
                                    stream.item(&item, done, history, tx);
                                    let from = stream.recorded_from(before);
                                    handover.recorded(history.get(from..).unwrap_or_default());
                                }
                                if let Some(name) = unapproved {
                                    let _ = tx.send(UiEvent::Aside(Aside::keyed(
                                        AsideKind::Warning,
                                        "cli_builtin_unapproved",
                                        &name,
                                    )));
                                }
                                continue;
                            }
                            let item = exec_item(&params["item"]);
                            if item.is_null() {
                                continue;
                            }
                            if let Some(name) = item["type"]
                                .as_str()
                                .and_then(|kind| kind.strip_prefix("app/"))
                            {
                                stream.unknown(&format!("item/{name}"), &item["item"], tx);
                                continue;
                            }
                            if opens_output(&item, done) {
                                handover.answering();
                            }
                            let before = history.len();
                            stream.item(&item, done, history, tx);
                            let from = stream.recorded_from(before);
                            handover.recorded(history.get(from..).unwrap_or_default());
                        }
                        "turn/completed" => {
                            for item in gate
                                .as_mut()
                                .map(|gate| gate.end_turn())
                                .unwrap_or_default()
                            {
                                stream.item(&item, true, history, tx);
                            }
                            let turn = &params["turn"];
                            if let Some(sent) = steering.take() {
                                let stopped = turn["status"] == "interrupted";
                                settle(io, sent, stopped, handover).await;
                            }
                            match turn["status"].as_str().unwrap_or_default() {
                                "interrupted" => return Ok(TurnEnd::Interrupted(stream.thread_id)),
                                "failed" => {
                                    stream.usage_limited = is_usage_limit(&turn["error"]);
                                    stream.cause = cause_of_info(&turn["error"]);
                                    stream.fatal = Some(error_text(&turn["error"]["message"]));
                                }
                                // 止めたときにちょうど終わっていた（completed）なら、今までどおり答えとして足す。
                                _ => {
                                    handover.answering();
                                    stream.completed = true;
                                }
                            }
                            break;
                        }
                        "error" => {
                            // 直して続ける失敗（willRetry）は補足の行に出すだけ。
                            if params["willRetry"] == true {
                                let text = params["error"]["message"].as_str().unwrap_or_default();
                                let _ = tx.send(UiEvent::Aside(Aside::new(
                                    AsideKind::Warning,
                                    text,
                                    "",
                                )));
                            } else {
                                stream.usage_limited = is_usage_limit(&params["error"]);
                                stream.cause = cause_of_info(&params["error"]);
                                stream.fatal = Some(error_text(&params["error"]["message"]));
                            }
                        }
                        method if KNOWN_NOTIFICATIONS.contains(&method) => {}
                        method => stream.unknown(method, params, tx),
                    }
                }
                (None, None) => {}
            }
        }
        let started = stream.started;
        if let Some(message) = stream.fatal.take() {
            let error = if stream.usage_limited {
                anyhow::Error::new(limit_hit(
                    message,
                    stream.thread_id.as_deref(),
                    model,
                    crate::store::now_secs(),
                ))
            } else {
                super::refused(stream.cause, explain(message))
            };
            return Err(Failure { error, started });
        }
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
        let done = Done {
            answer,
            session_id: stream.thread_id,
        };
        Ok(if interrupted {
            TurnEnd::Interrupted(done.session_id)
        } else {
            TurnEnd::Completed(done)
        })
    }
}

/// 依頼の文と添付の画像を、`turn/start` の入力にします。
fn turn_input(prompt: &str, images: &[PathBuf]) -> Value {
    let mut input = vec![json!({"type": "text", "text": prompt})];
    input.extend(
        images
            .iter()
            .map(|path| json!({"type": "localImage", "path": path})),
    );
    Value::Array(input)
}

/// 依頼を app-server で動かします。置き場（`OwnLoop::live`）があれば立ち上げたままにし、無ければ依頼が終わったら閉じます。
/// app-server を使えない CLI（起こせない・初めの頼みで形が合わない）なら、この依頼を `codex exec` の道でやり直します。
pub(super) async fn run(connection: &Connection, model: &str, run: OwnLoop<'_>) -> Result<LoopEnd> {
    let cli = resolve(connection).await?;
    if unavailable(&cli) {
        // 使えないと分かる前に、このエージェントで起こした app-server が残っていれば、標準入力を閉じて待つ形で閉じ、
        // 止め終わってから exec を使う（同じ会話を app-server と exec の 2 つが書かないように）。
        if let Some(slot) = run.live {
            slot.settled().await;
            if slot.is_open() {
                super::close_live(slot, super::CloseCause::Changed);
            }
            slot.closed().await;
        }
        return exec(connection, model, run).await;
    }
    let OwnLoop {
        workspace,
        system,
        label,
        history,
        images,
        tools,
        tx,
        requests,
        mut steers,
        mut session,
        context,
        live,
        handover,
    } = run;
    let Some(prompt) = history
        .last()
        .and_then(Message::user_text)
        .map(str::to_owned)
    else {
        return Err(anyhow!("依頼がありません。"));
    };
    let earlier = history.len() - 1;
    let seen = Seen::default();
    let resume = session.as_deref().and_then(|id| id.clone());
    let offer = offer(&cli, tools);
    let builtin = !offer.builtin.is_empty();
    let print = fingerprint(&cli, model, workspace, system, (tools, builtin), connection);
    let effort = connection.effort.as_deref();
    // 起こしている途中・止めている途中なら、その終わりを待つ（`claude_code::run` と同じ）。
    if let Some(slot) = live {
        slot.settled().await;
    }
    let (held, epoch) = live.map_or((None, 0), |slot| slot.take());
    let note_closed = |cause| {
        if let Some(slot) = live {
            slot.note_closed(cause);
        }
    };
    let held = match held {
        Some(LiveProcess::Codex(mut process)) => match process.fits(print, resume.as_deref()) {
            Ok(()) => Some(process),
            Err(cause) => {
                note_closed(cause);
                stop_and_wait(LiveProcess::Codex(process)).await;
                None
            }
        },
        Some(other) => {
            note_closed(super::CloseCause::Changed);
            stop_and_wait(other).await;
            None
        }
        None => None,
    };
    let interrupts = live.map(super::LiveSlot::watch_interrupts);
    if let Some(mut process) = held {
        process.server.set_requests(requests.clone());
        if let Some(aside) = process.note.take() {
            let _ = tx.send(UiEvent::Aside(aside));
        }
        let image_paths = write_images(&process.files, "image", images)?;
        // 手でオンラインにして新しく始めた空の会話なら、これまでの記録を添える。
        let first = compose(handover, &history[..earlier], &prompt, !process.blank);
        let thread = process.thread_id.clone().unwrap_or_default();
        let mut gate = process
            .builtin
            .then(|| Gate::new(requests.clone(), workspace));
        let turn = Turn {
            io: &mut process.io,
            files: &process.files,
            thread_id: &thread,
            label,
            model,
            interrupts: interrupts.clone(),
            handover,
            gate: gate.as_mut(),
            steers: &mut steers,
        };
        match turn
            .run(
                turn_input(&first, &image_paths),
                effort,
                history,
                (tx, &seen),
            )
            .await
        {
            Ok(end) => {
                process.blank = false;
                keep(live, process, epoch, gate).await;
                return Ok(end_of(end, &mut session, context));
            }
            Err(failure) if !failure.started => {
                note_closed(super::CloseCause::Died);
                stop_and_wait(LiveProcess::Codex(process)).await;
            }
            Err(failure) => {
                forget(&mut session);
                return Err(failure.error);
            }
        }
    }
    let server = mcp_server::start(
        &offer.tools,
        requests.clone(),
        super::tool_files(crate::ProviderKind::Codex),
    )
    .await?;
    let files = PrivateDir::create()?;
    let image_paths = write_images(&files, "image", images)?;
    let settings = ThreadSettings {
        workspace,
        model,
        instructions: instructions(system, builtin),
        config: config_overrides(&server, builtin, connection.builtins.web_search, effort),
        // 親の会話だけを CLI に残す。子エージェントの会話は残さない。
        persist: session.is_some(),
        builtin,
    };
    // 起こして、続いている会話があれば付ける（付けられなければ新しく始める）。起こせない・初めの頼みで形が合わないなら、
    // app-server を使えない CLI として覚え、この依頼を `codex exec` の道でやり直す（理由は補足の行に出す）。
    // 専用の CODEX_HOME を用意できない・設定が原因で会話を始められないのは、この依頼だけの失敗にする。
    // この置き場の app-server はもう取り出して止めてある（`take`）ので、ほかに閉じる物は無い。
    let (mut io, opened, blocked) =
        match start(&cli, workspace, &server.token, &settings, resume.as_deref()).await {
            Ok(started) => started,
            // 組み込みを使わせる設定を CLI が受け付けない。tanacode-ex のツールで、この依頼をやり直す。
            Err(StartError::Request(error)) if error.is::<codex_tools::Refused>() => {
                codex_tools::mark_refused(&cli);
                drop((server, interrupts));
                let again = OwnLoop {
                    workspace,
                    system,
                    label,
                    history,
                    images,
                    tools,
                    tx,
                    requests,
                    steers,
                    session,
                    context,
                    live,
                    handover,
                };
                return Box::pin(self::run(connection, model, again)).await;
            }
            Err(StartError::Request(error)) => return Err(error),
            Err(StartError::Server(error)) => {
                mark_unavailable(&cli);
                let _ = tx.send(UiEvent::Aside(fallback_aside(&error)));
                drop((server, steers));
                // exec の依頼では止める見張りを持たない（持ったままだと、止めたときに Runtime が CLI の中で止まるのを待つ）。
                drop(interrupts);
                let run = OwnLoop {
                    workspace,
                    system,
                    label,
                    history,
                    images,
                    tools,
                    tx,
                    requests,
                    steers: None,
                    session,
                    context,
                    live: None,
                    handover,
                };
                return exec(connection, model, run).await;
            }
        };
    if let Some(aside) = blocked_aside(&blocked) {
        let _ = tx.send(UiEvent::Aside(aside));
    }
    let (mut thread, mut resumed) = match opened {
        Opened::Resumed(thread) => (thread, true),
        Opened::Fresh(thread) => (thread, false),
    };
    loop {
        // 新しく始めた会話には、これまでの記録を添える（CLI 側の会話には、こちらの会話が無い）。
        let input = compose(handover, &history[..earlier], &prompt, resumed);
        if let Some(slot) = session.as_deref_mut() {
            *slot = Some(thread.clone());
        }
        let mut gate = builtin.then(|| Gate::new(requests.clone(), workspace));
        let turn = Turn {
            io: &mut io,
            files: &files,
            thread_id: &thread,
            label,
            model,
            interrupts: interrupts.clone(),
            handover,
            gate: gate.as_mut(),
            steers: &mut steers,
        };
        match turn
            .run(
                turn_input(&input, &image_paths),
                effort,
                history,
                (tx, &seen),
            )
            .await
        {
            Ok(end) => {
                let process = Live {
                    io,
                    server,
                    files,
                    fingerprint: print,
                    thread_id: Some(thread),
                    blank: false,
                    note: None,
                    builtin,
                };
                keep(live, process, epoch, gate).await;
                return Ok(end_of(end, &mut session, context));
            }
            // 付けた会話で、何も出ないうちに失敗した（CLI 側の会話が壊れているなど）。新しく始めて記録を添える
            // （`codex::run` の exec の道と同じ）。
            Err(failure) if resumed && !failure.started => {
                forget(&mut session);
                history.truncate(earlier + 1);
                thread = open_thread(&mut io, &settings, None).await?;
                resumed = false;
            }
            // 組み込みを使わせる頼み方を CLI が受け付けない。上と同じく、tanacode-ex のツールでやり直す。
            Err(failure) if failure.error.is::<codex_tools::Refused>() => {
                codex_tools::mark_refused(&cli);
                drop((server, interrupts, io));
                history.truncate(earlier + 1);
                let again = OwnLoop {
                    workspace,
                    system,
                    label,
                    history,
                    images,
                    tools,
                    tx,
                    requests,
                    steers,
                    session,
                    context,
                    live,
                    handover,
                };
                return Box::pin(self::run(connection, model, again)).await;
            }
            Err(failure) => {
                forget(&mut session);
                return Err(failure.error);
            }
        }
    }
}

/// うまく終わった CLI を、立ち上げたままの置き場へ戻します。置き場が無ければ止める。動いたままのコマンドがあるときも
/// 止める（確認の画面の外で動き続けないように。次の依頼は、続きの会話で起こし直す）。
async fn keep(live: Option<&super::LiveSlot>, process: Live, epoch: u64, gate: Option<Gate<'_>>) {
    let left = gate.is_some_and(|gate| gate.left_running());
    match live {
        Some(slot) if !left => {
            slot.put(LiveProcess::Codex(process), epoch);
        }
        slot => {
            if let Some(slot) = slot {
                slot.note_closed(super::CloseCause::Changed);
            }
            stop_and_wait(LiveProcess::Codex(process)).await;
        }
    }
}

/// 会話の開き方。
enum Opened {
    /// 続いている会話に付けた。
    Resumed(String),
    /// 新しく始めた（続ける会話が無い・付けられなかった）。
    Fresh(String),
}

/// 起こして会話を開くまでに失敗したところ。
enum StartError {
    /// この依頼だけの失敗。専用の `CODEX_HOME` を用意できなかった（手元のファイルの失敗）・`thread/start` を設定が原因で
    /// 断られた（モデルなど）。app-server は使えるかもしれない。
    Request(anyhow::Error),
    /// app-server が起きない・`initialize` に失敗した・`thread/start` で話し方が合わない（知らない頼み・解けない答え）。
    /// この CLI は app-server を使えない。
    Server(anyhow::Error),
}

/// app-server を起こし、会話を開きます（`resume` があれば付け、付けられなければ新しく始める）。リンクにできなかった物の
/// 名前も返します。
async fn start(
    cli: &Path,
    workspace: &Path,
    token: &str,
    settings: &ThreadSettings<'_>,
    resume: Option<&str>,
) -> Result<(Io, Opened, Vec<&'static str>), StartError> {
    let home = dedicated_home().map_err(StartError::Request)?;
    let blocked = home.blocked.clone();
    let mut io = spawn(cli, home, workspace, token)
        .await
        .map_err(StartError::Server)?;
    if let Some(id) = resume
        && let Ok(thread) = open_thread(&mut io, settings, Some(id)).await
    {
        return Ok((io, Opened::Resumed(thread), blocked));
    }
    let thread = open_thread(&mut io, settings, None)
        .await
        .map_err(classify_open_failure)?;
    Ok((io, Opened::Fresh(thread), blocked))
}

/// 専用の `CODEX_HOME` でリンクにできなかった物を伝える、会話の補足の行。
fn blocked_aside(blocked: &[&str]) -> Option<Aside> {
    (!blocked.is_empty()).then(|| {
        Aside::new(
            AsideKind::Warning,
            &crate::locale::text("codex_home_not_linked"),
            &blocked.join(", "),
        )
    })
}

/// この依頼を `codex exec` の道で動かします（app-server を使えない CLI のとき）。立ち上げたままにはしない。
async fn exec(connection: &Connection, model: &str, mut run: OwnLoop<'_>) -> Result<LoopEnd> {
    run.live = None;
    // 途中で入力を足す方法が無い。
    run.steers = None;
    super::mark_steer_refused(&connection.id, model);
    super::codex::run(connection, model, run)
        .await
        .map(LoopEnd::Answered)
}

/// 会話を始める（`resume` があれば付ける）。会話の ID を返します。
async fn open_thread(
    io: &mut Io,
    settings: &ThreadSettings<'_>,
    resume: Option<&str>,
) -> Result<String> {
    let method = if resume.is_some() {
        "thread/resume"
    } else {
        "thread/start"
    };
    let result = io.request(method, settings.params(resume)).await?;
    // 確認を求めさせる決まりになっていない会話では、組み込みを使わせない。
    if settings.builtin && result["approvalPolicy"] != codex_tools::APPROVAL_POLICY {
        return Err(anyhow::Error::new(codex_tools::Refused(format!(
            "Codex CLI の確認の設定が {} になりました。",
            result["approvalPolicy"]
        ))));
    }
    result["thread"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow::Error::new(RpcFailure::Malformed(method.to_owned())))
}

/// app-server の頼みの失敗のうち、答えが届いたもの（判定は型で行い、文は画面に出すだけ）。
#[derive(Debug)]
enum RpcFailure {
    /// 頼みを断られた（JSON-RPC の `error`）。
    Rejected {
        method: String,
        code: Option<i64>,
        message: String,
    },
    /// 答えの形が解けない（会話の ID が無いなど）。
    Malformed(String),
}

impl RpcFailure {
    /// 話し方が合わない失敗か（知らない頼み・解けない答え）。設定が原因の断り（モデルなど）は違う。
    fn is_protocol_mismatch(&self) -> bool {
        match self {
            Self::Rejected { code, .. } => *code == Some(METHOD_NOT_FOUND),
            Self::Malformed(_) => true,
        }
    }
}

impl std::fmt::Display for RpcFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected {
                method, message, ..
            } => write!(f, "Codex CLI が {method} を拒否しました: {message}"),
            Self::Malformed(method) => {
                write!(f, "Codex CLI の {method} の応答を読み取れませんでした。")
            }
        }
    }
}

impl std::error::Error for RpcFailure {}

/// 会話を始める頼み（`thread/start`）の失敗を分けます。話し方が合わないなら app-server を使えない CLI、
/// ほかの断り（モデルなど設定が原因）や途中で終わったのは、この依頼だけの失敗。
fn classify_open_failure(error: anyhow::Error) -> StartError {
    let mismatch = error
        .downcast_ref::<RpcFailure>()
        .is_some_and(RpcFailure::is_protocol_mismatch);
    if mismatch {
        StartError::Server(error)
    } else {
        StartError::Request(error)
    }
}

fn end_of(
    end: TurnEnd,
    session: &mut Option<&mut Option<String>>,
    context: Option<&ContextReport>,
) -> LoopEnd {
    match end {
        TurnEnd::Completed(done) => LoopEnd::Answered(finish(done, session, context)),
        TurnEnd::Interrupted(thread) => {
            if let (Some(slot), Some(thread)) = (session.as_deref_mut(), thread) {
                *slot = Some(thread);
            }
            LoopEnd::Interrupted
        }
    }
}

fn forget(session: &mut Option<&mut Option<String>>) {
    if let Some(slot) = session {
        **slot = None;
    }
}

/// 使えなくなった CLI を止め、終わるまで待ちます（同じ会話を 2 つの CLI が書かないように）。
async fn stop_and_wait(process: LiveProcess) {
    let _ = tokio::task::spawn_blocking(move || process.shutdown()).await;
}

/// 依頼を待たずに app-server を起こし、会話を始めて（続いている会話があれば付けて）置き場に置きます（手でオンラインにしたとき）。
pub(super) async fn warm_up(
    connection: &Connection,
    model: &str,
    warm: super::WarmUp<'_>,
) -> Result<()> {
    let super::WarmUp {
        workspace,
        system,
        tools,
        session,
        ticket,
        ..
    } = warm;
    finish_warm(
        connection,
        model,
        (workspace, system, tools),
        session,
        ticket,
    )
    .await
}

async fn finish_warm(
    connection: &Connection,
    model: &str,
    (workspace, system, tools): (&Path, &str, &[Value]),
    session: Option<&str>,
    ticket: WarmTicket,
) -> Result<()> {
    // 前の CLI を止めている途中なら、止め終わるのを待つ。
    ticket.slot().closed().await;
    let cli = resolve(connection).await?;
    // app-server を使えない CLI は立ち上げたままにできない（依頼は exec の道で、そのたびに起こす）。
    if unavailable(&cli) {
        return Err(anyhow!(crate::locale::text("codex_app_server_unavailable")));
    }
    let offer = offer(&cli, tools);
    let builtin = !offer.builtin.is_empty();
    let print = fingerprint(&cli, model, workspace, system, (tools, builtin), connection);
    // ツールの受け口は、依頼のたびに差し替える（それまでの受け口は何も受けない）。
    let (requests, _) = tokio::sync::mpsc::channel(1);
    let server = mcp_server::start(
        &offer.tools,
        requests,
        super::tool_files(crate::ProviderKind::Codex),
    )
    .await?;
    let files = PrivateDir::create()?;
    let settings = ThreadSettings {
        workspace,
        model,
        instructions: instructions(system, builtin),
        builtin,
        config: config_overrides(
            &server,
            builtin,
            connection.builtins.web_search,
            connection.effort.as_deref(),
        ),
        persist: true,
    };
    // 続いている会話があれば付ける。無い・付けられなければ新しい会話を始めて待たせる（最初の依頼に、これまでの記録を
    // 添える）。起こせない・初めの頼みで形が合わないなら、app-server を使えない CLI として覚える（次の依頼は exec の道）。
    let (io, opened, blocked) =
        match start(&cli, workspace, &server.token, &settings, session).await {
            Ok(started) => started,
            Err(StartError::Request(error)) => return Err(error),
            Err(StartError::Server(error)) => {
                mark_unavailable(&cli);
                return Err(anyhow!(
                    "{}: {error:#}",
                    crate::locale::text("codex_app_server_fallback")
                ));
            }
        };
    let (thread, blank) = match opened {
        Opened::Resumed(thread) => (thread, false),
        Opened::Fresh(thread) => (thread, true),
    };
    // 起こしている間に閉じられていたら、置かずに閉じる（札が見分ける）。
    ticket.finish(LiveProcess::Codex(Live {
        io,
        server,
        files,
        fingerprint: print,
        thread_id: Some(thread),
        blank,
        // 起こしたときには会話の行が無いので、最初の依頼で出す。
        note: blocked_aside(&blocked),
        builtin,
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_server_の項目を_exec_の項目の形に直す() {
        let message = exec_item(&json!({"type": "agentMessage", "id": "m1", "text": "はい"}));
        assert_eq!(message["type"], "agent_message");
        assert_eq!(message["text"], "はい");
        let call = exec_item(
            &json!({"type": "mcpToolCall", "id": "c1", "server": "tanacode",
            "tool": "read_workspace_file", "status": "completed", "arguments": {"path": "a"},
            "result": {"content": [{"type": "text", "text": "中身"}]}}),
        );
        assert_eq!(call["type"], "mcp_tool_call");
        assert_eq!(call["result"]["content"][0]["text"], "中身");
        // 考えは要約を、無ければ中身を 1 つの文にする。
        let summary = exec_item(
            &json!({"type": "reasoning", "id": "r1", "summary": ["a", "b"], "content": ["c"]}),
        );
        assert_eq!(summary["text"], "a\nb");
        let content =
            exec_item(&json!({"type": "reasoning", "id": "r2", "summary": [], "content": ["c"]}));
        assert_eq!(content["text"], "c");
        // 自分の発言の写しは使わず、知らない項目は補足の行に出せる形にする。
        assert!(exec_item(&json!({"type": "userMessage", "id": "u1"})).is_null());
        let unknown = exec_item(&json!({"type": "imageGeneration", "id": "g1"}));
        assert_eq!(unknown["type"], "app/imageGeneration");
    }

    #[test]
    fn cli_からの頼みはすべて断る() {
        let approval =
            decline_reply(&json!({"id": 3, "method": "item/commandExecution/requestApproval"}));
        assert_eq!(
            approval,
            json!({"id": 3, "result": {"decision": "decline"}})
        );
        let file = decline_reply(&json!({"id": 4, "method": "item/fileChange/requestApproval"}));
        assert_eq!(file["result"]["decision"], "decline");
        let question = decline_reply(&json!({"id": 5, "method": "item/tool/requestUserInput"}));
        assert_eq!(question["result"], json!({"answers": {}}));
        let elicitation =
            decline_reply(&json!({"id": 6, "method": "mcpServer/elicitation/request"}));
        assert_eq!(elicitation["result"]["action"], "decline");
        let other = decline_reply(&json!({"id": 7, "method": "item/tool/call"}));
        assert_eq!(other["error"]["code"], METHOD_NOT_FOUND);
    }

    #[cfg(unix)]
    #[test]
    fn 専用の_codex_home_はログインと会話の記録だけを利用者の置き場へつなぎ_設定はつながない() {
        let user = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let home = home.path().join(HOME_DIR);
        std::fs::write(user.path().join("auth.json"), "{}").unwrap();
        std::fs::write(user.path().join("config.toml"), "[mcp_servers.x]").unwrap();
        std::fs::create_dir(user.path().join("rules")).unwrap();
        std::fs::create_dir(user.path().join("sessions")).unwrap();
        prepare_home(&home, Some(user.path())).unwrap();
        assert_eq!(
            std::fs::read_link(home.join("auth.json")).unwrap(),
            user.path().join("auth.json")
        );
        assert_eq!(
            std::fs::read_link(home.join("sessions")).unwrap(),
            user.path().join("sessions")
        );
        // 無かった会話の記録のフォルダは、利用者の側に空で作ってからつなぐ。
        assert!(user.path().join("archived_sessions").is_dir());
        assert!(home.join("archived_sessions").is_dir());
        assert!(!home.join("config.toml").exists());
        assert!(!home.join("rules").exists());
        // 利用者の置き場は書き換えない。
        assert_eq!(
            std::fs::read_to_string(user.path().join("auth.json")).unwrap(),
            "{}"
        );
        // 2 回目は何もしない。前の先へのリンクは張り直し、リンクでない物には触らない。
        prepare_home(&home, Some(user.path())).unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join("sessions")).unwrap();
        std::fs::remove_file(home.join("archived_sessions")).unwrap();
        std::fs::create_dir(home.join("archived_sessions")).unwrap();
        // リンクにできなかった物は、名前を返す（補足の行で知らせる）。
        assert_eq!(
            prepare_home(&home, Some(other.path())).unwrap(),
            ["archived_sessions"]
        );
        assert_eq!(
            std::fs::read_link(home.join("sessions")).unwrap(),
            other.path().join("sessions")
        );
        assert!(std::fs::read_link(home.join("archived_sessions")).is_err());
        // 利用者の置き場が分からなければ、フォルダだけ作る。
        let lone = tempfile::tempdir().unwrap();
        prepare_home(&lone.path().join(HOME_DIR), None).unwrap();
        assert_eq!(
            std::fs::read_dir(lone.path().join(HOME_DIR))
                .unwrap()
                .count(),
            0
        );
    }

    #[cfg(unix)]
    #[test]
    fn 専用の_codex_home_を同時に用意しても_どちらも通りリンクが揃う() {
        /// 同時に用意する依頼の数と、それぞれが用意する回数。
        const TASKS: usize = 4;
        const ROUNDS: usize = 50;
        let user = tempfile::tempdir().unwrap();
        std::fs::write(user.path().join("auth.json"), "{}").unwrap();
        for round in 0..ROUNDS {
            let home = tempfile::tempdir().unwrap();
            let home = home.path().join(format!("{HOME_DIR}-{round}"));
            let barrier = std::sync::Barrier::new(TASKS);
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..TASKS)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            prepare_home(&home, Some(user.path()))
                        })
                    })
                    .collect();
                for worker in workers {
                    assert_eq!(worker.join().unwrap().unwrap(), Vec::<&str>::new());
                }
            });
            for name in SHARED_FILES.iter().chain(SHARED_DIRS.iter()) {
                assert_eq!(
                    std::fs::read_link(home.join(name)).unwrap(),
                    user.path().join(name)
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn 前の先へのリンクを同時に張り直しても_どちらも通り新しい先に揃い_仮のリンクを残さない() {
        /// 同時に張り直す依頼の数と、それを繰り返す回数。
        const TASKS: usize = 4;
        const ROUNDS: usize = 50;
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        for round in 0..ROUNDS {
            let home = tempfile::tempdir().unwrap();
            let home = home.path().join(format!("{HOME_DIR}-{round}"));
            prepare_home(&home, Some(old.path())).unwrap();
            let barrier = std::sync::Barrier::new(TASKS);
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..TASKS)
                    .map(|_| {
                        scope.spawn(|| {
                            barrier.wait();
                            prepare_home(&home, Some(new.path()))
                        })
                    })
                    .collect();
                for worker in workers {
                    assert_eq!(worker.join().unwrap().unwrap(), Vec::<&str>::new());
                }
            });
            for name in SHARED_FILES.iter().chain(SHARED_DIRS.iter()) {
                assert_eq!(
                    std::fs::read_link(home.join(name)).unwrap(),
                    new.path().join(name)
                );
            }
            // 置き換えに使った仮のリンクは残っていない。
            let names: Vec<_> = std::fs::read_dir(&home)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                names.len(),
                SHARED_FILES.len() + SHARED_DIRS.len(),
                "{names:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn 利用者の会話の記録が壊れたリンクなら_用意の失敗として返す() {
        let user = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(user.path().join("missing"), user.path().join("sessions"))
            .unwrap();
        let error = prepare_home(&home.path().join(HOME_DIR), Some(user.path())).unwrap_err();
        assert!(format!("{error:#}").contains("sessions"), "{error:#}");
        // 利用者の壊れたリンクには触らない。
        assert!(std::fs::read_link(user.path().join("sessions")).is_ok());
    }

    #[test]
    fn 設定の上書きは内蔵のツールを切り_読み取り専用の説明だけを外す() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (requests, _) = tokio::sync::mpsc::channel(1);
        let server = runtime
            .block_on(mcp_server::start(
                &[],
                requests,
                crate::attachment::Accepts::Images,
            ))
            .unwrap();
        let config = config_overrides(&server, false, false, None);
        assert_eq!(config["include_permissions_instructions"], false);
        assert_eq!(config["features.shell_tool"], false);
        assert_eq!(config["features.multi_agent"], false);
        // 組み込みを使わせるときは、コマンドだけを入れる。確認を通らない物（画像を見る・コマンドへの入力）は切ったまま。
        let config = config_overrides(&server, true, false, None);
        assert_eq!(config["features.shell_tool"], true);
        for feature in ["view_image", "unified_exec_tty", "hooks", "multi_agent"] {
            assert_eq!(config[format!("features.{feature}")], false, "{feature}");
        }
        assert_eq!(config["mcp_servers.tanacode.url"], json!(server.url));
    }

    #[test]
    fn 会話の設定は内蔵のツールを切り_読み取り専用で_確認せず_記録の残し方を選ぶ() {
        let settings = ThreadSettings {
            workspace: Path::new("/tmp/work"),
            model: "gpt-5.5-codex",
            instructions: "指示".to_owned(),
            config: json!({"features.shell_tool": false}),
            persist: false,
            builtin: false,
        };
        let start = settings.params(None);
        assert_eq!(start["sandbox"], "read-only");
        assert_eq!(start["approvalPolicy"], "never");
        assert_eq!(start["model"], "gpt-5.5-codex");
        assert_eq!(start["ephemeral"], true);
        assert!(start.get("threadId").is_none());
        let resume = settings.params(Some("thr-1"));
        assert_eq!(resume["threadId"], "thr-1");
        assert!(resume.get("ephemeral").is_none());
        let default = ThreadSettings {
            model: DEFAULT_MODEL,
            ..settings
        };
        assert!(default.params(None).get("model").is_none());
    }

    #[test]
    fn 組み込みを使わせる会話は_すべて確認を求めさせ_書ける形は依頼ごとにだけ渡す() {
        let settings = ThreadSettings {
            workspace: Path::new("/tmp/work"),
            model: DEFAULT_MODEL,
            instructions: String::new(),
            config: json!({}),
            persist: true,
            builtin: true,
        };
        // 会話を始めるときに書ける形を渡すと、Codex が作業フォルダを信頼したことにしてしまう。
        let start = settings.params(None);
        assert_eq!(start["sandbox"], "read-only");
        assert_eq!(start["approvalPolicy"], "untrusted");
        let turn = turn_params("thr-1", (json!([]), "m-1"), None, true);
        assert_eq!(turn["approvalPolicy"], "untrusted");
        assert_eq!(turn["sandboxPolicy"], json!({"type": "dangerFullAccess"}));
        let plain = turn_params("thr-1", (json!([]), "m-1"), Some("high"), false);
        assert_eq!(
            plain,
            json!({
                "threadId": "thr-1", "input": [], "clientUserMessageId": "m-1", "effort": "high"
            })
        );
    }
}
