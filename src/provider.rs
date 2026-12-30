//! Provider のアダプター。
//!
//! API の形式の違い（会話の形・ツールの定義・ストリーミングの形）はこの下のモジュールに閉じ込め、
//! 共通 Runtime には `Message`・`Turn`・`UiEvent` だけを見せます。
//!
//! CLI で動く接続（Claude Code・Codex）は、モデルの応答を 1 回ずつ返すのではなく、自分でエージェントのループを回します。
//! その場合も、ツールの実行と確認は Runtime に戻します（`runs_own_loop`・`run_own_loop`）。

mod antigravity;
mod builtin_tools;
mod claude_code;
mod claude_live;
// 既存の会話の取り込みの読み取り（Claude Code の会話ログ）。
mod claude_transcript;
pub(crate) use claude_transcript::MAX_TRANSCRIPT_BYTES;
mod cli;
pub(crate) use cli::copied_whole;
mod cli_mcp;
pub(crate) use cli_mcp::CliMcpCall;
mod codex;
mod codex_app;
mod codex_mcp;
mod codex_tools;
pub(crate) use codex_mcp::{CodexServer, servers as codex_mcp_servers};
mod gemini;
pub(crate) mod http;
mod local_server;
mod mcp_server;
mod ollama;
mod openai;
mod openai_compat;
mod sse;

use crate::{
    ProviderKind,
    handover::Cause,
    runtime::{Handover, Message, ToolRequest, Turn, UiEvent, UiSender},
    settings::ConnectionProfile,
};
use anyhow::{Context, Result, anyhow};
#[cfg(not(test))]
use keyring::Entry;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[cfg(not(test))]
const KEYCHAIN_SERVICE: &str = "tanacode-ex";

// ---- 既存の会話の取り込み（窓は import.rs と app.rs） ----

/// 取り込める会話の候補（一覧の 1 行）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FoundConversation {
    /// 会話の ID（Claude Code の会話 ID）。二重の取り込みを見分けるのにも使う。
    pub id: String,
    /// 会話の作業フォルダ（取り込んだエージェントの作業フォルダにする）。
    pub cwd: PathBuf,
    pub title: String,
    /// 最後に書かれた時刻（秒）。
    pub updated_at: u64,
    /// 会話ログの場所（`read` に渡す）。
    pub path: PathBuf,
}

/// 写した会話の画面の 1 行。画像は写せないので、取り込めなかったことだけを残します（画面が文言にする）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ImportedRow {
    Entry(crate::store::Entry),
    ImageSkipped,
}

/// 写した会話。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImportedConversation {
    /// モデルに渡す履歴（`Message` の列。会話の正本）。
    pub history: Vec<Message>,
    /// 画面の会話の行。
    pub rows: Vec<ImportedRow>,
    /// 続きの手がかり（次の依頼で、同じ会話を Provider の側で続ける）。
    pub session: crate::runtime::ProviderSession,
    pub cwd: PathBuf,
    /// 会話の題（人が付けた名前 ＞ AI が付けた名前 ＞ 最初の発言）。
    pub title: Option<String>,
    /// 読めずに飛ばした行の数（壊れた行。利用者に知らせる）。
    pub skipped: usize,
    /// 最後の応答のモデル（取り込んだエージェントのモデルにする。書かれていなければ `None`）。
    pub model: Option<String>,
}

/// Claude Code の接続で、モデルを決めていないときのモデルの名前（CLI に `--model` を渡さない）。
pub(crate) fn claude_default_model() -> &'static str {
    claude_code::DEFAULT_MODEL
}

/// 取り込めないわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportError {
    /// 会話ログが大きすぎる（バイト）。
    TooLarge(u64),
    /// 会話ログを読めない（OS の理由）。
    Unreadable(String),
    /// 作業フォルダが書かれていない。
    NoFolder,
    /// 作業フォルダが無い（消えた・動いた）。
    MissingFolder(PathBuf),
}

/// 取り込みの元（Provider の種類ごと）。会話ログの置き場所と形の違いは、ここから先のアダプターに閉じ込めます。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ConversationSource {
    /// Claude Code の会話ログ（`<設定フォルダ>/projects/*/*.jsonl`）。
    ClaudeCode { config_dir: PathBuf },
}

impl ConversationSource {
    /// 種類 `kind` の会話を取り込めるか（今は Claude Code だけ）。tanacode-ex が動かした会話の ID を控えて候補から
    /// 外すのも、取り込める種類の会話だけです（画面とデータベースはこれを呼ぶだけで、種類を自分では見ない）。
    pub(crate) fn importable(kind: ProviderKind) -> bool {
        kind == ProviderKind::Claude
    }

    /// 接続の種類 `kind` の取り込みの元。`config_dir` はその接続の設定フォルダ（Claude Code なら
    /// `claude_settings::Roots::user_dir` で決めた物）。取り込めない種類なら `None`（今は Claude Code だけ）。
    pub(crate) fn of(kind: ProviderKind, config_dir: Option<PathBuf>) -> Option<Self> {
        if !Self::importable(kind) {
            return None;
        }
        match kind {
            ProviderKind::Claude => config_dir.map(|config_dir| Self::ClaudeCode { config_dir }),
            _ => None,
        }
    }

    /// 取り込める会話の候補（新しい順。`known` はもう取り込んだ会話 ID）。ファイルを読むので、画面の糸では呼ばず
    /// `list_in_background` を使います。
    pub(crate) fn list(&self, known: &std::collections::HashSet<String>) -> Vec<FoundConversation> {
        match self {
            Self::ClaudeCode { config_dir } => claude_transcript::list(config_dir, known),
        }
    }

    /// 会話ログ `path` を読み、会話に写します。ファイルを読むので、画面の糸では呼ばず `read_in_background` を使います。
    pub(crate) fn read(&self, path: &Path) -> Result<ImportedConversation, ImportError> {
        match self {
            Self::ClaudeCode { .. } => claude_transcript::read(path),
        }
    }

    /// `list` を裏の糸で行います。
    pub(crate) async fn list_in_background(
        &self,
        known: std::collections::HashSet<String>,
    ) -> Vec<FoundConversation> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || source.list(&known))
            .await
            .unwrap_or_default()
    }

    /// `read` を裏の糸で行います（裏の糸が落ちたら、読めなかったとして返す）。
    pub(crate) async fn read_in_background(
        &self,
        path: PathBuf,
    ) -> Result<ImportedConversation, ImportError> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || source.read(&path))
            .await
            .unwrap_or_else(|error| Err(ImportError::Unreadable(error.to_string())))
    }
}

/// Provider へつなぐための情報。登録した接続（`settings::ConnectionProfile`）から作り、
/// キーはキーチェーンから（接続の ID をアカウントにして）読みます。
#[derive(Clone)]
pub(crate) struct Connection {
    /// 接続の ID（`settings::ConnectionProfile::id`）。
    pub id: String,
    pub kind: ProviderKind,
    pub key: Option<String>,
    /// OpenAI 互換 API の接続先。
    pub base_url: Option<String>,
    /// CLI で動く接続（Claude Code・Codex）の CLI の場所。
    pub cli: Option<PathBuf>,
    /// 各社の側で動くツール（Web 検索・画像の生成）のうち、使うもの。エージェントの設定で入れ切りします。
    pub builtins: Builtins,
    /// エフォート（推論の強さ）。`None` ならモデルの既定のまま（何も送らない）。
    pub effort: Option<String>,
    /// Claude Code の設定フォルダ（`CLAUDE_CONFIG_DIR`）。`None` なら CLI の既定。
    pub claude_dir: Option<PathBuf>,
    /// 使うコンテキストの大きさ（トークン）。依頼を始めるときに決めます（`context_window::resolve`）。
    /// Ollama には `num_ctx` として送ります。ほかの接続先は送りません。
    pub context_window: Option<usize>,
    /// エージェントの設定で手で決めた大きさ。あれば、モデルから読まずにこれをそのまま使います
    /// （アプリの設定の上限もかけません）。
    pub context_fixed: Option<usize>,
    /// Remote Control を使うか（Claude Code の接続だけ。`ConnectionProfile::remote_control`）。立ち上げたままの CLI を
    /// 起こしたら、claude.ai・スマホの Claude アプリにつなぎます。
    pub remote_control: bool,
    /// CLI の側に登録してある MCP サーバーも使うか（Claude Code と Codex の接続だけ。`ConnectionProfile::cli_mcp`）。
    pub cli_mcp: bool,
    /// サーバーを使うときだけ動かす接続の、起動のしかた（OpenAI 互換 API の接続だけ。`local_server`）。
    pub server: Option<local_server::Launch>,
}

/// 各社の側で動くツールの入れ切り。既定はどれも入り（新しく足したものも入りで始まるよう、保存は切ったものだけ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Builtins {
    pub web_search: bool,
    pub image_generation: bool,
}

impl Default for Builtins {
    fn default() -> Self {
        Self {
            web_search: true,
            image_generation: true,
        }
    }
}

impl Builtins {
    /// 切ったものの名前の一覧から作ります（知らない名前は無視）。
    pub(crate) fn from_off(off: &[String]) -> Self {
        let on = |name: &str| !off.iter().any(|item| item == name);
        Self {
            web_search: on(WEB_SEARCH),
            image_generation: on(IMAGE_GENERATION),
        }
    }

    /// 切ったものの名前の一覧（保存する形）。
    pub(crate) fn off(&self) -> Vec<String> {
        [
            (WEB_SEARCH, self.web_search),
            (IMAGE_GENERATION, self.image_generation),
        ]
        .into_iter()
        .filter(|(_, on)| !on)
        .map(|(name, _)| name.to_owned())
        .collect()
    }
}

/// 画面の行と保存に使う、画像の生成の名前。
pub(crate) const IMAGE_GENERATION: &str = "image_generation";

impl Connection {
    /// 登録した接続から作ります。`typed_key` は、まだ保存していない入力欄のキー。
    pub(crate) fn of(profile: &ConnectionProfile, typed_key: Option<&str>) -> Self {
        let typed_key = typed_key
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned);
        let kind = profile.kind;
        Self {
            id: profile.id.clone(),
            kind,
            key: typed_key.or_else(|| kind.accepts_key().then(|| saved_key(&profile.id)).flatten()),
            base_url: (kind == ProviderKind::Compatible)
                .then(|| normalize_base_url(&profile.base_url))
                .flatten(),
            cli: cached_cli(kind),
            builtins: Builtins::default(),
            // エフォートは接続ではなく、モデルと並べて決める（エージェントか既定の設定）。依頼のときに入れる。
            effort: None,
            claude_dir: (kind == ProviderKind::Claude)
                .then(|| claude_dir(&profile.claude_dir).ok().flatten())
                .flatten(),
            context_window: None,
            context_fixed: None,
            remote_control: kind == ProviderKind::Claude && profile.remote_control,
            cli_mcp: kind.uses_cli() && profile.cli_mcp,
            server: local_server::Launch::of(profile),
        }
    }

    /// 種類だけの接続（テスト用）。
    #[cfg(test)]
    pub(crate) fn of_kind(kind: ProviderKind) -> Self {
        Self::of(
            &ConnectionProfile {
                id: kind.id().to_owned(),
                name: kind.label().to_owned(),
                kind,
                base_url: String::new(),
                claude_dir: String::new(),
                color: crate::settings::ProfileColor::default(),
                remote_control: false,
                cli_mcp: false,
                server: Default::default(),
            },
            None,
        )
    }

    fn key(&self) -> Result<&str> {
        self.key
            .as_deref()
            .with_context(|| format!("{} の API キーが未登録です", self.kind.label()))
    }

    fn base_url(&self) -> Result<&str> {
        self.base_url
            .as_deref()
            .context("OpenAI 互換 API の接続先（URL）が未設定です")
    }
}

