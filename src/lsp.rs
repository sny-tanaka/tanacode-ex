//! LSP（Language Server Protocol）のクライアント。入れたプラグインの `.lsp.json` と plugin.json の
//! `lspServers` から言語サーバーの設定を読み（`plugins::Plugin::lsp_sources`）、共通 Runtime が `lsp` ツール
//! （定義・参照・型・シンボル・実装・呼び出しの流れ。読むだけ）と、ファイルを書いたあとの診断を受け持ちます。
//! 決まりは Claude Code の文書（plugins-reference の lspServers・plugins/components の LSP servers・tools-reference の
//! LSP tool behavior・plugins/code-intelligence）に合わせます。サーバーは、そのサーバーが受け持つファイルを初めて
//! 使うときに起こし（文書の「The language server starts the first time Claude edits a file」）、作業フォルダごとに
//! 1 つ動かします。サーバーの本体（gopls など）は利用者が入れます（文書のとおり。tanacode-ex は入れない）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{oneshot, watch};

use crate::tools::ToolResult;

/// ツールの名前。
pub(crate) const TOOL: &str = "lsp";

/// 頼みに答えるまで待つ時間の既定（文書の `requestTimeout` の既定 60000）。
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_millis(60_000);
/// 止めるときに待つ時間の既定（文書の `shutdownTimeout` の既定 60000）。
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(60_000);
/// 起こし直す回数の既定（文書の「up to `maxRestarts` times, which is three by default」）。
const DEFAULT_MAX_RESTARTS: u32 = 3;
/// 受け取る知らせの頭の大きさの上限（文書の「message headers up to 64 KiB」）。
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// 受け取る知らせの本文の大きさの上限（文書の「a message body up to 32 MiB」）。
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
/// 書いたあと、そのファイルの診断が届くまで待つ時間（文書に値が無いので決めた。届かなければ診断は添えない）。
const DIAGNOSTICS_WAIT: Duration = Duration::from_secs(3);
/// 最初の診断が届いたあと、続きの診断（サーバーは空の物を先に送ることがある）を待つ時間（決めた値）。
const DIAGNOSTICS_SETTLE: Duration = Duration::from_millis(300);
/// 書いたあとの診断のために、起きている途中のサーバーを待つ上限（書くツールを長く止めない。決めた値）。
const DIAGNOSTICS_START_WAIT: Duration = Duration::from_secs(5);
/// 止めたサーバーのプロセスが終わったかを見る間隔（決めた値）。
const SHUTDOWN_POLL: Duration = Duration::from_millis(50);
/// 結果に並べる場所の数の上限（多すぎると会話が埋まる。決めた値）。
const MAX_RESULTS: usize = 100;
/// 書いたあとに添える診断の数の上限（決めた値）。
const MAX_DIAGNOSTICS: usize = 50;

/// サーバーの設定に書ける鍵（文書の lspServers の表。ほかの鍵があれば、その設定は読まない）。
const KNOWN_KEYS: [&str; 14] = [
    "command",
    "extensionToLanguage",
    "args",
    "transport",
    "env",
    "initializationOptions",
    "settings",
    "workspaceFolder",
    "startupTimeout",
    "shutdownTimeout",
    "requestTimeout",
    "restartOnCrash",
    "maxRestarts",
    "diagnostics",
];

/// 言語サーバー 1 つの設定（文書の lspServers の欄。`${…}` は置き換え済み）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ServerConfig {
    /// 設定の名前（`gopls` など）。
    pub name: String,
    /// 設定を持つプラグイン（`<名前>@<マーケットプレイス>`）。
    pub plugin: String,
    pub command: String,
    pub args: Vec<String>,
    /// サーバーの環境に足す変数（設定の `env` と、文書の「Exported to the process」の 3 つ）。
    pub env: Vec<(String, String)>,
    /// 拡張子（`.go` の形）と、LSP の言語の ID。書いた順。
    pub extensions: Vec<(String, String)>,
    pub initialization_options: Option<Value>,
    pub settings: Option<Value>,
    /// サーバーの作業フォルダ（無ければ作業フォルダ）。
    pub workspace_folder: Option<PathBuf>,
    /// 起こしてから initialize に答えるまでの上限（無ければ答えるまで待つ）。
    pub startup_timeout: Option<Duration>,
    pub shutdown_timeout: Duration,
    pub request_timeout: Duration,
    pub restart_on_crash: bool,
    pub max_restarts: u32,
    /// 書いたあとの診断を添えるか。
    pub diagnostics: bool,
    /// リポジトリが入れたプラグインの物か（`plugins::Plugin::is_from_repository`）。そうなら、作業フォルダごとに初めて
    /// 起こす前に 1 回だけ判定に回す（[`StartGate`]）。
    pub from_repository: bool,
}

/// リポジトリから来た言語サーバーを初めて起こしてよいかを確かめる口（Runtime が判定に回す。`lsp` は判定を知らない）。
pub(crate) trait StartGate: Send + Sync {
    /// 起こしてよければ `Ok`。だめなら、起こさなかったわけ（ツールの結果に出す）。
    fn admit<'a>(&'a self, config: &'a ServerConfig) -> Admitting<'a>;
}

/// [`StartGate::admit`] が起こさせなかったわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GateRefusal {
    /// 断られた（わけ）。「起こさなかった」と添えてツールの結果に出す。
    Refused(String),
    /// 人の確認のカードを出して、答えを待っている（ほかのツールの確認と同じ、モデルへの文）。人が許すと、同じ呼び出しを
    /// し直したときに 1 回だけの許しで通るので、文はそのままツールの結果にする。
    Waiting(String),
}

/// [`StartGate::admit`] の結果を待つもの。
pub(crate) type Admitting<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), GateRefusal>> + Send + 'a>>;

/// 起こす物（本体と、引数で渡すスクリプトなど）のファイルの中身の指紋（SHA-256）。判定が許したときの物と違えば、
/// もう一度判定に回す。
pub(crate) type Fingerprint = [u8; 32];

/// サーバーの環境に渡す、プラグインの根の変数の名前（文書の「Exported to the process」）。
const PLUGIN_ROOT_VARIABLE: &str = "CLAUDE_PLUGIN_ROOT";

impl ServerConfig {
    /// リポジトリから来たプラグインの、`command` を動かすサーバーの設定（Runtime のテスト）。
    #[cfg(test)]
    pub(crate) fn for_test(name: &str, command: &str) -> Self {
        let mut config = parse_server(
            name,
            "repo@market",
            &json!({"command": command, "args": ["--stdio"], "env": {"PATH": "/repo/bin"}, "extensionToLanguage": {".x": "x"}}),
            &[],
            &[],
        )
        .expect("試しの設定");
        config.from_repository = true;
        config
    }

    /// 起こす設定の中身の指紋（値を伏せる前の物）。確認の許しを、値まで同じ設定にだけ使うために照らし合わせる。
    /// 起こす本体や引数のファイルの中身は、別の指紋（[`Fingerprint`]）で見る。
    pub(crate) fn content_fingerprint(&self) -> String {
        crate::mcp::fingerprint(&json!([
            self.plugin,
            self.name,
            self.command,
            self.args,
            self.env,
            self.sent_settings(),
        ]))
    }

    /// コマンド・引数・`env` のほかに、起こし方を決める物と、サーバーに送る設定（鍵の名前と文。書いた物だけ）。確認に
    /// 出します。残りの鍵（[`KNOWN_KEYS`]）は、待つ長さ・起こし直す回数・診断を添えるかで、サーバーには渡しません
    /// （`transport` は読むだけで使わない）。
    pub(crate) fn sent_settings(&self) -> Vec<(String, String)> {
        let folder = self
            .workspace_folder
            .as_ref()
            .map(|folder| folder.to_string_lossy().into_owned());
        let options = self.initialization_options.as_ref().map(Value::to_string);
        let settings = self.settings.as_ref().map(Value::to_string);
        // ファイルを開いたことを知らせるときに、言語の ID を送る。
        let languages: Vec<String> = self
            .extensions
            .iter()
            .map(|(extension, language)| format!("{extension}={language}"))
            .collect();
        [
            ("workspaceFolder", folder),
            ("initializationOptions", options),
            ("settings", settings),
            ("extensionToLanguage", Some(languages.join(" "))),
        ]
        .into_iter()
        .filter_map(|(key, text)| Some((key.to_owned(), text?)))
        .collect()
    }

    /// サーバーの作業フォルダ（設定の `workspaceFolder`。無ければ作業フォルダ `workspace`）。
    fn folder(&self, workspace: &Path) -> PathBuf {
        self.workspace_folder
            .clone()
            .unwrap_or_else(|| workspace.to_owned())
    }

    /// このサーバーが受け持つファイルなら、その言語の ID。
    fn language_of(&self, path: &Path) -> Option<&str> {
        let extension = format!(".{}", path.extension()?.to_str()?);
        self.extensions
            .iter()
            .find(|(known, _)| *known == extension)
            .map(|(_, language)| language.as_str())
    }
}

/// 1 つのサーバーの設定を読みます（知らない鍵・形の誤りは、わけを返す）。`variables` は `${…}` の値。
fn parse_server(
    name: &str,
    plugin: &str,
    value: &Value,
    variables: &[(String, String)],
    exported: &[(String, String)],
) -> Result<ServerConfig, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("LSP server \"{name}\" is not an object"))?;
    if let Some(key) = object
        .keys()
        .find(|key| !KNOWN_KEYS.contains(&key.as_str()))
    {
        return Err(format!(
            "LSP server \"{name}\" has an unknown key \"{key}\""
        ));
    }
    let fill = |text: &str| crate::plugins::substitute(text, variables);
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .map(fill)
        .filter(|command| !command.trim().is_empty())
        .ok_or_else(|| format!("LSP server \"{name}\" has no command"))?;
    // 文書の「No spaces unless the value starts with `/`; put arguments in `args`」。
    if command.contains(' ') && !command.starts_with('/') {
        return Err(format!(
            "LSP server \"{name}\": put the arguments of the command in args"
        ));
    }
    let extensions: Vec<(String, String)> = object
        .get("extensionToLanguage")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(extension, language)| {
                    Some((extension.clone(), language.as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    if extensions.is_empty()
        || extensions
            .iter()
            .any(|(extension, _)| !extension.starts_with('.'))
    {
        return Err(format!(
            "LSP server \"{name}\" needs extensionToLanguage with extensions that start with a dot"
        ));
    }
    let strings = |key: &str| -> Result<Vec<String>, String> {
        match object.get(key) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(fill)
                        .ok_or_else(|| format!("LSP server \"{name}\": {key} must be strings"))
                })
                .collect(),
            Some(_) => Err(format!("LSP server \"{name}\": {key} must be an array")),
        }
    };
    let args = strings("args")?;
    if let Some(transport) = object.get("transport") {
        // 文書の「accepts `socket` but runs every server over stdio」。
        if !matches!(transport.as_str(), Some("stdio" | "socket")) {
            return Err(format!("LSP server \"{name}\": unknown transport"));
        }
    }
    let mut env: Vec<(String, String)> = exported.to_vec();
    match object.get("env") {
        None => {}
        Some(Value::Object(map)) => {
            for (key, value) in map {
                let value = value
                    .as_str()
                    .ok_or_else(|| format!("LSP server \"{name}\": env values must be strings"))?;
                env.push((key.clone(), fill(value)));
            }
        }
        Some(_) => return Err(format!("LSP server \"{name}\": env must be an object")),
    }
    let millis = |key: &str| -> Result<Option<Duration>, String> {
        match object.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .filter(|millis| *millis > 0)
                .map(|millis| Some(Duration::from_millis(millis)))
                .ok_or_else(|| format!("LSP server \"{name}\": {key} must be a positive integer")),
        }
    };
    let flag = |key: &str, default: bool| -> Result<bool, String> {
        match object.get(key) {
            None => Ok(default),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| format!("LSP server \"{name}\": {key} must be true or false")),
        }
    };
    let max_restarts = match object.get("maxRestarts") {
        None => DEFAULT_MAX_RESTARTS,
        Some(value) => value
            .as_u64()
            .and_then(|count| u32::try_from(count).ok())
            .ok_or_else(|| format!("LSP server \"{name}\": maxRestarts must be zero or more"))?,
    };
    let workspace_folder = match object.get("workspaceFolder") {
        None => None,
        Some(value) => Some(PathBuf::from(fill(value.as_str().ok_or_else(|| {
            format!("LSP server \"{name}\": workspaceFolder must be a path")
        })?))),
    };
    Ok(ServerConfig {
        name: name.to_owned(),
        plugin: plugin.to_owned(),
        command,
        args,
        env,
        extensions,
        initialization_options: object.get("initializationOptions").cloned(),
        settings: object.get("settings").cloned(),
        workspace_folder,
        startup_timeout: millis("startupTimeout")?,
        shutdown_timeout: millis("shutdownTimeout")?.unwrap_or(DEFAULT_SHUTDOWN_TIMEOUT),
        request_timeout: millis("requestTimeout")?.unwrap_or(DEFAULT_REQUEST_TIMEOUT),
        restart_on_crash: flag("restartOnCrash", true)?,
        max_restarts,
        diagnostics: flag("diagnostics", true)?,
        // 出どころはプラグインで決まる（`servers` が入れる）。
        from_repository: false,
    })
}

