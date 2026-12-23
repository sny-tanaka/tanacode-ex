//! リモートの MCP サーバーの OAuth（ログイン・トークンの保存と更新）。
//!
//! MCP の認可の仕様（2025-06-18 版と 2025-11-25 版の変更）と、関わる RFC に沿います。
//! - 認可サーバーの見つけ方: 401 の `WWW-Authenticate` の `resource_metadata`、無ければ
//!   `/.well-known/oauth-protected-resource`（RFC 9728）。そこに書かれた認可サーバーのメタデータを
//!   `/.well-known/oauth-authorization-server`（RFC 8414）、無ければ `/.well-known/openid-configuration` で読みます。
//!   PKCE の S256 を出していない認可サーバー（`code_challenge_methods_supported` が無い物も）には進みません。
//! - クライアント: 設定の `oauth.clientId` があればそれ（secret はキーチェーンから）、無ければ動的なクライアント登録
//!   （RFC 7591）。登録したクライアントは認可サーバーごとにキーチェーンに置き、使い回します。CIMD は作りません。
//! - ログイン: PKCE（RFC 7636、S256）と `state` と `resource`（RFC 8707）を付けた認可の URL をブラウザで開き、
//!   `127.0.0.1` のループバックで 1 回だけ戻りを受けます。戻りの `iss`（RFC 9207）を確かめます。
//! - トークン: OS のキーチェーンに、サーバーの URL ごとに 1 件の JSON（版 `v` つき）で置きます。期限の前か 401 で
//!   更新し、替わった更新トークン（rotation）で置き換えます。同じサーバーの更新は 1 つの錠で守ります。
//! - トークンを送るのは、https か手元（localhost・127.0.0.1・::1）の宛先だけです。トークンの受け口と登録の依頼は、
//!   転送（redirect）を追いません。
//!
//! トークン・認可コード・PKCE の値・secret は、エラー・ログ・会話・知らせ・Debug の表示に出しません。
//! 失敗の訳は `AuthError` で返し、画面の言葉にするのは画面（ロケール）です。

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

/// 戻り先のパス。
const CALLBACK_PATH: &str = "/callback";
/// ブラウザでのログインを待つ長さ。
const LOGIN_WAIT: Duration = Duration::from_secs(5 * 60);
/// 戻りの受け口で、1 本のつながりから依頼の頭を読むのを待つ長さ。
const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// メタデータ・登録・トークンの 1 回のやり取りを待つ長さ。
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
/// 期限のこれだけ前から、先に更新します。
const REFRESH_MARGIN_SECS: u64 = 60;
/// PKCE の `code_verifier` の乱数の長さ（base64url で 43 字。RFC 7636 の 43〜128 字に入る）。
const VERIFIER_BYTES: usize = 32;
/// `state` の乱数の長さ。
const STATE_BYTES: usize = 16;
/// 戻りの HTTP の依頼の頭を読む上限。
const MAX_CALLBACK_BYTES: usize = 16 * 1024;
/// 戻りの依頼を 1 回に読む大きさ。
const READ_CHUNK_BYTES: usize = 1024;
/// エラーに入れる、認可サーバーの説明の長さの上限。
const MAX_ERROR_CHARS: usize = 200;
/// 登録するクライアントの名前。
const CLIENT_NAME: &str = "tanacode-ex";
/// キーチェーンに置く JSON の版。形を変えたら上げ、読むときに違う版は使いません（ログインし直し）。
const STORE_VERSION: u64 = 1;
/// トークンの JSON の、取り消しの受け口のキー（無い＝覚えていない、null＝受け口が無い）。
const REVOCATION_KEY: &str = "revocation_endpoint";
/// キーチェーンの account の頭（トークン）。後ろにサーバーの URL を付けます。
const TOKEN_ACCOUNT: &str = "mcp-oauth:";
/// キーチェーンの account の頭（登録したクライアント）。後ろに認可サーバーの issuer を付けます。
const CLIENT_ACCOUNT: &str = "mcp-oauth-client:";
/// キーチェーンの account の頭（前もって決めたクライアントの secret）。後ろに issuer と client_id を付けます。
const SECRET_ACCOUNT: &str = "mcp-oauth-secret:";
const PROTECTED_RESOURCE_PATH: &str = "/.well-known/oauth-protected-resource";
const AUTH_SERVER_PATH: &str = "/.well-known/oauth-authorization-server";
const OPENID_PATH: &str = "/.well-known/openid-configuration";
/// 更新トークンを求めるスコープ（認可サーバーが出していれば足します）。
const OFFLINE_SCOPE: &str = "offline_access";
const PKCE_METHOD: &str = "S256";
/// `WWW-Authenticate` の方式名（小文字にして比べる）。
const BEARER_SCHEME: &str = "bearer";
/// スコープが足りないときの `WWW-Authenticate` の `error`（RFC 6750）。
const INSUFFICIENT_SCOPE: &str = "insufficient_scope";
const BASIC_METHOD: &str = "client_secret_basic";
const POST_METHOD: &str = "client_secret_post";

/// OAuth が失敗した訳。値は秘密を含みません。画面はロケールで文にし（`key` と `params`）、
/// モデルへの文は `Display`（英語）にします。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AuthError {
    InvalidServerUrl,
    /// MCP サーバーの URL が https でも手元でもない（トークンを送らない）。
    InsecureServer,
    /// 保護されたリソースのメタデータが、別のサーバーを指している。
    ResourceMismatch {
        found: String,
    },
    NoAuthorizationServer,
    MetadataUnavailable {
        issuer: String,
    },
    IssuerMismatch {
        expected: String,
        found: String,
    },
    MissingEndpoint {
        field: &'static str,
    },
    InsecureEndpoint {
        url: String,
    },
    /// MCP サーバー（旧来の SSE）が、設定の URL と別のサイトを送り先にした（トークンを送らない）。
    ForeignEndpoint {
        url: String,
    },
    /// Bearer を付けた依頼が、同じホストの https へ転送された（設定の URL を https に変えてもらう）。
    HttpsRequired {
        url: String,
    },
    PkceUnsupported,
    RegistrationUnsupported,
    RegistrationFailed {
        status: Option<u16>,
    },
    Keychain,
    CallbackUnavailable,
    Random,
    TimedOut,
    Cancelled,
    /// 戻りの `iss` が、ログインした認可サーバーと合わない。
    ResponseIssuerMismatch,
    /// 認可サーバーが `iss` を返すと言っているのに、戻りに無い。
    ResponseIssuerMissing,
    /// 認可サーバーがログインを断った（戻りの `error`）。
    Denied {
        error: String,
        description: String,
    },
    /// トークンの受け口が断った。
    TokenRejected {
        status: u16,
        error: String,
        description: String,
    },
    Unreachable,
    NotBearer,
}

impl AuthError {
    /// 画面の文のロケールのキー。
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Self::InvalidServerUrl => "mcp_auth_invalid_server_url",
            Self::InsecureServer => "mcp_auth_insecure_server",
            Self::ResourceMismatch { .. } => "mcp_auth_resource_mismatch",
            Self::NoAuthorizationServer => "mcp_auth_no_authorization_server",
            Self::MetadataUnavailable { .. } => "mcp_auth_metadata_unavailable",
            Self::IssuerMismatch { .. } => "mcp_auth_issuer_mismatch",
            Self::MissingEndpoint { .. } => "mcp_auth_missing_endpoint",
            Self::InsecureEndpoint { .. } => "mcp_auth_insecure_endpoint",
            Self::ForeignEndpoint { .. } => "mcp_auth_foreign_endpoint",
            Self::HttpsRequired { .. } => "mcp_auth_https_required",
            Self::PkceUnsupported => "mcp_auth_pkce_unsupported",
            Self::RegistrationUnsupported => "mcp_auth_registration_unsupported",
            Self::RegistrationFailed { .. } => "mcp_auth_registration_failed",
            Self::Keychain => "mcp_auth_keychain",
            Self::CallbackUnavailable => "mcp_auth_callback_unavailable",
            Self::Random => "mcp_auth_random",
            Self::TimedOut => "mcp_auth_timed_out",
            Self::Cancelled => "mcp_auth_cancelled",
            Self::ResponseIssuerMismatch => "mcp_auth_response_issuer_mismatch",
            Self::ResponseIssuerMissing => "mcp_auth_response_issuer_missing",
            Self::Denied { .. } => "mcp_auth_denied",
            Self::TokenRejected { .. } => "mcp_auth_token_rejected",
            Self::Unreachable => "mcp_auth_unreachable",
            Self::NotBearer => "mcp_auth_not_bearer",
        }
    }

    /// ロケールの文に差し込む値（`{名前}`）。
    pub(crate) fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::ResourceMismatch { found } => vec![("found", found.clone())],
            Self::MetadataUnavailable { issuer } => vec![("issuer", issuer.clone())],
            Self::IssuerMismatch { expected, found } => {
                vec![("expected", expected.clone()), ("found", found.clone())]
            }
            Self::MissingEndpoint { field } => vec![("field", (*field).to_owned())],
            Self::InsecureEndpoint { url }
            | Self::ForeignEndpoint { url }
            | Self::HttpsRequired { url } => {
                vec![("url", url.clone())]
            }
            Self::RegistrationFailed { status } => vec![(
                "status",
                status.map(|status| status.to_string()).unwrap_or_default(),
            )],
            Self::Denied { error, description } => {
                vec![
                    ("error", error.clone()),
                    ("description", description.clone()),
                ]
            }
            Self::TokenRejected {
                status,
                error,
                description,
            } => vec![
                ("status", status.to_string()),
                ("error", error.clone()),
                ("description", description.clone()),
            ],
            _ => Vec::new(),
        }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidServerUrl => write!(f, "the server URL cannot be read"),
            Self::InsecureServer => write!(f, "OAuth needs an https (or local) server URL"),
            Self::ResourceMismatch { found } => {
                write!(
                    f,
                    "the resource metadata points to another server ({found})"
                )
            }
            Self::NoAuthorizationServer => write!(f, "no authorization server is listed"),
            Self::MetadataUnavailable { issuer } => {
                write!(
                    f,
                    "cannot read the authorization server metadata ({issuer})"
                )
            }
            Self::IssuerMismatch { expected, found } => write!(
                f,
                "the authorization server issuer does not match ({expected} / {found})"
            ),
            Self::MissingEndpoint { field } => {
                write!(f, "the authorization server has no {field}")
            }
            Self::InsecureEndpoint { url } => {
                write!(f, "the endpoint is not https: {url}")
            }
            Self::ForeignEndpoint { url } => {
                write!(f, "the server named an endpoint on another site: {url}")
            }
            Self::HttpsRequired { url } => write!(
                f,
                "the server redirects to https; change the configured URL to https: {url}"
            ),
            Self::PkceUnsupported => {
                write!(f, "the authorization server does not support PKCE (S256)")
            }
            Self::RegistrationUnsupported => write!(
                f,
                "the authorization server does not support dynamic client registration; set oauth.clientId"
            ),
            Self::RegistrationFailed { .. } => write!(f, "client registration failed"),
            Self::Keychain => write!(f, "cannot use the keychain"),
            Self::CallbackUnavailable => write!(f, "cannot open the sign-in callback"),
            Self::Random => write!(f, "cannot create random values"),
            Self::TimedOut => write!(f, "the sign-in timed out"),
            Self::Cancelled => write!(f, "the sign-in was cancelled"),
            Self::ResponseIssuerMismatch => {
                write!(f, "the sign-in response came from another issuer")
            }
            Self::ResponseIssuerMissing => write!(f, "the sign-in response has no issuer"),
            Self::Denied { error, .. } => write!(f, "the sign-in was refused ({error})"),
            Self::TokenRejected { status, error, .. } => {
                write!(f, "the token endpoint refused ({status}, {error})")
            }
            Self::Unreachable => write!(f, "cannot reach the authorization server"),
            Self::NotBearer => write!(f, "the token is not a Bearer token"),
        }
    }
}

/// 前もって決めたクライアントのときの戻り先のホスト。DCR では、いつも `127.0.0.1` で登録します。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RedirectHost {
    /// `http://localhost:<port>/callback`（既定。前もって `localhost` で登録した ID が多いため）。
    #[default]
    Localhost,
    /// `http://127.0.0.1:<port>/callback`。
    Loopback,
}

impl RedirectHost {
    fn host(self) -> &'static str {
        match self {
            Self::Localhost => "localhost",
            Self::Loopback => "127.0.0.1",
        }
    }
}

/// 設定の `oauth`（Claude Code と同じ名前。`redirectHost` だけ tanacode-ex の物）。secret は書かず、キーチェーンに置きます。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OAuthConfig {
    pub client_id: Option<String>,
    pub callback_port: Option<u16>,
    pub auth_server_metadata_url: Option<String>,
    /// 空白区切りのスコープ。見つけたスコープより先に使います。
    pub scopes: Option<String>,
    pub redirect_host: RedirectHost,
}

impl OAuthConfig {
    /// 書いてある欄の `名前=値`（既定のままの欄は出さない）。
    pub(crate) fn shown_fields(&self) -> Vec<String> {
        let redirect = (self.redirect_host != RedirectHost::default())
            .then(|| self.redirect_host.host().to_owned());
        [
            (
                "authServerMetadataUrl",
                self.auth_server_metadata_url.clone(),
            ),
            ("clientId", self.client_id.clone()),
            ("scopes", self.scopes.clone()),
            (
                "callbackPort",
                self.callback_port.map(|port| port.to_string()),
            ),
            ("redirectHost", redirect),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", value?)))
        .collect()
    }
}

/// 設定の `oauth` が使えない訳。画面はロケールで文にし（`key` と `params`）、モデルへの文は `Display`（英語）にします。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConfigError {
    /// `oauth` が `{ }` の形でない。
    NotObject,
    /// `oauth.clientSecret` が書いてある（secret は設定に書かせない）。
    SecretInFile,
    /// 文字列であるべき欄が、文字列でない。
    NotText {
        field: &'static str,
    },
    BadCallbackPort,
    MetadataNotHttps,
    BadRedirectHost,
}