/// 接続の利用枠の置き場の名前（`usage_limit`）。利用枠があるのは CLI で動く接続（Claude Code・Codex）だけです。
/// 同じ設定フォルダを使う Claude Code の接続どうしと、Codex の接続どうしは、同じアカウントなので同じ名前になります。
pub(crate) fn usage_key(profile: &ConnectionProfile) -> Option<String> {
    match profile.kind {
        ProviderKind::Claude => Some(crate::usage_limit::claude_key(
            claude_dir(&profile.claude_dir).ok().flatten().as_deref(),
        )),
        ProviderKind::Codex => Some(crate::usage_limit::CODEX_KEY.to_owned()),
        _ => None,
    }
}

/// CLI が手元に残した利用枠（Claude Code の `/usage` の控え・Codex のいちばん新しい記録）を読み直します。
/// アプリの外で CLI を使ったあとの値を拾うためのもので、ファイルを読むだけです（CLI を起動したり、サーバーに聞いたりしない）。
pub(crate) fn refresh_usage_limits(profiles: &[ConnectionProfile]) {
    let mut seen = std::collections::HashSet::new();
    for profile in profiles {
        let Some(key) = usage_key(profile) else {
            continue;
        };
        if !seen.insert(key) {
            continue;
        }
        match profile.kind {
            ProviderKind::Claude => crate::usage_limit::refresh_claude(
                claude_dir(&profile.claude_dir).ok().flatten().as_deref(),
            ),
            ProviderKind::Codex => {
                crate::usage_limit::refresh_codex(codex::codex_home().as_deref())
            }
            _ => {}
        }
    }
}

/// 接続の種類ごとに選べるエフォート（推論の強さ）。各社の公式ドキュメントの値で、
/// 弱い順に並べます。どの段階を受け付けるかはモデルごとに違い、受け付けない段階は接続先がエラーで返します。
///
/// - Claude Code: CLI の `--effort`（low・medium・high・xhigh・max）
/// - Codex: 設定の `model_reasoning_effort`（low・medium・high・xhigh・max。`codex debug models` の段階）
/// - OpenAI: Responses API の `reasoning.effort`（none・minimal・low・medium・high・xhigh・max）
/// - Gemini: `generationConfig.thinkingConfig.thinkingLevel`（minimal・low・medium・high）
/// - Ollama: `/api/chat` の `think`（off は false。low・medium・high は gpt-oss などの段階）
/// - OpenAI 互換 API: Chat Completions の `reasoning_effort`（受け付けるかは接続先しだい）
pub(crate) fn efforts(kind: ProviderKind) -> &'static [&'static str] {
    match kind {
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => {
            &["low", "medium", "high", "xhigh", "max"]
        }
        ProviderKind::OpenAI | ProviderKind::Compatible => {
            &["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        }
        ProviderKind::Gemini => &["minimal", "low", "medium", "high"],
        ProviderKind::Ollama => &[OLLAMA_THINK_OFF, "low", "medium", "high"],
    }
}

/// Ollama の、考えさせない（`think: false`）エフォート。
pub(crate) const OLLAMA_THINK_OFF: &str = "off";

/// 保存したエフォートを、その種類で選べるものだけにします（空・知らない値はモデルの既定）。
pub(crate) fn clean_effort(kind: ProviderKind, effort: &str) -> Option<String> {
    let effort = effort.trim();
    efforts(kind).contains(&effort).then(|| effort.to_owned())
}

/// Claude Code の設定フォルダの入力を、絶対パスにします。空なら `None`（CLI の既定）。
/// `~/` で始まるものはホームから。それ以外の相対パスは受け付けません（tanacode と同じ）。
pub(crate) fn claude_dir(input: &str) -> Result<Option<PathBuf>, ()> {
    let raw = input.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let path = match raw.strip_prefix("~/") {
        Some(rest) => PathBuf::from(
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .ok_or(())?,
        )
        .join(rest),
        None => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        return Err(());
    }
    Ok(Some(path.components().collect()))
}

/// 接続先の URL を整えます。空・http(s) でないものは未設定として扱います。
pub(crate) fn normalize_base_url(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches('/');
    (url.starts_with("https://") || url.starts_with("http://")).then(|| url.to_owned())
}

/// `saved_key` と同じ。キーが無いときと、読み取れなかったときを分けます。
#[cfg(not(test))]
pub(crate) fn stored_key(account: &str) -> keyring::Result<Option<String>> {
    match Entry::new(KEYCHAIN_SERVICE, account)?.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    }
}

/// テストで、読み取れないキーとして扱う値。
#[cfg(test)]
pub(crate) const UNREADABLE_KEY: &str = "unreadable";

#[cfg(test)]
pub(crate) fn stored_key(account: &str) -> keyring::Result<Option<String>> {
    match saved_key(account) {
        Some(key) if key == UNREADABLE_KEY => Err(keyring::Error::Invalid(
            "test".to_owned(),
            "unreadable".to_owned(),
        )),
        key => Ok(key),
    }
}

/// キーチェーンに保存した、接続 `account`（接続の ID）の API キー。
#[cfg(not(test))]
pub(crate) fn saved_key(account: &str) -> Option<String> {
    Entry::new(KEYCHAIN_SERVICE, account)
        .ok()?
        .get_password()
        .ok()
}

#[cfg(not(test))]
pub(crate) fn save_key(account: &str, key: &str) -> keyring::Result<()> {
    Entry::new(KEYCHAIN_SERVICE, account)?.set_password(key)
}

#[cfg(not(test))]
pub(crate) fn remove_key(account: &str) -> keyring::Result<()> {
    Entry::new(KEYCHAIN_SERVICE, account)?.delete_credential()
}

// テストでは本物のキーチェーンに触れない。テストの実行ファイルはビルドのたびに変わるので、
// 触れると macOS がそのたびにキーチェーンのパスワードを聞いてくる。代わりにメモリに置く。
#[cfg(test)]
static TEST_KEYS: std::sync::Mutex<std::collections::BTreeMap<String, String>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(test)]
pub(crate) fn saved_key(account: &str) -> Option<String> {
    TEST_KEYS.lock().ok()?.get(account).cloned()
}

/// テスト用のキーチェーンに、この値のキーが残っているか。
#[cfg(test)]
pub(crate) fn key_kept(value: &str) -> bool {
    TEST_KEYS
        .lock()
        .is_ok_and(|keys| keys.values().any(|key| key == value))
}