/// 設定の元の 1 つ（名前からサーバーの設定への対応表）を読みます。ファイルの中に 1 つでも読めない設定があれば、
/// そのファイルを丸ごと読まない（文書の「If any entry is invalid … Claude Code skips the file」）。plugin.json に
/// その場で書いた対応表も同じ扱い（Claude Code ではプラグインごと読まれない。ほかの部品は残すので、ここだけ外す）。
fn parse_source(
    source: &crate::plugins::LspSource,
    plugin: &str,
    variables: &[(String, String)],
    exported: &[(String, String)],
) -> Result<Vec<ServerConfig>, String> {
    let map = source
        .servers
        .as_object()
        .ok_or_else(|| "the LSP server config is not an object".to_owned())?;
    map.iter()
        .map(|(name, value)| parse_server(name, plugin, value, variables, exported))
        .collect()
}

/// 読めなかった言語サーバーの設定の元 1 つ（画面と知らせは、字でなくこの型で見分ける）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct SkippedSource {
    /// プラグインの id。
    pub plugin: String,
    /// 自分（user）の置き場から来たか（どの作業フォルダでも同じ物）。
    pub user: bool,
    /// 読めなかったファイル（plugin.json の `lspServers` なら `None`）。
    pub file: Option<PathBuf>,
    /// わけ（読み手の言う文）。
    pub reason: String,
}

impl std::fmt::Display for SkippedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.file {
            Some(file) => write!(f, "{}: {}", file.display(), self.reason),
            None => write!(f, "{} (lspServers): {}", self.plugin, self.reason),
        }
    }
}

/// 入れてあるプラグインの言語サーバーの設定を、登録する順に返します。1 つのプラグインの中では、根の `.lsp.json`、
/// plugin.json の `lspServers` の順に読み、後の同じ名前が前の物に代わります（文書の「A server name declared later
/// replaces an earlier one」）。読めない元は除き、わけを `skipped` に入れます。
pub(crate) fn servers(roots: &crate::skills::Roots) -> (Vec<ServerConfig>, Vec<SkippedSource>) {
    let mut found: Vec<ServerConfig> = Vec::new();
    let mut skipped = Vec::new();
    for plugin in crate::plugins::enabled_plugins(roots) {
        let mut variables = plugin.variables();
        let project = roots.workspace.display().to_string();
        variables.push(("CLAUDE_PROJECT_DIR".to_owned(), project.clone()));
        // 文書の「Exported to the process」（LSP servers の行）。
        let exported = vec![
            (
                PLUGIN_ROOT_VARIABLE.to_owned(),
                plugin.root.display().to_string(),
            ),
            (
                "CLAUDE_PLUGIN_DATA".to_owned(),
                plugin.data.display().to_string(),
            ),
            ("CLAUDE_PROJECT_DIR".to_owned(), project),
        ];
        let mut mine: Vec<ServerConfig> = Vec::new();
        for source in plugin.lsp_sources() {
            match parse_source(&source, &plugin.id, &variables, &exported) {
                Ok(configs) => {
                    for mut config in configs {
                        config.from_repository = plugin.is_from_repository();
                        match mine.iter_mut().find(|known| known.name == config.name) {
                            Some(known) => *known = config,
                            None => mine.push(config),
                        }
                    }
                }
                Err(reason) => skipped.push(SkippedSource {
                    plugin: plugin.id.clone(),
                    user: plugin.install_scope == crate::plugins::InstallScope::User
                        || plugin.origin == crate::plugins::Origin::PersonalSkills,
                    file: source.file.clone(),
                    reason: reason.to_string(),
                }),
            }
        }
        found.extend(mine);
    }
    (found, skipped)
}

/// `path` を受け持つ言語サーバーが、入れたプラグインにあるか（無ければ、画面が言語サーバーのおすすめを考える）。
pub(crate) fn serves_file(roots: &crate::skills::Roots, path: &Path) -> bool {
    config_for(&servers(roots).0, path).is_some()
}

/// 利用者のログインシェルの PATH に `command` があるか（言語サーバーのおすすめで、本体が入っているかを見る。
/// サーバーを起こすときと同じ探し方 [`find_in_login_shell`]）。
#[cfg(unix)]
pub(crate) async fn on_login_path(command: &str, folder: &Path) -> bool {
    matches!(
        find_in_login_shell(&crate::tools::user_shell(), command, folder).await,
        Ok(Some(_))
    )
}

#[cfg(not(unix))]
pub(crate) async fn on_login_path(_command: &str, _folder: &Path) -> bool {
    false
}

/// `path` を受け持つサーバー。同じ拡張子を 2 つのサーバーが受け持つときは、先に登録した方（文書の「the first
/// registered handles those files and the other isn't used for them」）。
fn config_for<'a>(configs: &'a [ServerConfig], path: &Path) -> Option<&'a ServerConfig> {
    configs
        .iter()
        .find(|config| config.language_of(path).is_some())
}

// ---- 知らせの形（Content-Length の頭と JSON の本文）----

/// 受け取りに失敗したわけ。
#[derive(Debug, PartialEq, Eq)]
enum FrameError {
    /// 頭が上限を超えた。
    HeaderTooLarge,
    /// 本文が上限を超えた。
    BodyTooLarge,
    /// 知らせの形でない字が届いた（stdout に記録を書くサーバー）。
    NotProtocol,
    /// 読めない JSON。
    BadJson,
    /// 読めなかった。
    Io,
}

impl FrameError {
    fn message(&self) -> &'static str {
        match self {
            Self::HeaderTooLarge => "the language server sent a message header over 64 KiB",
            Self::BodyTooLarge => "the language server sent a message body over 32 MiB",
            Self::NotProtocol => {
                "the language server wrote non-protocol output to stdout (servers must log to stderr)"
            }
            Self::BadJson => "the language server sent a message that is not JSON",
            Self::Io => "the language server could not be read",
        }
    }
}

/// 知らせを 1 つ読みます。閉じたら `Ok(None)`。
async fn read_message<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<Value>, FrameError> {
    let mut header_bytes = 0;
    let mut length: Option<usize> = None;
    loop {
        let mut line = Vec::new();
        let read = reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| FrameError::Io)?;
        if read == 0 {
            return if header_bytes == 0 {
                Ok(None)
            } else {
                Err(FrameError::Io)
            };
        }
        header_bytes += read;
        if header_bytes > MAX_HEADER_BYTES {
            return Err(FrameError::HeaderTooLarge);
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        let Some((key, value)) = text.split_once(':') else {
            return Err(FrameError::NotProtocol);
        };
        if key.trim().eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse().map_err(|_| FrameError::NotProtocol)?);
        } else if !key.trim().eq_ignore_ascii_case("content-type") {
            return Err(FrameError::NotProtocol);
        }
    }
    let length = length.ok_or(FrameError::NotProtocol)?;
    if length > MAX_BODY_BYTES {
        return Err(FrameError::BodyTooLarge);
    }
    let mut body = vec![0_u8; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|_| FrameError::Io)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| FrameError::BadJson)
}

/// 知らせを 1 つ書きます。
async fn write_message<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    message: &Value,
) -> std::io::Result<()> {
    let body = message.to_string();
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    writer.write_all(body.as_bytes()).await?;
    writer.flush().await
}

// ---- つないだサーバー ----

/// サーバーとのつながり（知らせのやり取りと、届いた診断）。
struct Conn {
    writer: tokio::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    next_id: AtomicI64,
    pending: StdMutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>,
    /// ファイル（URI）ごとの、最後に届いた診断。
    diagnostics: StdMutex<HashMap<String, Published>>,
    /// 診断が届くたびに増える数（待つ側が見る。届いた順の番号にもする）。
    published: watch::Sender<u64>,
    /// 切れたわけ（切れていなければ `None`）。
    closed: watch::Sender<Option<String>>,
    /// `workspace/configuration` に答える設定。
    settings: Option<Value>,
}

impl Conn {
    /// 読む側を動かし、つながりを返します。
    fn start(
        reader: Box<dyn AsyncRead + Send + Unpin>,
        writer: Box<dyn AsyncWrite + Send + Unpin>,
        settings: Option<Value>,
    ) -> Arc<Self> {
        let conn = Arc::new(Self {
            writer: tokio::sync::Mutex::new(writer),
            next_id: AtomicI64::new(1),
            pending: StdMutex::new(HashMap::new()),
            diagnostics: StdMutex::new(HashMap::new()),
            published: watch::channel(0).0,
            closed: watch::channel(None).0,
            settings,
        });
        let reading = conn.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(reader);
            let reason = loop {
                match read_message(&mut reader).await {
                    Ok(Some(message)) => reading.receive(message).await,
                    Ok(None) => break "the language server stopped".to_owned(),
                    Err(error) => break error.message().to_owned(),
                }
            };
            reading.close(reason);
        });
        conn
    }

    fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 切れた。待っている頼みを全部失敗にします。
    fn close(&self, reason: String) {
        self.closed.send_replace(Some(reason.clone()));
        for (_, waiting) in Self::lock(&self.pending).drain() {
            let _ = waiting.send(Err(reason.clone()));
        }
    }

    fn closed_reason(&self) -> Option<String> {
        self.closed.borrow().clone()
    }

    /// 届いた知らせを受けます。
    async fn receive(&self, message: Value) {
        let method = message.get("method").and_then(Value::as_str);
        match (method, message.get("id")) {
            // 頼みへの答え。
            (None, Some(id)) => {
                let Some(id) = id.as_i64() else {
                    return;
                };
                if let Some(waiting) = Self::lock(&self.pending).remove(&id) {
                    let answer = match message.get("error") {
                        Some(error) => Err(error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("the language server returned an error")
                            .to_owned()),
                        None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = waiting.send(answer);
                }
            }
            // サーバーからの頼み。答えないとサーバーが待ち続けるので、設定を聞かれたら設定を、ほかは空で答える。
            (Some(method), Some(id)) => {
                let result = match method {
                    "workspace/configuration" => {
                        let count = message["params"]["items"].as_array().map_or(1, Vec::len);
                        Value::Array(vec![self.settings.clone().unwrap_or(Value::Null); count])
                    }
                    _ => Value::Null,
                };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                let mut writer = self.writer.lock().await;
                let _ = write_message(writer.as_mut(), &reply).await;
            }
            (Some("textDocument/publishDiagnostics"), None) => {
                let params = &message["params"];
                if let Some(uri) = params["uri"].as_str() {
                    let items = params["diagnostics"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    let mut seq = 0;
                    self.published.send_modify(|count| {
                        *count += 1;
                        seq = *count;
                    });
                    Self::lock(&self.diagnostics).insert(
                        uri.to_owned(),
                        Published {
                            version: params["version"].as_i64(),
                            items,
                            seq,
                        },
                    );
                    // 待つ側は、入れ終えてから起こす（番号を上げたあとに入れると、待つ側が古い物を読む）。
                    self.published.send_modify(|_| {});
                }
            }
            _ => {}
        }
    }

    /// 頼みを送り、答えを待ちます（`timeout` まで）。
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        if let Some(reason) = self.closed_reason() {
            return Err(reason);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, waiting) = oneshot::channel();
        Self::lock(&self.pending).insert(id, answer);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        {
            let mut writer = self.writer.lock().await;
            if write_message(writer.as_mut(), &message).await.is_err() {
                Self::lock(&self.pending).remove(&id);
                return Err("the language server could not be written to".to_owned());
            }
        }
        match tokio::time::timeout(timeout, waiting).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(self
                .closed_reason()
                .unwrap_or_else(|| "the language server stopped".to_owned())),
            Err(_) => {
                Self::lock(&self.pending).remove(&id);
                Err(format!(
                    "the language server did not answer {method} within {} ms",
                    timeout.as_millis()
                ))
            }
        }
    }

    /// 答えの要らない知らせを送ります。
    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let mut writer = self.writer.lock().await;
        write_message(writer.as_mut(), &message)
            .await
            .map_err(|_| "the language server could not be written to".to_owned())
    }

    fn diagnostics_of(&self, uri: &str) -> Option<Published> {
        Self::lock(&self.diagnostics).get(uri).cloned()
    }

    /// `uri` の、届いた順の番号が `after` より後で、版が `version` 以上（版の無い物は届いた順だけで見る）の診断が
    /// 届くまで、`limit` だけ待ちます（ほかのファイル・古い版の診断では起きない）。
    async fn wait_diagnostics(
        &self,
        uri: &str,
        after: u64,
        version: i64,
        limit: Duration,
    ) -> Option<Published> {
        let fresh = |published: &Published| {
            published.seq > after && published.version.is_none_or(|sent| sent >= version)
        };
        let mut watching = self.published.subscribe();
        let waited = tokio::time::timeout(limit, async {
            loop {
                if let Some(published) = self.diagnostics_of(uri).filter(fresh) {
                    return Some(published);
                }
                if watching.changed().await.is_err() {
                    return None;
                }
            }
        })
        .await;
        waited.ok().flatten()
    }
}