impl ConfigError {
    /// 画面の文のロケールのキー。
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Self::NotObject => "mcp_oauth_config_not_object",
            Self::SecretInFile => "mcp_oauth_config_secret_in_file",
            Self::NotText { .. } => "mcp_oauth_config_not_text",
            Self::BadCallbackPort => "mcp_oauth_config_bad_callback_port",
            Self::MetadataNotHttps => "mcp_oauth_config_metadata_not_https",
            Self::BadRedirectHost => "mcp_oauth_config_bad_redirect_host",
        }
    }

    /// ロケールの文に差し込む値（`{名前}`）。
    pub(crate) fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Self::NotText { field } => vec![("field", (*field).to_owned())],
            _ => Vec::new(),
        }
    }
}

/// 画面がロケールで文にする訳（`AuthError` と `ConfigError`）。画面は 1 つの関数でこれを文にします。
pub(crate) trait Localized {
    /// ロケールのキー。
    fn locale_key(&self) -> &'static str;
    /// ロケールの文に差し込む値（`{名前}`）。
    fn locale_params(&self) -> Vec<(&'static str, String)>;
}

impl Localized for AuthError {
    fn locale_key(&self) -> &'static str {
        self.key()
    }

    fn locale_params(&self) -> Vec<(&'static str, String)> {
        self.params()
    }
}

impl Localized for ConfigError {
    fn locale_key(&self) -> &'static str {
        self.key()
    }

    fn locale_params(&self) -> Vec<(&'static str, String)> {
        self.params()
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotObject => write!(f, "oauth must be an object"),
            Self::SecretInFile => write!(
                f,
                "do not write oauth.clientSecret in the file; enter it in the MCP settings (it goes to the keychain)"
            ),
            Self::NotText { field } => write!(f, "oauth.{field} must be a string"),
            Self::BadCallbackPort => write!(f, "oauth.callbackPort must be 1-65535"),
            Self::MetadataNotHttps => write!(f, "oauth.authServerMetadataUrl must be https"),
            Self::BadRedirectHost => write!(f, "oauth.redirectHost must be localhost or 127.0.0.1"),
        }
    }
}

/// 設定の `oauth` を読みます。
pub(crate) fn parse_config(value: &Value) -> Result<OAuthConfig, ConfigError> {
    if value.is_null() {
        return Ok(OAuthConfig::default());
    }
    if !value.is_object() {
        return Err(ConfigError::NotObject);
    }
    if value.get("clientSecret").is_some() {
        return Err(ConfigError::SecretInFile);
    }
    let text = |field: &'static str| -> Result<Option<String>, ConfigError> {
        match &value[field] {
            Value::Null => Ok(None),
            Value::String(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_owned())),
            _ => Err(ConfigError::NotText { field }),
        }
    };
    let callback_port = match &value["callbackPort"] {
        Value::Null => None,
        port => Some(
            port.as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .filter(|port| *port > 0)
                .ok_or(ConfigError::BadCallbackPort)?,
        ),
    };
    let auth_server_metadata_url = text("authServerMetadataUrl")?;
    if let Some(url) = &auth_server_metadata_url
        && Url::parse(url)
            .map(|url| url.scheme() != "https")
            .unwrap_or(true)
    {
        return Err(ConfigError::MetadataNotHttps);
    }
    let redirect_host = match text("redirectHost")?.as_deref() {
        None | Some("localhost") => RedirectHost::Localhost,
        Some("127.0.0.1") => RedirectHost::Loopback,
        Some(_) => return Err(ConfigError::BadRedirectHost),
    };
    Ok(OAuthConfig {
        client_id: text("clientId")?,
        callback_port,
        auth_server_metadata_url,
        scopes: text("scopes")?,
        redirect_host,
    })
}

/// 認可サーバーのメタデータ（使う物だけ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthServer {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes_supported: Vec<String>,
    /// トークンの受け口が受けるクライアントの確かめ方（`token_endpoint_auth_methods_supported`）。
    pub auth_methods: Vec<String>,
    /// 戻りに `iss` を付けると言っているか（RFC 9207）。
    pub iss_supported: bool,
    /// トークンの取り消しの受け口（RFC 7009）。無ければ、ログアウトは手元のトークンを消すだけです。
    pub revocation_endpoint: Option<String>,
}

/// ログインに要る物（秘密は持ちません）。サーバーが 401 を返したときに見つけます。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Discovery {
    /// RFC 8707 の `resource` に送る、MCP サーバーの URL。
    pub resource: String,
    pub auth: AuthServer,
    /// 求めるスコープ（空白区切り）。無ければ送りません。
    pub scope: Option<String>,
}

/// `WWW-Authenticate: Bearer …` の中身（使う物だけ）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Challenge {
    pub resource_metadata: Option<String>,
    pub scope: Option<String>,
    /// `error`（`invalid_token`・`insufficient_scope` など）。
    pub error: Option<String>,
}

/// 403 の `WWW-Authenticate` の `error` が、スコープが足りない（`insufficient_scope`）か。
pub(crate) fn insufficient_scope(header: &str) -> bool {
    parse_challenge(header).error.as_deref() == Some(INSUFFICIENT_SCOPE)
}

/// `WWW-Authenticate` の値を、方式（scheme）ごとの引数の並びに分けます（RFC 9110 の 11.6.1）。
/// 方式名は、あとに `=` が続かない token です（`Basic realm="x", Bearer scope="y"`）。
/// 値は token か quoted-string で、quoted-string の `\` のあとの 1 字はそのまま読みます。
/// token68（`Negotiate abc==` など）は読まずに飛ばします。
fn parse_challenges(header: &str) -> Vec<(String, Vec<(String, String)>)> {
    let chars: Vec<char> = header.chars().collect();
    let mut index = 0;
    let mut challenges: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let is_space = |c: char| c == ' ' || c == '\t';
    let is_delimiter = |c: char| is_space(c) || c == ',' || c == '=' || c == '"';
    loop {
        while index < chars.len() && (is_space(chars[index]) || chars[index] == ',') {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        let start = index;
        while index < chars.len() && !is_delimiter(chars[index]) {
            index += 1;
        }
        let token: String = chars[start..index].iter().collect();
        if token.is_empty() {
            // 引数の外の `=` や `"`（token68 の残りなど）は 1 字飛ばす。
            index += 1;
            continue;
        }
        let mut look = index;
        while look < chars.len() && is_space(chars[look]) {
            look += 1;
        }
        let is_param = look < chars.len()
            && chars[look] == '='
            && chars.get(look + 1).is_none_or(|next| *next != '=');
        if !is_param {
            challenges.push((token.to_ascii_lowercase(), Vec::new()));
            continue;
        }
        index = look + 1;
        while index < chars.len() && is_space(chars[index]) {
            index += 1;
        }
        let mut value = String::new();
        if chars.get(index) == Some(&'"') {
            index += 1;
            while index < chars.len() && chars[index] != '"' {
                if chars[index] == '\\' && index + 1 < chars.len() {
                    index += 1;
                }
                value.push(chars[index]);
                index += 1;
            }
            index += 1;
        } else {
            while index < chars.len() && chars[index] != ',' && !is_space(chars[index]) {
                value.push(chars[index]);
                index += 1;
            }
        }
        if let Some((_, params)) = challenges.last_mut() {
            params.push((token.to_ascii_lowercase(), value));
        }
    }
    challenges
}

/// `WWW-Authenticate` の `Bearer` の引数を読みます。Bearer が無ければ空です。
pub(crate) fn parse_challenge(header: &str) -> Challenge {
    let mut challenge = Challenge::default();
    let Some((_, params)) = parse_challenges(header)
        .into_iter()
        .find(|(scheme, _)| scheme == BEARER_SCHEME)
    else {
        return challenge;
    };
    for (key, value) in params {
        match key.as_str() {
            "resource_metadata" => challenge.resource_metadata = Some(value),
            "scope" => challenge.scope = Some(value),
            "error" => challenge.error = Some(value),
            _ => {}
        }
    }
    challenge
}

/// 答えの `WWW-Authenticate`（いくつあってもよい）のうち、Bearer を含む物を選びます。
pub(crate) fn bearer_challenge(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| {
            parse_challenges(value)
                .iter()
                .any(|(scheme, _)| scheme == BEARER_SCHEME)
        })
        .map(str::to_owned)
}

/// トークンを送ってよい宛先か（https か、手元のループバックの http）。URL を読んで、scheme とホストで決めます。
pub(crate) fn secure_endpoint(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => {
            let Some(host) = url.host_str() else {
                return false;
            };
            let bare = host.trim_start_matches('[').trim_end_matches(']');
            match bare.parse::<std::net::IpAddr>() {
                Ok(ip) => ip.is_loopback(),
                Err(_) => host.eq_ignore_ascii_case("localhost"),
            }
        }
        _ => false,
    }
}