#[cfg(test)]
pub(crate) fn save_key(account: &str, key: &str) -> keyring::Result<()> {
    if let Ok(mut keys) = TEST_KEYS.lock() {
        keys.insert(account.to_owned(), key.to_owned());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn remove_key(account: &str) -> keyring::Result<()> {
    let removed = TEST_KEYS
        .lock()
        .ok()
        .and_then(|mut keys| keys.remove(account));
    removed.map(|_| ()).ok_or(keyring::Error::NoEntry)
}

/// 接続がいま使えるか。キーの要るものはキーを保存しているとき、互換 API は接続先が正しいとき、
/// CLI で動く接続は CLI が見つかっているとき。Ollama はいつも（手元で動いていれば使える）。
pub(crate) fn ready(profile: &ConnectionProfile) -> bool {
    match profile.kind {
        ProviderKind::Ollama => true,
        ProviderKind::OpenAI | ProviderKind::Gemini => saved_key(&profile.id).is_some(),
        ProviderKind::Compatible => normalize_base_url(&profile.base_url).is_some(),
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => {
            cached_cli(profile.kind).is_some()
        }
    }
}

/// CLI で動く接続の、いま分かっている CLI の場所（ほかの接続は `None`）。
fn cached_cli(kind: ProviderKind) -> Option<PathBuf> {
    match kind {
        ProviderKind::Claude => claude_code::cached_cli(),
        ProviderKind::Codex => codex::cached_cli(),
        ProviderKind::Antigravity => antigravity::cached_cli(),
        _ => None,
    }
}

/// Claude Code の CLI の場所（設定の場所か、探した場所。無ければ `None`）。プラグインを入れる・外す画面が
/// `claude plugin …` を動かすのに使う（`plugin_cli`）。
pub(crate) async fn claude_cli() -> Option<PathBuf> {
    match claude_code::cached_cli() {
        Some(path) => Some(path),
        None => claude_code::detect_cli().await,
    }
}

/// CLI を起動するコマンド。PATH は会話で CLI を起動するときと同じです。
pub(crate) fn cli_command(cli: &Path) -> tokio::process::Command {
    cli::base_command(cli)
}

/// 登録した接続のうち、いま使えるもの（並べた順）。
pub(crate) fn usable() -> Vec<ConnectionProfile> {
    crate::settings::load()
        .connections
        .into_iter()
        .filter(ready)
        .collect()
}

pub(crate) async fn list_models(connection: &Connection) -> Result<Vec<String>> {
    match connection.kind {
        ProviderKind::Ollama => ollama::list_models().await,
        ProviderKind::OpenAI => openai::list_models(connection.key()?).await,
        ProviderKind::Gemini => gemini::list_models(connection.key()?).await,
        ProviderKind::Compatible => {
            openai_compat::list_models(connection.base_url()?, connection.key.as_deref()).await
        }
        ProviderKind::Claude => claude_code::list_models(connection).await,
        ProviderKind::Codex => codex::list_models(connection).await,
        ProviderKind::Antigravity => antigravity::list_models(connection).await,
    }
}

#[cfg(test)]
pub(crate) use local_server::Launch as ServerLaunch;
pub(crate) use local_server::Lease as ServerLease;

/// 接続のサーバーを、使わずにこの分数がたったら止める既定（接続の設定で変えられる）。
pub(crate) const DEFAULT_SERVER_IDLE_MINUTES: u32 = 10;
/// 接続の設定で選べる分数（0 は止めない）。
pub(crate) const SERVER_IDLE_CHOICES: [u32; 6] = [5, DEFAULT_SERVER_IDLE_MINUTES, 30, 60, 120, 0];

/// 依頼の間、接続のサーバーを使えるようにします。起動コマンドのある接続で、つながらなければ起動して受け付けを待ちます
/// （待つ間は `tx` に知らせる）。返した札を持っている間は止めません。起動コマンドの無い接続では何も起動せず、ほかの接続の
/// ために起動したサーバーに向かうときだけ、使っている数に入れます。
pub(crate) async fn serve(connection: &Connection, tx: &UiSender) -> Result<Option<ServerLease>> {
    match &connection.server {
        Some(launch) => {
            local_server::serve(
                launch,
                connection.base_url()?,
                connection.key.as_deref(),
                tx,
            )
            .await
        }
        None => {
            let url = match connection.kind {
                ProviderKind::Compatible => connection.base_url.as_deref(),
                ProviderKind::Ollama => Some(ollama::OLLAMA_URL),
                _ => None,
            };
            Ok(url.and_then(local_server::join))
        }
    }
}

/// 今の接続のすべて（`profiles`）を、サーバーを動かす側に伝えます。アプリが起動したとき（`before` は無し）と、接続 `before`
/// の設定が変わったか消えたあとに呼びます。使わなくなったサーバーを止め、止めるまでの時間を今の設定に合わせます。
pub(crate) fn server_settings_changed(
    before: Option<&ConnectionProfile>,
    profiles: &[ConnectionProfile],
) {
    local_server::settings_changed(before, profiles);
}

/// 画面のモデルの一覧。
#[derive(Debug, PartialEq)]
pub(crate) enum Listed {
    Models(Vec<String>),
    /// 起動コマンドのある接続のサーバーが止まっている（一覧のためには起動しなかった）。
    Asleep,
}

/// 画面に出すモデルの一覧。起動コマンドのある接続のサーバーが止まっているときは、人が読み直しを押したとき（`start`）だけ
/// 起動します（設定を開いただけ・アプリを開いただけでは起動しない）。
pub(crate) async fn list_models_for_screen(connection: &Connection, start: bool) -> Result<Listed> {
    // 待っていることは一覧の側に出すので、会話への知らせは捨てる。
    let (tx, _) = crate::wake::channel();
    let _server = if start {
        serve(connection, &tx).await?
    } else if connection.server.is_some() && !local_server::reachable(connection.base_url()?).await
    {
        return Ok(Listed::Asleep);
    } else {
        None
    };
    list_models(connection).await.map(Listed::Models)
}

/// モデルのコンテキストの大きさを、接続先の API から読みます。読めない接続先・モデルは `None`。
/// Claude Code と Codex は CLI から知らせてもらうので、ここでは読みません（`ContextReport`）。
pub(crate) async fn context_length(connection: &Connection, model: &str) -> Result<Option<usize>> {
    match connection.kind {
        ProviderKind::Ollama => ollama::context_length(model).await,
        ProviderKind::Gemini => gemini::context_length(connection.key()?, model).await,
        ProviderKind::Compatible => {
            openai_compat::context_length(connection.base_url()?, connection.key.as_deref(), model)
                .await
        }
        ProviderKind::OpenAI => Ok(openai::context_length(model)),
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => Ok(None),
    }
}

/// API に聞かずにわかる、モデルの大きさ（OpenAI の表）。画面で、依頼の前に大きさを出すのに使います。
pub(crate) fn known_context_length(kind: ProviderKind, model: &str) -> Option<usize> {
    match kind {
        ProviderKind::OpenAI => openai::context_length(model),
        _ => None,
    }
}

/// CLI が 1 回の依頼のあとに知らせた、コンテキストの大きさと使った量（0 は知らせていない）。
#[derive(Default)]
pub(crate) struct ContextReport {
    pub window: std::sync::atomic::AtomicUsize,
    pub tokens: std::sync::atomic::AtomicUsize,
    /// CLI が知らせた、この依頼のプロンプトのキャッシュの読み書き。知らせていなければ `None`。
    cache: std::sync::Mutex<Option<CacheUsage>>,
}

impl ContextReport {
    pub(crate) fn set_cache(&self, cache: CacheUsage) {
        *self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cache);
    }

    pub(crate) fn cache(&self) -> Option<CacheUsage> {
        *self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 1 回の依頼で、プロンプトのキャッシュから読んだ量（`read`）・キャッシュに書いた量（`created`）・
/// キャッシュを通さずに読んだ量（`input`）。どれもトークン。キャッシュが当たっているかを画面で見せるのに使います。
/// `input` は Anthropic の usage の `input_tokens` で、キャッシュから読んだ分・書いた分を含まない（3 つは重ならない）
/// という前提で、入力の全体を 3 つの和とします。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheUsage {
    pub read: usize,
    pub created: usize,
    pub input: usize,
}

impl CacheUsage {
    /// 入力のうち、キャッシュから読んだ割合（0〜100）。入力が無ければ `None`。
    pub(crate) fn hit_percent(&self) -> Option<usize> {
        let total = self
            .read
            .saturating_add(self.created)
            .saturating_add(self.input);
        (self.read.saturating_mul(100)).checked_div(total)
    }
}

/// CLI で動く接続の、CLI の場所・版・ログインの状態。接続先のパネルに出します。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CliStatus {
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub logged_in: Option<bool>,
    /// CLI が答えたログインの方法（Claude Code は `claude.ai`・`api_key` など、Codex は `chatgpt`・`api_key`・`none`、Antigravity は `google`・`enterprise`・`api_key`・`none`）。
    pub auth_method: Option<String>,
}

/// `dir` は接続の Claude Code の設定フォルダ（`None` なら CLI の既定）。ログインはフォルダごとに分かれます。
/// CLI で動く接続でなければ、何も分からない状態を返します。
pub(crate) async fn cli_status(kind: ProviderKind, dir: Option<&Path>) -> CliStatus {
    match kind {
        ProviderKind::Claude => claude_code::status(dir).await,
        ProviderKind::Codex => codex::status().await,
        ProviderKind::Antigravity => antigravity::status().await,
        _ => CliStatus::default(),
    }
}

/// Claude Code CLI の版の出力だけ（`claude --version`。ログインの状態は聞かない）。版の印を確かめ直すのに使います。
/// CLI が見つからないか、版が読めなければ `None`。
pub(crate) async fn claude_version() -> Option<String> {
    claude_code::version().await
}

/// CLI にログインするコマンド。ターミナルで動かします。
/// Claude Code は接続の設定フォルダを `CLAUDE_CONFIG_DIR` で渡します。
pub(crate) fn login_command(kind: ProviderKind, dir: Option<&Path>) -> Option<String> {
    match kind {
        ProviderKind::Claude => Some(claude_code::login_command(dir)),
        ProviderKind::Codex => Some(codex::login_command()),
        ProviderKind::Antigravity => Some(antigravity::login_command()),
        _ => None,
    }
}

/// 自分でエージェントのループを回す Provider か。
pub(crate) fn runs_own_loop(kind: ProviderKind) -> bool {
    kind.uses_cli()
}

/// 自分でループを回す Provider に、1 回の依頼を任せるための材料。
pub(crate) struct OwnLoop<'a> {
    pub workspace: &'a Path,
    pub system: &'a str,
    pub label: &'a str,
    /// これまでの会話。最後が今回の依頼。Provider が進めた分はここに足されます。
    pub history: &'a mut Vec<Message>,
    /// 今回の依頼に添えた画像。
    pub images: &'a [crate::attachment::Image],
    pub tools: &'a [Value],
    pub tx: &'a UiSender,
    /// ツールの呼び出しを Runtime に渡す口。
    pub requests: tokio::sync::mpsc::Sender<ToolRequest>,
    /// 作業の途中の依頼。親の会話でだけ渡します。途中で渡せない道では、受け口をすぐ手放します。
    pub steers: Option<tokio::sync::mpsc::Receiver<Steer>>,
    /// Provider 側の会話の ID。親の会話でだけ渡し、続きから再開するのに使います。
    pub session: Option<&'a mut Option<String>>,
    /// CLI にコンテキストの大きさと量を聞いて、ここへ書きます。親の会話でだけ渡します。
    pub context: Option<&'a ContextReport>,
    /// 立ち上げたままにする CLI の置き場。親の会話（チャンネルのメンバー・マスター・1 対 1）でだけ渡します。
    /// 無ければ、今までどおり依頼ごとに CLI を起こして閉じます（子エージェント・ワークフローなど）。
    pub live: Option<&'a LiveSlot>,
    /// 依頼とツールの結果が CLI に渡ったかの控え。アダプターが、渡ったと分かった所で知らせます。
    pub handover: &'a Handover,
}

/// 立ち上げたままの CLI を閉じるきっかけ。閉じる所は `close_live` の 1 か所にまとめ、きっかけはここに足します。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseCause {
    /// エージェントをアーカイブした（チャンネルから外した）。
    Archived,
    /// エージェントを消した。
    Deleted,
    /// エージェントの接続を替えた（前の接続の会話は続けられない）。
    ConnectionChanged,
    /// アプリを閉じる（アップデートの区切りで閉じるときも、これ）。
    AppExit,
    /// しばらく使わなかった（`Settings::live_idle_minutes`）。オフラインになり、次の依頼で `--resume` で起こす。
    Idle,
    /// 人が手でオフラインにした。次の依頼で `--resume` で起こす。
    Manual,
    /// 起動の中身（モデル・ツールの一覧・システムプロンプトなど）が変わったので、`--resume` で起こし直す。
    Changed,
    /// CLI が落ちた・やり取りが壊れた。次の依頼で `--resume` で起こし直す。
    Died,
    /// Remote Control のセッションが、ほかの端末・アプリで終えられた（`RemoteEnd::EndedElsewhere`）。オフラインになり、
    /// 次の依頼で起こして新しいセッションへつなぐ。
    RemoteEnded,
}

/// 立ち上げたままの CLI（Provider ごとの中身）。Provider の違いはここと各アダプターに閉じ込めます。
// 置き場に 1 つだけ置き、取り出して動かすだけなので、包まずに持つ（テストの形だけが小さい）。
#[cfg_attr(
    test,
    allow(
        clippy::large_enum_variant,
        reason = "テストだけの小さな形（Test）と比べた大きさの差で、ふだんの形は 1 つだけ"
    )
)]
pub(crate) enum LiveProcess {
    Claude(claude_code::Live),
    /// Codex の app-server。
    Codex(codex_app::Live),
    /// Antigravity の ACP サーバー。
    Antigravity(antigravity::Live),
    /// テストで、置き場に CLI がある形を作る（画面の見回りのテスト）。止めても何もしない。
    /// 本体の型の外に置くには、置き場を Provider の型について一般にする（`LiveSlot<P>` とし、画面・Runtime・各アダプターの
    /// 口をすべて型引数で受ける）大きな作り直しになるので、テストのときだけある形としてここに置く。ふだんの組み立てには無い。
    #[cfg(test)]
    Test,
}

impl LiveProcess {
    /// 止めて、終わるのを待ちます（同じ会話を 2 つの CLI が書かないよう、会話ログを書き終えるまで待つ）。
    /// 標準入力を閉じて `LIVE_CLOSE_WAIT` だけ待ち、終わらなければプロセスグループに SIGTERM、続けて SIGKILL を送ります。
    /// 待つので、画面の糸からは呼ばず、別の糸（`LiveSlot::close_process`）か `spawn_blocking` で呼びます。
    pub(crate) fn shutdown(self) {
        match self {
            Self::Claude(process) => process.shutdown(),
            Self::Codex(process) => process.shutdown(),
            Self::Antigravity(process) => process.shutdown(),
            #[cfg(test)]
            Self::Test => {}
        }
    }
}

/// 立ち上げたままの CLI を止めるとき、標準入力を閉じてから、自分で終わるのを待つ時間（tanacode の `STOP_STEP_MS` と同じ）。
pub(crate) const LIVE_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// 止めている途中の CLI の糸（終わったものは、足すときに取り除く）。
static CLOSING: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

/// CLI を止めている糸を控えます（アダプターが、手放した CLI を待ってから止めるときにも使う）。
pub(crate) fn remember_closing(thread: std::thread::JoinHandle<()>) {
    let mut closing = CLOSING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    closing.retain(|thread| !thread.is_finished());
    closing.push(thread);
}

/// 止めている途中の CLI が、止め終わるのを待ちます（アプリを閉じるとき。どれも同時に止めるので、待つのは
/// `LIVE_CLOSE_WAIT` ほど）。会話ログを書き終えてから、残りのプロセスを止めるため。
pub(crate) fn wait_closing() {
    let closing = std::mem::take(
        &mut *CLOSING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    for thread in closing {
        let _ = thread.join();
    }
}

/// エージェント 1 人の、立ち上げたままの CLI の置き場。画面がエージェントごとに持ち、依頼のたびに Runtime へ渡します。
/// 依頼の間は CLI を取り出して使い、終わったら戻します。人が止めたときは、CLI の中で依頼を止め（`interrupt`）、
/// CLI は立ち上げたままにします。止まらなかったときは手放し（止め）、次の依頼で `--resume` で起こし直します。
#[derive(Clone)]
pub(crate) struct LiveSlot {
    state: std::sync::Arc<std::sync::Mutex<LiveState>>,
    /// 人が止めた回数。依頼の間、アダプターが見張り、増えたら CLI に止める要求を送ります。
    interrupts: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
    /// 人が止めたとき、CLI がターンを終えるのを待つ上限（`INTERRUPT_WAIT`。テストで変える）。
    interrupt_wait: std::time::Duration,
    /// 起こしている途中・止めている途中が終わったことの知らせ（`settled` で待つ）。
    changed: std::sync::Arc<tokio::sync::Notify>,
    /// Remote Control の様子（CLI を閉じても残す）。
    remote: std::sync::Arc<RemoteState>,
}

impl PartialEq for LiveSlot {
    /// 同じ保存先を指すか（中の CLI の様子は比べない）。
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.state, &other.state)
    }
}

impl std::fmt::Debug for LiveSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LiveSlot")
    }
}