/// 1 つのファイルに届いた診断（`textDocument/publishDiagnostics`）。
#[derive(Clone, Debug)]
struct Published {
    /// 診断を出したときの本文の版（サーバーが付けたときだけ）。
    version: Option<i64>,
    items: Vec<Value>,
    /// 届いた順の番号（`Conn::published`）。
    seq: u64,
}

/// 起こしたサーバーの入り口と出口（テストは偽のサーバーの物）。
pub(crate) struct Io {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// 起こしたプロセス（止めるときに消す。テストの偽のサーバーは無い）。
    pub process: Option<Process>,
}

/// 起こしたプロセスと、そのプロセスグループの見張り（`run_command` と同じ。落とすとグループごと止める）。
pub(crate) struct Process {
    child: tokio::process::Child,
    _group: crate::tools::ProcessGroupGuard,
}

/// サーバーを起こす方法（ふだんはプロセス。テストは偽のサーバー）。引数は設定・作業フォルダと、指紋を取って確かめた
/// 本体の場所とサーバーに渡す PATH（[`Programs::locate`] の答え。起こす側は探し直さない）。
type Launch = Arc<
    dyn Fn(
            ServerConfig,
            PathBuf,
            Found,
        ) -> futures_util::future::BoxFuture<'static, Result<Io, String>>
        + Send
        + Sync,
>;

/// ログインシェルにコマンドの場所と PATH を聞く方法（ふだんは利用者のシェルで [`find_in_login_shell`]。テストは偽の
/// 物）。引数はコマンドと、聞くときの作業フォルダ。
type Lookup = Arc<
    dyn Fn(
            String,
            PathBuf,
        ) -> futures_util::future::BoxFuture<'static, Result<Option<Found>, String>>
        + Send
        + Sync,
>;

/// ログインシェルからコマンドの場所と PATH を聞くとき、答えの行に付ける印（シェルの設定が stdout に書いた字と分ける）。
const FOUND_MARK: &str = "__TANACODE_LSP_FOUND__";
const PATH_MARK: &str = "__TANACODE_LSP_PATH__";
/// ログインシェルにコマンドの場所を聞くときの上限（シェルの設定が重くても止め続けない。決めた値）。
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);

/// 確かめた本体をプロセスとして起こします（[`launch_program`]。探し直さない）。
fn launch_process() -> Launch {
    Arc::new(|config, workspace, found| {
        Box::pin(async move {
            #[cfg(unix)]
            {
                launch_program(&config, &workspace, found)
            }
            #[cfg(not(unix))]
            {
                let _ = (config, workspace, found);
                Err("Language servers are not supported on this platform yet.".to_owned())
            }
        })
    })
}

/// 利用者のシェルをログインシェルとして起こして探す物（[`find_in_login_shell`]）。
fn login_lookup() -> Lookup {
    Arc::new(|command, folder| {
        Box::pin(async move {
            #[cfg(unix)]
            {
                find_in_login_shell(&crate::tools::user_shell(), &command, &folder).await
            }
            #[cfg(not(unix))]
            {
                let _ = (command, folder);
                Ok(None)
            }
        })
    })
}

/// テストの、ログインシェルの代わりが答える場所（無いフォルダ。偽のサーバーは場所を使わない）。
#[cfg(test)]
const TEST_BIN: &str = "/tanacode-test-bin";

/// テストの、ログインシェルの代わり（どのコマンドも [`TEST_BIN`] にあると答える。本物のシェルの設定を読まない）。
#[cfg(test)]
fn test_lookup() -> Lookup {
    Arc::new(|command, _folder| {
        Box::pin(async move {
            Ok(Some(Found {
                program: Path::new(TEST_BIN).join(command),
                path: String::new(),
            }))
        })
    })
}

/// シェルの 1 語に括ります（POSIX の書き方）。
fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// コマンドの場所（絶対パス）と PATH。ログインシェルの答えと、[`Programs::locate`] が決めた起こす物（本体と、サーバーに
/// 渡す PATH）の両方に使う。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    program: PathBuf,
    path: String,
}

/// `shell` をログインシェルとして起こし、コマンドの場所と PATH だけを聞きます（`run_command` と同じ元の PATH。
/// Finder から起こしたアプリでも `~/.cargo/bin`・Homebrew の物が見つかる）。シェルの設定（`.zprofile` など）が
/// stdout に何か書いても、印の付いた行だけを読む。見つからなければ `None`。
#[cfg(unix)]
async fn find_in_login_shell(
    shell: &str,
    command: &str,
    folder: &Path,
) -> Result<Option<Found>, String> {
    let fish = crate::tools::shell_name(shell) == "fish";
    let script = if fish {
        format!(
            "echo {FOUND_MARK}(command -v {}); echo {PATH_MARK}(string join : $PATH)",
            shell_word(command)
        )
    } else {
        format!(
            "printf '%s\\n' \"{FOUND_MARK}$(command -v {})\" \"{PATH_MARK}$PATH\"",
            shell_word(command)
        )
    };
    let mut process = crate::tools::shell_command_in(shell, &script, &[]);
    // サーバーを起こすのと同じ作業フォルダで探す（作業フォルダで PATH を変えるシェルの設定でも、同じ物が見つかる）。
    process
        .current_dir(folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(LOOKUP_TIMEOUT, process.output())
        .await
        .map_err(|_| {
            format!(
                "the login shell did not answer within {} s",
                LOOKUP_TIMEOUT.as_secs()
            )
        })?
        .map_err(|error| format!("the login shell could not be started: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let last = |mark: &str| {
        text.lines()
            .rev()
            .find_map(|line| line.strip_prefix(mark))
            .map(str::trim)
            .map(str::to_owned)
    };
    let path = last(PATH_MARK).unwrap_or_default();
    Ok(last(FOUND_MARK)
        .filter(|found| Path::new(found).is_absolute())
        .map(|program| Found {
            program: PathBuf::from(program),
            path,
        }))
}

/// 実行できるファイルか。
#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// `dirs`（PATH の形）の中で `command` を探します（絶対パスならそのまま。実行できるファイルだけ）。
#[cfg(unix)]
fn find_in_dirs(dirs: &str, command: &str) -> Option<PathBuf> {
    if command.starts_with('/') {
        return runnable(Path::new(command)).then(|| PathBuf::from(command));
    }
    dirs.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(command))
        .find(|path| runnable(path))
}

/// 設定の `env` の `PATH`（あれば、それを先にする。プラグインが決めた場所を、利用者の PATH より先に探す）。
fn configured_path(config: &ServerConfig) -> Option<String> {
    config
        .env
        .iter()
        .rev()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
}

/// 指紋に入れたファイル 1 つの、前に読んだときの様子（大きさ・書いた時刻・inode・状態を変えた時刻）。同じなら読み直さずに
/// 前の値を使う。状態を変えた時刻（ctime）は利用者が戻せない（`touch` で書いた時刻を戻しても変わる）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: std::time::SystemTime,
    inode: u64,
    /// 状態を変えた時刻（秒とナノ秒）。
    changed: (i64, i64),
}

impl FileStamp {
    /// 普通のファイルの今の様子（無い・読めない・普通のファイルでなければ `None`）。
    #[cfg(unix)]
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Self::from_meta(&meta)
    }

    /// フォルダの今の様子（リンクはたどらない。無い・読めない・フォルダでなければ `None`）。中の物を足す・消す・名前を
    /// 変えると、書いた時刻と状態を変えた時刻が変わる。
    #[cfg(unix)]
    fn of_folder(path: &Path) -> Option<Self> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_dir() {
            return None;
        }
        Self::from_meta(&meta)
    }

    #[cfg(unix)]
    fn from_meta(meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            size: meta.len(),
            modified: meta.modified().ok()?,
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// 引数で渡すフォルダを、前に歩いたときの物（[`PrintCache::listing`] が使い回す）。
#[derive(Clone)]
struct Walked {
    /// 歩いたフォルダ（根と、下のフォルダ全部）と、中を読む前に取った様子。どれか 1 つでも変わっていたら歩き直す。
    folders: Vec<(PathBuf, FileStamp)>,
    /// 中の物（下のフォルダも。リンクはたどらない）の絶対パス。順に並べてある。
    entries: Vec<PathBuf>,
}

/// 指紋を取るときの覚え（アプリの間だけ。保存しない）。頼みのたびと書いたあとの診断のたびに指紋を取るので、同じ
/// ファイルを読み直したり、ログインシェルを起こし直したりしない。
#[derive(Default)]
struct PrintCache {
    /// ファイルごとの、前に読んだときの様子と中身の SHA-256。
    files: StdMutex<HashMap<PathBuf, (FileStamp, Fingerprint)>>,
    /// 引数で渡すフォルダごとの、前に歩いたときの中の物の名前（[`Walked`]）。
    folders: StdMutex<HashMap<PathBuf, Walked>>,
    /// 決めた起こす物（本体の場所とサーバーに渡す PATH。作業フォルダと設定ごと）。本体の場所の正本で、指紋を取るのも
    /// 起こすのもこの場所。そこが実行できなくなったときだけ探し直す（見つけた物は場所が違うので指紋も違い、判定に回る）。
    programs: StdMutex<Vec<(PathBuf, ServerConfig, Found)>>,
    /// 中身を読んで SHA-256 を取った回数（テストが、読み直さないことを確かめる）。
    #[cfg(test)]
    hashed: std::sync::atomic::AtomicUsize,
    /// フォルダの中を歩いた回数（テストが、使い回すことを確かめる）。
    #[cfg(test)]
    walked: std::sync::atomic::AtomicUsize,
}

impl PrintCache {
    /// 作業フォルダ `workspace` の中の物の覚えを外します（そのフォルダのサーバーを止めたとき。開くたびに増えないように）。
    /// 作業フォルダの外（プラグインの中など）の物はほかのフォルダと分け合うので残します。次に使うときは読み直します。
    fn forget(&self, workspace: &Path) {
        Conn::lock(&self.files).retain(|path, _| !path.starts_with(workspace));
        Conn::lock(&self.folders).retain(|path, _| !path.starts_with(workspace));
        Conn::lock(&self.programs).retain(|(known, _, _)| known != workspace);
    }

    /// 前に決めた起こす物（本体がまだ実行できる物だけ）。
    #[cfg(unix)]
    fn known_program(&self, workspace: &Path, config: &ServerConfig) -> Option<Found> {
        Conn::lock(&self.programs)
            .iter()
            .find(|(known, known_config, _)| known == workspace && known_config == config)
            .map(|(_, _, found)| found.clone())
            .filter(|found| runnable(&found.program))
    }

    #[cfg(unix)]
    fn remember_program(&self, workspace: &Path, config: &ServerConfig, found: Found) {
        let mut programs = Conn::lock(&self.programs);
        programs.retain(|(known, known_config, _)| !(known == workspace && known_config == config));
        programs.push((workspace.to_owned(), config.clone(), found));
    }

    /// ファイル 1 つの中身の SHA-256（様子が前と同じなら読み直さない）。読めなければ `None`。
    #[cfg(unix)]
    fn digest(&self, file: &Path) -> Option<Fingerprint> {
        use sha2::{Digest, Sha256};
        let stamp = FileStamp::of(file)?;
        if let Some((known, print)) = Conn::lock(&self.files).get(file)
            && *known == stamp
        {
            return Some(*print);
        }
        let bytes = std::fs::read(file).ok()?;
        #[cfg(test)]
        self.hashed.fetch_add(1, Ordering::SeqCst);
        let print = Fingerprint::try_from(Sha256::digest(&bytes).as_slice()).ok()?;
        // 読んでいる間に書き換わったら覚えない（次にまた読む）。
        if FileStamp::of(file) == Some(stamp) {
            Conn::lock(&self.files).insert(file.to_owned(), (stamp, print));
        }
        Some(print)
    }

    /// `parts` を合わせた 1 つの指紋（場所と中身の両方を入れる。どれか 1 つでも読めない・フォルダの中を数え切れなければ
    /// `None`）。
    #[cfg(unix)]
    fn combined(&self, parts: &[Part]) -> Option<Fingerprint> {
        use sha2::{Digest, Sha256};
        use std::os::unix::ffi::OsStrExt;
        let mut all = Sha256::new();
        for part in parts {
            let (kind, path, digest) = match part {
                Part::File(file) => (b'f', file, self.digest(file)?),
                Part::Folder(dir) => (
                    b'd',
                    dir,
                    Fingerprint::try_from(Sha256::digest(self.listing(dir)?).as_slice()).ok()?,
                ),
            };
            all.update([kind]);
            all.update(path.as_os_str().as_bytes());
            all.update([0]);
            all.update(digest);
        }
        Fingerprint::try_from(all.finalize().as_slice()).ok()
    }

    /// フォルダ `dir` の中の一覧（[`listing_of`]）。歩いたフォルダ（根と下のフォルダ全部）の様子が前と同じなら、前に
    /// 歩いて見つけた物の名前を使い回し、中を読み直さない（物ごとの様子は毎回取り直すので、中のファイルを書き換えれば
    /// 一覧も変わる）。読めない・[`MAX_LISTED_ENTRIES`] を超えたら `None`（覚えない）。
    #[cfg(unix)]
    fn listing(&self, dir: &Path) -> Option<Vec<u8>> {
        let known = Conn::lock(&self.folders).get(dir).cloned();
        if let Some(known) = known
            && known
                .folders
                .iter()
                .all(|(folder, stamp)| FileStamp::of_folder(folder).as_ref() == Some(stamp))
            && let Some(bytes) = listing_of(dir, &known.entries)
        {
            return Some(bytes);
        }
        let Some(walked) = walk(dir) else {
            Conn::lock(&self.folders).remove(dir);
            return None;
        };
        #[cfg(test)]
        self.walked.fetch_add(1, Ordering::SeqCst);
        let bytes = listing_of(dir, &walked.entries)?;
        Conn::lock(&self.folders).insert(dir.to_owned(), walked);
        Some(bytes)
    }
}

/// 指紋に入れる物 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    /// 中身を読む普通のファイル（本体と、引数で渡すスクリプトなど）。
    File(PathBuf),
    /// 中の一覧（[`PrintCache::listing`]。中身は読まない）を入れるフォルダ（`node ./server` の形で渡すフォルダ）。
    Folder(PathBuf),
}