/// URL の、比べる部分（scheme・ホスト・ポート・パスの区切りごとの並び。末尾の `/` は除く）。
fn url_parts(url: &str) -> Option<(String, String, u16, Vec<String>)> {
    let url = Url::parse(url).ok()?;
    let segments: Vec<String> = url
        .path_segments()
        .map(|segments| {
            segments
                .filter(|segment| !segment.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some((
        url.scheme().to_owned(),
        url.host_str()?.to_ascii_lowercase(),
        url.port_or_known_default()?,
        segments,
    ))
}

/// 2 つの URL が同じ物を指すか（issuer の比べ方）。
fn same_url(a: &str, b: &str) -> bool {
    matches!((url_parts(a), url_parts(b)), (Some(a), Some(b)) if a == b)
}

/// `resource` の URL が、`server` の URL を含むか（同じ scheme・ホスト・ポートで、パスの区切りが前から同じ）。
fn covers(resource: &str, server: &str) -> bool {
    match (url_parts(resource), url_parts(server)) {
        (Some((scheme, host, port, path)), Some((s_scheme, s_host, s_port, s_path))) => {
            scheme == s_scheme && host == s_host && port == s_port && s_path.starts_with(&path)
        }
        _ => false,
    }
}

/// クエリと断片を除いた URL（トークンを引く鍵と `resource` に使います）。
pub(crate) fn resource_key(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut url) => {
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        Err(_) => url.to_owned(),
    }
}

/// RFC 9728 の、保護されたリソースのメタデータの URL（パスのある物を先に）。
fn protected_resource_urls(server_url: &str) -> Vec<String> {
    let Ok(url) = Url::parse(server_url) else {
        return Vec::new();
    };
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let mut urls = Vec::new();
    if !path.is_empty() {
        urls.push(format!("{origin}{PROTECTED_RESOURCE_PATH}{path}"));
    }
    urls.push(format!("{origin}{PROTECTED_RESOURCE_PATH}"));
    urls
}

/// RFC 8414 と OpenID の、認可サーバーのメタデータの URL。issuer にパスがあれば、仕様どおり差し込みます。
fn auth_server_urls(issuer: &str) -> Vec<String> {
    let Ok(url) = Url::parse(issuer) else {
        return Vec::new();
    };
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    if path.is_empty() {
        vec![
            format!("{origin}{AUTH_SERVER_PATH}"),
            format!("{origin}{OPENID_PATH}"),
        ]
    } else {
        vec![
            format!("{origin}{AUTH_SERVER_PATH}{path}"),
            format!("{origin}{OPENID_PATH}{path}"),
            format!("{origin}{path}{OPENID_PATH}"),
        ]
    }
}

/// メタデータを読む HTTP（転送は追います）。
pub(crate) fn metadata_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(EXCHANGE_TIMEOUT)
        .timeout(EXCHANGE_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
}

/// トークンの受け口と登録の HTTP。転送を追いません（コードやトークンを別の宛先に送らないため）。
fn exchange_client() -> Result<reqwest::Client, AuthError> {
    reqwest::Client::builder()
        .connect_timeout(EXCHANGE_TIMEOUT)
        .timeout(EXCHANGE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| AuthError::Unreachable)
}

/// JSON を GET します。見つからない（404 など）・JSON でないときは `None`。
async fn get_json(http: &reqwest::Client, url: &str) -> Option<Value> {
    let response = http
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<Value>().await.ok()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// 認可サーバーのメタデータを読み、確かめます。
fn read_auth_server(metadata: &Value, issuer: &str) -> Result<AuthServer, AuthError> {
    let field = |name: &str| metadata[name].as_str().map(str::to_owned);
    let found = field("issuer").unwrap_or_default();
    // RFC 8414: メタデータの issuer は、読みに行った issuer と同じでなければならない。
    if !same_url(&found, issuer) {
        return Err(AuthError::IssuerMismatch {
            expected: issuer.to_owned(),
            found,
        });
    }
    let endpoint = |name: &'static str| -> Result<String, AuthError> {
        let url = field(name).ok_or(AuthError::MissingEndpoint { field: name })?;
        if secure_endpoint(&url) {
            Ok(url)
        } else {
            Err(AuthError::InsecureEndpoint { url })
        }
    };
    let authorization_endpoint = endpoint("authorization_endpoint")?;
    let token_endpoint = endpoint("token_endpoint")?;
    // MCP の認可の仕様: code_challenge_methods_supported が無ければ、PKCE に対応していないとみなして進まない。
    let methods = strings(&metadata["code_challenge_methods_supported"]);
    if !methods.iter().any(|method| method == PKCE_METHOD) {
        return Err(AuthError::PkceUnsupported);
    }
    let registration_endpoint = match field("registration_endpoint") {
        Some(_) => Some(endpoint("registration_endpoint")?),
        None => None,
    };
    let revocation_endpoint = match field("revocation_endpoint") {
        Some(_) => Some(endpoint("revocation_endpoint")?),
        None => None,
    };
    Ok(AuthServer {
        issuer: found,
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        scopes_supported: strings(&metadata["scopes_supported"]),
        auth_methods: strings(&metadata["token_endpoint_auth_methods_supported"]),
        iss_supported: metadata["authorization_response_iss_parameter_supported"] == true,
        revocation_endpoint,
    })
}

/// 401 を返したサーバーの、ログインの先を見つけます。
pub(crate) async fn discover(
    http: &reqwest::Client,
    server_url: &str,
    www_authenticate: Option<&str>,
    config: &OAuthConfig,
) -> Result<Discovery, AuthError> {
    let server = Url::parse(server_url).map_err(|_| AuthError::InvalidServerUrl)?;
    if !secure_endpoint(server_url) {
        return Err(AuthError::InsecureServer);
    }
    let challenge = www_authenticate.map(parse_challenge).unwrap_or_default();
    let server_key = resource_key(server_url);
    let mut resource_urls = Vec::new();
    // 示されたメタデータの URL も、同じサイトか安全な宛先のときだけ読む。
    if let Some(url) = &challenge.resource_metadata
        && secure_endpoint(url)
    {
        resource_urls.push(url.clone());
    }
    resource_urls.extend(protected_resource_urls(server_url));
    let mut resource_metadata = None;
    for url in &resource_urls {
        if let Some(metadata) = get_json(http, url).await {
            resource_metadata = Some(metadata);
            break;
        }
    }
    let mut resource = server_key.clone();
    let (issuer, resource_scopes) = match &resource_metadata {
        Some(metadata) => {
            // RFC 9728: メタデータの resource は、つないだサーバーを指していなければならない。
            // 実際のサーバーはパスを省いた URL を返すことが多いので、パスの区切りの前方一致で受けます。
            if let Some(found) = metadata["resource"].as_str() {
                if !covers(found, &server_key) {
                    return Err(AuthError::ResourceMismatch {
                        found: found.to_owned(),
                    });
                }
                resource = found.to_owned();
            }
            let issuer = strings(&metadata["authorization_servers"])
                .into_iter()
                .next()
                .ok_or(AuthError::NoAuthorizationServer)?;
            (issuer, strings(&metadata["scopes_supported"]))
        }
        // 古い版の仕様（2025-03-26）: メタデータが無ければ、サーバーの origin を認可サーバーとみなす。
        None => (server.origin().ascii_serialization(), Vec::new()),
    };
    let metadata_urls = match &config.auth_server_metadata_url {
        Some(url) => vec![url.clone()],
        None => auth_server_urls(&issuer),
    };
    let mut auth = Err(AuthError::MetadataUnavailable {
        issuer: issuer.clone(),
    });
    for url in &metadata_urls {
        if let Some(metadata) = get_json(http, url).await {
            // 設定で URL を決めたときは、そこに書かれた issuer を使う。
            let expected = if config.auth_server_metadata_url.is_some() {
                metadata["issuer"].as_str().unwrap_or_default().to_owned()
            } else {
                issuer.clone()
            };
            auth = read_auth_server(&metadata, &expected);
            break;
        }
    }
    let auth = auth?;
    let more_scope = challenge.error.as_deref() == Some(INSUFFICIENT_SCOPE);
    let mut scope = challenge
        .scope
        .or_else(|| config.scopes.clone())
        .or_else(|| (!resource_scopes.is_empty()).then(|| resource_scopes.join(" ")));
    // スコープが足りない（403）ときは、今のトークンのスコープと求められたスコープを合わせて（和にして）求める
    // （求めた物だけにすると、今できていた操作のスコープを失うため）。広げる上限は設けない
    // （人がカードとブラウザの同意の画面で見る）。
    if more_scope && let Some(current) = load_tokens(server_url).and_then(|tokens| tokens.scope) {
        scope = Some(union_scopes(&current, scope.as_deref().unwrap_or_default()));
    }
    if auth
        .scopes_supported
        .iter()
        .any(|item| item == OFFLINE_SCOPE)
    {
        scope = Some(union_scopes(
            scope.as_deref().unwrap_or_default(),
            OFFLINE_SCOPE,
        ));
    }
    Ok(Discovery {
        resource,
        auth,
        scope,
    })
}

/// 空白区切りのスコープの和（`first` の順のあとに、`second` の新しい物を足す）。
fn union_scopes(first: &str, second: &str) -> String {
    let mut scopes: Vec<&str> = Vec::new();
    for scope in first.split_whitespace().chain(second.split_whitespace()) {
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    scopes.join(" ")
}

fn random_text(bytes: usize) -> Result<String, AuthError> {
    use ring::rand::SecureRandom;
    let mut buffer = vec![0u8; bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| AuthError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(buffer))
}

/// PKCE の `code_challenge`（S256）。
fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// `application/x-www-form-urlencoded` の形に符号化します（Basic 認証の ID と secret。RFC 6749 の 2.3.1）。
fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._*".contains(&byte) {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// トークンの受け口での、クライアントの確かめ方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientAuth {
    /// 公開クライアント（secret なし）。`client_id` を本文に入れる。
    None,
    /// `client_secret_basic`（Authorization: Basic）。
    Basic,
    /// `client_secret_post`（本文に secret）。
    Post,
}

impl ClientAuth {
    /// secret を持つときは、認可サーバーが `client_secret_post` だけを出していれば Post、ほかは Basic（OAuth の既定）。
    fn choose(has_secret: bool, methods: &[String]) -> Self {
        if !has_secret {
            return Self::None;
        }
        let has = |name: &str| methods.iter().any(|method| method == name);
        if has(POST_METHOD) && !has(BASIC_METHOD) {
            Self::Post
        } else {
            Self::Basic
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Basic => BASIC_METHOD,
            Self::Post => POST_METHOD,
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        [Self::None, Self::Basic, Self::Post]
            .into_iter()
            .find(|auth| auth.id() == id)
    }
}

/// 使うクライアント（登録した物か、設定で決めた物）。
#[derive(Clone, PartialEq, Eq)]
struct ClientInfo {
    id: String,
    secret: Option<String>,
    auth: ClientAuth,
    redirect_uri: String,
}

impl std::fmt::Debug for ClientInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientInfo")
            .field("id", &self.id)
            .field("secret", &self.secret.as_ref().map(|_| "<hidden>"))
            .field("auth", &self.auth)
            .field("redirect_uri", &self.redirect_uri)
            .finish()
    }
}

impl ClientInfo {
    fn to_json(&self) -> Value {
        let mut value = self.public_json();
        value["client_secret"] = json!(self.secret);
        value
    }

    /// secret を除いた形（トークンの JSON に入れる物。secret は置き場から、使うたびに読みます）。
    fn public_json(&self) -> Value {
        json!({ "v": STORE_VERSION, "client_id": self.id,
            "auth": self.auth.id(), "redirect_uri": self.redirect_uri })
    }

    fn from_json(value: &Value) -> Option<Self> {
        (value["v"].as_u64() == Some(STORE_VERSION)).then_some(())?;
        Some(Self {
            id: value["client_id"].as_str()?.to_owned(),
            secret: value["client_secret"].as_str().map(str::to_owned),
            auth: ClientAuth::from_id(value["auth"].as_str()?)?,
            redirect_uri: value["redirect_uri"].as_str()?.to_owned(),
        })
    }

    /// トークンの受け口への依頼に、クライアントを付けます。
    fn apply(
        &self,
        request: reqwest::RequestBuilder,
        form: &mut Vec<(&'static str, String)>,
    ) -> reqwest::RequestBuilder {
        match (self.auth, &self.secret) {
            (ClientAuth::Basic, Some(secret)) => {
                let pair = format!("{}:{}", form_encode(&self.id), form_encode(secret));
                request.header(
                    reqwest::header::AUTHORIZATION,
                    format!("Basic {}", STANDARD.encode(pair)),
                )
            }
            (ClientAuth::Post, Some(secret)) => {
                form.push(("client_id", self.id.clone()));
                form.push(("client_secret", secret.clone()));
                request
            }
            _ => {
                form.push(("client_id", self.id.clone()));
                request
            }
        }
    }
}

fn redirect_uri(host: &str, port: u16) -> String {
    format!("http://{host}:{port}{CALLBACK_PATH}")
}

fn redirect_port(uri: &str) -> Option<u16> {
    Url::parse(uri).ok()?.port()
}

/// キーチェーンに置くトークン。
#[derive(Clone, PartialEq, Eq)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    /// 期限（UNIX 時刻の秒）。分からなければ `None`。
    expires_at: Option<u64>,
    /// 認められたスコープ（答えに無ければ、求めたスコープ）。
    scope: Option<String>,
    issuer: String,
    token_endpoint: String,
    /// 取り消しの受け口（RFC 7009）。
    revocation: Revocation,
    resource: String,
    client: ClientInfo,
}

/// トークンと一緒に覚える、取り消しの受け口。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Revocation {
    /// 覚えていない（受け口を覚える前の版で置いたトークン）。
    Unknown,
    /// 認可サーバーが受け口を出していない。
    Absent,
    Endpoint(String),
}

impl Revocation {
    fn of(endpoint: Option<&str>) -> Self {
        match endpoint {
            Some(endpoint) => Self::Endpoint(endpoint.to_owned()),
            None => Self::Absent,
        }
    }

    /// JSON の値（`Unknown` は書かない＝キーが無い、`Absent` は null）。
    fn to_json(&self) -> Option<Value> {
        match self {
            Self::Unknown => None,
            Self::Absent => Some(Value::Null),
            Self::Endpoint(endpoint) => Some(json!(endpoint)),
        }
    }

    fn from_json(value: Option<&Value>) -> Self {
        match value {
            None => Self::Unknown,
            Some(Value::String(endpoint)) => Self::Endpoint(endpoint.clone()),
            Some(_) => Self::Absent,
        }
    }
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("access_token", &"<hidden>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<hidden>"),
            )
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .field("issuer", &self.issuer)
            .field("token_endpoint", &self.token_endpoint)
            .field("revocation", &self.revocation)
            .field("resource", &self.resource)
            .field("client", &self.client)
            .finish()
    }
}

impl Tokens {
    fn to_json(&self) -> Value {
        let mut value = json!({
            "v": STORE_VERSION,
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "expires_at": self.expires_at,
            "scope": self.scope,
            "issuer": self.issuer,
            "token_endpoint": self.token_endpoint,
            "resource": self.resource,
            "client": self.client.public_json(),
        });
        if let Some(revocation) = self.revocation.to_json() {
            value[REVOCATION_KEY] = revocation;
        }
        value
    }

    fn from_json(value: &Value) -> Option<Self> {
        (value["v"].as_u64() == Some(STORE_VERSION)).then_some(())?;
        Some(Self {
            access_token: value["access_token"].as_str()?.to_owned(),
            refresh_token: value["refresh_token"].as_str().map(str::to_owned),
            expires_at: value["expires_at"].as_u64(),
            scope: value["scope"].as_str().map(str::to_owned),
            issuer: value["issuer"].as_str()?.to_owned(),
            token_endpoint: value["token_endpoint"].as_str()?.to_owned(),
            revocation: Revocation::from_json(value.get(REVOCATION_KEY)),
            resource: value["resource"].as_str()?.to_owned(),
            // secret はトークンの JSON に持たない（入っていても使わない）。
            client: ClientInfo {
                secret: None,
                ..ClientInfo::from_json(&value["client"])?
            },
        })
    }

    fn expires_soon(&self, now: u64) -> bool {
        self.expires_at
            .is_some_and(|at| now + REFRESH_MARGIN_SECS >= at)
    }
}

fn token_account(server_url: &str) -> String {
    format!("{TOKEN_ACCOUNT}{}", resource_key(server_url))
}

fn client_account(issuer: &str) -> String {
    format!("{CLIENT_ACCOUNT}{issuer}")
}

fn secret_account(issuer: &str, client_id: &str) -> String {
    format!("{SECRET_ACCOUNT}{issuer}#{client_id}")
}

/// クライアントの secret を、その置き場から読みます（前もって決めた物は secret の置き場、登録した物は登録の置き場）。
fn stored_secret(issuer: &str, client_id: &str) -> Option<String> {
    crate::provider::saved_key(&secret_account(issuer, client_id)).or_else(|| {
        load_json(&client_account(issuer), ClientInfo::from_json)
            .filter(|client| client.id == client_id)
            .and_then(|client| client.secret)
    })
}

fn load_json<T>(account: &str, read: impl Fn(&Value) -> Option<T>) -> Option<T> {
    let text = crate::provider::saved_key(account)?;
    read(&serde_json::from_str(&text).ok()?)
}

fn load_tokens(server_url: &str) -> Option<Tokens> {
    load_json(&token_account(server_url), Tokens::from_json)
}

fn save_tokens(server_url: &str, tokens: &Tokens) -> Result<(), AuthError> {
    crate::provider::save_key(&token_account(server_url), &tokens.to_json().to_string())
        .map_err(|_| AuthError::Keychain)
}

fn remove_tokens(server_url: &str) {
    let _ = crate::provider::remove_key(&token_account(server_url));
}

/// 前もって決めたクライアントの secret を、キーチェーンに置きます（空なら消します）。
pub(crate) fn save_client_secret(
    issuer: &str,
    client_id: &str,
    secret: &str,
) -> Result<(), AuthError> {
    let account = secret_account(issuer, client_id);
    if secret.is_empty() {
        let _ = crate::provider::remove_key(&account);
        return Ok(());
    }
    crate::provider::save_key(&account, secret).map_err(|_| AuthError::Keychain)
}

/// 前もって決めたクライアントの secret を置いてあるか。
pub(crate) fn has_client_secret(issuer: &str, client_id: &str) -> bool {
    crate::provider::saved_key(&secret_account(issuer, client_id)).is_some()
}

/// サーバーの URL ごとの錠。セッションをまたいで、同じトークンを 2 回更新しないようにします。
static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

fn server_lock(server_url: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.entry(resource_key(server_url)).or_default().clone()
}

/// サーバーの URL ごとの、ログインが済んだ数（このアプリの中で）。あるエージェントでログインが済んだら、
/// 同じ URL のログインを待っているほかのエージェントの待ちも外すために使います（1 回のログインで済む）。
static SIGN_INS: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);

fn signed_in(server_url: &str) {
    let mut sign_ins = SIGN_INS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *sign_ins.entry(resource_key(server_url)).or_default() += 1;
}

/// このサーバーの URL で、ログインが済んだ数。待ち始めたときの数より増えていれば、どこかでログインが済んでいます。
pub(crate) fn sign_in_count(server_url: &str) -> u64 {
    SIGN_INS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&resource_key(server_url))
        .copied()
        .unwrap_or_default()
}