/// エージェント 1 人ぶんの Remote Control の様子。画面が入れ切りと名前を書き、CLI の出力の読み手が、つながり・
/// セッションの ID・依頼の外のターン（スマホ・claude.ai から来た依頼）を書きます。CLI を閉じても残します。
pub(crate) struct RemoteState {
    /// 入れているか（接続の設定）。変わったら、立ち上げたままの CLI にすぐ伝える（つなぐ・外す）。
    wish: tokio::sync::watch::Sender<bool>,
    /// スマホ・claude.ai の一覧に出す名前（`remote_control_name`）。
    name: std::sync::Mutex<String>,
    /// 最後につないだセッションの ID（起こし直したとき、同じセッションへ付け直す。画面がエージェントごとに保存する）。
    session: std::sync::Mutex<Option<String>>,
    /// 今つながっているか（一覧の印）。
    connected: std::sync::atomic::AtomicBool,
    /// 依頼の外のターン（スマホ・claude.ai から来た依頼）の途中か（使わない時間で閉じない）。
    foreign_turn: std::sync::atomic::AtomicBool,
    /// 最後のつなぐ頼みで、前のセッションへの付け直し（`reattach_session_id`）を頼んだか（断られたら ID を消して頼み直す）。
    reattaching: std::sync::atomic::AtomicBool,
    /// Runtime が、次の依頼でその依頼の外のターンを引き取ると決めた（アダプターが依頼の始めに読んで消す）。
    adopt_next: std::sync::atomic::AtomicBool,
    /// 引き取りを待っているターンを読み手に尋ねる・断る口（読み手が起こしたときに置く）。
    gate: std::sync::Mutex<Option<Box<dyn RemoteGate>>>,
}

/// 引き取りを待っているターン（スマホ・claude.ai から来た依頼）を持つ、CLI の出力の読み手への口。正本は読み手が持ち、
/// 画面はここから読む（写しを持たない）。
pub(crate) trait RemoteGate: Send + Sync {
    /// 引き取りを待っている、いちばん前のターンの依頼の文（文が届いていなければ空）。待っていなければ `None`。
    fn waiting_prompt(&self) -> Option<String>;
    /// 引き取りを待っているターンをあきらめる（来たことと答えを補足の行に出し、ツールの呼び出しは理由の結果で断る）。
    fn decline(&self, reason: Refusal);
}

/// 立ち上げたままの CLI に来たツールの呼び出しの扱い。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ToolAdmit {
    /// 依頼のターンの途中（始めてから答えまで）。今の依頼の受け口へ渡す。
    Open,
    /// 依頼のターンの外（答えのあと・スマホ・claude.ai から来たターンの引き取り待ち）。引き取って受け口が開くか、
    /// 断ると決まるまで待たせる（閉じかけの依頼にも、ほかの依頼にも渡さない）。
    #[default]
    Hold,
    /// 引き取らないと決めた（理由）。待たずに断る。
    Refuse(Refusal),
}

/// 立ち上げたままの CLI 1 つの、ツールの呼び出しの扱い（CLI を起こすたびに作り、その CLI の手元の MCP サーバーと
/// 出力の読み手だけが持つ）。CLI ごとに分けるので、閉じかけの前の CLI の読み手が、新しい CLI の扱いを書き換えない。
/// 持ち主が皆いなくなる（前の CLI を手放す）と、前のサーバーで待っていた呼び出しは「CLI が閉じた」で断られる。
#[derive(Clone)]
pub(crate) struct Admit(std::sync::Arc<tokio::sync::watch::Sender<ToolAdmit>>);

impl Default for Admit {
    fn default() -> Self {
        Self(std::sync::Arc::new(
            tokio::sync::watch::channel(ToolAdmit::default()).0,
        ))
    }
}

impl Admit {
    /// 見張り（手元の MCP サーバーが読む）。
    pub(crate) fn watch(&self) -> tokio::sync::watch::Receiver<ToolAdmit> {
        self.0.subscribe()
    }

    /// 今の扱い（テストで確かめる）。
    #[cfg(test)]
    pub(crate) fn get(&self) -> ToolAdmit {
        *self.0.borrow()
    }

    /// 扱いを書きます。CLI が閉じたあと（`Refusal::Closed`）は、もう変えない。
    pub(crate) fn set(&self, admit: ToolAdmit) {
        self.0.send_if_modified(|current| {
            if *current == admit || *current == ToolAdmit::Refuse(Refusal::Closed) {
                return false;
            }
            *current = admit;
            true
        });
    }

    /// 依頼のターンが開いている間だけ、待たせる扱いに戻します（断ると決めた間は変えない）。
    pub(crate) fn hold_if_open(&self) {
        self.0.send_if_modified(|current| {
            if *current != ToolAdmit::Open {
                return false;
            }
            *current = ToolAdmit::Hold;
            true
        });
    }
}

/// スマホ・claude.ai から来たターンを引き取らないと決めた理由（ツールの結果の文を選ぶ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// エージェントをアーカイブした（チャンネルから外した）。
    Archived,
    /// 人がエージェントを止めた。
    Stopped,
    /// CLI が閉じた。
    Closed,
    /// 引き取るまでに取っておける量を超えた（長すぎるターン）。
    Overflow,
}

/// Remote Control のつながりが、ほかから終えられた形（読み手が `system/bridge_state` から見分ける）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteEnd {
    /// Claude アプリ・claude.ai でアーカイブされたと分かった。tanacode-ex のエージェントもアーカイブする。
    Archived,
    /// ほかの端末・アプリで終えられた（アーカイブかどうかは分からない）。ID を消してオフラインにする。
    EndedElsewhere,
}

impl Default for RemoteState {
    fn default() -> Self {
        Self {
            wish: tokio::sync::watch::channel(false).0,
            name: std::sync::Mutex::default(),
            session: std::sync::Mutex::default(),
            connected: std::sync::atomic::AtomicBool::new(false),
            foreign_turn: std::sync::atomic::AtomicBool::new(false),
            reattaching: std::sync::atomic::AtomicBool::new(false),
            adopt_next: std::sync::atomic::AtomicBool::new(false),
            gate: std::sync::Mutex::default(),
        }
    }
}

impl RemoteState {
    /// 入れ切りが変わるのを見張る受け口。
    pub(crate) fn watch_wish(&self) -> tokio::sync::watch::Receiver<bool> {
        self.wish.subscribe()
    }

    pub(crate) fn name(&self) -> String {
        lock(&self.name).clone()
    }

    pub(crate) fn session(&self) -> Option<String> {
        lock(&self.session).clone()
    }

    pub(crate) fn set_session(&self, id: Option<String>) {
        *lock(&self.session) = id;
    }