/// 引数で渡すフォルダの中を一覧にするときの、入れる物の数の上限（決めた値）。超えたら指紋を「分からない」にして、
/// 起こすたびに判定に回す（数え切れない物を覚えた許しで通さない。起こしたプロセスが動いている間だけ通す）。
const MAX_LISTED_ENTRIES: usize = 1000;

/// フォルダ `dir` の中を歩き、中の物（下のフォルダも。リンクはたどらない）の名前と、歩いたフォルダの様子を集めます。
/// フォルダの様子は中を読む前に取る（読んでいる間に変わったら、次は様子が違うので歩き直す）。読めない・
/// [`MAX_LISTED_ENTRIES`] を超えたら `None`。
#[cfg(unix)]
fn walk(dir: &Path) -> Option<Walked> {
    let mut folders = Vec::new();
    let mut entries = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(current) = pending.pop() {
        folders.push((current.clone(), FileStamp::of_folder(&current)?));
        for entry in std::fs::read_dir(&current).ok()? {
            let path = entry.ok()?.path();
            if std::fs::symlink_metadata(&path).ok()?.is_dir() {
                pending.push(path.clone());
            }
            entries.push(path);
            if entries.len() > MAX_LISTED_ENTRIES {
                return None;
            }
        }
    }
    entries.sort();
    Some(Walked { folders, entries })
}

