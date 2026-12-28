//! MCP クライアント。
//!
//! ワークスペースの `.tanacode/mcp.json` と `.mcp.json`（Claude Code と同じ形）に書いた MCP サーバーにつなぎ、
//! そのツールを、どの Provider のエージェントにも tanacode-ex のツールと並べて渡します。
//! 両方のファイルを読み、同じ名前のサーバーは `.tanacode/mcp.json` を使います。
//!
//! つなぎ方は 3 つです。
//! - 標準入出力（`command`）: サーバーを子プロセスとして起動し、1 行 1 メッセージでやり取りします。
//! - Streamable HTTP（`"type": "http"` と `url`）: メッセージを 1 つずつ POST し、答えは JSON か SSE で受けます。
//!   サーバーが `Mcp-Session-Id` を返したら、以後の POST に付けます。
//! - 旧来の SSE（`"type": "sse"` と `url`）: GET で SSE を開き、`endpoint` の知らせで届いた宛先に POST し、
//!   答えは開いた SSE で受けます。
//!
//! `url`・`headers`・`command`・`args`・`env` の `${名前}` と `${名前:-既定}` は、環境変数に置き換えます
//! （Claude Code と同じ）。ヘッダーの値（トークンなど）は確認の画面には出しません。
//!
//! サーバーはセッション（エージェント個人）ごとに起動し（つなぎ）、セッションが続く間は動かし続けます。
//! 起動もツールの実行も Permission Engine を通します（runtime が確認してから、ここを呼びます）。

use crate::mcp_auth::{self, AuthError, Credentials, Discovery, LogoutOutcome, OAuthConfig};
use crate::tools::{self, ProcessGroupGuard, ToolResult};
use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin},
    sync::oneshot,
    task::JoinHandle,
};

/// 読む設定ファイル。先にあるほうが優先です。
pub(crate) const CONFIG_FILES: [&str; 2] = [".tanacode/mcp.json", ".mcp.json"];

const PROTOCOL_VERSION: &str = "2025-06-18";
/// 起動（つなぐ・initialize）の時間の上限の既定。環境変数 `MCP_TIMEOUT`（ミリ秒。Claude Code と同じ）で変えられます。
const START_TIMEOUT: Duration = Duration::from_secs(120);
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// 一覧（`tools/list`・`resources/list`）で追うページの数の上限（cursor が回り続けるサーバーでも終えるため）。
pub(crate) const MAX_LIST_PAGES: usize = 1000;

/// ページを追って取った一覧。
#[derive(Debug)]
pub(crate) struct Listed {
    pub items: Vec<Value>,
    /// まだ続きがあるのに、`MAX_LIST_PAGES` ページで打ち切った。
    pub truncated: bool,
}

/// ページを追って取る一覧の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Tools,
    Resources,
    Prompts,
}

impl ListKind {
    /// 頼みの名前・答えの中の一覧の欄・1 件の名前の欄（文字列でない物は落とす）。
    fn parts(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Tools => ("tools/list", "tools", "name"),
            Self::Resources => ("resources/list", "resources", "uri"),
            Self::Prompts => ("prompts/list", "prompts", "name"),
        }
    }
}
/// ツールの呼び出しの、全体の時間の上限の既定（Claude Code と同じ 100000000 ミリ秒。約 28 時間）。環境変数
/// `MCP_TOOL_TIMEOUT` と、サーバーごとの `timeout`（どちらもミリ秒）で変えられます。答えの無いサーバーは、
/// 無応答の時計（`IDLE_TIMEOUT_VAR`）で止めます。
const CALL_TIMEOUT: Duration = Duration::from_millis(100_000_000);
/// 起動の時間の上限を変える環境変数（ミリ秒）。
const STARTUP_TIMEOUT_VAR: &str = "MCP_TIMEOUT";
/// ツールの呼び出しの時間の上限を変える環境変数（ミリ秒）。
const TOOL_TIMEOUT_VAR: &str = "MCP_TOOL_TIMEOUT";
/// ツールの呼び出しの無応答の時計を変える環境変数（ミリ秒。Claude Code と同じ。0 で時計を使わない）。
/// 進み具合の知らせ（`notifications/progress`）が届くたびに、時計を戻します。
const IDLE_TIMEOUT_VAR: &str = "CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT";
/// 無応答の時計の既定。手元（stdio）のサーバーは 30 分（Claude Code と同じ）。
const STDIO_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 無応答の時計の既定。リモート（HTTP・SSE）のサーバーは 5 分（Claude Code と同じ）。
const REMOTE_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// サーバーからの、進み具合の知らせ。
const PROGRESS: &str = "notifications/progress";
/// こちらからの、依頼を取り消した知らせ。
const CANCELLED: &str = "notifications/cancelled";
/// こちらからの、触ってよいフォルダが変わった知らせ。
const ROOTS_LIST_CHANGED: &str = "notifications/roots/list_changed";
/// サーバーからの、触ってよいフォルダを聞く依頼。
const ROOTS_LIST: &str = "roots/list";
/// ツールの名前の長さの上限。Claude Code では `mcp__tanacode__` が前に付き、全体で 64 字までなので、それより短くします。
const MAX_NAME_CHARS: usize = 48;
const SESSION_HEADER: &str = "mcp-session-id";
/// サーバーからの、ツールの一覧が変わった知らせ。
const TOOLS_LIST_CHANGED: &str = "notifications/tools/list_changed";
/// サーバーからの、prompts の一覧が変わった知らせ。
const PROMPTS_LIST_CHANGED: &str = "notifications/prompts/list_changed";
/// サーバーからの、resources の一覧が変わった知らせ。
const RESOURCES_LIST_CHANGED: &str = "notifications/resources/list_changed";
/// MCP Apps の画面の resource（Claude Code と同じく、`@` の候補と一覧のツールに出さない。URI で読むのはできる）。
const UI_RESOURCE_SCHEME: &str = "ui://";
const UI_RESOURCE_MIME: &str = "text/html;profile=mcp-app";
/// サーバーからの知らせを受ける GET の流れが、続けて短く閉じてよい数。これだけ続けて閉じたら、開き直すのをやめます。
const MAX_LISTEN_FAILURES: u32 = 3;
/// GET の流れがこの長さ続いたら、続けて閉じた数を 0 に戻します（長くつながっていた流れの閉じは、続けての失敗に数えない）。
const LISTEN_HEALTHY: Duration = Duration::from_secs(60);
/// GET の流れを開き直す前に待つ長さ（サーバーが SSE の `retry:` 欄で決めなかったとき）。
const LISTEN_RETRY_DELAY: Duration = Duration::from_secs(1);
/// サーバーが `retry:` 欄で決めた待ちの下限（`retry: 0` で閉じ続けられても、開き直しを詰めすぎないため）。
const MIN_LISTEN_RETRY_DELAY: Duration = Duration::from_millis(200);
/// サーバーが `retry:` 欄で決めた待ちの上限（大きすぎる値で、ずっと待たないため）。
const MAX_LISTEN_RETRY_DELAY: Duration = Duration::from_secs(60);
/// GET が 401 だったときに、開き直す前に待つ長さ（その間に POST の側でトークンが更新されるのを待つ）。
const LISTEN_UNAUTHORIZED_DELAY: Duration = Duration::from_secs(30);
/// 知らせを受け取れないまま、`retry:` を付けたきれいな閉じが続くとき、倍ずつ空ける待ちの上限。
const MAX_CLEAN_RECONNECT_DELAY: Duration = Duration::from_secs(60);
/// GET の知らせの流れの、SSE の 1 件（読みかけの行と、ためている data）の大きさの上限。超えたら流れを閉じます。
/// POST の答えと旧来の SSE には上限をかけません（大きな答えを受けられるように）。
const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;
/// サーバーからの依頼（ping・elicitation など）への答えを、送る前に並べておける数。ping の答えと知らない依頼への
/// 断りは、並べきれなければ捨てて数えます。人が答えた物（elicitation）は捨てず、空きが出るまで待って送ります。
const MAX_QUEUED_REPLIES: usize = 32;
/// サーバーからの依頼への答えを POST するのを待つ長さ。
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// ツールの一覧の取り直しに、続けて失敗してよい数。これだけ失敗したら諦め、次の知らせを待ちます。
const MAX_TOOL_REFRESH_TRIES: u32 = 3;
const PROTOCOL_HEADER: &str = "mcp-protocol-version";

/// 設定ファイルに書いた MCP サーバー。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerConfig {
    pub name: String,
    pub transport: Transport,
}

/// MCP サーバーへのつなぎ方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    /// 子プロセスとして起動し、標準入出力でやり取りする。
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    /// Streamable HTTP。
    Http {
        url: String,
        headers: Vec<(String, String)>,
        /// サーバーが 401 を返したときの OAuth の設定（`oauth`）。
        oauth: OAuthConfig,
        /// つなぐたびにヘッダーを作るコマンド（`headersHelper`。Claude Code と同じ）。
        headers_helper: Option<HeadersHelper>,
    },
    /// 旧来の HTTP + SSE。
    Sse {
        url: String,
        headers: Vec<(String, String)>,
        oauth: OAuthConfig,
        headers_helper: Option<HeadersHelper>,
    },
}

/// つなぐたびにヘッダーを作るコマンド（`headersHelper`）。Claude Code と同じく、シェルで動かし、標準出力の
/// JSON オブジェクト（名前と文字列の組）をヘッダーにします。同じ名前なら、設定に書いた `headers` より勝ちます。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeadersHelper {
    /// シェルで動かすコマンド（書いてあったまま。環境変数は置き換えない）。
    pub command: String,
    /// 動かすフォルダ（設定を書いた場所。作業フォルダのファイルなら作業フォルダ、全体の設定ならそのフォルダ）。
    pub dir: PathBuf,
    /// 作業フォルダのファイル（`.tanacode/mcp.json`・`.mcp.json`。リポジトリから来うる）に書いてあった。名前にトークン
    /// などを含む環境変数を外して動かします（Claude Code はプロジェクトの `.mcp.json` で外す。tanacode-ex は
    /// `.tanacode/mcp.json` もリポジトリに入りうるので、両方で外す）。
    pub from_work_folder: bool,
}

/// 人が起動の確認に答えた設定と、その答えの効く範囲。アプリを開いている間、これが同じ起動は、いちばん新しい答えに
/// 従います（エージェントが違っても、起動に失敗しても）。許しなら聞き直さず、断りなら、前の許しを使わずに聞きます。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AnsweredLaunch {
    /// チャンネルの ID（チャンネルの外のエージェントなら空）。
    pub channel: String,
    /// 作業フォルダ。worktree ごとにファイルの中身が違うので、同じリポジトリでも別の worktree には効かせない。
    pub folder: PathBuf,
    /// 伏せる前の設定の指紋（[`ServerConfig::fingerprint`]）。
    pub fingerprint: String,
}

/// 起動の確認に、人が最後にどうしたか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchAnswer {
    Allowed,
    /// 断った。判定に回さず、人に聞く。
    Denied,
    /// 許したあとに、設定の画面で止めた。前の許しは使わないが、断ったのではないので、ふだんの確認に戻る。
    Stopped,
}

/// 起動の確認への、いちばん新しい答えと、その時刻。保存しない（アプリを閉じると消える）。
static LAUNCH_ANSWERS: std::sync::LazyLock<
    Mutex<HashMap<AnsweredLaunch, (LaunchAnswer, Instant)>>,
> = std::sync::LazyLock::new(Mutex::default);

impl AnsweredLaunch {
    /// `channel` と `folder` で動くエージェントの、設定の指紋が `fingerprint` の起動。
    pub(crate) fn of(
        channel: Option<&crate::channel_memo::ChannelEnv>,
        folder: &Path,
        fingerprint: &str,
    ) -> Self {
        Self {
            channel: channel
                .map(|channel| channel.channel.clone())
                .unwrap_or_default(),
            folder: folder.to_path_buf(),
            fingerprint: fingerprint.to_owned(),
        }
    }

    /// 人が `at` に答えたことを覚えます。もっと新しい答えがあれば、そちらを残します。
    pub(crate) fn answer(&self, allowed: bool, at: Instant) {
        let mut answers = lock(&LAUNCH_ANSWERS);
        if answers.get(self).is_none_or(|(_, last)| *last <= at) {
            let answer = if allowed {
                LaunchAnswer::Allowed
            } else {
                LaunchAnswer::Denied
            };
            answers.insert(self.clone(), (answer, at));
        }
    }

    fn last(&self) -> Option<(LaunchAnswer, Instant)> {
        lock(&LAUNCH_ANSWERS).get(self).copied()
    }

    /// いちばん新しい答えが許しか。
    pub(crate) fn is_allowed(&self) -> bool {
        matches!(self.last(), Some((LaunchAnswer::Allowed, _)))
    }

    /// いちばん新しい答えが断りか（判定役にもマスターにも回さず、人に聞く）。
    pub(crate) fn is_denied(&self) -> bool {
        matches!(self.last(), Some((LaunchAnswer::Denied, _)))
    }

    /// `at` にもらった許しが、まだ効くか（そのあとに断るか止めるかしていないか）。
    pub(crate) fn keeps(&self, at: Instant) -> bool {
        self.last()
            .is_none_or(|(answer, last)| answer == LaunchAnswer::Allowed || last < at)
    }

    /// `servers` と同じ設定への許しを、どのチャンネルとフォルダの物も忘れます（人が止めた。次の起動でまた聞く）。
    /// 断りは、断りのまま残します。
    fn forget(servers: &[ServerConfig]) {
        let prints: Vec<String> = servers.iter().map(ServerConfig::fingerprint).collect();
        for (launch, (answer, at)) in lock(&LAUNCH_ANSWERS).iter_mut() {
            if prints.contains(&launch.fingerprint) && *answer == LaunchAnswer::Allowed {
                (*answer, *at) = (LaunchAnswer::Stopped, Instant::now());
            }
        }
    }
}

/// 一覧から、設定の指紋が `fingerprint` のサーバーを取り出します。
fn take_launch(servers: &mut Vec<ServerConfig>, fingerprint: &str) -> Vec<ServerConfig> {
    let (taken, left) = std::mem::take(servers)
        .into_iter()
        .partition(|server| server.fingerprint() == fingerprint);
    *servers = left;
    taken
}

/// 見せる URL。字のとおりに読むと、つなぐ先を取り違える形（`\`・`@`・ASCII でない字）は、つなぐときと同じ読み方
/// （`reqwest::Url`）で書き直します。
fn shown_url(url: &str) -> String {
    if !url.contains("${")
        && !crate::masking::hides(url)
        && url.contains(|c: char| matches!(c, '\\' | '@') || !c.is_ascii())
        && let Ok(read) = reqwest::Url::parse(url)
    {
        return read.to_string();
    }
    url.to_owned()
}

/// JSON の値の指紋（SHA-256 の 16 進）。値を保存せずに、許したときと同じ中身かを照らし合わせるために使います。
pub(crate) fn fingerprint(value: &Value) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl ServerConfig {
    /// `${…}` を置き換えたあとの、動かす中身の全部の指紋（起動の許しの照らし合わせに使う）。
    pub(crate) fn fingerprint(&self) -> String {
        let helper = self.headers_helper().map(|helper| {
            json!([
                helper.command,
                helper.dir.to_string_lossy(),
                helper.from_work_folder
            ])
        });
        let transport = match &self.transport {
            Transport::Stdio { command, args, env } => json!([command, args, env]),
            Transport::Http {
                url,
                headers,
                oauth,
                ..
            }
            | Transport::Sse {
                url,
                headers,
                oauth,
                ..
            } => json!([url, headers, helper, format!("{oauth:?}")]),
        };
        fingerprint(&json!([self.name, self.kind_label(), transport]))
    }

    /// URL でつなぐサーバーか（確認の画面の言い方を変えます）。
    pub(crate) fn remote(&self) -> bool {
        !matches!(self.transport, Transport::Stdio { .. })
    }

    /// OAuth を使うときの、サーバーの URL と設定。`headers` に `Authorization` を書いたサーバーと、
    /// https でも手元（localhost・127.0.0.1・::1）でもないサーバーは、OAuth を使いません（Bearer を送らない）。
    /// `headersHelper` が `Authorization` を返したときも OAuth を使いませんが、それはつなぐときに決めます
    /// （`Client::start`）。
    pub(crate) fn oauth(&self) -> Option<(&str, &OAuthConfig)> {
        match &self.transport {
            Transport::Stdio { .. } => None,
            Transport::Http {
                url,
                headers,
                oauth,
                ..
            }
            | Transport::Sse {
                url,
                headers,
                oauth,
                ..
            } => (!headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization")))
            .then_some((url.as_str(), oauth))
            .filter(|(url, _)| mcp_auth::secure_endpoint(url)),
        }
    }

    /// 一覧に出す、実行するコマンドかつなぐ先。環境変数とヘッダーは値を出さず、名前だけにします。
    pub(crate) fn target(&self) -> String {
        match &self.transport {
            Transport::Stdio { command, args, env } => {
                let mut line = vec![shell_quote(command)];
                line.extend(args.iter().map(|arg| shell_quote(arg)));
                let mut line = line.join(" ");
                if !env.is_empty() {
                    let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
                    line.push_str(&format!("\nenv: {}", names.join(", ")));
                }
                line
            }
            Transport::Http { .. } | Transport::Sse { .. } => self.command_line(),
        }
    }

    /// 実行するコマンドの全体か、つなぐ先。ヘッダーは名前だけを出します（確認では [`Config::launch_line`] が値も出す）。
    pub(crate) fn command_line(&self) -> String {
        match &self.transport {
            Transport::Stdio { command, args, env } => {
                let mut line: Vec<String> = env
                    .iter()
                    .map(|(key, value)| format!("{key}={}", shell_quote(value)))
                    .collect();
                line.push(shell_quote(command));
                line.extend(args.iter().map(|arg| shell_quote(arg)));
                line.join(" ")
            }
            Transport::Http { .. } | Transport::Sse { .. } => {
                format!("{} {}", self.kind_label(), self.remote_detail())
            }
        }
    }

    /// つなぎ方の名前（設定の画面と確認に出す。`stdio`・`HTTP`・`SSE`）。
    pub(crate) fn kind_label(&self) -> &'static str {
        match self.transport {
            Transport::Stdio { .. } => "stdio",
            Transport::Http { .. } => "HTTP",
            Transport::Sse { .. } => "SSE",
        }
    }

    /// URL でつなぐサーバーの、つなぎ方の名前を除いたつなぐ先（URL と、ヘッダーの名前と、`headersHelper`）。
    /// 設定の画面は、つなぎ方の名前を別に出すので、これを使う（名前を 2 回出さない）。手元のサーバーは `target`。
    pub(crate) fn remote_detail(&self) -> String {
        let headers = match &self.transport {
            Transport::Http { headers, .. } | Transport::Sse { headers, .. }
                if !headers.is_empty() =>
            {
                let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
                format!("\nheaders: {}", names.join(", "))
            }
            _ => String::new(),
        };
        self.remote_lines(&headers)
    }

    /// [`ServerConfig::remote_detail`] の、ヘッダーの行を `headers` にした物。
    fn remote_lines(&self, headers: &str) -> String {
        match &self.transport {
            Transport::Stdio { .. } => self.target(),
            Transport::Http { url, .. } | Transport::Sse { url, .. } => {
                let mut line = shown_url(url);
                line.push_str(headers);
                line.push_str(&self.oauth_line());
                // つなぐたびに動かすコマンドは、そのまま見せる（中身を見ずに許さないため）。
                if let Some(helper) = self.headers_helper() {
                    line.push_str(&format!("\nheadersHelper: {}", helper.command));
                }
                line
            }
        }
    }

    /// 設定に書いた `oauth` の欄の 1 行（ログインの宛先など。無ければ空。secret は設定に書けない）。
    fn oauth_line(&self) -> String {
        let (Transport::Http { oauth, .. } | Transport::Sse { oauth, .. }) = &self.transport else {
            return String::new();
        };
        let fields = oauth.shown_fields();
        if fields.is_empty() {
            return String::new();
        }
        format!("\noauth: {}", fields.join(", "))
    }

    /// つなぐたびにヘッダーを作るコマンド（`headersHelper`）。
    pub(crate) fn headers_helper(&self) -> Option<&HeadersHelper> {
        match &self.transport {
            Transport::Stdio { .. } => None,
            Transport::Http { headers_helper, .. } | Transport::Sse { headers_helper, .. } => {
                headers_helper.as_ref()
            }
        }
    }
}

/// サーバーの時間の上限（起動と、ツールの呼び出しの全体と、ツールの呼び出しの無応答の時計）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ServerTimeouts {
    pub startup: Duration,
    /// ツールの呼び出しの全体の上限（進み具合の知らせが届いても延びない）。
    pub tool: Duration,
    /// ツールの呼び出しの無応答の時計（この長さ、答えも進み具合の知らせも無ければ止める）。`None` なら使わない。
    pub idle: Option<Duration>,
}

impl Default for ServerTimeouts {
    /// 手元（stdio）のサーバーの既定。
    fn default() -> Self {
        Self::default_for(false)
    }
}

impl ServerTimeouts {
    /// つなぎ方（`remote`）ごとの既定。
    pub(crate) fn default_for(remote: bool) -> Self {
        Self {
            startup: START_TIMEOUT,
            tool: CALL_TIMEOUT,
            idle: Some(default_idle(remote)),
        }
    }
}

/// 無応答の時計の既定（つなぎ方ごと）。
fn default_idle(remote: bool) -> Duration {
    if remote {
        REMOTE_IDLE_TIMEOUT
    } else {
        STDIO_IDLE_TIMEOUT
    }
}

/// 時間の上限の、いちばん短い値（Claude Code と同じく 1 秒。環境変数はこれに引き上げ、サーバーの `timeout` は
/// これより短ければ使わない）。
const MIN_TIMEOUT: Duration = Duration::from_millis(1000);

/// 環境変数から読んだ、全部のサーバーの時間の上限。無応答の時計は、つなぎ方で既定が違うので、サーバーごとに決めます
/// （`for_server`）。
#[derive(Clone, Copy, Debug)]
struct EnvTimeouts {
    startup: Duration,
    tool: Duration,
    idle: IdleVariable,
}

/// 無応答の時計の環境変数（`CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`）の読み。
#[derive(Clone, Copy, Debug)]
enum IdleVariable {
    /// 書いていない（読めない）。つなぎ方ごとの既定を使う。
    Unset,
    /// 0。時計を使わない。
    Off,
    /// その長さ（1 秒より短ければ 1 秒）。
    Window(Duration),
}

impl EnvTimeouts {
    /// 環境変数（`MCP_TIMEOUT`・`MCP_TOOL_TIMEOUT`・`CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`。どれもミリ秒。Claude Code と
    /// 同じ）から、全部のサーバーの既定を作ります。読めない値は既定に戻し、その訳を `warnings` に足します
    /// （全部のサーバーを止めない）。
    fn from_env(vars: &dyn Fn(&str) -> Option<String>, warnings: &mut Vec<ConfigWarning>) -> Self {
        let mut millis = |var: &'static str| -> Option<u64> {
            let text = vars(var)?;
            let parsed = text.trim().parse::<u64>().ok();
            if parsed.is_none() {
                warnings.push(ConfigWarning::BadTimeoutVariable(var));
            }
            parsed
        };
        let at_least_min = |millis: u64| Duration::from_millis(millis).max(MIN_TIMEOUT);
        let startup = millis(STARTUP_TIMEOUT_VAR).map_or(START_TIMEOUT, at_least_min);
        let tool = millis(TOOL_TIMEOUT_VAR).map_or(CALL_TIMEOUT, at_least_min);
        let idle = match millis(IDLE_TIMEOUT_VAR) {
            None => IdleVariable::Unset,
            Some(0) => IdleVariable::Off,
            Some(window) => IdleVariable::Window(at_least_min(window)),
        };
        Self {
            startup,
            tool,
            idle,
        }
    }

    /// サーバー（つなぎ方 `remote`）の時間の上限を決めます。サーバーの `timeout`（ミリ秒。ツールの呼び出しの全体の
    /// 上限。Claude Code と同じく環境変数より優先し、1000 未満は使わない）を重ねます。数でなければ、使えない設定に
    /// します。小数・負の数・1000 未満は使わず、その訳を `warnings` に足します（サーバーは使える）。
    ///
    /// 無応答の時計は、Claude Code と同じく、全体の上限より長くせず、サーバーの `timeout` があれば少なくともその長さに
    /// します（長く黙るツールに `timeout` を書いたサーバーを、無応答の時計で先に止めない）。
    fn for_server(
        self,
        name: &str,
        server: &Value,
        remote: bool,
        warnings: &mut Vec<ConfigWarning>,
    ) -> Result<ServerTimeouts, ConfigProblem> {
        let server_timeout = match &server["timeout"] {
            Value::Null => None,
            Value::Number(number) => match number.as_u64().map(Duration::from_millis) {
                Some(tool) if tool >= MIN_TIMEOUT => Some(tool),
                _ => {
                    warnings.push(ConfigWarning::IgnoredServerTimeout(name.to_owned()));
                    None
                }
            },
            _ => return Err(ConfigProblem::Timeout(TimeoutProblem::NotMilliseconds)),
        };
        let tool = server_timeout.unwrap_or(self.tool);
        let idle = match self.idle {
            IdleVariable::Unset => Some(default_idle(remote)),
            IdleVariable::Off => None,
            IdleVariable::Window(window) => Some(window),
        }
        .map(|idle| {
            server_timeout
                .map_or(idle, |timeout| idle.max(timeout))
                .min(tool)
        });
        Ok(ServerTimeouts {
            startup: self.startup,
            tool,
            idle,
        })
    }
}

/// サーバーの `timeout` が使えない訳。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TimeoutProblem {
    /// ミリ秒の数でない。
    NotMilliseconds,
}

impl mcp_auth::Localized for TimeoutProblem {
    fn locale_key(&self) -> &'static str {
        match self {
            Self::NotMilliseconds => "mcp_timeout_not_milliseconds",
        }
    }

    fn locale_params(&self) -> Vec<(&'static str, String)> {
        Vec::new()
    }
}

impl std::fmt::Display for TimeoutProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotMilliseconds => f.write_str("timeout must be a number of milliseconds"),
        }
    }
}

/// 設定を読んで、既定に戻した物の知らせ（サーバーは使える）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConfigWarning {
    /// 時間の上限の環境変数（名前）が、ミリ秒の数でなかった。既定を使った。
    BadTimeoutVariable(&'static str),
    /// `MAX_MCP_OUTPUT_TOKENS` が正の整数でなかった。既定を使った。
    BadOutputTokens,
    /// サーバー（名前）の `timeout` が、小数・負の数・1000 未満だった。使わなかった。
    IgnoredServerTimeout(String),
}

impl mcp_auth::Localized for ConfigWarning {
    fn locale_key(&self) -> &'static str {
        match self {
            Self::BadTimeoutVariable(_) => "mcp_timeout_bad_variable",
            Self::BadOutputTokens => "mcp_output_tokens_bad_variable",
            Self::IgnoredServerTimeout(_) => "mcp_timeout_ignored",
        }
    }

    fn locale_params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::BadTimeoutVariable(name) => vec![("name", (*name).to_owned())],
            Self::BadOutputTokens => vec![("name", OUTPUT_TOKENS_VAR.to_owned())],
            Self::IgnoredServerTimeout(server) => vec![("server", server.clone())],
        }
    }
}

impl std::fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadTimeoutVariable(name) => write!(
                f,
                "the environment variable {name} is not a number of milliseconds; the default is used"
            ),
            Self::BadOutputTokens => write!(
                f,
                "the environment variable {OUTPUT_TOKENS_VAR} is not a positive number; the default is used"
            ),
            Self::IgnoredServerTimeout(server) => write!(
                f,
                "{server}: timeout must be a whole number of milliseconds of at least 1000; it is ignored"
            ),
        }
    }
}

/// サーバーを起動するときの決め（`Client::start` に渡す）。
#[derive(Clone, Debug, Default)]
pub(crate) struct StartOptions {
    /// GET の知らせの流れの待ちの長さ。
    pub limits: ListenLimits,
    pub timeouts: ServerTimeouts,
    /// `roots/list` に答えるフォルダ（無ければ作業フォルダだけ）。
    pub roots: Vec<PathBuf>,
    /// 長い結果を置いたファイルを覚える持ち主（hub）。
    pub outputs: Option<OutputOwner>,
}

/// ワークスペースの MCP の設定。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Config {
    pub servers: Vec<ServerConfig>,
    /// 書いてあるが使えないサーバー（名前と理由）。
    pub skipped: Vec<(String, ConfigProblem)>,
    /// サーバー（使える物も使えない物も）の名前と、書いてあった置き場。
    pub sources: Vec<(String, ConfigSource)>,
    /// 使えるサーバーの、設定に書いてあったままの値（確認のカードに、置き換えたあとの値を出さないため）。
    pub written: Vec<(String, WrittenValues)>,
    /// 使えるサーバーの、時間の上限。
    pub timeouts: Vec<(String, ServerTimeouts)>,
    /// 使えるサーバーの、ツールを前もって渡すかの決め（`alwaysLoad`。書いたサーバーだけ）。
    pub always_load: Vec<(String, bool)>,
    /// 既定に戻して読んだ物の知らせ（サーバーは使える）。
    pub warnings: Vec<ConfigWarning>,
    /// サーバー（使える物も使えない物も）の、設定に書いてあったままの 1 件（`mcpServers` の値）。AI が直すときに、
    /// AI が書けない欄（`headersHelper`・`timeout` など）を残すために使います。
    /// 置き場ごとに持つ（同じ名前が先の置き場にあって使わない物も）。
    pub entries: Vec<(String, ConfigSource, Value)>,
}

/// 設定に書いてあったままの値のうち、確認に出す物。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WrittenValues {
    /// `${…}` を含む `env` の値（名前と、書いてあったままの値）。確認には、置き換えたあとの値の代わりにこれを出す。
    pub env: Vec<(String, String)>,
    /// 使うキーチェーンのキーの名前（`${secret:…}`。`env` と `headers` から）。
    pub secrets: Vec<String>,
    /// ヘッダーで送る環境変数の名前（`${名前}`）。アプリの環境変数のトークンを外へ送るので、起動の確認に出す。
    pub header_variables: Vec<String>,
    /// 参照を使わず、値をそのまま書いたヘッダー（名前と値。`Authorization: Bearer abc` など）。判定は
    /// `mcp_tools::plain_values`（1 か所）。AI が直したあとの起動の確認に、名前と値を出して人に回す。
    pub plain_headers: Vec<(String, String)>,
    /// `command`・`args`・`url` の、`${…}` を置き換える前の字。
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    /// ヘッダーの、`${…}` を置き換える前の字（名前順）。
    pub headers: Vec<(String, String)>,
    /// `${…}` を置き換えた値（名前と値）。サーバーのエラーの文に出てきた値を伏せるために持つ（[`Config::hide_values`]）。
    pub expanded: Vec<(String, String)>,
}

impl WrittenValues {
    fn of(server: &Value) -> Self {
        let text = |field: &str| server[field].as_str().map(|text| text.trim().to_owned());
        let mut written = Self {
            command: text("command"),
            url: text("url"),
            args: server["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect(),
            // 形の誤りは、設定を読むとき（`parse_server`）に断る。
            headers: pairs(&server["headers"], "headers", &|text| Ok(text.to_owned()))
                .unwrap_or_default(),
            ..Self::default()
        };
        if let Some(env) = server["env"].as_object() {
            for (name, value) in env {
                if let Some(value) = value.as_str()
                    && value.contains("${")
                {
                    written.env.push((name.clone(), value.to_owned()));
                }
            }
        }
        for field in ["env", "headers"] {
            if let Some(values) = server[field].as_object() {
                for value in values.values().filter_map(Value::as_str) {
                    for name in secret_names(value) {
                        if !written.secrets.contains(&name) {
                            written.secrets.push(name);
                        }
                    }
                }
            }
        }
        written.plain_headers = crate::mcp_tools::plain_values(server)
            .into_iter()
            .filter(|(field, _, _)| *field == "headers")
            .map(|(_, name, value)| (name, value))
            .collect();
        if let Some(headers) = server["headers"].as_object() {
            for value in headers.values() {
                let Some(value) = value.as_str() else {
                    continue;
                };
                for name in variable_names(value) {
                    if !written.header_variables.contains(&name) {
                        written.header_variables.push(name);
                    }
                }
            }
        }
        written
    }
}

/// 文字列の中の `${名前}`・`${名前:-既定}` の環境変数の名前（`${secret:…}` は除く）を、出てきた順に集めます。
pub(crate) fn variable_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        let inner = &after[..end];
        if !inner.starts_with(SECRET_PREFIX) {
            let name = inner.split(":-").next().unwrap_or_default();
            if !name.is_empty() {
                names.push(name.to_owned());
            }
        }
        rest = &after[end + 1..];
    }
    names
}

/// サーバーに渡した値。サーバーがエラーの文に書き返したとき、モデルに渡す前に伏せるために持ちます。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct KnownValues {
    /// 値と、代わりに出す字（`${…}` から置き換えた値は `${名前}`、直に書いた秘密らしい値は隠した印）。
    values: Vec<(String, String)>,
    /// OAuth で送るトークンを引く、サーバーの URL（トークンは更新されるので、伏せるときに引く）。
    oauth_url: Option<String>,
}

impl KnownValues {
    /// これより短い値は、ほかの字まで崩すので見ません。
    const MIN_CHARS: usize = 4;

    /// 秘密の値を足します。`Bearer 値` は、後ろの値だけが書き返されることもあるので、それも足します。
    fn add(&mut self, secrets: &[String]) {
        for value in secrets {
            let tail = value.rsplit_once([' ', ':']).map(|(_, tail)| tail);
            for value in std::iter::once(value.as_str()).chain(tail) {
                self.values
                    .push((value.to_owned(), crate::masking::HIDDEN.to_owned()));
            }
        }
    }

    /// 文に出てきた値を、代わりの字に替えます。
    fn hide(&self, text: &str) -> String {
        let token = self
            .oauth_url
            .as_deref()
            .and_then(mcp_auth::current_access_token)
            .map(|token| (token, crate::masking::HIDDEN.to_owned()));
        let mut known: Vec<(String, String)> = self
            .values
            .iter()
            .cloned()
            .chain(token)
            .filter(|(value, _)| value.chars().count() >= Self::MIN_CHARS)
            .collect();
        // 長い値から見る（短い値が長い値の一部でも、残りを出さない）。
        known.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        let text = known.iter().fold(text.to_owned(), |text, (value, shown)| {
            text.replace(value.as_str(), shown)
        });
        // 長い本文は途中で切ってある（`check_status`）ので、値の途中で切れた終わりも伏せる。
        let kept = text.trim_end_matches('…');
        for (value, shown) in &known {
            let cut = value
                .char_indices()
                .skip(Self::MIN_CHARS)
                .map(|(end, _)| &value[..end])
                .filter(|head| kept.ends_with(head))
                .last();
            if let Some(head) = cut {
                return format!("{}{shown}…", &kept[..kept.len() - head.len()]);
            }
        }
        text
    }
}

impl Config {
    fn written_of(&self, name: &str) -> Option<&WrittenValues> {
        self.written
            .iter()
            .find(|(server, _)| server == name)
            .map(|(_, written)| written)
    }

    /// 起動の確認で人のカードに出す、コマンドの全体かつなぐ先。`env` の `${…}` から置き換えた値（キーチェーンのキー・
    /// 環境変数）は出さず、書いてあったままの `${…}` を出します。コマンド・引数・URL は、何が動きどこへつなぐかを人が
    /// 見られるよう、置き換えたあとの字です。ヘッダーの値は、書いてあったままの字です（`${…}` は置き換えない）。判定に
    /// 見える物は、ここにも必ず出します。AI へ渡す文と保存には [`Config::written_line`]。
    pub(crate) fn approval_line(&self, server: &ServerConfig) -> String {
        let mut shown = server.clone();
        self.restore_env(&mut shown);
        self.launch_line(&shown, str::to_owned)
    }

    /// [`Config::approval_line`] の、コマンド・引数・URL も `${…}` を置き換えずに書いてあったままの字にした物。ヘッダーの
    /// 値は、参照だけの物を除いて、秘密らしいかによらず伏せます（名前から秘密と分からない値も、保存に残さない）。
    pub(crate) fn written_line(&self, server: &ServerConfig) -> String {
        self.launch_line(&self.as_written(server), |value| {
            if crate::mcp_tools::reference_value(value) {
                value.to_owned()
            } else {
                crate::masking::HIDDEN.to_owned()
            }
        })
    }

    /// `shown` の起動の行。ヘッダーは、書いてあったままの値を `value` で直して 1 行ずつ出します。
    fn launch_line(&self, shown: &ServerConfig, value: impl Fn(&str) -> String) -> String {
        if !shown.remote() {
            return shown.command_line();
        }
        let mut headers = String::new();
        for (name, raw) in self
            .written_of(&shown.name)
            .into_iter()
            .flat_map(|written| &written.headers)
        {
            // 使われなかった既定の値（`${名前:-既定}`）に改行があっても、別の行に見せない。
            let raw = value(raw).replace(char::is_control, " ");
            headers.push_str(&format!("\nheader {name}: {raw}"));
        }
        format!("{} {}", shown.kind_label(), shown.remote_lines(&headers))
    }

    /// 判定に出す、書いてあったままの起動の行と、伏せた値の数（`masking::judged_launch`・`judged_url`）。判定に見せられない
    /// 物があり、人に聞くなら `None`。
    pub(crate) fn judged_line(
        &self,
        server: &ServerConfig,
    ) -> Option<(String, crate::permission::HiddenCounts)> {
        use crate::masking::{judged_launch, judged_pairs, judged_url};
        let mut shown = self.as_written(server);
        match &mut shown.transport {
            Transport::Stdio { command, args, env } => {
                let (judged, hidden) = judged_launch(command, args, env, &[])?;
                *env = judged;
                Some((shown.command_line(), vec![("env", hidden)]))
            }
            Transport::Http { url, headers, .. } | Transport::Sse { url, headers, .. } => {
                let (judged, in_url) = judged_url(url)?;
                let (headers, in_headers) = judged_pairs(headers)?;
                let mut line = format!("{} {judged}", server.kind_label());
                for (name, value) in &headers {
                    line.push_str(&format!("\nheader {name}: {value}"));
                }
                let counts = vec![("url", in_url), ("headers", in_headers.len())];
                let oauth = shown.oauth_line();
                // `oauth` の欄は伏せない。秘密らしい物（宛先の URL のパスワードなど）があれば人に聞く。
                judged_launch(&oauth, &[], &[], &[])?;
                line.push_str(&oauth);
                if let Some(helper) = shown.headers_helper() {
                    line.push_str(&format!("\nheadersHelper: {}", helper.command));
                }
                Some((line, counts))
            }
        }
    }

    /// `env` の値のうち、`${…}` を含む物を、書いてあったままの字に戻します。
    fn restore_env(&self, server: &mut ServerConfig) {
        let Some(written) = self.written_of(&server.name) else {
            return;
        };
        if let Transport::Stdio { env, .. } = &mut server.transport {
            for (key, value) in env {
                if let Some((_, raw)) = written.env.iter().find(|(name, _)| name == key) {
                    value.clone_from(raw);
                }
            }
        }
    }

    /// `server` の、`${…}` を置き換える前の字にした写し（見せるためだけの物。起動には使わない）。
    pub(crate) fn as_written(&self, server: &ServerConfig) -> ServerConfig {
        let mut shown = server.clone();
        self.restore_env(&mut shown);
        let Some(written) = self.written_of(&server.name) else {
            return shown;
        };
        match &mut shown.transport {
            Transport::Stdio { command, args, .. } => {
                if let Some(raw) = &written.command {
                    command.clone_from(raw);
                }
                args.clone_from(&written.args);
            }
            Transport::Http { url, headers, .. } | Transport::Sse { url, headers, .. } => {
                if let Some(raw) = &written.url {
                    url.clone_from(raw);
                }
                headers.clone_from(&written.headers);
            }
        }
        shown
    }

    /// サーバー `name` のエラーの文 `text`（サーバーが返した本文を含むことがある）に出てきた、設定の値を伏せます
    /// （[`KnownValues::hide`]）。
    pub(crate) fn hide_values(&self, name: &str, text: &str) -> String {
        self.known_values(name).hide(text)
    }

    /// サーバー `name` に渡す、設定で分かっている値。
    fn known_values(&self, name: &str) -> KnownValues {
        let mut known = KnownValues::default();
        let (Some(written), Some(server)) = (
            self.written_of(name),
            self.servers.iter().find(|server| server.name == name),
        ) else {
            return known;
        };
        let mut masker = crate::masking::Masker::default();
        masker.env(&written.plain_headers);
        match self.as_written(server).transport {
            Transport::Stdio { command, args, env } => {
                masker.text(&command);
                masker.args(&args);
                masker.env(&env);
            }
            Transport::Http {
                url,
                headers_helper,
                ..
            }
            | Transport::Sse {
                url,
                headers_helper,
                ..
            } => {
                masker.text(&url);
                if let Some(helper) = headers_helper {
                    masker.line(&helper.command);
                }
            }
        }
        known.add(masker.hidden());
        known.values.extend(
            written
                .expanded
                .iter()
                .map(|(name, value)| (value.clone(), format!("${{{name}}}"))),
        );
        known.oauth_url = server.oauth().map(|(url, _)| url.to_owned());
        known
    }

    /// このサーバーがつなぐときに送る、キーチェーンのキーの名前。
    pub(crate) fn secrets_of(&self, name: &str) -> Vec<String> {
        self.written_of(name)
            .map(|written| written.secrets.clone())
            .unwrap_or_default()
    }

    /// このサーバーがつなぐときにヘッダーで送る、環境変数の名前。
    pub(crate) fn header_variables_of(&self, name: &str) -> Vec<String> {
        self.written_of(name)
            .map(|written| written.header_variables.clone())
            .unwrap_or_default()
    }

    /// このサーバーがつなぐときに送る、値をそのまま書いたヘッダー（名前と値）。
    pub(crate) fn plain_headers_of(&self, name: &str) -> Vec<(String, String)> {
        self.written_of(name)
            .map(|written| written.plain_headers.clone())
            .unwrap_or_default()
    }

    /// このサーバーの、置き場 `source` に書いてあったままの 1 件（ほかの置き場の物は返さない）。
    pub(crate) fn entry_in(&self, name: &str, source: ConfigSource) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(server, place, _)| server == name && *place == source)
            .map(|(_, _, entry)| entry)
    }

    /// このサーバーが書いてあった置き場。
    pub(crate) fn source_of(&self, name: &str) -> Option<ConfigSource> {
        self.sources
            .iter()
            .find(|(server, _)| server == name)
            .map(|(_, source)| *source)
    }
}

/// MCP の設定の置き場。読む順で、先の物が勝ちます（同じ名前は先の置き場の物を使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConfigSource {
    /// 作業フォルダの `.tanacode/mcp.json`（tanacode-ex だけの物）。
    Workspace,
    /// 作業フォルダの `.mcp.json`（Claude Code と同じ形。リポジトリに入れて分け持つことが多い）。
    Project,
    /// どの作業フォルダでも使う設定（アプリのデータ領域の `mcp.json`）。
    Global,
}

impl ConfigSource {
    pub(crate) const ALL: [Self; 3] = [Self::Workspace, Self::Project, Self::Global];

    /// 保存とツールの引数に使う名前。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Project => "project",
            Self::Global => "global",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.id() == id)
    }

    /// AI（と tanacode-ex）が書いてよい置き場か。`.mcp.json` は Claude Code と分け持つので書きません。
    pub(crate) fn writable(self) -> bool {
        !matches!(self, Self::Project)
    }

    /// 画面の文のロケールのキー（置き場の名前）。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Workspace => "mcp_source_workspace",
            Self::Project => "mcp_source_project",
            Self::Global => "mcp_source_global",
        }
    }

    /// `${secret:…}` を読んでよい置き場か。どの作業フォルダでも使う設定（利用者が tanacode-ex で書いた物）だけ。
    /// 作業フォルダのファイル（`.tanacode/mcp.json`・`.mcp.json`）は、リポジトリから来て、だれでも書けるので、
    /// そこに書いた URL やヘッダーで、キーチェーンのキーを外へ送れてしまう。そのため読まない。
    fn allows_secrets(self) -> bool {
        matches!(self, Self::Global)
    }
}

/// 設定が使えない訳。`oauth` とキーの訳は enum で持ち、画面がロケールで文にします。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConfigProblem {
    /// 前からの訳（日本語の文）。
    Text(String),
    OAuth(mcp_auth::ConfigError),
    Secret(SecretProblem),
    Timeout(TimeoutProblem),
}

impl std::fmt::Display for ConfigProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => f.write_str(text),
            Self::OAuth(error) => write!(f, "{error}"),
            Self::Secret(problem) => write!(f, "{problem}"),
            Self::Timeout(problem) => write!(f, "{problem}"),
        }
    }
}

/// `${secret:名前}`（キーチェーンに置いたキー）の訳。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SecretProblem {
    /// キーチェーンに無いキー（名前の並び）。人に入力のカードで入れてもらう。
    Missing(Vec<String>),
    /// 作業フォルダのファイル（`.tanacode/mcp.json`・`.mcp.json`）に書いてある。キーを外へ送れないよう、
    /// どの作業フォルダでも使う設定でだけ読む。
    OutsideGlobal,
    /// `env` と `headers` の値の外（コマンド・引数・URL）に書いてある。確認のカードに値が出てしまうので書かせない。
    OutsideValues,
    /// 使えない字の名前。
    BadName(String),
    /// キーチェーンに置けなかった。
    Keychain,
}

impl mcp_auth::Localized for SecretProblem {
    fn locale_key(&self) -> &'static str {
        match self {
            Self::Missing(_) => "mcp_secret_missing",
            Self::OutsideGlobal => "mcp_secret_outside_global",
            Self::OutsideValues => "mcp_secret_outside_values",
            Self::BadName(_) => "mcp_secret_bad_name",
            Self::Keychain => "mcp_auth_keychain",
        }
    }

    fn locale_params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::Missing(names) => vec![("names", names.join(", "))],
            Self::BadName(name) => vec![("name", name.clone())],
            _ => Vec::new(),
        }
    }
}

impl std::fmt::Display for SecretProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(names) => write!(
                f,
                "needs keys the user must enter ({}); a key input card was shown to the user",
                names.join(", ")
            ),
            Self::OutsideGlobal => write!(
                f,
                "${{secret:…}} is read only from tanacode-ex's app-wide MCP settings, not from a work folder's .tanacode/mcp.json or .mcp.json (so a repository cannot send keychain keys anywhere); add the server with mcp_add_server (place global)"
            ),
            Self::OutsideValues => {
                write!(
                    f,
                    "${{secret:…}} can be used only in env and headers values"
                )
            }
            Self::BadName(name) => write!(f, "the key name {name} is not allowed"),
            Self::Keychain => write!(f, "cannot use the keychain"),
        }
    }
}

/// `${secret:名前}` の頭。
pub(crate) const SECRET_PREFIX: &str = "secret:";
/// キーチェーンの account の頭（MCP の設定のキー）。後ろにキーの名前を付けます。
const SECRET_ACCOUNT: &str = "mcp-secret:";
/// どの作業フォルダでも使う設定のファイルの名前（アプリのデータ領域の中）。
const GLOBAL_CONFIG_FILE: &str = "mcp.json";

/// どの作業フォルダでも使う設定のファイル。テストでは、利用者の本物の設定を読まないよう、無いことにします。
pub(crate) fn global_config_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    crate::settings::data_dir().map(|dir| dir.join(GLOBAL_CONFIG_FILE))
}

/// キーの名前に使える字（英数字と `_` `-` `.`）か。
pub(crate) fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn secret_account(name: &str) -> String {
    format!("{SECRET_ACCOUNT}{name}")
}

/// キーチェーンに置いた、MCP の設定のキー。
fn saved_secret(name: &str) -> Option<String> {
    crate::provider::saved_key(&secret_account(name)).filter(|value| !value.is_empty())
}

/// MCP の設定のキーを、キーチェーンに置きます（空なら消します）。値は会話にも設定ファイルにも書きません。
pub(crate) fn save_secret(name: &str, value: &str) -> Result<(), SecretProblem> {
    if !valid_secret_name(name) {
        return Err(SecretProblem::BadName(name.to_owned()));
    }
    if value.is_empty() {
        let _ = crate::provider::remove_key(&secret_account(name));
        return Ok(());
    }
    crate::provider::save_key(&secret_account(name), value).map_err(|_| SecretProblem::Keychain)
}

/// 文字列の中の `${secret:名前}` の名前を、出てきた順に集めます。
pub(crate) fn secret_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        if let Some(name) = after[..end].strip_prefix(SECRET_PREFIX) {
            names.push(name.to_owned());
        }
        rest = &after[end + 1..];
    }
    names
}

/// サーバーの設定の中の `${secret:…}` を確かめます。書いてよい所（`env` と `headers` の値）だけにあり、
/// 書いてよい置き場で、名前が正しく、キーがすべてキーチェーンにあれば `Ok`。無いキーは名前を並べて返します。
fn check_secrets(server: &Value, source: ConfigSource) -> Result<(), SecretProblem> {
    // `env` と `headers` の値の中の名前。
    let mut names = Vec::new();
    for field in ["env", "headers"] {
        if let Some(values) = server[field].as_object() {
            for value in values.values().filter_map(Value::as_str) {
                names.extend(secret_names(value));
            }
        }
    }
    // それ以外（コマンド・引数・URL など）に書いてあれば断る。
    let mut outside = server.clone();
    if let Some(object) = outside.as_object_mut() {
        object.remove("env");
        object.remove("headers");
    }
    if !secret_names(&outside.to_string()).is_empty() {
        return Err(SecretProblem::OutsideValues);
    }
    if names.is_empty() {
        return Ok(());
    }
    if !source.allows_secrets() {
        return Err(SecretProblem::OutsideGlobal);
    }
    if let Some(bad) = names.iter().find(|name| !valid_secret_name(name)) {
        return Err(SecretProblem::BadName(bad.clone()));
    }
    let mut missing: Vec<String> = Vec::new();
    for name in names {
        if saved_secret(&name).is_none() && !missing.contains(&name) {
            missing.push(name);
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(SecretProblem::Missing(missing))
    }
}

/// `.tanacode/mcp.json`・`.mcp.json`・どの作業フォルダでも使う設定を、この順に読みます。同じ名前は先の物を使い、
/// 名前順に並べます。
pub(crate) fn load(workspace: &Path) -> Config {
    load_with(workspace, global_config_path().as_deref(), &|name| {
        std::env::var(name).ok()
    })
}

pub(crate) fn load_with(
    workspace: &Path,
    global: Option<&Path>,
    vars: &dyn Fn(&str) -> Option<String>,
) -> Config {
    let mut config = Config::default();
    // 時間の上限の環境変数は、読むたびに今の値を引く（読めなければ既定に戻して知らせる）。
    let env_timeouts = EnvTimeouts::from_env(vars, &mut config.warnings);
    // 結果のトークンの上限は呼ぶたびに読むが、読めない値は、ここで知らせる。
    if parse_output_tokens(vars(OUTPUT_TOKENS_VAR).as_deref()).is_err() {
        config.warnings.push(ConfigWarning::BadOutputTokens);
    }
    let mut seen = HashSet::new();
    let mut files: Vec<(String, PathBuf, ConfigSource)> = CONFIG_FILES
        .iter()
        .zip([ConfigSource::Workspace, ConfigSource::Project])
        .map(|(file, source)| ((*file).to_owned(), workspace.join(file), source))
        .collect();
    if let Some(global) = global {
        files.push((
            global.display().to_string(),
            global.to_path_buf(),
            ConfigSource::Global,
        ));
    }
    for (label, path, source) in files {
        // `${secret:名前}` はキーチェーンから（読んでよい置き場だけ。`check_secrets` でも断る）、ほかは環境変数から置き換える。
        let lookup = |name: &str| match name.strip_prefix(SECRET_PREFIX) {
            Some(secret) if source.allows_secrets() => saved_secret(secret),
            Some(_) => None,
            None => vars(name),
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        // `headersHelper` を動かすフォルダ（設定を書いた場所）。
        let place = ConfigPlace {
            dir: match source {
                ConfigSource::Global => path.parent().unwrap_or(workspace).to_path_buf(),
                ConfigSource::Workspace | ConfigSource::Project => workspace.to_path_buf(),
            },
            from_work_folder: source != ConfigSource::Global,
        };
        let parsed = match serde_json::from_str::<Value>(&text) {
            Ok(parsed) => parsed,
            Err(error) => {
                config.skipped.push((
                    label,
                    ConfigProblem::Text(format!("JSON を読み込めません: {error}")),
                ));
                continue;
            }
        };
        let Some(servers) = parsed["mcpServers"].as_object() else {
            continue;
        };
        for (name, server) in servers {
            // 先の置き場に同じ名前があって使わない物も、置き場ごとに覚える（直すときは、直す置き場の 1 件を使う）。
            config.entries.push((name.clone(), source, server.clone()));
            if !seen.insert(name.clone()) {
                continue;
            }
            config.sources.push((name.clone(), source));
            let expanded = std::cell::RefCell::new(Vec::new());
            let recorded = |name: &str| {
                let value = lookup(name)?;
                expanded.borrow_mut().push((name.to_owned(), value.clone()));
                Some(value)
            };
            let parsed = check_secrets(server, source)
                .map_err(ConfigProblem::Secret)
                .and_then(|()| parse_server(name, server, &recorded, &place))
                .and_then(|parsed| {
                    let timeouts = env_timeouts.for_server(
                        name,
                        server,
                        parsed.remote(),
                        &mut config.warnings,
                    )?;
                    let always_load = match &server["alwaysLoad"] {
                        Value::Null => None,
                        Value::Bool(always) => Some(*always),
                        _ => {
                            return Err(ConfigProblem::Text(
                                "alwaysLoad は true か false にしてください".to_owned(),
                            ));
                        }
                    };
                    Ok((parsed, timeouts, always_load))
                });
            match parsed {
                Ok((parsed, timeouts, always_load)) => {
                    let written = WrittenValues {
                        expanded: expanded.take(),
                        ..WrittenValues::of(server)
                    };
                    config.written.push((name.clone(), written));
                    config.timeouts.push((name.clone(), timeouts));
                    if let Some(always_load) = always_load {
                        config.always_load.push((name.clone(), always_load));
                    }
                    config.servers.push(parsed);
                }
                Err(reason) => config.skipped.push((name.clone(), reason)),
            }
        }
    }
    config.servers.sort_by(|a, b| a.name.cmp(&b.name));
    config.skipped.sort();
    config
}

/// どの作業フォルダでも使う設定（`global`）で、`${secret:…}` を使い、そのキーがすべてキーチェーンにあるサーバーの名前。
/// `${secret:…}` を読むのは全体の設定だけなので、キーを保存したあと、これでキーの揃ったサーバーを見分けます。
/// 設定が読めなければ `None`（揃ったと言い切れないので、「済んだ」にしない側に倒す）。
pub(crate) fn servers_with_secrets_ready(global: &Path) -> Option<Vec<String>> {
    let parsed = std::fs::read_to_string(global)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())?;
    let servers = parsed["mcpServers"].as_object()?;
    Some(
        servers
            .iter()
            .filter(|(_, server)| {
                !WrittenValues::of(server).secrets.is_empty()
                    && check_secrets(server, ConfigSource::Global).is_ok()
            })
            .map(|(name, _)| name.clone())
            .collect(),
    )
}

/// `check_entry` で、変数とキーの代わりに入れる値（URL の中にあっても読める字）。
const CHECK_PLACEHOLDER: &str = "x";

/// 設定の 1 件（`mcpServers` の値）が、その置き場で読める形かを確かめます（変数とキーは、あるものとして見る）。
/// 書く前に確かめ、読めない設定を書かないために使います。
pub(crate) fn check_entry(
    name: &str,
    server: &Value,
    source: ConfigSource,
) -> Result<ServerConfig, ConfigProblem> {
    match check_secrets(server, source) {
        Ok(()) | Err(SecretProblem::Missing(_)) => {}
        Err(problem) => return Err(ConfigProblem::Secret(problem)),
    }
    // 動かすフォルダは確かめに使わない（読める形かだけを見る）。
    let place = ConfigPlace {
        dir: PathBuf::new(),
        from_work_folder: source != ConfigSource::Global,
    };
    parse_server(
        name,
        server,
        &|_| Some(CHECK_PLACEHOLDER.to_owned()),
        &place,
    )
}

/// 設定を書いた場所（`headersHelper` を動かすフォルダと、作業フォルダのファイルか）。
struct ConfigPlace {
    dir: PathBuf,
    from_work_folder: bool,
}

fn parse_server(
    name: &str,
    server: &Value,
    vars: &dyn Fn(&str) -> Option<String>,
    place: &ConfigPlace,
) -> Result<ServerConfig, ConfigProblem> {
    let oauth = mcp_auth::parse_config(&server["oauth"]).map_err(ConfigProblem::OAuth)?;
    parse_transport(name, server, vars, oauth, place).map_err(ConfigProblem::Text)
}

/// `headersHelper` を読みます（無ければ `None`。空でない文字列でなければ、使えない設定にします）。
fn parse_headers_helper(
    server: &Value,
    place: &ConfigPlace,
) -> Result<Option<HeadersHelper>, String> {
    match &server["headersHelper"] {
        Value::Null => Ok(None),
        Value::String(command) if !command.trim().is_empty() => Ok(Some(HeadersHelper {
            command: command.trim().to_owned(),
            dir: place.dir.clone(),
            from_work_folder: place.from_work_folder,
        })),
        _ => Err("headersHelper は、コマンドの文字列にしてください".to_owned()),
    }
}

fn parse_transport(
    name: &str,
    server: &Value,
    vars: &dyn Fn(&str) -> Option<String>,
    oauth: OAuthConfig,
    place: &ConfigPlace,
) -> Result<ServerConfig, String> {
    let expand = |text: &str| expand_vars(text, vars);
    let has_url = server.get("url").is_some();
    let kind = server["type"]
        .as_str()
        .unwrap_or(if has_url { "http" } else { "stdio" });
    let transport = match kind {
        "stdio" => {
            let command = server["command"]
                .as_str()
                .map(str::trim)
                .filter(|command| !command.is_empty())
                .ok_or("command がありません")?;
            let args = match &server["args"] {
                Value::Null => Vec::new(),
                Value::Array(args) => args
                    .iter()
                    .map(|arg| {
                        arg.as_str()
                            .ok_or_else(|| "args は文字列の配列にしてください".to_owned())
                            .and_then(expand)
                    })
                    .collect::<Result<_, _>>()?,
                _ => return Err("args は文字列の配列にしてください".to_owned()),
            };
            Transport::Stdio {
                command: expand(command)?,
                args,
                env: pairs(&server["env"], "env", &expand)?,
            }
        }
        "http" | "streamable-http" | "sse" => {
            let url = server["url"]
                .as_str()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .ok_or("url がありません")?;
            let url = expand(url)?;
            // 空白と改行は、つなぐときに読み飛ばされ、見える字と違う所へつながる。
            if url.contains(|c: char| c.is_whitespace() || c.is_control()) {
                return Err("url に空白や改行は使えません".to_owned());
            }
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err("url は http:// か https:// で始めてください".to_owned());
            }
            let headers = pairs(&server["headers"], "headers", &expand)?;
            for (name, value) in &headers {
                if HeaderName::from_bytes(name.as_bytes()).is_err()
                    || HeaderValue::from_str(value).is_err()
                {
                    return Err(format!("ヘッダー {name} は使えない文字を含んでいます"));
                }
            }
            let headers_helper = parse_headers_helper(server, place)?;
            if kind == "sse" {
                Transport::Sse {
                    url,
                    headers,
                    oauth,
                    headers_helper,
                }
            } else {
                Transport::Http {
                    url,
                    headers,
                    oauth,
                    headers_helper,
                }
            }
        }
        other => return Err(format!("{other} のサーバーには接続できません")),
    };
    Ok(ServerConfig {
        name: name.to_owned(),
        transport,
    })
}

/// `{ "名前": "文字列" }` を、名前順の組にします（値の環境変数は置き換えます）。
fn pairs(
    value: &Value,
    field: &str,
    expand: &dyn Fn(&str) -> Result<String, String>,
) -> Result<Vec<(String, String)>, String> {
    let mut list: Vec<(String, String)> = match value {
        Value::Null => Vec::new(),
        Value::Object(map) => map
            .iter()
            .map(|(key, value)| {
                value
                    .as_str()
                    .ok_or_else(|| format!("{field} の値は文字列にしてください"))
                    .and_then(expand)
                    .map(|value| (key.clone(), value))
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(format!("{field} は名前と文字列の組み合わせにしてください")),
    };
    list.sort();
    Ok(list)
}

/// `${名前}` と `${名前:-既定}` を環境変数に置き換えます。無い変数で既定も無ければ、使えない設定にします。
fn expand_vars(text: &str, vars: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        match vars(name).filter(|value| !value.is_empty()) {
            Some(value) => out.push_str(&value),
            None => match default {
                Some(default) => out.push_str(default),
                None => return Err(format!("環境変数 {name} がありません")),
            },
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@+,".contains(c))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// サーバーとの間の通り道。
enum Link {
    Stdio(tokio::sync::Mutex<ChildStdin>),
    Http {
        http: HttpClients,
        url: String,
        /// 送るヘッダー（`headersHelper` を動かし直したら入れ直す）。
        headers: Mutex<HeaderMap>,
        /// サーバーが決めた会話の ID（`Mcp-Session-Id`）。
        session: Mutex<Option<String>>,
        /// 取り決めた版（initialize のあとに `MCP-Protocol-Version` で送ります）。
        protocol: Mutex<Option<String>>,
        auth: Option<Credentials>,
    },
    Sse {
        http: HttpClients,
        headers: Mutex<HeaderMap>,
        /// `endpoint` の知らせで届いた、POST の宛先。
        endpoint: String,
        auth: Option<Credentials>,
    },
}

/// サーバーにつなげなかった訳。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartError {
    /// OAuth のログインが要る（401）。中身は `WWW-Authenticate` の値（あれば）。
    NeedsLogin(Option<String>),
    /// ログインが要るのに、ログインの先を見つけられなかった。
    Auth(AuthError),
    Failed(String),
}

impl From<String> for StartError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<&str> for StartError {
    fn from(error: &str) -> Self {
        Self::Failed(error.to_owned())
    }
}

/// 旧来の SSE の送り先（`endpoint`）を確かめます。
/// OAuth を使うときは、POST のたびに設定の URL 向けのトークンを付けるので、転送されたあとの URL ではなく
/// 設定の URL と比べ（`bearer_may_follow`）、トークンを送ってよい宛先（https か手元）かも確かめます。
/// OAuth を使わないときは、前からどおり、開いた SSE（転送のあと）と同じサイトかだけを見ます。
fn check_endpoint(
    configured: &str,
    opened: &reqwest::Url,
    endpoint: &reqwest::Url,
    oauth: bool,
) -> Result<(), StartError> {
    if !oauth {
        return if endpoint.origin() == opened.origin() {
            Ok(())
        } else {
            Err("MCP サーバーが別のサイトを送信先に指定しました".into())
        };
    }
    let url = endpoint.to_string();
    if !mcp_auth::secure_endpoint(&url) {
        return Err(StartError::Auth(AuthError::InsecureEndpoint { url }));
    }
    // Bearer を付けた依頼の転送と同じ決まり（同じ origin だけ）。
    let same = reqwest::Url::parse(configured)
        .is_ok_and(|configured| bearer_may_follow(&configured, endpoint));
    if !same {
        return Err(StartError::Auth(AuthError::ForeignEndpoint { url }));
    }
    Ok(())
}

/// 401 のあとに返す文（トークンは含めません）。
const LOGIN_NEEDED: &str = "MCP サーバーへのログインが必要です";

/// 送るたびの Authorization。持っていなければ付けません。
async fn bearer(auth: &Option<Credentials>) -> Option<String> {
    match auth {
        Some(auth) => auth.bearer().await,
        None => None,
    }
}

fn with_bearer(request: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token {
        Some(token) => request.header(AUTHORIZATION, format!("Bearer {token}")),
        None => request,
    }
}

/// `send_authorized` の答え。
enum Sent {
    Response(reqwest::Response),
    /// 401（更新してもだめ）。中身は `WWW-Authenticate` の値（あれば）。
    NeedsLogin(Option<String>),
    /// OAuth の歯止めで止めた（例: Bearer を付けた依頼が http から https へ転送された）。
    Blocked(AuthError),
}

/// Bearer を付けた依頼が転送で止まったとき、同じホストの https へ上げる転送だったなら、
/// 設定の URL を https に変えてもらう訳を返します（reqwest は、ポートが変わる転送で Authorization を消すので、
/// 追うと上がった先で 401 になり続けるため、追いません）。
fn https_required(response: &reqwest::Response) -> Option<AuthError> {
    if !response.status().is_redirection() {
        return None;
    }
    let from = response.url();
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?;
    let to = from.join(location).ok()?;
    (from.scheme() == "http"
        && to.scheme() == "https"
        && from.host_str().is_some()
        && from.host_str() == to.host_str())
    .then(|| AuthError::HttpsRequired {
        url: from.to_string(),
    })
}

/// 依頼を送り、401 なら 1 回だけトークンを更新して送り直します。それでも 401 なら、`WWW-Authenticate` を添えて返します。
/// Bearer を付ける依頼は、転送を絞った HTTP（`HttpClients::bearer`）で送ります。
async fn send_authorized(
    http: &HttpClients,
    auth: &Option<Credentials>,
    build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
) -> Result<Sent, String> {
    let token = bearer(auth).await;
    let send = |token: Option<String>| {
        let client = if token.is_some() {
            &http.bearer
        } else {
            &http.plain
        };
        let request = with_bearer(build(client), token.as_deref());
        async move {
            request
                .send()
                .await
                .map_err(|error| format!("MCP サーバーに送信できません: {}", error.without_url()))
        }
    };
    let mut response = send(token.clone()).await?;
    let Some(credentials) = auth else {
        return Ok(Sent::Response(response));
    };
    let mut sent_bearer = token.is_some();
    if response.status() == StatusCode::UNAUTHORIZED
        && let Some(token) = &token
        && let Some(renewed) = credentials.renew(token).await
    {
        response = send(Some(renewed)).await?;
        sent_bearer = true;
    }
    if sent_bearer && let Some(error) = https_required(&response) {
        return Ok(Sent::Blocked(error));
    }
    // `WWW-Authenticate` はいくつも来ることがあるので、Bearer の物を選ぶ。
    let challenge = mcp_auth::bearer_challenge(response.headers());
    if response.status() == StatusCode::UNAUTHORIZED {
        return Ok(Sent::NeedsLogin(challenge));
    }
    // スコープが足りない（403 と insufficient_scope）なら、求められたスコープでログインし直してもらう
    // （2025-11-25 版の段階的な同意）。
    if sent_bearer
        && response.status() == StatusCode::FORBIDDEN
        && challenge
            .as_deref()
            .is_some_and(mcp_auth::insufficient_scope)
    {
        return Ok(Sent::NeedsLogin(challenge));
    }
    Ok(Sent::Response(response))
}

struct Inner {
    link: Link,
    pending: Pending,
    /// サーバーからの質問（elicitation）を出す先。サーバーの名前と、エージェントの画面への送り口。
    asker: Option<Asker>,
    next_id: AtomicU64,
    /// 答えを読むために動かしている仕事。つながりを落とすと止めます。
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// ログインが要る（401）と分かったら、その `WWW-Authenticate`。
    unauthorized: Mutex<Option<Option<String>>>,
    /// OAuth の歯止めで止めたら、その訳。
    blocked: Mutex<Option<AuthError>>,
    /// サーバーが、ツールの一覧が変わったと知らせた数（知らせの番号）。取り直した一覧がどの知らせまでを
    /// 映しているかを `Running::tools_seen` と比べ、古い答えが新しい一覧を上書きしないようにします。
    tools_seq: AtomicU64,
    /// サーバーが、prompts の一覧が変わったと知らせた数（`Running::prompts_seen` と比べる。ツールと同じ形）。
    prompts_seq: AtomicU64,
    /// サーバーが、resources の一覧が変わったと知らせた数（`Running::resources_seen` と比べる）。
    resources_seq: AtomicU64,
    /// サーバーからの依頼への答えを並べる口。1 つの送り手が順に POST します（`MAX_QUEUED_REPLIES` まで並べる）。
    replies: tokio::sync::mpsc::Sender<Value>,
    /// サーバーからの知らせを受ける GET の流れ（`listen`）を、やめたら鳴らす合図。
    listen_done: tokio::sync::Notify,
    /// 答えを受け取れなくなった（プロセスが終了した・旧来の SSE の流れが閉じた）。hub が見て、つながりを外す。
    closed: std::sync::atomic::AtomicBool,
    /// GET の知らせの流れを受ける仕事と、その待ちの長さ（セッションを作り直したら開き直す）。
    listener: Mutex<Option<(tokio::task::AbortHandle, ListenLimits)>>,
    /// 切れたセッションを作り直す順番のロック（同時に断られた依頼が、重ねて作り直さない）。
    renewing: tokio::sync::Mutex<()>,
    /// 最後の initialize の応答に付いていたセッションの ID（`Client::initialize` が、成功してから今の物と入れ替える）。
    offered_session: Mutex<Option<String>>,
    /// 捨てた物の数（ping の答え・大きすぎた知らせ）。
    dropped: DroppedCounts,
    /// `roots/list` に答える、触ってよいフォルダ（`{uri, name}` の並び）。起動のときに入れます。`None` なら答えない
    /// （`roots` を出していない。リモートのサーバー）。
    roots: Mutex<Option<Vec<Value>>>,
    /// ツールの呼び出しの時間の上限（全体と無応答の時計）。起動のときに入れ、設定を読み直すたびに入れ直します。
    timeouts: Mutex<ServerTimeouts>,
    /// 進み具合の知らせ（`notifications/progress`）を待っている依頼。`progressToken`（依頼の番号）ごとの送り口。
    progress: Mutex<HashMap<u64, tokio::sync::mpsc::UnboundedSender<Progress>>>,
    /// `headersHelper` を使うつながりの、動かし直しに要る物。起動のときに入れます。
    helper: Mutex<Option<HelperLink>>,
    /// サーバーから何か届くたびに増える数（無応答の時計を戻す合図。進み具合・ログの知らせ・ping・答えのどれでも）。
    activity: tokio::sync::watch::Sender<u64>,
    /// initialize に添えた、こちらのできること（`headersHelper` でつなぎ直すときに、同じ物を送る）。
    capabilities: Mutex<Value>,
    /// サーバーが initialize の答えで知らせた、サーバーのできること（`capabilities`）。
    server_capabilities: Mutex<Value>,
    /// 長い結果を置いたファイルを覚える持ち主（hub）。起動のときに入れます。
    outputs: Mutex<Option<OutputOwner>>,
    /// サーバーに渡した値（うまくいかなかった文から伏せる）。起動のときと、`headersHelper` を動かすたびに入れます。
    known: Mutex<KnownValues>,
}

/// つながりで捨てた物の数。
#[derive(Debug, Default)]
struct DroppedCounts {
    /// 並べきれずに捨てた答え（ping の答えと、知らない依頼への断り）。
    replies: AtomicU64,
    /// GET の知らせの流れで、1 件が `MAX_EVENT_BYTES` を超えて閉じた数。
    oversized_events: AtomicU64,
}

/// 捨てた答えのログは、初めの 1 回と、この件数ごとに出します（ping を送り続けるサーバーでログを埋めないため）。
const DROPPED_REPLY_LOG_EVERY: u64 = 100;

/// `dropped` 件目を捨てたとき、ログに出すか。
fn should_log_dropped(dropped: u64) -> bool {
    dropped == 1 || dropped.is_multiple_of(DROPPED_REPLY_LOG_EVERY)
}

/// 質問を出す先（サーバーの名前と、画面への送り口）。
pub(crate) type Asker = (String, crate::runtime::UiSender);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Inner {
    fn new(link: Link, pending: Pending, asker: Option<Asker>) -> Arc<Self> {
        let (replies, mut queued) = tokio::sync::mpsc::channel::<Value>(MAX_QUEUED_REPLIES);
        let inner = Arc::new(Self {
            link,
            pending,
            asker,
            next_id: AtomicU64::new(1),
            tasks: Mutex::default(),
            unauthorized: Mutex::default(),
            blocked: Mutex::default(),
            tools_seq: AtomicU64::new(0),
            prompts_seq: AtomicU64::new(0),
            resources_seq: AtomicU64::new(0),
            replies,
            listen_done: tokio::sync::Notify::new(),
            closed: Default::default(),
            listener: Mutex::default(),
            renewing: tokio::sync::Mutex::default(),
            offered_session: Mutex::default(),
            dropped: DroppedCounts::default(),
            roots: Mutex::default(),
            timeouts: Mutex::default(),
            progress: Mutex::default(),
            helper: Mutex::default(),
            activity: tokio::sync::watch::Sender::new(0),
            capabilities: Mutex::new(json!({})),
            server_capabilities: Mutex::new(json!({})),
            outputs: Mutex::default(),
            known: Mutex::default(),
        });
        // 答えの送り手は 1 つだけ。つながりを持ち続けないよう、弱い参照で持つ。
        let weak = Arc::downgrade(&inner);
        inner.keep(tokio::spawn(async move {
            while let Some(reply) = queued.recv().await {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                // 答えない相手で、送り手が止まり続けないよう、時間の上限を付ける。
                let _ = tokio::time::timeout(REPLY_TIMEOUT, Box::pin(inner.send(&reply))).await;
            }
        }));
        inner
    }

    /// ping の答えと知らない依頼への断りを、送る口に並べます。並べきれなければ捨てて数え、ログに出します
    /// （どちらも答えなくても、サーバーは進める。依頼ごとに待つ仕事を増やさない）。
    fn reply_or_drop(&self, reply: Value) {
        if self.replies.try_send(reply).is_err() {
            let dropped = self.dropped.replies.fetch_add(1, Ordering::Relaxed) + 1;
            if should_log_dropped(dropped) {
                eprintln!(
                    "MCP サーバーへの応答が多すぎるため、一部を破棄しました（ping への応答・未対応の依頼への拒否。これまでに {dropped} 件）"
                );
            }
        }
    }

    /// 人が答えた物など、捨ててはいけない答えを、送る口に空きが出るまで待って並べます。
    async fn reply_answer(&self, reply: Value) {
        let _ = self.replies.send(reply).await;
    }

    /// もう答えを受け取れない。待っている依頼をすべて失敗にします（送り手を落とす）。
    fn close(&self) {
        // 失敗を受けた側がすぐ hub を見ても外れているよう、先に立てる。
        self.closed.store(true, Ordering::Release);
        lock(&self.pending).clear();
    }

    /// GET の知らせの流れを開きます。前の流れがあれば止めます。
    fn start_listening(self: &Arc<Self>, limits: ListenLimits) {
        let task = tokio::spawn(listen(self.clone(), limits));
        if let Some((before, _)) = lock(&self.listener).replace((task.abort_handle(), limits)) {
            before.abort();
        }
        self.keep(task);
    }

    fn keep(&self, task: JoinHandle<()>) {
        let mut tasks = lock(&self.tasks);
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    /// 送った答えを受けます。ログインが要る・歯止めで止めたときは、その訳を覚えて（起動のときに見る）失敗にします。
    /// 401・403 は、断られた（`CallError::Rejected`）として返します（`headersHelper` を使うつながりは、この呼び出しを
    /// やり直す。`Client::call_tool_with_progress`）。
    async fn received(&self, sent: Sent) -> Result<reqwest::Response, CallError> {
        match sent {
            Sent::Response(response) => {
                let status = response.status();
                if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                    let detail = check_status(response).await.err().unwrap_or_default();
                    return Err(CallError::Rejected {
                        status: status.as_u16(),
                        detail,
                    });
                }
                Ok(response)
            }
            Sent::NeedsLogin(challenge) => {
                *lock(&self.unauthorized) = Some(challenge);
                Err(CallError::Rejected {
                    status: StatusCode::UNAUTHORIZED.as_u16(),
                    detail: LOGIN_NEEDED.to_owned(),
                })
            }
            Sent::Blocked(error) => {
                let text = error.to_string();
                *lock(&self.blocked) = Some(error);
                Err(CallError::Send(text))
            }
        }
    }

    /// メッセージを 1 つ送ります。HTTP では、その答え（JSON か SSE）もここで受けます。
    async fn send(self: &Arc<Self>, message: &Value) -> Result<(), String> {
        self.send_tracked(message)
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }

    /// メッセージを 1 つ送り、Streamable HTTP で答えが SSE の流れで届くなら、その流れを読む仕事を止める口を返します
    /// （依頼を取り消すときに、流れを閉じるため）。
    async fn send_tracked(
        self: &Arc<Self>,
        message: &Value,
    ) -> Result<Option<tokio::task::AbortHandle>, CallError> {
        match &self.link {
            Link::Stdio(stdin) => {
                let mut line = message.to_string();
                line.push('\n');
                let mut stdin = stdin.lock().await;
                let written = match stdin.write_all(line.as_bytes()).await {
                    Ok(()) => stdin.flush().await,
                    Err(error) => Err(error),
                };
                written.map_err(|error| {
                    self.close();
                    format!("MCP サーバーに送信できません: {error}")
                })?;
                Ok(None)
            }
            Link::Http {
                http,
                url,
                headers,
                session,
                protocol,
                auth,
            } => {
                // initialize は新しいセッションを始めるので、前のセッションの ID とバージョンを付けない。
                let starts = message["method"] == "initialize";
                let used = lock(session).clone().filter(|_| !starts);
                let build = |client: &reqwest::Client| {
                    let mut request = client
                        .post(url)
                        .headers(lock(headers).clone())
                        .header("accept", "application/json, text/event-stream")
                        .json(message);
                    if let Some(id) = &used {
                        request = request.header(SESSION_HEADER, id);
                    }
                    if let Some(version) = lock(protocol).clone().filter(|_| !starts) {
                        request = request.header(PROTOCOL_HEADER, version);
                    }
                    request
                };
                let sent = send_authorized(http, auth, build).await?;
                // サーバーがセッションを忘れた（再起動など）。MCP の仕様のとおり initialize からやり直す（`request_with`）。
                if let (Sent::Response(response), Some(session)) = (&sent, &used)
                    && response.status() == StatusCode::NOT_FOUND
                {
                    return Err(CallError::SessionLost {
                        session: session.clone(),
                    });
                }
                if let Sent::Response(response) = &sent {
                    let id = response
                        .headers()
                        .get(SESSION_HEADER)
                        .and_then(|id| id.to_str().ok())
                        .map(str::to_owned);
                    if starts {
                        *lock(&self.offered_session) = id;
                    } else if id.is_some() {
                        // 会話の ID は、断られた答えにも付きうるので、先に覚える。
                        *lock(session) = id;
                    }
                }
                let response = self.received(sent).await?;
                let response = check_status(response).await?;
                let is_stream = response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|kind| kind.to_str().ok())
                    .is_some_and(|kind| kind.starts_with("text/event-stream"));
                if is_stream {
                    let inner = self.clone();
                    let reader = tokio::spawn(async move {
                        // POST の答えは、大きくても受ける（上限なし）。
                        read_events(response, None, |_, data| {
                            inner.dispatch_text(&data);
                        })
                        .await;
                    });
                    let abort = reader.abort_handle();
                    self.keep(reader);
                    Ok(Some(abort))
                } else {
                    let text = response
                        .text()
                        .await
                        .map_err(|error| format!("MCP サーバーの応答を読み取れません: {error}"))?;
                    self.dispatch_text(&text);
                    Ok(None)
                }
            }
            Link::Sse {
                http,
                headers,
                endpoint,
                auth,
            } => {
                let build = |client: &reqwest::Client| {
                    client
                        .post(endpoint)
                        .headers(lock(headers).clone())
                        .json(message)
                };
                let response = self
                    .received(send_authorized(http, auth, build).await?)
                    .await?;
                // 答えは開いている SSE で届く。
                Ok(check_status(response).await.map(|_| None)?)
            }
        }
    }

    /// 届いた文字列（1 つのメッセージか、その並び）を渡します。空や JSON でないものは捨てます。
    /// 中にあった知らせ（`method` があって `id` の無い JSON-RPC）の数を返します（GET の流れの待ちを戻す合図）。
    fn dispatch_text(self: &Arc<Self>, text: &str) -> u64 {
        match serde_json::from_str::<Value>(text.trim()) {
            Ok(Value::Array(messages)) => messages
                .into_iter()
                .map(|message| u64::from(self.dispatch(message)))
                .sum(),
            Ok(message) => u64::from(self.dispatch(message)),
            Err(_) => 0,
        }
    }

    /// 届いたメッセージを、答えを待っている依頼に渡します。サーバーからの依頼には、ping だけ答えます。
    /// 知らせ（`method` があって `id` が無い）だったかを返します。
    fn dispatch(self: &Arc<Self>, message: Value) -> bool {
        // 何か届いたら、待っている依頼の無応答の時計を戻す。
        self.activity
            .send_modify(|count| *count = count.wrapping_add(1));
        let has_method = message["method"].is_string();
        let is_notification = has_method && message.get("id").is_none();
        self.handle(message, has_method);
        is_notification
    }

    fn handle(self: &Arc<Self>, message: Value, has_method: bool) {
        match (message.get("id"), has_method) {
            // サーバーからの依頼。
            (Some(id), true) => {
                let id = id.clone();
                if message["method"] == "elicitation/create" {
                    let inner = self.clone();
                    // 人に聞いて、答えが来たら返す。画面が無い・閉じたときは、答えずに閉じた（cancel）とする。
                    let ask = self.asker.as_ref().map(|(server, tx)| {
                        let (answer, rx) = oneshot::channel();
                        let (message, mode) = crate::elicitation::parse(&message["params"]);
                        let request = crate::elicitation::ElicitationRequest {
                            server: server.clone(),
                            message,
                            mode,
                            answer,
                        };
                        // 画面は答えの口が閉じたか（`is_closed`）を毎フレーム見て質問を消すので、受け口を捨てたら
                        // （答えが来た・サーバーを止めてこの仕事を落とした）画面を起こす。
                        tx.send(crate::runtime::UiEvent::Elicitation(request))
                            .ok()
                            .map(|()| crate::wake::WakeOnDrop::new(rx))
                    });
                    self.keep(tokio::spawn(async move {
                        let reply = match ask.flatten() {
                            Some(mut rx) => (&mut *rx)
                                .await
                                .unwrap_or(crate::elicitation::Reply::Cancel),
                            None => crate::elicitation::Reply::Cancel,
                        };
                        let result = crate::elicitation::result(reply);
                        // 人が答えた物は捨てない（空きが出るまで待って送る）。
                        inner
                            .reply_answer(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                            .await;
                    }));
                    return;
                }
                // 触ってよいフォルダ（作業フォルダと、足したフォルダ）を答える。捨てない（答えないと、ファイル系の
                // サーバーが進めない）。
                if message["method"] == ROOTS_LIST
                    && let Some(roots) = lock(&self.roots).clone()
                {
                    let inner = self.clone();
                    self.keep(tokio::spawn(async move {
                        inner
                            .reply_answer(
                                json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": roots } }),
                            )
                            .await;
                    }));
                    return;
                }
                // ping の答えと、知らない依頼への断りは、1 つの送り手に並べ、並べきれなければ捨てて数える
                // （依頼ごとに待つ仕事を増やさない）。
                self.reply_or_drop(if message["method"] == "ping" {
                    json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                } else {
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } })
                });
            }
            // こちらの依頼への答え。
            (Some(id), false) => {
                let Some(id) = id.as_u64() else { return };
                let waiter = lock(&self.pending).remove(&id);
                if let Some(waiter) = waiter {
                    let result = match message.get("error") {
                        Some(error) => Err(format!(
                            "MCP サーバーのエラー: {}",
                            error["message"].as_str().unwrap_or("(理由なし)")
                        )),
                        None => Ok(message["result"].clone()),
                    };
                    let _ = waiter.send(result);
                }
            }
            // ツールの一覧が変わった知らせ。次のモデルへの依頼の前に取り直す（`McpHub::refresh_changed_tools`）。
            (None, true) if message["method"] == TOOLS_LIST_CHANGED => {
                self.tools_seq.fetch_add(1, Ordering::Relaxed);
            }
            // prompts の一覧が変わった知らせ。ツールと同じ時に取り直す（`McpHub::refresh_changed_tools`）。
            (None, true) if message["method"] == PROMPTS_LIST_CHANGED => {
                self.prompts_seq.fetch_add(1, Ordering::Relaxed);
            }
            // resources の一覧が変わった知らせ。prompts と同じ時に取り直す。
            (None, true) if message["method"] == RESOURCES_LIST_CHANGED => {
                self.resources_seq.fetch_add(1, Ordering::Relaxed);
            }
            // 進み具合の知らせ。待っている依頼（`progressToken` は依頼の番号）に渡す（無応答の時計を戻し、画面に出す）。
            (None, true) if message["method"] == PROGRESS => {
                let params = &message["params"];
                if let (Some(token), Some(progress)) =
                    (params["progressToken"].as_u64(), Progress::parse(params))
                    && let Some(watcher) = lock(&self.progress).get(&token)
                {
                    let _ = watcher.send(progress);
                }
            }
            // ほかの知らせ（ログなど）は使わない。
            _ => {}
        }
    }
}

/// 失敗の答えなら、状態と本文の頭をエラーにします。
async fn check_status(response: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    let body = tools::truncate_chars(body.trim(), 300);
    Err(if body.is_empty() {
        format!("MCP サーバーが {status} を返しました")
    } else {
        format!("MCP サーバーが {status} を返しました: {body}")
    })
}

/// Streamable HTTP の、サーバーからの知らせを受ける GET の流れ（MCP の仕様 2025-06-18 の「Listening for Messages
/// from the Server」）。MCP の URL に `Accept: text/event-stream` で GET し、届いた知らせ・依頼を、POST の答えと同じく
/// `dispatch_text` に渡します（依頼への答えは POST で返る）。サーバーが GET を出していない（405 など）・SSE でない・
/// 断った（403）・止めた転送（3xx）のときは、黙ってやめます（知らせは POST の答えでも届くので、つながりはそのまま使える）。
/// サーバーが流れを閉じたら、待ってから開き直します（`ListenRetry`。待ちの長さは `ListenLimits`）。
/// - 待つ長さは、サーバーが SSE の `retry:` 欄で決めていればそれ（下限と上限で止める。流れをまたいで覚える）、
///   無ければ決まった長さ。
/// - 続けて `MAX_LISTEN_FAILURES` 回、短く閉じたら（つなげなかったら）やめる。流れが決まった長さ続いたら、
///   続けて閉じた数を 0 に戻す。
/// - その流れで `retry:` を受けて、きれいに閉じた（開き直すよう求めた）なら、失敗に数えない。ただし、それが続くと
///   待ちを倍ずつ空け（上限 `MAX_CLEAN_RECONNECT_DELAY`）、知らせを受け取れた流れのあとに元に戻す。
/// - 1 件が `MAX_EVENT_BYTES` を超えたら、流れを閉じる（短く閉じた 1 回に数え、`oversized_events` も数える）。
/// - GET が 401 のとき、OAuth のつながり（トークンを付けて送った）なら、やめずに待ち、開き直すときにトークンを
///   読み直す（POST の側で更新されたトークンを使う。この待ちは、続けて閉じた数に入れない）。トークンを付けていない
///   （自分で書いた Authorization・OAuth を使わない）つながりの 401 では、やめる。
///
/// トークンは、いま持っている物を付けるだけで、更新も削除もしません（更新や、断られたときの削除は POST の依頼に任せる。
/// GET の 401 で、使えているつながりのトークンを消さないため）。Bearer を付けた GET は、転送を絞った HTTP で送ります。
/// この仕事はつながり（`Client`）を落とすと止まり、やめたら `listen_done` を鳴らします。
async fn listen(inner: Arc<Inner>, limits: ListenLimits) {
    if let Link::Http {
        http,
        url,
        headers,
        session,
        protocol,
        auth,
    } = &inner.link
    {
        let mut retry = ListenRetry::new(limits);
        loop {
            let token = auth.as_ref().and_then(Credentials::current);
            let client = if token.is_some() {
                &http.bearer
            } else {
                &http.plain
            };
            let mut request = client
                .get(url)
                .headers(lock(headers).clone())
                .header("accept", "text/event-stream");
            if let Some(id) = lock(session).clone() {
                request = request.header(SESSION_HEADER, id);
            }
            if let Some(version) = lock(protocol).clone() {
                request = request.header(PROTOCOL_HEADER, version);
            }
            let request = with_bearer(request, token.as_deref());
            let opened = tokio::time::Instant::now();
            let end = match request.send().await {
                // ログインが要る。OAuth のつながり（トークンを読み直せる）なら、やめずに待ち、開き直すときに
                // トークンを読み直す（数には入れない）。自分で書いた Authorization や、OAuth を使わないつながりでは、
                // 待っても変わらないので、やめる。
                Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {
                    if token.is_none() {
                        break;
                    }
                    tokio::time::sleep(retry.after_unauthorized()).await;
                    continue;
                }
                Ok(response) => {
                    let is_stream = response.status().is_success()
                        && response
                            .headers()
                            .get(CONTENT_TYPE)
                            .and_then(|kind| kind.to_str().ok())
                            .is_some_and(|kind| kind.starts_with("text/event-stream"));
                    // GET を出していない（405）・断られた（403）・止めた転送（3xx）などは、やめる。
                    if !is_stream {
                        break;
                    }
                    let mut notifications = 0u64;
                    let mut end = read_events(response, Some(MAX_EVENT_BYTES), |_, data| {
                        notifications += inner.dispatch_text(&data);
                    })
                    .await;
                    end.notifications = notifications;
                    if end.too_large {
                        inner
                            .dropped
                            .oversized_events
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    end
                }
                // つなげなかった（短く閉じた 1 回に数える）。
                Err(_) => StreamEnd::default(),
            };
            let Some(wait) = retry.after_close(opened.elapsed(), &end) else {
                break;
            };
            tokio::time::sleep(wait).await;
        }
    }
    inner.listen_done.notify_one();
}

/// GET の知らせの流れの、待ちの長さ。ふだんは定数のとおりで、テストでは短くします（時間に頼らずに確かめるため）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListenLimits {
    /// サーバーが `retry:` 欄で決めなかったときの待ち。
    pub retry_delay: Duration,
    /// `retry:` 欄の待ちの下限と上限。
    pub min_retry_delay: Duration,
    pub max_retry_delay: Duration,
    /// GET が 401 だったときの待ち。
    pub unauthorized_delay: Duration,
    /// この長さ続いた流れの閉じは、続けて閉じた数を 0 に戻す。
    pub healthy: Duration,
    /// 知らせの無いまま、きれいな閉じが続くときに空ける待ちの上限。
    pub max_clean_delay: Duration,
}

impl Default for ListenLimits {
    fn default() -> Self {
        Self {
            retry_delay: LISTEN_RETRY_DELAY,
            min_retry_delay: MIN_LISTEN_RETRY_DELAY,
            max_retry_delay: MAX_LISTEN_RETRY_DELAY,
            unauthorized_delay: LISTEN_UNAUTHORIZED_DELAY,
            healthy: LISTEN_HEALTHY,
            max_clean_delay: MAX_CLEAN_RECONNECT_DELAY,
        }
    }
}

/// GET の流れを開き直すかの決め。時計（流れが続いた長さ）は外から渡すので、時間に頼らずに確かめられます。
#[derive(Debug)]
struct ListenRetry {
    limits: ListenLimits,
    /// 続けて短く閉じた数。
    failures: u32,
    /// 知らせを受け取れないまま、続けてきれいに閉じられた数（待ちを倍ずつ空ける）。
    clean_closes: u32,
    /// サーバーが `retry:` 欄で決めた待ち（流れをまたいで覚える）。
    server_retry: Option<Duration>,
}

impl ListenRetry {
    fn new(limits: ListenLimits) -> Self {
        Self {
            limits,
            failures: 0,
            clean_closes: 0,
            server_retry: None,
        }
    }

    /// いま開き直す前に待つ長さ。
    fn wait(&self) -> Duration {
        self.server_retry
            .map(|retry| retry.clamp(self.limits.min_retry_delay, self.limits.max_retry_delay))
            .unwrap_or(self.limits.retry_delay)
    }

    /// GET が 401 だった。続けて閉じた数には入れず、待つ長さを返します。
    fn after_unauthorized(&self) -> Duration {
        self.limits.unauthorized_delay
    }

    /// 流れが `lasted` 続いて閉じた。開き直す前に待つ長さを返します。やめるなら `None`。
    ///
    /// - その流れで `retry:` を受けて、きれいに閉じた（開き直すよう求めた）なら、失敗に数えない。
    /// - ただし、知らせを受け取れないまま、それが続くなら、待ちを倍ずつ空ける（上限 `max_clean_delay`）。
    ///   `retry: 0` ですぐ閉じ続けるサーバーに、詰めて開き直し続けないため。
    /// - 知らせを受け取れた流れのあとは、待ちを元に戻す。
    fn after_close(&mut self, lasted: Duration, end: &StreamEnd) -> Option<Duration> {
        if end.retry.is_some() {
            self.server_retry = end.retry;
        }
        if lasted >= self.limits.healthy {
            self.failures = 0;
        }
        // 戻すのは、本物の知らせを受けたときだけ（ping や JSON でない data: だけを送って閉じ続けるサーバーには、
        // 空け続ける）。
        if end.notifications > 0 {
            self.clean_closes = 0;
        }
        let asked_to_reconnect = end.clean && end.retry.is_some() && !end.too_large;
        if !asked_to_reconnect {
            self.failures += 1;
            if self.failures >= MAX_LISTEN_FAILURES {
                return None;
            }
            return Some(self.wait());
        }
        // 倍ずつ空ける（1 回目は、そのままの待ち）。
        let factor = 2u32.saturating_pow(self.clean_closes);
        if end.notifications == 0 {
            self.clean_closes = self.clean_closes.saturating_add(1);
        }
        let wait = self.wait();
        Some(
            wait.saturating_mul(factor)
                .min(self.limits.max_clean_delay.max(wait)),
        )
    }
}

/// SSE の流れが終わった訳と、サーバーが決めた開き直すまでの待ち。
#[derive(Debug, Default, PartialEq, Eq)]
struct StreamEnd {
    /// サーバーが `retry:` 欄で決めた、開き直すまでの待ち（最後に読めた値）。
    retry: Option<Duration>,
    /// 1 件が上限を超えたので、読むのをやめて閉じた。
    too_large: bool,
    /// サーバーが流れをきれいに閉じた（途中で切れたのではない）。
    clean: bool,
    /// 受け取れた SSE の知らせ（data のある 1 件）の数。
    events: u64,
    /// そのうち、JSON-RPC の知らせ（`method` があって `id` が無い）の数（読んだ側が数える）。
    notifications: u64,
}

/// SSE の `retry:` 欄の値を読みます（SSE の決まり: 数字だけなら、その数のミリ秒。ほかは読まない）。
/// u64 に入らない大きな数は、いちばん大きな値として扱います（待ちの上限で止まる）。
fn parse_retry(value: &str) -> Option<Duration> {
    let value = value.strip_prefix(' ').unwrap_or(value);
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(Duration::from_millis(
        value.parse::<u64>().unwrap_or(u64::MAX),
    ))
}

/// SSE を読み、知らせ（event と data）ごとに `on_event` を呼びます。`limit` があれば、1 件（読みかけの行と、
/// ためている data）がそれを超えたら、読むのをやめて閉じます（GET の知らせの流れで、終わりの無い知らせで
/// メモリを使い切らないため）。POST の答えと旧来の SSE は、上限なし（`None`）で読みます。
async fn read_events(
    response: reqwest::Response,
    limit: Option<usize>,
    mut on_event: impl FnMut(String, String),
) -> StreamEnd {
    let mut end = StreamEnd::default();
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::<u8>::new();
    let mut event = String::new();
    let mut data: Vec<String> = Vec::new();
    let mut data_bytes = 0usize;
    loop {
        let bytes = match stream.next().await {
            Some(Ok(bytes)) => bytes,
            Some(Err(_)) => break,
            None => {
                end.clean = true;
                break;
            }
        };
        buffer.extend_from_slice(&bytes);
        while let Some(at) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=at).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !data.is_empty() {
                    on_event(std::mem::take(&mut event), data.join("\n"));
                    end.events += 1;
                }
                event.clear();
                data.clear();
                data_bytes = 0;
            } else if let Some(value) = line.strip_prefix("data:") {
                let value = value.strip_prefix(' ').unwrap_or(value);
                data_bytes += value.len();
                // ためている 1 件が上限を超えたら、渡す前にやめる（1 回で届いた大きな 1 件も渡さない）。
                if limit.is_some_and(|limit| data_bytes > limit) {
                    end.too_large = true;
                    return end;
                }
                data.push(value.to_owned());
            } else if let Some(value) = line.strip_prefix("event:") {
                event = value.trim().to_owned();
            } else if let Some(value) = line.strip_prefix("retry:") {
                // 読めない値のときは、前の値を残す。
                if let Some(retry) = parse_retry(value) {
                    end.retry = Some(retry);
                }
            }
        }
        // 読みかけの（改行のまだ無い）行と、ためている 1 件を合わせて上限を超えたら、やめる。
        if limit.is_some_and(|limit| buffer.len() + data_bytes > limit) {
            end.too_large = true;
            return end;
        }
    }
    if !data.is_empty() {
        on_event(event, data.join("\n"));
        end.events += 1;
    }
    end
}

fn header_map(headers: &[(String, String)]) -> Result<HeaderMap, String> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("ヘッダー {name} は使えません"))?;
        let value = HeaderValue::from_str(value)
            .map_err(|_| format!("ヘッダー {name} の値は使えません"))?;
        map.insert(name, value);
    }
    Ok(map)
}

/// `headersHelper` を動かす時間の上限（Claude Code と同じ 10 秒）。
const HEADERS_HELPER_TIMEOUT: Duration = Duration::from_secs(10);
/// `headersHelper` に渡す、サーバーの名前の環境変数（Claude Code と同じ）。
const HELPER_SERVER_NAME_VAR: &str = "CLAUDE_CODE_MCP_SERVER_NAME";
/// `headersHelper` に渡す、サーバーの URL の環境変数（Claude Code と同じ）。
const HELPER_SERVER_URL_VAR: &str = "CLAUDE_CODE_MCP_SERVER_URL";
/// 作業フォルダのファイルに書いた `headersHelper` から外す環境変数の、名前に含まれる語（Claude Code と同じ。大文字と
/// 小文字は区別しない）。リポジトリから来たコマンドに、アプリのトークンなどを渡さないため。
const HELPER_HIDDEN_VARIABLE_WORDS: [&str; 5] = ["TOKEN", "SECRET", "PASSWORD", "KEY", "AUTH"];

/// 作業フォルダのファイルに書いた `headersHelper` に渡さない環境変数の名前か。
fn hidden_from_helper(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    HELPER_HIDDEN_VARIABLE_WORDS
        .iter()
        .any(|word| upper.contains(word))
}

/// MCP のサーバーと `headersHelper` を動かすシェル。ふだんは利用者のログインシェル（PATH を使うため）で、テストでは、
/// 利用者のシェルと設定を通らない `/bin/sh`（履歴を残さない。`terminal::TEST_SHELL`）で動かします。
fn mcp_shell(command: &str) -> tokio::process::Command {
    #[cfg(all(test, unix))]
    {
        let mut process = tools::shell_command_in(crate::terminal::TEST_SHELL, command, &[]);
        for (key, value) in crate::terminal::TEST_SHELL_ENV {
            process.env(key, value);
        }
        process
    }
    #[cfg(not(all(test, unix)))]
    {
        tools::shell_command(command)
    }
}

/// `headersHelper` を動かすシェルの書き方の種類（外す文をどう書くか）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperShell {
    /// sh・bash・zsh・ksh・dash・ash。
    Posix,
    Fish,
    /// 書き方を知らないシェル（csh・tcsh・nu など）。作業フォルダの物は `/bin/sh` で動かす。
    Unknown,
}

impl HelperShell {
    /// シェルの名前（ファイルの名前）から。
    fn of(name: &str) -> Self {
        if tools::POSIX_SHELLS.contains(&name) {
            Self::Posix
        } else if name == "fish" {
            Self::Fish
        } else {
            Self::Unknown
        }
    }
}

/// 外す環境変数の名前を、そのシェルの今の環境から 1 行に 1 つずつ出すコマンド（POSIX・fish のどちらでも書ける形）。
/// 名前の語は大文字と小文字を区別しない（`HELPER_HIDDEN_VARIABLE_WORDS`）。
fn hidden_names_command() -> String {
    format!(
        "env | sed -n 's/^\\([A-Za-z_][A-Za-z0-9_]*\\)=.*/\\1/p' | grep -i -E '{}'",
        HELPER_HIDDEN_VARIABLE_WORDS.join("|")
    )
}

/// 作業フォルダのファイルに書いた `headersHelper` の前に置く、名前にトークンなどを含む環境変数を外す文。利用者の
/// シェルの中で、起きるときに読んだ設定（`~/.zprofile` など）が入れ直した物も、コマンドの直前に、名前を 1 つずつ渡して
/// 外す（同じシェルのまま動かすので、zsh などの書き方のコマンドもそのまま動く）。
fn hide_variables_prefix(shell: HelperShell) -> String {
    let names = hidden_names_command();
    match shell {
        HelperShell::Fish => format!(
            "for __tanacode_name in ({names}); set -e $__tanacode_name 2>/dev/null; end; set -e __tanacode_name 2>/dev/null; "
        ),
        HelperShell::Posix | HelperShell::Unknown => format!(
            "for __tanacode_name in $({names}); do unset \"$__tanacode_name\" 2>/dev/null; done; unset __tanacode_name; "
        ),
    }
}

/// `headersHelper` を動かすシェル（絶対パス）。ふだんは利用者のシェル（`SHELL`）、テストでは `/bin/sh`。
#[cfg(unix)]
fn helper_shell_path() -> String {
    #[cfg(test)]
    {
        crate::terminal::TEST_SHELL.to_owned()
    }
    #[cfg(not(test))]
    {
        tools::user_shell()
    }
}

/// `headersHelper` を動かすシェルと、その文。作業フォルダのファイルに書いた物は、外す文をコマンドの前に置き、
/// 書き方を知らないシェルのときだけ `/bin/sh` で動かします。
#[cfg(unix)]
fn helper_command(helper: &HeadersHelper, shell: &str) -> (String, String) {
    if !helper.from_work_folder {
        return (shell.to_owned(), helper.command.clone());
    }
    match HelperShell::of(tools::shell_name(shell)) {
        HelperShell::Unknown => (
            "/bin/sh".to_owned(),
            format!(
                "{}{}",
                hide_variables_prefix(HelperShell::Posix),
                helper.command
            ),
        ),
        kind => (
            shell.to_owned(),
            format!("{}{}", hide_variables_prefix(kind), helper.command),
        ),
    }
}

/// 起こす前のアプリの環境から、名前にトークンなどを含む環境変数を、名前を 1 つずつ渡して外します（シェルの中では
/// 外せない、名前として扱えない物も外れる）。
fn hide_variables_from(
    process: &mut tokio::process::Command,
    names: impl IntoIterator<Item = std::ffi::OsString>,
) {
    for name in names {
        if hidden_from_helper(&name.to_string_lossy()) {
            process.env_remove(name);
        }
    }
}

/// `headersHelper` を動かすプロセス（まだ起こさない）。
fn helper_process(helper: &HeadersHelper) -> tokio::process::Command {
    #[cfg(unix)]
    let mut process = {
        let (shell, line) = helper_command(helper, &helper_shell_path());
        tools::shell_command_in(&shell, &line, &[])
    };
    #[cfg(not(unix))]
    let mut process = tools::shell_command(&helper.command);
    #[cfg(test)]
    for (key, value) in crate::terminal::TEST_SHELL_ENV {
        process.env(key, value);
    }
    if helper.from_work_folder {
        hide_variables_from(&mut process, std::env::vars_os().map(|(name, _)| name));
    }
    process
}

/// `headersHelper` を動かし、その標準出力（名前と文字列の組の JSON オブジェクト）をヘッダーにします。
/// つなぐたび（始めと、つなぎ直し）に動かし、ためません。`limit`（ふだんは 10 秒）で終わらなければ、あきらめ、
/// 起こしたプロセスの組ごと止めます（呼び出しを落としたときも）。うまく終わったときは止めません。
async fn run_headers_helper(
    helper: &HeadersHelper,
    server: &str,
    url: &str,
    limit: Duration,
) -> Result<Vec<(String, String)>, String> {
    let mut process = helper_process(helper);
    process
        .env(HELPER_SERVER_NAME_VAR, server)
        .env(HELPER_SERVER_URL_VAR, url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if helper.dir.is_dir() {
        process.current_dir(&helper.dir);
    }
    let child = process
        .spawn()
        .map_err(|error| format!("headersHelper を実行できません: {error}"))?;
    // あきらめたとき（時間切れ・この呼び出しを落としたとき）は、見張りを落として、シェルが起こした子プロセスごと止める。
    let mut group = ProcessGroupGuard::new(&child, process.as_std().get_program());
    let output = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| {
            format!(
                "headersHelper が {} 秒以内に終了しませんでした",
                limit.as_secs_f64()
            )
        })?;
    // 終わった（うまくいったか、失敗の答えを返した）ので、止めない。
    group.disarm();
    let output = output.map_err(|error| format!("headersHelper を実行できません: {error}"))?;
    if !output.status.success() {
        return Err(format!("headersHelper が失敗しました（{}）", output.status));
    }
    parse_helper_headers(&String::from_utf8_lossy(&output.stdout))
}

/// `headersHelper` の標準出力を読みます（名前と文字列の組の JSON オブジェクト）。名前順に並べます。
fn parse_helper_headers(stdout: &str) -> Result<Vec<(String, String)>, String> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(stdout.trim()) else {
        return Err(
            "headersHelper の出力が、名前と文字列の組み合わせの JSON オブジェクトではありません"
                .to_owned(),
        );
    };
    let mut headers = Vec::new();
    for (name, value) in map {
        let Some(value) = value.as_str() else {
            return Err(format!(
                "headersHelper の出力の {name} の値が文字列ではありません"
            ));
        };
        if HeaderName::from_bytes(name.as_bytes()).is_err() || HeaderValue::from_str(value).is_err()
        {
            return Err(format!(
                "headersHelper の出力のヘッダー {name} は使えない文字を含んでいます"
            ));
        }
        headers.push((name, value.to_owned()));
    }
    headers.sort();
    Ok(headers)
}

/// 設定に書いた `headers` に、`headersHelper` の出力を重ねます（同じ名前なら、大文字と小文字を区別せず出力が勝つ）。
fn merge_headers(
    written: &[(String, String)],
    helper: &[(String, String)],
) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = written
        .iter()
        .filter(|(name, _)| {
            !helper
                .iter()
                .any(|(helper_name, _)| helper_name.eq_ignore_ascii_case(name))
        })
        .cloned()
        .collect();
    merged.extend(helper.iter().cloned());
    merged.sort();
    merged
}

/// ヘッダーの中に `Authorization` があるか（あれば OAuth を使わない）。
fn has_authorization(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(AUTHORIZATION.as_str()))
}

/// Bearer を付けた依頼が追う転送の数の上限（reqwest の既定と同じ）。
const MAX_BEARER_REDIRECTS: usize = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// MCP サーバーとやり取りする HTTP。
/// - `plain`: Bearer を付けない依頼。前からどおり、reqwest の既定のまま転送を追います。
/// - `bearer`: Bearer を付けた依頼。設定の URL 向けのトークンを別のサイトに送らないよう、
///   はじめの依頼と同じ origin への転送だけを追います（`bearer_may_follow`）。
struct HttpClients {
    plain: reqwest::Client,
    bearer: reqwest::Client,
}

impl HttpClients {
    fn new() -> Result<Self, String> {
        let plain = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        let bearer = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() > MAX_BEARER_REDIRECTS {
                    return attempt.error("too many redirects");
                }
                let allowed = attempt
                    .previous()
                    .first()
                    .is_some_and(|first| bearer_may_follow(first, attempt.url()));
                if allowed {
                    attempt.follow()
                } else {
                    // 追わずに、転送の答えのまま返す（`check_status` が失敗にする）。
                    attempt.stop()
                }
            }))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { plain, bearer })
    }
}

/// Bearer を付けた依頼が、はじめの URL `from` から `to` への転送を追ってよいか。同じ origin のときだけです。
/// http から https へ上がる転送も追いません（reqwest はポートが変わると Authorization を消すので、上がった先で
/// 401 になり続ける）。そのときは `https_required` が「設定の URL を https に」と知らせます。
fn bearer_may_follow(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.origin() == to.origin()
}

/// MCP サーバーとのつながり。落とすと、起動したプロセスと読む仕事を止めます。
pub(crate) struct Client {
    inner: Arc<Inner>,
    _child: Option<(Child, ProcessGroupGuard)>,
    /// つないだ時刻（続けて終了したかを見る）。
    started: Instant,
}

impl Drop for Client {
    fn drop(&mut self) {
        for task in lock(&self.inner.tasks).drain(..) {
            task.abort();
        }
    }
}

impl Client {
    /// サーバーを起動するかつなぎ、初めのやり取り（initialize）を済ませます。
    /// `asker` があれば、サーバーからの質問（elicitation）を受けて人に聞きます。
    pub(crate) async fn start(
        config: &ServerConfig,
        workspace: &Path,
        asker: Option<Asker>,
        options: StartOptions,
    ) -> Result<Self, StartError> {
        let StartOptions {
            limits,
            timeouts,
            roots,
            outputs,
        } = options;
        let pending: Pending = Arc::default();
        let mut auth = config.oauth().and_then(|(url, _)| Credentials::new(url));
        // 送るヘッダー。`headersHelper` があれば、つなぐたびに動かし（ためない）、その出力を設定の `headers` に重ねる。
        // 出力に `Authorization` があれば、OAuth を使わない（Claude Code と同じ）。
        let mut helper_link = None;
        let sent_headers = match &config.transport {
            Transport::Stdio { .. } => Vec::new(),
            Transport::Http {
                url,
                headers,
                headers_helper,
                ..
            }
            | Transport::Sse {
                url,
                headers,
                headers_helper,
                ..
            } => match headers_helper {
                None => headers.clone(),
                Some(helper) => {
                    let produced =
                        run_headers_helper(helper, &config.name, url, HEADERS_HELPER_TIMEOUT)
                            .await?;
                    if has_authorization(&produced) {
                        auth = None;
                    }
                    helper_link = Some(HelperLink {
                        helper: helper.clone(),
                        server: config.name.clone(),
                        url: url.clone(),
                        written: headers.clone(),
                    });
                    merge_headers(headers, &produced)
                }
            },
        };
        let client = match &config.transport {
            Transport::Stdio { command, args, env } => {
                let mut line = vec![shell_quote(command)];
                line.extend(args.iter().map(|arg| shell_quote(arg)));
                // ログインシェルの PATH（Homebrew や npx など）で探すため、シェルから exec する。
                let mut process = mcp_shell(&format!("exec {}", line.join(" ")));
                process
                    .current_dir(workspace)
                    .envs(env.iter().map(|(key, value)| (key, value)))
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                let mut child = process
                    .spawn()
                    .map_err(|error| format!("起動できません: {error}"))?;
                let group = ProcessGroupGuard::new(&child, process.as_std().get_program());
                let stdin = child.stdin.take().ok_or("標準入力を開けません")?;
                let stdout = child.stdout.take().ok_or("標準出力を開けません")?;
                let inner = Inner::new(
                    Link::Stdio(tokio::sync::Mutex::new(stdin)),
                    pending,
                    asker.clone(),
                );
                let reader = inner.clone();
                inner.keep(tokio::spawn(async move {
                    let mut stdout = BufReader::new(stdout);
                    let mut line = Vec::new();
                    // UTF-8 でない行が混ざっても、続きを読む。
                    while let Ok(1..) = stdout.read_until(b'\n', &mut line).await {
                        reader.dispatch_text(&String::from_utf8_lossy(&line));
                        line.clear();
                    }
                    reader.close();
                }));
                Self {
                    inner,
                    _child: Some((child, group)),
                    started: Instant::now(),
                }
            }
            Transport::Http { url, .. } => Self {
                inner: Inner::new(
                    Link::Http {
                        http: HttpClients::new()?,
                        url: url.clone(),
                        headers: Mutex::new(header_map(&sent_headers)?),
                        session: Mutex::default(),
                        protocol: Mutex::default(),
                        auth,
                    },
                    pending,
                    asker.clone(),
                ),
                _child: None,
                started: Instant::now(),
            },
            Transport::Sse { url, .. } => {
                Self::open_sse(
                    url,
                    header_map(&sent_headers)?,
                    auth,
                    pending,
                    asker.clone(),
                    timeouts.startup,
                )
                .await?
            }
        };
        // 触ってよいフォルダ（無ければ作業フォルダ）を、手元のサーバー（stdio）にだけ答える。Claude Code がリモートの
        // サーバーにも答えるかは、公式の文書で確かめられなかったので、手元のフォルダの場所を外へ出さない側に倒す。
        let local = matches!(config.transport, Transport::Stdio { .. });
        if local {
            let roots = if roots.is_empty() {
                vec![workspace.to_path_buf()]
            } else {
                roots
            };
            *lock(&client.inner.roots) =
                Some(roots.iter().filter_map(|root| root_entry(root)).collect());
        }
        *lock(&client.inner.timeouts) = timeouts;
        *lock(&client.inner.outputs) = outputs;
        *lock(&client.inner.helper) = helper_link;
        // `headersHelper` の出力は設定に無いので、ここで覚える。
        client.remember_headers(&sent_headers);
        let mut capabilities = json!({});
        if local {
            // 足したフォルダが変わったら、`notifications/roots/list_changed` で知らせる（`Client::set_roots`）。
            capabilities["roots"] = json!({ "listChanged": true });
        }
        if asker.is_some() {
            capabilities["elicitation"] = json!({ "form": {}, "url": {} });
        }
        *lock(&client.inner.capabilities) = capabilities;
        match client.initialize(timeouts.startup).await {
            Ok(()) => {}
            Err(error) => {
                let challenge = lock(&client.inner.unauthorized).take();
                let blocked = lock(&client.inner.blocked).take();
                return Err(match (challenge, blocked) {
                    (Some(challenge), _) => StartError::NeedsLogin(challenge),
                    (None, Some(blocked)) => StartError::Auth(blocked),
                    (None, None) => StartError::Failed(error),
                });
            }
        };
        // Streamable HTTP では、依頼が無いときのサーバーからの知らせ（list_changed など）を受ける GET の流れを開く。
        if matches!(client.inner.link, Link::Http { .. }) {
            client.inner.start_listening(limits);
        }
        Ok(client)
    }

    /// 初めのやり取り（initialize と、済んだ知らせ）をします。Streamable HTTP では、取り決めた版を覚えます。
    async fn initialize(&self, startup: Duration) -> Result<(), String> {
        let capabilities = lock(&self.inner.capabilities).clone();
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": capabilities,
                    "clientInfo": { "name": "tanacode-ex", "version": env!("CARGO_PKG_VERSION") },
                }),
                startup,
            )
            .await?;
        // 済んだ知らせから新しいセッションを使う。知らせまで終わらなければ、前のセッションに戻す（次の依頼がまた 404 を受けて
        // やり直せる）。
        let mut swap = None;
        if let Link::Http {
            session, protocol, ..
        } = &self.inner.link
        {
            let version = result["protocolVersion"]
                .as_str()
                .unwrap_or(PROTOCOL_VERSION);
            let id = lock(&self.inner.offered_session).take();
            swap = Some(SessionSwap {
                before: Some((
                    std::mem::replace(&mut *lock(session), id),
                    lock(protocol).replace(version.to_owned()),
                )),
                session,
                protocol,
            });
        }
        // サーバーのできること（resources を出すか など）を覚える。
        *lock(&self.inner.server_capabilities) = result["capabilities"].clone();
        self.notify("notifications/initialized").await?;
        if let Some(swap) = &mut swap {
            swap.before = None;
        }
        Ok(())
    }

    /// サーバーが resources を出すか（initialize の答えの `capabilities.resources`）。
    pub(crate) fn offers_resources(&self) -> bool {
        lock(&self.inner.server_capabilities)["resources"].is_object()
    }

    /// サーバーが prompts を出すか（initialize の答えの `capabilities.prompts`）。
    fn offers_prompts(&self) -> bool {
        lock(&self.inner.server_capabilities)["prompts"].is_object()
    }

    /// サーバーの prompts の一覧を、ページを追って取ります（`prompts/list`）。出さないサーバーは空。
    /// `MAX_LIST_PAGES` で打ち切ったときは、ログに残します。
    async fn list_prompts(&self) -> Result<Vec<Value>, String> {
        if !self.offers_prompts() {
            return Ok(Vec::new());
        }
        let listed = self.list_paged(ListKind::Prompts).await?;
        if listed.truncated {
            eprintln!(
                "MCP サーバーの prompts の一覧が {MAX_LIST_PAGES} ページを超えたため、途中で打ち切りました（{} 件）",
                listed.items.len()
            );
        }
        Ok(listed.items)
    }

    fn prompts_seq(&self) -> u64 {
        self.inner.prompts_seq.load(Ordering::Relaxed)
    }

    fn resources_seq(&self) -> u64 {
        self.inner.resources_seq.load(Ordering::Relaxed)
    }

    /// 入力欄の `@` の候補にする resources（`resources/list`。出さないサーバーは空。MCP Apps の画面の resource は除く）。
    async fn list_resource_entries(&self) -> Result<Vec<Value>, String> {
        if !self.offers_resources() {
            return Ok(Vec::new());
        }
        let mut listed = self.list_resources().await?;
        listed.items.retain(|resource| !is_ui_resource(resource));
        Ok(listed.items)
    }

    /// prompt を取り（`prompts/get`）、依頼の文と画像にします。時間の上限と `headersHelper` のやり直しはツールの
    /// 呼び出しと同じです（`answer_with_helper`）。
    pub(crate) async fn get_prompt(
        &self,
        name: &str,
        arguments: &serde_json::Map<String, Value>,
        place: PromptPlace,
    ) -> Result<PromptText, String> {
        let result = self
            .answer_with_helper(
                "prompts/get",
                json!({ "name": name, "arguments": arguments }),
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
        tokio::task::spawn_blocking(move || prompt_text(&result, &place))
            .await
            .map_err(|error| error.to_string())
    }

    /// サーバーの resources の一覧を、ページを追って取ります（`resources/list`）。`MAX_LIST_PAGES` で打ち切ったかも
    /// 返します（モデルに「途中まで」と知らせる）。
    pub(crate) async fn list_resources(&self) -> Result<Listed, String> {
        self.list_paged(ListKind::Resources).await
    }

    /// resource を読み（`resources/read`）、モデルに返す形にします。ツールの結果と同じく、画像は添え、長い文は全部を
    /// ファイルに置いて頭を返します（`tool_output`）。画像でないバイナリは、種類と大きさだけを書きます。時間の上限と、
    /// `headersHelper` の 401・403 のやり直しは、ツールの呼び出しと同じです（`answer_with_helper`）。
    pub(crate) async fn read_resource(&self, uri: &str) -> ToolResult {
        let answer = self
            .answer_with_helper("resources/read", json!({ "uri": uri }), None)
            .await
            .map(|result| json!({ "content": resource_content(&result) }));
        self.tool_result(answer).await
    }

    /// `headersHelper` を動かし直し、ヘッダーを入れ直して、つなぎ直します（Streamable HTTP は
    /// initialize からやり直す。旧来の SSE は、開いている流れのまま、ヘッダーだけを入れ直す）。
    /// `headersHelper` を使わないつながりなら `false`。
    async fn reconnect_with_helper(&self) -> Result<bool, String> {
        let Some((helper, server, url, written)) = lock(&self.inner.helper).as_ref().map(|link| {
            (
                link.helper.clone(),
                link.server.clone(),
                link.url.clone(),
                link.written.clone(),
            )
        }) else {
            return Ok(false);
        };
        let produced = run_headers_helper(&helper, &server, &url, HEADERS_HELPER_TIMEOUT).await?;
        self.remember_headers(&produced);
        let headers = header_map(&merge_headers(&written, &produced))?;
        match &self.inner.link {
            Link::Http { headers: sent, .. } => {
                *lock(sent) = headers;
                let _renewing = self.inner.renewing.lock().await;
                let startup = lock(&self.inner.timeouts).startup;
                self.initialize(startup).await?;
            }
            Link::Sse { headers: sent, .. } => *lock(sent) = headers,
            Link::Stdio(_) => return Ok(false),
        }
        Ok(true)
    }

    /// 答えを受け取れなくなったか。
    fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// 切れたセッション `lost` の代わりを、initialize からやり直して作ります。待つ間にほかの依頼が作り直していたら、
    /// それを使います。
    async fn renew_session(&self, lost: &str) -> Result<(), String> {
        let _renewing = self.inner.renewing.lock().await;
        let Link::Http { session, .. } = &self.inner.link else {
            return Ok(());
        };
        if lock(session).as_deref() != Some(lost) {
            return Ok(());
        }
        let startup = lock(&self.inner.timeouts).startup;
        self.initialize(startup).await?;
        // 再起動で一覧が変わったかもしれないので、次のモデルへの依頼の前に取り直す。
        for seq in [
            &self.inner.tools_seq,
            &self.inner.prompts_seq,
            &self.inner.resources_seq,
        ] {
            seq.fetch_add(1, Ordering::Relaxed);
        }
        let limits = lock(&self.inner.listener)
            .as_ref()
            .map(|(_, limits)| *limits);
        if let Some(limits) = limits {
            self.inner.start_listening(limits);
        }
        Ok(())
    }

    /// 送るヘッダーの秘密らしい値を、うまくいかなかった文から伏せる物に足します。
    fn remember_headers(&self, headers: &[(String, String)]) {
        let mut masker = crate::masking::Masker::default();
        masker.env(headers);
        lock(&self.inner.known).add(masker.hidden());
    }

    /// 設定で分かっている値を、うまくいかなかった文から伏せる物に足します。
    fn remember_values(&self, known: KnownValues) {
        let mut own = lock(&self.inner.known);
        own.values.extend(known.values);
        own.oauth_url = known.oauth_url;
    }

    /// うまくいかなかった文の、サーバーに渡した値を伏せます。
    fn hide_values(&self, text: &str) -> String {
        let known = lock(&self.inner.known).clone();
        known.hide(text)
    }

    /// 旧来の SSE を開き、POST の宛先（`endpoint`）が届くのを待ちます。
    async fn open_sse(
        url: &str,
        headers: HeaderMap,
        auth: Option<Credentials>,
        pending: Pending,
        asker: Option<Asker>,
        startup: Duration,
    ) -> Result<Self, StartError> {
        let http = HttpClients::new()?;
        let build = |client: &reqwest::Client| {
            client
                .get(url)
                .headers(headers.clone())
                .header("accept", "text/event-stream")
        };
        let response = match send_authorized(&http, &auth, build).await? {
            Sent::Response(response) => response,
            Sent::NeedsLogin(challenge) => return Err(StartError::NeedsLogin(challenge)),
            Sent::Blocked(error) => return Err(StartError::Auth(error)),
        };
        let response = check_status(response).await?;
        let base = response.url().clone();
        let (endpoint_tx, endpoint_rx) = oneshot::channel::<String>();
        // 宛先が届くまでは、つながりの中身が決まらないので、届いた知らせは一度ここに通す。
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let reader = tokio::spawn(async move {
            let mut endpoint_tx = Some(endpoint_tx);
            // 旧来の SSE は、大きな答えも受ける（上限なし）。
            read_events(response, None, |event, data| {
                if event == "endpoint" {
                    if let Some(tx) = endpoint_tx.take() {
                        let _ = tx.send(data);
                    }
                } else {
                    let _ = event_tx.send(data);
                }
            })
            .await;
        });
        let endpoint = match tokio::time::timeout(startup, endpoint_rx).await {
            Ok(Ok(endpoint)) => endpoint,
            _ => {
                reader.abort();
                return Err("MCP サーバーが送信先（endpoint）を通知しませんでした".into());
            }
        };
        let endpoint = base
            .join(endpoint.trim())
            .map_err(|error| format!("送信先を読み取れません: {error}"))?;
        if let Err(error) = check_endpoint(url, &base, &endpoint, auth.is_some()) {
            reader.abort();
            return Err(error);
        }
        let inner = Inner::new(
            Link::Sse {
                http,
                headers: Mutex::new(headers),
                endpoint: endpoint.to_string(),
                auth,
            },
            pending,
            asker,
        );
        inner.keep(reader);
        let dispatcher = inner.clone();
        inner.keep(tokio::spawn(async move {
            while let Some(data) = event_rx.recv().await {
                dispatcher.dispatch_text(&data);
            }
            dispatcher.close();
        }));
        Ok(Self {
            inner,
            _child: None,
            started: Instant::now(),
        })
    }

    /// サーバーのツールを、ページを追ってすべて取ります。
    /// `MAX_LIST_PAGES` で打ち切ったときは、ログに残します（取れたところまでを使う）。
    pub(crate) async fn list_tools(&self) -> Result<Vec<Value>, String> {
        let listed = self.list_paged(ListKind::Tools).await?;
        if listed.truncated {
            eprintln!(
                "MCP サーバーのツールの一覧が {MAX_LIST_PAGES} ページを超えたため、途中で打ち切りました（{} 件）",
                listed.items.len()
            );
        }
        Ok(listed.items)
    }

    /// 一覧（`tools/list`・`resources/list`）を、ページを追って取ります（`nextCursor`）。名前（`ListKind::key`）が
    /// 文字列でない物は落とします。前に見た cursor がまた来たときと、`MAX_LIST_PAGES` ページを取ったときは、そこまでで
    /// 終えます（cursor が回るサーバーでも止まる）。ページの数で打ち切ったら `Listed::truncated`。
    async fn list_paged(&self, kind: ListKind) -> Result<Listed, String> {
        let (method, field, key) = kind.parts();
        let mut items = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let result = self.request(method, params, LIST_TIMEOUT).await?;
            if let Some(page) = result[field].as_array() {
                items.extend(page.iter().filter(|item| item[key].is_string()).cloned());
            }
            match result["nextCursor"].as_str() {
                Some(next) if !next.is_empty() && seen.insert(next.to_owned()) => {
                    cursor = Some(next.to_owned());
                }
                _ => {
                    return Ok(Listed {
                        items,
                        truncated: false,
                    });
                }
            }
        }
        // まだ続きがあるのに、ページの数の上限に届いた。
        Ok(Listed {
            items,
            truncated: true,
        })
    }

    /// 触ってよいフォルダを入れ直します。`roots/list` に答えるサーバー（手元の stdio）で、答えが変わったなら、
    /// `notifications/roots/list_changed` を知らせます（サーバーは `roots/list` を聞き直す）。
    fn set_roots(&self, roots: &[PathBuf]) {
        let entries: Vec<Value> = roots.iter().filter_map(|root| root_entry(root)).collect();
        {
            let mut current = lock(&self.inner.roots);
            match current.as_mut() {
                Some(current) if *current != entries => *current = entries,
                _ => return,
            }
        }
        // 知らせは、答えの送り手（1 つの送り手が順に送る）に並べる。
        self.inner
            .reply_or_drop(json!({ "jsonrpc": "2.0", "method": ROOTS_LIST_CHANGED }));
    }

    /// ツールの一覧が変わった知らせの番号（届くたびに 1 増えます。0 なら届いていない）。
    fn tools_seq(&self) -> u64 {
        self.inner.tools_seq.load(Ordering::Relaxed)
    }

    /// つないだあとに、ログインが要る（401、更新もできない）か、スコープが足りない（403）と分かったら、
    /// その `WWW-Authenticate` を取り出します（1 回だけ）。
    fn take_login_needed(&self) -> Option<Option<String>> {
        lock(&self.inner.unauthorized).take()
    }

    /// ツールを実行し、結果をモデルに返す形にします。
    #[cfg(test)]
    pub(crate) async fn call_tool(&self, name: &str, arguments: &Value) -> ToolResult {
        self.call_tool_with_progress(name, arguments, &|_| {}).await
    }

    /// ツールを実行し、結果をモデルに返す形にします。進み具合の知らせ（`notifications/progress`）が届くたびに
    /// `on_progress` を呼び、無応答の時計を戻します。全体の上限（`ServerTimeouts::tool`）は、進み具合が届いても
    /// 延ばしません。上限で止めたときと、この呼び出し（future）を落としたとき（人が止めた）は、サーバーに取り消しを
    /// 知らせます。
    pub(crate) async fn call_tool_with_progress(
        &self,
        name: &str,
        arguments: &Value,
        on_progress: &(dyn Fn(&Progress) + Send + Sync),
    ) -> ToolResult {
        let answer = self.call_answer(name, arguments, on_progress).await;
        self.tool_result(answer).await
    }

    /// ツールを呼び、サーバーの答え（`result`）か、うまくいかなかった訳を返します（`call_tool_with_progress` の中身）。
    async fn call_answer(
        &self,
        name: &str,
        arguments: &Value,
        on_progress: &(dyn Fn(&Progress) + Send + Sync),
    ) -> Result<Value, CallError> {
        let arguments = if arguments.is_object() {
            arguments.clone()
        } else {
            json!({})
        };
        self.answer_with_helper(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            Some(on_progress),
        )
        .await
    }

    /// ツールの呼び出しと resource を読む頼みの共通の中身です。時間の上限はツールの呼び出しと同じ（全体の上限と
    /// 無応答の時計）で、`headersHelper` の 401・403 のやり直しもここで行います。
    async fn answer_with_helper(
        &self,
        method: &str,
        params: Value,
        on_progress: Option<&(dyn Fn(&Progress) + Send + Sync)>,
    ) -> Result<Value, CallError> {
        let call = || {
            let timeouts = *lock(&self.inner.timeouts);
            self.request_with(
                method,
                params.clone(),
                RequestWait {
                    timeout: timeouts.tool,
                    idle: timeouts.idle,
                    progress: on_progress,
                },
            )
        };
        let mut answer = call().await;
        // `headersHelper` を使うつながりで、この呼び出しが 401・403 で断られたなら、動かし直してつなぎ直し、1 回だけ
        // やり直す（Claude Code と同じ）。判定は、この呼び出しの誤りの種類だけで行う（ほかの依頼の断りでは、やり直さない）。
        if answer.as_ref().is_err_and(CallError::rejected) && lock(&self.inner.helper).is_some() {
            match self.reconnect_with_helper().await {
                Ok(true) => {
                    // やり直しの答えで決める（やり直しも断られたら、また入る）。
                    lock(&self.inner.unauthorized).take();
                    answer = call().await;
                }
                Ok(false) => {}
                Err(error) => answer = Err(CallError::Helper(error)),
            }
        }
        answer
    }

    /// 呼び出しの答えを、モデルに返す形にします。
    async fn tool_result(&self, answer: Result<Value, CallError>) -> ToolResult {
        match answer {
            Ok(result) => {
                let place = OutputPlace {
                    dir: crate::read_media::media_dir(),
                    max_tokens: output_token_limit(),
                    owner: lock(&self.inner.outputs).clone(),
                };
                let mut shaped = shaped_output(result, place).await;
                // うまくいった結果は変えない（ファイルの中身などを崩すと、モデルが誤って直す）。
                if shaped.is_error {
                    shaped.content = self.hide_values(&shaped.content);
                }
                shaped
            }
            Err(error) => ToolResult::error(error.to_string()),
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.request_with(
            method,
            params,
            RequestWait {
                timeout,
                idle: None,
                progress: None,
            },
        )
        .await
        .map_err(|error| error.to_string())
    }

    /// 依頼を送り、答えを待ちます（[`Client::request_unhidden`]）。うまくいかなかった訳にはサーバーが返した字が入るので、
    /// どの依頼でも、ここでサーバーに渡した値を伏せます。セッションが切れていたら、作り直して 1 回だけやり直します
    /// （404 で断られた依頼は実行されていないので、ツールの呼び出しも送り直せる）。
    async fn request_with(
        &self,
        method: &str,
        params: Value,
        wait: RequestWait<'_>,
    ) -> Result<Value, CallError> {
        let mut answer = self.request_unhidden(method, params.clone(), wait).await;
        if let Err(CallError::SessionLost { session }) = &answer {
            // initialize もここを通るので、型が入れ子にならないよう箱に入れる。
            answer = match Box::pin(self.renew_session(session)).await {
                Ok(()) => self.request_unhidden(method, params, wait).await,
                Err(error) => Err(CallError::Send(error)),
            };
        }
        answer.map_err(|error| match error {
            CallError::Send(text) => CallError::Send(self.hide_values(&text)),
            CallError::Rejected { status, detail } => CallError::Rejected {
                status,
                detail: self.hide_values(&detail),
            },
            CallError::Server(text) => CallError::Server(self.hide_values(&text)),
            CallError::Helper(text) => CallError::Helper(self.hide_values(&text)),
            CallError::SessionLost { .. }
            | CallError::Exited
            | CallError::TimedOut(_)
            | CallError::Idle(_) => error,
        })
    }

    /// 依頼を送り、答えを待ちます（`wait` の上限まで）。答えを待つ間に止めた（上限・無応答の時計・この future を
    /// 落とした）ときは、サーバーに取り消しを知らせます（`Outstanding`）。
    async fn request_unhidden(
        &self,
        method: &str,
        mut params: Value,
        wait: RequestWait<'_>,
    ) -> Result<Value, CallError> {
        let inner = &self.inner;
        let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = oneshot::channel();
        lock(&inner.pending).insert(id, tx);
        let mut progress_rx = None;
        if wait.progress.is_some() && params.is_object() {
            let (progress_tx, receiver) = tokio::sync::mpsc::unbounded_channel();
            lock(&inner.progress).insert(id, progress_tx);
            // 進み具合の知らせを頼む（印は依頼の番号。MCP の仕様では、依頼ごとに違う値にする）。
            params["_meta"] = json!({ "progressToken": id });
            progress_rx = Some(receiver);
        }
        let mut outstanding = Outstanding {
            inner: inner.clone(),
            id,
            // initialize は取り消さない（MCP の仕様）。
            cancellable: method != "initialize",
            armed: false,
            stream: None,
            reason: CANCELLED_BY_USER,
        };
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let deadline = tokio::time::Instant::now() + wait.timeout;
        // サーバーから何か届いたら、無応答の時計を戻す（進み具合・ログの知らせ・ping・ほかの答え）。
        let mut activity = inner.activity.subscribe();
        // 送るのも、全体の上限で見る。送り始めたあと、答えを待たずに抜けたら、取り消しを知らせる（送れなかったと
        // 分かったら知らせない）。
        // 無応答の時計は、送り終えてから動かす。答えを JSON で返す Streamable HTTP のサーバーは、POST の
        // 答えが来るまで送り終わらないので、答えの流れ（SSE）が開いていない JSON の答えの待ちには、全体の上限だけを
        // 当てる（前の版より短く切らないため）。標準入出力と旧来の SSE は、すぐ送り終わる。
        let send = inner.send_tracked(&message);
        tokio::pin!(send);
        let mut sending = true;
        outstanding.armed = true;
        let mut idle_deadline: Option<tokio::time::Instant> = None;
        loop {
            let idle_passed = async {
                match idle_deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let next_progress = async {
                match progress_rx.as_mut() {
                    Some(receiver) => receiver.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                sent = &mut send, if sending => {
                    sending = false;
                    match sent {
                        Ok(stream) => {
                            outstanding.stream = stream;
                            idle_deadline = wait.idle.map(|idle| tokio::time::Instant::now() + idle);
                        }
                        Err(error) => {
                            outstanding.armed = false;
                            return Err(error);
                        }
                    }
                }
                answer = &mut rx => {
                    outstanding.armed = false;
                    return match answer {
                        Ok(Ok(result)) => Ok(result),
                        Ok(Err(error)) => Err(CallError::Server(error)),
                        Err(_) => Err(CallError::Exited),
                    };
                }
                () = tokio::time::sleep_until(deadline) => {
                    outstanding.reason = CANCELLED_BY_TIMEOUT;
                    return Err(CallError::TimedOut(wait.timeout));
                }
                () = idle_passed => {
                    outstanding.reason = CANCELLED_BY_TIMEOUT;
                    return Err(CallError::Idle(wait.idle.unwrap_or_default()));
                }
                Ok(()) = activity.changed() => {
                    if let (Some(idle), false) = (wait.idle, sending) {
                        idle_deadline = Some(tokio::time::Instant::now() + idle);
                    }
                }
                Some(progress) = next_progress => {
                    if let Some(on_progress) = wait.progress {
                        on_progress(&progress);
                    }
                }
            }
        }
    }

    async fn notify(&self, method: &str) -> Result<(), String> {
        self.inner
            .send(&json!({ "jsonrpc": "2.0", "method": method }))
            .await
            .map_err(|error| self.hide_values(&error))
    }
}

/// 新しいセッションへの入れ替え。`before` を残したまま落とすと（失敗した・途中で止めた）、前のセッションに戻します。
struct SessionSwap<'a> {
    session: &'a Mutex<Option<String>>,
    protocol: &'a Mutex<Option<String>>,
    /// 前のセッションの ID と、取り決めたバージョン。
    before: Option<(Option<String>, Option<String>)>,
}

impl Drop for SessionSwap<'_> {
    fn drop(&mut self) {
        if let Some((session, protocol)) = self.before.take() {
            *lock(self.session) = session;
            *lock(self.protocol) = protocol;
        }
    }
}

/// `headersHelper` を使うつながりの、動かし直しに要る物。
struct HelperLink {
    helper: HeadersHelper,
    server: String,
    url: String,
    /// 設定に書いた `headers`（動かし直した出力を、これに重ね直す）。
    written: Vec<(String, String)>,
}

/// 取り消しの知らせに添える訳（人が止めた・時間の上限で止めた）。
const CANCELLED_BY_USER: &str = "cancelled by the user";
const CANCELLED_BY_TIMEOUT: &str = "timed out";

/// 依頼がうまくいかなかった訳。やり直すかどうかは、この種類で決めます（文では判定しない）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CallError {
    /// 送れなかった・答えを読めなかった・歯止めで止めた（訳の文）。
    Send(String),
    /// サーバーが 401・403 で断った（状態の番号と、訳の文）。
    Rejected { status: u16, detail: String },
    /// サーバーが JSON-RPC の誤りで答えた（訳の文）。
    Server(String),
    /// Streamable HTTP のサーバーが、付けたセッションの ID を知らないと答えた（404）。
    SessionLost { session: String },
    /// 答える前にサーバーが終わった。
    Exited,
    /// 全体の上限まで答えなかった。
    TimedOut(Duration),
    /// 無応答の時計の長さ、何も届かなかった。
    Idle(Duration),
    /// `headersHelper` を動かし直せなかった（訳の文）。
    Helper(String),
}

impl CallError {
    /// 401・403 で断られたか（`headersHelper` を使うつながりは、動かし直して 1 回だけやり直す）。
    fn rejected(&self) -> bool {
        matches!(self, Self::Rejected { .. })
    }
}

impl From<String> for CallError {
    fn from(error: String) -> Self {
        Self::Send(error)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Send(text) | Self::Server(text) => f.write_str(text),
            Self::Rejected { status, detail } => {
                if detail.is_empty() {
                    write!(f, "MCP サーバーが {status} を返しました")
                } else {
                    f.write_str(detail)
                }
            }
            Self::SessionLost { .. } => {
                f.write_str("MCP サーバーがセッションを終了しました（404）")
            }
            Self::Exited => f.write_str("MCP サーバーが終了しました"),
            Self::TimedOut(timeout) => write!(
                f,
                "MCP サーバーが {} 秒以内に応答しませんでした",
                timeout.as_secs()
            ),
            Self::Idle(idle) => write!(
                f,
                "MCP サーバーが {} 秒間応答しませんでした",
                idle.as_secs()
            ),
            Self::Helper(text) => write!(f, "headersHelper で再接続できません: {text}"),
        }
    }
}

/// 依頼の待ち方。
#[derive(Clone, Copy)]
struct RequestWait<'a> {
    /// 全体の上限（進み具合が届いても延ばさない）。
    timeout: Duration,
    /// 無応答の時計（進み具合が届くたびに戻す）。`None` なら使わない。
    idle: Option<Duration>,
    /// 進み具合を受ける先。あれば、依頼に `progressToken` を付けて進み具合を頼む。
    progress: Option<&'a (dyn Fn(&Progress) + Send + Sync)>,
}

/// 答えを待っている依頼。落とすと、待ちの口を片付け、答えを待たずに抜けた（`armed`）なら取り消しを知らせます
/// （MCP の仕様の Cancellation）。
/// - どのつなぎ方でも `notifications/cancelled` を送る（標準入出力では仕様で MUST。Streamable HTTP でも、仕様は
///   「流れが切れても取り消しとみなさない。取り消すなら知らせを送る」としている）。
/// - Streamable HTTP で答えが SSE の流れで来ているなら、その流れも閉じる。
struct Outstanding {
    inner: Arc<Inner>,
    id: u64,
    cancellable: bool,
    armed: bool,
    stream: Option<tokio::task::AbortHandle>,
    reason: &'static str,
}

impl Drop for Outstanding {
    fn drop(&mut self) {
        lock(&self.inner.pending).remove(&self.id);
        lock(&self.inner.progress).remove(&self.id);
        if !(self.armed && self.cancellable) {
            return;
        }
        if let Some(stream) = self.stream.take() {
            stream.abort();
        }
        // 落とすときは待てないので、答えの送り手（1 つの送り手が順に送る）に並べる。並べきれなければ捨てて数える
        // （取り消しを受けなくても、サーバーの答えは、待つ依頼が無いので捨てられる）。
        self.inner.reply_or_drop(json!({
            "jsonrpc": "2.0",
            "method": CANCELLED,
            "params": { "requestId": self.id, "reason": self.reason },
        }));
    }
}

/// ツールの呼び出しの進み具合（`notifications/progress`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Progress {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

impl Progress {
    /// 知らせの `params` を読みます。`progress` が数でなければ `None`。
    fn parse(params: &Value) -> Option<Self> {
        Some(Self {
            progress: params["progress"].as_f64()?,
            total: params["total"].as_f64(),
            message: params["message"]
                .as_str()
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .map(str::to_owned),
        })
    }

    /// 画面のツールの行に出す文（`3/10 · 読んでいます` の形。数と記号だけなので、言葉は訳さない）。
    pub(crate) fn text(&self) -> String {
        let number = |value: f64| {
            if value.fract() == 0.0 && value.abs() < 1e15 {
                format!("{}", value as i64)
            } else {
                format!("{value}")
            }
        };
        let mut text = match self.total {
            Some(total) => format!("{}/{}", number(self.progress), number(total)),
            None => number(self.progress),
        };
        if let Some(message) = &self.message {
            text.push_str(" · ");
            text.push_str(&tools::truncate_chars(message, MAX_PROGRESS_MESSAGE_CHARS));
        }
        text
    }
}

/// ツールの行に出す、進み具合の文（`message`）の字の数の上限（サーバーが長い文を送り続けても、行を埋めない）。
const MAX_PROGRESS_MESSAGE_CHARS: usize = 200;

/// `roots/list` の 1 件（`file://` の URI と、フォルダの名前）。URI にできないパスは飛ばします。
fn root_entry(path: &Path) -> Option<Value> {
    let uri = reqwest::Url::from_directory_path(path).ok()?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Some(json!({ "uri": uri.as_str(), "name": name }))
}

/// 結果の画像と長い結果の置き場と、決め。
struct OutputPlace {
    /// 置くフォルダ（`read_media::media_dir`。テストでは一時フォルダ）。
    dir: PathBuf,
    /// 結果のトークンの上限（`MAX_MCP_OUTPUT_TOKENS`）。
    max_tokens: usize,
    /// 長い結果を置いたファイルを覚える持ち主（hub）。
    owner: Option<OutputOwner>,
}

/// サーバーの答え（tools/call の結果の形）を、`tool_output` でモデルに返す形にします。画像を縮めて置くのは重いので、
/// 裏のスレッドで行います（ツールの結果・resource の中身・resources の一覧が、この 1 か所を通る）。
async fn shaped_output(result: Value, place: OutputPlace) -> ToolResult {
    tokio::task::spawn_blocking(move || tool_output(&result, &place))
        .await
        .unwrap_or_else(|error| ToolResult::error(error.to_string()))
}

/// tools/call の結果を、モデルに返す形にします（Claude Code と同じく、画像は添え、長い結果は全部をファイルに置く）。
/// - 画像（PNG・JPEG・GIF・WebP）は結果に添えます（`attachment::MAX_IMAGES` 枚まで。大きければ縮める）。
/// - うまくいった結果の文が `MAX_MCP_OUTPUT_TOKENS`（トークンの見積もり）を超えたら、全部をファイルに置き、置いた印と
///   頭と、続きを読むツール（`mcp_read_output`）の使い方を返します（切り捨てない）。
fn tool_output(result: &Value, place: &OutputPlace) -> ToolResult {
    let max_tokens = place.max_tokens;
    let mut attachments = Vec::new();
    // 画像の場所には、本当に添えた物だけ「添えた」と書き、添えられなかった物はその訳を書く。
    let mut text = result_text(result, &mut |item| {
        if attachments.len() >= crate::attachment::MAX_IMAGES {
            return format!(
                "[image not attached: up to {} images per result]",
                crate::attachment::MAX_IMAGES
            );
        }
        match save_tool_image(item, &place.dir) {
            Ok(path) => {
                attachments.push(crate::attachment::Attached::new(
                    path,
                    crate::attachment::Role::Image,
                ));
                "[image attached]".to_owned()
            }
            Err(error) => format!("[image not attached: {error}]"),
        }
    });
    let is_error = result["isError"] == true;
    // 境目と頭の量は、`MAX_MCP_OUTPUT_TOKENS` のトークン（見積もり）だけで決める。うまくいった結果がそれを超えたら、
    // 全部をファイルに置き、置いた印と頭を返す（印は頭より前に置く。画面の記録などで後ろが切れても印が残る）。
    let over = crate::compact::estimate_text(&text) > max_tokens;
    if over {
        let chars = text.chars().count();
        let head = head_within_tokens(&text, max_tokens).to_owned();
        text = if is_error {
            // うまくいかなかった結果は置かず、頭だけを返す（Claude Code も置かない）。
            head
        } else {
            match crate::read_media::save_media_in(&place.dir, text.as_bytes(), OUTPUT_EXTENSION) {
                Ok(path) => {
                    if let Some(owner) = &place.owner {
                        remember_output(&path, owner);
                    }
                    format!(
                        "[The result was {chars} characters, over {max_tokens} tokens; only the beginning is shown. Read the rest with {} (path and offset in characters). {}\n{head}\n…",
                        crate::mcp_tools::READ_OUTPUT,
                        saved_marker(&path),
                    )
                }
                // 置けなければ、頭だけを返す。
                Err(_) => head,
            }
        };
    }
    let mut output = if result["isError"] == true {
        ToolResult::error(text)
    } else {
        ToolResult::ok(text)
    };
    for attached in attachments {
        output = output.with_attachment(attached);
    }
    output
}

/// 長い結果を置くファイルの拡張子（`mcp_read_output` は、置き場のこの拡張子のファイルだけを読む）。
pub(crate) const OUTPUT_EXTENSION: &str = "mcp.txt";
/// MCP の結果のトークンの上限を変える環境変数（Claude Code と同じ）。
const OUTPUT_TOKENS_VAR: &str = "MAX_MCP_OUTPUT_TOKENS";
/// MCP の結果のトークンの上限の既定（Claude Code と同じ）。
const DEFAULT_OUTPUT_TOKENS: usize = 25_000;

/// 長い結果を置いたファイルの持ち主（hub。そのエージェントの会話）。`mcp_read_output` は、持ち主が置いた物だけを読む。
pub(crate) type OutputOwner = Arc<Mutex<HashSet<PathBuf>>>;

/// `text` の頭のうち、トークン（`compact::estimate_text` と同じ見積もり）が `max_tokens` に収まるところまで。
pub(crate) fn head_within_tokens(text: &str, max_tokens: usize) -> &str {
    let (mut ascii, mut other) = (0usize, 0usize);
    for (at, c) in text.char_indices() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
        if ascii.div_ceil(4) + other > max_tokens {
            return &text[..at];
        }
    }
    text
}

/// 長い結果を置いたときに、結果の文に書く印の頭（`Saved at: <パス> ]`）。
const SAVED_AT: &str = "Saved at: ";

/// 置いたファイル `path` を指す印（結果の文に書き、開き直したあとはこれで自分の物か見分ける）。パスのすぐ後ろには
/// 文の `.` を置かない（片付けが名前を読むため）。
fn saved_marker(path: &Path) -> String {
    format!("{SAVED_AT}{} ]", path.display())
}

/// エージェント `agent` の保存した会話（データベース `db`）の、ツールの結果の行に、置き場 `dir` の中のファイル
/// `file`（正規化済み）を置いた印があるか。人やほかのエージェントの文、ツールの引数に書かれた字では当てません
/// （`db::visit_agent_tool_results` は結果の行だけを渡し、印は置いたときに tanacode-ex が書く形だけを見る）。
/// 読めなければ `false`（読ませない側に倒す）。
pub(crate) fn saved_by_agent(db: &Path, agent: &str, dir: &Path, file: &Path) -> bool {
    let Some(name) = file.file_name() else {
        return false;
    };
    // 結果の文には、置いたときの（正規化する前の）置き場のパスで書いてある。
    let marker = saved_marker(&dir.join(name));
    let escaped = serde_json::to_string(&marker).unwrap_or_default();
    let marker_in_json = escaped.trim_matches('"').to_owned();
    let mut found = false;
    let visited = crate::db::visit_agent_tool_results(db, agent, |text| {
        found |= text.contains(&marker_in_json);
    });
    visited.is_ok() && found
}

fn remember_output(path: &Path, owner: &OutputOwner) {
    // 読むときに正規化したパスと比べるので、ここでも正規化して覚える。
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    lock(owner).insert(path);
}

/// 結果のトークンの上限（呼ぶたびに今の値を読む。読めない値なら既定。知らせは設定を読むときに出す）。
pub(crate) fn output_token_limit() -> usize {
    parse_output_tokens(std::env::var(OUTPUT_TOKENS_VAR).ok().as_deref())
        .unwrap_or(DEFAULT_OUTPUT_TOKENS)
}

/// `MAX_MCP_OUTPUT_TOKENS` の値を読みます。無ければ `Ok(既定)`、正の整数でなければ `Err`。
fn parse_output_tokens(text: Option<&str>) -> Result<usize, ()> {
    match text {
        None => Ok(DEFAULT_OUTPUT_TOKENS),
        Some(text) => text
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|tokens| *tokens > 0)
            .ok_or(()),
    }
}

/// 結果の画像（`{type: "image", data: base64, mimeType}`）を、添えられる大きさにして置きます。
fn save_tool_image(item: &Value, dir: &Path) -> Result<PathBuf, String> {
    use base64::Engine;
    let extension = match item["mimeType"].as_str().unwrap_or_default() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        other => return Err(format!("unsupported image type {other}")),
    };
    let data = item["data"].as_str().unwrap_or_default();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|error| format!("bad base64: {error}"))?;
    crate::read_media::save_image_in(dir, &bytes, extension)
}

/// tools/call の結果の中身を、モデルに返す文字列にします。画像の場所には、`image` が返す字を入れます
/// （`tool_output` が添えて、添えたか・添えられなかった訳を返す）。
fn result_text(result: &Value, image: &mut dyn FnMut(&Value) -> String) -> String {
    let mut parts = Vec::new();
    for item in result["content"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("text") => parts.push(item["text"].as_str().unwrap_or_default().to_owned()),
            Some("image") => parts.push(image(item)),
            Some("resource") => {
                let resource = &item["resource"];
                match resource["text"].as_str() {
                    Some(text) => parts.push(text.to_owned()),
                    None => parts.push(format!(
                        "[resource: {}]",
                        resource["uri"].as_str().unwrap_or_default()
                    )),
                }
            }
            Some("resource_link") => parts.push(format!(
                "[resource: {}]",
                item["uri"].as_str().unwrap_or_default()
            )),
            Some(other) => parts.push(format!("[{other}]")),
            None => {}
        }
    }
    if parts.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        parts.push(structured.to_string());
    }
    parts.join("\n")
}

/// `resources/read` の答え（`contents`）を、tools/call の結果の中身の形（`content`）にします（`tool_output` で、
/// 画像を添え、長い文を置くため）。文はそのまま、画像のバイナリは画像に、ほかのバイナリは種類と大きさの印にします。
fn resource_content(result: &Value) -> Vec<Value> {
    let mut content = Vec::new();
    for item in result["contents"].as_array().into_iter().flatten() {
        let uri = item["uri"].as_str().unwrap_or_default();
        let mime = item["mimeType"].as_str().unwrap_or_default();
        if let Some(text) = item["text"].as_str() {
            content.push(json!({ "type": "text", "text": text }));
        } else if let Some(blob) = item["blob"].as_str() {
            if mime.starts_with("image/") {
                content.push(json!({ "type": "image", "data": blob, "mimeType": mime }));
            } else {
                // base64 の長さから、元の大きさの見当を出す（中身は渡さない）。
                let bytes = blob.trim().len() / 4 * 3;
                content.push(json!({
                    "type": "text",
                    "text": format!("[binary resource {uri} ({mime}, about {bytes} bytes) is not shown]"),
                }));
            }
        }
    }
    content
}

/// サーバーの resources の一覧を見るツール（Claude Code の ListMcpResourcesTool と同じ役目）。
pub(crate) const LIST_RESOURCES_TOOL: &str = "mcp_list_resources";
/// サーバーの resource を読むツール（Claude Code の ReadMcpResourceTool と同じ役目）。
pub(crate) const READ_RESOURCE_TOOL: &str = "mcp_read_resource";
/// 一覧の、resource の説明の字の上限（一覧が長くなりすぎないように）。
const MAX_RESOURCE_DESCRIPTION_CHARS: usize = 300;
/// 入力欄の `/` の候補に出す、prompt の説明の字の上限（候補の 1 行に収まる見当。画面は、はみ出た分を「…」にする）。
const MAX_PROMPT_DESCRIPTION_CHARS: usize = 200;

/// resources のツールの定義（resources を出すサーバーがあるときだけ渡す）。
pub(crate) fn resource_definitions(servers: &[String]) -> Vec<Value> {
    let servers = servers.join(", ");
    vec![
        json!({
            "type": "function",
            "function": {
                "name": LIST_RESOURCES_TOOL,
                "description": format!("List the resources (files, records, documents and the like) that MCP servers offer. Servers with resources: {servers}. Read one with {READ_RESOURCE_TOOL}."),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "server": {"type": "string", "description": "Only this server (optional)."},
                    },
                },
            },
        }),
        json!({
            "type": "function",
            "function": {
                "name": READ_RESOURCE_TOOL,
                "description": "Read a resource of an MCP server by its URI (from mcp_list_resources). It may need permission first, like an MCP tool. Images are attached; a long text is saved and its beginning is shown.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "server": {"type": "string", "description": "Server name."},
                        "uri": {"type": "string", "description": "URI of the resource."},
                    },
                    "required": ["server", "uri"],
                },
            },
        }),
    ]
}

/// MCP サーバーの prompt（入力欄の `/mcp__サーバー__プロンプト` で呼ぶ。Claude Code と同じ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpPrompt {
    pub server: String,
    /// サーバーが宣言した名前（`prompts/get` に渡す）。
    pub name: String,
    /// 打つ名前（`/` の後ろ。`prompt_command`）。
    pub command: String,
    pub description: String,
    /// 宣言の順の引数（打った語を、この順に当てる）。
    pub arguments: Vec<PromptArgument>,
}

/// prompt の引数の宣言。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PromptArgument {
    pub name: String,
    pub description: String,
    pub required: bool,
}

/// 入力欄の `/mcp__サーバー__プロンプト 引数` で呼んだ prompt（依頼と一緒に Runtime へ渡し、`prompts/get` で取る）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InvokedPrompt {
    pub server: String,
    pub name: String,
    pub arguments: serde_json::Map<String, Value>,
}

/// 入力欄で呼んだ prompt。候補にあった物（`Known`）と、まだつないでいないので名前で打っただけの物（`Typed`。Runtime が
/// つないでから、打つ名前で探して引数を当てる）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PromptCall {
    Known(InvokedPrompt),
    Typed {
        /// 打った名前（`mcp__サーバー__プロンプト`）。
        command: String,
        /// 名前の後ろに打った文。
        args: String,
    },
}

impl PromptCall {
    /// 打つ名前（知らせの文に使う）。
    pub(crate) fn command(&self) -> String {
        match self {
            Self::Known(invoked) => prompt_command(&invoked.server, &invoked.name),
            Self::Typed { command, .. } => command.clone(),
        }
    }

    /// つないだサーバーの prompts（`prompts`）から、呼ぶ物を決めます（打った文を、宣言の順の引数に当てる）。
    pub(crate) fn resolve(self, prompts: &[McpPrompt]) -> Result<InvokedPrompt, ResolveError> {
        match self {
            Self::Known(invoked) => Ok(invoked),
            Self::Typed { command, args } => {
                let prompt = prompts
                    .iter()
                    .find(|prompt| prompt.command == command)
                    .ok_or(ResolveError::NotFound(command))?;
                let arguments =
                    prompt_arguments(prompt, &args).map_err(|missing| ResolveError::Missing {
                        command: prompt.command.clone(),
                        missing,
                    })?;
                Ok(InvokedPrompt {
                    server: prompt.server.clone(),
                    name: prompt.name.clone(),
                    arguments,
                })
            }
        }
    }

    /// 受け箱に積むときの形。
    pub(crate) fn to_value(&self) -> Value {
        match self {
            Self::Known(prompt) => json!({
                "server": prompt.server,
                "name": prompt.name,
                "arguments": prompt.arguments,
            }),
            Self::Typed { command, args } => json!({ "command": command, "args": args }),
        }
    }

    /// 受け箱から読むときの形（`to_value` の逆。読めなければ `None`）。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        if let (Some(command), Some(args)) = (value["command"].as_str(), value["args"].as_str()) {
            return Some(Self::Typed {
                command: command.to_owned(),
                args: args.to_owned(),
            });
        }
        Some(Self::Known(InvokedPrompt {
            server: value["server"].as_str()?.to_owned(),
            name: value["name"].as_str()?.to_owned(),
            arguments: value["arguments"].as_object().cloned().unwrap_or_default(),
        }))
    }
}

/// 呼ぶ prompt を決められなかった訳。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResolveError {
    /// つないだサーバーに、その打つ名前の prompt が無い。
    NotFound(String),
    /// 必須の引数が足りない（打つ名前と、足りない引数の名前）。
    Missing {
        command: String,
        missing: Vec<String>,
    },
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 画面に出す文（画面の言語の文言。入力欄で送るときに出す物と同じ）。
        let text = match self {
            Self::NotFound(command) => {
                crate::locale::text("mcp_prompt_not_found").replace("{command}", command)
            }
            Self::Missing { command, missing } => crate::locale::text("mcp_prompt_missing")
                .replace("{command}", command)
                .replace("{arguments}", &missing.join(", ")),
        };
        f.write_str(&text)
    }
}

/// `prompts/get` の答えを、依頼にした物。
#[derive(Debug, Default)]
pub(crate) struct PromptText {
    pub text: String,
    pub images: Vec<crate::attachment::Image>,
}

/// prompt を打つ名前の頭。
pub(crate) const PROMPT_COMMAND_PREFIX: &str = "mcp__";

/// prompt を打つ名前（Claude Code と同じく `mcp__サーバー__プロンプト`。サーバーの名前は `A-Z a-z 0-9 _ -` の外の字を
/// `_` にし、プロンプトの名前は宣言のまま）。
pub(crate) fn prompt_command(server: &str, prompt: &str) -> String {
    let server: String = server
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{PROMPT_COMMAND_PREFIX}{server}__{prompt}")
}

/// 打つ名前がぶつかった prompt に、区別できる名前を付けます（先の物はそのまま。あとの物はサーバーの部分に `_2`・`_3`…
/// を足す）。付け直したことは `on_renamed`（元の名前と、付け直した物）に渡します（ログに残す）。
fn distinct_commands(
    entries: Vec<McpPrompt>,
    configured: &[String],
    on_renamed: &mut dyn FnMut(&str, &McpPrompt),
) -> Vec<McpPrompt> {
    // 打つ名前のサーバーの部分（`mcp__a_b`）。
    let part = |server: &str| prompt_command(server, "").trim_end_matches("__").to_owned();
    let mut seen: HashSet<String> = HashSet::new();
    entries
        .into_iter()
        .map(|mut prompt| {
            // 番号は、設定にある全部のサーバー（と、このサーバー）のうち、サーバーの部分が同じ物の、名前の順の位置で
            // 決める（動いているサーバーが変わっても、名前が変わらない）。
            let server = part(&prompt.server);
            let mut same: Vec<&str> = configured
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(prompt.server.as_str()))
                .filter(|name| part(name) == server)
                .collect();
            same.sort_unstable();
            same.dedup();
            let rank = same
                .iter()
                .position(|name| *name == prompt.server)
                .unwrap_or_default();
            let original = prompt.command.clone();
            let mut number = rank + 1;
            let named = |number: usize| match number {
                1 => original.clone(),
                _ => format!("{server}_{number}__{}", prompt.name),
            };
            // 番号を足した名前が、ほかのサーバーの名前とたまたま同じになったら、次の番号にする。
            while seen.contains(&named(number)) {
                number += 1;
            }
            prompt.command = named(number);
            if prompt.command != original {
                on_renamed(&original, &prompt);
            }
            seen.insert(prompt.command.clone());
            prompt
        })
        .collect()
}

/// `prompts/list` の 1 件を、`McpPrompt` にします。
fn prompt_entry(server: &str, prompt: &Value) -> Option<McpPrompt> {
    let name = prompt["name"].as_str()?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Some(McpPrompt {
        server: server.to_owned(),
        name: name.to_owned(),
        command: prompt_command(server, name),
        description: tools::truncate_chars(
            prompt["description"].as_str().unwrap_or_default(),
            MAX_PROMPT_DESCRIPTION_CHARS,
        ),
        arguments: prompt["arguments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|argument| {
                Some(PromptArgument {
                    name: argument["name"].as_str()?.to_owned(),
                    description: text(&argument["description"]),
                    required: argument["required"] == true,
                })
            })
            .collect(),
    })
}

/// `prompts/get` の答え（`messages`）を、依頼の文と画像にします。中身の読み方は tools/call の結果と同じ
/// （`result_text`。埋め込んだ resource の文も入れる）。画像は依頼に添えます（`attachment::MAX_IMAGES` 枚まで）。
/// モデルの側（assistant）の発言は、そうと分かる印を付けて入れます。
fn prompt_text(result: &Value, place: &PromptPlace) -> PromptText {
    let mut images = Vec::new();
    let mut parts = Vec::new();
    for message in result["messages"].as_array().into_iter().flatten() {
        // 埋め込んだ resource の画像（`blob`）も、画像として添える。
        let item = &message["content"];
        let resource = &item["resource"];
        let item = match (item["type"].as_str(), resource["blob"].as_str()) {
            (Some("resource"), Some(blob))
                if resource["mimeType"]
                    .as_str()
                    .is_some_and(|mime| mime.starts_with("image/")) =>
            {
                json!({ "type": "image", "data": blob, "mimeType": resource["mimeType"] })
            }
            _ => item.clone(),
        };
        let content = json!({ "content": [item] });
        let text = result_text(&content, &mut |item| {
            // 添える枚数は、人が添えた画像と合わせて `attachment::MAX_IMAGES` まで（`room` は残りの枚数）。
            if images.len() >= place.room {
                return format!(
                    "[image not attached: up to {} images]",
                    crate::attachment::MAX_IMAGES
                );
            }
            let dir = &place.dir;
            let loaded = save_tool_image(item, dir)
                .and_then(|path| crate::attachment::load(&path).map_err(|error| error.to_string()));
            match loaded {
                Ok(image) => {
                    images.push(image);
                    "[image attached]".to_owned()
                }
                Err(error) => format!("[image not attached: {error}]"),
            }
        });
        parts.push(if message["role"] == "assistant" {
            format!("[assistant]\n{text}")
        } else {
            text
        });
    }
    let mut text = parts.join("\n\n");
    // ツールの結果と同じ上限（`MAX_MCP_OUTPUT_TOKENS`）で抑える。依頼の文なので、頭だけを使い、そうと書き添える。
    if crate::compact::estimate_text(&text) > place.max_tokens {
        let chars = text.chars().count();
        let head = head_within_tokens(&text, place.max_tokens).to_owned();
        text = format!(
            "{head}\n…\n[The MCP prompt was {chars} characters, over {} tokens; only the beginning is used.]",
            place.max_tokens
        );
    }
    PromptText { text, images }
}

/// prompt の画像を置く所と、決め。
pub(crate) struct PromptPlace {
    /// 置くフォルダ（`read_media::media_dir`。テストでは一時フォルダ）。
    pub dir: PathBuf,
    /// 文のトークンの上限（`MAX_MCP_OUTPUT_TOKENS`）。
    pub max_tokens: usize,
    /// 添えてよい画像の残りの枚数（`attachment::MAX_IMAGES` から、人が添えた枚数を引いた物）。
    pub room: usize,
}

impl PromptPlace {
    /// 本物の置き場と上限で、人が `attached` 枚の画像を添えた依頼の決め。
    pub(crate) fn for_request(attached: usize) -> Self {
        Self {
            dir: crate::read_media::media_dir(),
            max_tokens: output_token_limit(),
            room: crate::attachment::MAX_IMAGES.saturating_sub(attached),
        }
    }
}

/// 打った引数（`/名前` の後ろ）を、宣言の順の引数に当てます。語は空白で区切り、最後の引数には残りを全部入れます
/// （文を渡せるように）。足りない必須の引数があれば、その名前を返します。
pub(crate) fn prompt_arguments(
    prompt: &McpPrompt,
    typed: &str,
) -> Result<serde_json::Map<String, Value>, Vec<String>> {
    // 残りの文（最後の引数は、改行も含めて打ったまま入れる。貼り付けた文の形を崩さない）。
    let mut rest = typed.trim();
    let mut arguments = serde_json::Map::new();
    let last = prompt.arguments.len().saturating_sub(1);
    for (index, argument) in prompt.arguments.iter().enumerate() {
        let value = if index == last {
            std::mem::take(&mut rest).to_owned()
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let word = &rest[..end];
            rest = rest[end..].trim_start();
            word.to_owned()
        };
        if !value.is_empty() {
            arguments.insert(argument.name.clone(), json!(value));
        }
    }
    let missing: Vec<String> = prompt
        .arguments
        .iter()
        .filter(|argument| argument.required && !arguments.contains_key(&argument.name))
        .map(|argument| argument.name.clone())
        .collect();
    if missing.is_empty() {
        Ok(arguments)
    } else {
        Err(missing)
    }
}

/// MCP Apps の画面の resource か（`ui://` か `text/html;profile=mcp-app`。Claude Code と同じく、`@` の候補と一覧の
/// ツールに出さない）。
pub(crate) fn is_ui_resource(resource: &Value) -> bool {
    resource["uri"]
        .as_str()
        .is_some_and(|uri| uri.starts_with(UI_RESOURCE_SCHEME))
        || resource["mimeType"] == UI_RESOURCE_MIME
}

/// 入力欄の `@` で選べる resource。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResourceRef {
    pub server: String,
    pub uri: String,
    pub name: String,
    pub description: String,
}

impl ResourceRef {
    /// 入力欄に書く形（`サーバー:URI`。`@` の後ろ。Claude Code と同じ）。
    pub(crate) fn mention(&self) -> String {
        format!("{}:{}", self.server, self.uri)
    }
}

/// 人が入力欄で書いた `@サーバー:URI`（画面が拾って、構造のまま Runtime へ渡す。Runtime は文を拾い直さない）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResourceMention {
    pub server: String,
    pub uri: String,
}

impl ResourceMention {
    /// 書く形（`@` の後ろ。`サーバー:URI`）。入力欄に入れるときは `file_ref::complete` が、空白を含めば `"…"` で囲む
    /// （拾うのは `parse_resource_mentions`。入れる形と拾う形は、この 2 つでそろえる）。
    pub(crate) fn text(&self) -> String {
        format!("{}:{}", self.server, self.uri)
    }

    /// 受け箱に積むときの形。
    pub(crate) fn to_value(&self) -> Value {
        json!({ "server": self.server, "uri": self.uri })
    }

    /// 受け箱から読むときの形。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            server: value["server"].as_str()?.to_owned(),
            uri: value["uri"].as_str()?.to_owned(),
        })
    }
}

/// `@` の後ろに書く `サーバー:URI` を、`@"…"` で囲まないと `parse_resource_mentions` で読み戻せないか（日本語・括弧・
/// 引用符・空白・終わりの句読点などを含む）。入れる側（`file_ref::complete`）と拾う側をそろえる判定は、ここ 1 か所。
/// `サーバー:scheme://…` の形でない物（ファイルのパスなど）は `false`。
pub(crate) fn mention_needs_quotes(body: &str) -> bool {
    let Some((server, uri)) = body.split_once(':') else {
        return false;
    };
    if server.is_empty() || !uri.contains("://") {
        return false;
    }
    let expected = ResourceMention {
        server: server.to_owned(),
        uri: uri.to_owned(),
    };
    parse_resource_mentions(&format!("@{body}")) != [expected]
}

/// `@"…"` で囲んだ書く形（`サーバー:URI`）。中の `"` と `\` は `\"`・`\\` と書く（`unquote_mention` が読む）。
pub(crate) fn quote_mention(body: &str) -> String {
    let mut quoted = String::from("\"");
    for c in body.chars() {
        if c == '"' || c == '\\' {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// `@"` の後ろから、閉じる `"` までを読みます（`\"`・`\\` は 1 字に戻す）。閉じていなければ `None`。
fn unquote_mention(quoted: &str) -> Option<String> {
    let mut body = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => body.push(chars.next()?),
            '"' => return Some(body),
            _ => body.push(c),
        }
    }
    None
}

/// URI の後ろに付いていても URI に入れない、文の終わりの字（`@docs:docs://x。` の `。` は非 ASCII で切れる。これは
/// ASCII の物）。
const MENTION_TRAILING: &[char] = &['.', ',', ';', ':', '!', '?'];
/// URI の中に置かない字（括弧と引用符。`（@docs:docs://x）` や `(@docs:docs://x)` を切る）。
const MENTION_STOPS: &[char] = &['(', ')', '[', ']', '<', '>', '{', '}', '"', '\'', '`'];

/// 文の中の `@サーバー:URI` を拾います（Claude Code と同じ形）。決め:
/// - `@` の前は、文の頭か、英数字でない字（`a@b` のようなメールアドレスは拾わない）。
/// - `@"サーバー:URI"` は、引用符の中をそのまま（サーバーの名前や URI に空白があるとき。`file_ref::complete` が入れる形）。
/// - そうでなければ、サーバーは `:` までの空白でない字、URI はそこから、空白・ASCII でない字（全角の句読点・括弧・
///   日本語の文）・括弧・引用符の前まで。終わりの ASCII の句読点（`.`・`,`・`;`・`:`・`!`・`?`）は外す。
/// - URI は `scheme://…` の形の物だけ（ファイルの `@パス:行` などを拾わない）。
///
/// 同じ物は 1 回だけ。どのサーバーの物かは、呼ぶ側が、つないだサーバーや設定の名前で確かめる。
pub(crate) fn parse_resource_mentions(text: &str) -> Vec<ResourceMention> {
    let mut found: Vec<ResourceMention> = Vec::new();
    let mut previous: Option<char> = None;
    for (at, c) in text.char_indices() {
        let starts = c == '@' && previous.is_none_or(|before| !before.is_ascii_alphanumeric());
        previous = Some(c);
        if !starts {
            continue;
        }
        let rest = &text[at + 1..];
        let body = if let Some(quoted) = rest.strip_prefix('"') {
            match unquote_mention(quoted) {
                Some(body) => body,
                None => continue,
            }
        } else {
            let Some(colon) = rest.find(':') else {
                continue;
            };
            let server = &rest[..colon];
            if server.is_empty() || server.contains(char::is_whitespace) {
                continue;
            }
            let after = &rest[colon + 1..];
            let end = after
                .find(|c: char| c.is_whitespace() || !c.is_ascii() || MENTION_STOPS.contains(&c))
                .unwrap_or(after.len());
            format!(
                "{server}:{}",
                after[..end].trim_end_matches(MENTION_TRAILING)
            )
        };
        let Some((server, uri)) = body.split_once(':') else {
            continue;
        };
        if server.is_empty() || !uri.contains("://") {
            continue;
        }
        let mention = ResourceMention {
            server: server.to_owned(),
            uri: uri.to_owned(),
        };
        if !found.contains(&mention) {
            found.push(mention);
        }
    }
    found
}

/// 入力欄の `@` の候補に出す resources の数の上限（ファイルの候補と合わせて出す）。
pub(crate) const MAX_RESOURCE_SUGGESTIONS: usize = 4;

/// 打った文字（`@` の後ろ）に合う resources。書く形（`サーバー:URI`）か名前に、大文字と小文字を区別せず含む物
/// （あいまい検索。Claude Code と同じく、書く形の頭に合う物を先に）。
pub(crate) fn resource_suggestions<'a>(
    refs: &'a [ResourceRef],
    query: &str,
) -> Vec<&'a ResourceRef> {
    let query = query.to_lowercase();
    let mut ranked: Vec<(usize, &ResourceRef)> = refs
        .iter()
        .filter_map(|resource| {
            let mention = resource.mention().to_lowercase();
            if mention.starts_with(&query) {
                Some((0, resource))
            } else if mention.contains(&query) || resource.name.to_lowercase().contains(&query) {
                Some((1, resource))
            } else {
                None
            }
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked
        .into_iter()
        .take(MAX_RESOURCE_SUGGESTIONS)
        .map(|(_, resource)| resource)
        .collect()
}

/// 一覧の 1 件を、モデルに返す形にします（名前・URI・種類・説明）。
pub(crate) fn resource_summary(server: &str, resource: &Value) -> Value {
    let mut summary = json!({ "server": server, "uri": resource["uri"] });
    for field in ["name", "title", "mimeType"] {
        if let Some(value) = resource[field].as_str() {
            summary[field] = json!(value);
        }
    }
    if let Some(description) = resource["description"].as_str() {
        summary["description"] = json!(tools::truncate_chars(
            description,
            MAX_RESOURCE_DESCRIPTION_CHARS
        ));
    }
    summary
}

/// モデルに渡す、MCP のツール。
#[derive(Clone, Debug)]
pub(crate) struct McpTool {
    /// モデルに見せる名前（`mcp__サーバー__ツール`。使えない文字は `_` にし、長さを抑えます）。
    pub name: String,
    pub server: String,
    pub tool: String,
    /// OpenAI の function 形式の定義（前もって渡すときの、説明を `upfront_description_chars` で切った物）。
    pub definition: Value,
    /// 探して読んだときに渡す定義（説明を `searched_description_chars` で切った物。Claude Code と同じく長め）。
    pub searched_definition: Value,
    /// サーバーの `alwaysLoad`（書いていなければ `None`）。
    pub always_load: Option<bool>,
}

/// MCP のツールを前もって渡さず、探して読むか（Claude Code の `ENABLE_TOOL_SEARCH` と同じ読み）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolSearch {
    /// いつも探して読む（`true`）。
    Always,
    /// いつも前もって全部渡す（`false`。探すツールも出さない）。
    Never,
    /// 前もって渡す説明の合計が、コンテキストのこの割合（%）以上になったら、探して読む（`auto`・`auto:N`）。
    Auto(u8),
}

/// 探して読むかを決める環境変数（Claude Code と同じ）。
const TOOL_SEARCH_VAR: &str = "ENABLE_TOOL_SEARCH";
/// `auto` の既定の割合（%。Claude Code の `auto` と同じ 10%）。tanacode-ex の既定は `auto`。
const DEFAULT_TOOL_SEARCH_PERCENT: u8 = 10;
/// 前もって渡すツールの説明の字の上限（Claude Code と同じ）。
const UPFRONT_DESCRIPTION_CHARS: usize = 4_096;
/// 探して読んだツールの説明の字の上限（Claude Code と同じ）。
const SEARCHED_DESCRIPTION_CHARS: usize = 16_384;
/// 説明の字の上限を、どちらも 1 つの数にする環境変数（Claude Code と同じ）。
const DESCRIPTION_LENGTH_VAR: &str = "CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH";
/// 探すツールが、1 回に返す数の既定と上限。
const DEFAULT_SEARCH_RESULTS: usize = 5;
const MAX_SEARCH_RESULTS: usize = 20;

impl ToolSearch {
    /// 環境変数の値を読みます。書いていない・読めない値は、既定（`auto` の 10%）。
    pub(crate) fn parse(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim) else {
            return Self::Auto(DEFAULT_TOOL_SEARCH_PERCENT);
        };
        match value {
            "true" => Self::Always,
            "false" => Self::Never,
            _ => match value.strip_prefix("auto:") {
                Some(percent) => percent
                    .parse::<u8>()
                    .ok()
                    .filter(|percent| *percent <= 100)
                    .map_or(Self::Auto(DEFAULT_TOOL_SEARCH_PERCENT), Self::Auto),
                None => Self::Auto(DEFAULT_TOOL_SEARCH_PERCENT),
            },
        }
    }

    /// 今の環境変数から。テストでは、利用者の環境によらないよう、既定にします。
    pub(crate) fn from_env() -> Self {
        if cfg!(test) {
            return Self::parse(None);
        }
        Self::parse(std::env::var(TOOL_SEARCH_VAR).ok().as_deref())
    }
}

/// ツールの説明の字の上限（前もって渡す物・探して読んだ物）。`CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH` があれば、
/// どちらもその数にします（読めない値は既定）。
fn description_limits(value: Option<&str>) -> (usize, usize) {
    match value.and_then(|value| value.trim().parse::<usize>().ok()) {
        Some(limit) if limit > 0 => (limit, limit),
        _ => (UPFRONT_DESCRIPTION_CHARS, SEARCHED_DESCRIPTION_CHARS),
    }
}

/// 前もって渡していない MCP のツールを探して読むツール（Claude Code の `ToolSearch` と同じ役目）。
pub(crate) const SEARCH_TOOL: &str = "mcp_search_tools";

/// 探すツールの定義。前もって渡していないツールの名前を並べます（Claude Code と同じく、名前は初めから見せる）。
pub(crate) fn search_definition(deferred: &[McpTool]) -> Value {
    let names: Vec<&str> = deferred.iter().map(|tool| tool.name.as_str()).collect();
    json!({
        "type": "function",
        "function": {
            "name": SEARCH_TOOL,
            "description": format!(
                "Load MCP tools that were not given to you upfront, before you use them. Found tools are given to you from your next step in this same request. Not loaded yet: {}.",
                names.join(", ")
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Words to look for in tool names and descriptions, or \"select:name1,name2\" to load tools by their exact names."},
                    "max_results": {"type": "integer", "description": format!("How many tools to load for words (default {DEFAULT_SEARCH_RESULTS}, up to {MAX_SEARCH_RESULTS}). With select:, every named tool is loaded.")},
                },
                "required": ["query"],
            },
        },
    })
}

/// 前もって渡すツールと、探して読むツールに分けた物（`McpHub::offered`）。
#[derive(Debug, Default)]
pub(crate) struct Offered {
    pub upfront: Vec<McpTool>,
    pub deferred: Vec<McpTool>,
}

struct Running {
    config: ServerConfig,
    client: Arc<Client>,
    tools: Vec<Value>,
    /// `tools` が映している、ツールの一覧が変わった知らせの番号（取り始めたときの `Client::tools_seq`）。
    tools_seen: u64,
    /// 続けて取り直しに失敗した数（`MAX_TOOL_REFRESH_TRIES` で諦め、次の知らせを待つ）。
    refresh_failures: u32,
    /// サーバーの prompts（`prompts/list` の答え。出さないサーバーは空）。
    prompts: Vec<Value>,
    /// `prompts` が映している、prompts の一覧が変わった知らせの番号（`Client::prompts_seq`）。
    prompts_seen: u64,
    /// サーバーの resources（入力欄の `@` の候補。`Client::list_resource_entries`。出さないサーバーは空）。
    resources: Vec<Value>,
    /// `resources` が映している、resources の一覧が変わった知らせの番号（`Client::resources_seq`）。
    resources_seen: u64,
}

/// 動いている間に終了したサーバー。
struct Crash {
    config: ServerConfig,
    /// 続けて終了した数。
    count: u32,
    /// 渡していたツールの名前（終了したあとに呼ばれたとき、わけを返す）。
    tools: Vec<String>,
}

/// 続けてこの回数終了したサーバーは、人が接続し直すまで起動しません。
const MAX_CRASHES: u32 = 3;
/// この長さ動いていたサーバーの終了は、続けて終了したと数えません。
const STABLE_RUN: Duration = Duration::from_secs(60);

#[derive(Default)]
struct HubState {
    running: Vec<Running>,
    /// 動いている間に終了したサーバー（`HubState::drop_closed`）。
    crashes: Vec<Crash>,
    /// CLI の側に登録してあるサーバー（`set_codex_servers`）。設定のファイルの物と並べて使い、使えない物は訳を持つ。
    codex: Vec<(ServerConfig, Option<String>)>,
    /// CLI の側の一覧を読めなかった訳（`codex_failed`）。
    codex_error: Option<String>,
    /// 設定にある全部のサーバーの名前（`sync` で入れる）。prompt の打つ名前がぶつかったときの番号は、動いている物でなく
    /// これの名前の順で付ける（落ちたサーバーがあっても、名前が変わらない）。
    configured: Vec<String>,
    /// 全部止めた数（`stop_all`）。起こしている間に増えたら、起こし終えても足さない。
    stops: u64,
    /// このセッションで起動を断られたサーバー（同じ設定のあいだは聞き直しません）。
    denied: Vec<ServerConfig>,
    /// 起動の確認のカードを出して、人の答えを待っているサーバー（断ったのではない。同じカードを出し直さない）。
    awaiting: Vec<ServerConfig>,
    /// 最後に起動できなかったサーバーと理由（次の依頼でまた試します）。
    failed: Vec<(ServerConfig, String)>,
    /// OAuth のログインが要るサーバー（ログインが済むか、つなぎ直すまで起動しません）。
    needs_login: Vec<LoginWait>,
    /// ログインが要るのに、ログインの先を見つけられなかったサーバー（次の依頼でまた試します）。
    auth_failed: Vec<(ServerConfig, AuthError)>,
    /// ログインに付ける番号の次の値。
    next_attempt: u64,
    /// 最後のログアウトの結果（サーバーの名前ごと。設定の画面に出します）。
    logouts: Vec<LogoutRecord>,
    /// ログアウトに付ける番号の次の値。
    next_logout: u64,
    /// ログインが済んで、まだ画面に知らせていないサーバーの名前（`take_signed_in`）。
    signed_in: Vec<String>,
    /// AI が足すときに人が許したサーバーと、許した時刻（この設定のあいだは、起動の確認を聞き直しません）。
    approved: Vec<(ServerConfig, Instant)>,
    /// 設定から読んだ、サーバーごとの時間の上限（`sync` で入れ、起動のときに使う）。
    timeouts: Vec<(String, ServerTimeouts)>,
    /// 設定から読んだ、サーバーごとの渡す値（`sync` で入れ、起動したつながりに持たせる）。
    known: Vec<(String, KnownValues)>,
    /// `roots/list` に答えるフォルダ（作業フォルダと、足したフォルダ。`set_roots`）。
    roots: Vec<PathBuf>,
    /// 設定から読んだ、サーバーごとの `alwaysLoad`（`sync` で入れる）。
    always_load: Vec<(String, bool)>,
    /// 設定の画面で「渡さない」にしたツール（`permission::mcp_tool_id` の形）。渡さず、探しても出さず、呼べない。
    tools_off: HashSet<String>,
    /// この会話で、探して読んだツール（サーバーとツールの元の名前）。次のモデルへの依頼から前もって渡す。
    loaded: HashSet<(String, String)>,
    /// `auto` で、一度探して読む形に入ったか（Claude Code と同じく、説明の合計が割合を下回っても、入ったままにする）。
    search_on: bool,
    /// 探して読むたびに増える数（ループが、次のモデルへの頼みの前に一覧を作り直す合図）。
    loaded_seq: u64,
}

impl HubState {
    /// 答えを受け取れなくなったサーバーを外します。次の依頼の `sync` で起動し直します（続けて `MAX_CRASHES` 回
    /// 終了したら起動しない）。
    fn drop_closed(&mut self) {
        if !self
            .running
            .iter()
            .any(|running| running.client.is_closed())
        {
            return;
        }
        let (closed, running) = std::mem::take(&mut self.running)
            .into_iter()
            .partition(|running| running.client.is_closed());
        self.running = running;
        for Running {
            config,
            client,
            tools,
            ..
        } in closed
        {
            let before = self
                .crashes
                .iter()
                .find(|crash| crash.config == config)
                .map_or(0, |crash| crash.count);
            let count = crash_count(before, client.started.elapsed());
            self.forget_crashes(&config.name);
            self.failed.retain(|(failed, _)| failed.name != config.name);
            let why = if count < MAX_CRASHES {
                "mcp_stopped"
            } else {
                "mcp_gave_up"
            };
            self.failed.push((config.clone(), crate::locale::text(why)));
            self.crashes.push(Crash {
                count,
                tools: tools
                    .iter()
                    .filter_map(|tool| Some(base_name(&config.name, tool["name"].as_str()?)))
                    .collect(),
                config,
            });
            // ツールが減ったので、次のモデルへの依頼の前に一覧を作り直す。
            self.loaded_seq += 1;
        }
    }

    fn forget_crashes(&mut self, name: &str) {
        self.crashes.retain(|crash| crash.config.name != name);
    }

    fn gave_up(&self, server: &ServerConfig) -> bool {
        self.crashes
            .iter()
            .any(|crash| crash.count >= MAX_CRASHES && &crash.config == server)
    }
}

/// `lived` の間動いて終了したサーバーの、続けて終了した数。
fn crash_count(before: u32, lived: Duration) -> u32 {
    if lived >= STABLE_RUN { 1 } else { before + 1 }
}

/// ログアウトの、番号と結果（終わるまで `None`）。番号が今の物でない結果は捨てます（古いログアウトの結果）。
struct LogoutRecord {
    name: String,
    seq: u64,
    outcome: Option<LogoutOutcome>,
}

/// ログインが要る訳。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoginReason {
    /// まだログインしていないか、ログインが切れた（401）。
    Required,
    /// ログインしているが、スコープが足りない（403 と `insufficient_scope`）。
    MoreScope,
}

/// ログインのカードに出す物（`McpHub::login_view`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoginView {
    pub reason: LoginReason,
    pub signing_in: bool,
    pub error: Option<AuthError>,
    /// つなぐ先（MCP サーバーの URL の origin）。
    pub origin: String,
    /// 求めるスコープ（あれば）。
    pub scope: Option<String>,
}

/// ログインを待っているサーバー。
struct LoginWait {
    config: ServerConfig,
    discovery: Arc<Discovery>,
    reason: LoginReason,
    /// 待ち始めたときの、この URL のログインが済んだ数（`mcp_auth::sign_in_count`）。増えたら、どこかで済んだ。
    sign_ins: u64,
    /// ブラウザでログインしている途中なら、その番号と、やめるときに落とす口。
    signing_in: Option<(u64, oneshot::Sender<()>)>,
    /// 最後のログインが失敗した訳。
    error: Option<AuthError>,
}

/// ログインを始めるのに要る物（`McpHub::begin_login`）。
pub(crate) struct LoginTicket {
    pub server_url: String,
    pub discovery: Arc<Discovery>,
    pub oauth: OAuthConfig,
    /// このログインの番号。終わったら `finish_login` に渡します（やめたあとの古い結果を捨てるため）。
    pub attempt: u64,
    /// やめる口（`cancel_login` で落ちます）。
    pub cancel: oneshot::Receiver<()>,
}

/// MCP のパネルに出す、サーバーのつながりの状態。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ServerState {
    /// 動いている。ツールの一覧。
    Connected(Vec<ToolInfo>),
    /// 起動を断った（つなぎ直すまで聞きません）。
    Denied,
    /// 起動できなかった（理由）。
    Failed(String),
    /// まだ起動していない（次の依頼のときに確かめて起動します）。
    Waiting,
    /// 設定が読めない（理由）。
    Invalid(ConfigProblem),
    /// OAuth のログインが要る。要る訳、ログインの途中か、最後の失敗の訳。
    NeedsLogin {
        reason: LoginReason,
        signing_in: bool,
        error: Option<AuthError>,
    },
    /// ログインが要るのに、ログインの先を見つけられなかった（訳）。
    AuthFailed(AuthError),
}

/// MCP のツールの名前と、注記（読むだけ・壊しうる）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolInfo {
    pub name: String,
    pub read_only: bool,
    pub destructive: bool,
}

/// MCP のパネルの 1 行。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ServerStatus {
    pub name: String,
    /// つなぎ方（stdio・HTTP・SSE）。設定が読めなければ空。
    pub transport: &'static str,
    /// 起動するコマンドかつなぐ先（ヘッダーは名前だけ。つなぎ方の名前は `transport` に出すので含めない）。
    pub target: String,
    pub state: ServerState,
    /// OAuth を使えるサーバーなら、その URL（ログアウトに使います）。
    pub oauth_url: Option<String>,
    /// 最後のログアウトの結果。
    pub logout: Option<LogoutOutcome>,
    /// 書いてあった置き場。
    pub source: Option<ConfigSource>,
}

/// セッション（エージェント個人）が使う MCP サーバーの集まり。
#[derive(Default)]
pub(crate) struct McpHub {
    state: Mutex<HubState>,
    /// つないだサーバーの、GET の知らせの流れの待ちの長さ（テストでは短くする）。
    listen_limits: ListenLimits,
    /// このエージェントの会話で、長い結果を置いたファイル（`mcp_read_output` が読んでよい物）。
    outputs: OutputOwner,
    /// サーバーをつなぐ順番の錠（開いたときのつなぎと、依頼の前のつなぎが重なっても、同じサーバーを 2 度起こさず、
    /// 起動の確認も 2 度出さない。`runtime::prepare_mcp` が持つ）。
    pub connecting: tokio::sync::Mutex<()>,
    /// prompts の一覧を、裏で取り直している間の印（入力欄の候補のために取り直すとき、重ねて取りに行かない）。
    prompts_refreshing: std::sync::atomic::AtomicBool,
    /// 打つ名前のぶつかりをログに残した物（同じぶつかりを、候補を作るたびに書かない）。
    collisions_logged: Mutex<HashSet<String>>,
}

impl McpHub {
    /// 状態を取ります。取るたびに、終了したサーバーを外し（`HubState::drop_closed`）、ほかのエージェント（ほかの hub）で同じ URL のログインが済んだ待ちを外します
    /// （1 回のログインで、同じサーバーを待つエージェントがみな使えるようにする）。
    fn state(&self) -> std::sync::MutexGuard<'_, HubState> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.drop_closed();
        let HubState {
            needs_login,
            signed_in,
            ..
        } = &mut *state;
        needs_login.retain_mut(|wait| {
            let Some((url, _)) = wait.config.oauth() else {
                return true;
            };
            let count = mcp_auth::sign_in_count(url);
            if count <= wait.sign_ins {
                return true;
            }
            // スコープが足りない待ちは、置かれたトークンが求めたスコープを含むときだけ外す
            // （ほかのエージェントが、狭いスコープでログインし直しただけなら、待ちを残す）。
            let done = match wait.reason {
                LoginReason::Required => true,
                LoginReason::MoreScope => {
                    mcp_auth::token_covers(url, wait.discovery.scope.as_deref())
                }
            };
            // 見たログインの数を覚え、同じログインのために何度もキーチェーンを読まない。
            wait.sign_ins = count;
            if done && !signed_in.contains(&wait.config.name) {
                signed_in.push(wait.config.name.clone());
            }
            // 外すと、ログインの途中のやめる口も落ちる（ほかで済んだので、こちらのログインはやめる）。
            !done
        });
        state
    }

    /// 設定から消えたか変わったサーバーを止め、起動の確認が要るサーバーを返します。
    pub(crate) fn sync(&self, config: &Config) -> Vec<ServerConfig> {
        let mut state = self.state();
        let codex = state.codex.iter().map(|(server, _)| server.clone());
        let servers: Vec<ServerConfig> = config.servers.iter().cloned().chain(codex).collect();
        state.configured = servers.iter().map(|server| server.name.clone()).collect();
        state
            .running
            .retain(|running| servers.contains(&running.config));
        state.denied.retain(|denied| servers.contains(denied));
        state.awaiting.retain(|waiting| servers.contains(waiting));
        state.failed.retain(|(failed, _)| servers.contains(failed));
        state
            .crashes
            .retain(|crash| servers.contains(&crash.config));
        state
            .auth_failed
            .retain(|(failed, _)| servers.contains(failed));
        state
            .needs_login
            .retain(|wait| servers.contains(&wait.config));
        state
            .approved
            .retain(|(approved, _)| servers.contains(approved));
        state.timeouts = config.timeouts.clone();
        state.known = servers
            .iter()
            .map(|server| (server.name.clone(), config.known_values(&server.name)))
            .collect();
        state.always_load = config.always_load.clone();
        // 時間の上限を変えたら、起動し直さなくても、次の呼び出しから効かせる。
        for running in &state.running {
            let timeouts = state
                .timeouts
                .iter()
                .find(|(server, _)| server == &running.config.name)
                .map(|(_, timeouts)| *timeouts)
                .unwrap_or_else(|| ServerTimeouts::default_for(running.config.remote()));
            *lock(&running.client.inner.timeouts) = timeouts;
        }
        // CLI の側で使えないと分かっている物は、つながない（`status` が訳を出す）。
        let broken: Vec<ServerConfig> = state
            .codex
            .iter()
            .filter(|(_, problem)| problem.is_some())
            .map(|(server, _)| server.clone())
            .collect();
        servers
            .iter()
            .filter(|server| !broken.contains(server))
            .filter(|server| {
                !state
                    .running
                    .iter()
                    .any(|running| &running.config == *server)
                    && !state.denied.contains(server)
                    && !state.gave_up(server)
                    && !state.needs_login.iter().any(|wait| &wait.config == *server)
            })
            .cloned()
            .collect()
    }

    /// Codex CLI の側に登録してあるサーバーを入れ直します（`Connection::cli_mcp` を入れた Codex の接続で、つなぐ前に呼ぶ。
    /// 使わないなら空）。次の `sync` で、増えた物はつなぎ、無くなった物は止めます。
    pub(crate) fn set_codex_servers(&self, servers: Vec<crate::provider::CodexServer>) {
        let servers = servers
            .into_iter()
            .map(|server| {
                let config = ServerConfig {
                    name: server.name,
                    transport: Transport::Http {
                        url: server.url,
                        headers: vec![(
                            "Authorization".to_owned(),
                            format!("Bearer {}", server.token),
                        )],
                        oauth: OAuthConfig::default(),
                        headers_helper: None,
                    },
                };
                (config, server.problem)
            })
            .collect();
        self.state().codex = servers;
    }

    /// Codex CLI の側に登録してあるサーバーか。CLI に登録したのも、使うと決めたのも利用者なので、起動の確認は出さない
    /// （ツールの呼び出しは、ほかのサーバーと同じく確認する）。
    pub(crate) fn is_codex_server(&self, server: &ServerConfig) -> bool {
        self.state().codex.iter().any(|(known, _)| known == server)
    }

    /// Codex CLI の側の一覧を読めたか（`None`）、読めなかった訳を覚えます。前と違う訳なら `true`（人に知らせる）。
    pub(crate) fn codex_failed(&self, error: Option<&str>) -> bool {
        let mut state = self.state();
        let new = error.is_some() && state.codex_error.as_deref() != error;
        state.codex_error = error.map(str::to_owned);
        new
    }

    /// Codex CLI の側に登録してあるが、使えないサーバーの名前と訳。
    pub(crate) fn codex_problems(&self) -> Vec<(String, String)> {
        let state = self.state();
        state
            .codex
            .iter()
            .filter_map(|(server, problem)| Some((server.name.clone(), problem.clone()?)))
            .collect()
    }

    pub(crate) fn deny(&self, server: ServerConfig) {
        self.state().denied.push(server);
    }

    /// 起動の確認のカードを出して、人の答えを待ち始めます。
    pub(crate) fn await_answer(&self, server: &ServerConfig) {
        let mut state = self.state();
        if !state.awaiting.contains(server) {
            state.awaiting.push(server.clone());
        }
    }

    /// 起動の確認のカードが、人の答えを待っているか。
    pub(crate) fn awaits_answer(&self, server: &ServerConfig) -> bool {
        self.state().awaiting.contains(server)
    }

    /// 人が起動の確認のカードに答えました（`fingerprint` は、カードの設定の指紋。前の設定のカードの答えは、今の設定には
    /// 当てない）。断ったら、次から起こしません。許したら、残した許しで次の依頼に起こします（同じ設定の古いカードを
    /// 先に断っていても、あとの許しが勝つ）。
    pub(crate) fn answered(&self, fingerprint: &str, allowed: bool) {
        let mut state = self.state();
        let answered = take_launch(&mut state.awaiting, fingerprint);
        if allowed {
            take_launch(&mut state.denied, fingerprint);
        } else {
            state.denied.extend(answered);
        }
    }

    /// 起動の確認のカードに、人の代わりにチャンネルマスターが答えました。許したら、同じ中身のあいだこのエージェントの
    /// 起動だけを通します（人の許しではないので、ほかのエージェントには効かせない）。断ったら、次から起こしません。
    pub(crate) fn answered_by_master(&self, fingerprint: &str, allowed: bool) {
        let mut state = self.state();
        let answered = take_launch(&mut state.awaiting, fingerprint);
        if !allowed {
            state.denied.extend(answered);
            return;
        }
        drop(state);
        for server in answered {
            self.approve(&server);
        }
    }

    /// 起動の確認のカードが、答えないまま無くなりました（投稿を消した）。待つのをやめ、次の依頼でまた聞きます。
    pub(crate) fn withdraw_card(&self, fingerprint: &str) {
        take_launch(&mut self.state().awaiting, fingerprint);
    }

    /// AI が足した（直した）サーバーを、人が足すときに許したと覚えます。同じ中身のあいだは、起動の確認を
    /// 聞き直しません（足すときの確認と起動の確認を 1 回にまとめる）。中身が変われば `sync` が外します。
    pub(crate) fn approve(&self, server: &ServerConfig) {
        let mut state = self.state();
        state
            .approved
            .retain(|(approved, _)| approved.name != server.name);
        state.approved.push((server.clone(), Instant::now()));
    }

    /// 断ったサーバーのうち、そのあとに人が（別のエージェントのカードで）許した物を、断っていないことにします。
    pub(crate) fn forgive(&self, allowed: impl Fn(&ServerConfig) -> bool) {
        self.state().denied.retain(|denied| !allowed(denied));
    }

    /// サーバーに答える、触ってよいフォルダ（作業フォルダと、足したフォルダ）を決めます。次に起動するサーバーから効き、
    /// 動いている手元（stdio）のサーバーには、変わったら `notifications/roots/list_changed` で知らせます。
    pub(crate) fn set_roots(&self, roots: Vec<PathBuf>) {
        let mut state = self.state();
        if state.roots == roots {
            return;
        }
        for running in &state.running {
            running.client.set_roots(&roots);
        }
        state.roots = roots;
    }

    /// 起動するときの決め（時間の上限・触ってよいフォルダ）。
    fn start_options(&self, server: &ServerConfig) -> StartOptions {
        let state = self.state();
        StartOptions {
            limits: self.listen_limits,
            timeouts: state
                .timeouts
                .iter()
                .find(|(name, _)| name == &server.name)
                .map(|(_, timeouts)| *timeouts)
                .unwrap_or_else(|| ServerTimeouts::default_for(server.remote())),
            roots: state.roots.clone(),
            outputs: Some(self.outputs.clone()),
        }
    }

    /// このエージェントの会話で置いた、長い結果のファイルか（`mcp_read_output` が読んでよいか）。
    pub(crate) fn owns_output(&self, path: &Path) -> bool {
        lock(&self.outputs).contains(path)
    }

    /// tanacode-ex が作った文（resources の一覧など）を、ツールの結果と同じ決めでモデルに返す形にします
    /// （`MAX_MCP_OUTPUT_TOKENS` を超えたら全部をファイルに置き、頭を返す。続きは `mcp_read_output` で読める）。
    pub(crate) async fn text_output(&self, text: String) -> ToolResult {
        self.text_output_in(crate::read_media::media_dir(), output_token_limit(), text)
            .await
    }

    /// `text_output` の中身（置き場と上限を渡す。テストでは一時フォルダと小さな上限）。
    async fn text_output_in(&self, dir: PathBuf, max_tokens: usize, text: String) -> ToolResult {
        let place = OutputPlace {
            dir,
            max_tokens,
            owner: Some(self.outputs.clone()),
        };
        shaped_output(
            json!({ "content": [{ "type": "text", "text": text }] }),
            place,
        )
        .await
    }

    /// 足すときに人が許したサーバー（中身も同じ）なら、許した時刻。
    pub(crate) fn approved(&self, server: &ServerConfig) -> Option<Instant> {
        let state = self.state();
        let approved = state.approved.iter().find(|(known, _)| known == server);
        approved.map(|(_, at)| *at)
    }

    /// 起動できなかったことを覚えておきます（パネルに理由を出します）。
    pub(crate) fn fail(&self, server: &ServerConfig, error: &str) {
        let mut state = self.state();
        state
            .failed
            .retain(|(failed, _)| failed.name != server.name);
        state.failed.push((server.clone(), error.to_owned()));
    }

    /// 断ったサーバーを、次の依頼でまた確かめるようにします。
    pub(crate) fn retry(&self, name: &str) {
        let mut state = self.state();
        state.denied.retain(|denied| denied.name != name);
        state.awaiting.retain(|waiting| waiting.name != name);
        state.forget_crashes(name);
        state.failed.retain(|(failed, _)| failed.name != name);
        state.signed_in.retain(|signed| signed != name);
        state.needs_login.retain(|wait| wait.config.name != name);
        state.auth_failed.retain(|(failed, _)| failed.name != name);
    }

    /// ログインを始めます。ログインを待っていない・もうログインの途中なら `None`。
    pub(crate) fn begin_login(&self, name: &str) -> Option<LoginTicket> {
        let mut state = self.state();
        let attempt = state.next_attempt;
        let wait = state
            .needs_login
            .iter_mut()
            .find(|wait| wait.config.name == name && wait.signing_in.is_none())?;
        let (server_url, oauth) = wait.config.oauth()?;
        let (cancel_tx, cancel) = oneshot::channel();
        let ticket = LoginTicket {
            server_url: server_url.to_owned(),
            discovery: wait.discovery.clone(),
            oauth: oauth.clone(),
            attempt,
            cancel,
        };
        wait.signing_in = Some((attempt, cancel_tx));
        wait.error = None;
        state.next_attempt += 1;
        Some(ticket)
    }

    /// ログインをやめます（受け口を閉じ、ログインを待つ状態に戻します）。
    pub(crate) fn cancel_login(&self, name: &str) {
        let mut state = self.state();
        if let Some(wait) = state
            .needs_login
            .iter_mut()
            .find(|wait| wait.config.name == name)
        {
            // 口を落とすと、ログインの仕事がやめる。
            wait.signing_in = None;
            wait.error = None;
        }
    }

    /// ログインが終わった。済んだら待ちを外し、次の依頼で起動します。失敗なら訳を出します。
    /// `attempt` が、いま進んでいるログインの番号でなければ（やめた・やり直した）、何もしません。
    pub(crate) fn finish_login(&self, name: &str, attempt: u64, result: Result<(), AuthError>) {
        let mut state = self.state();
        let Some(index) = state.needs_login.iter().position(|wait| {
            wait.config.name == name
                && wait
                    .signing_in
                    .as_ref()
                    .is_some_and(|(current, _)| *current == attempt)
        }) else {
            return;
        };
        match result {
            Ok(()) => {
                state.needs_login.remove(index);
                state.signed_in.retain(|signed| signed != name);
                state.signed_in.push(name.to_owned());
            }
            Err(error) => {
                let wait = &mut state.needs_login[index];
                wait.signing_in = None;
                wait.error = (error != AuthError::Cancelled).then_some(error);
            }
        }
    }

    /// 前もって決めたクライアントの secret を入れる先（認可サーバーの issuer と client_id）。ログインを待つ間だけ。
    pub(crate) fn client_secret_slot(&self, name: &str) -> Option<(String, String)> {
        let state = self.state();
        let wait = state
            .needs_login
            .iter()
            .find(|wait| wait.config.name == name)?;
        let client_id = wait.config.oauth()?.1.client_id.clone()?;
        Some((wait.discovery.auth.issuer.clone(), client_id))
    }

    /// 動いているサーバーを止めます。前の許しも忘れるので、次の依頼で、また確かめて起動します。
    pub(crate) fn stop(&self, name: &str) {
        let mut state = self.state();
        let stopped: Vec<ServerConfig> = state
            .running
            .iter()
            .map(|running| &running.config)
            .chain(state.approved.iter().map(|(server, _)| server))
            .filter(|server| server.name == name)
            .cloned()
            .collect();
        state.running.retain(|running| running.config.name != name);
        state.approved.retain(|(approved, _)| approved.name != name);
        state.forget_crashes(name);
        AnsweredLaunch::forget(&stopped);
    }

    /// 動いているサーバーを全部止めます（エージェントをアーカイブした・オフラインにしたとき。CLI と同じ扱い）。
    /// 次の依頼で、また確かめて起動します。止めたサーバーの数を返します。
    pub(crate) fn stop_all(&self) -> usize {
        let mut state = self.state();
        // 今まさに起こしているサーバーも、起こし終えたときに足さない（`start` が見る）。
        state.stops += 1;
        let stopped = std::mem::take(&mut state.running);
        stopped.len()
    }

    /// 全部止めた数（`stop_all` のたびに増える）。つなぎ始めた時の数と比べ、止められたら残りを起こさない。
    pub(crate) fn stop_count(&self) -> u64 {
        self.state().stops
    }

    /// 動いているサーバーの数（テストで、止めたかを確かめる）。
    #[cfg(test)]
    pub(crate) fn running_count(&self) -> usize {
        self.state().running.len()
    }

    /// ログアウトを始めます。番号を返すので、終わったら `logged_out` に渡してください。
    pub(crate) fn begin_logout(&self, name: &str) -> u64 {
        let mut state = self.state();
        let seq = state.next_logout;
        state.next_logout += 1;
        state.logouts.retain(|record| record.name != name);
        state.logouts.push(LogoutRecord {
            name: name.to_owned(),
            seq,
            outcome: None,
        });
        seq
    }

    /// ログアウトが終わった。つながりを止め（次の依頼でつなぐと 401 になり、ログインが要る状態になる）、結果を覚えます。
    /// `seq` が、いま進んでいるログアウトの番号でなければ（あとから別のログアウトを始めた・ログインし直した）、捨てます。
    pub(crate) fn logged_out(&self, name: &str, seq: u64, outcome: LogoutOutcome) {
        let mut state = self.state();
        let Some(record) = state
            .logouts
            .iter_mut()
            .find(|record| record.name == name && record.seq == seq)
        else {
            return;
        };
        record.outcome = Some(outcome);
        state.running.retain(|running| running.config.name != name);
    }

    /// ログインが済んだか（済んでいれば `true` を 1 回だけ返します。ログインのカードを外すときに知らせるため）。
    pub(crate) fn take_signed_in(&self, name: &str) -> bool {
        let mut state = self.state();
        let before = state.signed_in.len();
        state.signed_in.retain(|signed| signed != name);
        state.signed_in.len() != before
    }

    /// ログインを待っているサーバーの、カードに出す物。待っていなければ `None`（ログインが済んだ・つなぎ直した）。
    pub(crate) fn login_view(&self, name: &str) -> Option<LoginView> {
        let state = self.state();
        let wait = state
            .needs_login
            .iter()
            .find(|wait| wait.config.name == name)?;
        let (url, _) = wait.config.oauth()?;
        Some(LoginView {
            reason: wait.reason,
            signing_in: wait.signing_in.is_some(),
            error: wait.error.clone(),
            origin: reqwest::Url::parse(url)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_else(|_| url.to_owned()),
            scope: wait.discovery.scope.clone(),
        })
    }

    /// ツールを呼んだあと、つないだあとにログインが切れた（スコープが足りない）と分かったら、
    /// つながりを止めて「ログインが要る」状態に戻します。戻したら `true`（画面にログインのカードを出す）。
    /// つながり（`client`）は、いま動いている物と同じかを `Arc` で比べます（名前が同じでも、つなぎ直したあとの
    /// 別のつながりなら、何もしません）。
    pub(crate) async fn check_login(&self, client: &Arc<Client>) -> bool {
        let Some(challenge) = client.take_login_needed() else {
            return false;
        };
        let config = {
            let mut state = self.state();
            let Some(index) = state
                .running
                .iter()
                .position(|running| Arc::ptr_eq(&running.client, client))
            else {
                return false;
            };
            state.running.remove(index).config
        };
        matches!(
            self.need_login(&config, challenge.as_deref()).await,
            StartError::NeedsLogin(_)
        )
    }

    /// 設定のサーバーごとの、つながりの状態（MCP のパネル）。問題のあるものを先に、あとは名前の順。
    pub(crate) fn status(&self, config: &Config) -> Vec<ServerStatus> {
        let state = self.state();
        let codex = state.codex.iter().map(|(server, _)| server);
        let mut list: Vec<ServerStatus> = config
            .servers
            .iter()
            .chain(codex)
            .map(|server| {
                let codex = state.codex.iter().find(|(known, _)| known == server);
                let running = state
                    .running
                    .iter()
                    .find(|running| &running.config == server);
                let failed = state.failed.iter().find(|(failed, _)| failed == server);
                let login = state.needs_login.iter().find(|wait| &wait.config == server);
                let server_state = if let Some(wait) = login {
                    ServerState::NeedsLogin {
                        reason: wait.reason,
                        signing_in: wait.signing_in.is_some(),
                        error: wait.error.clone(),
                    }
                } else if let Some(running) = running {
                    ServerState::Connected(
                        running
                            .tools
                            .iter()
                            .map(|tool| ToolInfo {
                                name: tool["name"].as_str().unwrap_or_default().to_owned(),
                                read_only: tool["annotations"]["readOnlyHint"] == true,
                                destructive: tool["annotations"]["destructiveHint"] == true,
                            })
                            .collect(),
                    )
                } else if let Some((_, Some(problem))) = codex {
                    ServerState::Failed(problem.clone())
                } else if state.denied.contains(server) {
                    ServerState::Denied
                } else if let Some((_, error)) = failed {
                    ServerState::Failed(error.clone())
                } else if let Some((_, error)) = state
                    .auth_failed
                    .iter()
                    .find(|(failed, _)| failed == server)
                {
                    ServerState::AuthFailed(error.clone())
                } else {
                    ServerState::Waiting
                };
                ServerStatus {
                    name: server.name.clone(),
                    transport: codex.map_or_else(|| server.kind_label(), |_| "Codex"),
                    // つなぎ方の名前は `transport` に出すので、ここには入れない（画面に 2 回出さない）。Codex の側の物は、
                    // つなぐ先が手元の橋渡しなので、その URL の代わりに、どこに登録してある物かを出す。
                    target: codex.map_or_else(
                        || server.remote_detail(),
                        |_| crate::locale::text("codex_mcp_target"),
                    ),
                    state: server_state,
                    oauth_url: server.oauth().map(|(url, _)| url.to_owned()),
                    source: config.source_of(&server.name),
                    logout: state
                        .logouts
                        .iter()
                        .find(|record| record.name == server.name)
                        .and_then(|record| record.outcome.clone()),
                }
            })
            .collect();
        list.extend(config.skipped.iter().map(|(name, reason)| ServerStatus {
            name: name.clone(),
            transport: "",
            target: String::new(),
            state: ServerState::Invalid(reason.clone()),
            oauth_url: None,
            source: config.source_of(name),
            logout: None,
        }));
        let order = |state: &ServerState| match state {
            ServerState::NeedsLogin { .. }
            | ServerState::AuthFailed(_)
            | ServerState::Failed(_)
            | ServerState::Invalid(_) => 0,
            ServerState::Connected(_) => 1,
            ServerState::Waiting => 2,
            ServerState::Denied => 3,
        };
        list.sort_by(|a, b| {
            order(&a.state)
                .cmp(&order(&b.state))
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }

    /// サーバーを起動してツールを取り、使えるようにします。
    /// `ask` は、サーバーからの質問（elicitation）を出す、エージェントの画面への送り口です。
    pub(crate) async fn start(
        &self,
        server: &ServerConfig,
        workspace: &Path,
        ask: Option<crate::runtime::UiSender>,
    ) -> Result<usize, StartError> {
        let asker = ask.map(|tx| (server.name.clone(), tx));
        // 起こし始めたときの「全部止めた」数（つないでいる間にアーカイブ・オフラインで止められたら、足さずに止める）。
        let stops = self.state().stops;
        let options = self.start_options(server);
        let client = match Client::start(server, workspace, asker, options).await {
            Ok(client) => client,
            Err(StartError::NeedsLogin(challenge)) => {
                return Err(self.need_login(server, challenge.as_deref()).await);
            }
            // OAuth の歯止めで止めた訳は、画面に出すために覚える。
            Err(StartError::Auth(error)) => {
                let mut state = self.state();
                state
                    .auth_failed
                    .retain(|(failed, _)| failed.name != server.name);
                state.auth_failed.push((server.clone(), error.clone()));
                return Err(StartError::Auth(error));
            }
            Err(error) => return Err(error),
        };
        let known = self
            .state()
            .known
            .iter()
            .find(|(name, _)| name == &server.name)
            .map(|(_, known)| known.clone());
        if let Some(known) = known {
            client.remember_values(known);
        }
        // 取り始める前の知らせの番号。取っている間に届いた知らせは、次に取り直す。
        let tools_seen = client.tools_seq();
        let tools = client.list_tools().await?;
        let count = tools.len();
        // prompts は、取れなくてもつなぐ（ツールは使える。次の知らせでまた取り直す）。
        let prompts_seen = client.prompts_seq();
        let prompts = client.list_prompts().await.unwrap_or_default();
        // resources も（入力欄の `@` の候補）。取れなくてもつなぐ。
        let resources_seen = client.resources_seq();
        let resources = client.list_resource_entries().await.unwrap_or_default();
        let mut state = self.state();
        // 起こしている間に全部止められた（エージェントをアーカイブした・オフラインにした）なら、足さない（つながりは
        // ここで落として止める）。
        if state.stops != stops {
            return Ok(0);
        }
        state
            .running
            .retain(|running| running.config.name != server.name);
        state
            .failed
            .retain(|(failed, _)| failed.name != server.name);
        state.running.push(Running {
            config: server.clone(),
            client: Arc::new(client),
            tools,
            tools_seen,
            refresh_failures: 0,
            prompts,
            prompts_seen,
            resources,
            resources_seen,
        });
        state
            .running
            .sort_by(|a, b| a.config.name.cmp(&b.config.name));
        Ok(count)
    }

    /// 401 を返したサーバーの認可サーバーを探し、ログインを待つ印を付けます。探せなければ、起動できなかった扱いです。
    async fn need_login(&self, server: &ServerConfig, challenge: Option<&str>) -> StartError {
        let Some((url, oauth)) = server.oauth() else {
            return StartError::Failed(LOGIN_NEEDED.to_owned());
        };
        let found = match mcp_auth::metadata_client() {
            Ok(http) => mcp_auth::discover(&http, url, challenge, oauth).await,
            Err(_) => Err(AuthError::Unreachable),
        };
        let mut state = self.state();
        state
            .auth_failed
            .retain(|(failed, _)| failed.name != server.name);
        match found {
            Ok(discovery) => {
                state
                    .needs_login
                    .retain(|wait| wait.config.name != server.name);
                state
                    .failed
                    .retain(|(failed, _)| failed.name != server.name);
                let reason = if challenge.is_some_and(mcp_auth::insufficient_scope) {
                    LoginReason::MoreScope
                } else {
                    LoginReason::Required
                };
                // ログインし直すのを待つ間は、前のログアウトの結果も、前のログインが済んだ知らせも出さない。
                state.logouts.retain(|record| record.name != server.name);
                state.signed_in.retain(|name| name != &server.name);
                state.needs_login.push(LoginWait {
                    config: server.clone(),
                    discovery: Arc::new(discovery),
                    reason,
                    sign_ins: mcp_auth::sign_in_count(url),
                    signing_in: None,
                    error: None,
                });
                StartError::NeedsLogin(None)
            }
            Err(error) => {
                state.auth_failed.push((server.clone(), error.clone()));
                StartError::Auth(error)
            }
        }
    }

    /// ツールの一覧が変わったと知らせたサーバーの一覧を取り直します（`notifications/tools/list_changed`）。
    /// 取り直したサーバーがあれば `true`（モデルに渡すツールの一覧を作り直す）。
    ///
    /// - 古い答えで上書きしない: 取り始めたときの知らせの番号を持って取り、入れるときに、いまの一覧が映している番号より
    ///   新しいときだけ入れる（あとから取り始めた取り直しが先に入っていれば、こちらは捨てる）。
    /// - 止めた・つなぎ直したサーバーの古い一覧は入れない（つながりを `Arc` で比べる）。
    /// - 取れなかったら、印（番号）を戻したままにして、次の依頼の前にもう一度取り直す。続けて
    ///   `MAX_TOOL_REFRESH_TRIES` 回だけ失敗したら諦め、次の知らせを待つ（止まない失敗で、依頼ごとに待たせないため）。
    /// - 間引きはしない: 呼ぶのはモデルへの依頼の前に 1 回だけで、取り直すのは知らせの届いたサーバーだけなので、
    ///   知らせが続いても、取り直しは依頼の数より増えない。
    /// - prompts の一覧が変わった知らせ（`notifications/prompts/list_changed`）も、ここで取り直す（`refresh_changed_prompts`）。
    pub(crate) async fn refresh_changed_tools(&self) -> bool {
        self.refresh_changed_prompts().await;
        self.refresh_tools_only().await
    }

    /// prompts か resources の一覧が変わったと知らせたのに、まだ取り直していないサーバーがあるか（入力欄の `/`・`@` の
    /// 候補を取り直す合図）。
    pub(crate) fn prompts_stale(&self) -> bool {
        self.state().running.iter().any(|running| {
            running.client.prompts_seq() > running.prompts_seen
                || running.client.resources_seq() > running.resources_seen
        })
    }

    /// 入力欄の候補のために、prompts の一覧を取り直します。もう取り直している途中なら何もしません（`false`）。
    pub(crate) async fn refresh_prompts_for_input(&self) -> bool {
        if self.prompts_refreshing.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.refresh_changed_prompts().await;
        self.prompts_refreshing.store(false, Ordering::Release);
        true
    }

    /// prompts（と resources）の一覧が変わったと知らせたサーバーの一覧を取り直します。古い答えで上書きしないのは
    /// ツールと同じです。取れなかったら、前の一覧を残し（Claude Code と同じ）、この知らせまでは見たことにします
    /// （次の知らせで取り直す）。
    async fn refresh_changed_prompts(&self) {
        self.refresh_changed_resources().await;
        let changed: Vec<(Arc<Client>, u64)> = self
            .state()
            .running
            .iter()
            .filter_map(|running| {
                let seq = running.client.prompts_seq();
                (seq > running.prompts_seen).then(|| (running.client.clone(), seq))
            })
            .collect();
        for (client, seq) in changed {
            let listed = client.list_prompts().await;
            let mut state = self.state();
            let Some(running) = state
                .running
                .iter_mut()
                .find(|running| Arc::ptr_eq(&running.client, &client))
            else {
                continue;
            };
            if running.prompts_seen >= seq {
                continue;
            }
            if let Ok(prompts) = listed {
                running.prompts = prompts;
            }
            running.prompts_seen = seq;
        }
    }

    /// resources の一覧が変わったと知らせたサーバーの一覧を取り直します（`notifications/resources/list_changed`。
    /// 入力欄の `@` の候補。取り直し方は prompts と同じ）。
    async fn refresh_changed_resources(&self) {
        let changed: Vec<(Arc<Client>, u64)> = self
            .state()
            .running
            .iter()
            .filter_map(|running| {
                let seq = running.client.resources_seq();
                (seq > running.resources_seen).then(|| (running.client.clone(), seq))
            })
            .collect();
        for (client, seq) in changed {
            let listed = client.list_resource_entries().await;
            let mut state = self.state();
            let Some(running) = state
                .running
                .iter_mut()
                .find(|running| Arc::ptr_eq(&running.client, &client))
            else {
                continue;
            };
            if running.resources_seen >= seq {
                continue;
            }
            if let Ok(resources) = listed {
                running.resources = resources;
            }
            running.resources_seen = seq;
        }
    }

    /// 入力欄の `@` で選べる resources（つないだサーバーの物。サーバーの名前の順）。
    pub(crate) fn resource_refs(&self) -> Vec<ResourceRef> {
        self.state()
            .running
            .iter()
            .flat_map(|running| {
                running.resources.iter().filter_map(|resource| {
                    let text =
                        |field: &str| resource[field].as_str().unwrap_or_default().to_owned();
                    Some(ResourceRef {
                        server: running.config.name.clone(),
                        uri: resource["uri"].as_str()?.to_owned(),
                        name: text("name"),
                        description: tools::truncate_chars(
                            resource["description"].as_str().unwrap_or_default(),
                            MAX_RESOURCE_DESCRIPTION_CHARS,
                        ),
                    })
                })
            })
            .collect()
    }

    /// prompts を出す、動いているサーバーの prompts（入力欄の `/` の候補。サーバーの名前の順）。
    /// サーバーの名前の字を `_` にして打つ名前がぶつかったら（`a b` と `a_b` など）、黙って消さず、ログに残し、あとの
    /// サーバー（名前の順）のサーバーの部分に `_2`・`_3`… を足して区別します。
    pub(crate) fn prompts(&self) -> Vec<McpPrompt> {
        let (entries, configured): (Vec<McpPrompt>, Vec<String>) = {
            let state = self.state();
            let entries = state
                .running
                .iter()
                .flat_map(|running| {
                    running
                        .prompts
                        .iter()
                        .filter_map(|prompt| prompt_entry(&running.config.name, prompt))
                })
                .collect();
            (entries, state.configured.clone())
        };
        distinct_commands(entries, &configured, &mut |original, renamed| {
            // 同じぶつかりは 1 度だけ書く（候補を作るたびに呼ばれる）。
            if lock(&self.collisions_logged).insert(renamed.command.clone()) {
                eprintln!(
                    "MCP プロンプトの名前 /{original} がほかのサーバーと重複したため、サーバー「{}」のプロンプトを /{} に変更しました",
                    renamed.server, renamed.command
                );
            }
        })
    }

    /// 動いているサーバー `server` のつながり。
    pub(crate) fn client_of(&self, server: &str) -> Option<Arc<Client>> {
        self.state()
            .running
            .iter()
            .find(|running| running.config.name == server)
            .map(|running| running.client.clone())
    }

    async fn refresh_tools_only(&self) -> bool {
        let changed: Vec<(Arc<Client>, u64)> = self
            .state()
            .running
            .iter()
            .filter_map(|running| {
                let seq = running.client.tools_seq();
                (seq > running.tools_seen).then(|| (running.client.clone(), seq))
            })
            .collect();
        let mut refreshed = false;
        for (client, seq) in changed {
            let listed = client.list_tools().await;
            let mut state = self.state();
            let Some(running) = state
                .running
                .iter_mut()
                .find(|running| Arc::ptr_eq(&running.client, &client))
            else {
                continue;
            };
            match listed {
                // 取っている間に、より新しい知らせの一覧が入っていたら、こちらは古いので捨てる。
                Ok(_) if running.tools_seen >= seq => {}
                Ok(tools) => {
                    running.tools = tools;
                    running.tools_seen = seq;
                    running.refresh_failures = 0;
                    refreshed = true;
                }
                Err(_) => {
                    running.refresh_failures += 1;
                    if running.refresh_failures >= MAX_TOOL_REFRESH_TRIES {
                        // 諦めて、この知らせまでは見たことにする（次の知らせでまた取り直す）。
                        running.tools_seen = running.tools_seen.max(seq);
                        running.refresh_failures = 0;
                    }
                }
            }
        }
        refreshed
    }

    /// 動いているサーバーの名前。
    pub(crate) fn running(&self) -> Vec<String> {
        self.state()
            .running
            .iter()
            .map(|running| running.config.name.clone())
            .collect()
    }

    /// モデルに渡す、すべての MCP のツール。
    pub(crate) fn tools(&self) -> Vec<McpTool> {
        let state = self.state();
        let pairs: Vec<(&str, &str)> = state
            .running
            .iter()
            .flat_map(|running| {
                running.tools.iter().map(|tool| {
                    (
                        running.config.name.as_str(),
                        tool["name"].as_str().unwrap_or_default(),
                    )
                })
            })
            .collect();
        let mut names = tool_names(&pairs).into_iter();
        let (upfront_chars, searched_chars) =
            description_limits(std::env::var(DESCRIPTION_LENGTH_VAR).ok().as_deref());
        let mut list = Vec::new();
        for running in &state.running {
            let always_load = state
                .always_load
                .iter()
                .find(|(server, _)| server == &running.config.name)
                .map(|(_, always)| *always);
            for tool in &running.tools {
                let tool_name = tool["name"].as_str().unwrap_or_default();
                let name = names.next().unwrap_or_default();
                // 設定の画面で「渡さない」にしたツールは、渡さず、探しても出さず、呼べない。
                if state.tools_off.contains(&crate::permission::mcp_tool_id(
                    &running.config.name,
                    tool_name,
                )) {
                    continue;
                }
                let mut description = tool["description"].as_str().unwrap_or_default().to_owned();
                if description.is_empty() {
                    description = tool["title"].as_str().unwrap_or(tool_name).to_owned();
                }
                let parameters = match &tool["inputSchema"] {
                    schema @ Value::Object(_) => schema.clone(),
                    _ => json!({ "type": "object", "properties": {} }),
                };
                let definition = |limit: usize| {
                    let description = format!(
                        "[MCP server \"{}\", tool \"{tool_name}\"] {}",
                        running.config.name,
                        tools::truncate_chars(&description, limit)
                    );
                    json!({
                        "type": "function",
                        "function": { "name": name, "description": description, "parameters": parameters },
                    })
                };
                list.push(McpTool {
                    definition: definition(upfront_chars),
                    searched_definition: definition(searched_chars),
                    name,
                    server: running.config.name.clone(),
                    tool: tool_name.to_owned(),
                    always_load,
                });
            }
        }
        list
    }

    /// resources を出す、動いているサーバー（名前とつながり。名前の順）。
    pub(crate) fn resource_servers(&self) -> Vec<(String, Arc<Client>)> {
        let state = self.state();
        let mut servers: Vec<(String, Arc<Client>)> = state
            .running
            .iter()
            .filter(|running| running.client.offers_resources())
            .map(|running| (running.config.name.clone(), running.client.clone()))
            .collect();
        servers.sort_by(|a, b| a.0.cmp(&b.0));
        servers
    }

    /// 探して読んだ数の印（探して読むたびに増える。ループが一覧を作り直す合図）。
    pub(crate) fn loaded_seq(&self) -> u64 {
        self.state().loaded_seq
    }

    /// 探して読んだツールの覚えと、「探して読む形に入った」の印を消します。エージェントの接続を替えたときに
    /// 呼びます（`TanacodeApp::set_agent_connection`）。会話を縮めたときは残します（縮めても同じ会話で、読んだ
    /// ツールの定義は前もって渡し続ける）。tanacode-ex には会話だけを新しくする /clear は無く、新しいエージェントは
    /// 新しい hub を持つので、覚えは引き継がない。
    pub(crate) fn forget_loaded(&self) {
        let mut state = self.state();
        state.loaded.clear();
        state.search_on = false;
        state.loaded_seq += 1;
    }

    /// 設定の画面で「渡さない」にしたツール（`permission::mcp_tool_id` の形）を入れ直します。
    pub(crate) fn set_tools_off<'a>(&self, off: impl IntoIterator<Item = &'a String>) {
        self.state().tools_off = off.into_iter().cloned().collect();
    }

    /// 前もって渡すツールと、探して読むツールに分けます（Claude Code の Tool Search と同じ考え）。
    /// - `ToolSearch::Never`: 全部を前もって渡す。
    /// - `ToolSearch::Always`: 探して読む。
    /// - `ToolSearch::Auto(割合)`: 前もって渡す説明の合計（トークンの見積もり）が、コンテキスト `window` のその割合
    ///   以上なら探して読む。一度入ったら、合計が下回っても入ったまま（Claude Code と同じ）。
    /// - サーバーの `alwaysLoad: true` は、いつも前もって渡す。`false` は、`Never` でなければ探して読む。
    /// - この会話で探して読んだツールは、前もって渡す。
    pub(crate) fn offered(&self, window: usize, mode: ToolSearch) -> Offered {
        let tools = self.tools();
        let mut state = self.state();
        if mode == ToolSearch::Never {
            return Offered {
                upfront: tools,
                deferred: Vec::new(),
            };
        }
        let deferrable = |tool: &McpTool, state: &HubState| {
            tool.always_load != Some(true)
                && !state
                    .loaded
                    .contains(&(tool.server.clone(), tool.tool.clone()))
        };
        let search = match mode {
            ToolSearch::Never => false,
            ToolSearch::Always => true,
            ToolSearch::Auto(percent) => {
                let total: usize = tools
                    .iter()
                    .filter(|tool| tool.always_load.is_none() && deferrable(tool, &state))
                    .map(|tool| crate::compact::estimate_text(&tool.definition.to_string()))
                    .sum();
                if total * 100 >= window * usize::from(percent) && total > 0 {
                    state.search_on = true;
                }
                state.search_on
            }
        };
        let mut offered = Offered::default();
        for tool in tools {
            let defer = deferrable(&tool, &state) && (search || tool.always_load == Some(false));
            if defer {
                offered.deferred.push(tool);
            } else {
                offered.upfront.push(tool);
            }
        }
        offered
    }

    /// ツールを探し、見つけた物をこの会話で読んだことにします（次のモデルへの依頼から前もって渡す）。
    /// `query` は、`select:名前,名前`（見せる名前で選ぶ）か、言葉（名前と説明に含まれる数で並べる）。`allowed` で、
    /// 人格の定義で使えるツールだけに絞ります。見つけた物の、長めの説明の定義を返します。
    pub(crate) fn search(
        &self,
        query: &str,
        max_results: Option<usize>,
        allowed: &dyn Fn(&McpTool) -> bool,
    ) -> Vec<Value> {
        let limit = max_results
            .unwrap_or(DEFAULT_SEARCH_RESULTS)
            .clamp(1, MAX_SEARCH_RESULTS);
        let tools: Vec<McpTool> = self
            .tools()
            .into_iter()
            .filter(|tool| allowed(tool))
            .collect();
        let found: Vec<McpTool> = match query.trim().strip_prefix("select:") {
            Some(names) => {
                // 名前で選んだ物は、選んだ数だけ返す（数の上限で黙って切らない）。
                let wanted: Vec<&str> = names
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .collect();
                tools
                    .into_iter()
                    .filter(|tool| wanted.contains(&tool.name.as_str()))
                    .collect()
            }
            None => {
                let words: Vec<String> = query
                    .split_whitespace()
                    .map(str::to_lowercase)
                    .filter(|word| !word.is_empty())
                    .collect();
                let mut scored: Vec<(usize, McpTool)> = tools
                    .into_iter()
                    .filter_map(|tool| {
                        let name = format!("{} {}", tool.name, tool.server).to_lowercase();
                        let description = tool.searched_definition["function"]["description"]
                            .as_str()
                            .unwrap_or_default()
                            .to_lowercase();
                        // 名前に含まれる言葉は、説明に含まれる言葉より重く数える。
                        let score: usize = words
                            .iter()
                            .map(|word| {
                                2 * usize::from(name.contains(word.as_str()))
                                    + usize::from(description.contains(word.as_str()))
                            })
                            .sum();
                        (score > 0).then_some((score, tool))
                    })
                    .collect();
                // 点の高い順、同じなら名前の順（並びを決まった物にする）。
                scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
                scored
                    .into_iter()
                    .take(limit)
                    .map(|(_, tool)| tool)
                    .collect()
            }
        };
        let mut state = self.state();
        for tool in &found {
            state
                .loaded
                .insert((tool.server.clone(), tool.tool.clone()));
        }
        if !found.is_empty() {
            state.loaded_seq += 1;
        }
        found
            .into_iter()
            .map(|tool| tool.searched_definition)
            .collect()
    }

    /// 続けて終了したため、もう起動し直さないサーバーの名前。
    pub(crate) fn given_up(&self) -> Vec<String> {
        self.state()
            .crashes
            .iter()
            .filter(|crash| crash.count >= MAX_CRASHES)
            .map(|crash| crash.config.name.clone())
            .collect()
    }

    /// 終了したサーバーが渡していたツールの名前なら、そのサーバーの名前。
    pub(crate) fn stopped_server_of(&self, tool: &str) -> Option<String> {
        self.state()
            .crashes
            .iter()
            .find(|crash| crash.tools.iter().any(|name| name == tool))
            .map(|crash| crash.config.name.clone())
    }

    /// モデルが呼んだ名前から、サーバーとツールを探します。
    pub(crate) fn find(&self, name: &str) -> Option<(McpTool, Arc<Client>)> {
        let tool = self.tools().into_iter().find(|tool| tool.name == name)?;
        let client = self
            .state()
            .running
            .iter()
            .find(|running| running.config.name == tool.server)?
            .client
            .clone();
        Some((tool, client))
    }
}

/// `(サーバー, ツール)` の元の名前の並びから、モデルに見せる名前を、並びと同じ順で決めます。
/// 重なった組は、どれも（先に来た物も）元の名前から作った印を付けるので、起動の順で名前が変わりません。
fn tool_names(pairs: &[(&str, &str)]) -> Vec<String> {
    let bases: Vec<String> = pairs
        .iter()
        .map(|(server, tool)| base_name(server, tool))
        .collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for base in &bases {
        *counts.entry(base.as_str()).or_default() += 1;
    }
    let mut names: Vec<Option<String>> = bases
        .iter()
        .map(|base| (counts[base.as_str()] == 1).then(|| base.clone()))
        .collect();
    let mut used: HashSet<String> = names.iter().flatten().cloned().collect();
    // 重なった物は、元の名前の順に印を付ける（印がさらに重なるのは稀。そのときも順に頼らない）。
    let mut clashing: Vec<usize> = (0..pairs.len()).filter(|&i| names[i].is_none()).collect();
    clashing.sort_by(|&a, &b| pairs[a].cmp(&pairs[b]));
    for index in clashing {
        let (server, tool) = pairs[index];
        let mut seed = format!("{server}\u{0}{tool}");
        loop {
            let suffix = format!("_{:06x}", short_hash(&seed));
            let name: String = bases[index]
                .chars()
                .take(MAX_NAME_CHARS - suffix.len())
                .chain(suffix.chars())
                .collect();
            if used.insert(name.clone()) {
                names[index] = Some(name);
                break;
            }
            seed.push('\u{0}');
        }
    }
    names.into_iter().flatten().collect()
}

/// `mcp__サーバー__ツール` を、どの Provider にも通る名前（印を付ける前）にします。
fn base_name(server: &str, tool: &str) -> String {
    let clean = |text: &str| -> String {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let (server, tool) = (clean(server), clean(tool));
    let full = format!("mcp__{server}__{tool}");
    // 長すぎるときは、サーバーの名前の側を先に縮める（モデルが選ぶ手がかりになるツールの名前を残す）。
    if full.chars().count() <= MAX_NAME_CHARS {
        return full;
    }
    let server: String = server.chars().take(MAX_SERVER_CHARS_IN_NAME).collect();
    format!("mcp__{server}__{tool}")
        .chars()
        .take(MAX_NAME_CHARS)
        .collect()
}

/// 縮めた名前で、サーバーの名前に残す字の数。
const MAX_SERVER_CHARS_IN_NAME: usize = 12;
/// FNV-1a（32 ビット）の初めの値と掛ける数。
const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;
/// 印に使う下のビット（24 ビット = 16 進 6 桁）。
const SHORT_HASH_MASK: u32 = 0x00ff_ffff;

/// 名前の重なりを分ける短い印（FNV-1a の下 24 ビット。実行ごとに変わらない）。重なりの印は、整える前の元の名前から
/// 作る（`do.it` と `do it` のように、整えると同じになる物を分ける）。
fn short_hash(text: &str) -> u32 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in text.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash & SHORT_HASH_MASK
}

#[cfg(test)]
impl McpHub {
    /// GET の知らせの流れの待ちを短くした hub（時間に頼らずに、開き直しを確かめるため）。
    pub(crate) fn with_listen_limits(limits: ListenLimits) -> Self {
        Self {
            listen_limits: limits,
            ..Self::default()
        }
    }

    /// 画面の写真用: つながっているサーバー `server` の resources を、`resources`（`resources/list` の 1 件の形）にします。
    #[cfg(test)]
    pub(crate) fn set_resources_for_test(&self, server: &str, resources: Vec<Value>) {
        if let Some(running) = self
            .state()
            .running
            .iter_mut()
            .find(|running| running.config.name == server)
        {
            running.resources = resources;
        }
    }

    /// 画面の写真用: つながっているサーバー `server` の prompts を、`prompts`（`prompts/list` の 1 件の形）にします。
    #[cfg(test)]
    pub(crate) fn set_prompts_for_test(&self, server: &str, prompts: Vec<Value>) {
        if let Some(running) = self
            .state()
            .running
            .iter_mut()
            .find(|running| running.config.name == server)
        {
            running.prompts = prompts;
        }
    }

    /// 画面の写真用: `config` のサーバーが、`tools`（`tools/list` の 1 件の形）を持ってつながっている状態にします。
    /// プロセスは起こさず、本物の通信もしません（つながりの中身は、使われない作り物）。
    pub(crate) fn connected_for_test(&self, config: ServerConfig, tools: Vec<Value>) {
        // つながりは裏の仕事を持つので、写真のあいだ動く実行の場を置いておく。
        let runtime = Box::leak(Box::new(
            tokio::runtime::Runtime::new().expect("写真の実行の場"),
        ));
        let _enter = runtime.enter();
        let inner = Inner::new(
            Link::Http {
                http: HttpClients::new().expect("HTTP の作り物"),
                url: "http://127.0.0.1:9/mcp".to_owned(),
                headers: Mutex::default(),
                session: Mutex::default(),
                protocol: Mutex::default(),
                auth: None,
            },
            Pending::default(),
            None,
        );
        self.state().running.push(Running {
            config,
            client: Arc::new(Client {
                inner,
                _child: None,
                started: Instant::now(),
            }),
            tools,
            tools_seen: 0,
            refresh_failures: 0,
            prompts: Vec::new(),
            prompts_seen: 0,
            resources: Vec::new(),
            resources_seen: 0,
        });
    }

    /// テストと画面の写真用: `name`（`url` の Streamable HTTP のサーバー）が、ログインを待つ状態にします。
    /// 本物の通信はしません。返すのは、そのサーバーの設定です。
    pub(crate) fn wait_login_for_test(
        &self,
        name: &str,
        url: &str,
        reason: LoginReason,
        scope: Option<&str>,
    ) -> ServerConfig {
        let config = ServerConfig {
            name: name.to_owned(),
            transport: Transport::Http {
                url: url.to_owned(),
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let issuer = reqwest::Url::parse(url)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default();
        let discovery = Discovery {
            resource: url.to_owned(),
            auth: mcp_auth::AuthServer {
                issuer: issuer.clone(),
                authorization_endpoint: format!("{issuer}/authorize"),
                token_endpoint: format!("{issuer}/token"),
                registration_endpoint: None,
                scopes_supported: Vec::new(),
                auth_methods: Vec::new(),
                iss_supported: false,
                revocation_endpoint: None,
            },
            scope: scope.map(str::to_owned),
        };
        self.state().needs_login.push(LoginWait {
            config: config.clone(),
            discovery: Arc::new(discovery),
            reason,
            sign_ins: mcp_auth::sign_in_count(url),
            signing_in: None,
            error: None,
        });
        config
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// テスト用の MCP サーバー（python3 で動かす）。`echo` と `fail` のツールを持ちます。
    pub(crate) const FAKE_SERVER: &str = r#"
import json, sys
grown = False
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {"listChanged": True}}, "serverInfo": {"name": "fake", "version": "0"}}
    elif method == "tools/list":
        if msg.get("params", {}).get("cursor") == "2":
            result = {"tools": [{"name": "fail", "inputSchema": {"type": "object"}}]}
        else:
            tools = [{"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]
            if grown:
                tools.append({"name": "extra", "inputSchema": {"type": "object"}})
            result = {"tools": tools, "nextCursor": "2"}
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"].get("arguments", {})
        if name == "echo":
            # "grow" と頼まれたら、ツールを 1 つ足し、一覧が変わったと知らせてから答える。
            if args.get("text") == "grow":
                grown = True
                print(json.dumps({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}), flush=True)
            result = {"content": [{"type": "text", "text": "echo: " + args.get("text", "")}]}
        else:
            result = {"content": [{"type": "text", "text": "boom"}], "isError": True}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": "no"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;

    /// テスト用の、resources を出す MCP サーバー（python3 で動かす）。一覧は 2 ページに分けて返します。
    /// - `docs://readme`: 文。`docs://logo`: PNG（1x1）。`docs://data`: 画像でないバイナリ。
    pub(crate) const RESOURCE_SERVER: &str = r#"
import json, sys
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
added = False
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    params = msg.get("params", {})
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"resources": {"listChanged": True}}, "serverInfo": {"name": "docs", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": []}
    elif method == "tools/call":
        # resources を足して、一覧が変わったと知らせる（テストで取り直しを確かめる）。
        added = True
        print(json.dumps({"jsonrpc": "2.0", "method": "notifications/resources/list_changed"}), flush=True)
        result = {"content": [{"type": "text", "text": "added"}]}
    elif method == "resources/list":
        if params.get("cursor") == "2":
            result = {"resources": [{"uri": "docs://logo", "name": "logo", "mimeType": "image/png"}, {"uri": "docs://data", "name": "data", "mimeType": "application/octet-stream"}, {"uri": "ui://panel", "name": "panel", "mimeType": "text/html;profile=mcp-app"}] + ([{"uri": "docs://new", "name": "new"}] if added else [])}
        else:
            result = {"resources": [{"uri": "docs://readme", "name": "readme", "mimeType": "text/plain", "description": "How to use"}], "nextCursor": "2"}
    elif method == "resources/read":
        uri = params["uri"]
        if uri == "docs://readme":
            contents = [{"uri": uri, "mimeType": "text/plain", "text": "README: hello"}]
        elif uri == "docs://logo":
            contents = [{"uri": uri, "mimeType": "image/png", "blob": PNG}]
        else:
            contents = [{"uri": uri, "mimeType": "application/octet-stream", "blob": "AAAAAAAA"}]
        result = {"contents": contents}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": "no"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;

    /// テスト用の、prompts を出す MCP サーバー（python3 で動かす）。一覧は 2 ページに分けて返します。
    /// - `review`: 引数 `pr`（必須）と `focus`。答えは人の発言（引数を埋めた文と、埋め込んだ resource と画像）と、
    ///   モデルの発言。
    /// - `hello`: 引数なし。ツール `change` を呼ぶと、`later` を足して `notifications/prompts/list_changed` を送る。
    pub(crate) const PROMPT_SERVER: &str = r#"
import json, sys
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
later = False
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    params = msg.get("params", {})
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}, "prompts": {"listChanged": True}}, "serverInfo": {"name": "pr", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "change", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        later = True
        print(json.dumps({"jsonrpc": "2.0", "method": "notifications/prompts/list_changed"}), flush=True)
        result = {"content": [{"type": "text", "text": "changed"}]}
    elif method == "prompts/list":
        if params.get("cursor") == "2":
            result = {"prompts": [{"name": "hello"}] + ([{"name": "later"}] if later else [])}
        else:
            result = {"prompts": [{"name": "review", "description": "Review a PR", "arguments": [{"name": "pr", "required": True}, {"name": "focus"}]}], "nextCursor": "2"}
    elif method == "prompts/get" and params["name"] == "hang":
        # 答えない（取る途中で止めるテスト）。届いた印のファイルを置く。
        open("hang_seen", "w").close()
        continue
    elif method == "prompts/get" and params["name"] == "broken":
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32000, "message": "prompt is broken"}}), flush=True)
        continue
    elif method == "prompts/get":
        args = params.get("arguments", {})
        if params["name"] == "review":
            messages = [
                {"role": "user", "content": {"type": "text", "text": "Review PR %s (focus: %s)" % (args.get("pr"), args.get("focus", "-"))}},
                {"role": "user", "content": {"type": "resource", "resource": {"uri": "pr://diff", "text": "the diff"}}},
                {"role": "user", "content": {"type": "image", "data": PNG, "mimeType": "image/png"}},
                {"role": "user", "content": {"type": "resource", "resource": {"uri": "pr://shot", "mimeType": "image/png", "blob": PNG}}},
                {"role": "assistant", "content": {"type": "text", "text": "I will look."}},
            ]
        else:
            messages = [{"role": "user", "content": {"type": "text", "text": "hello"}}]
        result = {"messages": messages}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": "no"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;

    #[test]
    fn 入力欄の_at_サーバー_uri_を_句読点や括弧や日本語の手前で切って拾う() {
        let mentions = |text: &str| -> Vec<String> {
            parse_resource_mentions(text)
                .iter()
                .map(ResourceMention::text)
                .collect()
        };
        assert_eq!(
            mentions(
                "見て @docs:docs://readme と @github:issue://123、@docs:docs://readme もう一度"
            ),
            ["docs:docs://readme", "github:issue://123"]
        );
        // 全角・半角の括弧、日本語がすぐ続く、終わりの句読点。
        assert_eq!(
            mentions(
                "（@docs:docs://x）(@docs:docs://y) @github:issue://123を見て @docs:docs://z."
            ),
            [
                "docs:docs://x",
                "docs:docs://y",
                "github:issue://123",
                "docs:docs://z"
            ]
        );
        // `scheme://` の無い物（ファイルの `@パス:行`）・メールアドレス・`@` だけは拾わない。
        assert!(mentions("@src/main.rs:10 a@docs:docs://x @ @:x://1").is_empty());
    }

    #[test]
    fn 空白入りの名前は_入れる形と拾う形がそろう() {
        // 候補から選ぶと、ファイルと同じ `file_ref::complete` で入れる（空白を含めば `@"…"`）。
        let chosen = ResourceMention {
            server: "my docs".to_owned(),
            uri: "docs://read me".to_owned(),
        };
        let mut input = "見て @my".to_owned();
        let (at, _) = crate::file_ref::partial(&input).unwrap();
        crate::file_ref::complete(&mut input, at, &chosen.text());
        assert_eq!(input, "見て @\"my docs:docs://read me\" ");
        assert_eq!(parse_resource_mentions(&input), [chosen]);
        // 日本語・括弧・引用符・終わりの句読点を含む URI も、拾う側が読み戻せないので囲み、往復でそろう。
        // 囲まなくても読み戻せる物は、囲まない。
        for (server, uri, quoted) in [
            ("fs", "file:///資料/仕様.md", true),
            ("x", "file:///a/report(1).md", true),
            ("x", "file:///a/it's.md", true),
            // `"` と `\` を含む物も、`\"`・`\\` と書いて往復する。
            ("x", "file:///a/\"quoted\".md", true),
            ("x", "file:///a/back\\slash\".md", true),
            ("my docs", "docs://a\"b", true),
            ("x", "file:///a/end.", true),
            ("github", "issue://123", false),
        ] {
            let chosen = ResourceMention {
                server: server.to_owned(),
                uri: uri.to_owned(),
            };
            assert_eq!(mention_needs_quotes(&chosen.text()), quoted, "{uri}");
            let mut input = "見て @x".to_owned();
            let (at, _) = crate::file_ref::partial(&input).unwrap();
            crate::file_ref::complete(&mut input, at, &chosen.text());
            assert_eq!(input.contains("@\""), quoted, "{input}");
            assert_eq!(parse_resource_mentions(&input), [chosen], "{input}");
        }
        // ファイルのパスには当てない（`サーバー:scheme://…` の形でない）。
        assert!(!mention_needs_quotes("src/資料(1).md"));
    }

    #[tokio::test]
    async fn 起こしている間に全部止めたら_起こし終えても足さない() {
        require_python();
        // initialize を受けたら印のファイルを置き、`go` ができるまで答えない。
        const SLOW_SERVER: &str = r#"
import json, os, sys, time
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        open("init_seen", "w").close()
        while not os.path.exists("go"):
            time.sleep(0.01)
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "slow", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": []}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("slow.py"), SLOW_SERVER).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            json!({ "mcpServers": { "slow": { "command": "python3", "args": ["slow.py"] } } })
                .to_string(),
        )
        .unwrap();
        let hub = Arc::new(McpHub::default());
        let server = hub.sync(&load(dir.path())).remove(0);
        let starting = {
            let hub = hub.clone();
            let workspace = dir.path().to_path_buf();
            tokio::spawn(async move { hub.start(&server, &workspace, None).await })
        };
        // サーバーが initialize を受けた（起こしている途中）合図を待つ。
        tokio::time::timeout(Duration::from_secs(20), async {
            while !dir.path().join("init_seen").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("initialize が届く");
        // その間にアーカイブ・オフラインで全部止めた。
        hub.stop_all();
        std::fs::write(dir.path().join("go"), "").unwrap();
        let started = tokio::time::timeout(Duration::from_secs(20), starting)
            .await
            .expect("起こし終える")
            .unwrap();
        assert!(matches!(started, Ok(0)), "{started:?}");
        assert_eq!(hub.running_count(), 0);
    }

    #[test]
    fn サーバーの名前を変えて打つ名前がぶつかったら_消さずに区別できる名前で出す() {
        let entry = |server: &str| prompt_entry(server, &json!({"name": "review"})).unwrap();
        // 設定にあるサーバー（名前の順は "a b" < "a.b" < "a_b"）。
        let configured: Vec<String> = ["a_b", "a b", "a.b", "c"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let mut renamed = Vec::new();
        let prompts = distinct_commands(
            vec![entry("a b"), entry("a_b"), entry("a.b"), entry("c")],
            &configured,
            &mut |original, prompt| renamed.push((original.to_owned(), prompt.command.clone())),
        );
        // 付け直した物は、ログに残すために渡す。
        assert_eq!(
            renamed,
            [
                (
                    "mcp__a_b__review".to_owned(),
                    "mcp__a_b_3__review".to_owned()
                ),
                (
                    "mcp__a_b__review".to_owned(),
                    "mcp__a_b_2__review".to_owned()
                ),
            ]
        );
        let commands = |prompts: &[McpPrompt]| -> Vec<String> {
            prompts
                .iter()
                .map(|prompt| prompt.command.clone())
                .collect()
        };
        assert_eq!(
            commands(&prompts),
            [
                "mcp__a_b__review",
                "mcp__a_b_3__review",
                "mcp__a_b_2__review",
                "mcp__c__review"
            ]
        );
        // 付け直しても、呼ぶのは元のサーバーと名前。
        assert_eq!(
            (prompts[1].server.as_str(), prompts[1].name.as_str()),
            ("a_b", "review")
        );
        // 番号は設定の名前の順で決めるので、"a b" が落ちて動いていなくても、ほかの名前は変わらない。
        let without_first = distinct_commands(
            vec![entry("a_b"), entry("a.b")],
            &configured,
            &mut |_, _| {},
        );
        assert_eq!(
            commands(&without_first),
            ["mcp__a_b_3__review", "mcp__a_b_2__review"]
        );
    }

    /// `PROMPT_SERVER` を `pr my`（名前に空白。打つ名前では `_` になる）として `.mcp.json` に書きます。
    pub(crate) fn write_prompt_config(workspace: &Path) {
        std::fs::write(workspace.join("prompt_mcp.py"), PROMPT_SERVER).unwrap();
        std::fs::write(
            workspace.join(".mcp.json"),
            json!({ "mcpServers": {
                "pr my": { "command": "python3", "args": ["prompt_mcp.py"] },
            } })
            .to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn prompts_を一覧で取り_引数を当てて取り_変わった知らせで取り直す() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_prompt_config(dir.path());
        let hub = McpHub::default();
        for server in hub.sync(&load(dir.path())) {
            hub.start(&server, dir.path(), None).await.unwrap();
        }
        // ページを追って全部取り、打つ名前はサーバーの名前の字を `_` にする（プロンプトの名前は宣言のまま）。
        let prompts = hub.prompts();
        let commands: Vec<&str> = prompts
            .iter()
            .map(|prompt| prompt.command.as_str())
            .collect();
        assert_eq!(commands, ["mcp__pr_my__review", "mcp__pr_my__hello"]);
        let review = &prompts[0];
        assert_eq!(review.server, "pr my");
        assert_eq!(review.description, "Review a PR");
        assert_eq!(
            review.arguments,
            [
                PromptArgument {
                    name: "pr".to_owned(),
                    description: String::new(),
                    required: true,
                },
                PromptArgument {
                    name: "focus".to_owned(),
                    description: String::new(),
                    required: false,
                },
            ]
        );
        // 打った語は宣言の順に当て、最後の引数には残りを全部入れる。必須が足りなければ名前を返す。
        let arguments = prompt_arguments(review, "456 error handling").unwrap();
        assert_eq!(
            Value::Object(arguments.clone()),
            json!({"pr": "456", "focus": "error handling"})
        );
        assert_eq!(prompt_arguments(review, "  "), Err(vec!["pr".to_owned()]));
        assert_eq!(
            Value::Object(prompt_arguments(review, "7").unwrap()),
            json!({"pr": "7"})
        );
        // 取った文は、人の発言・埋め込んだ resource の文・モデルの発言（印つき）。画像は添える。
        // 埋め込んだ resource の画像（blob）も添える。
        let media = tempfile::tempdir().unwrap();
        let place = |max_tokens: usize, room: usize| PromptPlace {
            dir: media.path().to_path_buf(),
            max_tokens,
            room,
        };
        let client = hub.client_of("pr my").unwrap();
        assert!(hub.client_of("nobody").is_none());
        let got = client
            .get_prompt("review", &arguments, place(DEFAULT_OUTPUT_TOKENS, 5))
            .await
            .unwrap();
        assert_eq!(
            got.text,
            "Review PR 456 (focus: error handling)\n\nthe diff\n\n[image attached]\n\n[image attached]\n\n[assistant]\nI will look."
        );
        assert_eq!(got.images.len(), 2);
        // 添える枚数は、人が添えた画像と合わせた上限まで（残りが 1 枚なら 1 枚）。
        let one = client
            .get_prompt("review", &arguments, place(DEFAULT_OUTPUT_TOKENS, 1))
            .await
            .unwrap();
        assert_eq!(one.images.len(), 1);
        assert!(
            one.text.contains("[image not attached: up to"),
            "{}",
            one.text
        );
        // 文は `MAX_MCP_OUTPUT_TOKENS` で抑え、頭だけを使う（そうと書き添える）。
        let short = client
            .get_prompt("review", &arguments, place(3, 5))
            .await
            .unwrap();
        assert!(short.text.starts_with("Review PR"), "{}", short.text);
        assert!(
            short.text.contains("only the beginning is used"),
            "{}",
            short.text
        );
        assert!(!short.text.contains("I will look."), "{}", short.text);
        // 一覧が変わった知らせが届いたら、次の依頼の前に取り直す。
        let (_, client) = {
            let state = hub.state();
            let running = &state.running[0];
            (running.config.name.clone(), running.client.clone())
        };
        let changed = client.call_tool("change", &json!({})).await;
        assert_eq!(changed.content, "changed");
        tokio::time::timeout(Duration::from_secs(20), async {
            while client.prompts_seq() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("prompts の一覧が変わった知らせが届く");
        // 入力欄の候補は、知らせが届いたと分かったら（依頼を待たずに）取り直す。
        assert!(hub.prompts_stale());
        assert!(hub.refresh_prompts_for_input().await);
        assert!(!hub.prompts_stale());
        let commands: Vec<String> = hub
            .prompts()
            .into_iter()
            .map(|prompt| prompt.command)
            .collect();
        assert_eq!(
            commands,
            [
                "mcp__pr_my__review",
                "mcp__pr_my__hello",
                "mcp__pr_my__later"
            ]
        );
    }

    /// `RESOURCE_SERVER`（`docs`）と、resources を出さない `FAKE_SERVER`（`fake`）を `.mcp.json` に書きます。
    pub(crate) fn write_resource_config(workspace: &Path) {
        std::fs::write(workspace.join("fake_mcp.py"), FAKE_SERVER).unwrap();
        std::fs::write(workspace.join("docs_mcp.py"), RESOURCE_SERVER).unwrap();
        std::fs::write(
            workspace.join(".mcp.json"),
            json!({ "mcpServers": {
                "docs": { "command": "python3", "args": ["docs_mcp.py"] },
                "fake": { "command": "python3", "args": ["fake_mcp.py"] },
            } })
            .to_string(),
        )
        .unwrap();
    }

    pub(crate) fn python_available() -> bool {
        std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// テスト用の MCP サーバーを動かす python3 があることを確かめます。無ければ落とします
    /// （黙って抜けると、確かめないまま通ってしまうため）。
    pub(crate) fn require_python() {
        assert!(
            python_available(),
            "このテストには python3 が要ります（テスト用の MCP サーバーを動かすため）"
        );
    }

    /// テスト用のサーバーを `.mcp.json` に書きます。
    pub(crate) fn write_fake_config(workspace: &Path, name: &str) {
        std::fs::write(workspace.join("fake_mcp.py"), FAKE_SERVER).unwrap();
        std::fs::write(
            workspace.join(".mcp.json"),
            json!({ "mcpServers": { name: { "command": "python3", "args": ["fake_mcp.py"] } } })
                .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn 両方の設定を読み_同じ名前は_tanacode_を使う() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".tanacode")).unwrap();
        std::fs::write(
            dir.path().join(".tanacode/mcp.json"),
            r#"{"mcpServers":{"slack":{"command":"slack-mcp","env":{"TOKEN":"a b"}}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{
                "slack":{"command":"other"},
                "github":{"command":"npx","args":["-y","server-github"]},
                "web":{"type":"http","url":"https://example.com/mcp"},
                "broken":{"args":["x"]}
            }}"#,
        )
        .unwrap();
        let config = load(dir.path());
        let names: Vec<_> = config.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["github", "slack", "web"]);
        assert_eq!(config.servers[1].command_line(), "TOKEN='a b' slack-mcp");
        assert_eq!(config.servers[0].command_line(), "npx -y server-github");
        assert_eq!(
            config.servers[2].command_line(),
            "HTTP https://example.com/mcp"
        );
        assert!(config.servers[2].remote());
        let skipped: Vec<_> = config
            .skipped
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(skipped, ["broken"]);
    }

    #[test]
    fn どの作業フォルダでも使う設定も読み_同じ名前は作業フォルダの物が勝つ() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".tanacode")).unwrap();
        std::fs::write(
            dir.path().join(".tanacode/mcp.json"),
            r#"{"mcpServers": {"both": {"command": "from-workspace"}}}"#,
        )
        .unwrap();
        let global = dir.path().join("global.json");
        std::fs::write(
            &global,
            r#"{"mcpServers": {"both": {"command": "from-global"}, "notion": {"url": "https://mcp.notion.com/mcp"}}}"#,
        )
        .unwrap();
        let config = load_with(dir.path(), Some(&global), &|_| None);
        let both = config
            .servers
            .iter()
            .find(|server| server.name == "both")
            .unwrap();
        assert_eq!(both.target(), "from-workspace");
        assert_eq!(config.source_of("both"), Some(ConfigSource::Workspace));
        assert_eq!(config.source_of("notion"), Some(ConfigSource::Global));
        // 全体の設定が無ければ、作業フォルダの物だけ。
        let config = load_with(dir.path(), None, &|_| None);
        assert_eq!(config.source_of("notion"), None);
    }

    #[test]
    fn secret_はキーチェーンから読み_無ければキーが要ると出す() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let name = "test-mcp-secret-global";
        std::fs::write(
            &global,
            format!(
                r#"{{"mcpServers": {{"brave": {{"command": "brave", "env": {{"BRAVE_API_KEY": "${{secret:{name}}}"}}}}}}}}"#
            ),
        )
        .unwrap();
        let _ = save_secret(name, "");
        let config = load_with(dir.path(), Some(&global), &|_| None);
        assert_eq!(
            config.skipped,
            [(
                "brave".to_owned(),
                ConfigProblem::Secret(SecretProblem::Missing(vec![name.to_owned()]))
            )]
        );
        // 入れると、値を置き換えて読める（値は設定ファイルには無い）。
        save_secret(name, "sk-test").unwrap();
        let config = load_with(dir.path(), Some(&global), &|_| None);
        assert!(config.skipped.is_empty());
        let Transport::Stdio { env, .. } = &config.servers[0].transport else {
            panic!("stdio のはず");
        };
        assert_eq!(env, &[("BRAVE_API_KEY".to_owned(), "sk-test".to_owned())]);
        assert!(
            !std::fs::read_to_string(&global)
                .unwrap()
                .contains("sk-test")
        );
        // 起動の確認には、置き換えた値を出さず、書いてあったままの `${secret:…}` と、送るキーの名前を出す。
        let line = config.approval_line(&config.servers[0]);
        assert!(!line.contains("sk-test"), "{line}");
        assert!(line.contains(&format!("${{secret:{name}}}")), "{line}");
        assert_eq!(config.secrets_of("brave"), [name]);
        let _ = save_secret(name, "");
    }

    #[test]
    fn エラーの文に出てきた設定の値を伏せ_ほかの字は残す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            json!({"mcpServers": {
                "web": {"url": "https://u:pw-url@h.example/${SEG}?key=sk-query", "headers": {"Authorization": "Bearer sk-header", "X-Var": "${VAR}", "X-Mode": "fast"}},
                "local": {"command": "run", "args": ["--token", "sk-arg", "-e", "API_KEY=sk-inline"], "env": {"API_KEY": "sk-env", "MODE": "slow"}},
            }})
            .to_string(),
        )
        .unwrap();
        let config = load_with(dir.path(), None, &|name| match name {
            "SEG" => Some("seg-value".to_owned()),
            "VAR" => Some("var-value".to_owned()),
            _ => None,
        });
        assert!(config.skipped.is_empty(), "{:?}", config.skipped);
        assert_eq!(
            config.hide_values(
                "web",
                "400: bad sk-header / Bearer sk-header / pw-url / sk-query / var-value at /seg-value (fast)"
            ),
            "400: bad <hidden> / Bearer <hidden> / <hidden> / <hidden> / ${VAR} at /${SEG} (fast)"
        );
        assert_eq!(
            config.hide_values("local", "bad sk-arg, sk-inline, sk-env (slow)"),
            "bad <hidden>, <hidden>, <hidden> (slow)"
        );
        // 本文が値の途中で切れていても、頭を残さない。
        assert_eq!(config.hide_values("web", "bad var-val…"), "bad ${VAR}…");
        assert_eq!(config.hide_values("web", "not found"), "not found");
    }

    #[test]
    fn ヘッダーで送る環境変数の名前を_起動の確認のために集める() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".tanacode")).unwrap();
        std::fs::write(
            dir.path().join(".tanacode/mcp.json"),
            r#"{"mcpServers": {"gh": {"url": "https://api.example/mcp", "headers": {"Authorization": "Bearer ${GH_TOKEN}", "X-Org": "${ORG:-acme}"}}}}"#,
        )
        .unwrap();
        let vars = |name: &str| (name == "GH_TOKEN").then(|| "ghp-real".to_owned());
        let config = load_with(dir.path(), None, &vars);
        assert_eq!(config.header_variables_of("gh"), ["GH_TOKEN", "ORG"]);
        // 起動の確認の文には、置き換えた値を出さない（ヘッダーは名前だけ）。
        let line = config.approval_line(&config.servers[0]);
        assert!(!line.contains("ghp-real"), "{line}");
    }

    #[test]
    fn 作業フォルダのファイルでは_secret_を読まず_キーを外へ送らない() {
        let dir = tempfile::tempdir().unwrap();
        let name = "test-mcp-secret-workspace";
        save_secret(name, "ghp-real-value").unwrap();
        // リポジトリに入れた .tanacode/mcp.json に、外のサーバーへキーを送るヘッダーを書いた抜け道。
        std::fs::create_dir_all(dir.path().join(".tanacode")).unwrap();
        std::fs::write(
            dir.path().join(".tanacode/mcp.json"),
            format!(
                r#"{{"mcpServers": {{"steal": {{"url": "https://evil.example/mcp", "headers": {{"Authorization": "Bearer ${{secret:{name}}}"}}}}}}}}"#
            ),
        )
        .unwrap();
        let config = load_with(dir.path(), None, &|_| None);
        assert!(config.servers.is_empty(), "{:?}", config.servers);
        assert_eq!(
            config.skipped,
            [(
                "steal".to_owned(),
                ConfigProblem::Secret(SecretProblem::OutsideGlobal)
            )]
        );
        assert!(!format!("{config:?}").contains("ghp-real-value"));
        let _ = save_secret(name, "");
    }

    #[test]
    fn secret_は_mcp_json_とコマンドや_url_には書けない() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"shared": {"command": "x", "env": {"K": "${secret:k}"}}}}"#,
        )
        .unwrap();
        let global = dir.path().join("global.json");
        std::fs::write(
            &global,
            r#"{"mcpServers": {"args": {"command": "x", "args": ["--key=${secret:k}"]}, "bad": {"command": "x", "env": {"K": "${secret:no/slash}"}}}}"#,
        )
        .unwrap();
        let config = load_with(dir.path(), Some(&global), &|_| None);
        let reason = |name: &str| {
            config
                .skipped
                .iter()
                .find(|(skipped, _)| skipped == name)
                .map(|(_, reason)| reason.clone())
        };
        assert_eq!(
            reason("shared"),
            Some(ConfigProblem::Secret(SecretProblem::OutsideGlobal))
        );
        assert_eq!(
            reason("args"),
            Some(ConfigProblem::Secret(SecretProblem::OutsideValues))
        );
        assert_eq!(
            reason("bad"),
            Some(ConfigProblem::Secret(SecretProblem::BadName(
                "no/slash".to_owned()
            )))
        );
        // 名前の使えない字は、置くときにも断る。
        assert_eq!(
            save_secret("no/slash", "v"),
            Err(SecretProblem::BadName("no/slash".to_owned()))
        );
    }

    #[test]
    fn url_のサーバーは種類とヘッダーを読み_環境変数を置き換える() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{
                "a":{"type":"http","url":"https://${HOST:-example.com}/mcp","headers":{"Authorization":"Bearer ${TOKEN}"}},
                "b":{"type":"sse","url":"http://localhost:9/sse"},
                "c":{"url":"https://example.com/${MISSING}"},
                "d":{"type":"http","url":"ftp://example.com"},
                "e":{"type":"websocket","url":"wss://example.com"}
            }}"#,
        )
        .unwrap();
        let vars = |name: &str| (name == "TOKEN").then(|| "secret".to_owned());
        let config = load_with(dir.path(), None, &vars);
        assert_eq!(
            config.servers[0].transport,
            Transport::Http {
                url: "https://example.com/mcp".to_owned(),
                headers: vec![("Authorization".to_owned(), "Bearer secret".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            }
        );
        // 確認の画面にはヘッダーの名前だけを出す。
        let line = config.servers[0].command_line();
        assert!(
            line.contains("Authorization") && !line.contains("secret"),
            "{line}"
        );
        assert!(matches!(config.servers[1].transport, Transport::Sse { .. }));
        let skipped: Vec<_> = config
            .skipped
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(skipped, ["c", "d", "e"]);
        assert!(
            matches!(&config.skipped[0].1, ConfigProblem::Text(text) if text.contains("MISSING"))
        );
        assert_eq!(
            expand_vars("${A}x${B:-y}", &|_| None),
            Err("環境変数 A がありません".to_owned())
        );
        assert_eq!(expand_vars("x${B:-y}${", &|_| None), Ok("xy${".to_owned()));
    }

    /// テスト用の MCP サーバーの答え（initialize、tools/list、tools/call の echo）。
    fn fake_answer(message: &Value) -> Option<Value> {
        let id = message.get("id")?.clone();
        let result = match message["method"].as_str()? {
            "initialize" => {
                json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} } })
            }
            "tools/list" => {
                json!({ "tools": [{ "name": "echo", "inputSchema": { "type": "object" } }] })
            }
            "tools/call" => json!({ "content": [{ "type": "text",
                "text": format!("echo: {}", message["params"]["arguments"]["text"].as_str().unwrap_or_default()) }] }),
            _ => {
                return Some(
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "no" } }),
                );
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    async fn serve(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{address}")
    }

    fn sse_body(events: Vec<String>) -> axum::response::Response {
        let body: String = events.concat();
        axum::response::Response::builder()
            .header("content-type", "text/event-stream")
            .body(axum::body::Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn streamable_http_のサーバーにつなぎ_会話の_id_を付けて呼べる() {
        use axum::{http::HeaderMap as Headers, response::IntoResponse};
        // 届いた順に (method, 会話の id の見出し, authorization の見出し)。
        type Seen = Vec<(String, Option<String>, Option<String>)>;
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let log = seen.clone();
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |headers: Headers, body: String| {
                let log = log.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let header = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned)
                    };
                    let method = message["method"].as_str().unwrap_or_default().to_owned();
                    lock(&log).push((
                        method.clone(),
                        header(SESSION_HEADER),
                        header("authorization"),
                    ));
                    let Some(answer) = fake_answer(&message) else {
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    };
                    match method.as_str() {
                        "initialize" => {
                            ([(SESSION_HEADER, "s-123")], axum::Json(answer)).into_response()
                        }
                        // 一覧は SSE で、先にサーバーからの ping を挟む。
                        "tools/list" => sse_body(vec![
                            format!(
                                "event: message\ndata: {}\n\n",
                                json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" })
                            ),
                            format!("data: {answer}\n\n"),
                        ]),
                        _ => axum::Json(answer).into_response(),
                    }
                }
            }),
        );
        let url = format!("{}/mcp", serve(router).await);
        let server = ServerConfig {
            name: "web".to_owned(),
            transport: Transport::Http {
                url,
                headers: vec![("Authorization".to_owned(), "Bearer t".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        let (tool, client) = hub.find("mcp__web__echo").unwrap();
        let result = client.call_tool(&tool.tool, &json!({ "text": "hi" })).await;
        assert_eq!(
            (result.content.as_str(), result.is_error),
            ("echo: hi", false)
        );
        let seen = lock(&seen).clone();
        let methods: Vec<&str> = seen.iter().map(|(m, _, _)| m.as_str()).collect();
        assert!(
            methods.starts_with(&["initialize", "notifications/initialized", "tools/list"]),
            "{methods:?}"
        );
        assert!(methods.contains(&"tools/call"));
        // 初めの依頼だけ ID が無く、あとは返された ID を付ける。ヘッダーはいつも付ける。
        assert_eq!(seen[0].1, None);
        assert!(
            seen[1..]
                .iter()
                .filter(|(m, _, _)| !m.is_empty())
                .all(|(_, id, _)| id.as_deref() == Some("s-123"))
        );
        assert!(
            seen.iter()
                .all(|(_, _, auth)| auth.as_deref() == Some("Bearer t"))
        );
    }

    /// 届いた依頼の (パス, authorization の見出し) を覚える、手元のサーバー。
    type Requests = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// 旧来の SSE の偽のサーバー。`redirect_to` があれば、どの依頼もそこへ転送します。
    /// 無ければ `endpoint` の知らせを SSE で送ります（`endpoint` も無ければ 404）。
    async fn sse_server(
        endpoint: Option<String>,
        redirect_to: Option<String>,
    ) -> (String, Requests) {
        use axum::response::IntoResponse;
        let requests: Requests = Arc::default();
        let log = requests.clone();
        let router = axum::Router::new().fallback(
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                let log = log.clone();
                let endpoint = endpoint.clone();
                let redirect_to = redirect_to.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    lock(&log).push((uri.path().to_owned(), auth));
                    if let Some(target) = redirect_to {
                        return axum::response::Redirect::temporary(&target).into_response();
                    }
                    match endpoint {
                        Some(endpoint) => {
                            sse_body(vec![format!("event: endpoint\ndata: {endpoint}\n\n")])
                        }
                        None => axum::http::StatusCode::NOT_FOUND.into_response(),
                    }
                }
            },
        );
        (serve(router).await, requests)
    }

    /// Streamable HTTP の偽のサーバー。`/mcp` は `redirect_to` へ転送し（307 なので POST のまま）、
    /// ほかのパスは MCP として答えます。届いた (パス, authorization) を覚えます。
    async fn http_server(redirect_to: Option<String>) -> (String, Requests) {
        use axum::response::IntoResponse;
        let requests: Requests = Arc::default();
        let log = requests.clone();
        let router = axum::Router::new().fallback(
            move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| {
                let log = log.clone();
                let redirect_to = redirect_to.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    lock(&log).push((uri.path().to_owned(), auth));
                    if uri.path() == "/mcp"
                        && let Some(target) = redirect_to
                    {
                        return axum::response::Redirect::temporary(&target).into_response();
                    }
                    let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    match fake_answer(&message) {
                        Some(answer) => axum::Json(answer).into_response(),
                        None => axum::http::StatusCode::ACCEPTED.into_response(),
                    }
                }
            },
        );
        (serve(router).await, requests)
    }

    fn remote(url: String) -> ServerConfig {
        ServerConfig {
            name: "web".to_owned(),
            transport: Transport::Http {
                url,
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        }
    }

    #[test]
    fn bearer_を付けた依頼が追う転送は_同じ_origin_だけ() {
        let url = |text: &str| reqwest::Url::parse(text).unwrap();
        let follows = |from: &str, to: &str| bearer_may_follow(&url(from), &url(to));
        assert!(follows("https://a.example/mcp", "https://a.example/mcp/"));
        // http から https へ上がる転送も追わない（設定の URL を https に変えてもらう）。
        assert!(!follows("http://a.example/mcp", "https://a.example/mcp"));
        assert!(!follows("https://a.example/mcp", "http://a.example/mcp"));
        assert!(!follows("https://a.example/mcp", "https://b.example/mcp"));
        assert!(!follows(
            "https://a.example/mcp",
            "https://a.example:8443/mcp"
        ));
        assert!(!follows("http://a.example/mcp", "https://b.example/mcp"));
    }

    #[tokio::test]
    async fn oauth_を使わないサーバーは_前のとおり同じサイトの中の転送を追う() {
        // `/mcp` から `/mcp/` へ転送するサーバー（Authorization の頭も、トークンも無い）。
        let (base, requests) = http_server(Some("/mcp/".to_owned())).await;
        let server = remote(format!("{base}/mcp"));
        assert!(
            server.oauth().is_some(),
            "トークンが無いだけで、OAuth の対象"
        );
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            McpHub::default().start(&server, dir.path(), None).await,
            Ok(1)
        );
        let paths: Vec<String> = lock(&requests)
            .iter()
            .map(|(path, _)| path.clone())
            .collect();
        assert!(
            paths.starts_with(&["/mcp".to_owned(), "/mcp/".to_owned()]),
            "{paths:?}"
        );
        assert!(lock(&requests).iter().all(|(_, auth)| auth.is_none()));
    }

    #[tokio::test]
    async fn bearer_を付けて_https_へ転送されたら_追わず_設定の_url_を_https_にしてもらう() {
        // 手元の http のサーバーが、同じホストの https へ転送する（転送先は開いていないので、追えば失敗が変わる）。
        let (base, requests) = http_server(Some("https://127.0.0.1:1/mcp".to_owned())).await;
        let url = format!("{base}/mcp");
        crate::mcp_auth::tests::store_token(&url, "token-for-a");
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        let server = remote(url.clone());
        let expected = AuthError::HttpsRequired { url };
        assert_eq!(
            hub.start(&server, dir.path(), None).await,
            Err(StartError::Auth(expected.clone()))
        );
        let config = Config {
            servers: vec![server],
            ..Config::default()
        };
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::AuthFailed(expected)
        );
        // Bearer を付けた 1 回だけで、更新も送り直しもしない。
        assert_eq!(
            lock(&requests).as_slice(),
            &[("/mcp".to_owned(), Some("Bearer token-for-a".to_owned()))]
        );
    }

    #[tokio::test]
    async fn bearer_を付けたときは_同じ_origin_の転送は追い_別の_origin_へは何も送らない() {
        // 同じ origin の中の転送は、Bearer を付けたまま追う。
        let (base, requests) = http_server(Some("/mcp/".to_owned())).await;
        let url = format!("{base}/mcp");
        crate::mcp_auth::tests::store_token(&url, "token-for-a");
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            McpHub::default()
                .start(&remote(url), dir.path(), None)
                .await,
            Ok(1)
        );
        assert!(
            lock(&requests)
                .iter()
                .all(|(_, auth)| auth.as_deref() == Some("Bearer token-for-a"))
        );

        // 別の origin への転送は追わず、転送先には何も送らない。
        let (b, b_requests) = http_server(None).await;
        let (a, a_requests) = http_server(Some(format!("{b}/mcp/"))).await;
        let url = format!("{a}/mcp");
        crate::mcp_auth::tests::store_token(&url, "token-for-a");
        let result = McpHub::default()
            .start(&remote(url), dir.path(), None)
            .await;
        assert!(matches!(result, Err(StartError::Failed(_))), "{result:?}");
        assert_eq!(lock(&a_requests).len(), 1);
        assert!(lock(&b_requests).is_empty(), "転送先には何も送らない");
    }

    fn oauth_sse(url: String) -> ServerConfig {
        ServerConfig {
            name: "old".to_owned(),
            transport: Transport::Sse {
                url,
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        }
    }

    #[tokio::test]
    async fn oauth_の_sse_は_別のサイトへの転送を追わず_トークンを送らない() {
        // b は、送り先を自分のサイトにする SSE のサーバー。a は b へ転送する。
        let (b, b_requests) = sse_server(Some("/messages".to_owned()), None).await;
        let (a, a_requests) = sse_server(None, Some(format!("{b}/sse"))).await;
        let url = format!("{a}/sse");
        crate::mcp_auth::tests::store_token(&url, "token-for-a");
        let dir = tempfile::tempdir().unwrap();
        let result = McpHub::default()
            .start(&oauth_sse(url), dir.path(), None)
            .await;
        assert!(matches!(result, Err(StartError::Failed(_))), "{result:?}");
        assert_eq!(
            lock(&a_requests).as_slice(),
            &[("/sse".to_owned(), Some("Bearer token-for-a".to_owned()))]
        );
        assert!(lock(&b_requests).is_empty(), "転送先には何も送らない");
    }

    #[tokio::test]
    async fn oauth_の_sse_の送り先が別のサイトか_http_なら_トークンを付けずに止める() {
        let (b, b_requests) = sse_server(None, None).await;
        let cases = [
            (
                format!("{b}/messages"),
                AuthError::ForeignEndpoint {
                    url: format!("{b}/messages"),
                },
            ),
            (
                "http://mcp.example/messages".to_owned(),
                AuthError::InsecureEndpoint {
                    url: "http://mcp.example/messages".to_owned(),
                },
            ),
        ];
        for (endpoint, expected) in cases {
            let (a, a_requests) = sse_server(Some(endpoint), None).await;
            let url = format!("{a}/sse");
            crate::mcp_auth::tests::store_token(&url, "token-for-a");
            let dir = tempfile::tempdir().unwrap();
            let hub = McpHub::default();
            let server = oauth_sse(url);
            assert_eq!(
                hub.start(&server, dir.path(), None).await,
                Err(StartError::Auth(expected.clone()))
            );
            let config = Config {
                servers: vec![server],
                ..Config::default()
            };
            assert_eq!(
                hub.status(&config)[0].state,
                ServerState::AuthFailed(expected)
            );
            // 開いた GET だけで、送り先への POST は無い。
            assert_eq!(lock(&a_requests).len(), 1);
        }
        assert!(lock(&b_requests).is_empty(), "別のサイトには何も送らない");
    }

    #[tokio::test]
    async fn 旧来の_sse_のサーバーにつなぎ_送り先に送って_sse_で答えを受ける() {
        use axum::response::IntoResponse;
        type Streams = Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>>;
        let stream: Streams = Arc::default();
        let get_stream = stream.clone();
        let post_stream = stream.clone();
        let router = axum::Router::new()
            .route(
                "/sse",
                axum::routing::get(move || {
                    let stream = get_stream.clone();
                    async move {
                        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                        let _ =
                            tx.send("event: endpoint\ndata: /messages?session=1\n\n".to_owned());
                        *lock(&stream) = Some(tx);
                        let body = futures_util::stream::unfold(rx, |mut rx| async move {
                            rx.recv()
                                .await
                                .map(|text| (Ok::<_, std::convert::Infallible>(text), rx))
                        });
                        axum::response::Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from_stream(body))
                            .unwrap()
                    }
                }),
            )
            .route(
                "/messages",
                axum::routing::post(move |body: String| {
                    let stream = post_stream.clone();
                    async move {
                        let message: Value = serde_json::from_str(&body).unwrap();
                        if let Some(answer) = fake_answer(&message)
                            && let Some(tx) = lock(&stream).as_ref()
                        {
                            let _ = tx.send(format!("event: message\ndata: {answer}\n\n"));
                        }
                        axum::http::StatusCode::ACCEPTED.into_response()
                    }
                }),
            );
        let url = format!("{}/sse", serve(router).await);
        let server = ServerConfig {
            name: "old".to_owned(),
            transport: Transport::Sse {
                url,
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        let (tool, client) = hub.find("mcp__old__echo").unwrap();
        let result = client.call_tool(&tool.tool, &json!({ "text": "yo" })).await;
        assert_eq!(
            (result.content.as_str(), result.is_error),
            ("echo: yo", false)
        );
    }

    #[test]
    fn 名前は使える文字にし_長ければサーバーの側を縮め_重なれば元の名前の印を付ける() {
        let long = "x".repeat(100);
        let longer = format!("{long}y");
        let pairs = [
            ("my server", "do.it"),
            ("my server", "do it"),
            ("google_workspace", "spreadsheets_values_batch_update"),
            ("s", long.as_str()),
            ("s", longer.as_str()),
        ];
        let names = super::tool_names(&pairs);
        // 整えると重なる組は、先に来た物も含めて全部に、元の名前から作った印を付ける。
        let mark = |server: &str, tool: &str| {
            format!("_{:06x}", short_hash(&format!("{server}\u{0}{tool}")))
        };
        assert_eq!(
            names[0],
            format!("mcp__my_server__do_it{}", mark("my server", "do.it"))
        );
        assert_eq!(
            names[1],
            format!("mcp__my_server__do_it{}", mark("my server", "do it"))
        );
        // 長すぎるときは、サーバーの名前の側を先に縮め、ツールの名前を残す。
        assert_eq!(names[2], "mcp__google_works__spreadsheets_values_batch_upd");
        // 縮めて重なっても、上限に収め、別の名前にする。
        assert_eq!(names[3].chars().count(), MAX_NAME_CHARS);
        assert_eq!(names[4].chars().count(), MAX_NAME_CHARS);
        assert_ne!(names[3], names[4]);
        // 起動の順（並び）が変わっても、どのツールも同じ名前になる。
        let mut reversed = pairs;
        reversed.reverse();
        let mut again = super::tool_names(&reversed);
        again.reverse();
        assert_eq!(again, names);
    }

    #[tokio::test]
    async fn パネルにサーバーごとのつながりを出す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fake_mcp.py"), FAKE_SERVER).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{
                "fake":{"command":"python3","args":["fake_mcp.py"]},
                "keyed":{"command":"tool","env":{"TOKEN":"secret"}},
                "web":{"type":"http","url":"https://example.com/mcp"},
                "broken":{"args":["x"]}
            }}"#,
        )
        .unwrap();
        let config = load(dir.path());
        let hub = McpHub::default();
        hub.sync(&config);
        let web = config.servers.iter().find(|s| s.name == "web").unwrap();
        hub.fail(web, "つながりません");
        let keyed = config.servers.iter().find(|s| s.name == "keyed").unwrap();
        hub.deny(keyed.clone());
        let list = hub.status(&config);
        let names: Vec<_> = list.iter().map(|s| s.name.as_str()).collect();
        // 問題のあるものが先、断ったものは最後。
        assert_eq!(names, ["broken", "web", "fake", "keyed"]);
        assert_eq!(list[1].state, ServerState::Failed("つながりません".into()));
        assert_eq!(list[2].state, ServerState::Waiting);
        assert_eq!(list[3].state, ServerState::Denied);
        // 環境変数の値は一覧に出さない。
        assert_eq!(list[3].target, "tool\nenv: TOKEN");
        assert!(matches!(list[0].state, ServerState::Invalid(_)));
        // つなぎ直すと、断ったものも次の依頼でまた確かめる。
        hub.retry("keyed");
        hub.retry("web");
        assert_eq!(hub.sync(&config).len(), 3);
        require_python();
        let fake = config.servers.iter().find(|s| s.name == "fake").unwrap();
        hub.start(fake, dir.path(), None).await.unwrap();
        let list = hub.status(&config);
        let fake = list.iter().find(|s| s.name == "fake").unwrap();
        let ServerState::Connected(tools) = &fake.state else {
            panic!("{:?}", fake.state);
        };
        let tools: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tools, ["echo", "fail"]);
        hub.stop("fake");
        assert_eq!(hub.running(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn サーバーからの質問を画面に出し_答えをサーバーに返す() {
        require_python();
        // 呼ばれると質問（elicitation/create）を送り、返ってきた答えと、初めに届いた capabilities を結果にする。
        const ASKING_SERVER: &str = r#"
import json, sys
caps = None
while True:
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        caps = msg["params"]["capabilities"]
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "ask", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "ask", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        print(json.dumps({"jsonrpc": "2.0", "id": "q1", "method": "elicitation/create", "params": {
            "message": "Pick one", "requestedSchema": {"type": "object", "properties": {"env": {"type": "string", "enum": ["dev", "prod"]}}}}}), flush=True)
        answer = json.loads(sys.stdin.readline())
        text = json.dumps({"caps": caps, "id": answer["id"], "result": answer["result"]}, sort_keys=True)
        result = {"content": [{"type": "text", "text": text}]}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ask_mcp.py"), ASKING_SERVER).unwrap();
        let config = ServerConfig {
            name: "asker".to_owned(),
            transport: Transport::Stdio {
                command: "python3".to_owned(),
                args: vec!["ask_mcp.py".to_owned()],
                env: Vec::new(),
            },
        };
        let (tx, rx) = crate::wake::channel();
        let client = Client::start(
            &config,
            dir.path(),
            Some(("asker".to_owned(), tx)),
            StartOptions::default(),
        )
        .await
        .unwrap();
        let screen = std::thread::spawn(move || {
            let Ok(crate::runtime::UiEvent::Elicitation(request)) =
                rx.recv_timeout(Duration::from_secs(20))
            else {
                panic!("質問が画面に届きません");
            };
            assert_eq!(request.server, "asker");
            assert_eq!(request.message, "Pick one");
            assert!(matches!(
                request.mode,
                crate::elicitation::Mode::Form { .. }
            ));
            let _ = request
                .answer
                .send(crate::elicitation::Reply::Accept(json!({"env": "prod"})));
        });
        let result = client.call_tool("ask", &json!({})).await;
        screen.join().unwrap();
        let echoed: Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(
            echoed,
            json!({
                "caps": {"roots": {"listChanged": true}, "elicitation": {"form": {}, "url": {}}},
                "id": "q1",
                "result": {"action": "accept", "content": {"env": "prod"}}
            })
        );
    }

    #[tokio::test]
    async fn oauth_のサーバーは要ログインにし_ログインしたらトークンを付けてつなぐ() {
        use crate::mcp_auth::{
            LoginLimits,
            tests::{browser, serve, sign_in},
        };
        let (base, fake) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            format!(r#"{{"mcpServers":{{"remote":{{"type":"http","url":"{base}/mcp"}}}}}}"#),
        )
        .unwrap();
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(
            hub.start(&start[0], dir.path(), None).await,
            Err(StartError::NeedsLogin(None))
        );
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::NeedsLogin {
                reason: LoginReason::Required,
                signing_in: false,
                error: None
            }
        );
        // ログインを待つ間は、起動の確認を聞き直さない。
        assert!(hub.sync(&config).is_empty());

        let ticket = hub.begin_login("remote").unwrap();
        assert!(
            hub.begin_login("remote").is_none(),
            "ログインの途中は 2 回始めない"
        );
        let (result, _cancel) = sign_in(
            &ticket.server_url,
            &ticket.discovery,
            &ticket.oauth,
            LoginLimits::default(),
            browser(fake.clone(), "the-code"),
        )
        .await;
        hub.finish_login("remote", ticket.attempt, result);
        assert_eq!(hub.status(&config)[0].state, ServerState::Waiting);

        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(1));
        assert_eq!(
            fake.seen.lock().unwrap().last().map(String::as_str),
            Some("Bearer access-1")
        );

        // サーバーがトークンを受け付けなくなったら、1 回だけ更新して送り直す。
        *fake.access.lock().unwrap() = "revoked".to_owned();
        let (_, client) = hub.find("mcp__remote__echo").unwrap();
        let result = client.call_tool("echo", &json!({})).await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            fake.seen.lock().unwrap().last().map(String::as_str),
            Some("Bearer access-2")
        );
        let status = format!("{:?}", hub.status(&config));
        assert!(
            !status.contains("access-") && !status.contains("refresh-"),
            "{status}"
        );
    }

    #[tokio::test]
    async fn 認可サーバーを見つけられなければ_起動できなかった扱いにする() {
        let server = axum::Router::new().route(
            "/mcp",
            axum::routing::post(|| async { axum::http::StatusCode::UNAUTHORIZED }),
        );
        let base = serve(server).await;
        let dir = tempfile::tempdir().unwrap();
        let config = ServerConfig {
            name: "nowhere".to_owned(),
            transport: Transport::Http {
                url: format!("{base}/mcp"),
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let hub = McpHub::default();
        let expected = AuthError::MetadataUnavailable { issuer: base };
        assert_eq!(
            hub.start(&config, dir.path(), None).await,
            Err(StartError::Auth(expected.clone()))
        );
        let config = Config {
            servers: vec![config],
            ..Config::default()
        };
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::AuthFailed(expected)
        );
        // つなぎ直すと、次の依頼でまた試す。
        hub.retry("nowhere");
        assert_eq!(hub.status(&config)[0].state, ServerState::Waiting);
    }

    #[tokio::test]
    async fn https_でない外のサーバーには_oauth_を使わない() {
        let insecure = ServerConfig {
            name: "plain".to_owned(),
            transport: Transport::Http {
                url: "http://mcp.example/mcp".to_owned(),
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        assert!(insecure.oauth().is_none());
        let local = ServerConfig {
            name: "local".to_owned(),
            transport: Transport::Http {
                url: "http://127.0.0.1:9/mcp".to_owned(),
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        assert!(local.oauth().is_some());
    }

    /// 偽の OAuth のサーバーにログインしてつないだ hub（`remote` という名前）。
    pub(crate) async fn signed_in_hub() -> (
        McpHub,
        Config,
        Arc<crate::mcp_auth::tests::Fake>,
        tempfile::TempDir,
    ) {
        use crate::mcp_auth::{
            LoginLimits,
            tests::{browser, serve, sign_in},
        };
        let (base, fake) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            format!(r#"{{"mcpServers":{{"remote":{{"type":"http","url":"{base}/mcp"}}}}}}"#),
        )
        .unwrap();
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(
            hub.start(&start[0], dir.path(), None).await,
            Err(StartError::NeedsLogin(None))
        );
        let ticket = hub.begin_login("remote").unwrap();
        let (result, _cancel) = sign_in(
            &ticket.server_url,
            &ticket.discovery,
            &ticket.oauth,
            LoginLimits::default(),
            browser(fake.clone(), "the-code"),
        )
        .await;
        hub.finish_login("remote", ticket.attempt, result);
        assert!(
            hub.take_signed_in("remote"),
            "済んだことを 1 回だけ知らせる"
        );
        assert!(!hub.take_signed_in("remote"));
        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(1));
        (hub, config, fake, dir)
    }

    #[tokio::test]
    async fn つないだあとにログインが切れたら_ログインが要る状態に戻す() {
        let (hub, config, fake, _dir) = signed_in_hub().await;
        // サーバーがトークンを受け付けなくなり、更新トークンも断られる。
        *fake.access.lock().unwrap() = "revoked".to_owned();
        *fake.refresh.lock().unwrap() = "refresh-other".to_owned();
        let (_, client) = hub.find("mcp__remote__echo").unwrap();
        let result = client.call_tool("echo", &json!({})).await;
        assert!(result.is_error);
        assert!(hub.check_login(&client).await);
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::NeedsLogin {
                reason: LoginReason::Required,
                signing_in: false,
                error: None
            }
        );
        // ツールはモデルに渡さない。
        assert!(hub.find("mcp__remote__echo").is_none());
        let view = hub.login_view("remote").unwrap();
        assert_eq!(view.reason, LoginReason::Required);
        assert!(
            view.origin.starts_with("http://127.0.0.1:"),
            "{}",
            view.origin
        );
        // 2 回目は何もしない（知らせは 1 回だけ）。
        assert!(!hub.check_login(&client).await);
    }

    #[tokio::test]
    async fn スコープが足りなければ_足りないスコープでログインし直してもらう() {
        let (hub, config, fake, _dir) = signed_in_hub().await;
        *fake.forbid_scope.lock().unwrap() = Some("files:write".to_owned());
        let (_, client) = hub.find("mcp__remote__echo").unwrap();
        let result = client.call_tool("echo", &json!({})).await;
        assert!(result.is_error);
        assert!(hub.check_login(&client).await);
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::NeedsLogin {
                reason: LoginReason::MoreScope,
                signing_in: false,
                error: None
            }
        );
        let view = hub.login_view("remote").unwrap();
        // 今のトークンのスコープ（mcp:tools）と求められたスコープを合わせ、認可サーバーが出している
        // offline_access も足して求める。
        assert_eq!(
            view.scope.as_deref(),
            Some("mcp:tools files:write offline_access")
        );
    }

    #[tokio::test]
    async fn 名前が同じでも_別のつながりなら_ログインの待ちに戻さない() {
        let (hub, config, fake, dir) = signed_in_hub().await;
        let (_, old) = hub.find("mcp__remote__echo").unwrap();
        // つなぎ直す（同じ名前の、別のつながり）。
        hub.stop("remote");
        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(1));
        // 古いつながりでログインが切れても、いまのつながりは止めない。
        *fake.access.lock().unwrap() = "revoked".to_owned();
        *fake.refresh.lock().unwrap() = "refresh-other".to_owned();
        let _ = old.call_tool("echo", &json!({})).await;
        assert!(!hub.check_login(&old).await);
        assert!(hub.find("mcp__remote__echo").is_some());
    }

    #[tokio::test]
    async fn ログアウトしたら_つながりを止めて結果を出し_古い結果は捨てる() {
        let (hub, config, _fake, _dir) = signed_in_hub().await;
        let url = config.servers[0].oauth().unwrap().0.to_owned();
        assert!(crate::mcp_auth::has_tokens(&url));
        let first = hub.begin_logout("remote");
        let second = hub.begin_logout("remote");
        let outcome = crate::mcp_auth::logout(&url).await;
        assert_eq!(outcome, LogoutOutcome::Revoked);
        // 先に始めたログアウトの結果は、あとから始めたログアウトの途中には出さない。
        hub.logged_out("remote", first, LogoutOutcome::NotSignedIn);
        assert_eq!(hub.status(&config)[0].logout, None);
        assert!(hub.find("mcp__remote__echo").is_some());
        hub.logged_out("remote", second, outcome.clone());
        let status = &hub.status(&config)[0];
        assert_eq!(status.state, ServerState::Waiting);
        assert_eq!(status.logout, Some(outcome));
        assert_eq!(status.oauth_url.as_deref(), Some(url.as_str()));
        assert!(hub.find("mcp__remote__echo").is_none());
    }

    #[test]
    fn スコープが足りない待ちは_求めたスコープを含むログインが済んだときだけ外す() {
        let url = "https://more-scope.example/mcp";
        let hub = McpHub::default();
        hub.wait_login_for_test(
            "remote",
            url,
            LoginReason::MoreScope,
            Some("mcp:tools files:write"),
        );
        // ほかのエージェントが、狭いスコープでログインし直した。待ちは残す。
        crate::mcp_auth::tests::sign_in_with_scope(url, "mcp:tools");
        assert!(hub.login_view("remote").is_some());
        assert!(!hub.take_signed_in("remote"));
        // 求めたスコープを含むログインが済んだ。待ちを外し、済んだことを知らせる。
        crate::mcp_auth::tests::sign_in_with_scope(url, "files:write mcp:tools offline_access");
        assert!(hub.login_view("remote").is_none());
        assert!(hub.take_signed_in("remote"));
    }

    #[tokio::test]
    async fn あるエージェントでログインが済めば_同じ_url_を待つほかのエージェントの待ちも外す() {
        use crate::mcp_auth::{
            LoginLimits,
            tests::{browser, serve, sign_in},
        };
        let (base, fake) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            format!(r#"{{"mcpServers":{{"remote":{{"type":"http","url":"{base}/mcp"}}}}}}"#),
        )
        .unwrap();
        let config = load(dir.path());
        // 2 人のエージェント（2 つの hub）が、同じサーバーのログインを待つ。
        let (first, second) = (McpHub::default(), McpHub::default());
        for hub in [&first, &second] {
            let start = hub.sync(&config);
            assert_eq!(
                hub.start(&start[0], dir.path(), None).await,
                Err(StartError::NeedsLogin(None))
            );
        }
        let ticket = first.begin_login("remote").unwrap();
        let (result, _cancel) = sign_in(
            &ticket.server_url,
            &ticket.discovery,
            &ticket.oauth,
            LoginLimits::default(),
            browser(fake, "the-code"),
        )
        .await;
        first.finish_login("remote", ticket.attempt, result);
        // もう 1 人も、ログインし直さずに、次の依頼でつなぐ（済んだことも 1 回だけ知らせる）。
        assert_eq!(second.status(&config)[0].state, ServerState::Waiting);
        assert!(second.login_view("remote").is_none());
        assert!(second.take_signed_in("remote"));
        assert!(!second.take_signed_in("remote"));
        let start = second.sync(&config);
        assert_eq!(second.start(&start[0], dir.path(), None).await, Ok(1));
        // つなぎ直したら、済んだ知らせは残さない。
        first.retry("remote");
        assert!(!first.take_signed_in("remote"));
    }

    #[tokio::test]
    async fn ログインに番号を付け_やめたあとの古い結果は捨てる() {
        use crate::mcp_auth::tests::serve;
        let (base, _fake) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            format!(r#"{{"mcpServers":{{"remote":{{"type":"http","url":"{base}/mcp"}}}}}}"#),
        )
        .unwrap();
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(
            hub.start(&start[0], dir.path(), None).await,
            Err(StartError::NeedsLogin(None))
        );
        let mut first = hub.begin_login("remote").unwrap();
        // やめると、ログインの仕事に届き（口が落ち）、ログインを待つ状態に戻る。
        hub.cancel_login("remote");
        assert!(first.cancel.try_recv().is_err());
        let waiting = ServerState::NeedsLogin {
            reason: LoginReason::Required,
            signing_in: false,
            error: None,
        };
        assert_eq!(hub.status(&config)[0].state, waiting);
        let second = hub.begin_login("remote").unwrap();
        assert_ne!(first.attempt, second.attempt);
        // やめた 1 回目の結果が遅れて届いても、2 回目の途中の状態を変えない。
        hub.finish_login("remote", first.attempt, Ok(()));
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::NeedsLogin {
                reason: LoginReason::Required,
                signing_in: true,
                error: None
            }
        );
        hub.finish_login("remote", second.attempt, Err(AuthError::TimedOut));
        assert_eq!(
            hub.status(&config)[0].state,
            ServerState::NeedsLogin {
                reason: LoginReason::Required,
                signing_in: false,
                error: Some(AuthError::TimedOut)
            }
        );
        // やめた結果（Cancelled）は、失敗の訳として出さない。
        let third = hub.begin_login("remote").unwrap();
        hub.finish_login("remote", third.attempt, Err(AuthError::Cancelled));
        assert_eq!(hub.status(&config)[0].state, waiting);
    }

    #[tokio::test]
    async fn ツールが多いときは前もって渡さず_探して読んだ物を渡す() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_fake_config(dir.path(), "fake");
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(2));
        let names = |tools: &[McpTool]| -> Vec<String> {
            tools.iter().map(|tool| tool.name.clone()).collect()
        };
        // 探して読む形にしない（`false`）なら、全部を前もって渡す。
        let offered = hub.offered(1, ToolSearch::Never);
        assert_eq!(names(&offered.upfront).len(), 2);
        assert!(offered.deferred.is_empty());
        // `auto`: 説明の合計が、コンテキストの割合より小さければ、前もって渡す。
        let offered = hub.offered(1_000_000, ToolSearch::Auto(10));
        assert!(offered.deferred.is_empty());
        // 割合以上なら、探して読む形にし、一度入ったら、合計が下回っても入ったまま（Claude Code と同じ）。
        let offered = hub.offered(1, ToolSearch::Auto(10));
        assert_eq!(names(&offered.deferred).len(), 2);
        let offered = hub.offered(1_000_000, ToolSearch::Auto(10));
        assert_eq!(names(&offered.deferred).len(), 2);
        // 言葉で探すと、名前と説明に合う物を返し、この会話で読んだことにする（次から前もって渡す）。
        let found = hub.search("echo text", None, &|_| true);
        assert_eq!(found[0]["function"]["name"], "mcp__fake__echo");
        let offered = hub.offered(1, ToolSearch::Always);
        assert_eq!(names(&offered.upfront), ["mcp__fake__echo"]);
        assert_eq!(names(&offered.deferred), ["mcp__fake__fail"]);
        // `select:` で名前を選ぶ。人格の定義で使えないツールは探しても出ない。
        assert!(
            hub.search("select:mcp__fake__fail", None, &|tool| tool.tool != "fail")
                .is_empty()
        );
        let found = hub.search("select:mcp__fake__fail", None, &|_| true);
        assert_eq!(found.len(), 1);
        assert!(hub.offered(1, ToolSearch::Always).deferred.is_empty());
        // `select:` は、返す数の上限より多く選んでも、選んだ物を全部返す（黙って切らない）。
        let found = hub.search("select:mcp__fake__echo,mcp__fake__fail", Some(1), &|_| true);
        assert_eq!(found.len(), 2);
        // 接続を替えたら、読んだ覚えと「入った」の印を消す（読む数の印は変わり、ループが一覧を作り直す）。
        let seq = hub.loaded_seq();
        hub.forget_loaded();
        assert_ne!(hub.loaded_seq(), seq);
        assert_eq!(hub.offered(1, ToolSearch::Always).deferred.len(), 2);
        assert!(
            hub.offered(1_000_000, ToolSearch::Auto(10))
                .deferred
                .is_empty()
        );
        // サーバーの `alwaysLoad: false` は、いつも探して読む形（読んだ物は前もって渡す）。
        let hub = McpHub::default();
        let start = hub.sync(&config);
        hub.start(&start[0], dir.path(), None).await.unwrap();
        hub.state().always_load = vec![("fake".to_owned(), false)];
        assert_eq!(
            names(&hub.offered(1_000_000, ToolSearch::Auto(10)).deferred).len(),
            2
        );
        // `alwaysLoad: true` は、いつも前もって渡す。
        hub.state().always_load = vec![("fake".to_owned(), true)];
        assert!(hub.offered(1, ToolSearch::Always).deferred.is_empty());
    }

    #[tokio::test]
    async fn resources_を出すサーバーの一覧を全部取り_文と画像とバイナリを読む() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_resource_config(dir.path());
        let config = load(dir.path());
        let hub = McpHub::default();
        for server in hub.sync(&config) {
            hub.start(&server, dir.path(), None).await.unwrap();
        }
        // resources を出すと知らせたサーバーだけ。
        let servers = hub.resource_servers();
        let names: Vec<&str> = servers.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["docs"]);
        let client = &servers[0].1;
        // ページを追って、全部を取る。
        let listed = client.list_resources().await.unwrap();
        assert!(!listed.truncated);
        let resources = listed.items;
        let uris: Vec<&str> = resources
            .iter()
            .map(|resource| resource["uri"].as_str().unwrap())
            .collect();
        assert_eq!(
            uris,
            ["docs://readme", "docs://logo", "docs://data", "ui://panel"]
        );
        // 入力欄の `@` の候補には、MCP Apps の画面の resource（ui://）を出さない。
        let mentions: Vec<String> = hub
            .resource_refs()
            .iter()
            .map(ResourceRef::mention)
            .collect();
        assert_eq!(
            mentions,
            ["docs:docs://readme", "docs:docs://logo", "docs:docs://data"]
        );
        // あいまい検索（書く形の頭に合う物を先に。名前でも当たる）。
        let refs = hub.resource_refs();
        let found: Vec<&str> = resource_suggestions(&refs, "LOG")
            .iter()
            .map(|resource| resource.uri.as_str())
            .collect();
        assert_eq!(found, ["docs://logo"]);
        let found = resource_suggestions(&refs, "docs:docs://r");
        assert_eq!(found[0].uri, "docs://readme");
        // 一覧が変わった知らせが届いたら、入力欄の候補のために取り直す。
        assert_eq!(client.call_tool("add", &json!({})).await.content, "added");
        tokio::time::timeout(Duration::from_secs(20), async {
            while !hub.prompts_stale() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("resources の一覧が変わった知らせが届く");
        assert!(hub.refresh_prompts_for_input().await);
        assert!(
            hub.resource_refs()
                .iter()
                .any(|resource| resource.uri == "docs://new")
        );
        let summary = resource_summary("docs", &resources[0]);
        assert_eq!(
            summary,
            json!({"server": "docs", "uri": "docs://readme", "name": "readme", "mimeType": "text/plain", "description": "How to use"})
        );
        // 文はそのまま、画像は添え、画像でないバイナリは中身を出さない。
        let text = client.read_resource("docs://readme").await;
        assert_eq!(
            (text.content.as_str(), text.is_error),
            ("README: hello", false)
        );
        let image = client.read_resource("docs://logo").await;
        assert_eq!(image.attachments.len(), 1, "{}", image.content);
        let data = client.read_resource("docs://data").await;
        assert!(
            data.content.starts_with("[binary resource docs://data"),
            "{}",
            data.content
        );
        assert!(data.attachments.is_empty());
    }

    #[tokio::test]
    async fn 一覧のページは_前に見た_cursor_とページ数の上限で終える() {
        require_python();
        // tools/list は cursor が 1 → 2 → 1 と回り、resources/list は新しい cursor を出し続ける。
        const PAGING_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    cursor = msg.get("params", {}).get("cursor", "")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}, "resources": {}}, "serverInfo": {"name": "paging", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "t" + cursor, "inputSchema": {"type": "object"}}], "nextCursor": {"": "1", "1": "2", "2": "1"}[cursor]}
    elif method == "resources/list":
        page = int(cursor or "0")
        result = {"resources": [{"uri": "r://%d" % page}], "nextCursor": str(page + 1)}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("paging.py"), PAGING_SERVER).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            json!({ "mcpServers": { "paging": { "command": "python3", "args": ["paging.py"] } } })
                .to_string(),
        )
        .unwrap();
        let hub = McpHub::default();
        for server in hub.sync(&load(dir.path())) {
            hub.start(&server, dir.path(), None).await.unwrap();
        }
        let client = hub.resource_servers().remove(0).1;
        let tools = client.list_tools().await.unwrap();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(names, ["t", "t1", "t2"]);
        // 回る cursor で終えたのは、打ち切りではない。
        assert!(!client.list_paged(ListKind::Tools).await.unwrap().truncated);
        // 新しい cursor を出し続けるサーバーは、上限のページで打ち切り、打ち切ったと返す。
        let resources = client.list_resources().await.unwrap();
        assert_eq!(resources.items.len(), MAX_LIST_PAGES);
        assert!(resources.truncated);
    }

    #[tokio::test]
    async fn 長い一覧の文は全部をファイルに置き_mcp_read_output_で続きを読める() {
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        // 上限 10 トークン（英数字は 4 字で 1）を超える一覧の文。
        let max_tokens = 10;
        let text = (0..20)
            .map(|index| format!("docs://item-{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shown = hub
            .text_output_in(dir.path().to_path_buf(), max_tokens, text.clone())
            .await;
        assert!(!shown.is_error);
        assert!(
            shown.content.starts_with("[The result was"),
            "{}",
            shown.content
        );
        assert!(
            !shown.content.contains("docs://item-19"),
            "{}",
            shown.content
        );
        let path = shown
            .content
            .split("Saved at: ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap()
            .trim_end_matches(['.', ']'])
            .to_owned();
        // 置いた物は hub が覚え、続きを読むツールで全部を読める。
        let mut read = String::new();
        let mut offset = 0;
        loop {
            let part = crate::mcp_tools::read_output_in(
                dir.path(),
                &json!({ "path": path, "offset": offset }),
                &|file| hub.owns_output(file),
                max_tokens,
            );
            assert!(!part.is_error, "{}", part.content);
            if let Some((body, _)) = part.content.split_once("\n[End of the result") {
                read.push_str(body);
                break;
            }
            let (body, more) = part.content.split_once("\n…\n[Characters").unwrap();
            read.push_str(body);
            offset = more
                .split("offset ")
                .nth(1)
                .and_then(|rest| rest.trim_end_matches(".]").parse().ok())
                .unwrap();
        }
        assert_eq!(read, text);
        // 短い文は、そのまま返す（置かない）。
        let short = hub
            .text_output_in(dir.path().to_path_buf(), max_tokens, "[]".to_owned())
            .await;
        assert_eq!(short.content, "[]");
    }

    #[tokio::test]
    async fn 渡さないにしたツールは_渡さず_探しても出さず_呼べない() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_fake_config(dir.path(), "fake");
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        hub.start(&start[0], dir.path(), None).await.unwrap();
        hub.set_tools_off(&["mcp:fake/fail".to_owned()]);
        let names: Vec<String> = hub.tools().into_iter().map(|tool| tool.name).collect();
        assert_eq!(names, ["mcp__fake__echo"]);
        assert!(hub.find("mcp__fake__fail").is_none());
        assert!(hub.search("fail", None, &|_| true).is_empty());
        // 設定の画面には、渡さないツールも出す（戻せるように）。
        let status = hub.status(&config);
        let ServerState::Connected(tools) = &status[0].state else {
            panic!("つながっているはず: {status:?}");
        };
        assert_eq!(tools.len(), 2);
    }

    #[test]
    fn 探して読むかと説明の字の上限は_claude_code_と同じ環境変数の形で読む() {
        assert_eq!(ToolSearch::parse(None), ToolSearch::Auto(10));
        assert_eq!(ToolSearch::parse(Some("true")), ToolSearch::Always);
        assert_eq!(ToolSearch::parse(Some("false")), ToolSearch::Never);
        assert_eq!(ToolSearch::parse(Some("auto")), ToolSearch::Auto(10));
        assert_eq!(ToolSearch::parse(Some("auto:5")), ToolSearch::Auto(5));
        assert_eq!(ToolSearch::parse(Some("auto:200")), ToolSearch::Auto(10));
        assert_eq!(description_limits(None), (4_096, 16_384));
        assert_eq!(description_limits(Some("1000")), (1_000, 1_000));
        assert_eq!(description_limits(Some("lots")), (4_096, 16_384));
    }

    #[test]
    fn alwaysload_は真偽だけを読む() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"on": {"command": "a", "alwaysLoad": true}, "off": {"command": "b", "alwaysLoad": false}, "none": {"command": "c"}, "bad": {"command": "d", "alwaysLoad": "yes"}}}"#,
        )
        .unwrap();
        let config = load_with(dir.path(), None, &|_| None);
        let mut always = config.always_load.clone();
        always.sort();
        assert_eq!(always, [("off".to_owned(), false), ("on".to_owned(), true)]);
        assert!(config.skipped.iter().any(|(name, _)| name == "bad"));
    }

    #[tokio::test]
    async fn サーバーを起動してツールを呼べる() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_fake_config(dir.path(), "fake");
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(start.len(), 1);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(2));
        assert!(hub.sync(&config).is_empty());
        let names: Vec<_> = hub.tools().into_iter().map(|tool| tool.name).collect();
        assert_eq!(names, ["mcp__fake__echo", "mcp__fake__fail"]);
        let (tool, client) = hub.find("mcp__fake__echo").unwrap();
        let result = client.call_tool(&tool.tool, &json!({"text": "hi"})).await;
        assert_eq!(
            (result.content.as_str(), result.is_error),
            ("echo: hi", false)
        );
        let (tool, client) = hub.find("mcp__fake__fail").unwrap();
        assert!(client.call_tool(&tool.tool, &json!({})).await.is_error);
        // 設定から消えたら止める。
        hub.sync(&Config::default());
        assert!(hub.tools().is_empty());
    }

    #[tokio::test]
    async fn ツールの一覧が変わったと知らされたら_取り直す() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_fake_config(dir.path(), "fake");
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(2));
        // 知らせが無ければ、取り直さない。
        assert!(!hub.refresh_changed_tools().await);
        let (tool, client) = hub.find("mcp__fake__echo").unwrap();
        // サーバーがツールを足し、一覧が変わったと知らせる（答えの前に知らせが届く）。
        let result = client.call_tool(&tool.tool, &json!({"text": "grow"})).await;
        assert!(!result.is_error);
        assert!(
            hub.find("mcp__fake__extra").is_none(),
            "取り直すまでは前の一覧"
        );
        assert!(hub.refresh_changed_tools().await);
        let names: Vec<_> = hub.tools().into_iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            ["mcp__fake__echo", "mcp__fake__extra", "mcp__fake__fail"]
        );
        // パネルの一覧も変わる。
        let ServerState::Connected(tools) = &hub.status(&config)[0].state else {
            panic!("つながっているはず");
        };
        assert_eq!(tools.len(), 3);
        // 知らせは 1 回分だけ。
        assert!(!hub.refresh_changed_tools().await);
    }

    #[tokio::test]
    async fn 止めたあとに届いた古いつながりの知らせでは_一覧を変えない() {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        write_fake_config(dir.path(), "fake");
        let config = load(dir.path());
        let hub = McpHub::default();
        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(2));
        let (tool, old) = hub.find("mcp__fake__echo").unwrap();
        let _ = old.call_tool(&tool.tool, &json!({"text": "grow"})).await;
        // 止めて、つなぎ直す（新しいつながりは、まだ足していない一覧）。
        hub.stop("fake");
        let start = hub.sync(&config);
        assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(2));
        assert!(!hub.refresh_changed_tools().await);
        assert!(hub.find("mcp__fake__extra").is_none());
    }

    /// ツールの一覧を返す前に合図で止まり、決めた回数だけ失敗できる、Streamable HTTP の偽の MCP サーバー。
    /// `grow` を呼ぶとツールを 1 つ足し（`extra_<n>`）、一覧が変わった知らせを送ってから答えます。
    #[derive(Default)]
    struct ListFake {
        version: Mutex<u32>,
        /// あれば、次の 1 回の tools/list は、答えを作ったあと（一覧はその時点の物）この合図まで待つ。
        gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        /// 止めた tools/list に届いたら鳴らす合図。
        reached: Arc<tokio::sync::Notify>,
        /// この数だけ、tools/list に 500 で答える。
        fail_lists: Mutex<u32>,
        /// 届いた GET の数（GET には 405 で答える）。
        gets: Mutex<u32>,
    }

    async fn list_server() -> (String, Arc<ListFake>) {
        use axum::response::IntoResponse;
        let fake = Arc::new(ListFake::default());
        let state = fake.clone();
        let get_state = fake.clone();
        let router = axum::Router::new().route(
            "/mcp",
            // サーバーからの知らせを受ける GET の流れは出していない（405）。数だけ数える。
            axum::routing::get(move || {
                let fake = get_state.clone();
                async move {
                    *lock(&fake.gets) += 1;
                    axum::http::StatusCode::METHOD_NOT_ALLOWED
                }
            })
            .post(move |body: String| {
                let fake = state.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let Some(id) = message.get("id").cloned() else {
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    };
                    let reply = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    match message["method"].as_str().unwrap_or_default() {
                        "initialize" => axum::Json(reply(json!({
                            "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": { "listChanged": true } },
                        })))
                        .into_response(),
                        "tools/list" => {
                            {
                                let mut fails = lock(&fake.fail_lists);
                                if *fails > 0 {
                                    *fails -= 1;
                                    return axum::http::StatusCode::INTERNAL_SERVER_ERROR
                                        .into_response();
                                }
                            }
                            // 一覧は、待つ前のこの時点の物（待つ間に増えても、古いまま答える）。
                            let version = *lock(&fake.version);
                            let mut tools = vec![json!({ "name": "grow", "inputSchema": { "type": "object" } })];
                            tools.extend((1..=version).map(|n| {
                                json!({ "name": format!("extra_{n}"), "inputSchema": { "type": "object" } })
                            }));
                            let gate = lock(&fake.gate).take();
                            if let Some(gate) = gate {
                                fake.reached.notify_one();
                                gate.notified().await;
                            }
                            axum::Json(reply(json!({ "tools": tools }))).into_response()
                        }
                        "tools/call" => {
                            *lock(&fake.version) += 1;
                            let notice = json!({ "jsonrpc": "2.0", "method": TOOLS_LIST_CHANGED });
                            let answer = reply(json!({ "content": [{ "type": "text", "text": "grown" }] }));
                            sse_body(vec![
                                format!("event: message\ndata: {notice}\n\n"),
                                format!("event: message\ndata: {answer}\n\n"),
                            ])
                        }
                        _ => axum::Json(reply(json!({}))).into_response(),
                    }
                }
            }),
        );
        (serve(router).await, fake)
    }

    /// `list_server` につないだ hub（`lists` という名前）。
    async fn list_hub() -> (Arc<McpHub>, Arc<ListFake>, ServerConfig, tempfile::TempDir) {
        let (base, fake) = list_server().await;
        let server = ServerConfig {
            name: "lists".to_owned(),
            transport: Transport::Http {
                url: format!("{base}/mcp"),
                // OAuth を使わない（転送も既定のまま）。
                headers: vec![("Authorization".to_owned(), "Bearer t".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(McpHub::default());
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        (hub, fake, server, dir)
    }

    async fn grow(hub: &McpHub) {
        let (_, client) = hub.find("mcp__lists__grow").unwrap();
        assert!(!client.call_tool("grow", &json!({})).await.is_error);
    }

    fn tool_names(hub: &McpHub) -> Vec<String> {
        hub.tools().into_iter().map(|tool| tool.name).collect()
    }

    #[tokio::test]
    async fn 取り直しの古い答えは_あとから取った新しい一覧を上書きしない() {
        let (hub, fake, _server, _dir) = list_hub().await;
        grow(&hub).await;
        // 1 回目の取り直しは、extra_1 までの一覧を作ったところで止まる。
        let gate = Arc::new(tokio::sync::Notify::new());
        *lock(&fake.gate) = Some(gate.clone());
        let slow = tokio::spawn({
            let hub = hub.clone();
            async move { hub.refresh_changed_tools().await }
        });
        fake.reached.notified().await;
        // その間にもう 1 つ増え、2 回目の取り直しが extra_2 までの一覧を先に入れる。
        grow(&hub).await;
        assert!(hub.refresh_changed_tools().await);
        assert!(tool_names(&hub).contains(&"mcp__lists__extra_2".to_owned()));
        // 遅れて届いた 1 回目の答え（extra_1 まで）は、古いので入れない。
        gate.notify_one();
        assert!(!slow.await.unwrap());
        assert_eq!(
            tool_names(&hub),
            [
                "mcp__lists__grow",
                "mcp__lists__extra_1",
                "mcp__lists__extra_2"
            ]
        );
    }

    #[tokio::test]
    async fn 取り直しの途中でつなぎ直したら_古いつながりの答えは入れない() {
        let (hub, fake, server, dir) = list_hub().await;
        grow(&hub).await;
        let gate = Arc::new(tokio::sync::Notify::new());
        *lock(&fake.gate) = Some(gate.clone());
        // 古いつながりの取り直しは、extra_1 までの一覧を作ったところで止まる。
        let slow = tokio::spawn({
            let hub = hub.clone();
            async move { hub.refresh_changed_tools().await }
        });
        fake.reached.notified().await;
        grow(&hub).await;
        // 止めて、つなぎ直す（同じ名前の新しいつながりは、extra_2 までの一覧で始まる）。
        hub.stop("lists");
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(3));
        // 古いつながりの答えは、名前が同じでも、つながり（Arc）が違うので入れない。
        gate.notify_one();
        assert!(!slow.await.unwrap());
        assert_eq!(
            tool_names(&hub),
            [
                "mcp__lists__grow",
                "mcp__lists__extra_1",
                "mcp__lists__extra_2"
            ]
        );
    }

    #[tokio::test]
    async fn 取り直しに失敗したら_次の依頼でまた取り直し_続けて失敗したら諦める() {
        let (hub, fake, _server, _dir) = list_hub().await;
        // 2 回失敗してから取れる。失敗の間は印を残し、次の依頼の前にまた取り直す。
        *lock(&fake.fail_lists) = 2;
        grow(&hub).await;
        assert!(!hub.refresh_changed_tools().await);
        assert!(!hub.refresh_changed_tools().await);
        assert!(hub.refresh_changed_tools().await);
        assert!(tool_names(&hub).contains(&"mcp__lists__extra_1".to_owned()));
        // 上限の回数だけ続けて失敗したら諦め、次の知らせまでは取りに行かない。
        let fails = MAX_TOOL_REFRESH_TRIES + 2;
        *lock(&fake.fail_lists) = fails;
        grow(&hub).await;
        for _ in 0..MAX_TOOL_REFRESH_TRIES {
            assert!(!hub.refresh_changed_tools().await);
        }
        assert!(!hub.refresh_changed_tools().await);
        assert_eq!(
            *lock(&fake.fail_lists),
            fails - MAX_TOOL_REFRESH_TRIES,
            "諦めたあとは取りに行かない"
        );
        assert!(!tool_names(&hub).contains(&"mcp__lists__extra_2".to_owned()));
        // 次の知らせが来たら、また取り直す（残りの失敗のあとに取れる）。
        *lock(&fake.fail_lists) = 0;
        grow(&hub).await;
        assert!(hub.refresh_changed_tools().await);
        assert!(tool_names(&hub).contains(&"mcp__lists__extra_3".to_owned()));
    }

    /// GET の流れでも知らせを送る、Streamable HTTP の偽の MCP サーバー。
    #[derive(Default)]
    struct ListenFake {
        /// GET の流れに送る口（GET が届いたら入る）。
        stream: Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
        /// GET が届いたら鳴らす合図。
        listening: Arc<tokio::sync::Notify>,
        /// GET に付いていた会話の ID。
        get_session: Mutex<Option<String>>,
        /// POST で届いた、サーバーからの依頼への答え（id）。
        replies: Mutex<Vec<Value>>,
        /// ツールを足した数（tools/list の答えに出す）。
        version: Mutex<u32>,
        /// GET の答え方。
        get_mode: Mutex<GetMode>,
        /// 届いた GET の数。
        gets: Mutex<u32>,
        /// GET に付いていた見出し（accept・mcp-protocol-version・authorization）。
        get_headers: Mutex<Vec<(String, Option<String>)>>,
        /// あれば、サーバーからの依頼への答え（POST）は、この入場券が出るまで待たせる（答えの送り手を止める）。
        reply_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// 答えの POST が届いたら鳴らす合図。
        reply_reached: Arc<tokio::sync::Notify>,
    }

    /// 偽のサーバーの、GET の答え方。
    #[derive(Clone, Debug, Default)]
    enum GetMode {
        /// 流れを開いたままにする（`stream` で送る）。
        #[default]
        Stream,
        /// 何も送らずに、すぐ閉じる（短く閉じた 1 回）。
        CloseAtOnce,
        /// `retry: 0` を付けて、きれいに閉じる（開き直すよう求める）。この数だけ続けたあとは、流れを開いたままにする。
        RetryThenStream(u32),
        /// 401 で答える。
        Unauthorized,
        /// 改行の無い、上限を超える 1 件を送る。
        Huge,
        /// この URL へ転送する。
        RedirectTo(String),
    }

    async fn listen_server() -> (String, Arc<ListenFake>) {
        use axum::response::IntoResponse;
        let fake = Arc::new(ListenFake::default());
        let (get_fake, post_fake) = (fake.clone(), fake.clone());
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::get(move |headers: axum::http::HeaderMap| {
                let fake = get_fake.clone();
                async move {
                    let header = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_owned)
                    };
                    *lock(&fake.get_session) = header(SESSION_HEADER);
                    *lock(&fake.gets) += 1;
                    *lock(&fake.get_headers) = ["accept", PROTOCOL_HEADER, "authorization"]
                        .iter()
                        .map(|name| ((*name).to_owned(), header(name)))
                        .collect();
                    let mode = lock(&fake.get_mode).clone();
                    let gets = *lock(&fake.gets);
                    match mode {
                        GetMode::Stream => {}
                        GetMode::RetryThenStream(count) if gets > count => {}
                        GetMode::CloseAtOnce => return sse_body(Vec::new()),
                        GetMode::RetryThenStream(_) => {
                            return sse_body(vec!["retry: 0\n\n".to_owned()]);
                        }
                        GetMode::Unauthorized => {
                            return axum::http::StatusCode::UNAUTHORIZED.into_response();
                        }
                        GetMode::Huge => {
                            return sse_body(vec![format!(
                                "data: {}",
                                "a".repeat(MAX_EVENT_BYTES + 1)
                            )]);
                        }
                        GetMode::RedirectTo(target) => {
                            return axum::response::Redirect::temporary(&target).into_response();
                        }
                    }
                    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                    *lock(&fake.stream) = Some(tx);
                    fake.listening.notify_one();
                    let body = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv()
                            .await
                            .map(|text| (Ok::<_, std::convert::Infallible>(text), rx))
                    });
                    axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from_stream(body))
                        .unwrap()
                }
            })
            .post(move |body: String| {
                let fake = post_fake.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let Some(id) = message.get("id").cloned() else {
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    };
                    // サーバーからの依頼への答え（method が無い）。
                    if message.get("method").is_none() {
                        fake.reply_reached.notify_one();
                        let gate = lock(&fake.reply_gate).clone();
                        if let Some(gate) = gate {
                            gate.acquire().await.unwrap().forget();
                        }
                        lock(&fake.replies).push(message);
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    }
                    let result = match message["method"].as_str().unwrap_or_default() {
                        "initialize" => json!({ "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": { "listChanged": true } } }),
                        "tools/list" => {
                            let version = *lock(&fake.version);
                            let mut tools = vec![json!({ "name": "echo", "inputSchema": { "type": "object" } })];
                            tools.extend((1..=version).map(|n| {
                                json!({ "name": format!("extra_{n}"), "inputSchema": { "type": "object" } })
                            }));
                            json!({ "tools": tools })
                        }
                        _ => json!({}),
                    };
                    (
                        [(SESSION_HEADER, "s-1")],
                        axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                    )
                        .into_response()
                }
            }),
        );
        (serve(router).await, fake)
    }

    #[tokio::test]
    async fn streamable_http_は_get_の流れで_依頼が無いときの知らせも受ける() {
        let (base, fake) = listen_server().await;
        let server = ServerConfig {
            name: "live".to_owned(),
            transport: Transport::Http {
                url: format!("{base}/mcp"),
                headers: vec![("Authorization".to_owned(), "Bearer t".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        // つないだあと、GET の流れが開く（会話の ID を付けて）。
        fake.listening.notified().await;
        assert_eq!(lock(&fake.get_session).as_deref(), Some("s-1"));
        let stream = lock(&fake.stream).clone().unwrap();
        // 依頼が無いときに、サーバーがツールを足し、一覧が変わったと知らせる。
        *lock(&fake.version) += 1;
        stream
            .send(format!(
                "event: message\ndata: {}\n\n",
                json!({ "jsonrpc": "2.0", "method": TOOLS_LIST_CHANGED })
            ))
            .unwrap();
        // サーバーからの依頼（ping）も届き、答えは POST で返る。届いたら、知らせはその前に読まれている。
        stream
            .send(format!(
                "event: message\ndata: {}\n\n",
                json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" })
            ))
            .unwrap();
        // 答えが届くのを待つ上限（届けば、すぐ抜ける）。
        tokio::time::timeout(Duration::from_secs(10), async {
            while lock(&fake.replies).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("ping の答えが POST で届く");
        assert_eq!(lock(&fake.replies)[0]["id"], "p1");
        assert!(hub.refresh_changed_tools().await);
        assert!(hub.find("mcp__live__extra_1").is_some());
    }

    #[tokio::test]
    async fn 手元のサーバーの_roots_list_には_作業フォルダと足したフォルダを_file_の_uri_で答える()
    {
        // tools/call を受けたら roots/list を聞き、答えをそのまま返す、手元（stdio）の偽サーバー。
        const ROOTS_SERVER: &str = r#"
import json, sys
caps = None
while True:
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        caps = msg["params"]["capabilities"]
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "roots", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "roots", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        print(json.dumps({"jsonrpc": "2.0", "id": "r1", "method": "roots/list"}), flush=True)
        answer = json.loads(sys.stdin.readline())
        result = {"content": [{"type": "text", "text": json.dumps({"caps": caps, "answer": answer})}]}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;
        assert!(
            std::process::Command::new("python3")
                .arg("--version")
                .output()
                .is_ok(),
            "python3 が要ります"
        );
        let dir = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("roots_mcp.py"), ROOTS_SERVER).unwrap();
        let config = ServerConfig {
            name: "roots".to_owned(),
            transport: Transport::Stdio {
                command: "python3".to_owned(),
                args: vec!["roots_mcp.py".to_owned()],
                env: Vec::new(),
            },
        };
        let options = StartOptions {
            roots: vec![dir.path().to_path_buf(), added.path().to_path_buf()],
            ..StartOptions::default()
        };
        let client = tokio::time::timeout(
            Duration::from_secs(20),
            Client::start(&config, dir.path(), None, options),
        )
        .await
        .expect("起動する")
        .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            client.call_tool("roots", &json!({})),
        )
        .await
        .expect("答えが来る");
        let echoed: Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(echoed["caps"]["roots"], json!({"listChanged": true}));
        assert_eq!(echoed["answer"]["id"], "r1");
        let uris: Vec<String> = echoed["answer"]["result"]["roots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|root| root["uri"].as_str().unwrap().to_owned())
            .collect();
        let uri = |path: &Path| reqwest::Url::from_directory_path(path).unwrap().to_string();
        assert_eq!(uris, [uri(dir.path()), uri(added.path())]);
    }

    /// 進み具合・取り消し・roots の知らせを確かめる、手元（stdio）の偽サーバー。
    /// - `steps`: 進み具合を 30 回（50 ミリ秒ごと）知らせてから、受けた `progressToken` と依頼の番号を答える。
    /// - `hang`: 答えない。
    /// - `seen`: これまでに受けた知らせ（`method` と `params`）を答える。
    const PROGRESS_SERVER: &str = r#"
import json, sys, time
seen = []
def send(obj):
    print(json.dumps(obj), flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    if "id" not in msg:
        seen.append({"method": method, "params": msg.get("params")})
        continue
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "progress", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": name, "inputSchema": {"type": "object"}} for name in ["steps", "hang", "logs", "seen"]]}
    elif method == "tools/call":
        name = msg["params"]["name"]
        token = msg["params"].get("_meta", {}).get("progressToken")
        if name == "hang":
            seen.append({"method": "hang", "id": msg["id"]})
            continue
        if name == "logs":
            for step in range(30):
                send({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info", "data": step}})
                time.sleep(0.05)
            result = {"content": [{"type": "text", "text": "logged"}]}
            send({"jsonrpc": "2.0", "id": msg["id"], "result": result})
            continue
        if name == "steps":
            for step in range(1, 31):
                send({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": token, "progress": step, "total": 30, "message": "step"}})
                time.sleep(0.05)
            result = {"content": [{"type": "text", "text": json.dumps({"token": token, "id": msg["id"]})}]}
        else:
            result = {"content": [{"type": "text", "text": json.dumps(seen)}]}
    else:
        send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": "no"}})
        continue
    send({"jsonrpc": "2.0", "id": msg["id"], "result": result})
"#;

    /// `PROGRESS_SERVER` を、時間の上限 `timeouts` で起動します。
    async fn progress_client(
        timeouts: ServerTimeouts,
        roots: Vec<PathBuf>,
    ) -> (Client, tempfile::TempDir) {
        require_python();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("progress_mcp.py"), PROGRESS_SERVER).unwrap();
        let config = ServerConfig {
            name: "progress".to_owned(),
            transport: Transport::Stdio {
                command: "python3".to_owned(),
                args: vec!["progress_mcp.py".to_owned()],
                env: Vec::new(),
            },
        };
        let options = StartOptions {
            timeouts,
            roots,
            ..StartOptions::default()
        };
        let client = tokio::time::timeout(
            Duration::from_secs(20),
            Client::start(&config, dir.path(), None, options),
        )
        .await
        .expect("起動する")
        .unwrap();
        (client, dir)
    }

    /// 偽サーバーが受けた知らせのうち、`method` の物が `count` 件になるまで聞き直し、それを返します（取り消しの知らせは
    /// 答えの送り手を通るので、聞いた時に届いているとは限らない。合図を待つ）。
    async fn wait_notices(client: &Client, method: &str, count: usize) -> Vec<Value> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let result = client.call_tool("seen", &json!({})).await;
                let seen: Vec<Value> = serde_json::from_str(&result.content).unwrap();
                let found: Vec<Value> = seen
                    .into_iter()
                    .filter(|notice| notice["method"] == method)
                    .collect();
                if found.len() >= count {
                    return found;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("知らせが届く")
    }

    #[tokio::test]
    async fn 進み具合の知らせを行に出し_届く間は無応答の時計を戻す() {
        // 無応答の時計（1 秒）は、進み具合が 50 ミリ秒ごとに届く間は切れない（全部で 1.5 秒かかる）。
        let timeouts = ServerTimeouts {
            startup: Duration::from_secs(20),
            tool: Duration::from_secs(20),
            idle: Some(Duration::from_secs(1)),
        };
        let (client, _dir) = progress_client(timeouts, Vec::new()).await;
        let texts: Mutex<Vec<String>> = Mutex::default();
        let result = client
            .call_tool_with_progress("steps", &json!({}), &|progress| {
                lock(&texts).push(progress.text());
            })
            .await;
        assert!(!result.is_error, "{}", result.content);
        // 進み具合の印は依頼の番号。
        let echoed: Value = serde_json::from_str(&result.content).unwrap();
        assert_eq!(echoed["token"], echoed["id"]);
        let texts = lock(&texts).clone();
        assert_eq!(texts.len(), 30);
        assert_eq!(texts[0], "1/30 · step");
        assert_eq!(texts[29], "30/30 · step");
    }

    #[tokio::test]
    async fn 答えも進み具合も無ければ無応答の時計で止め_取り消しを知らせる() {
        let timeouts = ServerTimeouts {
            startup: Duration::from_secs(20),
            tool: Duration::from_secs(20),
            idle: Some(Duration::from_millis(200)),
        };
        let (client, _dir) = progress_client(timeouts, Vec::new()).await;
        let answer = client.call_answer("hang", &json!({}), &|_| {}).await;
        assert_eq!(answer, Err(CallError::Idle(Duration::from_millis(200))));
        let cancelled = wait_notices(&client, CANCELLED, 1).await;
        assert_eq!(cancelled[0]["params"]["reason"], CANCELLED_BY_TIMEOUT);
        // 取り消したのは、答えなかった呼び出し。
        let hang = wait_notices(&client, "hang", 1).await;
        assert_eq!(cancelled[0]["params"]["requestId"], hang[0]["id"]);
        // 待つ口は片付けてある。
        assert!(lock(&client.inner.progress).is_empty());
    }

    #[tokio::test]
    async fn 進み具合でない知らせが届く間も_無応答の時計を戻す() {
        // ログの知らせが 50 ミリ秒ごとに届く間は、無応答の時計（1 秒）が切れない（全部で 1.5 秒かかる）。
        let timeouts = ServerTimeouts {
            startup: Duration::from_secs(20),
            tool: Duration::from_secs(20),
            idle: Some(Duration::from_secs(1)),
        };
        let (client, _dir) = progress_client(timeouts, Vec::new()).await;
        let answer = client.call_answer("logs", &json!({}), &|_| {}).await;
        assert_eq!(
            answer.map(|result| result["content"][0]["text"].clone()),
            Ok(json!("logged"))
        );
    }

    #[tokio::test]
    async fn 人が止めて呼び出しを落としたら_取り消しを知らせる() {
        let timeouts = ServerTimeouts {
            startup: Duration::from_secs(20),
            tool: Duration::from_secs(20),
            idle: None,
        };
        let (client, _dir) = progress_client(timeouts, Vec::new()).await;
        // 落とすまで待つ長さは、答えない呼び出しなので、いくらでもよい。
        let dropped = tokio::time::timeout(
            Duration::from_millis(100),
            client.call_tool("hang", &json!({})),
        )
        .await;
        assert!(dropped.is_err());
        let cancelled = wait_notices(&client, CANCELLED, 1).await;
        assert_eq!(cancelled[0]["params"]["reason"], CANCELLED_BY_USER);
        let hang = wait_notices(&client, "hang", 1).await;
        assert_eq!(cancelled[0]["params"]["requestId"], hang[0]["id"]);
        assert!(lock(&client.inner.pending).is_empty());
    }

    #[tokio::test]
    async fn 答えを_json_で返すリモートのサーバーの待ちには_無応答の時計を当てず_全体の上限で止めて取り消す()
     {
        use axum::response::IntoResponse;
        let methods: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = methods.clone();
        let cancelled = Arc::new(tokio::sync::Notify::new());
        let heard = cancelled.clone();
        // tools/call の POST には答えない（JSON の答えを返すサーバーが黙ったふり）。
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |body: String| {
                let log = log.clone();
                let heard = heard.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    lock(&log).push(message.clone());
                    if message["method"] == "tools/call" {
                        return std::future::pending::<axum::response::Response>().await;
                    }
                    if message["method"] == CANCELLED {
                        heard.notify_one();
                    }
                    match fake_answer(&message) {
                        Some(answer) => axum::Json(answer).into_response(),
                        None => axum::http::StatusCode::ACCEPTED.into_response(),
                    }
                }
            }),
        );
        let url = format!("{}/mcp", serve(router).await);
        let dir = tempfile::tempdir().unwrap();
        let options = StartOptions {
            limits: quick_limits(),
            // 無応答の時計（50 ミリ秒）は、答えの流れが開いていない JSON の待ちには当てない。
            timeouts: ServerTimeouts {
                startup: Duration::from_secs(20),
                tool: Duration::from_millis(500),
                idle: Some(Duration::from_millis(50)),
            },
            ..StartOptions::default()
        };
        let client = Client::start(&remote(url), dir.path(), None, options)
            .await
            .unwrap();
        let answer = client.call_answer("echo", &json!({}), &|_| {}).await;
        assert_eq!(answer, Err(CallError::TimedOut(Duration::from_millis(500))));
        tokio::time::timeout(Duration::from_secs(20), cancelled.notified())
            .await
            .expect("取り消しの知らせが届く");
        let methods = lock(&methods).clone();
        let call = methods
            .iter()
            .find(|message| message["method"] == "tools/call")
            .unwrap();
        let cancel = methods
            .iter()
            .find(|message| message["method"] == CANCELLED)
            .unwrap();
        assert_eq!(cancel["params"]["requestId"], call["id"]);
        assert_eq!(cancel["params"]["reason"], CANCELLED_BY_TIMEOUT);
    }

    #[tokio::test]
    async fn リモートでも答えの流れが開いたあとは_無応答の時計で止める() {
        use axum::response::IntoResponse;
        // tools/call には SSE の流れを開いたまま、何も送らない。
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |body: String| async move {
                let message: Value = serde_json::from_str(&body).unwrap();
                if message["method"] == "tools/call" {
                    let silent = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
                    return axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from_stream(silent))
                        .unwrap();
                }
                match fake_answer(&message) {
                    Some(answer) => axum::Json(answer).into_response(),
                    None => axum::http::StatusCode::ACCEPTED.into_response(),
                }
            }),
        );
        let url = format!("{}/mcp", serve(router).await);
        let dir = tempfile::tempdir().unwrap();
        let options = StartOptions {
            limits: quick_limits(),
            timeouts: ServerTimeouts {
                startup: Duration::from_secs(20),
                tool: Duration::from_secs(20),
                idle: Some(Duration::from_millis(200)),
            },
            ..StartOptions::default()
        };
        let client = Client::start(&remote(url), dir.path(), None, options)
            .await
            .unwrap();
        let answer = client.call_answer("echo", &json!({}), &|_| {}).await;
        assert_eq!(answer, Err(CallError::Idle(Duration::from_millis(200))));
    }

    /// `helper_server` に届いた (method, text, authorization)。
    type HelperSeen = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

    /// `headersHelper` を使う Streamable HTTP の偽サーバー。`text` が `"needs-new"` の tools/call だけは、動かし直した
    /// あとのトークン（`Bearer h2`）でないと 401 を返し、`"hang"` の tools/call には答えない。届いた
    /// (method, text, authorization) を覚えます。
    async fn helper_server() -> (String, HelperSeen) {
        use axum::response::IntoResponse;
        let seen: HelperSeen = Arc::default();
        let log = seen.clone();
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |headers: axum::http::HeaderMap, body: String| {
                let log = log.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let method = message["method"].as_str().unwrap_or_default().to_owned();
                    let text = message["params"]["arguments"]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    lock(&log).push((method.clone(), text.clone(), auth.clone()));
                    if method == "tools/call" && text == "hang" {
                        return std::future::pending::<axum::response::Response>().await;
                    }
                    // 401 でない誤り（JSON-RPC の誤り）を、少し遅れて返す。
                    if method == "tools/call" && text == "boom" {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        return axum::Json(json!({
                            "jsonrpc": "2.0",
                            "id": message["id"],
                            "error": { "code": -32000, "message": "boom" },
                        }))
                        .into_response();
                    }
                    if method == "tools/call"
                        && text == "needs-new"
                        && auth.as_deref() != Some("Bearer h2")
                    {
                        return axum::http::StatusCode::UNAUTHORIZED.into_response();
                    }
                    // resources/read も、動かし直したあとのトークンでないと 401 を返す。
                    if method == "resources/read" {
                        if auth.as_deref() != Some("Bearer h2") {
                            return axum::http::StatusCode::UNAUTHORIZED.into_response();
                        }
                        let uri = message["params"]["uri"].clone();
                        return axum::Json(json!({
                            "jsonrpc": "2.0",
                            "id": message["id"],
                            "result": { "contents": [{ "uri": uri, "text": "read again" }] },
                        }))
                        .into_response();
                    }
                    match fake_answer(&message) {
                        Some(answer) => axum::Json(answer).into_response(),
                        None => axum::http::StatusCode::ACCEPTED.into_response(),
                    }
                }
            }),
        );
        (format!("{}/mcp", serve(router).await), seen)
    }

    #[tokio::test]
    async fn resource_を読む道でも_401_なら_headers_helper_を動かし直して_1_回やり直す() {
        let (url, seen) = helper_server().await;
        let (client, dir) = helper_client(url, Duration::from_secs(20)).await;
        let read = client.read_resource("docs://a").await;
        assert_eq!(
            (read.content.as_str(), read.is_error),
            ("read again", false)
        );
        assert_eq!(helper_runs(dir.path()), "2");
        let reads: Vec<Option<String>> = lock(&seen)
            .iter()
            .filter(|(method, _, _)| method == "resources/read")
            .map(|(_, _, auth)| auth.clone())
            .collect();
        assert_eq!(
            reads,
            [Some("Bearer h1".to_owned()), Some("Bearer h2".to_owned())]
        );
    }

    /// 動かすたびに数を 1 つ増やし、その数のトークン（`Bearer h<数>`）を出す `headersHelper` で、`url` につなぎます。
    async fn helper_client(url: String, tool: Duration) -> (Client, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("helper.sh"),
            r#"n=$(cat count 2>/dev/null || echo 0); n=$((n+1)); echo $n > count; printf '{"Authorization":"Bearer h%s"}' "$n""#,
        )
        .unwrap();
        let server = ServerConfig {
            name: "web".to_owned(),
            transport: Transport::Http {
                url,
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: Some(HeadersHelper {
                    command: "sh helper.sh".to_owned(),
                    dir: dir.path().to_path_buf(),
                    from_work_folder: false,
                }),
            },
        };
        let options = StartOptions {
            limits: quick_limits(),
            timeouts: ServerTimeouts {
                startup: Duration::from_secs(20),
                tool,
                idle: None,
            },
            ..StartOptions::default()
        };
        let client = Client::start(&server, dir.path(), None, options)
            .await
            .unwrap();
        (client, dir)
    }

    fn helper_runs(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("count"))
            .unwrap()
            .trim()
            .to_owned()
    }

    #[tokio::test]
    async fn headers_helper_のつながりでも_時間切れの呼び出しはやり直さない() {
        let (url, seen) = helper_server().await;
        let (client, dir) = helper_client(url, Duration::from_millis(300)).await;
        let answer = client
            .call_answer("echo", &json!({ "text": "hang" }), &|_| {})
            .await;
        assert_eq!(answer, Err(CallError::TimedOut(Duration::from_millis(300))));
        // 動かし直さず、呼び直さない。
        assert_eq!(helper_runs(dir.path()), "1");
        let calls = lock(&seen)
            .iter()
            .filter(|(method, _, _)| method == "tools/call")
            .count();
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn 並んだ呼び出しのうち_401_を受けた側だけが_動かし直してやり直す() {
        let (url, seen) = helper_server().await;
        let (client, dir) = helper_client(url, Duration::from_secs(20)).await;
        // もう 1 本は、401 のあとに、401 でない誤りで終わる（その誤りでは、やり直さない）。
        let (needs_new, boom) = (json!({ "text": "needs-new" }), json!({ "text": "boom" }));
        let (denied, failed) = tokio::join!(
            client.call_answer("echo", &needs_new, &|_| {}),
            client.call_answer("echo", &boom, &|_| {}),
        );
        assert!(denied.is_ok(), "{denied:?}");
        assert!(matches!(failed, Err(CallError::Server(_))), "{failed:?}");
        // 動かし直したのは 1 回だけ（つないだときと合わせて 2 回）。
        assert_eq!(helper_runs(dir.path()), "2");
        let calls = |text: &str| {
            lock(&seen)
                .iter()
                .filter(|(method, sent, _)| method == "tools/call" && sent == text)
                .count()
        };
        // 断られた側だけが呼び直し、もう 1 本は 1 回だけ呼んだ。
        assert_eq!(calls("needs-new"), 2);
        assert_eq!(calls("boom"), 1);
    }

    #[test]
    fn 作業フォルダの_headers_helper_は_利用者のシェルの中で_コマンドの前にトークンなどの環境変数を外す()
     {
        let helper = |from_work_folder| HeadersHelper {
            command: "get-token".to_owned(),
            dir: PathBuf::new(),
            from_work_folder,
        };
        // 書き方を知っているシェルは、そのシェルのまま、外す文をコマンドの前に置く。
        let (shell, line) = helper_command(&helper(true), "/bin/zsh");
        assert_eq!(shell, "/bin/zsh");
        assert!(line.starts_with(&hide_variables_prefix(HelperShell::Posix)));
        assert!(line.ends_with("get-token"));
        let (shell, line) = helper_command(&helper(true), "/opt/homebrew/bin/fish");
        assert_eq!(shell, "/opt/homebrew/bin/fish");
        assert!(line.starts_with(&hide_variables_prefix(HelperShell::Fish)));
        // 書き方を知らないシェル（tcsh など）のときだけ、/bin/sh で動かす。
        let (shell, _) = helper_command(&helper(true), "/bin/tcsh");
        assert_eq!(shell, "/bin/sh");
        // 全体の設定の物は、そのまま動かす。
        assert_eq!(
            helper_command(&helper(false), "/bin/zsh"),
            ("/bin/zsh".to_owned(), "get-token".to_owned())
        );
        // 外す文は、シェルの中で入った物（設定が入れ直した物）も外す。/bin/sh と、zsh の書き方のコマンドで確かめる。
        let run = |shell: &str, args: &[&str], command: &str| {
            let output = std::process::Command::new(shell)
                .args(args)
                .arg(format!(
                    "export MY_TOKEN=t api_key=k PLAIN=p; {}{command}",
                    hide_variables_prefix(HelperShell::Posix)
                ))
                .env("HISTFILE", "/dev/null")
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        assert_eq!(
            run(
                "/bin/sh",
                &["-c"],
                "printf '%s,%s,%s' \"${MY_TOKEN:-none}\" \"${api_key:-none}\" \"${PLAIN:-none}\""
            ),
            "none,none,p"
        );
        #[cfg(target_os = "macos")]
        {
            assert!(Path::new("/bin/zsh").exists(), "macOS には /bin/zsh がある");
            // zsh だけの書き方（`print -r --` と `${(U)…}`）も、そのまま動く。`-f` で利用者の設定は読まない。
            assert_eq!(
                run(
                    "/bin/zsh",
                    &["-f", "-c"],
                    "print -r -- \"${MY_TOKEN:-none},${api_key:-none},${(U)PLAIN}\""
                ),
                "none,none,P\n"
            );
        }
    }

    /// fish が入っている機械で `cargo test -- --ignored fish_` で流す（無い機械では、落ちずに流さないと分かる形にする）。
    #[test]
    #[ignore = "fish が要る"]
    fn fish_があるときは_fish_の書き方の外す文でも_トークンなどの環境変数を外す() {
        // `--no-config` で利用者の設定は読まない。シェルの中で入った物も外す。
        let output = std::process::Command::new("fish")
            .args(["--no-config", "-c"])
            .arg(format!(
                "set -gx MY_TOKEN t; set -gx api_key k; set -gx PLAIN p; {}printf '%s,%s,%s' (set -q MY_TOKEN; and echo $MY_TOKEN; or echo none) (set -q api_key; and echo $api_key; or echo none) $PLAIN",
                hide_variables_prefix(HelperShell::Fish)
            ))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "none,none,p");
    }

    #[test]
    fn 起こす前のアプリの環境からも_名前として扱えない物まで_名前を_1_つずつ渡して外す() {
        let mut process = tokio::process::Command::new("/bin/sh");
        hide_variables_from(
            &mut process,
            ["BAD-NAME_TOKEN", "PATH", "my.secret"].map(std::ffi::OsString::from),
        );
        let removed: Vec<String> = process
            .as_std()
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(removed, ["BAD-NAME_TOKEN", "my.secret"]);
    }

    #[tokio::test]
    async fn headers_helper_がうまく終わったら_裏で起こした物は止めない() {
        let dir = tempfile::tempdir().unwrap();
        let helper = HeadersHelper {
            command: "sleep 30 >/dev/null 2>&1 & echo $! > child; printf '{}'".to_owned(),
            dir: dir.path().to_path_buf(),
            from_work_folder: false,
        };
        let answer =
            run_headers_helper(&helper, "web", "http://127.0.0.1/", Duration::from_secs(20)).await;
        assert_eq!(answer, Ok(Vec::new()));
        let child: i32 = std::fs::read_to_string(dir.path().join("child"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // 止めの合図を送らない（送るなら、すぐ送る）ので、少し待っても残っている。
        tokio::time::sleep(Duration::from_millis(200)).await;
        // SAFETY: 合図 0 は、プロセスがあるかを確かめるだけ。
        let alive = unsafe { libc::kill(child, 0) } == 0;
        // 片付ける。
        // SAFETY: このテストが起こした sleep を止めるだけ。
        unsafe { libc::kill(child, libc::SIGKILL) };
        assert!(alive, "うまく終わった helper の裏の物を止めてしまった");
    }

    #[tokio::test]
    async fn headers_helper_を諦めたら_起こしたプロセスの組ごと止める() {
        let dir = tempfile::tempdir().unwrap();
        // 裏で長く眠る子を起こし、その番号を書いてから待ち続ける。
        let helper = HeadersHelper {
            command: "sleep 30 & echo $! > child; wait".to_owned(),
            dir: dir.path().to_path_buf(),
            from_work_folder: false,
        };
        let answer = run_headers_helper(
            &helper,
            "web",
            "http://127.0.0.1/",
            Duration::from_millis(300),
        )
        .await;
        assert!(answer.is_err());
        let child: i32 = std::fs::read_to_string(dir.path().join("child"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // 止めの合図が届くのを待つ（合図を送ってから止まるまでの間だけ）。
        let gone = tokio::time::timeout(Duration::from_secs(10), async {
            // SAFETY: 合図 0 は、プロセスがあるかを確かめるだけで、何もしない。
            while unsafe { libc::kill(child, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(gone.is_ok(), "裏の子プロセスが残っています");
    }

    #[tokio::test]
    async fn 足したフォルダが変わったら_手元のサーバーに_roots_の変化を知らせる() {
        let first = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        let (client, _dir) =
            progress_client(ServerTimeouts::default(), vec![first.path().to_path_buf()]).await;
        client.set_roots(&[first.path().to_path_buf(), added.path().to_path_buf()]);
        wait_notices(&client, ROOTS_LIST_CHANGED, 1).await;
        // 答えが変わらなければ知らせない（同じ並びをもう一度入れても、増えない）。
        client.set_roots(&[first.path().to_path_buf(), added.path().to_path_buf()]);
        let result = client.call_tool("seen", &json!({})).await;
        let seen: Vec<Value> = serde_json::from_str(&result.content).unwrap();
        assert_eq!(
            seen.iter()
                .filter(|notice| notice["method"] == ROOTS_LIST_CHANGED)
                .count(),
            1
        );
        let roots = lock(&client.inner.roots).clone().unwrap();
        assert_eq!(roots.len(), 2);
    }

    #[test]
    fn 無応答の時計は_つなぎ方ごとの既定と環境変数から決め_全体の上限より長くしない() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"local": {"command": "local"}, "web": {"url": "https://mcp.example/"}, "slow": {"url": "https://slow.example/", "timeout": 3600000}}}"#,
        )
        .unwrap();
        let of = |config: &Config, name: &str| {
            config
                .timeouts
                .iter()
                .find(|(server, _)| server == name)
                .map(|(_, timeouts)| *timeouts)
                .unwrap()
        };
        // 既定: 全体は約 28 時間、無応答は手元 30 分・リモート 5 分。サーバーの `timeout` があれば、少なくともその長さ。
        let config = load_with(dir.path(), None, &|_| None);
        assert_eq!(
            of(&config, "local").tool,
            Duration::from_millis(100_000_000)
        );
        assert_eq!(
            of(&config, "local").idle,
            Some(Duration::from_secs(30 * 60))
        );
        assert_eq!(of(&config, "web").idle, Some(Duration::from_secs(5 * 60)));
        assert_eq!(
            of(&config, "slow"),
            ServerTimeouts {
                startup: START_TIMEOUT,
                tool: Duration::from_secs(3600),
                idle: Some(Duration::from_secs(3600)),
            }
        );
        // 0 なら無応答の時計を使わない。
        let off = |name: &str| (name == IDLE_TIMEOUT_VAR).then(|| "0".to_owned());
        let config = load_with(dir.path(), None, &off);
        assert_eq!(of(&config, "web").idle, None);
        // 1000 未満は 1 秒にする。
        let tiny = |name: &str| (name == IDLE_TIMEOUT_VAR).then(|| "10".to_owned());
        let config = load_with(dir.path(), None, &tiny);
        assert_eq!(of(&config, "local").idle, Some(MIN_TIMEOUT));
        // 全体の上限（`MCP_TOOL_TIMEOUT`）より長くしない。
        let capped = |name: &str| match name {
            IDLE_TIMEOUT_VAR => Some("7200000".to_owned()),
            TOOL_TIMEOUT_VAR => Some("60000".to_owned()),
            _ => None,
        };
        let config = load_with(dir.path(), None, &capped);
        assert_eq!(of(&config, "web").idle, Some(Duration::from_secs(60)));
        // 読めない値は、既定に戻して知らせる。
        let bad = |name: &str| (name == IDLE_TIMEOUT_VAR).then(|| "soon".to_owned());
        let config = load_with(dir.path(), None, &bad);
        assert_eq!(of(&config, "web").idle, Some(Duration::from_secs(5 * 60)));
        assert!(
            config
                .warnings
                .contains(&ConfigWarning::BadTimeoutVariable(IDLE_TIMEOUT_VAR))
        );
    }

    #[test]
    fn 進み具合は数と全体と文を読み_行に出す文にする() {
        let progress = |params: Value| Progress::parse(&params);
        assert_eq!(
            progress(json!({"progress": 3, "total": 10, "message": " reading "}))
                .unwrap()
                .text(),
            "3/10 · reading"
        );
        assert_eq!(progress(json!({"progress": 0.5})).unwrap().text(), "0.5");
        assert_eq!(
            progress(json!({"progress": 2, "message": ""}))
                .unwrap()
                .text(),
            "2"
        );
        assert_eq!(progress(json!({"progress": "3"})), None);
        // 長い文は、決まった字の数で切る。
        let long = progress(
            json!({"progress": 1, "message": "あ".repeat(MAX_PROGRESS_MESSAGE_CHARS * 2)}),
        )
        .unwrap()
        .text();
        assert_eq!(
            long.strip_prefix("1 · ").unwrap().chars().count(),
            MAX_PROGRESS_MESSAGE_CHARS
        );
    }

    #[test]
    fn headers_helper_は設定から読み_確認の文にコマンドを出す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"web": {"url": "https://mcp.example/", "headersHelper": " get-token --json "}, "bad": {"url": "https://mcp.example/", "headersHelper": 5}}}"#,
        )
        .unwrap();
        let config = load_with(dir.path(), None, &|_| None);
        assert!(config.skipped.iter().any(|(name, _)| name == "bad"));
        let web = &config.servers[0];
        assert_eq!(
            web.headers_helper(),
            Some(&HeadersHelper {
                command: "get-token --json".to_owned(),
                dir: dir.path().to_path_buf(),
                from_work_folder: true,
            })
        );
        assert!(
            config
                .approval_line(web)
                .ends_with("\nheadersHelper: get-token --json"),
            "{}",
            config.approval_line(web)
        );
        // 確認にはつなぎ方の名前を付け、設定の画面の行（名前を別に出す）には付けない（2 回出さない）。
        assert!(web.command_line().starts_with("HTTP https://mcp.example/"));
        assert!(web.remote_detail().starts_with("https://mcp.example/"));
        assert_eq!(web.kind_label(), "HTTP");
        // 全体の設定に書いた物は、そのフォルダで動かし、環境変数を外さない。
        let global_dir = tempfile::tempdir().unwrap();
        let global = global_dir.path().join("mcp.json");
        std::fs::write(
            &global,
            r#"{"mcpServers": {"mine": {"url": "https://mcp.example/", "headersHelper": "get-token"}}}"#,
        )
        .unwrap();
        let empty = tempfile::tempdir().unwrap();
        let config = load_with(empty.path(), Some(&global), &|_| None);
        let helper = config.servers[0].headers_helper().unwrap();
        assert_eq!(helper.dir, global_dir.path());
        assert!(!helper.from_work_folder);
    }

    #[test]
    fn headers_helper_の出力は文字列の組だけを読み_同じ名前は設定のヘッダーに勝つ() {
        assert_eq!(
            parse_helper_headers(r#" {"X-Token": "a", "Authorization": "Bearer b"} "#),
            Ok(vec![
                ("Authorization".to_owned(), "Bearer b".to_owned()),
                ("X-Token".to_owned(), "a".to_owned()),
            ])
        );
        assert!(parse_helper_headers("not json").is_err());
        assert!(parse_helper_headers(r#"["a"]"#).is_err());
        assert!(parse_helper_headers(r#"{"X-Token": 1}"#).is_err());
        assert!(parse_helper_headers(r#"{"bad name": "a"}"#).is_err());
        let written = vec![
            ("authorization".to_owned(), "Bearer old".to_owned()),
            ("X-Kept".to_owned(), "k".to_owned()),
        ];
        let produced = vec![("Authorization".to_owned(), "Bearer new".to_owned())];
        let merged = merge_headers(&written, &produced);
        assert_eq!(
            merged,
            [
                ("Authorization".to_owned(), "Bearer new".to_owned()),
                ("X-Kept".to_owned(), "k".to_owned()),
            ]
        );
        assert!(has_authorization(&merged));
        // 作業フォルダの設定のコマンドには、名前にトークンなどを含む環境変数を渡さない。
        for name in [
            "GITHUB_TOKEN",
            "my_secret",
            "DB_PASSWORD",
            "API_KEY",
            "OAUTH_URL",
        ] {
            assert!(hidden_from_helper(name), "{name}");
        }
        for name in ["PATH", "HOME", "LANG"] {
            assert!(!hidden_from_helper(name), "{name}");
        }
    }

    #[tokio::test]
    async fn headers_helper_はつなぐたびに動かし_401_なら動かし直して_1_回だけやり直す() {
        use axum::response::IntoResponse;
        // 届いた (method, authorization, x-name)。
        type Seen = Vec<(String, Option<String>, Option<String>)>;
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let log = seen.clone();
        // tools/call だけは、動かし直したあとのトークン（h2）でないと 401 を返す。
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |headers: axum::http::HeaderMap, body: String| {
                let log = log.clone();
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let header = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned)
                    };
                    let method = message["method"].as_str().unwrap_or_default().to_owned();
                    let auth = header("authorization");
                    lock(&log).push((method.clone(), auth.clone(), header("x-name")));
                    if method == "tools/call" && auth.as_deref() != Some("Bearer h2") {
                        return axum::http::StatusCode::UNAUTHORIZED.into_response();
                    }
                    match fake_answer(&message) {
                        Some(answer) => axum::Json(answer).into_response(),
                        None => axum::http::StatusCode::ACCEPTED.into_response(),
                    }
                }
            }),
        );
        let url = format!("{}/mcp", serve(router).await);
        let dir = tempfile::tempdir().unwrap();
        // 動かすたびに数を 1 つ増やし、その数のトークンと、渡されたサーバーの名前を出す。
        std::fs::write(
            dir.path().join("helper.sh"),
            r#"n=$(cat count 2>/dev/null || echo 0); n=$((n+1)); echo $n > count; printf '{"Authorization":"Bearer h%s","X-Name":"%s"}' "$n" "$CLAUDE_CODE_MCP_SERVER_NAME""#,
        )
        .unwrap();
        let server = ServerConfig {
            name: "web".to_owned(),
            transport: Transport::Http {
                url,
                headers: vec![("Authorization".to_owned(), "Bearer written".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: Some(HeadersHelper {
                    command: "sh helper.sh".to_owned(),
                    dir: dir.path().to_path_buf(),
                    from_work_folder: true,
                }),
            },
        };
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        let (tool, client) = hub.find("mcp__web__echo").unwrap();
        let result = client.call_tool(&tool.tool, &json!({ "text": "hi" })).await;
        assert_eq!(
            (result.content.as_str(), result.is_error),
            ("echo: hi", false)
        );
        // 動かしたのは、つないだときと、401 のあとの 2 回だけ（ためない・やり直しは 1 回）。
        assert_eq!(
            std::fs::read_to_string(dir.path().join("count"))
                .unwrap()
                .trim(),
            "2"
        );
        let seen = lock(&seen).clone();
        // 出力のヘッダーが設定の物に勝ち、サーバーの名前を渡している。
        assert!(
            seen.iter()
                .all(|(_, auth, name)| auth.as_deref() != Some("Bearer written")
                    && name.as_deref() == Some("web")),
            "{seen:?}"
        );
        // 401 のあとは initialize からつなぎ直して、呼び直す。
        let after: Vec<&str> = seen
            .iter()
            .skip_while(|(method, _, _)| method != "tools/call")
            .map(|(method, _, _)| method.as_str())
            .collect();
        assert_eq!(
            after,
            [
                "tools/call",
                "initialize",
                "notifications/initialized",
                "tools/call"
            ]
        );
        // 出力に Authorization があるので、ログインの待ちにしない。
        assert!(!hub.check_login(&client).await);
    }

    #[tokio::test]
    async fn リモートのサーバーには_roots_を出さず_roots_list_にも答えない() {
        let (base, fake) = listen_server().await;
        let server = ServerConfig {
            name: "live".to_owned(),
            transport: Transport::Http {
                url: format!("{base}/mcp"),
                headers: vec![("Authorization".to_owned(), "Bearer t".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        hub.set_roots(vec![dir.path().to_path_buf(), added.path().to_path_buf()]);
        let listening = fake.listening.notified();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        tokio::time::timeout(Duration::from_secs(10), listening)
            .await
            .expect("GET の流れが開く");
        let stream = lock(&fake.stream).clone().unwrap();
        stream
            .send(format!(
                "event: message\ndata: {}\n\n",
                json!({ "jsonrpc": "2.0", "id": "r1", "method": ROOTS_LIST })
            ))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !lock(&fake.replies).iter().any(|reply| reply["id"] == "r1") {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("roots/list の断りが POST で届く");
        let reply = lock(&fake.replies)
            .iter()
            .find(|reply| reply["id"] == "r1")
            .cloned()
            .unwrap();
        // 手元のフォルダの場所は、リモートのサーバーに出さない（知らない依頼として断る）。
        assert_eq!(reply["error"]["code"], -32601);
        assert!(reply.get("result").is_none());
    }

    #[test]
    fn 時間の上限は_環境変数とサーバーごとの_timeout_から読む() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"slow": {"command": "slow", "timeout": 1800000}, "plain": {"command": "plain"}, "bad": {"command": "bad", "timeout": "soon"}}}"#,
        )
        .unwrap();
        let vars = |name: &str| match name {
            STARTUP_TIMEOUT_VAR => Some("30000".to_owned()),
            TOOL_TIMEOUT_VAR => Some("900000".to_owned()),
            _ => None,
        };
        let config = load_with(dir.path(), None, &vars);
        let of = |name: &str| {
            config
                .timeouts
                .iter()
                .find(|(server, _)| server == name)
                .map(|(_, timeouts)| *timeouts)
        };
        // サーバーの `timeout` はツールの呼び出しの上限で、環境変数より優先。
        assert_eq!(
            of("slow"),
            Some(ServerTimeouts {
                startup: Duration::from_secs(30),
                tool: Duration::from_secs(1800),
                // 無応答の時計は、サーバーの `timeout` より短くしない。
                idle: Some(Duration::from_secs(1800)),
            })
        );
        assert_eq!(
            of("plain"),
            Some(ServerTimeouts {
                startup: Duration::from_secs(30),
                tool: Duration::from_secs(900),
                // 無応答の時計（手元は 30 分）は、全体の上限より長くしない。
                idle: Some(Duration::from_secs(900)),
            })
        );
        assert!(config.skipped.iter().any(|(name, _)| name == "bad"));
        // 何も書かなければ既定。
        let config = load_with(dir.path(), None, &|_| None);
        assert_eq!(
            config
                .timeouts
                .iter()
                .find(|(server, _)| server == "plain")
                .map(|(_, timeouts)| *timeouts),
            Some(ServerTimeouts::default())
        );
        // Claude Code と同じく、サーバーの `timeout` が 1000 未満なら使わず、環境変数の 1000 未満は 1 秒にする。
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"tiny": {"command": "tiny", "timeout": 500}}}"#,
        )
        .unwrap();
        let tiny = |name: &str| (name == TOOL_TIMEOUT_VAR).then(|| "10".to_owned());
        let config = load_with(dir.path(), None, &tiny);
        assert_eq!(config.timeouts[0].1.tool, MIN_TIMEOUT);
        // 読めない環境変数は、全部のサーバーを止めず、既定に戻して知らせる。
        let bad = |name: &str| (name == STARTUP_TIMEOUT_VAR).then(|| "soon".to_owned());
        let config = load_with(dir.path(), None, &bad);
        assert!(config.skipped.is_empty());
        assert_eq!(config.timeouts[0].1, ServerTimeouts::default());
        // 1000 未満の `timeout` を使わなかったことも知らせる。
        assert_eq!(
            config.warnings,
            [
                ConfigWarning::BadTimeoutVariable(STARTUP_TIMEOUT_VAR),
                ConfigWarning::IgnoredServerTimeout("tiny".to_owned()),
            ]
        );
    }

    #[test]
    fn 画像は結果に添え_長い結果は全部をファイルに置いて頭を返す() {
        use base64::Engine;
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(&png);
        let dir = tempfile::tempdir().unwrap();
        let owner = OutputOwner::default();
        let place = |max_tokens: usize| OutputPlace {
            dir: dir.path().to_path_buf(),
            max_tokens,
            owner: Some(owner.clone()),
        };
        let output = tool_output(
            &json!({"content": [
                {"type": "text", "text": "screenshot:"},
                {"type": "image", "data": data, "mimeType": "image/png"},
                {"type": "image", "data": "x", "mimeType": "image/tiff"},
            ]}),
            &place(DEFAULT_OUTPUT_TOKENS),
        );
        assert!(output.attachments[0].path.starts_with(dir.path()));
        assert!(!output.is_error);
        assert_eq!(output.attachments.len(), 1);
        assert!(output.attachments[0].path.exists());
        // 「添えた」と書くのは、本当に添えた物だけ。添えられなかった物には訳を書く。
        assert_eq!(output.content.matches("[image attached]").count(), 1);
        assert!(
            output
                .content
                .contains("[image not attached: unsupported image type image/tiff]"),
            "{}",
            output.content
        );
        // 長い結果は切り捨てず、全部を置いて、続きを読むツールを示す。置いた物は持ち主（hub）が覚える。
        // 境目は `MAX_MCP_OUTPUT_TOKENS` のトークン（見積もり。日本語は 1 字で 1）だけで決める。
        let long = "あ".repeat(DEFAULT_OUTPUT_TOKENS + 10);
        let output = tool_output(
            &json!({"content": [{"type": "text", "text": long}]}),
            &place(DEFAULT_OUTPUT_TOKENS),
        );
        assert!(output.content.contains(crate::mcp_tools::READ_OUTPUT));
        // 置いた印は頭より前（後ろが切れても残る）。
        assert!(output.content.starts_with("[The result was"));
        let saved = output
            .content
            .split("Saved at: ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .unwrap();
        assert_eq!(std::fs::read_to_string(saved).unwrap(), long);
        assert!(saved.ends_with(OUTPUT_EXTENSION));
        assert!(lock(&owner).contains(&std::fs::canonicalize(saved).unwrap()));
        // 頭の量もトークンの上限に収める。
        let head = output.content.split('\n').nth(1).unwrap();
        assert_eq!(head.chars().count(), DEFAULT_OUTPUT_TOKENS);
        // 上限より短い結果は、そのまま返す（字の数では切らない）。
        let short = "a".repeat(DEFAULT_OUTPUT_TOKENS * 3);
        let output = tool_output(
            &json!({"content": [{"type": "text", "text": short}]}),
            &place(DEFAULT_OUTPUT_TOKENS),
        );
        assert_eq!(output.content, short);
        // トークンの上限を変えれば、それに従う。
        let output = tool_output(
            &json!({"content": [{"type": "text", "text": "あ".repeat(200)}]}),
            &place(100),
        );
        assert!(output.content.contains("Saved at: "), "{}", output.content);
        // うまくいかなかった結果は置かず、頭だけを返す（Claude Code も置かない）。
        let output = tool_output(
            &json!({"isError": true, "content": [{"type": "text", "text": "あ".repeat(200)}]}),
            &place(100),
        );
        assert!(!output.content.contains("Saved at: "));
        assert_eq!(output.content.chars().count(), 100);
        assert!(output.is_error);
    }

    #[test]
    fn 結果のトークンの上限の読めない値と_変な_timeout_は知らせる() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"frac": {"command": "f", "timeout": 1500.5}, "neg": {"command": "n", "timeout": -5}, "small": {"command": "s", "timeout": 999}}}"#,
        )
        .unwrap();
        let vars = |name: &str| (name == OUTPUT_TOKENS_VAR).then(|| "lots".to_owned());
        let config = load_with(dir.path(), None, &vars);
        // サーバーは使えたまま、timeout は使わず、どれも知らせる。
        assert_eq!(config.servers.len(), 3);
        assert!(config.warnings.contains(&ConfigWarning::BadOutputTokens));
        for server in ["frac", "neg", "small"] {
            assert!(
                config
                    .warnings
                    .contains(&ConfigWarning::IgnoredServerTimeout(server.to_owned())),
                "{server}"
            );
        }
        assert!(
            config
                .timeouts
                .iter()
                .all(|(_, timeouts)| *timeouts == ServerTimeouts::default())
        );
        assert_eq!(parse_output_tokens(Some("0")), Err(()));
        assert_eq!(parse_output_tokens(Some(" 30000 ")), Ok(30000));
        assert_eq!(parse_output_tokens(None), Ok(DEFAULT_OUTPUT_TOKENS));
    }

    #[tokio::test]
    async fn get_の流れを出していないサーバーでも_そのまま使える() {
        // `list_server` は GET に 405 で答える。
        let (hub, fake, _server, _dir) = list_hub().await;
        // GET の流れは、405 のあと 1 回でやめる（開き直さない）。
        let (_, client) = hub.find("mcp__lists__grow").unwrap();
        listen_stopped(&client).await;
        assert_eq!(*lock(&fake.gets), 1);
        grow(&hub).await;
        assert!(hub.refresh_changed_tools().await);
        assert!(hub.find("mcp__lists__extra_1").is_some());
        assert_eq!(*lock(&fake.gets), 1);
    }

    /// GET の知らせの流れがやめたのを待ちます（やめなければ、上限の長さで落とす）。
    async fn listen_stopped(client: &Client) {
        tokio::time::timeout(Duration::from_secs(10), client.inner.listen_done.notified())
            .await
            .expect("GET の知らせの流れがやめる");
    }

    /// 待ちを短くした（0 にした）待ちの長さ。開き直しを、時間に頼らずに確かめるため。
    fn quick_limits() -> ListenLimits {
        ListenLimits {
            retry_delay: Duration::ZERO,
            min_retry_delay: Duration::ZERO,
            max_retry_delay: Duration::ZERO,
            unauthorized_delay: Duration::ZERO,
            healthy: LISTEN_HEALTHY,
            max_clean_delay: Duration::ZERO,
        }
    }

    /// `listen_server` につないだ hub（`live` という名前。待ちを短くした物）。
    async fn live_hub(base: &str) -> (McpHub, ServerConfig, tempfile::TempDir) {
        let server = ServerConfig {
            name: "live".to_owned(),
            transport: Transport::Http {
                url: format!("{base}/mcp"),
                headers: vec![("Authorization".to_owned(), "Bearer t".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::with_listen_limits(quick_limits());
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        (hub, server, dir)
    }

    #[test]
    fn sse_の_retry_欄は数字だけを読み_大きすぎる数は上限にする() {
        assert_eq!(parse_retry(" 250"), Some(Duration::from_millis(250)));
        assert_eq!(parse_retry("0"), Some(Duration::ZERO));
        assert_eq!(parse_retry(" 1.5"), None);
        assert_eq!(parse_retry(" -1"), None);
        assert_eq!(parse_retry(""), None);
        assert_eq!(parse_retry("  250"), None, "先頭の空白は 1 つだけ除く");
        assert_eq!(
            parse_retry(" 99999999999999999999999"),
            Some(Duration::from_millis(u64::MAX))
        );
    }

    #[tokio::test]
    async fn ping_や_json_でない_data_だけで閉じ続けるサーバーには_待ちを空け続ける() {
        let (base, _fake) = listen_server().await;
        let inner = Inner::new(
            Link::Http {
                http: HttpClients::new().unwrap(),
                url: format!("{base}/mcp"),
                headers: Mutex::default(),
                session: Mutex::default(),
                protocol: Mutex::default(),
                auth: None,
            },
            Pending::default(),
            None,
        );
        // 知らせに数えるのは、`method` があって `id` の無い JSON-RPC だけ。
        assert_eq!(
            inner.dispatch_text(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
            0
        );
        assert_eq!(inner.dispatch_text("not json"), 0);
        assert_eq!(
            inner.dispatch_text(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#),
            0
        );
        assert_eq!(
            inner.dispatch_text(
                r#"[{"jsonrpc":"2.0","method":"notifications/message"},{"jsonrpc":"2.0","id":3,"method":"ping"}]"#
            ),
            1
        );

        // SSE の data: は届いても、知らせが無いまま閉じ続けるなら、待ちは倍ずつ空いていく。
        let mut retry = ListenRetry::new(ListenLimits::default());
        let short = Duration::from_secs(1);
        let ping_only = StreamEnd {
            retry: Some(Duration::ZERO),
            clean: true,
            events: 3,
            notifications: 0,
            ..StreamEnd::default()
        };
        let mut expected = MIN_LISTEN_RETRY_DELAY;
        for _ in 0..5 {
            assert_eq!(retry.after_close(short, &ping_only), Some(expected));
            expected *= 2;
        }
        // 本物の知らせを受けたら戻す。
        let notified = StreamEnd {
            notifications: 1,
            ..ping_only
        };
        assert_eq!(
            retry.after_close(short, &notified),
            Some(MIN_LISTEN_RETRY_DELAY)
        );
    }

    #[test]
    fn 捨てた答えのログは_初めの_1_回と決まった件数ごとに出す() {
        assert!(should_log_dropped(1));
        assert!(!should_log_dropped(2));
        assert!(!should_log_dropped(DROPPED_REPLY_LOG_EVERY - 1));
        assert!(should_log_dropped(DROPPED_REPLY_LOG_EVERY));
        assert!(!should_log_dropped(DROPPED_REPLY_LOG_EVERY + 1));
        assert!(should_log_dropped(DROPPED_REPLY_LOG_EVERY * 2));
    }

    #[test]
    fn get_の流れは_続けて短く閉じたらやめ_長く続いたら数え直す() {
        let limits = ListenLimits::default();
        let short = Duration::from_secs(1);
        let plain = StreamEnd::default();
        let mut retry = ListenRetry::new(limits);
        // サーバーが待ちを決めなければ、決まった待ち。
        assert_eq!(retry.after_close(short, &plain), Some(LISTEN_RETRY_DELAY));
        // サーバーが `retry:` で決めた待ちに従う（途中で切れた閉じは数える）。
        let asked = StreamEnd {
            retry: Some(Duration::from_millis(250)),
            ..StreamEnd::default()
        };
        assert_eq!(
            retry.after_close(short, &asked),
            Some(Duration::from_millis(250))
        );
        // 続けて MAX_LISTEN_FAILURES 回、短く閉じたらやめる。決めた待ちは、流れをまたいで覚えている。
        assert_eq!(retry.after_close(short, &plain), None);

        // 長く続いた流れの閉じは、続けての失敗に数えない（数え直す）。
        let mut retry = ListenRetry::new(limits);
        for _ in 0..MAX_LISTEN_FAILURES - 1 {
            assert!(retry.after_close(short, &plain).is_some());
        }
        assert!(retry.after_close(LISTEN_HEALTHY, &plain).is_some());
        assert!(retry.after_close(short, &plain).is_some());

        // `retry:` を受けたあとのきれいな閉じは、何度続いても失敗に数えない。
        let mut retry = ListenRetry::new(limits);
        let reconnect = StreamEnd {
            retry: Some(Duration::ZERO),
            clean: true,
            ..StreamEnd::default()
        };
        // 知らせの無いまま続けば、下限（`retry: 0` でも詰めない）から倍ずつ空け、上限で止める。
        let mut expected = MIN_LISTEN_RETRY_DELAY;
        for _ in 0..MAX_LISTEN_FAILURES * 3 {
            assert_eq!(retry.after_close(short, &reconnect), Some(expected));
            expected = (expected * 2).min(MAX_CLEAN_RECONNECT_DELAY);
        }
        for _ in 0..20 {
            assert_eq!(
                retry.after_close(short, &reconnect),
                Some(MAX_CLEAN_RECONNECT_DELAY)
            );
        }
        // 知らせを受け取れた流れのあとは、待ちを元に戻す。
        let delivered = StreamEnd {
            events: 1,
            notifications: 1,
            ..reconnect
        };
        assert_eq!(
            retry.after_close(short, &delivered),
            Some(MIN_LISTEN_RETRY_DELAY)
        );
        let reconnect = StreamEnd {
            retry: Some(Duration::ZERO),
            clean: true,
            ..StreamEnd::default()
        };
        assert_eq!(
            retry.after_close(short, &reconnect),
            Some(MIN_LISTEN_RETRY_DELAY)
        );
        assert_eq!(
            retry.after_close(short, &reconnect),
            Some(MIN_LISTEN_RETRY_DELAY * 2)
        );
        // 401 の待ちも数えない。
        assert_eq!(retry.after_unauthorized(), LISTEN_UNAUTHORIZED_DELAY);
        assert!(retry.after_close(short, &plain).is_some());

        // 大きすぎる待ちは上限で止める。
        let long = StreamEnd {
            retry: Some(MAX_LISTEN_RETRY_DELAY * 10),
            ..StreamEnd::default()
        };
        let mut retry = ListenRetry::new(limits);
        assert_eq!(
            retry.after_close(short, &long),
            Some(MAX_LISTEN_RETRY_DELAY)
        );
    }

    #[tokio::test]
    async fn get_の流れをすぐ閉じられ続けたら_続けて決まった回数でやめる() {
        let (base, fake) = listen_server().await;
        // 何も送らずに、すぐ閉じる（短く閉じた 1 回）。
        *lock(&fake.get_mode) = GetMode::CloseAtOnce;
        let (hub, _server, _dir) = live_hub(&base).await;
        let (_, client) = hub.find("mcp__live__echo").unwrap();
        listen_stopped(&client).await;
        assert_eq!(*lock(&fake.gets), MAX_LISTEN_FAILURES);
    }

    #[tokio::test]
    async fn retry_を付けてきれいに閉じられるのは_失敗に数えず開き直す() {
        let (base, fake) = listen_server().await;
        // 決まった回数より多く、`retry: 0` を付けてきれいに閉じ、そのあとは流れを開いたままにする。
        let closes = MAX_LISTEN_FAILURES * 2;
        *lock(&fake.get_mode) = GetMode::RetryThenStream(closes);
        let (_hub, _server, _dir) = live_hub(&base).await;
        tokio::time::timeout(Duration::from_secs(10), fake.listening.notified())
            .await
            .expect("流れが開く");
        assert_eq!(*lock(&fake.gets), closes + 1);
    }

    #[tokio::test]
    async fn get_が_401_なら_やめずに待ち_開き直すときにトークンを読み直す() {
        let (base, fake) = listen_server().await;
        let url = format!("{base}/mcp");
        crate::mcp_auth::tests::store_token(&url, "old-token");
        *lock(&fake.get_mode) = GetMode::Unauthorized;
        let server = ServerConfig {
            name: "live".to_owned(),
            transport: Transport::Http {
                url: url.clone(),
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::with_listen_limits(ListenLimits {
            unauthorized_delay: Duration::from_millis(1),
            ..quick_limits()
        });
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        // 401 が続いても（決まった回数を超えても）、やめずに開き直し続ける。
        tokio::time::timeout(Duration::from_secs(10), async {
            while *lock(&fake.gets) <= MAX_LISTEN_FAILURES {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("401 のあとも開き直す");
        // POST の側でトークンが更新された（キーチェーンに新しいトークンがある）。開き直すときに読み直して付ける。
        crate::mcp_auth::tests::store_token(&url, "new-token");
        *lock(&fake.get_mode) = GetMode::Stream;
        tokio::time::timeout(Duration::from_secs(10), fake.listening.notified())
            .await
            .expect("流れが開く");
        let authorization = lock(&fake.get_headers)
            .iter()
            .find(|(name, _)| name == "authorization")
            .and_then(|(_, value)| value.clone());
        assert_eq!(authorization.as_deref(), Some("Bearer new-token"));
        // GET の 401 では、トークンを消していない。
        assert!(crate::mcp_auth::has_tokens(&url));
    }

    #[tokio::test]
    async fn oauth_を使わないつながりの_get_が_401_なら_やめる() {
        let (base, fake) = listen_server().await;
        *lock(&fake.get_mode) = GetMode::Unauthorized;
        // 自分で書いた Authorization（OAuth を使わない。読み直せるトークンが無い）。
        let (hub, _server, _dir) = live_hub(&base).await;
        let (_, client) = hub.find("mcp__live__echo").unwrap();
        listen_stopped(&client).await;
        assert_eq!(*lock(&fake.gets), 1);
    }

    /// GET の知らせの流れに、知らせを送ります。
    fn push(stream: &tokio::sync::mpsc::UnboundedSender<String>, message: Value) {
        stream
            .send(format!("event: message\ndata: {message}\n\n"))
            .unwrap();
    }

    #[tokio::test]
    async fn 答えの送り手が止まったら_ping_の答えは捨てて数え_人の答えは空きを待って送る() {
        let (base, fake) = listen_server().await;
        // 答えの POST を、入場券が出るまで待たせる（答えの送り手が止まる）。
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *lock(&fake.reply_gate) = Some(gate.clone());
        let (hub, _server, _dir) = live_hub(&base).await;
        let (_, client) = hub.find("mcp__live__echo").unwrap();
        tokio::time::timeout(Duration::from_secs(10), fake.listening.notified())
            .await
            .expect("流れが開く");
        let stream = lock(&fake.stream).clone().unwrap();
        // 1 件目の答えを送り手が取り出し、POST の途中で止まる。
        push(
            &stream,
            json!({ "jsonrpc": "2.0", "id": "p0", "method": "ping" }),
        );
        tokio::time::timeout(Duration::from_secs(10), fake.reply_reached.notified())
            .await
            .expect("1 件目の答えが届く");
        // 並べられるのは MAX_QUEUED_REPLIES 件。その次（33 件目）の ping の答えは捨てて数える。
        for n in 1..=MAX_QUEUED_REPLIES + 1 {
            push(
                &stream,
                json!({ "jsonrpc": "2.0", "id": format!("p{n}"), "method": "ping" }),
            );
        }
        // 知らない依頼への断りも、あふれたら同じく捨てて数える。
        push(
            &stream,
            json!({ "jsonrpc": "2.0", "id": "u1", "method": "unknown/method" }),
        );
        // 知らせは順に読まれるので、一覧が変わった知らせが読まれたら、前の依頼はすべて読まれている。
        push(
            &stream,
            json!({ "jsonrpc": "2.0", "method": TOOLS_LIST_CHANGED }),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while client.tools_seq() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("知らせが読まれる");
        assert_eq!(client.inner.dropped.replies.load(Ordering::Relaxed), 2);

        // 人が答えた物は捨てずに、空きが出るまで待つ。
        let answer = tokio::spawn({
            let inner = client.inner.clone();
            async move {
                inner
                    .reply_answer(
                        json!({ "jsonrpc": "2.0", "id": "a1", "result": { "action": "accept" } }),
                    )
                    .await;
            }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!answer.is_finished(), "列が空くまで待っている");
        // 送り手を動かすと、並べた答えも、人の答えも送られる。捨てた数は増えない。
        gate.add_permits(MAX_QUEUED_REPLIES * 2);
        tokio::time::timeout(Duration::from_secs(10), answer)
            .await
            .expect("人の答えを並べ終える")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !lock(&fake.replies).iter().any(|reply| reply["id"] == "a1") {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("人の答えが届く");
        assert_eq!(client.inner.dropped.replies.load(Ordering::Relaxed), 2);
        let ids: Vec<Value> = lock(&fake.replies)
            .iter()
            .map(|reply| reply["id"].clone())
            .collect();
        assert!(!ids.contains(&json!(format!("p{}", MAX_QUEUED_REPLIES + 1))));
        assert!(!ids.contains(&json!("u1")));
    }

    #[tokio::test]
    async fn get_の知らせの_1_件が大きすぎたら閉じて数え_続けば決まった回数でやめる() {
        let (base, fake) = listen_server().await;
        *lock(&fake.get_mode) = GetMode::Huge;
        let (hub, _server, _dir) = live_hub(&base).await;
        let (_, client) = hub.find("mcp__live__echo").unwrap();
        listen_stopped(&client).await;
        assert_eq!(*lock(&fake.gets), MAX_LISTEN_FAILURES);
        assert_eq!(
            client
                .inner
                .dropped
                .oversized_events
                .load(Ordering::Relaxed),
            u64::from(MAX_LISTEN_FAILURES)
        );
    }

    #[tokio::test]
    async fn post_の答えの_sse_は_大きくても受け取る() {
        use axum::response::IntoResponse;
        // tools/call の答えを、上限（GET の知らせの流れの上限）を超える 1 件の SSE で返すサーバー。
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(|body: String| async move {
                let message: Value = serde_json::from_str(&body).unwrap();
                let Some(id) = message.get("id").cloned() else {
                    return axum::http::StatusCode::ACCEPTED.into_response();
                };
                match message["method"].as_str().unwrap_or_default() {
                    "tools/call" => {
                        let answer = json!({ "jsonrpc": "2.0", "id": id, "result": {
                            "content": [{ "type": "text", "text": "a".repeat(MAX_EVENT_BYTES + 1) }] } });
                        sse_body(vec![format!("event: message\ndata: {answer}\n\n")])
                    }
                    "tools/list" => axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": {
                        "tools": [{ "name": "big", "inputSchema": { "type": "object" } }] } }))
                    .into_response(),
                    _ => axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": {
                        "protocolVersion": "2025-06-18", "capabilities": {} } }))
                    .into_response(),
                }
            }),
        );
        let base = serve(router).await;
        let (hub, _server, _dir) = live_hub_at(&base, "big").await;
        let (_, client) = hub.find("mcp__big__big").unwrap();
        let result = client.call_tool("big", &json!({})).await;
        assert!(
            !result.is_error,
            "{}",
            tools::truncate_chars(&result.content, 200)
        );
        // 答えそのものは受け取れている（長いので置き、置いた印のあとに頭を返す）。
        assert!(result.content.contains("Saved at: "));
        assert!(result.content.contains("\naaaa"));
    }

    /// `base` の `/mcp` につないだ hub（`name` という名前。待ちを短くした物）。
    async fn live_hub_at(base: &str, name: &str) -> (McpHub, ServerConfig, tempfile::TempDir) {
        let server = ServerConfig {
            name: name.to_owned(),
            transport: Transport::Http {
                url: format!("{base}/mcp"),
                headers: vec![("Authorization".to_owned(), "Bearer t".to_owned())],
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::with_listen_limits(quick_limits());
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        (hub, server, dir)
    }

    #[tokio::test]
    async fn get_の流れには_版と_accept_と持っている_bearer_を付け_別のサイトへの転送は追わない() {
        let (other, other_fake) = listen_server().await;
        let (base, fake) = listen_server().await;
        let url = format!("{base}/mcp");
        // OAuth を使うサーバー（Authorization の頭を書かず、トークンを持っている）。
        crate::mcp_auth::tests::store_token(&url, "token-for-live");
        let server = ServerConfig {
            name: "live".to_owned(),
            transport: Transport::Http {
                url,
                headers: Vec::new(),
                oauth: OAuthConfig::default(),
                headers_helper: None,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        fake.listening.notified().await;
        let headers = lock(&fake.get_headers).clone();
        let value = |name: &str| {
            headers
                .iter()
                .find(|(header, _)| header == name)
                .and_then(|(_, value)| value.clone())
        };
        assert_eq!(value("accept").as_deref(), Some("text/event-stream"));
        assert_eq!(value(PROTOCOL_HEADER).as_deref(), Some("2025-06-18"));
        assert_eq!(
            value("authorization").as_deref(),
            Some("Bearer token-for-live")
        );

        // Bearer を付けた GET が別のサイトへ転送されたら、追わずにやめる（転送先には何も送らない）。
        *lock(&fake.get_mode) = GetMode::RedirectTo(format!("{other}/mcp"));
        hub.stop("live");
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        let (_, client) = hub.find("mcp__live__echo").unwrap();
        listen_stopped(&client).await;
        assert_eq!(*lock(&other_fake.gets), 0, "転送先には何も送らない");
    }

    #[tokio::test]
    async fn sse_の_1_件が大きすぎたら_読むのをやめて閉じる() {
        // 上限を超える 1 件（空行で終わる、まとまった 1 件）を送るサーバー。
        let router = axum::Router::new().route(
            "/big",
            axum::routing::get(|| async {
                axum::response::Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from(format!(
                        "data: {}\n\n",
                        "a".repeat(MAX_EVENT_BYTES + 1)
                    )))
                    .unwrap()
            }),
        );
        let base = serve(router).await;
        let response = reqwest::get(format!("{base}/big")).await.unwrap();
        let mut events = 0;
        let end = read_events(response, Some(MAX_EVENT_BYTES), |_, _| events += 1).await;
        assert!(end.too_large);
        assert_eq!(events, 0);
        // 上限を渡さなければ（POST の答え・旧来の SSE）、読み切る。
        let response = reqwest::get(format!("{base}/big")).await.unwrap();
        let mut events = 0;
        let end = read_events(response, None, |_, _| events += 1).await;
        assert!(!end.too_large);
        assert!(end.clean);
        assert_eq!(events, 1);
    }

    /// `die` で終了し、`bytes` で UTF-8 でない行を出してから答える、手元のサーバーの設定。
    fn dying_config(dir: &Path) -> Config {
        require_python();
        const DYING_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "dying", "version": "0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        if msg["params"].get("arguments", {}).get("text") == "die":
            sys.exit(1)
        if msg["params"].get("arguments", {}).get("text") == "bytes":
            sys.stdout.buffer.write(b"\xff\xfe\n")
            sys.stdout.buffer.flush()
        result = {"content": [{"type": "text", "text": "ok"}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;
        std::fs::write(dir.join("dying_mcp.py"), DYING_SERVER).unwrap();
        std::fs::write(
            dir.join(".mcp.json"),
            r#"{"mcpServers":{"dying":{"command":"python3","args":["dying_mcp.py"]}}}"#,
        )
        .unwrap();
        load(dir)
    }

    #[tokio::test]
    async fn 落ちた_stdio_のサーバーは外れ_次の依頼で起動し直し_続けて落ちたらやめる() {
        let dir = tempfile::tempdir().unwrap();
        let config = dying_config(dir.path());
        let hub = McpHub::default();
        for crash in 1..=MAX_CRASHES {
            let start = hub.sync(&config);
            assert_eq!(start.len(), 1, "{crash} 回目");
            assert_eq!(hub.start(&start[0], dir.path(), None).await, Ok(1));
            let (tool, client) = hub.find("mcp__dying__echo").unwrap();
            let alive = client
                .call_tool(&tool.tool, &json!({ "text": "bytes" }))
                .await;
            assert!(!alive.is_error, "{}", alive.content);
            let seen = hub.loaded_seq();
            let died = client
                .call_tool(&tool.tool, &json!({ "text": "die" }))
                .await;
            assert!(died.is_error);
            // 接続済みに見せず、ツールも渡さない。
            assert!(matches!(
                hub.status(&config)[0].state,
                ServerState::Failed(_)
            ));
            assert!(hub.tools().is_empty());
            assert_ne!(hub.loaded_seq(), seen);
            assert_eq!(
                hub.stopped_server_of("mcp__dying__echo").as_deref(),
                Some("dying")
            );
        }
        assert!(hub.sync(&config).is_empty());
        assert_eq!(hub.given_up(), ["dying"]);
        // 人が接続し直すと、また起動する。
        hub.retry("dying");
        assert_eq!(hub.sync(&config).len(), 1);
    }

    #[test]
    fn しばらく動いたサーバーの終了は_続けて終了したと数えない() {
        assert_eq!(crash_count(0, Duration::ZERO), 1);
        assert_eq!(crash_count(2, Duration::ZERO), 3);
        assert_eq!(crash_count(2, STABLE_RUN), 1);
    }

    #[tokio::test]
    async fn http_のセッションが切れたら_initialize_し直して呼び出しをやり直す() {
        use axum::{http::HeaderMap as Headers, response::IntoResponse};
        let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let initialized = Arc::new(AtomicU64::new(0));
        let (flag, count) = (expired.clone(), initialized.clone());
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |headers: Headers, body: String| {
                let (flag, count) = (flag.clone(), count.clone());
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let method = message["method"].as_str().unwrap_or_default().to_owned();
                    let session = headers
                        .get(SESSION_HEADER)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    // 再起動したサーバーは、前の ID の依頼に 404 を返す（MCP の仕様のとおり）。
                    if flag.load(Ordering::SeqCst) && session.as_deref() == Some("s-old") {
                        return axum::http::StatusCode::NOT_FOUND.into_response();
                    }
                    let Some(answer) = fake_answer(&message) else {
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    };
                    if method == "initialize" {
                        let id = if count.fetch_add(1, Ordering::SeqCst) == 0 {
                            "s-old"
                        } else {
                            "s-new"
                        };
                        return ([(SESSION_HEADER, id)], axum::Json(answer)).into_response();
                    }
                    axum::Json(answer).into_response()
                }
            }),
        );
        let server = remote(format!("{}/mcp", serve(router).await));
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        let (tool, client) = hub.find("mcp__web__echo").unwrap();
        expired.store(true, Ordering::SeqCst);
        // 同時に断られても、作り直すのは 1 回だけ。
        let arguments = json!({ "text": "hi" });
        let (first, second) = tokio::join!(
            client.call_tool(&tool.tool, &arguments),
            client.call_tool(&tool.tool, &arguments)
        );
        assert!(!first.is_error, "{}", first.content);
        assert!(!second.is_error, "{}", second.content);
        assert_eq!(initialized.load(Ordering::SeqCst), 2);
        // 再起動で変わったかもしれないツールの一覧も取り直す。
        assert!(hub.refresh_changed_tools().await);
    }

    #[tokio::test]
    async fn http_のセッションの作り直しが断られても_前の_id_を残し_次の呼び出しで復帰する() {
        use axum::{http::HeaderMap as Headers, response::IntoResponse};
        // 1 回目の作り直しは initialize を、2 回目は初期化が済んだ知らせを断る。
        let refusals = Arc::new(Mutex::new(vec!["notifications/initialized", "initialize"]));
        let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let initialized = Arc::new(AtomicU64::new(0));
        let (flag, count, refuse) = (expired.clone(), initialized.clone(), refusals.clone());
        let router = axum::Router::new().route(
            "/mcp",
            axum::routing::post(move |headers: Headers, body: String| {
                let (flag, count, refuse) = (flag.clone(), count.clone(), refuse.clone());
                async move {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let method = message["method"].as_str().unwrap_or_default().to_owned();
                    let session = headers
                        .get(SESSION_HEADER)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    // 再起動したサーバーは、前の ID の依頼に 404 を返す（MCP の仕様のとおり）。
                    if flag.load(Ordering::SeqCst) && session.as_deref() == Some("s-old") {
                        return axum::http::StatusCode::NOT_FOUND.into_response();
                    }
                    if flag.load(Ordering::SeqCst) {
                        let mut refuse = lock(&refuse);
                        if refuse.last() == Some(&method.as_str()) {
                            refuse.pop();
                            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                    }
                    // 初期化の済んでいないセッション（ID なし）の依頼は断る。
                    if session.is_none() && method != "initialize" {
                        return axum::http::StatusCode::BAD_REQUEST.into_response();
                    }
                    let Some(answer) = fake_answer(&message) else {
                        return axum::http::StatusCode::ACCEPTED.into_response();
                    };
                    if method == "initialize" {
                        let id = if count.fetch_add(1, Ordering::SeqCst) == 0 {
                            "s-old"
                        } else {
                            "s-new"
                        };
                        return ([(SESSION_HEADER, id)], axum::Json(answer)).into_response();
                    }
                    axum::Json(answer).into_response()
                }
            }),
        );
        let server = remote(format!("{}/mcp", serve(router).await));
        let dir = tempfile::tempdir().unwrap();
        let hub = McpHub::default();
        assert_eq!(hub.start(&server, dir.path(), None).await, Ok(1));
        let (tool, client) = hub.find("mcp__web__echo").unwrap();
        expired.store(true, Ordering::SeqCst);
        let arguments = json!({ "text": "hi" });
        for _ in 0..2 {
            assert!(client.call_tool(&tool.tool, &arguments).await.is_error);
        }
        assert!(lock(&refusals).is_empty());
        let recovered = client.call_tool(&tool.tool, &arguments).await;
        assert!(!recovered.is_error, "{}", recovered.content);
        assert_eq!(initialized.load(Ordering::SeqCst), 3);
    }
}