    pub(crate) fn set_connected(&self, connected: bool) {
        self.connected
            .store(connected, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn set_foreign_turn(&self, on: bool) {
        self.foreign_turn
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// つなぐ頼みで付け直しを頼んだかを書きます。
    pub(crate) fn set_reattaching(&self, on: bool) {
        self.reattaching
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// 付け直しを頼んでいたかを読み、消します（断られたときに 1 回だけ頼み直す）。
    pub(crate) fn take_reattaching(&self) -> bool {
        self.reattaching
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// 次の依頼で、依頼の外のターンを引き取るかを書きます（Runtime が依頼の前に入れ、終わったら消す）。
    pub(crate) fn set_adopt_next(&self, on: bool) {
        self.adopt_next
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// 次の依頼で引き取ると決めたかを読み、消します。
    pub(crate) fn take_adopt_next(&self) -> bool {
        self.adopt_next
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    /// 新しく起こした CLI の読み手が、口を置きます（前の CLI の口と入れ替える）。
    pub(crate) fn set_gate(&self, gate: Box<dyn RemoteGate>) {
        *lock(&self.gate) = Some(gate);
    }

    /// 引き取りを待っている、いちばん前のターンの依頼の文（`RemoteGate::waiting_prompt`）。
    pub(crate) fn waiting_prompt(&self) -> Option<String> {
        lock(&self.gate).as_ref()?.waiting_prompt()
    }

    /// 引き取りを待っているターンをあきらめさせます（読み手が無ければ、待っているターンも無い）。
    pub(crate) fn decline(&self, reason: Refusal) {
        if let Some(gate) = lock(&self.gate).as_ref() {
            gate.decline(reason);
        }
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Remote Control の名前の頭。
const REMOTE_NAME_PREFIX: &str = "tanacode-ex";

/// スマホ・claude.ai の一覧に出す Remote Control の名前（例: `tanacode-ex @coder (invoice)`）。`place` はチャンネルの
/// 名前か作業フォルダの名前。名前の組み方はここだけで決めます。
pub(crate) fn remote_control_name(agent: &str, place: &str) -> String {
    let agent = agent.trim_start_matches('@');
    if place.is_empty() {
        format!("{REMOTE_NAME_PREFIX} @{agent}")
    } else {
        format!("{REMOTE_NAME_PREFIX} @{agent} ({place})")
    }
}

/// 置き場で、CLI を起こしている途中か止めている途中か（画面の印と、依頼が待つかに使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transition {
    /// 人が手でオンラインにして、CLI を起こしている途中（つないでいます）。
    Warming,
    /// CLI を止めている途中（標準入力を閉じて、会話ログを書き終えるのを待っている）。
    Closing,
}

/// 立ち上げたままの CLI を、使わずにこの分数がたったら閉じる（オフラインにする）既定（設定で変えられる）。
pub(crate) const DEFAULT_LIVE_IDLE_MINUTES: u32 = 30;
/// 設定で選べる分数（0 は自動では閉じない）。
pub(crate) const LIVE_IDLE_CHOICES: [u32; 6] = [5, 15, DEFAULT_LIVE_IDLE_MINUTES, 60, 120, 0];

/// 人が止めたとき、CLI がターンを終えるのを待つ上限。過ぎたら CLI を手放す（止める）。
pub(crate) const INTERRUPT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl Default for LiveSlot {
    fn default() -> Self {
        Self {
            state: std::sync::Arc::default(),
            interrupts: std::sync::Arc::new(tokio::sync::watch::channel(0).0),
            interrupt_wait: INTERRUPT_WAIT,
            changed: std::sync::Arc::default(),
            remote: std::sync::Arc::default(),
        }
    }
}

#[derive(Default)]
struct LiveState {
    process: Option<LiveProcess>,
    /// 閉じた回数。依頼の間（と、起こしている途中）に閉じられたら、終わりに CLI を戻さない。
    epoch: u64,
    /// 最後に閉じたきっかけ。
    closed_by: Option<CloseCause>,
    /// 人が手でオンラインにして、CLI を起こしている途中（`WarmTicket` を持つ間）。
    warming: bool,
    /// 止めている途中の CLI の数（止め終わるまで、次の CLI を起こさない。同じ会話を 2 つの CLI が書かないように）。
    closing: usize,
}

/// 手でオンラインにして CLI を起こす間の札（`LiveSlot::begin_warming`）。起こした CLI は `finish` で置き場に置く。
/// 起こせずに手放したら、起こしている途中の印を外す。世代（`epoch`）は起こし始める前に取り、途中で閉じられたら置かない。
pub(crate) struct WarmTicket {
    slot: LiveSlot,
    epoch: u64,
}

impl WarmTicket {
    /// 起こした CLI を置き場に置きます。起こしている間に閉じられた・もう CLI があるときは置かず、
    /// 標準入力を閉じて待つ止め方で閉じます（置いていたら偽）。
    pub(crate) fn finish(self, process: LiveProcess) -> bool {
        let rejected = {
            let mut state = self.slot.state();
            if state.epoch == self.epoch && state.process.is_none() {
                state.process = Some(process);
                state.closed_by = None;
                None
            } else {
                Some(process)
            }
        };
        // 札を手放すと、起こしている途中の印を外して知らせる（`Drop`）。閉じるなら、その前に止めている途中にする
        // （印が外れたのを見た依頼が、止め終わりも待つように）。
        match rejected {
            Some(process) => {
                self.slot.close_process(process);
                false
            }
            None => true,
        }
    }

    /// 札を取った置き場。
    pub(crate) fn slot(&self) -> &LiveSlot {
        &self.slot
    }
}

/// 止めている途中の印（`LiveState::closing`）を、手放すときに必ず外すガード（`LiveSlot::close_process`）。
struct ClosingDone(LiveSlot);

impl Drop for ClosingDone {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.closing = state.closing.saturating_sub(1);
        drop(state);
        self.0.changed.notify_waiters();
    }
}

impl Drop for WarmTicket {
    fn drop(&mut self) {
        self.slot.state().warming = false;
        self.slot.changed.notify_waiters();
    }
}

impl LiveSlot {
    fn state(&self) -> std::sync::MutexGuard<'_, LiveState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 依頼の間、人が止めたかを見張るための受け口（アダプターが依頼の始めに取る。取る前の止めは見えない）。
    pub(crate) fn watch_interrupts(&self) -> tokio::sync::watch::Receiver<u64> {
        self.interrupts.subscribe()
    }

    /// 人が止めたとき、CLI がターンを終えるのを待つ上限。
    pub(crate) fn interrupt_wait(&self) -> std::time::Duration {
        self.interrupt_wait
    }

    /// Remote Control の様子（CLI の出力の読み手が書き、起こすときに読む）。
    pub(crate) fn remote(&self) -> std::sync::Arc<RemoteState> {
        self.remote.clone()
    }

    /// Remote Control の入れ切りを決めます（接続の設定）。立ち上げたままの CLI があれば、すぐつなぐ・外す。
    pub(crate) fn set_remote_control(&self, on: bool) {
        self.remote.wish.send_if_modified(|wish| {
            let changed = *wish != on;
            *wish = on;
            changed
        });
    }

    /// スマホ・claude.ai の一覧に出す名前を決めます（`remote_control_name`）。次につなぐときから使う。
    pub(crate) fn set_remote_name(&self, name: String) {
        *lock(&self.remote.name) = name;
    }

    /// 保存してあった Remote Control のセッションの ID を戻します（アプリを起こしたとき）。
    pub(crate) fn restore_remote_session(&self, id: Option<String>) {
        self.remote.set_session(id);
    }

    /// Remote Control で今つながっているか（一覧の印）。
    pub(crate) fn remote_connected(&self) -> bool {
        self.remote
            .connected
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 依頼の外のターン（スマホ・claude.ai から来た依頼）を引き取らないと決めました（アーカイブした・人が止めた）。
    /// 読み手がすぐ引き取りをあきらめ（来たことと答えを補足の行に出す）、そのターンのツールの呼び出しは、理由の
    /// 結果で断る（ターンは CLI の側で進む）。
    pub(crate) fn decline_remote(&self, reason: Refusal) {
        self.remote.decline(reason);
    }

    /// 引き取りを待っている、スマホ・claude.ai から来たいちばん前の依頼の文（文が届いていなければ空）。
    pub(crate) fn waiting_remote(&self) -> Option<String> {
        self.remote.waiting_prompt()
    }

    /// 読み手の代わりに、引き取りを待っている依頼を置きます（画面のテスト。断ったら理由を `declined` に書く）。
    #[cfg(test)]
    pub(crate) fn fake_waiting_remote(
        &self,
        prompts: Vec<String>,
    ) -> std::sync::Arc<std::sync::Mutex<Vec<Refusal>>> {
        struct Fake {
            prompts: std::sync::Mutex<std::collections::VecDeque<String>>,
            declined: std::sync::Arc<std::sync::Mutex<Vec<Refusal>>>,
        }
        impl RemoteGate for Fake {
            fn waiting_prompt(&self) -> Option<String> {
                lock(&self.prompts).front().cloned()
            }
            fn decline(&self, reason: Refusal) {
                lock(&self.prompts).clear();
                lock(&self.declined).push(reason);
            }
        }
        let declined = std::sync::Arc::default();
        self.remote.set_gate(Box::new(Fake {
            prompts: std::sync::Mutex::new(prompts.into()),
            declined: std::sync::Arc::clone(&declined),
        }));
        declined
    }

    /// 依頼の外のターン（スマホ・claude.ai から来た依頼）の途中か。
    pub(crate) fn in_foreign_turn(&self) -> bool {
        self.remote
            .foreign_turn
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 読み手の代わりに、つながり・依頼の外のターンを書きます（画面のテストと写真）。
    #[cfg(test)]
    pub(crate) fn fake_remote(&self, connected: bool, foreign_turn: bool) {
        self.remote.set_connected(connected);
        self.remote.set_foreign_turn(foreign_turn);
    }

    /// 置き場が知っている Remote Control のセッションの ID（テストで確かめる）。
    #[cfg(test)]
    pub(crate) fn remote_session_id(&self) -> Option<String> {
        self.remote.session()
    }

    /// 待つ上限を変えた置き場（テストで、答えない CLI のふりを短く待つ・答える CLI を長く待つため）。
    #[cfg(test)]
    pub(crate) fn with_interrupt_wait(wait: std::time::Duration) -> Self {
        Self {
            interrupt_wait: wait,
            ..Self::default()
        }
    }

    /// 人が止めたことを、動いている依頼に知らせます。見張っている依頼があれば真（Runtime はその終わりを待つ）。
    pub(crate) fn interrupt(&self) -> bool {
        if self.interrupts.receiver_count() == 0 {
            return false;
        }
        self.interrupts.send_modify(|count| *count += 1);
        true
    }

    /// 依頼に使うため、CLI を取り出します。戻すときに渡す印（`epoch`）も返します。
    pub(crate) fn take(&self) -> (Option<LiveProcess>, u64) {
        let mut state = self.state();
        (state.process.take(), state.epoch)
    }

    /// 依頼を終えた CLI を戻します。取り出したあとに閉じられていたら戻さず、ロックの外で別の糸で止め、偽を返します。
    pub(crate) fn put(&self, process: LiveProcess, epoch: u64) -> bool {
        let rejected = {
            let mut state = self.state();
            if state.epoch == epoch {
                state.process = Some(process);
                state.closed_by = None;
                None
            } else {
                Some(process)
            }
        };
        match rejected {
            Some(process) => {
                self.close_process(process);
                false
            }
            None => true,
        }
    }

    /// CLI を別の糸で止めます。止め終わるまでは止めている途中（`Transition::Closing`）にし、次の依頼は待つ。
    fn close_process(&self, process: LiveProcess) {
        self.state().closing += 1;
        // 止め終わったら（`shutdown` がパニックしても）、止めている途中の数を減らして知らせる。
        let done = ClosingDone(self.clone());
        remember_closing(std::thread::spawn(move || {
            let _done = done;
            process.shutdown();
        }));
    }

    /// 人が手でオンラインにするとき、起こしている途中の札を取ります。もう CLI がある・起こしている途中なら `None`
    /// （2 度目に押しても何もしない）。止めている途中なら、起こす側が止め終わりを待つ（`closed`）。
    pub(crate) fn begin_warming(&self) -> Option<WarmTicket> {
        let epoch = {
            let mut state = self.state();
            if state.process.is_some() || state.warming {
                return None;
            }
            state.warming = true;
            state.epoch
        };
        Some(WarmTicket {
            slot: self.clone(),
            epoch,
        })
    }

    /// 起こしている途中・止めている途中なら、その終わりを待ちます（依頼が CLI を取り出す前に呼ぶ）。
    pub(crate) async fn settled(&self) {
        self.wait_until(|state| !state.warming && state.closing == 0)
            .await;
    }

    /// 止めている途中なら、止め終わりを待ちます（起こす前に呼ぶ。同じ会話を 2 つの CLI が書かないように）。
    pub(crate) async fn closed(&self) {
        self.wait_until(|state| state.closing == 0).await;
    }

    async fn wait_until(&self, done: impl Fn(&LiveState) -> bool) {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            // 確かめる前に受け口を開けておく（確かめたあと・待つ前の知らせを取りこぼさない）。
            notified.as_mut().enable();
            if done(&self.state()) {
                return;
            }
            notified.await;
        }
    }

    /// 起こしている途中か、止めている途中か（どちらでもなければ `None`）。
    pub(crate) fn transition(&self) -> Option<Transition> {
        let state = self.state();
        if state.warming {
            Some(Transition::Warming)
        } else if state.closing > 0 {
            Some(Transition::Closing)
        } else {
            None
        }
    }

    /// 依頼の中で、アダプターが使えない CLI を手放したきっかけ（`Changed`・`Died`）を控えます。
    /// 取り出している間のことなので、`close_live` と違い、依頼の終わりに戻す CLI は止めません。
    pub(crate) fn note_closed(&self, cause: CloseCause) {
        self.state().closed_by = Some(cause);
    }

    /// CLI が立ち上がったまま置かれているか（依頼の間は取り出しているので偽）。
    pub(crate) fn is_open(&self) -> bool {
        self.state().process.is_some()
    }

    /// 最後に閉じたきっかけ（そのあと CLI を戻していれば `None`）。
    /// テストで、閉じたきっかけを確かめるのに使う（画面には出さない）。
    #[cfg(test)]
    pub(crate) fn closed_by(&self) -> Option<CloseCause> {
        self.state().closed_by
    }
}

/// 立ち上げたままの CLI を閉じます。人やアプリの都合（アーカイブ・削除・アプリ終了など）で閉じる所はここだけで、
/// きっかけは `CloseCause` に足します。依頼の途中なら、その依頼の終わりに戻さず止めます。
/// 止めるのは別の糸で行います（`LiveProcess::shutdown`。終わりはアプリを閉じるときに `wait_closing` で待つ）。
pub(crate) fn close_live(slot: &LiveSlot, cause: CloseCause) {
    let process = {
        let mut state = slot.state();
        state.epoch += 1;
        state.closed_by = Some(cause);
        state.process.take()
    };
    if let Some(process) = process {
        slot.close_process(process);
    }
}

/// 依頼を待たずに CLI を起こすための材料（人が手でオンラインにしたとき）。依頼のときと同じ中身で起こします。
pub(crate) struct WarmUp<'a> {
    pub workspace: &'a Path,
    pub system: &'a str,
    pub label: &'a str,
    pub tools: &'a [Value],
    /// 続いている Provider 側の会話の ID（あれば `--resume` で起こす）。
    pub session: Option<&'a str>,
    /// 起こしている途中の札（画面が押したときに取ったもの）。起こした CLI はこの札で置く。
    pub ticket: WarmTicket,
    /// このエージェントの会話（起こしたあと、最初の依頼までに CLI が出した知らせを補足の行に出す）。
    pub tx: &'a UiSender,
}

/// CLI を立ち上げたままにできる接続か（オンライン・オフラインがある）。Claude Code は stream-json、Codex は app-server、Antigravity は ACP。
pub(crate) fn supports_live(kind: ProviderKind) -> bool {
    match kind {
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => true,
        ProviderKind::OpenAI
        | ProviderKind::Gemini
        | ProviderKind::Ollama
        | ProviderKind::Compatible => false,
    }
}

/// 依頼を待たずに CLI を起こし、置き場に置きます。立ち上げたままにできない接続では何もしません。
pub(crate) async fn warm_up(connection: &Connection, model: &str, warm: WarmUp<'_>) -> Result<()> {
    match connection.kind {
        ProviderKind::Claude => claude_code::warm_up(connection, model, warm).await,
        ProviderKind::Codex => codex_app::warm_up(connection, model, warm).await,
        ProviderKind::Antigravity => antigravity::warm_up(connection, model, warm).await,
        _ => Ok(()),
    }
}

/// 自分でループを回す Provider の、1 回の依頼の終わり方。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LoopEnd {
    /// 答えた（最後の答えの文）。
    Answered(String),
    /// 人が止めて、CLI がそのターンを終えた（立ち上げたままの CLI に `interrupt` を送ったとき）。答えではないので、
    /// Runtime は続き（自動の圧縮など）へ進まない。
    Interrupted,
}

pub(crate) async fn run_own_loop(
    connection: &Connection,
    model: &str,
    run: OwnLoop<'_>,
) -> Result<LoopEnd> {
    match connection.kind {
        ProviderKind::Claude => claude_code::run(connection, model, run).await,
        // 親の会話（置き場がある）は app-server で立ち上げたままにし、子エージェント・ワークフローは 1 回ずつ起こす。
        ProviderKind::Codex => codex_app::run(connection, model, run).await,
        ProviderKind::Antigravity => antigravity::run(connection, model, run).await,
        kind => Err(anyhow!(
            "{} は 1 回ずつ応答を返す Provider です",
            kind.label()
        )),
    }
}

/// モデルの応答を 1 回分、ストリーミングで受け取ります。文の続きは `tx` にも流します。
///
/// `search_fallback` は、各社の Web 検索をモデルが断ったときに代わりに足す、共通の Web 検索の定義です。渡してよいかは
/// Runtime が決め（エージェントの設定と人格の定義を見る）、アダプターは受け取った物を足すだけです。
#[allow(
    clippy::too_many_arguments,
    reason = "Provider ごとの依頼に必要なものをそのまま並べて渡す入口（束ねると各アダプターで解き直すだけになる）"
)]
pub(crate) async fn stream(
    connection: &Connection,
    model: &str,
    system: &str,
    history: &[Message],
    images: &crate::attachment::RequestImages,
    tools: &[Value],
    search_fallback: Option<&Value>,
    // 出来事の送り先と、会話が渡ったかの控え。
    to: (&UiSender, &Handover),
) -> Result<Turn> {
    match connection.kind {
        ProviderKind::Ollama => {
            let _server = serve(connection, to.0).await?;
            ollama::stream(
                (
                    model,
                    connection.effort.as_deref(),
                    connection.context_window,
                ),
                system,
                history,
                images,
                tools,
                to,
            )
            .await
        }
        ProviderKind::OpenAI => {
            openai::stream(
                (model, connection.effort.as_deref()),
                (connection.key()?, connection.builtins),
                system,
                history,
                images,
                (tools, search_fallback),
                to,
            )
            .await
        }
        ProviderKind::Gemini => {
            gemini::stream(
                (model, connection.effort.as_deref()),
                (connection.key()?, connection.builtins),
                system,
                history,
                images,
                tools,
                to,
            )
            .await
        }
        ProviderKind::Compatible => {
            // 判定役のような 1 回きりの依頼も、ターンの途中でサーバーが落ちたときも、ここで起動する。
            let server = serve(connection, to.0).await?;
            let result = openai_compat::stream(
                (connection.base_url()?, connection.key.as_deref()),
                (model, connection.effort.as_deref()),
                system,
                history,
                images,
                tools,
                to,
            )
            .await;
            match (result, server) {
                (Err(error), Some(server)) => Err(server.explain(error).await),
                (result, _) => result,
            }
        }
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => Err(anyhow!(
            "{} は自分でループを回す Provider です",
            connection.kind.label()
        )),
    }
}

/// 会話もツールも持たない 1 回きりの依頼（判定役。`judge`）を送り、モデルの答えの字を返します。
/// - API の接続（Ollama・OpenAI・Gemini・OpenAI 互換）: 利用者の発言 1 つだけの頼みを、ツールも各社の側で動くツール
///   （Web 検索・画像の生成）も渡さずに送る（ふだんの `stream` と同じアダプター。流れる字は画面に出さない）。
/// - Claude Code: 内蔵のツールも MCP も切った `claude -p` を 1 回動かす（`claude_code::judge_once`）。
/// - Codex: 内蔵のツールを切り、読み取り専用で MCP もつながない `codex exec` を 1 回動かす（`codex::judge_once`）。
/// - Antigravity: `agy -p --output-format json` を 1 回実行する（`antigravity::judge_once`）。
///
/// 待つ長さは呼ぶ側（`judge::JUDGE_TIMEOUT`）が決めます（手放すと CLI も止まる）。
pub(crate) async fn judge_once(
    connection: &Connection,
    model: &str,
    system: &str,
    user: &str,
) -> std::result::Result<String, crate::judge::OneShotError> {
    use crate::judge::OneShotError;
    match connection.kind {
        ProviderKind::Ollama
        | ProviderKind::OpenAI
        | ProviderKind::Gemini
        | ProviderKind::Compatible => {
            let mut connection = connection.clone();
            connection.builtins = Builtins {
                web_search: false,
                image_generation: false,
            };
            // 流れる字の受け手はすぐ手放す（判定の字は画面に出さない）。
            let (tx, _) = crate::wake::channel();
            stream(
                &connection,
                model,
                system,
                &[Message::User(user.to_owned())],
                &Default::default(),
                &[],
                None,
                (&tx, &Handover::default()),
            )
            .await
            .map(|turn| turn.text)
            .map_err(OneShotError::Failed)
        }
        ProviderKind::Claude => claude_code::judge_once(connection, model, system, user)
            .await
            .map_err(OneShotError::Failed),
        ProviderKind::Codex => codex::judge_once(connection, model, system, user)
            .await
            .map_err(OneShotError::Failed),
        ProviderKind::Antigravity => antigravity::judge_once(connection, model, system, user)
            .await
            .map_err(OneShotError::Failed),
    }
}

/// 失敗の応答を、API が返した理由つきのエラーにします（キーの誤り・モデル名の誤りなどが分かるように）。
async fn ensure_success(response: reqwest::Response) -> Result<reqwest::Response> {
    ensure_accepted(response, |_| false).await
}

/// 会話を渡した依頼の [`ensure_success`]。`context_full` は、失敗の中身（`error` の欄。無ければ本文）がコンテキストの超過か
/// （アダプターが自分の接続先の形で見分ける）。混雑・利用枠・キーの誤りの番号なら、中身によらず超過としない。
async fn ensure_accepted(
    response: reqwest::Response,
    context_full: fn(&Value) -> bool,
) -> Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    let status = status.as_u16();
    // Gemini はキーの誤りも 400 で返し、わけを型（`details` の `reason`）で添える。
    let cause = if error_reasons(&body).any(|reason| reason == "API_KEY_INVALID") {
        Cause::Elsewhere
    } else {
        match cause_of_status(status) {
            Cause::Elsewhere => Cause::Elsewhere,
            _ if context_full(&error_body(&body)) => Cause::ContextFull,
            cause => cause,
        }
    };
    Err(refused(cause, error_message(status, &body)))
}

/// 失敗の応答の `error` の欄（無ければ本文の全体）。
fn error_body(body: &str) -> Value {
    let value = match serde_json::from_str(body).unwrap_or(Value::Null) {
        Value::Array(mut items) if !items.is_empty() => items.swap_remove(0),
        other => other,
    };
    match &value["error"] {
        Value::Null => value,
        error => error.clone(),
    }
}

/// 応答の途中で届いた失敗。`error` は失敗の中身、`context_full` はコンテキストの超過とアダプターが見分けたか。
/// ほかは `code`（HTTP の番号か名前）と `type` で見分けます。
fn failed_midway(error: &Value, context_full: bool, message: impl Into<String>) -> anyhow::Error {
    let status = error["code"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok());
    let named = [&error["code"], &error["type"]].into_iter().any(|kind| {
        matches!(
            kind.as_str(),
            Some(
                "rate_limit_exceeded"
                    | "insufficient_quota"
                    | "server_error"
                    | "overloaded_error"
                    | "authentication_error"
            )
        )
    });
    let cause = if context_full {
        Cause::ContextFull
    } else if named {
        Cause::LikelyElsewhere
    } else {
        status.map_or(Cause::Unknown, cause_of_status)
    };
    refused(cause, message)
}

/// Google の API の失敗の応答に添えられたわけ（`error.details[].reason`）。
fn error_reasons(body: &str) -> impl Iterator<Item = String> {
    let value = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
    let error = value.get(0).unwrap_or(&value)["error"].clone();
    crate::store::list(&error["details"], |detail| {
        detail["reason"].as_str().map(str::to_owned)
    })
    .into_iter()
}

/// 依頼の失敗に、アダプターが見分けたわけを添えた物（`anyhow::Error` の中身）。文は `message` のまま出ます。
#[derive(Debug)]
struct Refused {
    cause: Cause,
    message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

fn refused(cause: Cause, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Refused {
        cause,
        message: message.into(),
    })
}

/// 依頼が失敗したわけ。共通 Runtime はこれだけを見て、誤りの文の字は見ません。アダプターがわけを添えていなければ、つなぐ途中の
/// 失敗（`reqwest`）と利用枠の上限を型で見分け、ほかは「見分けられない」とします。
pub(crate) fn cause_of(error: &anyhow::Error) -> Cause {
    if let Some(refused) = error.downcast_ref::<Refused>() {
        return refused.cause;
    }
    if crate::usage_limit::hit_of(error).is_some() {
        return Cause::Elsewhere;
    }
    match error.downcast_ref::<reqwest::Error>() {
        Some(error) if error.is_connect() || error.is_timeout() || error.is_request() => {
            Cause::Elsewhere
        }
        // 応答の途中で切れた。
        Some(error) if error.is_body() || error.is_decode() => Cause::LikelyElsewhere,
        _ => Cause::Unknown,
    }
}

/// HTTP の失敗の番号から見分けたわけ。中身に関わらないと言い切れるのは 401（キーの誤り）・429（混雑・利用枠）・
/// 529（Claude の混雑）だけです。
/// 402（支払い）・408 と 502〜504（サーバーの不調）は、見込みが高いだけなので `LikelyElsewhere`。
/// ほかの番号は、画像を読めないモデルを 403・404・500 で断る接続先もあるので、見分けられないとします。
fn cause_of_status(status: u16) -> Cause {
    match status {
        400 | 413 | 415 | 422 => Cause::Content,
        401 | 429 | 529 => Cause::Elsewhere,
        402 | 408 | 502..=504 => Cause::LikelyElsewhere,
        _ => Cause::Unknown,
    }
}

fn error_message(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            // 配列で返す API（Gemini のストリーミング）もある。
            let value = match value {
                Value::Array(mut items) if !items.is_empty() => items.swap_remove(0),
                other => other,
            };
            value["error"]["message"]
                .as_str()
                .or_else(|| value["error"].as_str())
                .or_else(|| value["message"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| crate::tools::truncate_chars(body.trim(), 300));
    if detail.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {detail}")
    }
}

/// ツールを渡せるモデルか。Gemini の画像のモデルは渡せません。
/// 渡せないエージェントは投稿のツールも使えないので、アプリが返事と作った画像をそのまま投稿します。
pub(crate) fn accepts_tools(kind: ProviderKind, model: &str) -> bool {
    !(kind == ProviderKind::Gemini && gemini::image_model(model))
}

/// 作業の途中の依頼を断った接続（ID）とモデル。アプリを閉じるまで、作業の後に届ける。
static REFUSED_STEERS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// 作業の切れ目で依頼を届けられるか。ツールを使えないモデルには切れ目がありません。CLI のバージョンが途中の依頼に対応して
/// いるかは動かすまで分からないので、断られてから覚えます。
pub(crate) fn steers(connection: &str, kind: ProviderKind, model: &str) -> bool {
    accepts_tools(kind, model)
        && !REFUSED_STEERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|(id, name)| id == connection && name == model)
}

/// 画像を添えた途中の依頼を渡せないと分かった接続（ID）とモデル。文だけの依頼は届けられます。
static REFUSED_STEER_IMAGES: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// 画像を添えた依頼も、作業の切れ目で届けられるか。渡せなかった接続とモデルでは、作業の後に始めます。
pub(crate) fn steers_images(connection: &str, model: &str) -> bool {
    !REFUSED_STEER_IMAGES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|(id, name)| id == connection && name == model)
}

/// 画像を添えた途中の依頼を渡せない接続とモデルを覚えます。
pub(crate) fn mark_steer_images_refused(connection: &str, model: &str) {
    if steers_images(connection, model)
        && let Ok(mut refused) = REFUSED_STEER_IMAGES.lock()
    {
        refused.push((connection.to_owned(), model.to_owned()));
    }
}

/// 会話を丸ごと送る接続のモデルが、画像を読めるか。読めないモデルに渡すと、接続先が画像だけを捨てることがあります。
/// 聞いても答えが無ければ `None`。調べられない接続では読めるとみなします（断られたら外してやり直す）。
pub(crate) async fn reads_images(kind: ProviderKind, model: &str) -> Option<bool> {
    match kind {
        ProviderKind::Ollama => ollama::reads_images(model).await,
        ProviderKind::Claude
        | ProviderKind::Codex
        | ProviderKind::Antigravity
        | ProviderKind::OpenAI
        | ProviderKind::Gemini
        | ProviderKind::Compatible => Some(true),
    }
}

/// 試しで、モデル `model` の説明を聞く Ollama を `url` に替えます。
#[cfg(test)]
pub(crate) fn fake_ollama(model: &str, url: &str) {
    let mut fakes = ollama::FAKES.lock().unwrap();
    fakes.push((model.to_owned(), url.to_owned()));
}

/// モデルが画像を読めるかの答えを待つ上限。ツールの結果を返すのを待たせているので、短くします。過ぎたら、画像を添えた依頼は
/// 作業の後に回します。
const IMAGE_CHECK_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// 途中の依頼をモデルに渡す文。Claude Code は自分で案内を添えるので、そのまま渡します。
pub(crate) fn steer_prompt(kind: ProviderKind, prompt: &str) -> String {
    match kind {
        ProviderKind::Claude => prompt.to_owned(),
        ProviderKind::Codex
        | ProviderKind::Antigravity
        | ProviderKind::OpenAI
        | ProviderKind::Gemini
        | ProviderKind::Ollama
        | ProviderKind::Compatible => crate::steer::message(prompt),
    }
}

/// 作業の途中で CLI に渡す依頼（`OwnLoop::steers`）。
pub(crate) struct Steer {
    pub prompt: String,
    /// 添えた画像。文と必ず一緒に渡します。
    pub images: Vec<crate::attachment::Image>,
    /// 受けたかの返事。この返事のあとに、ツールの結果を CLI へ返します。
    pub answer: tokio::sync::oneshot::Sender<Taken>,
}

/// 途中の依頼 [`Steer`] への返事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    /// CLI に書いた。届いたかは、アダプターが `Handover::passed_*` で知らせる。
    Passed,
    /// 今は渡せない（止めている途中・ターンの終わり・スマホから来たターン）。
    NotNow,
    /// この CLI では、作業の途中に渡せない。CLI の答えで分かったときだけ返す（覚えて、もう渡さない）。
    Unsupported,
    /// このモデルは画像を読めないので、画像を添えた依頼だけは渡せない。
    NoImages,
    /// モデルが画像を読めるか分からないので、画像を添えた依頼は作業の後に回す。覚えない。
    Later,
}