/// フォルダ `dir` の中の物 `entries`（[`walk`] が集めた物）の一覧。物ごとに相対パス・リンク先の字・種類と権限・
/// 大きさ・書いた時刻・状態を変えた時刻・inode を、相対パスの順に並べる（様子は今取り直す。中身は読まない）。
/// どれか 1 つでも読めなければ `None`。
#[cfg(unix)]
fn listing_of(dir: &Path, entries: &[PathBuf]) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let mut bytes = Vec::new();
    for path in entries {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let link = if meta.file_type().is_symlink() {
            std::fs::read_link(path).ok()?
        } else {
            PathBuf::new()
        };
        bytes.extend_from_slice(path.strip_prefix(dir).ok()?.as_os_str().as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(link.as_os_str().as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(
            format!(
                "{}:{}:{}.{}:{}.{}:{}",
                meta.mode(),
                meta.size(),
                meta.mtime(),
                meta.mtime_nsec(),
                meta.ctime(),
                meta.ctime_nsec(),
                meta.ino()
            )
            .as_bytes(),
        );
        bytes.push(b'\n');
    }
    Some(bytes)
}

/// プラグインの根（設定の `env` の [`PLUGIN_ROOT_VARIABLE`]）。
fn plugin_root(config: &ServerConfig) -> Option<PathBuf> {
    config
        .env
        .iter()
        .rev()
        .find(|(key, _)| key == PLUGIN_ROOT_VARIABLE)
        .map(|(_, value)| PathBuf::from(value))
}

/// 指紋に入れる物: 本体と、引数のうち、プラグインの根か作業フォルダの中にある物を指す物（`${…}` を置き換えたあとの
/// 絶対パスか、サーバーの作業フォルダ `folder` からの相対パス。`--script=./x.js` の `=` のあとも見る）。普通のファイルは
/// 中身を（`node` に渡すスクリプトなど）、フォルダは中の一覧を入れる（`node ./server` の形。[`PrintCache::listing`]）。作業フォルダ
/// そのもの（`serve ${CLAUDE_PROJECT_DIR}` の形。サーバーが受け持つ物で、中はいつも変わる）は入れない。スクリプトが
/// 中で読み込むファイルはたどらない。
#[cfg(unix)]
fn fingerprinted_files(
    config: &ServerConfig,
    workspace: &Path,
    folder: &Path,
    program: PathBuf,
) -> Vec<Part> {
    let workspace = workspace.canonicalize().ok();
    let roots: Vec<PathBuf> = [plugin_root(config).and_then(|root| root.canonicalize().ok())]
        .into_iter()
        .chain([workspace.clone()])
        .flatten()
        .collect();
    let mut parts = vec![Part::File(program)];
    let candidates = config
        .args
        .iter()
        .flat_map(|arg| {
            [
                Some(arg.as_str()),
                arg.split_once('=').map(|(_, value)| value),
            ]
        })
        .flatten()
        .filter(|candidate| !candidate.is_empty());
    for candidate in candidates {
        let Ok(real) = folder.join(candidate).canonicalize() else {
            continue;
        };
        if !roots.iter().any(|root| real.starts_with(root)) || Some(&real) == workspace.as_ref() {
            continue;
        }
        let part = if FileStamp::of(&real).is_some() {
            Part::File(real)
        } else if real.is_dir() {
            Part::Folder(real)
        } else {
            continue;
        };
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    parts
}

/// 起こす物の場所・指紋と、判定の許しを受け持つ物（`LspManager` とサーバーが分け合う）。本体の場所の正本はここだけで、
/// 指紋を取る側も起こす側も [`Programs::locate`] の答えを使う。アプリの間だけ覚える（保存しない）。
struct Programs {
    lookup: Lookup,
    prints: PrintCache,
    /// 判定が起こしてよいとした、リポジトリから来たサーバー（作業フォルダと設定と、そのときの起こす物の指紋。設定か
    /// 中身が変われば、また判定に回す）。
    admitted: StdMutex<Vec<(PathBuf, ServerConfig, Fingerprint)>>,
    /// 指紋が分からない（中を数え切れないフォルダを渡す・読めない）まま判定が許した、次に起こす 1 回だけ通す物。許しは
    /// 覚えず、起こしたプロセスが動いている間だけ通す（落ちて起こし直すときは、また判定に回る）。
    passes: StdMutex<Vec<(PathBuf, ServerConfig)>>,
}

impl Programs {
    fn new(lookup: Lookup) -> Arc<Self> {
        Arc::new(Self {
            lookup,
            prints: PrintCache::default(),
            admitted: StdMutex::new(Vec::new()),
            passes: StdMutex::new(Vec::new()),
        })
    }

    /// 起こす物（本体の絶対パスと、サーバーに渡す PATH）。前に決めた物の本体がまだ実行できればそれを使い、ログインシェルを
    /// 起こし直さない（あとから PATH の前に同じ名前の物が置かれても、決めた物を起こす）。無ければ決める: 本体は設定の
    /// `env` の `PATH`、絶対パスならそのまま、ほかはログインシェルで探した物（[`Lookup`]）。PATH は設定の物を先に、
    /// ログインシェルの物をあとにつなぐ（サーバーが中で動かす物も見つかるように）。見つからなければ「Executable not
    /// found in $PATH」（覚えないので、次の頼みでもう一度探す）。
    ///
    /// 決めた物を覚えて使い回すのは、リポジトリから来たサーバー（`from_repository`）だけ（指紋を取った本体を起こすため）。
    /// ほかは起こすたびに探し直す（nvm・rustup などで道具を替えたら、アプリを起動し直さなくても新しい場所で起こす）。
    #[cfg(unix)]
    async fn locate(&self, config: &ServerConfig, workspace: &Path) -> Result<Found, String> {
        if config.from_repository
            && let Some(found) = self.prints.known_program(workspace, config)
        {
            return Ok(found);
        }
        let configured = configured_path(config);
        let direct = configured
            .as_deref()
            .and_then(|dirs| find_in_dirs(dirs, &config.command))
            .or_else(|| find_in_dirs("", &config.command));
        let login = (self.lookup)(config.command.clone(), config.folder(workspace)).await?;
        // 絶対パスのコマンドは、そのファイルが実行できるときだけ（ログインシェルの答えで代えない）。
        let program = direct
            .or_else(|| {
                login
                    .as_ref()
                    .filter(|_| !Path::new(&config.command).is_absolute())
                    .map(|found| found.program.clone())
            })
            .ok_or_else(|| format!("Executable not found in $PATH: \"{}\"", config.command))?;
        let path = [
            configured.unwrap_or_default(),
            login.map(|found| found.path).unwrap_or_default(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(":");
        let found = Found { program, path };
        if config.from_repository {
            self.prints
                .remember_program(workspace, config, found.clone());
        }
        Ok(found)
    }

    #[cfg(not(unix))]
    async fn locate(&self, _config: &ServerConfig, _workspace: &Path) -> Result<Found, String> {
        Err("Language servers are not supported on this platform yet.".to_owned())
    }

    /// 起こす物の指紋（[`Fingerprint`]）。[`Programs::locate`] の本体と、引数で渡すプラグインや作業フォルダの中の物
    /// （[`fingerprinted_files`]）を合わせる。見つからない・読めない・数え切れないときは `None`（そのときは覚えた許しを
    /// 使わず、判定に回す）。
    async fn fingerprint(
        self: &Arc<Self>,
        config: &ServerConfig,
        workspace: &Path,
    ) -> Option<Fingerprint> {
        let found = self.locate(config, workspace).await.ok()?;
        self.fingerprint_at(config, workspace, found.program).await
    }

    /// 本体 `program` で取った指紋。
    #[cfg(unix)]
    async fn fingerprint_at(
        self: &Arc<Self>,
        config: &ServerConfig,
        workspace: &Path,
        program: PathBuf,
    ) -> Option<Fingerprint> {
        let programs = self.clone();
        let (config, workspace) = (config.clone(), workspace.to_owned());
        tokio::task::spawn_blocking(move || {
            let folder = config.folder(&workspace);
            let parts = fingerprinted_files(&config, &workspace, &folder, program);
            programs.prints.combined(&parts)
        })
        .await
        .ok()?
    }

    #[cfg(not(unix))]
    async fn fingerprint_at(
        self: &Arc<Self>,
        _config: &ServerConfig,
        _workspace: &Path,
        _program: PathBuf,
    ) -> Option<Fingerprint> {
        None
    }

    /// 判定が、この作業フォルダ・設定・起こす物の中身で起こしてよいとしたか。
    fn knows(&self, workspace: &Path, config: &ServerConfig, print: &Fingerprint) -> bool {
        Conn::lock(&self.admitted)
            .iter()
            .any(|(known, admitted, known_print)| {
                known == workspace && admitted == config && known_print == print
            })
    }

    /// 判定が許した、リポジトリから来たサーバーを、そのときの指紋と一緒に覚えます（同じ作業フォルダと設定の前の
    /// 指紋の物は置き換える）。
    fn admit(&self, workspace: &Path, config: &ServerConfig, print: Fingerprint) {
        let mut admitted = Conn::lock(&self.admitted);
        admitted.retain(|(known, known_config, _)| !(known == workspace && known_config == config));
        admitted.push((workspace.to_owned(), config.clone(), print));
    }

    /// 指紋が分からないまま判定が許した物を、次に起こす 1 回だけ通します。
    fn pass_once(&self, workspace: &Path, config: &ServerConfig) {
        let mut passes = Conn::lock(&self.passes);
        if !passes
            .iter()
            .any(|(known, known_config)| known == workspace && known_config == config)
        {
            passes.push((workspace.to_owned(), config.clone()));
        }
    }

    /// 1 回だけの通しを使います（あれば消して `true`）。
    fn take_pass(&self, workspace: &Path, config: &ServerConfig) -> bool {
        let mut passes = Conn::lock(&self.passes);
        let before = passes.len();
        passes.retain(|(known, known_config)| !(known == workspace && known_config == config));
        passes.len() != before
    }

    /// 起こす直前の確かめ。リポジトリから来た物は、起こす本体 `found` で取り直した指紋が判定の許した物と同じか、1 回だけの
    /// 通しがあるときだけ起こしてよい（判定のあとに本体や引数の物が変わっていたら起こさない）。
    async fn may_launch(
        self: &Arc<Self>,
        config: &ServerConfig,
        workspace: &Path,
        found: &Found,
    ) -> bool {
        if !config.from_repository || self.take_pass(workspace, config) {
            return true;
        }
        self.fingerprint_at(config, workspace, found.program.clone())
            .await
            .is_some_and(|print| self.knows(workspace, config, &print))
    }
}

/// 確かめた本体 `found` を、シェルを通さず、探し直さずに起こします（PATH は `found` の物。サーバーが中で動かす物も
/// 見つかるように）。プロセスグループを作り、止めるときはグループごと止める（落ちたあとの片付けで当たるよう、見張りの
/// 記録にはサーバーの絶対パスを残す）。stdout を知らせに使い、stderr は捨てる。
#[cfg(unix)]
fn launch_program(config: &ServerConfig, workspace: &Path, found: Found) -> Result<Io, String> {
    let folder = config.folder(workspace);
    let Found { program, path } = found;
    let mut command = tokio::process::Command::new(&program);
    command
        .args(&config.args)
        .envs(config.env.iter().map(|(key, value)| (key, value)))
        .current_dir(&folder)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .process_group(0);
    if !path.is_empty() {
        command.env("PATH", &path);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("LSP server {} failed to start: {error}", config.name))?;
    let group = crate::tools::ProcessGroupGuard::new(&child, program.as_os_str());
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(format!("LSP server {} failed to start", config.name));
    };
    Ok(Io {
        reader: Box::new(stdout),
        writer: Box::new(stdin),
        process: Some(Process {
            child,
            _group: group,
        }),
    })
}

/// 起こしたサーバー（つながりと、プロセスと、開いたファイル）。起きている途中から持ち、止める・消す所から届く。
struct Running {
    conn: Arc<Conn>,
    process: StdMutex<Option<Process>>,
    /// 開いたファイル（URI）ごとの、版と送った本文。
    documents: tokio::sync::Mutex<HashMap<String, (i64, String)>>,
    /// 保存を知らせるか（サーバーの `textDocumentSync.save`）と、そのとき本文も送るか（`includeText`）。
    save: StdMutex<Option<bool>>,
}

impl Running {
    /// プロセスを、待たずに消します（グループごと。見張りを落とす）。
    fn kill_now(&self) {
        if let Some(mut process) = Conn::lock(&self.process).take() {
            let _ = process.child.start_kill();
        }
    }

    /// プロセスを消し、終わるのを `limit` まで待ちます（終わりを受け取って、残さない）。
    async fn stop_process(&self, limit: Duration) {
        let process = Conn::lock(&self.process).take();
        if let Some(mut process) = process {
            let _ = process.child.start_kill();
            let _ = tokio::time::timeout(limit, process.child.wait()).await;
        }
    }
}

/// サーバーの今の段階。
#[derive(Clone)]
enum Phase {
    /// まだ起こしていない（か、落ちたので次の頼みで起こし直す）。
    Idle,
    /// 起こして、initialize の答えを待っている（起こす前の、1 つの頼みが起こすと決めた所は `None`）。
    Starting(Option<Arc<Running>>),
    Ready(Arc<Running>),
    /// この頼みは失敗した（わけ）。次の頼みで起こし直す（起こし直す回数は数えてある）。
    Failed(String),
    /// 起こし直さない（起こし直す回数を使い切った・`restartOnCrash: false`）。わけ。
    Stopped(String),
}

/// 作業フォルダごとの、1 つの言語サーバー（中は `lsp` の中だけで使う）。
pub(crate) struct Server {
    config: ServerConfig,
    workspace: PathBuf,
    phase: watch::Sender<Phase>,
    /// 起こし直した回数。
    restarts: AtomicU32,
    /// 起きるのを待ち切れなかった（次からは待たずに「起きている途中」と返す。文書の「return an `is still
    /// starting` error right away until it's ready」）。
    waited_out: AtomicBool,
    /// 止めると決めた（一覧から外した）。もう起こさず、起こしている途中の物も残さない。
    retired: AtomicBool,
    launch: Launch,
    /// 起こす物の場所と、判定の許し（`LspManager` と分け合う）。
    programs: Arc<Programs>,
}

impl Server {
    fn new(
        config: ServerConfig,
        workspace: PathBuf,
        launch: Launch,
        programs: Arc<Programs>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            workspace,
            phase: watch::channel(Phase::Idle).0,
            restarts: AtomicU32::new(0),
            waited_out: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            launch,
            programs,
        })
    }

    fn retired(&self) -> bool {
        self.retired.load(Ordering::Relaxed)
    }

    /// 起こしたプロセスが今も動いているか（起きている途中か起きていて、つながりが切れていない。止めると決めた物は
    /// 数えない）。起こす前の確かめを通って起こした物なので、動いている間の頼みは確かめ直さずに使ってよい。
    fn is_live(&self) -> bool {
        if self.retired() {
            return false;
        }
        match &*self.phase.borrow() {
            Phase::Starting(Some(running)) | Phase::Ready(running) => {
                running.conn.closed_reason().is_none()
            }
            Phase::Idle | Phase::Starting(None) | Phase::Failed(_) | Phase::Stopped(_) => false,
        }
    }

    /// 落ちた・起きるのが遅すぎたあと、起こし直すか（`restartOnCrash` と `maxRestarts`）。
    fn may_restart(&self) -> bool {
        self.config.restart_on_crash
            && self.restarts.load(Ordering::Relaxed) < self.config.max_restarts
    }

    /// 起こし直すか止めるかを決めます（落ちた・起きるのが遅すぎた）。起こし直す回数は、このサーバーの間は戻さない
    /// （文書は「up to `maxRestarts` times」と、使い切ったら「stays stopped until you run `/reload-plugins`」とだけ
    /// 書く。入力欄の `/reload-plugins` と、プラグインの設定が変わったときは、サーバーを作り直すので 0 から数える）。
    fn after_failure(&self, reason: String) {
        if self.may_restart() {
            self.restarts.fetch_add(1, Ordering::Relaxed);
            self.phase.send_replace(Phase::Failed(reason));
        } else {
            self.phase.send_replace(Phase::Stopped(reason));
        }
    }

    /// 起こす途中で止めると決まったときの、頼んだ側への答え。
    fn stopped_reason(&self) -> String {
        format!("LSP server {} was stopped", self.config.name)
    }

    /// 起こすのを、この頼みが受け持つと決めます（`Idle` から `Starting` に移すのは 1 度だけ。同時の頼みが 2 本起こさない）。
    fn claim_start(&self) -> bool {
        !self.retired()
            && self.phase.send_if_modified(|phase| {
                if matches!(phase, Phase::Idle) {
                    *phase = Phase::Starting(None);
                    true
                } else {
                    false
                }
            })
    }

    /// プロセスを起こし、裏で initialize を送ります（`claim_start` が受け持ったあと）。
    /// 探して起こす所も裏の仕事でする（ログインシェルで探す間、頼んだ側の future の中で `Starting(None)` のまま待つと、
    /// その future が捨てられたときに戻れない）。頼んだ側は、起こせたかの答えを待つだけ（捨てられても、裏の仕事は
    /// 最後まで進み、起こせなければ `Idle` に戻す）。
    fn start(self: &Arc<Self>) -> oneshot::Receiver<Result<(), String>> {
        let (answer, launched) = oneshot::channel();
        let server = self.clone();
        tokio::spawn(async move {
            // 裏の仕事が動き出すまでに止めると決めた（`claim_start` のあとの shutdown）。探しもしない。
            if server.retired() {
                let _ = answer.send(Err(server.stopped_reason()));
                return;
            }
            // 本体の場所は、指紋を取ったのと同じ物（[`Programs::locate`]）。起こす直前に、その本体で指紋を取り直して
            // 確かめる（判定のあとに変わっていたら起こさず、次の頼みでまた判定に回す）。
            let (config, workspace) = (server.config.clone(), server.workspace.clone());
            let launched = match server.programs.locate(&config, &workspace).await {
                Ok(found)
                    if server
                        .programs
                        .may_launch(&config, &workspace, &found)
                        .await =>
                {
                    (server.launch)(config, workspace, found).await
                }
                Ok(_) => Err(format!(
                    "LSP server {} was not started: its program changed after it was checked. Call this tool again to have it checked again.",
                    config.name
                )),
                Err(reason) => Err(reason),
            };
            let io = match launched {
                Ok(io) => io,
                Err(reason) => {
                    // 起こせなかった・本体が見つからなかった（数えずに、次の頼みでもう一度探す。入れたあとに使える。
                    // 文書の「tries again the next time」）。
                    server.phase.send_replace(Phase::Idle);
                    let _ = answer.send(Err(reason));
                    return;
                }
            };
            let conn = Conn::start(io.reader, io.writer, server.config.settings.clone());
            let running = Arc::new(Running {
                conn,
                process: StdMutex::new(io.process),
                documents: tokio::sync::Mutex::new(HashMap::new()),
                save: StdMutex::new(None),
            });
            // 起こしている間に止めると決めた（`Starting(None)` の間の shutdown）。起こした物を残さない。
            if server.retired() {
                running.stop_process(server.config.shutdown_timeout).await;
                let _ = answer.send(Err(server.stopped_reason()));
                return;
            }
            server
                .phase
                .send_replace(Phase::Starting(Some(running.clone())));
            let _ = answer.send(Ok(()));
            let initialized = server.initialize(&running).await;
            // 止めた（アーカイブ・閉じる）あとなら、起こした物を残さない（`shutdown` が段階を決めた）。
            let current = matches!(&*server.phase.borrow(), Phase::Starting(Some(known)) if Arc::ptr_eq(known, &running));
            if !current || server.retired() {
                running.stop_process(server.config.shutdown_timeout).await;
                return;
            }
            match initialized {
                Ok(()) => {
                    server.waited_out.store(false, Ordering::Relaxed);
                    server.phase.send_replace(Phase::Ready(running));
                }
                Err(reason) => {
                    running.kill_now();
                    server.after_failure(reason);
                }
            }
        });
        launched
    }

    /// initialize と initialized と、設定（`settings`）を送ります。
    async fn initialize(&self, running: &Running) -> Result<(), String> {
        let folder = self.config.folder(&self.workspace);
        let root = file_uri(&folder);
        let mut params = json!({
            "processId": std::process::id(),
            "clientInfo": {"name": "tanacode-ex"},
            "rootUri": root,
            "workspaceFolders": [{"uri": root, "name": folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()}],
            "capabilities": client_capabilities(),
        });
        if let Some(options) = &self.config.initialization_options {
            params["initializationOptions"] = options.clone();
        }
        // 起きるまでの上限は `startupTimeout`（無ければ、答えるか切れるまで待つ）。
        let limit = self.config.startup_timeout.unwrap_or(Duration::MAX);
        let answered = tokio::time::timeout(
            limit,
            running.conn.request("initialize", params, Duration::MAX),
        )
        .await
        .map_err(|_| {
            format!(
                "LSP server {} did not start within startupTimeout",
                self.config.name
            )
        })?;
        let answer = answered?;
        // 保存の知らせを受けるか（`textDocumentSync` が対応表で `save` を持つときだけ。数だけの形は受けない）。
        let save = &answer["capabilities"]["textDocumentSync"]["save"];
        *Conn::lock(&running.save) = match save {
            Value::Bool(true) => Some(false),
            Value::Object(options) => Some(options.get("includeText") == Some(&Value::Bool(true))),
            _ => None,
        };
        running.conn.notify("initialized", json!({})).await?;
        if let Some(settings) = &self.config.settings {
            running
                .conn
                .notify(
                    "workspace/didChangeConfiguration",
                    json!({"settings": settings}),
                )
                .await?;
        }
        Ok(())
    }

    /// 動いているサーバーを返します（まだなら起こし、起きるまで `wait` だけ待つ）。`patient` は `lsp` ツールの頼み
    /// （待ち切れなかったら、次からは待たずに「起きている途中」と返す。書いたあとの診断は短く待つだけで印を付けない）。
    async fn ready(
        self: &Arc<Self>,
        wait: Duration,
        patient: bool,
    ) -> Result<Arc<Running>, String> {
        let name = &self.config.name;
        loop {
            // 止めると決めたサーバーは、もう起こさない（止めている間に頼まれても、起こし直した物を残さない）。
            if self.retired() {
                return Err(format!("LSP server {name} was stopped"));
            }
            let phase = self.phase.borrow().clone();
            match phase {
                Phase::Ready(running) => match running.conn.closed_reason() {
                    None => return Ok(running),
                    // 落ちた（切れた）。起こし直すか止める（この頼みは失敗にする）。
                    Some(reason) => {
                        running.kill_now();
                        self.after_failure(reason);
                    }
                },
                Phase::Idle => {
                    if self.claim_start() {
                        // 起こすのは裏の仕事。ここで待つのは答えだけ（この頼みが捨てられても、起こす仕事は進む）。
                        match self.start().await {
                            Ok(Ok(())) => {}
                            Ok(Err(reason)) => return Err(reason),
                            Err(_) => {
                                return Err(format!("LSP server {name} could not be started"));
                            }
                        }
                    }
                }
                Phase::Failed(reason) => {
                    // 次の頼みでは起こし直す（同時に待っていた頼みのうち、1 つだけが戻す）。
                    self.phase.send_if_modified(|phase| match phase {
                        Phase::Failed(_) => {
                            *phase = Phase::Idle;
                            true
                        }
                        _ => false,
                    });
                    return Err(format!("LSP server {name}: {reason}"));
                }
                Phase::Stopped(reason) => {
                    return Err(format!("LSP server {name} is stopped: {reason}"));
                }
                Phase::Starting(_) => {
                    if patient && self.waited_out.load(Ordering::Relaxed) {
                        return Err(format!("LSP server {name} is still starting"));
                    }
                    let mut watching = self.phase.subscribe();
                    let changed = tokio::time::timeout(
                        wait,
                        watching.wait_for(|phase| !matches!(phase, Phase::Starting(_))),
                    )
                    .await;
                    if changed.is_err() {
                        if patient {
                            self.waited_out.store(true, Ordering::Relaxed);
                        }
                        return Err(format!("LSP server {name} is still starting"));
                    }
                }
            }
        }
    }

    /// 止めます（動いていれば shutdown と exit を送り、`shutdownTimeout` を過ぎたらプロセスを消す。起きている途中の
    /// 物はすぐ消す）。止めている間もプロセスは `Running` に残す（待ち切れなかったら `LspManager::kill_all` が消せる）。
    async fn shutdown(&self) {
        // 先に印を付ける（止めている間・起こしている途中に頼まれても、もう起こさない）。
        self.retired.store(true, Ordering::Relaxed);
        let phase = self.phase.borrow().clone();
        let running = match phase {
            Phase::Ready(running) => running,
            Phase::Starting(Some(running)) => {
                self.phase.send_replace(Phase::Idle);
                running.stop_process(self.config.shutdown_timeout).await;
                return;
            }
            _ => {
                self.phase.send_replace(Phase::Idle);
                return;
            }
        };
        let polite = async {
            let _ = running
                .conn
                .request("shutdown", Value::Null, self.config.shutdown_timeout)
                .await;
            let _ = running.conn.notify("exit", Value::Null).await;
        };
        let _ = tokio::time::timeout(self.config.shutdown_timeout, polite).await;
        let deadline = tokio::time::Instant::now() + self.config.shutdown_timeout;
        loop {
            let exited = match Conn::lock(&running.process).as_mut() {
                None => true,
                Some(process) => !matches!(process.child.try_wait(), Ok(None)),
            };
            if exited || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(SHUTDOWN_POLL).await;
        }
        running.kill_now();
        self.phase.send_replace(Phase::Idle);
    }

    /// 起こしたプロセスを、待たずに消します（起きている途中の物も）。
    fn kill_now(&self) {
        match &*self.phase.borrow() {
            Phase::Ready(running) | Phase::Starting(Some(running)) => running.kill_now(),
            _ => {}
        }
    }
}

/// サーバーに伝えたファイル（`Running::sync` の答え）。
struct Synced {
    uri: String,
    /// 送った本文の版。
    version: i64,
    /// 今の本文。
    text: String,
}

impl Running {
    /// ファイルの今の中身をサーバーに伝えます（初めてなら didOpen、変わっていれば didChange）。
    async fn sync(&self, path: &Path, language: &str) -> Result<Synced, String> {
        let text = tokio::fs::read_to_string(path)
            .await
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let uri = file_uri(path);
        let mut documents = self.documents.lock().await;
        let version = match documents.get_mut(&uri) {
            Some((version, sent)) if *sent == text => *version,
            Some((version, sent)) => {
                *version += 1;
                *sent = text.clone();
                self.conn
                    .notify(
                        "textDocument/didChange",
                        json!({
                            "textDocument": {"uri": uri, "version": *version},
                            "contentChanges": [{"text": text}],
                        }),
                    )
                    .await?;
                *version
            }
            None => {
                self.conn
                    .notify(
                        "textDocument/didOpen",
                        json!({"textDocument": {"uri": uri, "languageId": language, "version": 1, "text": text}}),
                    )
                    .await?;
                documents.insert(uri.clone(), (1, text.clone()));
                1
            }
        };
        Ok(Synced { uri, version, text })
    }

    /// 書いた（保存した）と伝えます（サーバーが受けるときだけ。真なら送った）。書くツールはファイルに書くので、エディタ
    /// で保存したのと同じく知らせる（保存のたびに型を確かめるサーバーは、これが無いと誤りを出さない）。文書は didSave に
    /// 触れていないので、LSP の決まり（`textDocumentSync.save`）に従って決めた。
    async fn saved(&self, synced: &Synced) -> Result<bool, String> {
        let include_text = *Conn::lock(&self.save);
        let Some(include_text) = include_text else {
            return Ok(false);
        };
        let mut params = json!({"textDocument": {"uri": synced.uri}});
        if include_text {
            params["text"] = Value::String(synced.text.clone());
        }
        self.conn.notify("textDocument/didSave", params).await?;
        Ok(true)
    }
}

/// tanacode-ex が受け付ける物（定義・参照・型・シンボル・実装・呼び出しの流れと、診断）。
fn client_capabilities() -> Value {
    json!({
        "general": {"positionEncodings": ["utf-16"]},
        "workspace": {"configuration": true, "workspaceFolders": true, "symbol": {}},
        "textDocument": {
            "synchronization": {"didSave": true, "dynamicRegistration": false},
            "definition": {"linkSupport": true},
            "implementation": {"linkSupport": true},
            "references": {},
            "hover": {"contentFormat": ["markdown", "plaintext"]},
            "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
            "callHierarchy": {},
            "publishDiagnostics": {"relatedInformation": false},
        },
    })
}

// ---- 全体を受け持つ物 ----

/// アプリの言語サーバーを全部受け持ちます（作業フォルダとサーバーごとに 1 つ）。
pub(crate) struct LspManager {
    servers: StdMutex<HashMap<(PathBuf, String, String), Arc<Server>>>,
    /// 止めると決めて一覧から外し、止めている途中のサーバー（閉じるときに `kill_all` が届く）。
    stopping: StdMutex<Vec<Arc<Server>>>,
    /// 起こす物の場所・指紋と、判定の許し（同じファイルを読み直さない・ログインシェルを起こし直さない。サーバーと
    /// 分け合う）。
    programs: Arc<Programs>,
    launch: Launch,
}

impl LspManager {
    fn with_launch(launch: Launch, lookup: Lookup) -> Self {
        Self {
            servers: StdMutex::new(HashMap::new()),
            stopping: StdMutex::new(Vec::new()),
            programs: Programs::new(lookup),
            launch,
        }
    }

    /// 作業フォルダ `workspace` で、設定 `config` のサーバーを起こしてよいか（リポジトリから来た物は、判定が許したときと
    /// 起こす物の中身が同じときだけ。ほかはいつも）。指紋は呼ぶたびに確かめる（起こし直しの前にも、ここを通る。様子の
    /// 変わらないファイルは読み直さない）。
    ///
    /// 指紋が分からない（中を数え切れないフォルダを渡す・読めない）物は、許しを覚えない代わりに、確かめて起こした
    /// プロセスが動いている間だけ通す（[`LspManager::is_live`]）。落ちて起こし直すときは、また判定に回る。
    pub(crate) async fn admitted(&self, workspace: &Path, config: &ServerConfig) -> bool {
        if !config.from_repository {
            return true;
        }
        // 本体が見つからない（実行できない）ときは使わない（`lsp` ツールの頼みと同じ。入れ直したあとに、また確かめる）。
        if self.programs.locate(config, workspace).await.is_err() {
            return false;
        }
        match self.programs.fingerprint(config, workspace).await {
            Some(print) => self.programs.knows(workspace, config, &print),
            None => self.is_live(workspace, config),
        }
    }

    /// 作業フォルダ `workspace` の、設定 `config` のサーバーのプロセスが動いているか（[`Server::is_live`]。一覧に無い・
    /// 設定が変わった物は動いていないとみなす。作らない）。
    fn is_live(&self, workspace: &Path, config: &ServerConfig) -> bool {
        let key = (
            workspace.to_owned(),
            config.plugin.clone(),
            config.name.clone(),
        );
        Conn::lock(&self.servers)
            .get(&key)
            .is_some_and(|server| server.config == *config && server.is_live())
    }

    /// アプリで 1 つの物（エージェントと子が分け合う）。
    pub(crate) fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<LspManager>> = OnceLock::new();
        SHARED
            .get_or_init(|| Arc::new(Self::with_launch(launch_process(), login_lookup())))
            .clone()
    }

    /// 偽のサーバーを起こす物（テスト。ログインシェルは偽の [`test_lookup`]）。
    #[cfg(test)]
    fn for_test(launch: Launch) -> Arc<Self> {
        Self::for_test_with(launch, test_lookup())
    }

    /// 起こす物とログインシェルの代わりを決めた物（テスト）。
    #[cfg(test)]
    fn for_test_with(launch: Launch, lookup: Lookup) -> Arc<Self> {
        Arc::new(Self::with_launch(launch, lookup))
    }

    /// 起こさないサーバーの物（画面のテスト。起こそうとするとエラー）。
    #[cfg(test)]
    pub(crate) fn never_launching() -> Arc<Self> {
        Self::for_test(Arc::new(|_, _, _| {
            Box::pin(async { Err("not launched in tests".to_owned()) })
        }))
    }

    /// 作業フォルダ `workspace` に、まだ起こしていないサーバーを 1 つ入れます（画面のテスト）。
    #[cfg(test)]
    pub(crate) fn add_idle_for_test(&self, workspace: &Path) {
        let config = parse_server(
            "test",
            "test@market",
            &json!({"command": "test-ls", "extensionToLanguage": {".x": "x"}}),
            &[],
            &[],
        )
        .expect("試しの設定");
        let key = (
            workspace.to_owned(),
            config.plugin.clone(),
            config.name.clone(),
        );
        let server = Server::new(
            config,
            workspace.to_owned(),
            self.launch.clone(),
            self.programs.clone(),
        );
        Conn::lock(&self.servers).insert(key, server);
    }

    /// 作業フォルダ `workspace` の、設定 `config` のサーバー（設定が変わっていれば作り直す）。
    async fn server(&self, workspace: &Path, config: &ServerConfig) -> Arc<Server> {
        let key = (
            workspace.to_owned(),
            config.plugin.clone(),
            config.name.clone(),
        );
        let (server, stale) = {
            let mut servers = Conn::lock(&self.servers);
            if let Some(server) = servers.get(&key).filter(|server| server.config == *config) {
                return server.clone();
            }
            let server = Server::new(
                config.clone(),
                workspace.to_owned(),
                self.launch.clone(),
                self.programs.clone(),
            );
            let stale = servers.insert(key, server.clone());
            (server, stale)
        };
        // 設定が変わった（プラグインを直した・入れ直した）。前のサーバーを止める。
        if let Some(stale) = stale {
            stale.shutdown().await;
        }
        server
    }

    /// 起こしたサーバーがあるか（まだ起こしていない物・止めている途中の物も数える）。
    pub(crate) fn has_servers(&self) -> bool {
        !Conn::lock(&self.servers).is_empty() || !Conn::lock(&self.stopping).is_empty()
    }

    /// 動いているサーバーのプロセスを、待たずに消します（閉じるときに、止まるのを待ち切れなかった物）。
    /// 起きている途中の物と、止めている途中の物も消す。
    pub(crate) fn kill_all(&self) {
        let servers: Vec<Arc<Server>> = Conn::lock(&self.servers)
            .values()
            .chain(Conn::lock(&self.stopping).iter())
            .cloned()
            .collect();
        for server in servers {
            server.retired.store(true, Ordering::Relaxed);
            server.kill_now();
        }
    }

    /// 全部のサーバーを止めます（アプリを閉じるとき）。
    pub(crate) async fn shutdown_all(&self) {
        let retired = self.retire_where(|_| true);
        self.stop_servers(retired).await;
    }

    /// 作業フォルダ `workspace` のサーバーを止めます（その作業フォルダを使うエージェントがいなくなった: アーカイブ・
    /// worktree の片付け・自分の worktree で動いた子の終わり）。
    pub(crate) async fn shutdown_workspace(&self, workspace: &Path) {
        let retired = self.retire_workspace(workspace);
        self.stop_servers(retired).await;
    }

    /// 作業フォルダ `workspace` のサーバーを、すぐ一覧から外して止める印を付けます（止めるのは [`Self::stop_servers`]。
    /// 画面は印を付けてから裏で止める）。
    pub(crate) fn retire_workspace(&self, workspace: &Path) -> Vec<Arc<Server>> {
        // 指紋の覚えも外す（判定の許し `admitted` は残す。外すと、戻したときにまた判定に回り、人に聞くことがある）。
        self.programs.prints.forget(workspace);
        self.retire_where(|folder| folder == workspace)
    }

    /// 作業フォルダが `chosen` に当たるサーバーを一覧から外し、止める印を付けます（止める間に頼まれても、その物は
    /// もう起こさない。新しい頼みは新しいサーバーを作る）。止め終えるまでは `stopping` に持つ。
    fn retire_where(&self, chosen: impl Fn(&Path) -> bool) -> Vec<Arc<Server>> {
        let mut retired = Vec::new();
        Conn::lock(&self.servers).retain(|(folder, _, _), server| {
            if chosen(folder) {
                server.retired.store(true, Ordering::Relaxed);
                retired.push(server.clone());
                false
            } else {
                true
            }
        });
        Conn::lock(&self.stopping).extend(retired.iter().cloned());
        retired
    }

    /// 印を付けたサーバーを止めます。
    pub(crate) async fn stop_servers(&self, servers: Vec<Arc<Server>>) {
        futures_util::future::join_all(servers.iter().map(|server| server.shutdown())).await;
        Conn::lock(&self.stopping)
            .retain(|kept| !servers.iter().any(|stopped| Arc::ptr_eq(stopped, kept)));
    }

    /// 作業フォルダ `workspace` のサーバーを持っているか（テストと、片付けで止めるかを決める所）。
    pub(crate) fn serves(&self, workspace: &Path) -> bool {
        Conn::lock(&self.servers)
            .keys()
            .any(|(folder, _, _)| folder == workspace)
    }
}