/// トークンの受け口の答え。
enum TokenReply {
    Granted(Value),
    /// 認可サーバーが断った（`invalid_grant` など）。
    Rejected(AuthError),
    /// 届かなかったか、認可サーバーの具合が悪い。
    Unreachable(AuthError),
}

async fn post_token(
    http: &reqwest::Client,
    endpoint: &str,
    client: &ClientInfo,
    mut form: Vec<(&'static str, String)>,
) -> TokenReply {
    let request = client.apply(
        http.post(endpoint).header("accept", "application/json"),
        &mut form,
    );
    let Ok(response) = request.form(&form).send().await else {
        return TokenReply::Unreachable(AuthError::Unreachable);
    };
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    if status.is_success() && body["access_token"].is_string() {
        let kind = body["token_type"].as_str().unwrap_or("Bearer");
        if !kind.eq_ignore_ascii_case("bearer") {
            return TokenReply::Rejected(AuthError::NotBearer);
        }
        return TokenReply::Granted(body);
    }
    // 説明だけを返す（本文そのものはトークンを含みうるので出さない）。
    let error = AuthError::TokenRejected {
        status: status.as_u16(),
        error: crate::tools::truncate_chars(
            body["error"].as_str().unwrap_or("unknown_error"),
            MAX_ERROR_CHARS,
        ),
        description: crate::tools::truncate_chars(
            body["error_description"].as_str().unwrap_or_default(),
            MAX_ERROR_CHARS,
        ),
    };
    if status.is_server_error() || status.is_redirection() {
        TokenReply::Unreachable(error)
    } else {
        TokenReply::Rejected(error)
    }
}

/// トークンの受け口の答えから、置くトークンを作ります。
struct Grant<'a> {
    previous_refresh: Option<String>,
    requested_scope: Option<String>,
    issuer: &'a str,
    token_endpoint: &'a str,
    revocation: Revocation,
    resource: &'a str,
    client: &'a ClientInfo,
}

impl Grant<'_> {
    fn tokens(self, body: &Value) -> Tokens {
        Tokens {
            access_token: body["access_token"].as_str().unwrap_or_default().to_owned(),
            // 新しい更新トークンが来れば置き換え（rotation）、来なければ前の物を使い続ける。
            refresh_token: body["refresh_token"]
                .as_str()
                .map(str::to_owned)
                .or(self.previous_refresh),
            expires_at: body["expires_in"].as_u64().map(|secs| now_secs() + secs),
            scope: body["scope"]
                .as_str()
                .map(str::to_owned)
                .or(self.requested_scope),
            issuer: self.issuer.to_owned(),
            token_endpoint: self.token_endpoint.to_owned(),
            revocation: self.revocation,
            resource: self.resource.to_owned(),
            client: self.client.clone(),
        }
    }
}

/// 更新トークンで更新します。断られたら、持っているトークンを消します。
async fn refresh(http: &reqwest::Client, server_url: &str, tokens: &Tokens) -> Option<Tokens> {
    let refresh_token = tokens.refresh_token.clone()?;
    let form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh_token.clone()),
        ("resource", tokens.resource.clone()),
    ];
    // secret はトークンの JSON に無いので、置き場から読んで付ける。
    let client = ClientInfo {
        secret: stored_secret(&tokens.issuer, &tokens.client.id),
        ..tokens.client.clone()
    };
    match post_token(http, &tokens.token_endpoint, &client, form).await {
        TokenReply::Granted(body) => {
            let new = Grant {
                previous_refresh: Some(refresh_token),
                requested_scope: tokens.scope.clone(),
                issuer: &tokens.issuer,
                token_endpoint: &tokens.token_endpoint,
                revocation: tokens.revocation.clone(),
                resource: &tokens.resource,
                client: &tokens.client,
            }
            .tokens(&body);
            save_tokens(server_url, &new).ok()?;
            Some(new)
        }
        TokenReply::Rejected(_) => {
            remove_tokens(server_url);
            None
        }
        TokenReply::Unreachable(_) => None,
    }
}

/// このサーバーのトークンが、`wanted`（空白区切りのスコープ）をすべて含むか。求める物が無ければ、トークンがあれば足ります。
/// トークンのスコープが分からないときは、含むとはみなしません（スコープが足りない待ちを、早まって外さないため）。
pub(crate) fn token_covers(server_url: &str, wanted: Option<&str>) -> bool {
    let Some(tokens) = load_tokens(server_url) else {
        return false;
    };
    let Some(wanted) = wanted else {
        return true;
    };
    let Some(granted) = tokens.scope else {
        return false;
    };
    let granted: Vec<&str> = granted.split_whitespace().collect();
    wanted
        .split_whitespace()
        .all(|scope| granted.contains(&scope))
}

/// このサーバーのトークンをキーチェーンに持っているか（設定の画面の「ログアウト」を出すか）。
pub(crate) fn has_tokens(server_url: &str) -> bool {
    load_tokens(server_url).is_some()
}

/// いま持っているアクセストークン（サーバーが文に書き返したときに伏せるため。更新はしない）。
pub(crate) fn current_access_token(server_url: &str) -> Option<String> {
    load_tokens(server_url).map(|tokens| tokens.access_token)
}

/// ログアウトの結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LogoutOutcome {
    /// トークンを持っていなかった。
    NotSignedIn,
    /// 認可サーバーで取り消し、手元のトークンも消した。
    Revoked,
    /// 認可サーバーに取り消しの受け口が無いので、手元のトークンだけを消した。
    NoRevocation,
    /// 取り消しの受け口を覚えていない（受け口を覚える前の版で置いた）トークンなので、手元のトークンだけを消した。
    RevocationUnknown,
    /// 認可サーバーでの取り消しはできなかったが（届かない・時間切れ・断られた）、手元のトークンは消した。
    RevokeFailed(AuthError),
}

/// 取り消しの 1 回のやり取りを待つ長さ。
const REVOKE_TIMEOUT: Duration = EXCHANGE_TIMEOUT;

/// ログアウトします。取り消しの受け口があれば、更新トークンとアクセストークンを取り消し（RFC 7009）、
/// 取り消せても取り消せなくても、手元のトークンは消します。
pub(crate) async fn logout(server_url: &str) -> LogoutOutcome {
    logout_within(server_url, REVOKE_TIMEOUT).await
}

/// `logout` の、取り消しを待つ長さを決められる形（テストでは短くします）。
async fn logout_within(server_url: &str, limit: Duration) -> LogoutOutcome {
    let lock = server_lock(server_url);
    let _guard = lock.lock().await;
    let Some(tokens) = load_tokens(server_url) else {
        return LogoutOutcome::NotSignedIn;
    };
    let outcome = match (&tokens.revocation, exchange_client()) {
        (Revocation::Unknown, _) => LogoutOutcome::RevocationUnknown,
        (Revocation::Absent, _) => LogoutOutcome::NoRevocation,
        (Revocation::Endpoint(_), Err(error)) => LogoutOutcome::RevokeFailed(error),
        (Revocation::Endpoint(endpoint), Ok(http)) => {
            let client = ClientInfo {
                secret: stored_secret(&tokens.issuer, &tokens.client.id),
                ..tokens.client.clone()
            };
            // 更新トークンを先に取り消す（取り消すと、それから出たアクセストークンも消すサーバーが多い）。
            let mut pairs = Vec::new();
            if let Some(refresh) = &tokens.refresh_token {
                pairs.push((refresh.clone(), "refresh_token"));
            }
            pairs.push((tokens.access_token.clone(), "access_token"));
            let mut failure = None;
            for (token, hint) in pairs {
                let form = vec![("token", token), ("token_type_hint", hint.to_owned())];
                let revoked = tokio::time::timeout(limit, revoke(&http, endpoint, &client, form))
                    .await
                    .unwrap_or(Err(AuthError::TimedOut));
                if let Err(error) = revoked {
                    failure.get_or_insert(error);
                }
            }
            match failure {
                None => LogoutOutcome::Revoked,
                Some(error) => LogoutOutcome::RevokeFailed(error),
            }
        }
    };
    remove_tokens(server_url);
    outcome
}

/// 取り消しの受け口に 1 つ送ります。RFC 7009 では、知らないトークンにも 200 を返すので、200 なら取り消せた扱いです。
async fn revoke(
    http: &reqwest::Client,
    endpoint: &str,
    client: &ClientInfo,
    mut form: Vec<(&'static str, String)>,
) -> Result<(), AuthError> {
    let request = client.apply(http.post(endpoint), &mut form);
    let response = request
        .form(&form)
        .send()
        .await
        .map_err(|_| AuthError::Unreachable)?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    Err(AuthError::TokenRejected {
        status: status.as_u16(),
        error: crate::tools::truncate_chars(
            body["error"].as_str().unwrap_or("unknown_error"),
            MAX_ERROR_CHARS,
        ),
        description: crate::tools::truncate_chars(
            body["error_description"].as_str().unwrap_or_default(),
            MAX_ERROR_CHARS,
        ),
    })
}

/// サーバーに送るときの `Authorization` を受け持ちます（つながりごとに 1 つ）。
#[derive(Debug)]
pub(crate) struct Credentials {
    server_url: String,
    http: reqwest::Client,
}

impl Credentials {
    /// https か手元のサーバーにだけ作ります（ほかにはトークンを送らない）。
    pub(crate) fn new(server_url: &str) -> Option<Self> {
        if !secure_endpoint(server_url) {
            return None;
        }
        Some(Self {
            server_url: server_url.to_owned(),
            http: exchange_client().ok()?,
        })
    }

    /// いま持っているアクセストークン（更新も削除もしない）。サーバーからの知らせを受ける GET の流れで使います
    /// （更新や、断られたときの削除は、POST の依頼の `bearer`・`renew` に任せる）。
    pub(crate) fn current(&self) -> Option<String> {
        load_tokens(&self.server_url).map(|tokens| tokens.access_token)
    }

    /// いま送るアクセストークン。期限が近ければ先に更新します。持っていなければ `None`。
    pub(crate) async fn bearer(&self) -> Option<String> {
        let tokens = load_tokens(&self.server_url)?;
        if !tokens.expires_soon(now_secs()) {
            return Some(tokens.access_token);
        }
        let lock = server_lock(&self.server_url);
        let _guard = lock.lock().await;
        // 待つ間に、ほかのセッションが更新したかもしれない。
        let tokens = load_tokens(&self.server_url)?;
        if !tokens.expires_soon(now_secs()) {
            return Some(tokens.access_token);
        }
        match refresh(&self.http, &self.server_url, &tokens).await {
            Some(new) => Some(new.access_token),
            // 更新トークンが無いか届かないときは、期限の近い物をそのまま試す（401 なら要ログインになる）。
            None => load_tokens(&self.server_url).map(|tokens| tokens.access_token),
        }
    }

    /// `rejected` を送って 401 を受けたあとの、新しいアクセストークン。更新できなければ `None`。
    pub(crate) async fn renew(&self, rejected: &str) -> Option<String> {
        let lock = server_lock(&self.server_url);
        let _guard = lock.lock().await;
        let tokens = load_tokens(&self.server_url)?;
        if tokens.access_token != rejected {
            return Some(tokens.access_token);
        }
        match refresh(&self.http, &self.server_url, &tokens).await {
            Some(new) => Some(new.access_token),
            None => {
                // 更新トークンが無ければ、そのトークンはもう使えない。断られたときは `refresh` が消している。
                // 認可サーバーに届かなかっただけなら、残して次に試す。
                if tokens.refresh_token.is_none() {
                    remove_tokens(&self.server_url);
                }
                None
            }
        }
    }
}

/// ログインの戻りのページの文（画面の言葉で）。
#[derive(Clone, Debug)]
pub(crate) struct LoginPage {
    pub done: String,
    pub failed: String,
}

/// ログインで待つ長さ（テストでは短くします）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LoginLimits {
    /// ブラウザでのログインを待つ長さ。
    pub wait: Duration,
    /// 戻りの受け口で、1 本のつながりから依頼の頭を読む長さ。
    pub callback_read: Duration,
}

impl Default for LoginLimits {
    fn default() -> Self {
        Self {
            wait: LOGIN_WAIT,
            callback_read: CALLBACK_READ_TIMEOUT,
        }
    }
}

/// 認可サーバーに登録するか、登録済みの物・設定の物を使います。
async fn client_for(
    http: &reqwest::Client,
    auth: &AuthServer,
    config: &OAuthConfig,
    port: u16,
) -> Result<ClientInfo, AuthError> {
    if let Some(id) = &config.client_id {
        let secret = crate::provider::saved_key(&secret_account(&auth.issuer, id));
        return Ok(ClientInfo {
            id: id.clone(),
            auth: ClientAuth::choose(secret.is_some(), &auth.auth_methods),
            secret,
            redirect_uri: redirect_uri(config.redirect_host.host(), port),
        });
    }
    let uri = redirect_uri(RedirectHost::Loopback.host(), port);
    let account = client_account(&auth.issuer);
    if let Some(saved) = load_json(&account, ClientInfo::from_json)
        && saved.redirect_uri == uri
    {
        return Ok(saved);
    }
    let endpoint = auth
        .registration_endpoint
        .as_deref()
        .ok_or(AuthError::RegistrationUnsupported)?;
    let response = http
        .post(endpoint)
        .json(&json!({
            "client_name": CLIENT_NAME,
            "redirect_uris": [uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }))
        .send()
        .await
        .map_err(|_| AuthError::RegistrationFailed { status: None })?;
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    let id = body["client_id"]
        .as_str()
        .filter(|_| status.is_success())
        .ok_or(AuthError::RegistrationFailed {
            status: Some(status.as_u16()),
        })?;
    let secret = body["client_secret"].as_str().map(str::to_owned);
    let client = ClientInfo {
        id: id.to_owned(),
        auth: ClientAuth::choose(secret.is_some(), &auth.auth_methods),
        secret,
        redirect_uri: uri,
    };
    crate::provider::save_key(&account, &client.to_json().to_string())
        .map_err(|_| AuthError::Keychain)?;
    Ok(client)
}

/// 戻り先の受け口を開きます。覚えたポート → 設定のポート → 空きポートの順に試します。
async fn bind_callback(
    auth: &AuthServer,
    config: &OAuthConfig,
) -> Result<(TcpListener, Option<TcpListener>), AuthError> {
    let saved_port = if config.client_id.is_none() {
        load_json(&client_account(&auth.issuer), ClientInfo::from_json)
            .and_then(|client| redirect_port(&client.redirect_uri))
    } else {
        None
    };
    let mut ports: Vec<u16> = saved_port.into_iter().collect();
    ports.extend(config.callback_port);
    // 前もって決めた ID は戻り先も登録済みなので、決めたポート以外では受けられない。
    if config.client_id.is_none() || config.callback_port.is_none() {
        ports.push(0);
    }
    for port in ports {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            // localhost が IPv6（::1）に解ける機械のために、同じポートで ::1 も受ける（開けなくてもよい）。
            let v6 =
                if config.client_id.is_some() && config.redirect_host == RedirectHost::Localhost {
                    let port = listener
                        .local_addr()
                        .map(|addr| addr.port())
                        .unwrap_or(port);
                    TcpListener::bind(("::1", port)).await.ok()
                } else {
                    None
                };
            return Ok((listener, v6));
        }
    }
    Err(AuthError::CallbackUnavailable)
}