/// CLI に書き、会話に入ったとまだ分からない途中の依頼。
struct Written {
    /// 書くときに付けた ID。CLI は会話に入れたとき、同じ ID を付けて知らせる。
    id: String,
    answer: Option<tokio::sync::oneshot::Sender<Taken>>,
}

impl Written {
    /// CLI が受け取った。待っているツールの結果を返させます。
    fn received(&mut self) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(Taken::Passed);
        }
    }
}

/// 次の途中の依頼を待ちます。渡す側がいなければ待ち続けます。
async fn next_steer(steers: &mut Option<tokio::sync::mpsc::Receiver<Steer>>) -> Steer {
    if let Some(receiver) = steers {
        if let Some(steer) = receiver.recv().await {
            return steer;
        }
        *steers = None;
    }
    std::future::pending().await
}

/// ターンが自分で終わったあと、渡した依頼の行方が分かるのを待つ上限。人が止めたときに Runtime が待つ長さより短くします。
const STEER_SETTLE: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// 途中の依頼を断った接続とモデルを覚えます（Mistral の API など、並びを決めている接続先と、対応していない CLI）。
pub(crate) fn mark_steer_refused(connection: &str, model: &str) {
    if let Ok(mut refused) = REFUSED_STEERS.lock() {
        let entry = (connection.to_owned(), model.to_owned());
        if !refused.contains(&entry) {
            refused.push(entry);
        }
    }
}