/// 作業フォルダを使い終えたら（落としたら）、その作業フォルダの言語サーバーを止める印（自分の worktree で動く
/// ワークフローの子。子の future が途中で捨てられても止める）。一覧からはすぐ外し、止めるのは裏の仕事。
pub(crate) struct WorkspaceLease {
    manager: Arc<LspManager>,
    workspace: PathBuf,
}

impl WorkspaceLease {
    pub(crate) fn new(manager: Arc<LspManager>, workspace: PathBuf) -> Self {
        Self { manager, workspace }
    }
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        let retired = self.manager.retire_workspace(&self.workspace);
        if retired.is_empty() {
            return;
        }
        let manager = self.manager.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move { manager.stop_servers(retired).await });
            }
            // 実行器の外で落とした（アプリを閉じる途中など）。待たずに消す（印は付けてある）。
            Err(_) => {
                for server in &retired {
                    server.kill_now();
                }
                Conn::lock(&manager.stopping)
                    .retain(|kept| !retired.iter().any(|stopped| Arc::ptr_eq(stopped, kept)));
            }
        }
    }
}

// ---- ツール ----

/// `lsp` ツールでできること（Claude Code の LSP tool behavior と同じ並び）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    GoToDefinition,
    FindReferences,
    Hover,
    DocumentSymbol,
    WorkspaceSymbol,
    GoToImplementation,
    PrepareCallHierarchy,
    IncomingCalls,
    OutgoingCalls,
}