/// 戻りの依頼の頭から、パスとクエリを読みます。`limit` のうちに読めなければ `None`。
async fn read_target(stream: &mut TcpStream, limit: Duration) -> Option<String> {
    let read = async {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 || buffer.len() + read > MAX_CALLBACK_BYTES {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        Some(buffer)
    };
    let buffer = tokio::time::timeout(limit, read).await.ok()??;
    let text = String::from_utf8_lossy(&buffer);
    let line = text.lines().next()?;
    let mut parts = line.split(' ');
    (parts.next()? == "GET").then_some(())?;
    parts.next().map(str::to_owned)
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

async fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>tanacode-ex</title><p style=\"font-family:sans-serif\">{}</p>",
        escape_html(message)
    );
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// 戻りで届いた物。
enum Callback {
    Code(String),
    Error(AuthError),
}

/// 戻りの受け口。落とすと閉じ、`closed` があれば閉じたことを知らせます。
struct CallbackListeners {
    main: TcpListener,
    /// `localhost` が IPv6（::1）に解ける機械のための、同じポートの受け口。
    v6: Option<TcpListener>,
    closed: Option<oneshot::Sender<()>>,
}

impl Drop for CallbackListeners {
    fn drop(&mut self) {
        if let Some(closed) = self.closed.take() {
            let _ = closed.send(());
        }
    }
}

/// 正しい `state` の戻りが来るまで受けます。ほかのパスや合わない `state` は答えて捨てます。
/// 返ると（やめて、この仕事を落としたときも）受け口を閉じます（1 回だけ受ける）。
async fn wait_callback(
    listeners: CallbackListeners,
    state: &str,
    auth: &AuthServer,
    page: &LoginPage,
    read_limit: Duration,
) -> (Callback, TcpStream) {
    let main = &listeners.main;
    let v6 = &listeners.v6;
    loop {
        let accepted = match &v6 {
            Some(v6) => tokio::select! {
                accepted = main.accept() => accepted,
                accepted = v6.accept() => accepted,
            },
            None => main.accept().await,
        };
        let Ok((mut stream, _)) = accepted else {
            continue;
        };
        let Some(target) = read_target(&mut stream, read_limit).await else {
            continue;
        };
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
            respond(&mut stream, "400 Bad Request", &page.failed).await;
            continue;
        };
        if url.path() != CALLBACK_PATH {
            respond(&mut stream, "404 Not Found", "").await;
            continue;
        }
        let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
        if query.get("state").map(String::as_str) != Some(state) {
            respond(&mut stream, "400 Bad Request", &page.failed).await;
            continue;
        }
        // RFC 9207: iss があればログインした認可サーバーと同じでなければならず、出すと言っているなら無ければならない。
        match query.get("iss") {
            Some(iss) if !same_url(iss, &auth.issuer) => {
                return (Callback::Error(AuthError::ResponseIssuerMismatch), stream);
            }
            None if auth.iss_supported => {
                return (Callback::Error(AuthError::ResponseIssuerMissing), stream);
            }
            _ => {}
        }
        if let Some(error) = query.get("error") {
            let description = query
                .get("error_description")
                .map(|text| crate::tools::truncate_chars(text, MAX_ERROR_CHARS))
                .unwrap_or_default();
            let error = AuthError::Denied {
                error: crate::tools::truncate_chars(error, MAX_ERROR_CHARS),
                description,
            };
            return (Callback::Error(error), stream);
        }
        match query.get("code") {
            Some(code) if !code.is_empty() => return (Callback::Code(code.clone()), stream),
            _ => respond(&mut stream, "400 Bad Request", &page.failed).await,
        }
    }
}

/// ログインを始めるのに要る物。
pub(crate) struct LoginRequest<'a> {
    pub server_url: &'a str,
    pub discovery: &'a Discovery,
    pub config: &'a OAuthConfig,
    pub page: &'a LoginPage,
    pub limits: LoginLimits,
    /// 届くか送り手が落ちたら、やめます（「やめる」）。
    pub cancel: oneshot::Receiver<()>,
    /// 前もって結んだ戻りの受け口（`127.0.0.1:0` で結んだ物を、そのまま使います）。
    /// 無ければ、ここで結びます（覚えたポート → 設定のポート → 空きポート）。
    pub listener: Option<TcpListener>,
    /// 戻りの受け口を閉じたら知らせる口（無くてよい）。
    pub closed: Option<oneshot::Sender<()>>,
}