/// Provider 側の会話の ID が分かったことを画面に知らせます（`UiEvent::ProviderConversation`）。各アダプターは、CLI の
/// 出力から ID を読めたとき（変わったときも）にこれを呼びます。会話ログを残さない起動（Claude Code の
/// `--no-session-persistence`）では、取り込みの候補に出る会話が無いので呼びません。
pub(super) fn show_provider_conversation(tx: &UiSender, kind: ProviderKind, id: &str) {
    let _ = tx.send(UiEvent::ProviderConversation {
        kind,
        id: id.to_owned(),
    });
}

/// 各社の Web 検索を、ツールの行として画面に出し始めます。
///
/// Web 検索は各社が自分の側で行うので、Runtime のツールの実行を通りません。
/// 会話の履歴にも残さず（ほかの Provider に渡せないため）、画面の行だけを出します。
pub(super) fn show_web_search_started(tx: &UiSender, id: &str, query: &str) {
    let _ = tx.send(UiEvent::ToolStarted {
        id: id.to_owned(),
        name: WEB_SEARCH.to_owned(),
        kind: crate::tools::ToolKind::Search,
        summary: query.trim().to_owned(),
        file: None,
        // 入力は tanacode の WebSearch と同じく、検索語の引数（`{ "query": … }`）。会話の履歴には残さないが、
        // ツールの行に保存するので、開き直しても出る
        arguments: crate::tools::KeptArguments::of(
            WEB_SEARCH,
            &serde_json::json!({ "query": query.trim() }),
        ),
    });
}

/// CLI の側の MCP サーバーのツールを、ツールの行として画面に出し始めます（動かすのは CLI。`cli_mcp`）。
fn show_cli_tool_started(tx: &UiSender, id: &str, name: &str, arguments: &serde_json::Value) {
    use crate::tools;
    let _ = tx.send(UiEvent::ToolStarted {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: tools::kind_of(name),
        summary: tools::summarize(name, arguments),
        file: None,
        arguments: tools::KeptArguments::of(name, arguments),
    });
}

/// 各社が自分の側で動かしたツール（Web 検索・画像の生成）の行を終えます。
pub(super) fn show_builtin_finished(tx: &UiSender, id: &str, output: &str, is_error: bool) {
    let _ = tx.send(UiEvent::ToolFinished {
        id: id.to_owned(),
        output: output.to_owned(),
        is_error,
        patch: None,
    });
}

/// 画面の行に出す、各社の Web 検索の名前。各社の検索を持たない接続に渡す共通の Web 検索（`web_fetch::search`）の
/// ツールも、同じ名前です（画面と人格の `tools` で同じ物として扱う）。
pub(crate) const WEB_SEARCH: &str = "web_search";

/// 接続の種類とモデルで、各社の Web 検索を自分の側で持つか（Claude Code・Codex・Antigravity の内蔵の検索、OpenAI の Responses API の
/// `web_search`、Gemini 3 以降の `googleSearch`）。持たない接続には、共通の Web 検索のツールを渡します。
pub(crate) fn has_native_web_search(kind: ProviderKind, model: &str) -> bool {
    match kind {
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => true,
        // OpenAI でも、モデルが Web 検索を断ったら（`mark_native_search_refused`）、そのモデルは持たないとする。
        ProviderKind::OpenAI => native_search(kind, model) == NativeSearch::Available,
        ProviderKind::Gemini => gemini::search_supported(model),
        ProviderKind::Ollama | ProviderKind::Compatible => false,
    }
}

/// 接続の種類が、ツールの結果の中で受け取れるファイル（PDF をそのまま読めるのは Gemini と OpenAI の Responses API。
/// ほかは画像だけで、PDF はページの画像で渡す）。アダプターと Runtime の両方がここを見ます。
pub(crate) fn tool_files(kind: ProviderKind) -> crate::attachment::Accepts {
    use crate::attachment::Accepts;
    match kind {
        ProviderKind::Gemini | ProviderKind::OpenAI => Accepts::ImagesAndPdf,
        ProviderKind::Claude
        | ProviderKind::Codex
        | ProviderKind::Antigravity
        | ProviderKind::Ollama
        | ProviderKind::Compatible => Accepts::Images,
    }
}

/// 頼み 1 回に添える物（base64 にしたあと）のバイト数の目安。添えた物は履歴に残し続けて毎回渡すので、これに近づいたら
/// 圧縮を始めます（`compact::Compaction::with_attached_budget`。自動の圧縮の割合で始まるので、そのぶん余りが残る）。
/// 数は公式の文書で確かめた頼みの大きさの上限で、経路によって変わる接続は、確かめた中でいちばん小さい物です。
///
/// - Claude（Claude Code）: Claude の API は 128 MB だが、Bedrock は 20 MB（CLI はどちらへもつなげる）。
///   <https://platform.claude.com/docs/en/api/overview>
/// - Gemini: 中身ごと入れる頼みの大きさは 20 MB（別の頁は 100 MB と書くので、小さいほう）。
///   <https://ai.google.dev/gemini-api/docs/image-understanding>
/// - OpenAI: 画像を入れた頼みは 512 MB、ファイル（PDF）は合わせて 50 MB なので、50 MB。
///   <https://developers.openai.com/api/docs/guides/pdf-files>
const CLAUDE_ATTACHED_BYTES: u64 = 20 * 1024 * 1024;
const GEMINI_ATTACHED_BYTES: u64 = 20 * 1024 * 1024;
const OPENAI_ATTACHED_BYTES: u64 = 50 * 1024 * 1024;
/// 公式の文書で上限を確かめられない接続（Codex・Antigravity・Ollama・OpenAI 互換）の、控えめな共通の目安。
const COMMON_ATTACHED_BYTES: u64 = 20 * 1024 * 1024;

/// 接続の種類ごとの、頼み 1 回に添える物のバイト数の目安。
pub(crate) fn attached_bytes_budget(kind: ProviderKind) -> u64 {
    match kind {
        ProviderKind::Claude => CLAUDE_ATTACHED_BYTES,
        ProviderKind::Gemini => GEMINI_ATTACHED_BYTES,
        ProviderKind::OpenAI => OPENAI_ATTACHED_BYTES,
        ProviderKind::Codex
        | ProviderKind::Antigravity
        | ProviderKind::Ollama
        | ProviderKind::Compatible => COMMON_ATTACHED_BYTES,
    }
}

/// Gemini の、中身ごと入れる頼み 1 回の大きさの上限。頁によって 20 MB（image-understanding）と 100 MB（下の 2 頁）が
/// あり食い違うので、大きいほうにします（断られると言い切れない物を減らさない）。2026-12-22 に読んだ。
/// <https://ai.google.dev/gemini-api/docs/file-input-methods>
/// <https://ai.google.dev/gemini-api/docs/files>
const GEMINI_REQUEST_BYTES: u64 = 100 * 1024 * 1024;
/// OpenAI の、画像を入れた頼み 1 回の大きさの上限（PDF を合わせた上限 [`OPENAI_ATTACHED_BYTES`] とは別）。
/// 2026-12-22 に読んだ。
/// <https://developers.openai.com/api/docs/guides/images-vision>
const OPENAI_REQUEST_BYTES: u64 = 512 * 1024 * 1024;

/// 頼み 1 回の大きさ（文・ツールの定義・base64 にした画像の全部）の上限。これを超える頼みは断られると、公式の文書から
/// 言える値だけを持ちます。圧縮を始める目安（[`attached_bytes_budget`]。控えめな値）とは別の物です。上限を文書で
/// 確かめられない接続（Codex・Antigravity・Ollama・OpenAI 互換）は `None`（何も減らさない）。Claude Code は、CLI がつなぐ先
/// （`workspace` と接続の設定で決まる）で変わります。設定ファイルを読みます。
pub(crate) fn request_limit(connection: &Connection, workspace: &Path) -> Option<u64> {
    match connection.kind {
        ProviderKind::Claude => Some(claude_code::request_limit(connection, workspace)),
        ProviderKind::Gemini => Some(GEMINI_REQUEST_BYTES),
        ProviderKind::OpenAI => Some(OPENAI_REQUEST_BYTES),
        ProviderKind::Codex
        | ProviderKind::Antigravity
        | ProviderKind::Ollama
        | ProviderKind::Compatible => None,
    }
}

/// ツールで読む画像・PDF を、頼みの残りの量（`request_room`）で断るか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolImages {
    /// 残りを数え、[`request_limit`] を超える物は、わけを返して断る。頼みの中身をこちらが全部組み、圧縮したら数え直せる
    /// 接続だけ。
    Counted,
    /// 断らない。CLI は依頼の途中でも自分で会話を圧縮し、こちらからは残りが分からないので、入る物まで断ってしまう。
    Always,
}