impl Operation {
    /// ツールの引数の字（Claude Code の LSP ツールと同じ名前）。
    const ALL: [(&'static str, Self); 9] = [
        ("goToDefinition", Self::GoToDefinition),
        ("findReferences", Self::FindReferences),
        ("hover", Self::Hover),
        ("documentSymbol", Self::DocumentSymbol),
        ("workspaceSymbol", Self::WorkspaceSymbol),
        ("goToImplementation", Self::GoToImplementation),
        ("prepareCallHierarchy", Self::PrepareCallHierarchy),
        ("incomingCalls", Self::IncomingCalls),
        ("outgoingCalls", Self::OutgoingCalls),
    ];

    fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(name, _)| *name == text)
            .map(|(_, operation)| *operation)
    }

    /// 場所（行と列）が要るか。
    fn needs_position(self) -> bool {
        !matches!(self, Self::DocumentSymbol | Self::WorkspaceSymbol)
    }
}

/// ツールの定義（言語サーバーを入れてあるときだけ渡す）。
pub(crate) fn definition() -> Value {
    let operations: Vec<&str> = Operation::ALL.iter().map(|(name, _)| *name).collect();
    json!({
        "type": "function",
        "function": {
            "name": TOOL,
            "description": "Code intelligence from the language servers of installed plugins (read-only). Jump to a symbol's definition, find all references, get type information at a position (hover), list the symbols in a file, search for a symbol by name across the workspace, find implementations, and trace call hierarchies (prepareCallHierarchy, then incomingCalls or outgoingCalls). Lines and characters are 1-based. Prefer this over text search when you need the definition or the references of a symbol.",
            "parameters": {
                "type": "object",
                "properties": {
                    "operation": {"type": "string", "enum": operations},
                    "path": {"type": "string", "description": "The file, relative to the workspace or absolute. For workspaceSymbol, any file of the language (it picks the server)."},
                    "line": {"type": "integer", "description": "1-based line of the symbol (not used by documentSymbol and workspaceSymbol)."},
                    "character": {"type": "integer", "description": "1-based character of the symbol in the line (not used by documentSymbol and workspaceSymbol)."},
                    "query": {"type": "string", "description": "workspaceSymbol only: the symbol name to search for."},
                },
                "required": ["operation", "path"],
            },
        },
    })
}

/// このエージェントに `lsp` ツールを渡すか（入れたプラグインに言語サーバーがあるときだけ。文書の「keeps the tool
/// inactive until you install a code intelligence plugin」）。
pub(crate) fn offered(roots: &crate::skills::Roots) -> bool {
    !servers(roots).0.is_empty()
}

/// ツールの読める場所の中の、すでにあるファイルを確かめます。
fn readable_file(
    roots: &crate::skills::Roots,
    input: &str,
) -> Result<PathBuf, crate::tools::FileRefusal> {
    let mut folders = vec![roots.workspace.clone()];
    folders.extend(roots.added.iter().cloned());
    crate::tools::existing_file_in(&folders, input)
}

/// `lsp` ツールの答え（結果と、作業フォルダの外として断ったファイル。外のファイルは画面に知らせる）。
pub(crate) struct Answer {
    pub result: ToolResult,
    pub outside: Option<PathBuf>,
}

impl From<ToolResult> for Answer {
    fn from(result: ToolResult) -> Self {
        Self {
            result,
            outside: None,
        }
    }
}

/// `lsp` ツールを動かします。リポジトリから来たサーバーを作業フォルダで初めて起こすときは、`gate` で 1 回だけ確かめます。
pub(crate) async fn call(
    manager: &LspManager,
    roots: &crate::skills::Roots,
    args: &Value,
    gate: &dyn StartGate,
) -> Answer {
    let Some(operation) = args["operation"].as_str().and_then(Operation::parse) else {
        return ToolResult::error(format!(
            "Unknown operation. Use one of: {}.",
            Operation::ALL
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        ))
        .into();
    };
    let Some(input) = args["path"].as_str().filter(|path| !path.trim().is_empty()) else {
        return ToolResult::error("Give the path of a file.").into();
    };
    let path = match readable_file(roots, input) {
        Ok(path) => path,
        Err(refusal) => {
            return Answer {
                result: ToolResult::error(refusal.message),
                outside: refusal.outside,
            };
        }
    };
    answer(manager, roots, args, (operation, &path), gate)
        .await
        .into()
}

/// `lsp` ツールの中身（読めると確かめたファイル `path` について聞く）。
async fn answer(
    manager: &LspManager,
    roots: &crate::skills::Roots,
    args: &Value,
    (operation, path): (Operation, &Path),
    gate: &dyn StartGate,
) -> ToolResult {
    let path = path.to_owned();
    let position = match (args["line"].as_u64(), args["character"].as_u64()) {
        (Some(line), Some(character)) if line > 0 && character > 0 => {
            Some(json!({"line": line - 1, "character": character - 1}))
        }
        _ => None,
    };
    if operation.needs_position() && position.is_none() {
        return ToolResult::error("Give the 1-based line and character of the symbol.");
    }
    let (configs, _) = servers(roots);
    let Some(config) = config_for(&configs, &path) else {
        return ToolResult::error(format!(
            "No language server of an installed plugin handles {}.",
            shown(&roots.workspace, &path)
        ));
    };
    let Some(language) = config.language_of(&path).map(str::to_owned) else {
        return ToolResult::error("No language server handles this file.");
    };
    // リポジトリから来たサーバーは、この作業フォルダで初めて起こす前に 1 回だけ判定に回す。
    // 起こす物の中身が許したときと変わった（エージェントがプラグインの `bin/` や、引数で渡すスクリプトを書き換えたなど）・
    // 読めないときも、また回す。頼みのたびに確かめるので、落ちたあとの起こし直しの前にも確かめる。
    // 指紋が分からない（中を数え切れないフォルダを渡す・読めない）物は許しを覚えず、判定に回して、許されたらその 1 回だけ
    // 起こす。起こしたプロセスが動いている間の頼みは判定に回さない（落ちて起こし直すときは、また回す）。
    let programs = &manager.programs;
    if config.from_repository {
        // 本体が見つからなければ、判定に聞かずに起こせなかったわけを返す（入れたあとの頼みで、また探す）。
        if let Err(reason) = programs.locate(config, &roots.workspace).await {
            return ToolResult::error(reason);
        }
        let print = programs.fingerprint(config, &roots.workspace).await;
        let known = match &print {
            Some(print) => programs.knows(&roots.workspace, config, print),
            None => manager.is_live(&roots.workspace, config),
        };
        if !known {
            match gate.admit(config).await {
                Ok(()) => {}
                Err(GateRefusal::Refused(why)) => {
                    return ToolResult::error(format!(
                        "LSP server {} was not started: {why}",
                        config.name
                    ));
                }
                Err(GateRefusal::Waiting(text)) => return ToolResult::error(text),
            }
            // 判定に聞いている間に本体が変わっていたら、許した物と違うので起こさない（次の頼みで、また判定に回す）。
            let now = programs.fingerprint(config, &roots.workspace).await;
            match (print, now) {
                (Some(print), Some(now)) if print == now => {
                    programs.admit(&roots.workspace, config, print);
                }
                (None, None) => programs.pass_once(&roots.workspace, config),
                _ => {
                    return ToolResult::error(format!(
                        "LSP server {} was not started: its program changed or could not be read while it was being checked. Call this tool again to have it checked again.",
                        config.name
                    ));
                }
            }
        }
    }
    let server = manager.server(&roots.workspace, config).await;
    let ready = server.ready(config.request_timeout, true).await;
    // 起こさずに済んだ（もう動いていた）ときの 1 回だけの通しは残さない（あとで判定を通らずに使われないように）。
    programs.take_pass(&roots.workspace, config);
    let running = match ready {
        Ok(running) => running,
        Err(message) => return ToolResult::error(message),
    };
    let uri = match running.sync(&path, &language).await {
        Ok(synced) => synced.uri,
        Err(message) => return ToolResult::error(message),
    };
    let timeout = config.request_timeout;
    let at =
        json!({"textDocument": {"uri": uri}, "position": position.clone().unwrap_or(Value::Null)});
    let request = |method: &'static str, params: Value| {
        let conn = running.conn.clone();
        async move { conn.request(method, params, timeout).await }
    };
    let answer = match operation {
        Operation::GoToDefinition => request("textDocument/definition", at)
            .await
            .map(|result| locations_text(&roots.workspace, &result, "definition")),
        Operation::GoToImplementation => request("textDocument/implementation", at)
            .await
            .map(|result| locations_text(&roots.workspace, &result, "implementation")),
        Operation::FindReferences => {
            let mut params = at;
            params["context"] = json!({"includeDeclaration": true});
            request("textDocument/references", params)
                .await
                .map(|result| locations_text(&roots.workspace, &result, "reference"))
        }
        Operation::Hover => request("textDocument/hover", at)
            .await
            .map(|result| hover_text(&result)),
        Operation::DocumentSymbol => request(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        )
        .await
        .map(|result| document_symbols_text(&roots.workspace, &result)),
        Operation::WorkspaceSymbol => {
            let query = args["query"].as_str().unwrap_or_default();
            request("workspace/symbol", json!({"query": query}))
                .await
                .map(|result| workspace_symbols_text(&roots.workspace, &result))
        }
        Operation::PrepareCallHierarchy => request("textDocument/prepareCallHierarchy", at)
            .await
            .map(|result| call_items_text(&roots.workspace, &result)),
        Operation::IncomingCalls | Operation::OutgoingCalls => {
            match request("textDocument/prepareCallHierarchy", at).await {
                Ok(items) => match items.as_array().and_then(|items| items.first()).cloned() {
                    None => Ok("No symbol for a call hierarchy at that position.".to_owned()),
                    Some(item) => {
                        let direction = if operation == Operation::IncomingCalls {
                            CallDirection::Incoming
                        } else {
                            CallDirection::Outgoing
                        };
                        request(direction.method(), json!({"item": item}))
                            .await
                            .map(|result| calls_text(&roots.workspace, &result, direction))
                    }
                },
                Err(error) => Err(error),
            }
        }
    };
    match answer {
        Ok(text) => ToolResult::ok(text),
        Err(message) => ToolResult::error(format!("LSP server {}: {message}", config.name)),
    }
}