/// やめる口に届いたか、送り手が落ちたか（どちらも「やめた」）。
fn cancelled(cancel: &mut oneshot::Receiver<()>) -> bool {
    !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

/// ブラウザでログインし、トークンをキーチェーンに置きます。`open` に認可の URL を渡すので、ブラウザで開いてください。
/// URL には PKCE の challenge と state が入るので、開く以外に使わない（ログや会話に出さない）でください。
pub(crate) async fn login(
    request: LoginRequest<'_>,
    open: impl FnOnce(String),
) -> Result<(), AuthError> {
    let LoginRequest {
        server_url,
        discovery,
        config,
        page,
        limits,
        mut cancel,
        listener,
        closed,
    } = request;
    if !secure_endpoint(server_url) {
        return Err(AuthError::InsecureServer);
    }
    let http = exchange_client()?;
    let auth = &discovery.auth;
    let (main, v6) = match listener {
        Some(listener) => (listener, None),
        None => bind_callback(auth, config).await?,
    };
    let listeners = CallbackListeners { main, v6, closed };
    let port = listeners
        .main
        .local_addr()
        .map_err(|_| AuthError::CallbackUnavailable)?
        .port();
    let client = client_for(&http, auth, config, port).await?;
    let verifier = random_text(VERIFIER_BYTES)?;
    let state = random_text(STATE_BYTES)?;
    let mut url =
        Url::parse(&auth.authorization_endpoint).map_err(|_| AuthError::MissingEndpoint {
            field: "authorization_endpoint",
        })?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client.id)
            .append_pair("redirect_uri", &client.redirect_uri)
            .append_pair("code_challenge", &code_challenge(&verifier))
            .append_pair("code_challenge_method", PKCE_METHOD)
            .append_pair("state", &state)
            .append_pair("resource", &discovery.resource);
        if let Some(scope) = &discovery.scope {
            query.append_pair("scope", scope);
        }
    }
    // 登録の間にやめていたら、ブラウザを開かない。
    if cancelled(&mut cancel) {
        return Err(AuthError::Cancelled);
    }
    open(url.to_string());
    let waited = tokio::select! {
        waited = tokio::time::timeout(
            limits.wait,
            wait_callback(listeners, &state, auth, page, limits.callback_read),
        ) => waited,
        _ = &mut cancel => return Err(AuthError::Cancelled),
    };
    let (callback, mut stream) = waited.map_err(|_| AuthError::TimedOut)?;
    let code = match callback {
        Callback::Code(code) => code,
        Callback::Error(error) => {
            respond(&mut stream, "400 Bad Request", &page.failed).await;
            return Err(error);
        }
    };
    let form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code),
        ("redirect_uri", client.redirect_uri.clone()),
        ("code_verifier", verifier),
        ("resource", discovery.resource.clone()),
    ];
    let reply = tokio::select! {
        reply = post_token(&http, &auth.token_endpoint, &client, form) => reply,
        _ = &mut cancel => {
            respond(&mut stream, "200 OK", &page.failed).await;
            return Err(AuthError::Cancelled);
        }
    };
    // やめたあとに、トークンだけが置かれる形を作らない（画面は「ログインが要る」のままなので）。
    if cancelled(&mut cancel) {
        respond(&mut stream, "200 OK", &page.failed).await;
        return Err(AuthError::Cancelled);
    }
    let result = match reply {
        TokenReply::Granted(body) => {
            let tokens = Grant {
                previous_refresh: None,
                requested_scope: discovery.scope.clone(),
                issuer: &auth.issuer,
                token_endpoint: &auth.token_endpoint,
                revocation: Revocation::of(auth.revocation_endpoint.as_deref()),
                resource: &discovery.resource,
                client: &client,
            }
            .tokens(&body);
            // 更新・ログアウトと重ならないよう、URL ごとの錠の中で置く。錠を待つ間に「やめる」を押されたら止め、
            // 錠を取ったあとにも、もう一度やめたかを確かめる（やめたのにトークンだけが置かれる形を作らない）。
            let lock = server_lock(server_url);
            let guard = tokio::select! {
                guard = lock.lock() => Some(guard),
                _ = &mut cancel => None,
            };
            match guard {
                Some(_guard) if !cancelled(&mut cancel) => {
                    save_tokens(server_url, &tokens).inspect(|()| signed_in(server_url))
                }
                _ => Err(AuthError::Cancelled),
            }
        }
        TokenReply::Rejected(error) | TokenReply::Unreachable(error) => Err(error),
    };
    let message = if result.is_ok() {
        &page.done
    } else {
        &page.failed
    };
    respond(&mut stream, "200 OK", message).await;
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::{get, post},
    };

    /// 偽の認可サーバーのメタデータの変え方。
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) enum Metadata {
        #[default]
        Normal,
        WrongIssuer,
        /// トークンの受け口が https でない外の宛先。
        InsecureToken,
        /// `code_challenge_methods_supported` が無い。
        NoPkceField,
        /// `plain` だけ。
        PlainOnly,
        /// 戻りに iss を付けると言う。
        IssSupported,
        /// 登録の受け口が無く、`client_secret_basic` を受ける。
        PreRegistered,
    }

    /// 手元の偽の認可サーバーと MCP サーバー。発行したトークンと、受けた依頼を覚えます。
    #[derive(Default)]
    pub(crate) struct Fake {
        pub base: Mutex<String>,
        pub metadata: Mutex<Metadata>,
        /// 認可の URL で受けた `code_challenge`。
        challenge: Mutex<Option<String>>,
        /// いま通るアクセストークンと、受け付ける更新トークン。
        pub access: Mutex<String>,
        pub refresh: Mutex<String>,
        /// 発行の数（名前を変えるため）。
        issued: Mutex<u32>,
        /// MCP の依頼で受けた Authorization。
        pub seen: Mutex<Vec<String>>,
        /// トークンの受け口で受けた grant_type と resource。
        pub grants: Mutex<Vec<(String, String)>>,
        /// トークンの受け口で受けた Authorization（Basic）。
        pub basic: Mutex<Option<String>>,
        /// 発行するトークンの期限（秒）。
        pub expires_in: Mutex<u64>,
        /// トークンの受け口に依頼が届いたら鳴らす合図。
        pub token_reached: Arc<tokio::sync::Notify>,
        /// あれば、トークンの受け口はこの合図まで答えを遅らせる。
        pub token_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        /// 取り消しの受け口で受けた (token, token_type_hint)。
        pub revoked: Mutex<Vec<(String, String)>>,
        /// 取り消しの受け口が断る（500 ではなく 400 で）。
        pub refuse_revoke: Mutex<bool>,
        /// あれば、取り消しの受け口はこの合図まで答えない（時間切れのテスト）。
        pub revoke_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        /// あれば、MCP の依頼に 403 と insufficient_scope（このスコープ）で答える。
        pub forbid_scope: Mutex<Option<String>>,
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap()
    }

    fn issue(fake: &Fake) -> Value {
        let mut issued = lock(&fake.issued);
        *issued += 1;
        let access = format!("access-{issued}");
        let refresh = format!("refresh-{issued}");
        *lock(&fake.access) = access.clone();
        *lock(&fake.refresh) = refresh.clone();
        json!({ "access_token": access, "refresh_token": refresh, "token_type": "Bearer",
            "expires_in": *lock(&fake.expires_in), "scope": "mcp:tools" })
    }

    async fn token(State(fake): State<Arc<Fake>>, headers: HeaderMap, body: String) -> Response {
        fake.token_reached.notify_one();
        let gate = lock(&fake.token_gate).clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let form: HashMap<String, String> = Url::parse(&format!("http://form/?{body}"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        *lock(&fake.basic) = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let grant = form.get("grant_type").cloned().unwrap_or_default();
        lock(&fake.grants).push((
            grant.clone(),
            form.get("resource").cloned().unwrap_or_default(),
        ));
        let client_ok = form.get("client_id").map(String::as_str) == Some("client-1")
            || lock(&fake.basic).is_some();
        let ok = client_ok
            && match grant.as_str() {
                "authorization_code" => {
                    let challenge = lock(&fake.challenge).clone();
                    form.get("code").map(String::as_str) == Some("the-code")
                        && form
                            .get("code_verifier")
                            .is_some_and(|verifier| Some(code_challenge(verifier)) == challenge)
                }
                "refresh_token" => form.get("refresh_token") == Some(&*lock(&fake.refresh)),
                _ => false,
            };
        if ok {
            Json(issue(&fake)).into_response()
        } else {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "invalid_grant" })),
            )
                .into_response()
        }
    }

    async fn mcp(State(fake): State<Arc<Fake>>, headers: HeaderMap, body: String) -> Response {
        let auth = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        lock(&fake.seen).push(auth.clone());
        if auth != format!("Bearer {}", lock(&fake.access)) {
            let base = lock(&fake.base).clone();
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    "www-authenticate",
                    format!(
                        "Bearer error=\"invalid_token\", resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\""
                    ),
                )],
            )
                .into_response();
        }
        let forbid = lock(&fake.forbid_scope).clone();
        if let Some(scope) = forbid {
            let base = lock(&fake.base).clone();
            return (
                StatusCode::FORBIDDEN,
                [(
                    "www-authenticate",
                    format!(
                        "Bearer error=\"insufficient_scope\", scope=\"{scope}\", resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\""
                    ),
                )],
            )
                .into_response();
        }
        let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let Some(id) = message.get("id").cloned() else {
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match message["method"].as_str() {
            Some("initialize") => json!({ "protocolVersion": "2025-06-18", "capabilities": {} }),
            Some("tools/list") => {
                json!({ "tools": [{ "name": "echo", "inputSchema": { "type": "object" } }] })
            }
            _ => json!({}),
        };
        Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
    }

    fn auth_metadata(fake: &Fake) -> Value {
        let base = lock(&fake.base).clone();
        let kind = *lock(&fake.metadata);
        let mut metadata = json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"),
            "code_challenge_methods_supported": [PKCE_METHOD],
            "scopes_supported": ["mcp:tools", OFFLINE_SCOPE],
            "revocation_endpoint": format!("{base}/revoke"),
        });
        match kind {
            Metadata::Normal => {}
            Metadata::WrongIssuer => metadata["issuer"] = json!("https://evil.example"),
            Metadata::InsecureToken => {
                metadata["token_endpoint"] = json!("http://evil.example/token");
            }
            Metadata::NoPkceField => {
                metadata
                    .as_object_mut()
                    .unwrap()
                    .remove("code_challenge_methods_supported");
            }
            Metadata::PlainOnly => metadata["code_challenge_methods_supported"] = json!(["plain"]),
            Metadata::IssSupported => {
                metadata["authorization_response_iss_parameter_supported"] = json!(true);
            }
            Metadata::PreRegistered => {
                metadata
                    .as_object_mut()
                    .unwrap()
                    .remove("registration_endpoint");
                metadata["token_endpoint_auth_methods_supported"] = json!([BASIC_METHOD]);
            }
        }
        metadata
    }

    /// 偽のサーバーを開き、URL の頭（`http://127.0.0.1:<port>`）を返します。
    pub(crate) async fn serve() -> (String, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        *lock(&fake.expires_in) = 3600;
        let router = Router::new()
            .route("/mcp", post(mcp))
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(|State(fake): State<Arc<Fake>>| async move {
                    let base = lock(&fake.base).clone();
                    Json(
                        json!({ "resource": format!("{base}/mcp"), "authorization_servers": [base],
                        "scopes_supported": ["mcp:tools"] }),
                    )
                }),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(|State(fake): State<Arc<Fake>>| async move { Json(auth_metadata(&fake)) }),
            )
            .route(
                "/register",
                post(|Json(body): Json<Value>| async move {
                    (
                        StatusCode::CREATED,
                        Json(json!({ "client_id": "client-1",
                        "redirect_uris": body["redirect_uris"] })),
                    )
                }),
            )
            .route("/token", post(token))
            .route(
                "/revoke",
                post(|State(fake): State<Arc<Fake>>, body: String| async move {
                    let form: HashMap<String, String> = Url::parse(&format!("http://form/?{body}"))
                        .unwrap()
                        .query_pairs()
                        .into_owned()
                        .collect();
                    let gate = lock(&fake.revoke_gate).clone();
                    if let Some(gate) = gate {
                        gate.notified().await;
                    }
                    if *lock(&fake.refuse_revoke) {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "unsupported_token_type" })),
                        )
                            .into_response();
                    }
                    lock(&fake.revoked).push((
                        form.get("token").cloned().unwrap_or_default(),
                        form.get("token_type_hint").cloned().unwrap_or_default(),
                    ));
                    StatusCode::OK.into_response()
                }),
            )
            .with_state(fake.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        *lock(&fake.base) = base.clone();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (base, fake)
    }

    /// 偽のブラウザが戻り先に送る物。
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Visit {
        pub code: &'static str,
        /// 付ける `iss`。
        pub iss: Option<String>,
        /// 先に、何も送らないつながりを 1 本開いたままにする。
        pub stall_first: bool,
        /// 何も送らない（時間切れ・やめるのテスト）。
        pub silent: bool,
    }

    /// ブラウザの代わり: 認可の URL を読み、challenge を偽のサーバーに覚えさせ、戻り先にコードを送ります。
    /// 戻り先の URL を `seen` に入れます。
    pub(crate) fn browser_with(
        fake: Arc<Fake>,
        visit: Visit,
        seen: Arc<Mutex<Option<String>>>,
    ) -> impl FnOnce(String) {
        move |url: String| {
            let url = Url::parse(&url).unwrap();
            let query: HashMap<String, String> = url.query_pairs().into_owned().collect();
            *lock(&fake.challenge) = query.get("code_challenge").cloned();
            assert_eq!(query["code_challenge_method"], PKCE_METHOD);
            assert_eq!(query["response_type"], "code");
            let redirect = query["redirect_uri"].clone();
            *lock(&seen) = Some(redirect.clone());
            // 偽のブラウザは 127.0.0.1 に送る（localhost は手元の機械によっては ::1 に解けるため）。
            let redirect = redirect.replace("//localhost:", "//127.0.0.1:");
            let state = query["state"].clone();
            if visit.silent {
                return;
            }
            tokio::spawn(async move {
                let mut stalled = None;
                if visit.stall_first {
                    let address = Url::parse(&redirect).unwrap();
                    let address = format!(
                        "{}:{}",
                        address.host_str().unwrap(),
                        address.port().unwrap()
                    );
                    stalled = Some(TcpStream::connect(address).await.unwrap());
                }
                let http = reqwest::Client::new();
                // 違うパスと合わない state は捨てられ、正しい戻りだけが通る。
                let _ = http
                    .get(redirect.replace(CALLBACK_PATH, "/favicon.ico"))
                    .send()
                    .await;
                let _ = http
                    .get(format!("{redirect}?code=stolen&state=wrong"))
                    .send()
                    .await;
                let mut target = format!("{redirect}?code={}&state={state}", visit.code);
                if let Some(iss) = &visit.iss {
                    target.push_str(&format!("&iss={}", form_encode(iss)));
                }
                let _ = http.get(target).send().await;
                drop(stalled);
            });
        }
    }

    pub(crate) fn browser(fake: Arc<Fake>, code: &'static str) -> impl FnOnce(String) {
        browser_with(
            fake,
            Visit {
                code,
                ..Visit::default()
            },
            Arc::default(),
        )
    }

    pub(crate) fn page() -> LoginPage {
        LoginPage {
            done: "done".to_owned(),
            failed: "failed".to_owned(),
        }
    }

    /// テストのログイン（やめる口は、落とさずに返します）。
    pub(crate) async fn sign_in(
        server: &str,
        discovery: &Discovery,
        config: &OAuthConfig,
        limits: LoginLimits,
        open: impl FnOnce(String),
    ) -> (Result<(), AuthError>, oneshot::Sender<()>) {
        let (cancel_tx, cancel) = oneshot::channel();
        let result = login(
            LoginRequest {
                server_url: server,
                discovery,
                config,
                page: &page(),
                limits,
                cancel,
                listener: Some(loopback().await),
                closed: None,
            },
            open,
        )
        .await;
        (result, cancel_tx)
    }

    /// テストの戻りの受け口。`127.0.0.1:0` で結んだ物を、放さずにそのまま渡します
    /// （放したポートを結び直すと、並べて流すほかのテストと取り合いになるため）。
    pub(crate) async fn loopback() -> TcpListener {
        TcpListener::bind("127.0.0.1:0").await.unwrap()
    }

    async fn found(base: &str, config: &OAuthConfig) -> Result<Discovery, AuthError> {
        discover(
            &metadata_client().unwrap(),
            &format!("{base}/mcp"),
            None,
            config,
        )
        .await
    }

    #[test]
    fn www_authenticate_を読む() {
        let challenge = parse_challenge(
            r#"Bearer realm="x", error="insufficient_scope", scope="a b", resource_metadata="https://h/.well-known/oauth-protected-resource""#,
        );
        assert_eq!(challenge.scope.as_deref(), Some("a b"));
        assert_eq!(
            challenge.resource_metadata.as_deref(),
            Some("https://h/.well-known/oauth-protected-resource")
        );
        assert_eq!(parse_challenge("Basic realm=x"), Challenge::default());
        assert_eq!(
            parse_challenge("Bearer resource_metadata=https://h/m")
                .resource_metadata
                .as_deref(),
            Some("https://h/m")
        );
    }

    #[test]
    fn メタデータの_url_は仕様どおりパスを差し込む() {
        assert_eq!(
            protected_resource_urls("https://h.example/mcp?x=1"),
            vec![
                "https://h.example/.well-known/oauth-protected-resource/mcp",
                "https://h.example/.well-known/oauth-protected-resource",
            ]
        );
        assert_eq!(
            auth_server_urls("https://a.example/tenant"),
            vec![
                "https://a.example/.well-known/oauth-authorization-server/tenant",
                "https://a.example/.well-known/openid-configuration/tenant",
                "https://a.example/tenant/.well-known/openid-configuration",
            ]
        );
        assert_eq!(
            auth_server_urls("https://a.example"),
            vec![
                "https://a.example/.well-known/oauth-authorization-server",
                "https://a.example/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn url_は読んで比べる() {
        assert!(same_url("https://A.example/", "https://a.example"));
        assert!(same_url("https://a.example:443/t/", "https://a.example/t"));
        assert!(!same_url("http://a.example", "https://a.example"));
        assert!(!same_url("https://a.example/t", "https://a.example/tenant"));
        assert!(covers("https://a.example", "https://a.example/mcp"));
        assert!(covers("https://a.example/mcp/", "https://a.example/mcp"));
        // 字の前方一致では通ってしまう物を、パスの区切りで断る。
        assert!(!covers("https://a.example/mc", "https://a.example/mcp"));
        assert!(!covers("https://a.example.evil", "https://a.example/mcp"));
        assert!(!covers("http://a.example", "https://a.example/mcp"));
    }

    #[test]
    fn pkce_の_challenge_は_sha256_を_base64url_にした値() {
        // `printf %s <verifier> | openssl dgst -sha256 -binary | base64` を URL 向けにして、= を除いた値。
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mJ0kZ5aOq2l3wLwlMzBMXGJTVBKqyY"),
            "QtZUxkO8bkfYU_G5fQDWaJlpVQxoRWl9ikwb9HDCqU4"
        );
        let verifier = random_text(VERIFIER_BYTES).unwrap();
        assert_eq!(verifier.len(), 43);
        assert_ne!(verifier, random_text(VERIFIER_BYTES).unwrap());
    }

    #[test]
    fn 設定の_oauth_を読む() {
        let config = parse_config(&json!({ "clientId": "abc", "callbackPort": 8765,
            "scopes": "read write", "redirectHost": "127.0.0.1" }))
        .unwrap();
        assert_eq!(config.client_id.as_deref(), Some("abc"));
        assert_eq!(config.callback_port, Some(8765));
        assert_eq!(config.redirect_host, RedirectHost::Loopback);
        assert_eq!(parse_config(&Value::Null).unwrap(), OAuthConfig::default());
        assert_eq!(
            OAuthConfig::default().redirect_host,
            RedirectHost::Localhost
        );
        let cases = [
            (json!("x"), ConfigError::NotObject),
            (json!({ "callbackPort": 0 }), ConfigError::BadCallbackPort),
            (
                json!({ "authServerMetadataUrl": "http://a/x" }),
                ConfigError::MetadataNotHttps,
            ),
            (
                json!({ "redirectHost": "example.com" }),
                ConfigError::BadRedirectHost,
            ),
            (
                json!({ "clientId": 1 }),
                ConfigError::NotText { field: "clientId" },
            ),
            // secret は設定に書かせない。
            (
                json!({ "clientId": "a", "clientSecret": "s" }),
                ConfigError::SecretInFile,
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(parse_config(&value), Err(expected));
        }
    }

    #[test]
    fn 設定の_oauth_の訳は_ja_と_en_の両方にある() {
        let locales = [
            include_str!("../assets/locales/ja.json"),
            include_str!("../assets/locales/en.json"),
        ];
        let errors = [
            ConfigError::NotObject,
            ConfigError::SecretInFile,
            ConfigError::NotText { field: "clientId" },
            ConfigError::BadCallbackPort,
            ConfigError::MetadataNotHttps,
            ConfigError::BadRedirectHost,
        ];
        for locale in locales {
            let locale: Value = serde_json::from_str(locale).unwrap();
            for error in &errors {
                assert!(locale[error.key()].is_string(), "{}", error.key());
            }
            for key in [
                "mcp_auth_foreign_endpoint",
                "mcp_auth_insecure_endpoint",
                "mcp_auth_https_required",
            ] {
                assert!(locale[key].is_string(), "{key}");
            }
        }
    }

    #[test]
    fn トークンを送る宛先は_https_か手元だけ() {
        assert!(secure_endpoint("https://a.example/token"));
        assert!(secure_endpoint("http://127.0.0.1:9/token"));
        assert!(secure_endpoint("http://localhost:9/token"));
        assert!(secure_endpoint("http://[::1]:9/token"));
        assert!(!secure_endpoint("http://a.example/token"));
        assert!(!secure_endpoint("http://localhost.evil.example/token"));
        assert!(!secure_endpoint("ftp://a.example/token"));
        assert!(Credentials::new("http://a.example/mcp").is_none());
        assert!(Credentials::new("https://a.example/mcp").is_some());
    }

    #[test]
    fn debug_の表示に秘密を出さない() {
        let client = ClientInfo {
            id: "id".to_owned(),
            secret: Some("the-secret".to_owned()),
            auth: ClientAuth::Basic,
            redirect_uri: redirect_uri("127.0.0.1", 1),
        };
        let tokens = Tokens {
            access_token: "the-access".to_owned(),
            refresh_token: Some("the-refresh".to_owned()),
            expires_at: None,
            scope: None,
            issuer: "https://a.example".to_owned(),
            token_endpoint: "https://a.example/token".to_owned(),
            revocation: Revocation::Absent,
            resource: "https://a.example/mcp".to_owned(),
            client,
        };
        let shown = format!("{tokens:?}");
        for secret in ["the-secret", "the-access", "the-refresh"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }

    #[test]
    fn キーチェーンの_json_は版を持ち_違う版は使わない() {
        let client = ClientInfo {
            id: "id".to_owned(),
            secret: None,
            auth: ClientAuth::None,
            redirect_uri: redirect_uri("127.0.0.1", 1),
        };
        let tokens = Tokens {
            access_token: "a".to_owned(),
            refresh_token: None,
            expires_at: Some(5),
            scope: Some("s".to_owned()),
            issuer: "https://a.example".to_owned(),
            token_endpoint: "https://a.example/token".to_owned(),
            revocation: Revocation::Absent,
            resource: "https://a.example/mcp".to_owned(),
            client,
        };
        let mut stored = tokens.to_json();
        assert_eq!(stored["v"], STORE_VERSION);
        assert_eq!(Tokens::from_json(&stored), Some(tokens));
        stored["v"] = json!(STORE_VERSION + 1);
        assert_eq!(Tokens::from_json(&stored), None);
    }

    #[test]
    fn 版の無い前の形の_json_は読まない() {
        // 1 本目の形（v も scope も issuer も無く、client に secret を持つ）。
        let old_client = json!({ "client_id": "id", "client_secret": "s",
            "redirect_uri": "http://127.0.0.1:1/callback" });
        let old_tokens = json!({
            "access_token": "a",
            "refresh_token": "r",
            "expires_at": 5,
            "token_endpoint": "https://a.example/token",
            "resource": "https://a.example/mcp",
            "client": old_client,
        });
        assert_eq!(ClientInfo::from_json(&old_client), None);
        assert_eq!(Tokens::from_json(&old_tokens), None);
        // キーチェーンに前の形が残っていても、持っていない扱い（ログインし直し）になる。
        let server = "https://old-form.example/mcp";
        crate::provider::save_key(&token_account(server), &old_tokens.to_string()).unwrap();
        assert!(load_tokens(server).is_none());
    }

    #[test]
    fn トークンの_json_に_secret_を写さない() {
        let tokens = Tokens {
            access_token: "a".to_owned(),
            refresh_token: None,
            expires_at: None,
            scope: None,
            issuer: "https://a.example".to_owned(),
            token_endpoint: "https://a.example/token".to_owned(),
            revocation: Revocation::Absent,
            resource: "https://a.example/mcp".to_owned(),
            client: ClientInfo {
                id: "id".to_owned(),
                secret: Some("the-secret".to_owned()),
                auth: ClientAuth::Basic,
                redirect_uri: redirect_uri("127.0.0.1", 1),
            },
        };
        let stored = tokens.to_json();
        assert!(stored["client"].get("client_secret").is_none(), "{stored}");
        assert_eq!(Tokens::from_json(&stored).unwrap().client.secret, None);
    }

    #[tokio::test]
    async fn 見つけて登録してログインし_トークンを置く() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let challenge =
            format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"");
        let discovery = discover(
            &metadata_client().unwrap(),
            &server,
            Some(&challenge),
            &OAuthConfig::default(),
        )
        .await
        .unwrap();
        assert_eq!(discovery.resource, server);
        assert_eq!(discovery.auth.issuer, base);
        // 保護されたリソースのスコープに、認可サーバーが出している offline_access を足す。
        assert_eq!(discovery.scope.as_deref(), Some("mcp:tools offline_access"));
        let open = browser_with(
            fake.clone(),
            Visit {
                code: "the-code",
                ..Visit::default()
            },
            Arc::default(),
        );
        let (_cancel_tx, cancel) = oneshot::channel();
        let (closed_tx, mut closed) = oneshot::channel();
        let result = login(
            LoginRequest {
                server_url: &server,
                discovery: &discovery,
                config: &OAuthConfig::default(),
                page: &page(),
                limits: LoginLimits::default(),
                cancel,
                listener: Some(loopback().await),
                closed: Some(closed_tx),
            },
            open,
        )
        .await;
        assert_eq!(result, Ok(()));
        // 受け口は 1 回受けたら閉じる（閉じた合図が届いている）。
        assert_eq!(closed.try_recv(), Ok(()));
        let tokens = load_tokens(&server).unwrap();
        assert_eq!(tokens.access_token, "access-1");
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh-1"));
        assert_eq!(tokens.scope.as_deref(), Some("mcp:tools"));
        assert_eq!(tokens.issuer, base);
        assert_eq!(tokens.client.auth, ClientAuth::None);
        assert!(tokens.client.redirect_uri.starts_with("http://127.0.0.1:"));
        // 登録したクライアントは、認可サーバーごとに覚える。
        assert!(load_json(&client_account(&base), ClientInfo::from_json).is_some());
        assert_eq!(
            lock(&fake.grants).as_slice(),
            &[("authorization_code".to_owned(), server.clone())]
        );
        let credentials = Credentials::new(&server).unwrap();
        assert_eq!(credentials.bearer().await.as_deref(), Some("access-1"));
    }

    #[tokio::test]
    async fn login_が結ぶ受け口でも_登録した戻り先の_127_0_0_1_で受ける() {
        // 受け口を渡さないとき（アプリの形）も通ることを、1 つだけ確かめる。
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        let (_cancel_tx, cancel) = oneshot::channel();
        let result = login(
            LoginRequest {
                server_url: &server,
                discovery: &discovery,
                config: &OAuthConfig::default(),
                page: &page(),
                limits: LoginLimits::default(),
                cancel,
                listener: None,
                closed: None,
            },
            browser(fake, "the-code"),
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(load_tokens(&server).is_some());
    }

    #[tokio::test]
    async fn 認可サーバーが断ったら_訳だけ返し_コードは出さない() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        let (result, _cancel) = sign_in(
            &server,
            &discovery,
            &OAuthConfig::default(),
            LoginLimits::default(),
            browser(fake, "bad-code"),
        )
        .await;
        let Err(error) = result else {
            panic!("断られるはず");
        };
        assert_eq!(
            error,
            AuthError::TokenRejected {
                status: 400,
                error: "invalid_grant".to_owned(),
                description: String::new(),
            }
        );
        assert!(!format!("{error:?} {error}").contains("bad-code"));
        assert!(load_tokens(&server).is_none());
    }

    #[tokio::test]
    async fn 認可サーバーのメタデータがおかしければ_ログインに進まない() {
        let cases = [
            (Metadata::WrongIssuer, "issuer"),
            (Metadata::InsecureToken, "token"),
            (Metadata::NoPkceField, "pkce"),
            (Metadata::PlainOnly, "pkce"),
        ];
        for (kind, label) in cases {
            let (base, fake) = serve().await;
            *lock(&fake.metadata) = kind;
            let error = found(&base, &OAuthConfig::default()).await.unwrap_err();
            let expected = match kind {
                Metadata::WrongIssuer => AuthError::IssuerMismatch {
                    expected: base.clone(),
                    found: "https://evil.example".to_owned(),
                },
                Metadata::InsecureToken => AuthError::InsecureEndpoint {
                    url: "http://evil.example/token".to_owned(),
                },
                _ => AuthError::PkceUnsupported,
            };
            assert_eq!(error, expected, "{label}");
        }
    }

    #[tokio::test]
    async fn https_でない外の_mcp_サーバーには_ログインもトークンも送らない() {
        let error = discover(
            &metadata_client().unwrap(),
            "http://mcp.example/mcp",
            None,
            &OAuthConfig::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(error, AuthError::InsecureServer);
    }

    #[tokio::test]
    async fn 戻りの_iss_が合わないか_出すと言って無ければ断る() {
        for (iss, expected) in [
            (
                Some("https://evil.example".to_owned()),
                AuthError::ResponseIssuerMismatch,
            ),
            (None, AuthError::ResponseIssuerMissing),
        ] {
            let (base, fake) = serve().await;
            *lock(&fake.metadata) = Metadata::IssSupported;
            let server = format!("{base}/mcp");
            let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
            assert!(discovery.auth.iss_supported);
            let open = browser_with(
                fake,
                Visit {
                    code: "the-code",
                    iss,
                    ..Visit::default()
                },
                Arc::default(),
            );
            let (result, _cancel) = sign_in(
                &server,
                &discovery,
                &OAuthConfig::default(),
                LoginLimits::default(),
                open,
            )
            .await;
            assert_eq!(result, Err(expected));
            assert!(load_tokens(&server).is_none());
        }
    }

    #[tokio::test]
    async fn 戻りの_iss_が合えば通る() {
        let (base, fake) = serve().await;
        *lock(&fake.metadata) = Metadata::IssSupported;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        let open = browser_with(
            fake,
            Visit {
                code: "the-code",
                iss: Some(format!("{base}/")),
                ..Visit::default()
            },
            Arc::default(),
        );
        let (result, _cancel) = sign_in(
            &server,
            &discovery,
            &OAuthConfig::default(),
            LoginLimits::default(),
            open,
        )
        .await;
        assert_eq!(result, Ok(()));
    }

    #[tokio::test]
    async fn 戻りが来なければ時間切れにし_やめればやめる() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        let silent = || {
            browser_with(
                fake.clone(),
                Visit {
                    silent: true,
                    ..Visit::default()
                },
                Arc::default(),
            )
        };
        let short = LoginLimits {
            wait: Duration::from_millis(50),
            ..LoginLimits::default()
        };
        let (result, _cancel) = sign_in(
            &server,
            &discovery,
            &OAuthConfig::default(),
            short,
            silent(),
        )
        .await;
        assert_eq!(result, Err(AuthError::TimedOut));

        // 始める前にやめていたら（やめる口が落ちていたら）、ブラウザを開かずに終わる。
        let (cancel_tx, cancel) = oneshot::channel();
        drop(cancel_tx);
        let opened = Arc::new(Mutex::new(false));
        let result = login(
            LoginRequest {
                server_url: &server,
                discovery: &discovery,
                config: &OAuthConfig::default(),
                page: &page(),
                limits: LoginLimits::default(),
                cancel,
                listener: Some(loopback().await),
                closed: None,
            },
            {
                let opened = opened.clone();
                move |_| *lock(&opened) = true
            },
        )
        .await;
        assert_eq!(result, Err(AuthError::Cancelled));
        assert!(!*lock(&opened), "やめたあとにブラウザを開かない");
    }

    #[tokio::test]
    async fn トークンを置く錠を待つ間にやめたら_止まってトークンを置かない() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        // ほかの仕事（更新・ログアウト）が、この URL の錠を持ったままにする。
        let lock = server_lock(&server);
        let held = lock.lock().await;
        let (cancel_tx, cancel) = oneshot::channel();
        let open = browser(fake.clone(), "the-code");
        let listener = loopback().await;
        let login = tokio::spawn({
            let server = server.clone();
            async move {
                login(
                    LoginRequest {
                        server_url: &server,
                        discovery: &discovery,
                        config: &OAuthConfig::default(),
                        page: &page(),
                        limits: LoginLimits::default(),
                        cancel,
                        listener: Some(listener),
                        closed: None,
                    },
                    open,
                )
                .await
            }
        });
        // トークンの受け口に依頼が届いたら（このあと錠を待つ）、やめる。錠を待ったまま止まらないこと。
        fake.token_reached.notified().await;
        drop(cancel_tx);
        assert_eq!(login.await.unwrap(), Err(AuthError::Cancelled));
        drop(held);
        assert!(load_tokens(&server).is_none(), "やめたらトークンを置かない");
    }

    #[tokio::test]
    async fn トークンの受け口とのやり取りの途中でやめたら_トークンを置かない() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        // トークンの受け口は、合図があるまで答えない。
        let gate = Arc::new(tokio::sync::Notify::new());
        *lock(&fake.token_gate) = Some(gate.clone());
        let (cancel_tx, cancel) = oneshot::channel();
        let open = browser(fake.clone(), "the-code");
        let listener = loopback().await;
        let login = tokio::spawn({
            let server = server.clone();
            async move {
                login(
                    LoginRequest {
                        server_url: &server,
                        discovery: &discovery,
                        config: &OAuthConfig::default(),
                        page: &page(),
                        limits: LoginLimits::default(),
                        cancel,
                        listener: Some(listener),
                        closed: None,
                    },
                    open,
                )
                .await
            }
        });
        // トークンの受け口に依頼が届いた（答えはまだ）ところで、やめる。
        fake.token_reached.notified().await;
        drop(cancel_tx);
        assert_eq!(login.await.unwrap(), Err(AuthError::Cancelled));
        assert!(load_tokens(&server).is_none(), "やめたらトークンを置かない");
        gate.notify_one();
    }

    #[tokio::test]
    async fn 戻りを待つ間にやめたら_受け口を閉じ_トークンを置かない() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        let (cancel_tx, cancel) = oneshot::channel();
        let (closed_tx, mut closed) = oneshot::channel();
        // ブラウザを開いたところで「やめる」を押す（口を落とす）。
        let open = {
            let inner = browser_with(
                fake,
                Visit {
                    silent: true,
                    ..Visit::default()
                },
                Arc::default(),
            );
            move |url: String| {
                inner(url);
                drop(cancel_tx);
            }
        };
        let result = login(
            LoginRequest {
                server_url: &server,
                discovery: &discovery,
                config: &OAuthConfig::default(),
                page: &page(),
                limits: LoginLimits::default(),
                cancel,
                listener: Some(loopback().await),
                closed: Some(closed_tx),
            },
            open,
        )
        .await;
        assert_eq!(result, Err(AuthError::Cancelled));
        assert!(load_tokens(&server).is_none());
        // やめたら戻りの受け口は閉じる（閉じた合図が届いている）。
        assert_eq!(closed.try_recv(), Ok(()), "やめたら戻り先は閉じる");
    }

    #[tokio::test]
    async fn 何も送らないつながりは短い時間で捨て_次の戻りを受ける() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        let open = browser_with(
            fake,
            Visit {
                code: "the-code",
                stall_first: true,
                ..Visit::default()
            },
            Arc::default(),
        );
        // 1 本ずつの読み込みに上限が無ければ、止まったつながりで待ち続け、全体の時間切れになる。
        let limits = LoginLimits {
            callback_read: Duration::from_millis(50),
            ..LoginLimits::default()
        };
        let (result, _cancel) =
            sign_in(&server, &discovery, &OAuthConfig::default(), limits, open).await;
        assert_eq!(result, Ok(()));
    }

    #[tokio::test]
    async fn 前もって決めた_id_では_localhost_に戻し_secret_は_basic_で送る() {
        let (base, fake) = serve().await;
        *lock(&fake.metadata) = Metadata::PreRegistered;
        let server = format!("{base}/mcp");
        let config = OAuthConfig {
            client_id: Some("client-1".to_owned()),
            ..OAuthConfig::default()
        };
        let discovery = found(&base, &config).await.unwrap();
        assert!(discovery.auth.registration_endpoint.is_none());
        save_client_secret(&base, "client-1", "s p&c").unwrap();
        assert!(has_client_secret(&base, "client-1"));
        let seen = Arc::new(Mutex::new(None));
        let open = browser_with(
            fake.clone(),
            Visit {
                code: "the-code",
                ..Visit::default()
            },
            seen.clone(),
        );
        let (result, _cancel) =
            sign_in(&server, &discovery, &config, LoginLimits::default(), open).await;
        assert_eq!(result, Ok(()));
        let redirect = lock(&seen).clone().unwrap();
        assert!(redirect.starts_with("http://localhost:"), "{redirect}");
        assert!(load_json(&client_account(&base), ClientInfo::from_json).is_none());
        // RFC 6749 の 2.3.1: ID と secret を form の形に符号化してから Basic にする。
        let expected = format!("Basic {}", STANDARD.encode("client-1:s+p%26c"));
        assert_eq!(lock(&fake.basic).as_deref(), Some(expected.as_str()));
        // トークンの JSON には secret が無く、更新のときは secret の置き場から読んで送る。
        let mut tokens = load_tokens(&server).unwrap();
        assert_eq!(tokens.client.secret, None);
        tokens.expires_at = Some(1);
        save_tokens(&server, &tokens).unwrap();
        *lock(&fake.basic) = None;
        let credentials = Credentials::new(&server).unwrap();
        assert_eq!(credentials.bearer().await.as_deref(), Some("access-2"));
        assert_eq!(lock(&fake.basic).as_deref(), Some(expected.as_str()));
        save_client_secret(&base, "client-1", "").unwrap();
        assert!(!has_client_secret(&base, "client-1"));
    }

    /// どこかのエージェントで、このスコープのトークンでログインが済んだ形にします（ほかの hub の待ちのテスト）。
    pub(crate) fn sign_in_with_scope(server: &str, scope: &str) {
        store_token(server, "elsewhere");
        let mut tokens = load_tokens(server).unwrap();
        tokens.scope = Some(scope.to_owned());
        save_tokens(server, &tokens).unwrap();
        signed_in(server);
    }

    /// 期限の長いトークンを置きます（ほかの所のテストで、Bearer が付くようにするため）。
    pub(crate) fn store_token(server: &str, access: &str) {
        let tokens = Tokens {
            access_token: access.to_owned(),
            refresh_token: None,
            expires_at: None,
            scope: None,
            issuer: "http://127.0.0.1".to_owned(),
            token_endpoint: "http://127.0.0.1/token".to_owned(),
            revocation: Revocation::Absent,
            resource: server.to_owned(),
            client: ClientInfo {
                id: "client-1".to_owned(),
                secret: None,
                auth: ClientAuth::None,
                redirect_uri: redirect_uri("127.0.0.1", 1),
            },
        };
        save_tokens(server, &tokens).unwrap();
    }

    /// 期限の切れたトークンを置きます。
    fn store_expired(server: &str, base: &str, refresh: &str) {
        let tokens = Tokens {
            access_token: "old".to_owned(),
            refresh_token: Some(refresh.to_owned()),
            expires_at: Some(1),
            scope: None,
            issuer: base.to_owned(),
            token_endpoint: format!("{base}/token"),
            revocation: Revocation::Endpoint(format!("{base}/revoke")),
            resource: server.to_owned(),
            client: ClientInfo {
                id: "client-1".to_owned(),
                secret: None,
                auth: ClientAuth::None,
                redirect_uri: redirect_uri("127.0.0.1", 1),
            },
        };
        save_tokens(server, &tokens).unwrap();
    }

    #[tokio::test]
    async fn 期限が近ければ更新し_替わった更新トークンで置き換える() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        *lock(&fake.refresh) = "refresh-0".to_owned();
        store_expired(&server, &base, "refresh-0");
        let credentials = Credentials::new(&server).unwrap();
        assert_eq!(credentials.bearer().await.as_deref(), Some("access-1"));
        let tokens = load_tokens(&server).unwrap();
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh-1"));
        assert!(!tokens.expires_soon(now_secs()));
        assert_eq!(credentials.bearer().await.as_deref(), Some("access-1"));
        assert_eq!(lock(&fake.grants).len(), 1);
    }

    #[tokio::test]
    async fn 同時に更新しても_送るのは_1_回だけ() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        *lock(&fake.refresh) = "refresh-0".to_owned();
        store_expired(&server, &base, "refresh-0");
        // 別のつながり（別のセッション）が、同じサーバーを同時に更新する。
        let first = Credentials::new(&server).unwrap();
        let second = Credentials::new(&server).unwrap();
        let (a, b) = tokio::join!(first.bearer(), second.bearer());
        assert_eq!(a.as_deref(), Some("access-1"));
        assert_eq!(b.as_deref(), Some("access-1"));
        let (c, d) = tokio::join!(first.renew("old"), second.renew("old"));
        assert_eq!(c.as_deref(), Some("access-1"));
        assert_eq!(d.as_deref(), Some("access-1"));
        assert_eq!(lock(&fake.grants).len(), 1);
    }

    #[test]
    fn www_authenticate_の方式の区切りと_quoted_string_のエスケープを読む() {
        // 方式が 2 つ並ぶ。Basic の引数は Bearer に混ぜない。
        let challenges =
            parse_challenges(r#"Basic realm="a, b", Bearer scope="s1", error=invalid_token"#);
        assert_eq!(
            challenges,
            vec![
                (
                    "basic".to_owned(),
                    vec![("realm".to_owned(), "a, b".to_owned())]
                ),
                (
                    "bearer".to_owned(),
                    vec![
                        ("scope".to_owned(), "s1".to_owned()),
                        ("error".to_owned(), "invalid_token".to_owned()),
                    ]
                ),
            ]
        );
        // quoted-string の中の `\"` と `,` は、値の一部として読む。
        let challenge = parse_challenge(r#"Bearer error="insufficient_scope", scope="a \"b\", c""#);
        assert_eq!(challenge.scope.as_deref(), Some(r#"a "b", c"#));
        assert_eq!(challenge.error.as_deref(), Some(INSUFFICIENT_SCOPE));
        // 方式名は大文字でも読み、token68 の方式は飛ばして次の方式を読む。
        let challenge =
            parse_challenge(r#"Negotiate abc==, BEARER resource_metadata="https://h/m""#);
        assert_eq!(challenge.resource_metadata.as_deref(), Some("https://h/m"));
        // Bearer が無ければ空。
        assert_eq!(
            parse_challenge(r#"Basic realm="bearer""#),
            Challenge::default()
        );
    }

    #[test]
    fn www_authenticate_がいくつあっても_bearer_の物を選ぶ() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(
            reqwest::header::WWW_AUTHENTICATE,
            reqwest::header::HeaderValue::from_static(r#"Basic realm="x""#),
        );
        headers.append(
            reqwest::header::WWW_AUTHENTICATE,
            reqwest::header::HeaderValue::from_static(r#"Bearer scope="s""#),
        );
        assert_eq!(
            bearer_challenge(&headers).as_deref(),
            Some(r#"Bearer scope="s""#)
        );
        assert_eq!(bearer_challenge(&reqwest::header::HeaderMap::new()), None);
    }

    #[test]
    fn スコープの和は順を保ち_重ねない() {
        assert_eq!(
            union_scopes("mcp:tools offline_access", "files:write mcp:tools"),
            "mcp:tools offline_access files:write"
        );
        assert_eq!(union_scopes("", "a"), "a");
        assert_eq!(union_scopes("a  b", ""), "a b");
    }

    #[test]
    fn スコープが足りない_403_を見分ける() {
        assert!(insufficient_scope(
            r#"Bearer error="insufficient_scope", scope="files:write""#
        ));
        assert!(!insufficient_scope(r#"Bearer error="invalid_token""#));
        assert_eq!(
            parse_challenge(r#"Bearer error="insufficient_scope", scope="a b""#),
            Challenge {
                resource_metadata: None,
                scope: Some("a b".to_owned()),
                error: Some(INSUFFICIENT_SCOPE.to_owned()),
            }
        );
    }

    #[tokio::test]
    async fn ログアウトは更新トークンから取り消し_手元のトークンを消す() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        let discovery = found(&base, &OAuthConfig::default()).await.unwrap();
        assert_eq!(
            discovery.auth.revocation_endpoint.as_deref(),
            Some(format!("{base}/revoke").as_str())
        );
        let (result, _cancel) = sign_in(
            &server,
            &discovery,
            &OAuthConfig::default(),
            LoginLimits::default(),
            browser(fake.clone(), "the-code"),
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(has_tokens(&server));
        assert_eq!(logout(&server).await, LogoutOutcome::Revoked);
        assert_eq!(
            lock(&fake.revoked).as_slice(),
            &[
                ("refresh-1".to_owned(), "refresh_token".to_owned()),
                ("access-1".to_owned(), "access_token".to_owned()),
            ]
        );
        assert!(!has_tokens(&server));
        // もう一度押しても、持っていないと返すだけ。
        assert_eq!(logout(&server).await, LogoutOutcome::NotSignedIn);
    }

    #[tokio::test]
    async fn 取り消しを断られても_取り消しの受け口が無くても_手元のトークンは消す() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        *lock(&fake.refuse_revoke) = true;
        store_expired(&server, &base, "refresh-0");
        let outcome = logout(&server).await;
        assert_eq!(
            outcome,
            LogoutOutcome::RevokeFailed(AuthError::TokenRejected {
                status: 400,
                error: "unsupported_token_type".to_owned(),
                description: String::new(),
            })
        );
        assert!(!has_tokens(&server));

        // 認可サーバーが取り消しの受け口を出していない。
        let other = format!("{base}/other");
        store_token(&other, "local-only");
        assert_eq!(logout(&other).await, LogoutOutcome::NoRevocation);
        assert!(!has_tokens(&other));

        // 受け口を覚える前の版で置いた（キーが無い）トークン。
        let old = format!("{base}/old");
        store_token(&old, "old-token");
        let mut stored: Value =
            serde_json::from_str(&crate::provider::saved_key(&token_account(&old)).unwrap())
                .unwrap();
        stored.as_object_mut().unwrap().remove(REVOCATION_KEY);
        crate::provider::save_key(&token_account(&old), &stored.to_string()).unwrap();
        assert_eq!(logout(&old).await, LogoutOutcome::RevocationUnknown);
        assert!(!has_tokens(&old));
    }

    #[test]
    fn 取り消しの受け口は_覚えていない_無い_ある_を分けて置く() {
        for revocation in [
            Revocation::Unknown,
            Revocation::Absent,
            Revocation::Endpoint("https://a.example/revoke".to_owned()),
        ] {
            let stored = json!({ REVOCATION_KEY: revocation.to_json() });
            let read = Revocation::from_json(match &revocation {
                Revocation::Unknown => None,
                _ => stored.get(REVOCATION_KEY),
            });
            assert_eq!(read, revocation);
        }
        assert_eq!(Revocation::Unknown.to_json(), None);
        assert_eq!(Revocation::Absent.to_json(), Some(Value::Null));
    }

    #[tokio::test]
    async fn 取り消しが届かなくても_時間切れでも_手元のトークンは消す() {
        let (base, fake) = serve().await;
        // 届かない: ポート 0 には、つなげない（ほかのテストと取り合わない）。
        let unreachable = format!("{base}/unreachable");
        store_expired(&unreachable, &base, "refresh-0");
        let mut tokens = load_tokens(&unreachable).unwrap();
        tokens.revocation = Revocation::Endpoint("http://127.0.0.1:0/revoke".to_owned());
        save_tokens(&unreachable, &tokens).unwrap();
        assert_eq!(
            logout(&unreachable).await,
            LogoutOutcome::RevokeFailed(AuthError::Unreachable)
        );
        assert!(!has_tokens(&unreachable));

        // 時間切れ: 取り消しの受け口は合図まで答えないので、短い上限で切れる。
        let gate = Arc::new(tokio::sync::Notify::new());
        *lock(&fake.revoke_gate) = Some(gate.clone());
        let slow = format!("{base}/mcp");
        store_expired(&slow, &base, "refresh-0");
        assert_eq!(
            logout_within(&slow, Duration::from_millis(50)).await,
            LogoutOutcome::RevokeFailed(AuthError::TimedOut)
        );
        assert!(!has_tokens(&slow));
        gate.notify_waiters();
    }

    #[tokio::test]
    async fn 更新を断られたら_トークンを消す() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        *lock(&fake.refresh) = "refresh-other".to_owned();
        store_expired(&server, &base, "refresh-0");
        let credentials = Credentials::new(&server).unwrap();
        assert_eq!(credentials.renew("old").await, None);
        assert!(load_tokens(&server).is_none());
    }

    #[tokio::test]
    async fn 断られたトークンがもう替わっていれば_更新せずに使う() {
        let (base, fake) = serve().await;
        let server = format!("{base}/mcp");
        *lock(&fake.refresh) = "refresh-0".to_owned();
        store_expired(&server, &base, "refresh-0");
        let credentials = Credentials::new(&server).unwrap();
        assert_eq!(credentials.renew("older").await.as_deref(), Some("old"));
        assert!(lock(&fake.grants).is_empty());
    }
}