/// 接続の種類ごとの、ツールで読む画像の扱い。
pub(crate) fn tool_images(kind: ProviderKind) -> ToolImages {
    match kind {
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity => {
            ToolImages::Always
        }
        ProviderKind::Gemini
        | ProviderKind::OpenAI
        | ProviderKind::Ollama
        | ProviderKind::Compatible => ToolImages::Counted,
    }
}

/// 各社の Web 検索を、そのモデルで使えるか（頼んで断られたかどうか）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeSearch {
    Available,
    /// モデルが各社の Web 検索を断った（アプリを開いている間は覚え、共通の Web 検索を渡す）。
    Refused,
}

/// 各社の Web 検索を断ったモデル（接続の種類とモデル）。
static REFUSED_SEARCH: std::sync::Mutex<Vec<(ProviderKind, String)>> =
    std::sync::Mutex::new(Vec::new());

fn native_search(kind: ProviderKind, model: &str) -> NativeSearch {
    let refused = REFUSED_SEARCH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|(known, name)| *known == kind && name == model);
    if refused {
        NativeSearch::Refused
    } else {
        NativeSearch::Available
    }
}

/// モデルが各社の Web 検索を断ったことを覚えます（アダプターが、断られて頼み直すときに呼ぶ）。
pub(super) fn mark_native_search_refused(kind: ProviderKind, model: &str) {
    let mut refused = REFUSED_SEARCH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !refused
        .iter()
        .any(|(known, name)| *known == kind && name == model)
    {
        refused.push((kind, model.to_owned()));
    }
}

/// 接続が、管理者の設定の `outputStyle` と、プラグインの `force-for-plugin` のスタイルを自分で効かせるか。Claude Code
/// の CLI は管理者の設定を読み、管理者の値は `--settings`（`claude_code::CLI_SETTINGS` の Default）より強い（Claude Code
/// の文書の Settings precedence: managed settings, command line, …）。プラグインの `force-for-plugin` も「Overrides the
/// user's `outputStyle` setting」（output-styles の Frontmatter）で、CLI が入れたプラグインを読むので、どちらも CLI の
/// 側では外せない。tanacode-ex から字を足すと二重になる。
pub(crate) fn cli_keeps_forced_output_style(kind: ProviderKind) -> bool {
    kind == ProviderKind::Claude
}

/// この接続とモデルに、共通の Web 検索のツールを渡すか（エージェントの設定で Web 検索を切っていれば渡さない）。
pub(crate) fn needs_common_web_search(connection: &Connection, model: &str) -> bool {
    connection.builtins.web_search && !has_native_web_search(connection.kind, model)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 127.0.0.1 の偽の Chat Completions: 依頼の本文を 1 つ受けて控え、`answer` を流して返す。
    async fn fake_chat_server(
        answer: &'static str,
    ) -> (String, tokio::task::JoinHandle<serde_json::Value>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = Vec::new();
            let body = loop {
                let mut chunk = [0_u8; 4096];
                let read = socket.read(&mut chunk).await.unwrap();
                buffer.extend_from_slice(&chunk[..read]);
                let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buffer[..end]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map(|value| value.trim().parse().unwrap())
                    .unwrap_or(0);
                if buffer.len() >= end + 4 + length {
                    break buffer[end + 4..end + 4 + length].to_vec();
                }
            };
            let event = serde_json::json!({"choices":[{"delta":{"content": answer}}]});
            let payload = format!("data: {event}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            serde_json::from_slice(&body).unwrap()
        });
        (base_url, served)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn 判定の_1_回きりの依頼はツールを渡さず_決まりと依頼だけを送って答えの字を返す() {
        let answer = r#"{"decision":"allow","reason":"ok"}"#;
        let (base_url, served) = fake_chat_server(answer).await;
        let mut connection = Connection::of_kind(ProviderKind::Compatible);
        connection.base_url = Some(base_url);
        let text = judge_once(&connection, "judge-model", "SYSTEM", "REQUEST")
            .await
            .unwrap();
        assert_eq!(text, answer);
        let body = served.await.unwrap();
        assert_eq!(body["model"], "judge-model");
        assert!(body.get("tools").is_none(), "{body}");
        assert_eq!(
            body["messages"],
            serde_json::json!([
                {"role": "system", "content": "SYSTEM"},
                {"role": "user", "content": "REQUEST"},
            ])
        );
    }

    #[test]
    fn 各社の検索を持たない接続にだけ共通の検索を渡し_切っていれば渡さない() {
        for (kind, model) in [
            (ProviderKind::Ollama, "qwen3"),
            (ProviderKind::Compatible, "any"),
            // Gemini の Google 検索は Gemini 3 以降だけ。
            (ProviderKind::Gemini, "gemini-2.5-pro"),
        ] {
            let mut connection = Connection::of_kind(kind);
            assert!(needs_common_web_search(&connection, model), "{kind:?}");
            connection.builtins.web_search = false;
            assert!(!needs_common_web_search(&connection, model), "{kind:?}");
        }
        for (kind, model) in [
            (ProviderKind::Claude, "opus"),
            (ProviderKind::Codex, "gpt-5"),
            (ProviderKind::OpenAI, "gpt-5"),
            (ProviderKind::Gemini, "gemini-3-pro-preview"),
        ] {
            assert!(
                !needs_common_web_search(&Connection::of_kind(kind), model),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn 接続先の末尾のスラッシュを落とし不正なものは未設定にする() {
        assert_eq!(
            normalize_base_url(" https://openrouter.ai/api/v1/ ").as_deref(),
            Some("https://openrouter.ai/api/v1")
        );
        assert_eq!(
            normalize_base_url("http://localhost:1234/v1").as_deref(),
            Some("http://localhost:1234/v1")
        );
        assert_eq!(normalize_base_url(""), None);
        assert_eq!(normalize_base_url("openrouter.ai/api/v1"), None);
        assert_eq!(normalize_base_url("file:///etc/passwd"), None);
    }

    #[test]
    fn エフォートはその種類で選べるものだけを使い_ほかはモデルの既定にする() {
        assert_eq!(
            clean_effort(ProviderKind::Claude, " max ").as_deref(),
            Some("max")
        );
        assert_eq!(clean_effort(ProviderKind::Claude, "none"), None);
        assert_eq!(clean_effort(ProviderKind::Gemini, "xhigh"), None);
        assert_eq!(
            clean_effort(ProviderKind::Gemini, "minimal").as_deref(),
            Some("minimal")
        );
        assert_eq!(
            clean_effort(ProviderKind::Ollama, "off").as_deref(),
            Some("off")
        );
        assert_eq!(clean_effort(ProviderKind::OpenAI, ""), None);
        for kind in ProviderKind::ALL {
            assert!(!efforts(kind).is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn claude_code_の設定フォルダは絶対パスかホームからのパスだけ() {
        assert_eq!(claude_dir("  "), Ok(None));
        assert_eq!(
            claude_dir("/Users/me/.claude-work/").unwrap().as_deref(),
            Some(Path::new("/Users/me/.claude-work"))
        );
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        assert_eq!(
            claude_dir("~/.claude-work").unwrap(),
            Some(home.join(".claude-work"))
        );
        assert_eq!(claude_dir(".claude-work"), Err(()));
        // Claude Code 以外の接続は、フォルダを持たない。
        let mut profile = ConnectionProfile {
            id: "a".to_owned(),
            name: "a".to_owned(),
            kind: ProviderKind::Claude,
            base_url: String::new(),
            claude_dir: "/tmp/c".to_owned(),
            color: crate::settings::ProfileColor::default(),
            remote_control: true,
            cli_mcp: false,
            server: Default::default(),
        };
        let connection = Connection::of(&profile, None);
        assert_eq!(connection.claude_dir.as_deref(), Some(Path::new("/tmp/c")));
        // エフォートは接続からは決めない（依頼のときにエージェントか既定の設定から入れる）。
        assert_eq!(connection.effort, None);
        assert!(connection.remote_control);
        // Remote Control も Claude Code の接続だけ（ほかの種類では入れていても使わない）。
        profile.kind = ProviderKind::Ollama;
        let connection = Connection::of(&profile, None);
        assert_eq!(connection.claude_dir, None);
        assert!(!connection.remote_control);
    }

    #[test]
    fn 失敗の応答から理由を取り出す() {
        assert_eq!(
            error_message(401, r#"{"error":{"message":"Incorrect API key provided"}}"#),
            "HTTP 401: Incorrect API key provided"
        );
        assert_eq!(
            error_message(404, r#"{"error":"model 'x' not found"}"#),
            "HTTP 404: model 'x' not found"
        );
        assert_eq!(
            error_message(400, r#"[{"error":{"message":"API key not valid"}}]"#),
            "HTTP 400: API key not valid"
        );
        assert_eq!(error_message(502, "Bad Gateway"), "HTTP 502: Bad Gateway");
        assert_eq!(error_message(500, ""), "HTTP 500");
    }

    #[tokio::test]
    async fn 失敗のわけは型で見分け_文は変えない() {
        // だれも待っていない口。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let closed: anyhow::Error = reqwest::get(url).await.unwrap_err().into();
        assert_eq!(cause_of(&closed), Cause::Elsewhere);
        let limit = anyhow::Error::new(crate::usage_limit::LimitHit {
            resets_at: None,
            window: None,
            message: "limit".to_owned(),
        });
        assert_eq!(cause_of(&limit), Cause::Elsewhere);
        // 文の字では見分けない。
        assert_eq!(cause_of(&anyhow!("HTTP 400: bad")), Cause::Unknown);
        let content = refused(Cause::Content, "HTTP 400: bad");
        assert_eq!(content.to_string(), "HTTP 400: bad");
        assert_eq!(cause_of(&content), Cause::Content);
        for (status, cause) in [
            (400, Cause::Content),
            (413, Cause::Content),
            (401, Cause::Elsewhere),
            (429, Cause::Elsewhere),
            (529, Cause::Elsewhere),
            (402, Cause::LikelyElsewhere),
            (403, Cause::Unknown),
            (404, Cause::Unknown),
            (503, Cause::LikelyElsewhere),
            (500, Cause::Unknown),
            (418, Cause::Unknown),
        ] {
            assert_eq!(cause_of_status(status), cause, "{status}");
        }
        let gemini = r#"[{"error":{"message":"x","details":[{"reason":"API_KEY_INVALID"}]}}]"#;
        assert_eq!(
            error_reasons(gemini).collect::<Vec<_>>(),
            ["API_KEY_INVALID"]
        );
        assert_eq!(error_reasons("Bad Gateway").count(), 0);
    }

    #[test]
    fn 応答の途中の失敗は_番号と名前で見分ける() {
        use serde_json::json;
        for (error, cause) in [
            (json!({ "code": 429 }), Cause::Elsewhere),
            (json!({ "code": 503 }), Cause::LikelyElsewhere),
            (
                json!({ "code": "rate_limit_exceeded" }),
                Cause::LikelyElsewhere,
            ),
            (json!({ "type": "server_error" }), Cause::LikelyElsewhere),
            (json!({ "message": "rate limit" }), Cause::Unknown),
            (json!("rate limit"), Cause::Unknown),
        ] {
            assert_eq!(
                cause_of(&failed_midway(&error, false, "x")),
                cause,
                "{error}"
            );
        }
        let full = failed_midway(&Value::Null, true, "x");
        assert_eq!(cause_of(&full), Cause::ContextFull);
    }

    #[test]
    fn 各社のツールの入れ切りは切ったものだけを保存する() {
        assert_eq!(Builtins::default().off(), Vec::<String>::new());
        let off = Builtins {
            web_search: false,
            image_generation: true,
        };
        assert_eq!(off.off(), vec!["web_search".to_owned()]);
        assert_eq!(Builtins::from_off(&off.off()), off);
        // 知らない名前は無視し、どれも使う。
        assert_eq!(Builtins::from_off(&["old".to_owned()]), Builtins::default());
    }
}