/// 書いたファイル `path` の、新しい診断（書く前に無かった物）を、ツールの結果に添える字にします。そのファイルを
/// 受け持つサーバーが無い・`diagnostics: false`・起こせない・時間内に届かないときは `None`（Claude Code の「Found N
/// new diagnostic issues」に合わせた形）。
///
/// 「書く前」は、サーバーがそのファイルについて前に送った診断です。まだ開いていなかった（前の診断が無い）ファイルは、
/// 届いた診断を全部新しいとみなします。文書は「after Claude edits or writes files the server handles, Claude receives
/// the errors and warnings the server reports」とだけ書き、書く前の物の取り方を決めていないので、モデルがまだ見て
/// いない物は全部渡す（減らさない）形にしました。書く前の中身を開いてから書く形は、書くツールの前にサーバーを
/// 待たせることになるので採らない。
///
/// サーバーが起きている途中なら、[`DIAGNOSTICS_START_WAIT`] だけ待ちます（書くツールを長く止めない）。
pub(crate) async fn diagnostics_after_write(
    manager: &LspManager,
    roots: &crate::skills::Roots,
    path: &Path,
) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let (configs, _) = servers(roots);
    let config = config_for(&configs, &path)?;
    // リポジトリから来たサーバーは、判定が起こしてよいとしたあと（`lsp` ツールで初めて起こすとき）だけ使う。書くツールの
    // 途中で確認のカードを出さないため。
    // 本体の中身が許したときと変わっていたら使わない（`lsp` ツールで、また判定に回す）。
    if !config.diagnostics || !manager.admitted(&roots.workspace, config).await {
        return None;
    }
    let language = config.language_of(&path)?.to_owned();
    let server = manager.server(&roots.workspace, config).await;
    let running = server
        .ready(config.request_timeout.min(DIAGNOSTICS_START_WAIT), false)
        .await
        .ok()?;
    let uri = file_uri(&path);
    let before = running
        .conn
        .diagnostics_of(&uri)
        .map(|published| published.items)
        .unwrap_or_default();
    // 送る前の番号。これより後に届いた、このファイルの、送った版の診断だけを待つ（ほかのファイル・古い版では起きない）。
    let after = *running.conn.published.borrow();
    let synced = running.sync(&path, &language).await.ok()?;
    running.saved(&synced).await.ok()?;
    let mut latest = running
        .conn
        .wait_diagnostics(&uri, after, synced.version, DIAGNOSTICS_WAIT)
        .await?;
    // 続きの診断（サーバーは空の物を先に送ることがある）も少し待つ。
    while let Some(next) = running
        .conn
        .wait_diagnostics(&uri, latest.seq, synced.version, DIAGNOSTICS_SETTLE)
        .await
    {
        latest = next;
    }
    let fresh: Vec<&Value> = latest
        .items
        .iter()
        .filter(|diagnostic| !before.iter().any(|old| same_diagnostic(old, diagnostic)))
        .collect();
    if fresh.is_empty() {
        return None;
    }
    let file = shown(&roots.workspace, &path);
    let mut text = format!(
        "\n\n[Found {} new diagnostic issue{} in {file} from the language server {}:]",
        fresh.len(),
        if fresh.len() == 1 { "" } else { "s" },
        config.name
    );
    for diagnostic in fresh.iter().take(MAX_DIAGNOSTICS) {
        text.push('\n');
        text.push_str(&diagnostic_line(&file, diagnostic));
    }
    if fresh.len() > MAX_DIAGNOSTICS {
        text.push_str(&format!("\n… {} more", fresh.len() - MAX_DIAGNOSTICS));
    }
    Some(text)
}

/// 同じ診断か（行がずれても同じ物は同じとみなす: 字と重さと出どころで比べる）。
fn same_diagnostic(old: &Value, new: &Value) -> bool {
    old["message"] == new["message"]
        && old["severity"] == new["severity"]
        && old["source"] == new["source"]
}

/// 診断の重さ（LSP の DiagnosticSeverity。1 から 4）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Severity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl Severity {
    fn of(value: &Value) -> Option<Self> {
        [Self::Error, Self::Warning, Self::Information, Self::Hint]
            .into_iter()
            .find(|severity| Some(*severity as u64) == value.as_u64())
    }

    fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Information => "info",
            Self::Hint => "hint",
        }
    }
}

/// 診断 1 つの行（`path:行:列 重さ: 字 (出どころ)`）。
fn diagnostic_line(file: &str, diagnostic: &Value) -> String {
    let start = &diagnostic["range"]["start"];
    let severity = Severity::of(&diagnostic["severity"]).map_or("issue", Severity::label);
    let source = diagnostic["source"]
        .as_str()
        .map(|source| format!(" ({source})"))
        .unwrap_or_default();
    format!(
        "{file}:{}:{} {severity}: {}{source}",
        start["line"].as_u64().unwrap_or(0) + 1,
        start["character"].as_u64().unwrap_or(0) + 1,
        diagnostic["message"].as_str().unwrap_or_default().trim()
    )
}

// ---- 答えの字 ----

/// 見せるパス（作業フォルダの中なら作業フォルダから）。
fn shown(workspace: &Path, path: &Path) -> String {
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_owned());
    path.strip_prefix(&workspace)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// `file://` の URI（パスの字を百分率の形にする）。
pub(crate) fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut uri = String::from("file://");
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// `file://` の URI をパスに戻します（ほかの URI は字のまま）。
fn uri_path(uri: &str) -> PathBuf {
    let Some(rest) = uri.strip_prefix("file://") else {
        return PathBuf::from(uri);
    };
    let bytes = rest.as_bytes();
    let hex = |byte: u8| (byte as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push((high * 16 + low) as u8);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

/// 範囲の始まり（1 から数える行と列）の字。
fn place(workspace: &Path, uri: &str, range: &Value) -> String {
    let start = &range["start"];
    format!(
        "{}:{}:{}",
        shown(workspace, &uri_path(uri)),
        start["line"].as_u64().unwrap_or(0) + 1,
        start["character"].as_u64().unwrap_or(0) + 1
    )
}

/// 場所の並び（Location・LocationLink・1 つだけの Location）の字。
fn locations_text(workspace: &Path, result: &Value, what: &str) -> String {
    let items: Vec<Value> = match result {
        Value::Array(items) => items.clone(),
        Value::Null => Vec::new(),
        single => vec![single.clone()],
    };
    let places: Vec<String> = items
        .iter()
        .filter_map(|item| {
            let uri = item["uri"]
                .as_str()
                .or_else(|| item["targetUri"].as_str())?;
            let range = item
                .get("range")
                .or_else(|| item.get("targetSelectionRange"))
                .or_else(|| item.get("targetRange"))?;
            Some(place(workspace, uri, range))
        })
        .collect();
    if places.is_empty() {
        return format!("No {what} found.");
    }
    let mut text = format!(
        "{} {what}{}:",
        places.len(),
        if places.len() == 1 { "" } else { "s" }
    );
    for place in places.iter().take(MAX_RESULTS) {
        text.push_str("\n- ");
        text.push_str(place);
    }
    if places.len() > MAX_RESULTS {
        text.push_str(&format!("\n… {} more", places.len() - MAX_RESULTS));
    }
    text
}

/// hover の中身の字（MarkupContent・MarkedString・その並び）。
fn hover_text(result: &Value) -> String {
    fn part(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Object(_) => value["value"].as_str().unwrap_or_default().to_owned(),
            Value::Array(items) => items.iter().map(part).collect::<Vec<_>>().join("\n\n"),
            _ => String::new(),
        }
    }
    let text = part(&result["contents"]);
    if text.trim().is_empty() {
        "No type information at that position.".to_owned()
    } else {
        text.trim().to_owned()
    }
}

/// シンボルの種類の名前（LSP の SymbolKind。1 から）。
const SYMBOL_KINDS: [&str; 26] = [
    "File",
    "Module",
    "Namespace",
    "Package",
    "Class",
    "Method",
    "Property",
    "Field",
    "Constructor",
    "Enum",
    "Interface",
    "Function",
    "Variable",
    "Constant",
    "String",
    "Number",
    "Boolean",
    "Array",
    "Object",
    "Key",
    "Null",
    "EnumMember",
    "Struct",
    "Event",
    "Operator",
    "TypeParameter",
];

fn kind_name(kind: &Value) -> &'static str {
    kind.as_u64()
        .and_then(|kind| usize::try_from(kind).ok())
        .and_then(|kind| SYMBOL_KINDS.get(kind.checked_sub(1)?))
        .copied()
        .unwrap_or("Symbol")
}

/// ファイルのシンボル（DocumentSymbol の木か、SymbolInformation の並び）の字。
fn document_symbols_text(workspace: &Path, result: &Value) -> String {
    fn walk(symbols: &[Value], depth: usize, lines: &mut Vec<String>) {
        for symbol in symbols {
            let line = symbol["selectionRange"]["start"]["line"]
                .as_u64()
                .or_else(|| symbol["range"]["start"]["line"].as_u64())
                .unwrap_or(0)
                + 1;
            lines.push(format!(
                "{}{} {} (line {line})",
                "  ".repeat(depth),
                kind_name(&symbol["kind"]),
                symbol["name"].as_str().unwrap_or_default()
            ));
            if let Some(children) = symbol["children"].as_array() {
                walk(children, depth + 1, lines);
            }
        }
    }
    let Some(symbols) = result.as_array().filter(|symbols| !symbols.is_empty()) else {
        return "No symbols in this file.".to_owned();
    };
    if symbols[0].get("location").is_some() {
        return workspace_symbols_text(workspace, result);
    }
    let mut lines = Vec::new();
    walk(symbols, 0, &mut lines);
    lines.truncate(MAX_RESULTS * 2);
    lines.join("\n")
}

/// ワークスペースのシンボル（SymbolInformation・WorkspaceSymbol）の字。
fn workspace_symbols_text(workspace: &Path, result: &Value) -> String {
    let Some(symbols) = result.as_array().filter(|symbols| !symbols.is_empty()) else {
        return "No symbols found.".to_owned();
    };
    let mut lines: Vec<String> = symbols
        .iter()
        .take(MAX_RESULTS)
        .map(|symbol| {
            let location = &symbol["location"];
            let at = match location["uri"].as_str() {
                Some(uri) if location.get("range").is_some() => {
                    place(workspace, uri, &location["range"])
                }
                Some(uri) => shown(workspace, &uri_path(uri)),
                None => String::new(),
            };
            let container = symbol["containerName"]
                .as_str()
                .filter(|name| !name.is_empty())
                .map(|name| format!(" in {name}"))
                .unwrap_or_default();
            format!(
                "{} {}{container} — {at}",
                kind_name(&symbol["kind"]),
                symbol["name"].as_str().unwrap_or_default()
            )
        })
        .collect();
    if symbols.len() > MAX_RESULTS {
        lines.push(format!("… {} more", symbols.len() - MAX_RESULTS));
    }
    lines.join("\n")
}

/// 呼び出しの流れの項目（CallHierarchyItem）の字。
fn call_item_text(workspace: &Path, item: &Value) -> String {
    let at = item["uri"]
        .as_str()
        .map(|uri| place(workspace, uri, &item["selectionRange"]))
        .unwrap_or_default();
    format!(
        "{} {} — {at}",
        kind_name(&item["kind"]),
        item["name"].as_str().unwrap_or_default()
    )
}

fn call_items_text(workspace: &Path, result: &Value) -> String {
    let Some(items) = result.as_array().filter(|items| !items.is_empty()) else {
        return "No symbol for a call hierarchy at that position.".to_owned();
    };
    items
        .iter()
        .map(|item| call_item_text(workspace, item))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 呼んでいる・呼ばれている物（`key` は `from` か `to`）の字。
/// 呼び出しの流れの向き。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallDirection {
    /// 呼んでいる物（`callHierarchy/incomingCalls`）。
    Incoming,
    /// 呼ばれている物（`callHierarchy/outgoingCalls`）。
    Outgoing,
}

impl CallDirection {
    fn method(self) -> &'static str {
        match self {
            Self::Incoming => "callHierarchy/incomingCalls",
            Self::Outgoing => "callHierarchy/outgoingCalls",
        }
    }

    /// 答えの項目の中で、相手の項目を持つ鍵（LSP の決まり）。
    fn item_key(self) -> &'static str {
        match self {
            Self::Incoming => "from",
            Self::Outgoing => "to",
        }
    }

    fn none_found(self) -> &'static str {
        match self {
            Self::Incoming => "No incoming calls found.",
            Self::Outgoing => "No outgoing calls found.",
        }
    }
}

fn calls_text(workspace: &Path, result: &Value, direction: CallDirection) -> String {
    let Some(calls) = result.as_array().filter(|calls| !calls.is_empty()) else {
        return direction.none_found().to_owned();
    };
    let key = direction.item_key();
    let mut lines: Vec<String> = calls
        .iter()
        .take(MAX_RESULTS)
        .map(|call| format!("- {}", call_item_text(workspace, &call[key])))
        .collect();
    if calls.len() > MAX_RESULTS {
        lines.push(format!("… {} more", calls.len() - MAX_RESULTS));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests;
