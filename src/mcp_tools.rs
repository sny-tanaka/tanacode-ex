//! AI が MCP サーバーを設定するツール（「slack の MCP をつないで」）。
//!
//! - 探す（`mcp_find_server`）・一覧（`mcp_list_servers`）は、だれにでも渡します（読むだけ）。
//! - 足す・直す・消す（`mcp_add_server`・`mcp_update_server`・`mcp_remove_server`）と、ログイン・キーの入力を促す
//!   （`mcp_request_login`・`mcp_request_secret`）は、チャンネルマスターと、チャンネルに入っていない 1 対 1 の
//!   エージェントにだけ渡します（[`AgentRole::may_set_up_mcp`]）。判定は役割の enum で、名前や画面の字では見ません。
//! - 足す・直す・消すは、まず中身（[`McpChange`]）を作って人の確認のカードに出し、許されたら同じ呼び出しのし直しで
//!   1 回だけ書きます（`config_tools` と同じ型）。
//! - キー（API キー・トークン）は引数で受け取りません。設定には `${secret:名前}` で名前だけを書き、値は人が
//!   「キーを入れてください」のカードで入れて、キーチェーンに置きます。
//! - 書く先は、どの作業フォルダでも使う設定（既定）か、作業フォルダの `.tanacode/mcp.json`。`.mcp.json`（Claude Code と
//!   分け持つファイル）には書きません。
//!
//! ここは中身の確かめと、ファイルへの書き込みと、探す所だけを持ちます。確認・起動・カードは `runtime` が受け持ちます。

use crate::mcp::{self, ConfigSource};
use crate::tools::{ToolResult, function};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) const FIND: &str = "mcp_find_server";
pub(crate) const LIST: &str = "mcp_list_servers";
pub(crate) const ADD: &str = "mcp_add_server";
pub(crate) const UPDATE: &str = "mcp_update_server";
pub(crate) const REMOVE: &str = "mcp_remove_server";
pub(crate) const REQUEST_LOGIN: &str = "mcp_request_login";
pub(crate) const REQUEST_SECRET: &str = "mcp_request_secret";

/// 読むだけのツール（だれにでも渡す）。
pub(crate) const READ_TOOLS: [&str; 3] = [FIND, LIST, READ_OUTPUT];
/// 長すぎて置いた MCP のツールの結果の続きを読むツール。
pub(crate) const READ_OUTPUT: &str = "mcp_read_output";
/// 設定を変える・人に促すツール（マスターと 1 対 1 のエージェントだけ）。
pub(crate) const SETUP_TOOLS: [&str; 5] = [ADD, UPDATE, REMOVE, REQUEST_LOGIN, REQUEST_SECRET];

/// 公式の MCP の一覧（MCP Registry）。
pub(crate) const REGISTRY_URL: &str = "https://registry.modelcontextprotocol.io";
/// Registry の、サーバーを探す API（OpenAPI の `GET /v0.1/servers`）。
const REGISTRY_PATH: &str = "/v0.1/servers";
/// Registry から受け取る候補の数。
const REGISTRY_LIMIT: usize = 10;
/// Registry に聞くときの時間の上限。
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(15);
/// 内蔵の一覧から返す候補の数の上限。
const MAX_CATALOG_MATCHES: usize = 10;
/// サーバーの名前の長さの上限（字）。
const MAX_SERVER_NAME_CHARS: usize = 64;
/// OAuth の client ID の長さの上限（字）。
const MAX_CLIENT_ID_CHARS: usize = 128;
/// Registry の答えの大きさの上限（バイト）。超えたら読むのをやめて失敗にします。
const MAX_REGISTRY_BYTES: usize = 1024 * 1024;
/// Registry の候補の名前の長さの上限（字。Registry の決まりは 200 字）。超えた候補は飛ばします。
const MAX_REGISTRY_NAME_CHARS: usize = 200;
/// Registry の候補の URL・パッケージ名の長さの上限（字）。超えた物は飛ばします。
const MAX_REGISTRY_URL_CHARS: usize = 2048;
/// 候補の説明の長さの上限（字）。
const MAX_DESCRIPTION_CHARS: usize = 300;

pub(crate) fn is_tool(name: &str) -> bool {
    READ_TOOLS.contains(&name) || SETUP_TOOLS.contains(&name)
}

/// エージェントの役割。MCP の設定のツールを渡すかを、これで決めます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentRole {
    /// チャンネルマスター。
    ChannelMaster,
    /// チャンネルに入っていない 1 対 1 のエージェント（左の列の「エージェント」の行）。
    Solo,
    /// チャンネルのメンバー（マスター以外）。設定を変えるのはチャンネル全体に効くので、マスターにまとめる。
    ChannelMember,
    /// 子エージェント。起こした上のエージェントと同じ MCP の集まりを使うので、足すと上の会話にも効いてしまう。
    SubAgent,
}

impl AgentRole {
    /// MCP サーバーを足す・直す・消す・人に促すツールを渡すか。
    pub(crate) fn may_set_up_mcp(self) -> bool {
        matches!(self, Self::ChannelMaster | Self::Solo)
    }
}

/// 足す・直す・消す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpAction {
    Add,
    Update,
    Remove,
}

impl McpAction {
    pub(crate) const ALL: [Self; 3] = [Self::Add, Self::Update, Self::Remove];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Remove => "remove",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id() == id)
    }

    /// 確認のカードの見出しのロケールのキー。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Add => "mcp_setup_add",
            Self::Update => "mcp_setup_update",
            Self::Remove => "mcp_setup_remove",
        }
    }
}

/// つなぐ先を、どこで見つけたか（確認のカードに出し、マスターが答えてよいかに使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServerOrigin {
    /// tanacode-ex の内蔵の一覧（`assets/mcp_catalog.json`）。中身は一覧どおり。
    Catalog,
    /// 公式の MCP の一覧（MCP Registry）。
    Registry,
    /// エージェントが web で調べた。
    Web,
    /// 利用者が会話で示した（URL やコマンドを渡した）。
    User,
    /// 消す（つなぐ先を新しく書かない）。
    Existing,
}

impl ServerOrigin {
    pub(crate) const ALL: [Self; 5] = [
        Self::Catalog,
        Self::Registry,
        Self::Web,
        Self::User,
        Self::Existing,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::Registry => "registry",
            Self::Web => "web",
            Self::User => "user",
            Self::Existing => "existing",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|origin| origin.id() == id)
    }

    /// 確認のカードの、出どころのロケールのキー。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Catalog => "mcp_origin_catalog",
            Self::Registry => "mcp_origin_registry",
            Self::Web => "mcp_origin_web",
            Self::User => "mcp_origin_user",
            Self::Existing => "mcp_origin_existing",
        }
    }
}

/// 人に確かめてから書く、MCP の設定の変更。呼び直しで全く同じ中身なら、許した物とみなします（`PartialEq`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpChange {
    pub action: McpAction,
    /// サーバーの名前（`mcpServers` の鍵）。
    pub server: String,
    /// 書く置き場（`Workspace` か `Global`）。
    pub place: ConfigSource,
    /// 書く設定の 1 件（整えた JSON）。消すときは空。
    pub entry: String,
    /// つなぐ先（URL か、コマンドの行）。確認のカードに出します。
    pub target: String,
    /// 設定に書いたキーの名前（`${secret:名前}`）。値は持ちません。
    pub secrets: Vec<String>,
    pub origin: ServerOrigin,
    /// 出どころの URL（内蔵の一覧の出どころ・Registry・web のページ）。
    pub origin_url: Option<String>,
    /// 消すときに、ログイン（OAuth のトークン）も消すか（設定のキーは、ほかのサーバーでも使えるので残す）。
    pub forget_credentials: bool,
    /// 値を伏せた物（[`McpChange::redacted`]）なら、伏せる前の中身の指紋。伏せていない物は `None`。
    pub fingerprint: Option<String>,
}

impl McpChange {
    /// AI のモデルへ渡す文と保存に使う形（秘密らしい値を伏せ、伏せた物があれば指紋を持つ）。
    pub(crate) fn redacted(&self) -> Self {
        if self.fingerprint.is_some() {
            return self.clone();
        }
        let mut masker = crate::masking::Masker::default();
        let redacted = Self {
            entry: masked_entry(&self.entry, &mut masker),
            target: masker.line(&self.target),
            origin_url: self.origin_url.as_deref().map(|url| masker.text(url)),
            ..self.clone()
        };
        if redacted == *self {
            return redacted;
        }
        Self {
            fingerprint: Some(mcp::fingerprint(&self.to_value())),
            ..redacted
        }
    }

    /// 秘密の値を新しい送り先へ渡す変更か（人に聞く。消す変更は渡さない）。内蔵の一覧どおりに足す物は、送り先が決まって
    /// いてキーは人が入力するので当てない。読めない中身は、渡すかもしれないとみなす。
    pub(crate) fn sends_secret(&self) -> bool {
        if self.action == McpAction::Remove {
            return false;
        }
        let from_catalog = self.action == McpAction::Add && self.origin == ServerOrigin::Catalog;
        // 参照と混ぜて書いた値は、中に秘密があっても見分けられない。
        let mixed = |(_, _, value): &(&str, String, String)| value.contains("${");
        self.redacted() != *self
            || self.plain_values().iter().any(mixed)
            || self.headers_helper().is_some()
            || serde_json::from_str::<Value>(&self.entry).is_err()
            || (!from_catalog && (!self.secrets.is_empty() || !self.sent_names().is_empty()))
    }

    /// 書く設定の、参照でない `env`・`headers` の値（`(欄, 名前, 値)`）。読めない中身は空（[`Self::sends_secret`]
    /// が人に回す）。
    pub(crate) fn plain_values(&self) -> Vec<(&'static str, String, String)> {
        serde_json::from_str::<Value>(&self.entry)
            .map(|entry| plain_values(&entry))
            .unwrap_or_default()
    }

    /// 書く設定に残る `headersHelper` のコマンド（AI は書けないので、人が書いて残した物）。
    pub(crate) fn headers_helper(&self) -> Option<String> {
        serde_json::from_str::<Value>(&self.entry)
            .ok()?
            .get("headersHelper")?
            .as_str()
            .map(str::to_owned)
    }

    /// 書く設定がヘッダーで送る、キーと値の名前（`${secret:…}` のキー・`${…}` の環境変数・値をそのまま書いた
    /// ヘッダーの名前）。直したあとも残って、新しいつなぐ先へ送られる物を、カードに出すために使う。
    pub(crate) fn sent_names(&self) -> Vec<String> {
        let Ok(entry) = serde_json::from_str::<Value>(&self.entry) else {
            return Vec::new();
        };
        let mut names: Vec<String> = Vec::new();
        let mut push = |name: String| {
            if !names.contains(&name) {
                names.push(name);
            }
        };
        // そのまま書いた値か は `plain_values` だけで決める（字の判定を 2 通りに持たない）。
        for (field, header, _) in plain_values(&entry) {
            if field == "headers" {
                push(header);
            }
        }
        if let Some(headers) = entry["headers"].as_object() {
            for value in headers.values().filter_map(Value::as_str) {
                mcp::secret_names(value).into_iter().for_each(&mut push);
                mcp::variable_names(value).into_iter().for_each(&mut push);
            }
        }
        names
    }

    /// 書く設定のつなぐ先のホスト（URL でつなぐサーバー）。
    pub(crate) fn host(&self) -> Option<String> {
        let entry = serde_json::from_str::<Value>(&self.entry).ok()?;
        let url = reqwest::Url::parse(entry["url"].as_str()?).ok()?;
        url.host_str().map(str::to_owned)
    }

    /// 確認の記録と、マスターへの説明に使う、英語の 1 行。
    pub(crate) fn summary(&self) -> String {
        let mut text = format!(
            "{} the MCP server {} in the {} settings",
            self.action.id(),
            self.server,
            self.place.id()
        );
        if !self.target.is_empty() {
            text.push_str(&format!(" ({})", self.target));
        }
        text.push_str(&format!("; source: {}", self.origin.id()));
        if let Some(url) = &self.origin_url {
            text.push_str(&format!(" {url}"));
        }
        if !self.secrets.is_empty() {
            text.push_str(&format!("; keys: {}", self.secrets.join(", ")));
        }
        text
    }

    /// 保存用の JSON（確認のカードを保存するとき）。
    pub(crate) fn to_value(&self) -> Value {
        json!({
            "action": self.action.id(),
            "server": self.server,
            "place": self.place.id(),
            "entry": self.entry,
            "target": self.target,
            "secrets": self.secrets,
            "origin": self.origin.id(),
            "origin_url": self.origin_url,
            "forget_credentials": self.forget_credentials,
            "fingerprint": self.fingerprint,
        })
    }

    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
        Some(Self {
            action: McpAction::from_id(value.get("action")?.as_str()?)?,
            server: text("server")?,
            place: ConfigSource::from_id(value.get("place")?.as_str()?)?,
            entry: text("entry").unwrap_or_default(),
            target: text("target").unwrap_or_default(),
            secrets: value
                .get("secrets")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|name| name.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            origin: ServerOrigin::from_id(value.get("origin")?.as_str()?)?,
            origin_url: text("origin_url"),
            forget_credentials: value
                .get("forget_credentials")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            // 前の版で保存したカードには無い（値を伏せていない）。
            fingerprint: text("fingerprint"),
        })
    }
}

/// 書く設定の 1 件（JSON の文）の、秘密らしい値を伏せる。読めない中身は、1 行のコマンドと同じ見方で伏せる。
fn masked_entry(entry: &str, masker: &mut crate::masking::Masker) -> String {
    let Ok(before) = serde_json::from_str::<Value>(entry) else {
        return masker.line(entry);
    };
    let mut masked = before.clone();
    masker.json(&mut masked);
    if masked == before {
        return entry.to_owned();
    }
    serde_json::to_string_pretty(&masked).unwrap_or_default()
}

/// 書く先のファイル。
pub(crate) struct Places {
    pub workspace: PathBuf,
    /// どの作業フォルダでも使う設定のファイル（テストでは一時フォルダ、無ければ書けない）。
    pub global: Option<PathBuf>,
}

impl Places {
    fn file(&self, place: ConfigSource) -> Result<PathBuf, String> {
        match place {
            ConfigSource::Workspace => Ok(self.workspace.join(mcp::CONFIG_FILES[0])),
            ConfigSource::Global => self
                .global
                .clone()
                .ok_or_else(|| "The app-wide MCP settings file is not available.".to_owned()),
            ConfigSource::Project => Err(
                "tanacode-ex does not write .mcp.json (it is shared with Claude Code).".to_owned(),
            ),
        }
    }
}

// ---- 内蔵の一覧 ----

/// 内蔵の一覧の認証の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CatalogAuth {
    /// OAuth（つなぐときにログインのカードが出る）。
    OAuth,
    /// キー（`${secret:…}` で書き、入力のカードで入れる）。
    Secret,
    /// 要らない。
    None,
}

impl CatalogAuth {
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "oauth" => Some(Self::OAuth),
            "secret" => Some(Self::Secret),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::OAuth => "oauth",
            Self::Secret => "secret",
            Self::None => "none",
        }
    }
}

/// 内蔵の一覧の 1 件。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CatalogEntry {
    pub id: String,
    pub title: String,
    pub description: String,
    pub keywords: Vec<String>,
    /// 書く設定（`mcpServers` の値）。
    pub entry: Value,
    pub auth: CatalogAuth,
    /// 要るキーの名前と、取り方の URL。
    pub secrets: Vec<(String, Option<String>)>,
    /// 動かすのに要る物（`node`・`uv` など）。
    pub needs: Option<String>,
    /// OAuth の client ID を人が用意する（DCR の無いサーバー）。足すときに `oauth_client_id` が要る。
    pub client_id_required: bool,
    /// 用意のしかた（英語。エージェントに渡す）。
    pub setup: Option<String>,
    /// 出どころ（各社の文書の URL）。
    pub source: String,
}

/// 内蔵の一覧と、作った日。
pub(crate) struct Catalog {
    pub checked: String,
    pub entries: Vec<CatalogEntry>,
}

fn parse_catalog(text: &str) -> Result<Catalog, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let checked = value["checked"].as_str().unwrap_or_default().to_owned();
    let mut entries = Vec::new();
    for item in value["servers"].as_array().ok_or("servers is missing")? {
        let text = |key: &str| item[key].as_str().map(str::to_owned);
        let id = text("id").ok_or("id is missing")?;
        let entry = item["config"].clone();
        if !entry.is_object() {
            return Err(format!("{id}: config is missing"));
        }
        entries.push(CatalogEntry {
            title: text("title").unwrap_or_else(|| id.clone()),
            description: text("description").unwrap_or_default(),
            keywords: item["keywords"]
                .as_array()
                .map(|words| {
                    words
                        .iter()
                        .filter_map(|word| word.as_str().map(str::to_lowercase))
                        .collect()
                })
                .unwrap_or_default(),
            entry,
            auth: item["auth"]
                .as_str()
                .and_then(CatalogAuth::from_id)
                .ok_or(format!("{id}: auth is not oauth, secret or none"))?,
            secrets: item["secrets"]
                .as_array()
                .map(|secrets| {
                    secrets
                        .iter()
                        .filter_map(|secret| {
                            Some((
                                secret["name"].as_str()?.to_owned(),
                                secret["how_to"].as_str().map(str::to_owned),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            needs: text("needs"),
            client_id_required: match item["client_id"].as_str() {
                None => false,
                Some("required") => true,
                Some(_) => return Err(format!("{id}: client_id must be \"required\"")),
            },
            setup: text("setup"),
            source: text("source").ok_or(format!("{id}: source is missing"))?,
            id,
        });
    }
    Ok(Catalog { checked, entries })
}

/// アプリと一緒に出す、内蔵の一覧。
pub(crate) fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        parse_catalog(include_str!("../assets/mcp_catalog.json")).unwrap_or(Catalog {
            checked: String::new(),
            entries: Vec::new(),
        })
    })
}

fn catalog_entry(id: &str) -> Option<&'static CatalogEntry> {
    catalog().entries.iter().find(|entry| entry.id == id)
}

/// 内蔵の一覧から探します。探す語をすべて含む物（名前・題・鍵の語・説明）を返します。
pub(crate) fn find_in_catalog<'a>(catalog: &'a Catalog, query: &str) -> Vec<&'a CatalogEntry> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    catalog
        .entries
        .iter()
        .filter(|entry| {
            let haystack = format!(
                "{} {} {} {}",
                entry.id,
                entry.title.to_lowercase(),
                entry.keywords.join(" "),
                entry.description.to_lowercase()
            );
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .take(MAX_CATALOG_MATCHES)
        .collect()
}

/// ユーザーの PATH（MCP サーバーを起動するときと同じもの）に、そのコマンドがあるか。
fn on_path(command: &str) -> bool {
    crate::shell_path::user_path()
        .map(std::ffi::OsStr::to_owned)
        .or_else(|| std::env::var_os("PATH"))
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(command).is_file()))
}

/// 動かすのに要る物（`node` なら `npx`）が、この Mac にあるか。
fn missing_runtime(needs: Option<&str>) -> Option<String> {
    let needs = needs?;
    let command = match needs {
        "node" => "npx",
        "uv" => "uvx",
        other => other,
    };
    (!on_path(command)).then(|| needs.to_owned())
}

fn catalog_candidate(entry: &CatalogEntry) -> Value {
    json!({
        "origin": ServerOrigin::Catalog.id(),
        "catalog_id": entry.id,
        "title": entry.title,
        "description": entry.description,
        "config": entry.entry,
        "auth": entry.auth.id(),
        "keys": entry.secrets.iter().map(|(name, how_to)| json!({"name": name, "how_to": how_to})).collect::<Vec<_>>(),
        "missing_runtime": missing_runtime(entry.needs.as_deref()),
        "needs_oauth_client_id": entry.client_id_required,
        "setup": entry.setup,
        "source": entry.source,
    })
}

// ---- MCP Registry ----

/// Registry の候補の URL・パッケージ名が、上限の長さに収まるか。
fn short_url(text: &str) -> bool {
    text.chars().count() <= MAX_REGISTRY_URL_CHARS
}

/// Registry の答えから、候補を作ります（読めない物・長すぎる物は飛ばす）。
fn registry_candidates(answer: &Value, base: &str) -> Vec<Value> {
    let Some(items) = answer["servers"].as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            // 新しい形は `{server: {...}, _meta: {...}}`、古い形はそのまま。
            let server = if item["server"].is_object() {
                &item["server"]
            } else {
                item
            };
            let name = server["name"]
                .as_str()
                .filter(|name| name.chars().count() <= MAX_REGISTRY_NAME_CHARS)?;
            let remotes: Vec<Value> = server["remotes"]
                .as_array()
                .map(|remotes| {
                    remotes
                        .iter()
                        .filter_map(|remote| {
                            Some(json!({
                                "type": remote["type"].as_str()?,
                                "url": remote["url"].as_str().filter(|url| short_url(url))?,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let packages: Vec<Value> = server["packages"]
                .as_array()
                .map(|packages| {
                    packages
                        .iter()
                        .filter_map(|package| {
                            let env: Vec<Value> = package["environmentVariables"]
                                .as_array()
                                .map(|vars| {
                                    vars.iter()
                                        .filter_map(|var| {
                                            Some(json!({
                                                "name": var["name"].as_str()?,
                                                "is_secret": var["isSecret"].as_bool().unwrap_or(false),
                                                "is_required": var["isRequired"].as_bool().unwrap_or(false),
                                            }))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            Some(json!({
                                "registry_type": package["registryType"].as_str()?,
                                "identifier": package["identifier"].as_str().filter(|id| short_url(id))?,
                                "version": package["version"].as_str(),
                                "transport": package["transport"]["type"].as_str(),
                                "environment_variables": env,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if remotes.is_empty() && packages.is_empty() {
                return None;
            }
            Some(json!({
                "origin": ServerOrigin::Registry.id(),
                "name": name,
                "description": crate::tools::truncate_chars(server["description"].as_str().unwrap_or_default(), MAX_DESCRIPTION_CHARS),
                "version": server["version"].as_str(),
                "remotes": remotes,
                "packages": packages,
                "source": format!("{base}{REGISTRY_PATH}?search={}&version=latest", url_query(name)),
            }))
        })
        .collect()
}

fn url_query(text: &str) -> String {
    reqwest::Url::parse_with_params("http://q/", [("q", text)])
        .ok()
        .and_then(|url| {
            url.query()
                .map(|query| query.trim_start_matches("q=").to_owned())
        })
        .unwrap_or_default()
}

/// Registry で探します。
async fn find_in_registry(base: &str, query: &str) -> Result<Vec<Value>, String> {
    let url = reqwest::Url::parse_with_params(
        &format!("{base}{REGISTRY_PATH}"),
        [
            ("search", query),
            ("limit", &REGISTRY_LIMIT.to_string()),
            // 古い版も 1 件ずつ並ぶので、最新の版だけにする。
            ("version", "latest"),
        ],
    )
    .map_err(|error| error.to_string())?;
    let client = reqwest::Client::builder()
        .timeout(REGISTRY_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("the MCP Registry answered {}", response.status()));
    }
    // 大きすぎる答えで、メモリとモデルへの文を使い切らないよう、上限まで読む。
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        if body.len() + chunk.len() > MAX_REGISTRY_BYTES {
            return Err(format!(
                "the MCP Registry answer is larger than {MAX_REGISTRY_BYTES} bytes"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    let answer: Value = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    Ok(registry_candidates(&answer, base))
}

/// `mcp_find_server`: 内蔵の一覧と、Registry（`registry` があれば）から探します。
pub(crate) async fn find(args: &Value, registry: Option<&str>) -> ToolResult {
    let query = args["query"].as_str().map(str::trim).unwrap_or_default();
    if query.is_empty() {
        return ToolResult::error(
            "Give query: the service or purpose to look for (for example \"slack\").",
        );
    }
    let catalog = catalog();
    let built_in: Vec<Value> = find_in_catalog(catalog, query)
        .into_iter()
        .map(catalog_candidate)
        .collect();
    let (registry_found, registry_error) = match registry {
        Some(base) => match find_in_registry(base, query).await {
            Ok(found) => (found, None),
            Err(error) => (Vec::new(), Some(error)),
        },
        None => (Vec::new(), None),
    };
    let answer = json!({
        "built_in": built_in,
        "built_in_checked": catalog.checked,
        "registry": registry_found,
        "registry_error": registry_error,
        "next": "Prefer a built_in candidate: call mcp_add_server with catalog_id. Otherwise build url or command from a registry candidate (origin registry, origin_url its source) or from what you found on the web (origin web, origin_url the page). Write keys only as ${secret:name} in env or headers; never put a key in arguments.",
    });
    ToolResult::ok(serde_json::to_string_pretty(&answer).unwrap_or_default())
}

/// `mcp_read_output`: 置いた MCP のツールの結果の続きを読みます。読めるのは、結果の置き場（`media_dir`）の中の、
/// MCP の結果の拡張子のファイルで、このエージェントの会話が置いた物（`owns`）だけです（ほかのファイルや、ほかの
/// エージェントの結果を読む道にしない）。
/// 1 回に返す量は、結果のトークンの上限（`max_tokens`。`MAX_MCP_OUTPUT_TOKENS`）に収まるところまでです。
pub(crate) fn read_output(
    args: &Value,
    owns: &dyn Fn(&Path) -> bool,
    max_tokens: usize,
) -> ToolResult {
    read_output_in(&crate::read_media::media_dir(), args, owns, max_tokens)
}

pub(crate) fn read_output_in(
    dir: &Path,
    args: &Value,
    owns: &dyn Fn(&Path) -> bool,
    max_tokens: usize,
) -> ToolResult {
    let path = args["path"].as_str().map(str::trim).unwrap_or_default();
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    // 断るときは、渡されたパスを文に書き戻さない（ツールの結果の行に、ほかのパスの字を残さない）。
    let refused = || {
        ToolResult::error(
            "That is not a saved MCP tool result of this conversation. Give the path that the result showed.",
        )
    };
    let (Ok(file), Ok(dir)) = (std::fs::canonicalize(path), std::fs::canonicalize(dir)) else {
        return refused();
    };
    let saved = file.parent() == Some(dir.as_path())
        && file.file_name().is_some_and(|name| {
            name.to_string_lossy()
                .ends_with(&format!(".{}", mcp::OUTPUT_EXTENSION))
        })
        && owns(&file);
    if !saved {
        return refused();
    }
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) => return ToolResult::error(error.to_string()),
    };
    let total = text.chars().count();
    let rest: String = text.chars().skip(offset).collect();
    let part = mcp::head_within_tokens(&rest, max_tokens).to_owned();
    let end = (offset + part.chars().count()).min(total);
    let mut output = part;
    if end < total {
        output.push_str(&format!(
            "\n…\n[Characters {offset}–{end} of {total}. Read more with offset {end}.]"
        ));
    } else {
        output.push_str(&format!("\n[End of the result ({total} characters).]"));
    }
    ToolResult::ok(output)
}

/// `mcp_list_servers`: 置き場ごとのサーバーと、つながり具合。キーの値は返しません（つなぐ先は `${…}` を書いてあった
/// まま出し、秘密らしい値と、エラーの文に出てきた設定の値は伏せる。`config` は `statuses` を作った設定）。
pub(crate) fn list(statuses: &[mcp::ServerStatus], config: &mcp::Config) -> ToolResult {
    let servers: Vec<Value> = statuses
        .iter()
        .map(|status| {
            let target = config
                .servers
                .iter()
                .find(|server| server.name == status.name)
                .map(|server| config.as_written(server).remote_detail())
                .map(|target| crate::masking::Masker::default().line(&target))
                .unwrap_or_default();
            let shown = |error: &str| config.hide_values(&status.name, error);
            let state = match &status.state {
                mcp::ServerState::Connected(tools) => {
                    json!({"state": "connected", "tools": tools.len()})
                }
                mcp::ServerState::Denied => json!({"state": "denied"}),
                mcp::ServerState::Failed(error) => {
                    json!({"state": "failed", "error": shown(error)})
                }
                mcp::ServerState::Waiting => json!({"state": "waiting"}),
                mcp::ServerState::Invalid(mcp::ConfigProblem::Secret(
                    mcp::SecretProblem::Missing(names),
                )) => json!({"state": "needs_keys", "keys": names}),
                mcp::ServerState::Invalid(problem) => {
                    json!({"state": "invalid", "error": problem.to_string()})
                }
                mcp::ServerState::NeedsLogin { signing_in, .. } => {
                    json!({"state": "needs_login", "signing_in": signing_in})
                }
                mcp::ServerState::AuthFailed(error) => {
                    json!({"state": "login_failed", "error": shown(&error.to_string())})
                }
            };
            let mut item = json!({
                "name": status.name,
                "place": status.source.map(ConfigSource::id),
                "transport": status.transport,
                "target": target,
            });
            if crate::masking::hides(&target) {
                item["note"] = json!(HIDDEN_NOTE);
            }
            if let (Some(item), Some(state)) = (item.as_object_mut(), state.as_object()) {
                item.extend(state.clone());
            }
            item
        })
        .collect();
    ToolResult::ok(
        serde_json::to_string_pretty(&json!({
            "servers": servers,
            "writable_places": ["global", "workspace"],
        }))
        .unwrap_or_default(),
    )
}

/// 一覧のつなぐ先に伏せた値があるときと、伏せた字を書き戻そうとしたときの一言。`${secret:名前}` は `env` と `headers`
/// でしか使えないので、引数と URL には環境変数の参照を勧める。
const HIDDEN_NOTE: &str = "<hidden> stands for a value that looks secret. The settings hold the real value; never write <hidden> back. In env and headers, write the key as ${secret:name} and the user enters it on the key card. In command, args and url that form does not work: move the key to env or headers if the server supports it; otherwise ask the user to set an environment variable and write ${NAME}.";

// ---- 中身を作る ----

/// `env`・`headers` の値で、参照の前に付けてよい決まった字（空も含む）。
const REFERENCE_PREFIXES: [&str; 5] = ["", "Bearer ", "Basic ", "Token ", "token "];

/// 参照 1 つ（`${secret:名前}` か `${環境変数の名前}`）だけか。既定（`:-…`）は書かせない（既定に生の値を書けるため）。
fn single_reference(text: &str) -> bool {
    let Some(inner) = text
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    match inner.strip_prefix(mcp::SECRET_PREFIX) {
        Some(name) => mcp::valid_secret_name(name),
        None => {
            let mut chars = inner.chars();
            chars
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
    }
}

/// `env`・`headers` の値として受ける形か。決まった前置き（`REFERENCE_PREFIXES`）と、参照 1 つの組だけを受けます
/// （キーを引数で受け取らない決まりの歯止め。値の形で見るので、名前に関わらず生の値を断る）。
pub(crate) fn reference_value(value: &str) -> bool {
    REFERENCE_PREFIXES
        .iter()
        .any(|prefix| value.strip_prefix(prefix).is_some_and(single_reference))
}

/// 書く設定の `env`・`headers` の中で、参照の形でない値（`(欄, 名前, 値)`）。確認のカードにそのまま出し、
/// あればマスターに答えさせず人に回します（キーを生で書いていないかを、人が見てから許す）。
pub(crate) fn plain_values(entry: &Value) -> Vec<(&'static str, String, String)> {
    let mut plain = Vec::new();
    for field in ["env", "headers"] {
        if let Some(values) = entry[field].as_object() {
            for (name, value) in values {
                let text = value.as_str().unwrap_or_default();
                if !reference_value(text) {
                    plain.push((field, name.clone(), text.to_owned()));
                }
            }
        }
    }
    plain
}

fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_SERVER_NAME_CHARS
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// 引数の文字列の対応表（`env`・`headers`）。
fn string_map(args: &Value, key: &str) -> Result<Option<Map<String, Value>>, String> {
    match &args[key] {
        Value::Null => Ok(None),
        Value::Object(map) => {
            if map.values().any(|value| !value.is_string()) {
                return Err(format!("{key} values must be strings."));
            }
            // 空の `{}` は「消す」（渡さなかった `None` とは分ける。直すときに元の値を残さない）。
            Ok(Some(map.clone()))
        }
        _ => Err(format!("{key} must be an object of strings.")),
    }
}

/// OAuth の client ID の形を確かめます（英数字と `.` `_` `-` `:`、`MAX_CLIENT_ID_CHARS` 字まで）。
/// client secret や URL を取り違えて入れたものを書かないため。
fn check_client_id(client_id: &str) -> Result<(), String> {
    let ok = client_id.chars().count() <= MAX_CLIENT_ID_CHARS
        && client_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "oauth_client_id must be the client ID only (letters, digits, . _ - :, up to {MAX_CLIENT_ID_CHARS} characters). Never pass the client secret: the user types it on the sign-in card."
        ))
    }
}

/// 引数から、書く設定の 1 件と、出どころを作ります。
fn entry_from_args(args: &Value) -> Result<(Value, ServerOrigin, Option<String>), String> {
    let text = |key: &str| {
        args[key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let url = text("url");
    let command = text("command");
    if let Some(id) = text("catalog_id") {
        if url.is_some() || command.is_some() {
            return Err("Give either catalog_id or url/command, not both.".to_owned());
        }
        let entry = catalog_entry(id).ok_or_else(|| {
            format!(
                "{id} is not in the built-in catalog. Use mcp_find_server to see the built-in ids."
            )
        })?;
        let mut config = entry.entry.clone();
        match (entry.client_id_required, text("oauth_client_id")) {
            (true, Some(client_id)) => {
                check_client_id(client_id)?;
                config["oauth"]["clientId"] = json!(client_id);
            }
            (true, None) => {
                return Err(format!(
                    "{id} needs an OAuth client ID that the user creates: {}",
                    entry.setup.as_deref().unwrap_or("see its source")
                ));
            }
            (false, Some(_)) => {
                return Err(format!("{id} does not take oauth_client_id."));
            }
            (false, None) => {}
        }
        return Ok((config, ServerOrigin::Catalog, Some(entry.source.clone())));
    }
    let origin = match text("origin").and_then(ServerOrigin::from_id) {
        Some(origin @ (ServerOrigin::Registry | ServerOrigin::Web | ServerOrigin::User)) => origin,
        _ => {
            return Err(
                "Give origin: registry, web or user (where the server came from), or use catalog_id for a built-in server."
                    .to_owned(),
            );
        }
    };
    let origin_url = text("origin_url").map(str::to_owned);
    if matches!(origin, ServerOrigin::Registry | ServerOrigin::Web) {
        let ok = origin_url
            .as_deref()
            .and_then(|url| reqwest::Url::parse(url).ok())
            .is_some_and(|url| url.scheme() == "https");
        if !ok {
            return Err("Give origin_url: the https page where you found the server.".to_owned());
        }
    }
    let env = string_map(args, "env")?;
    let headers = string_map(args, "headers")?;
    let mut entry = Map::new();
    match (url, command) {
        (Some(url), None) => {
            let parsed = reqwest::Url::parse(url).map_err(|_| format!("{url} is not a URL."))?;
            let local = parsed
                .host_str()
                .is_some_and(|host| host == "localhost" || host == "127.0.0.1" || host == "[::1]");
            if parsed.scheme() != "https" && !(parsed.scheme() == "http" && local) {
                return Err("The url must be https (http only for localhost).".to_owned());
            }
            if env.as_ref().is_some_and(|env| !env.is_empty()) {
                return Err("env is only for servers started with command.".to_owned());
            }
            let kind = match text("type") {
                None | Some("http") | Some("streamable-http") => "http",
                Some("sse") => "sse",
                Some(other) => {
                    return Err(format!("type {other} is not supported (use http or sse)."));
                }
            };
            entry.insert("type".to_owned(), json!(kind));
            entry.insert("url".to_owned(), json!(url));
            if let Some(headers) = headers {
                // 参照でない値も書ける（Claude Code と同じ）。確認のカードに値をそのまま出し、人に回す。
                // 空の `{}` もいったん入れ（直すときに元の値を残さない印）、書く前に除く（`drop_cleared_fields`）。
                entry.insert("headers".to_owned(), Value::Object(headers));
            }
            if let Some(client_id) = text("oauth_client_id") {
                check_client_id(client_id)?;
                entry.insert("oauth".to_owned(), json!({"clientId": client_id}));
            }
        }
        (None, Some(command)) => {
            if headers.as_ref().is_some_and(|headers| !headers.is_empty())
                || text("oauth_client_id").is_some()
            {
                return Err("headers and oauth_client_id are only for servers with url.".to_owned());
            }
            let args_list = match &args["args"] {
                Value::Null => Vec::new(),
                Value::Array(items) if items.iter().all(Value::is_string) => items.clone(),
                _ => return Err("args must be a list of strings.".to_owned()),
            };
            entry.insert("command".to_owned(), json!(command));
            if !args_list.is_empty() {
                entry.insert("args".to_owned(), Value::Array(args_list));
            }
            if let Some(env) = env {
                // 参照でない値（`MODE=fast` など）も書ける。確認のカードに値をそのまま出し、人に回す。
                // 空の `{}` は、headers と同じく「消す」印。
                entry.insert("env".to_owned(), Value::Object(env));
            }
        }
        _ => {
            return Err(
                "Give either url (a remote server) or command (a local server).".to_owned(),
            );
        }
    }
    Ok((Value::Object(entry), origin, origin_url))
}

/// つなぎ方を決める欄（AI が直すときは、いつも新しい物にする）。
const TRANSPORT_FIELDS: [&str; 4] = ["type", "url", "command", "args"];
/// URL でつなぐサーバー（HTTP・SSE）だけが使う欄。
const REMOTE_ONLY_FIELDS: [&str; 3] = ["headers", "headersHelper", "oauth"];
/// コマンドで起動するサーバー（stdio）だけが使う欄。
const LOCAL_ONLY_FIELDS: [&str; 1] = ["env"];

/// 直すときに、元の設定 `written` の欄を、新しい設定 `entry` に残します（人が書いた物を、黙って減らさない）。
/// - つなぎ方の欄（`type`・`url`・`command`・`args`）は、新しい物にする。
/// - 新しいつなぎ方で使わない欄は残さない（URL でつなぐなら `env` を、コマンドで起動するなら `headers`・
///   `headersHelper`・`oauth` を捨てる）。
/// - `headers`・`env` は、AI が渡したときだけ置き換え、渡さなかったときは元のまま（`${secret:…}` の参照も）。
/// - `oauth` は、AI が書く `clientId` のほかの欄（`redirectHost` など）を残し、AI が書かなかったときは元のまま。
/// - ほかの欄（`headersHelper`・`timeout`、知らない欄）は元のまま。
fn keep_human_fields(written: &Value, mut entry: Value) -> Value {
    let remote = entry.get("url").is_some();
    let (Some(written), Some(fields)) = (written.as_object(), entry.as_object_mut()) else {
        return entry;
    };
    for (key, value) in written {
        let name = key.as_str();
        let unused = if remote {
            LOCAL_ONLY_FIELDS.contains(&name)
        } else {
            REMOTE_ONLY_FIELDS.contains(&name)
        };
        if TRANSPORT_FIELDS.contains(&name) || unused {
            continue;
        }
        if name == "oauth"
            && let (Some(oauth), Some(old)) = (
                fields.get_mut(key).and_then(Value::as_object_mut),
                value.as_object(),
            )
        {
            for (field, old_value) in old {
                oauth
                    .entry(field.clone())
                    .or_insert_with(|| old_value.clone());
            }
            continue;
        }
        fields.entry(key.clone()).or_insert_with(|| value.clone());
    }
    entry
}

/// 消す印の空の `headers`・`env`（`{}`）を、書く設定から除きます（元の値を残さずに、欄ごと無くす）。
fn drop_cleared_fields(entry: &mut Value) {
    if let Some(fields) = entry.as_object_mut() {
        for key in ["headers", "env"] {
            if fields
                .get(key)
                .and_then(Value::as_object)
                .is_some_and(Map::is_empty)
            {
                fields.remove(key);
            }
        }
    }
}

/// 設定に書いたキーの名前（`env` と `headers` の値の `${secret:…}`）。
fn entry_secrets(entry: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for field in ["env", "headers"] {
        if let Some(values) = entry[field].as_object() {
            for value in values.values().filter_map(Value::as_str) {
                for name in mcp::secret_names(value) {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
    }
    names
}

/// 足す・直す・消すの中身を作ります（まだ書かない）。`config` は今の設定（どこに何があるか）。
pub(crate) fn plan(tool: &str, args: &Value, config: &mcp::Config) -> Result<McpChange, String> {
    let action = match tool {
        ADD => McpAction::Add,
        UPDATE => McpAction::Update,
        REMOVE => McpAction::Remove,
        _ => return Err(format!("{tool} does not change MCP settings.")),
    };
    let server = args["name"].as_str().map(str::trim).unwrap_or_default();
    if !valid_server_name(server) {
        return Err(format!(
            "Give name: the server name (letters, digits, _ and -, up to {MAX_SERVER_NAME_CHARS} characters)."
        ));
    }
    // 一覧や確認の答えで伏せた字を、そのまま設定に書き戻させない（本当の値が消える）。
    if crate::masking::hides(&args.to_string()) {
        return Err(HIDDEN_NOTE.to_owned());
    }
    let current = config.source_of(server);
    let place = match action {
        McpAction::Add => {
            if let Some(source) = current {
                return Err(format!(
                    "{server} is already in the {} settings. Use mcp_update_server to change it, or pick another name.",
                    source.id()
                ));
            }
            match args["place"].as_str() {
                None | Some("global") => ConfigSource::Global,
                Some("workspace") => ConfigSource::Workspace,
                Some(_) => return Err("place must be global or workspace.".to_owned()),
            }
        }
        McpAction::Update | McpAction::Remove => match current {
            None => {
                return Err(format!(
                    "{server} is not in the MCP settings. See mcp_list_servers."
                ));
            }
            Some(source) if !source.writable() => {
                return Err(format!(
                    "{server} is written in .mcp.json, which tanacode-ex does not change (it is shared with Claude Code). Ask the user to edit it."
                ));
            }
            Some(source) => source,
        },
    };
    if action == McpAction::Remove {
        let target = config
            .servers
            .iter()
            .find(|config| config.name == server)
            // 消すのに値は要らないので、`${…}` を置き換えた値は出さない。
            .map(|server| config.as_written(server).target())
            .unwrap_or_default();
        return Ok(McpChange {
            action,
            server: server.to_owned(),
            place,
            entry: String::new(),
            target,
            secrets: Vec::new(),
            origin: ServerOrigin::Existing,
            origin_url: None,
            forget_credentials: args["forget_credentials"].as_bool().unwrap_or(false),
            fingerprint: None,
        });
    }
    let (mut entry, origin, origin_url) = entry_from_args(args)?;
    // 直すときは、AI が書けない欄（人が書いた `headersHelper`・`timeout` など）を残す。確認のカードに出す設定にも
    // 入れて、人が全体を見て許す。
    // 残すのは、直す置き場（`place`）に書いてある 1 件の欄だけ（ほかの置き場の同じ名前の物は使わない）。
    if action == McpAction::Update
        && let Some(written) = config.entry_in(server, place)
    {
        entry = keep_human_fields(written, entry);
    }
    drop_cleared_fields(&mut entry);
    let parsed = mcp::check_entry(server, &entry, place).map_err(|problem| problem.to_string())?;
    let secrets = entry_secrets(&entry);
    if let Some(bad) = secrets.iter().find(|name| !mcp::valid_secret_name(name)) {
        return Err(format!(
            "The key name {bad} is not allowed (letters, digits, _ - . only)."
        ));
    }
    Ok(McpChange {
        action,
        server: server.to_owned(),
        place,
        entry: serde_json::to_string_pretty(&entry).unwrap_or_default(),
        target: parsed.target(),
        secrets,
        origin,
        origin_url,
        forget_credentials: false,
        fingerprint: None,
    })
}

// ---- 書く ----

/// 許された変更を、置き場のファイルに書きます。ほかのサーバーと、ほかの項目はそのまま残します。
/// 読めない（JSON でない）ファイルは書き換えません（人が書いた物を壊さないため）。
pub(crate) fn apply(change: &McpChange, places: &Places) -> Result<(), String> {
    let path = places.file(change.place)?;
    // 読んで直して書くあいだに、ほかのエージェントが同じファイルを書かないよう、アプリの中で 1 つずつにする。
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    write_entry(&path, change)
}

/// 読んで直して書くのを、ほかの物（人・ほかのアプリ）が間に書き換えたときに、やり直す回数の上限。
const MAX_WRITE_TRIES: usize = 3;

/// 読んだときの中身（無ければ `None`）を覚え、置き換える直前に比べます。間に変わっていたら、読み直してやり直します
/// （アプリの外の書き換えを、古い中身で上書きしない）。
fn write_entry(path: &Path, change: &McpChange) -> Result<(), String> {
    for _ in 0..MAX_WRITE_TRIES {
        if write_entry_once(path, change)? {
            return Ok(());
        }
    }
    Err(format!(
        "{} kept changing while writing; nothing was changed. Try again.",
        path.display()
    ))
}

/// 1 回読んで直して書きます。読んだあとにファイルが変わっていて、書かなかったら `false`。
fn write_entry_once(path: &Path, change: &McpChange) -> Result<bool, String> {
    let original = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("Cannot read {}: {error}", path.display())),
    };
    let mut root = match &original {
        Some(text) => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| {
                format!(
                    "{} is not a JSON object; fix it by hand first.",
                    path.display()
                )
            })?,
        None => json!({}),
    };
    let Some(object) = root.as_object_mut() else {
        return Err(format!("{} is not a JSON object.", path.display()));
    };
    let servers = object.entry("mcpServers").or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        return Err(format!(
            "mcpServers in {} is not an object.",
            path.display()
        ));
    };
    // 許したときから今までに、ファイルが変わっていないかを比べ直す（足すなら無いこと、直す・消すならあること）。
    let present = servers.contains_key(&change.server);
    match change.action {
        McpAction::Add if present => {
            return Err(format!(
                "{} was added to {} in the meantime; nothing was changed. Use mcp_update_server.",
                change.server,
                path.display()
            ));
        }
        McpAction::Update | McpAction::Remove if !present => {
            return Err(format!(
                "{} is no longer in {}; nothing was changed.",
                change.server,
                path.display()
            ));
        }
        McpAction::Add | McpAction::Update => {
            let entry: Value =
                serde_json::from_str(&change.entry).map_err(|error| error.to_string())?;
            servers.insert(change.server.clone(), entry);
        }
        McpAction::Remove => {
            servers.remove(&change.server);
        }
    }
    let text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())? + "\n";
    replace_file(path, &text, original.as_deref())
}

/// 一時ファイルの名前を重ならないようにする番号。
static TEMPORARY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// ファイルを、途中で切れても壊れた中身を残さないよう、隣に書いて fsync してから置き換えます。
/// リンク（symlink）なら、リンクの先を置き換えます（リンクを残す）。前のファイルの権限は保ちます。
/// `original` は読んだときの中身（無かったら `None`）。置き換える直前に比べ、変わっていたら置き換えずに `false`。
fn replace_file(path: &Path, text: &str, original: Option<&str>) -> Result<bool, String> {
    use std::io::Write;
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path)
            .map_err(|error| format!("Cannot follow the link {}: {error}", path.display()))?,
        _ => path.to_path_buf(),
    };
    let dir = target
        .parent()
        .ok_or_else(|| format!("{} has no folder.", target.display()))?;
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("Cannot create {}: {error}", dir.display()))?;
    let permissions = std::fs::metadata(&target)
        .ok()
        .map(|meta| meta.permissions());
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let seq = TEMPORARY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<bool> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        // 読んだときから変わっていたら、置き換えない（読み直してやり直す）。
        let now = match std::fs::read_to_string(&target) {
            Ok(now) => Some(now),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if now.as_deref() != original {
            let _ = std::fs::remove_file(&temporary);
            return Ok(false);
        }
        std::fs::rename(&temporary, &target)?;
        // 置き換えたことをフォルダにも書き込む。
        std::fs::File::open(dir)?.sync_all()?;
        Ok(true)
    })();
    written.map_err(|error| {
        // 置き換えられなかった一時ファイルは残さない。
        let _ = std::fs::remove_file(&temporary);
        format!("Cannot write {}: {error}", target.display())
    })
}

// ---- 待っていたエージェントを起こす印 ----

/// エージェントが、人の何を待っているか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitKind {
    /// OAuth のログイン。
    Login,
    /// キー（`${secret:…}`）の入力。
    Secret,
}

/// エージェントごとの「MCP サーバーのログイン・キーを待っている」印。ログインが済むかキーが入ったら「済んだ」にし、
/// エージェントが動いていなければ（ターンが終わるのを待って）起こします。
///
/// 印はアプリを閉じると消えます（保存しない）。開き直したあとは、MCP サーバーもつなぎ直しになり、次の依頼の
/// 初めにログイン・キーのカードがまた出るので、そのときに印を付け直します（閉じる前に済んだ分は起こさない）。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct McpWaits {
    /// サーバーの名前・待っている物・済んだか。
    waits: Vec<(String, WaitKind, bool)>,
    /// 起こそうとして始められなかった（`restore`）ときの、起こせるかに効く物の目印（接続・モデル・作業フォルダなど。
    /// 画面が作る）。目印が同じあいだは試し直さず（毎フレーム試さない）、失敗の知らせも出し直さない。
    blocked: Option<String>,
}

impl McpWaits {
    /// 済んだ印があるか。
    pub(crate) fn has_done(&self) -> bool {
        self.waits.iter().any(|(_, _, done)| *done)
    }

    /// 起こしに行ってよいか。済んだ印があり、起こせなかったときから変わり目があった（目印が違う・止めを解いた）とき。
    pub(crate) fn ready_to_wake(&self, fingerprint: &str) -> bool {
        self.has_done() && self.blocked.as_deref() != Some(fingerprint)
    }

    /// 起こせなかった物を、済んだ印に戻します。`fingerprint`（そのときの目印）が変わるか、依頼が始まる（`unblock`）まで
    /// 試し直しません。続けて失敗した初めの 1 回なら `true`（知らせを出す）。
    pub(crate) fn restore(&mut self, done: Vec<(String, WaitKind)>, fingerprint: String) -> bool {
        for (server, kind) in done {
            self.wait(&server, kind);
            self.done(&server, kind);
        }
        self.blocked.replace(fingerprint).is_none()
    }

    /// 起こせた・依頼が始まった（変わり目。次の機会に試し直し、次に起こせなかったときは、また知らせる）。
    pub(crate) fn unblock(&mut self) {
        self.blocked = None;
    }

    /// まだ済んでいない、`kind` を待っているサーバー。
    pub(crate) fn pending_of(&self, kind: WaitKind) -> Vec<String> {
        self.pending()
            .into_iter()
            .filter(|(_, waiting)| *waiting == kind)
            .map(|(server, _)| server)
            .collect()
    }
    /// 待ち始めます（同じ物を待っていれば、済んでいない状態に戻す）。
    pub(crate) fn wait(&mut self, server: &str, kind: WaitKind) {
        match self
            .waits
            .iter_mut()
            .find(|(name, waiting, _)| name == server && *waiting == kind)
        {
            Some(wait) => wait.2 = false,
            None => self.waits.push((server.to_owned(), kind, false)),
        }
    }

    /// まだ済んでいない、待っている物（サーバーの名前と種類）。
    pub(crate) fn pending(&self) -> Vec<(String, WaitKind)> {
        self.waits
            .iter()
            .filter(|(_, _, done)| !done)
            .map(|(name, kind, _)| (name.clone(), *kind))
            .collect()
    }

    /// 済んだことにします。待っていなければ何もせず `false`（待っていたエージェントだけを起こす）。
    pub(crate) fn done(&mut self, server: &str, kind: WaitKind) -> bool {
        let found = self
            .waits
            .iter_mut()
            .find(|(name, waiting, _)| name == server && *waiting == kind);
        match found {
            Some(wait) => {
                wait.2 = true;
                true
            }
            None => false,
        }
    }

    /// 待つのをやめます（ログインをやめた・つなぎ直したなど、済まずに待ちが無くなった）。
    pub(crate) fn forget(&mut self, server: &str, kind: WaitKind) {
        self.waits
            .retain(|(name, waiting, _)| !(name == server && *waiting == kind));
    }

    /// 起こしてよければ（`busy` でなければ）、済んだ物を外して返します。動いている間は、済んだ印を残します
    /// （ターンが終わったあとで起こす）。
    pub(crate) fn take_done(&mut self, busy: bool) -> Vec<(String, WaitKind)> {
        if busy {
            return Vec::new();
        }
        let mut done = Vec::new();
        self.waits.retain(|(name, kind, finished)| {
            if *finished {
                done.push((name.clone(), *kind));
            }
            !finished
        });
        done
    }
}

// ---- ツールの定義 ----

pub(crate) fn definitions(role: AgentRole) -> Vec<serde_json::Value> {
    let no_secret = " Never ask the user for an API key, token or password and never put one in arguments or messages: write keys only as ${secret:name} in env or headers, and the user types them on a card (they are kept in the keychain).";
    let confirm = " The change may need permission first. Then this call does not wait, and the answer arrives later as a new message. If it is allowed, call this tool again with exactly the same arguments and the change is made once.";
    let server_fields = json!({
        "name": {"type": "string", "description": "Server name (letters, digits, _ and -). Its tools are named mcp__<name>__<tool>."},
        "catalog_id": {"type": "string", "description": "Id of a built-in server from mcp_find_server. When given, url, command, args, env, headers and origin are not used."},
        "url": {"type": "string", "description": "URL of a remote server (https)."},
        "type": {"type": "string", "enum": ["http", "sse"], "description": "Remote transport: http (Streamable HTTP, default) or sse (legacy)."},
        "headers": {"type": "object", "additionalProperties": {"type": "string"}, "description": "HTTP headers for a remote server. Write a key only as a reference such as \"Bearer ${secret:linear-key}\" (never put a key itself in arguments). Plain values that are not keys are shown to the user on the permission card. Do not add Authorization for OAuth servers: sign-in is handled by tanacode-ex. With mcp_update_server: omit headers to keep the current ones, pass {} to remove them, or pass values to replace them."},
        "command": {"type": "string", "description": "Command of a local server, for example npx or uvx."},
        "args": {"type": "array", "items": {"type": "string"}, "description": "Arguments of the command."},
        "env": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Environment variables for a local server. Write a key only as \"${secret:name}\" (a keychain key the user enters on a card; never put a key itself in arguments) or \"${VAR}\" (an environment variable). Plain values that are not keys (such as MODE=fast) are allowed and shown to the user on the permission card. With mcp_update_server: omit env to keep the current values, pass {} to remove them, or pass values to replace them."},
        "origin": {"type": "string", "enum": ["registry", "web", "user"], "description": "Where the server came from when catalog_id is not used: registry (MCP Registry), web (you searched the web) or user (the user gave it)."},
        "origin_url": {"type": "string", "description": "The https page where you found the server (required for registry and web)."},
        "oauth_client_id": {"type": "string", "description": "OAuth client ID the user created, for a server without dynamic client registration (a built-in candidate with needs_oauth_client_id, such as Slack). A client ID is not a secret; the user types the client secret on the sign-in card."},
    });
    let mut add_fields = server_fields.clone();
    if let Some(fields) = add_fields.as_object_mut() {
        fields.insert(
            "place".to_owned(),
            json!({"type": "string", "enum": ["global", "workspace"], "description": "global (default): used in every work folder (Slack, Notion and the like). workspace: only this work folder's .tanacode/mcp.json (a database of this repository and the like)."}),
        );
    }
    let mut definitions = vec![
        function(
            FIND,
            "Look for an MCP server to connect (for example when the user says \"connect Slack\"). Searches tanacode-ex's built-in catalog first, then the official MCP Registry. Each candidate shows how it connects (url or command), whether it uses OAuth sign-in or keys, and where it came from. If nothing fits, you may search the web, but say so with origin web when adding.",
            json!({"query": {"type": "string", "description": "Service or purpose, for example \"slack\" or \"issue tracker\"."}}),
            &["query"],
        ),
        function(
            LIST,
            "List the MCP servers in tanacode-ex's settings (app-wide, this work folder's .tanacode/mcp.json and .mcp.json) and their state: connected (with the number of tools), waiting, needs_login, needs_keys, failed or invalid. Key values are never shown.",
            json!({}),
            &[],
        ),
        function(
            READ_OUTPUT,
            "Read the rest of an MCP tool result that was too long to return at once and was saved to a file (the result tells the path). Returns, from offset, as much as fits in the MCP result token limit (MAX_MCP_OUTPUT_TOKENS), and tells the next offset.",
            json!({
                "path": {"type": "string", "description": "The saved path that the MCP tool result showed."},
                "offset": {"type": "integer", "description": "Character offset to start from (0 for the beginning)."},
            }),
            &["path"],
        ),
    ];
    if !role.may_set_up_mcp() {
        return definitions;
    }
    definitions.extend([
        function(
            ADD,
            &format!(
                "Add an MCP server to tanacode-ex's settings and connect it right away. Use mcp_find_server first and prefer catalog_id. tanacode-ex only writes its own settings (never Claude Code's). A remote server that needs OAuth shows the user a sign-in card by itself; a server whose keys are not in the keychain shows a key card. Then end your turn saying you will continue after the user signs in or enters the key: you are woken when sign-in finishes.{confirm}{no_secret}"
            ),
            add_fields,
            &["name"],
        ),
        function(
            UPDATE,
            &format!(
                "Replace the settings of an MCP server that tanacode-ex's settings already have (not .mcp.json), in the same place, and reconnect it.{confirm}{no_secret}"
            ),
            server_fields,
            &["name"],
        ),
        function(
            REMOVE,
            &format!(
                "Remove an MCP server from tanacode-ex's settings (not .mcp.json) and stop it. The OAuth sign-in is kept unless forget_credentials is true; keys (${{secret:…}}) are always kept because other servers may use them.{confirm}"
            ),
            json!({
                "name": {"type": "string", "description": "Server name."},
                "forget_credentials": {"type": "boolean", "description": "Also sign out of its OAuth sign-in (revoke the tokens and delete them here). Sign-in is kept per URL, so other servers with the same URL are signed out too. Default false."},
            }),
            &["name"],
        ),
        function(
            REQUEST_LOGIN,
            "Show the user the sign-in card again for an MCP server that is waiting for OAuth sign-in (for example after they chose Later). Only the user can sign in; you never get the sign-in URL.",
            json!({"name": {"type": "string", "description": "Server name."}}),
            &["name"],
        ),
        function(
            REQUEST_SECRET,
            "Show the user the card to enter the keys (${secret:…}) that an MCP server needs and that are not in the keychain yet. Only the user types keys.",
            json!({"name": {"type": "string", "description": "Server name."}}),
            &["name"],
        ),
    ]);
    definitions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn ユーザーの_path_にあるコマンドはインストール済みと判定する() {
        use crate::shell_path::tests::{FixedPath, script};
        let tools = tempfile::tempdir().unwrap();
        script(&tools.path().join("tanacode-ex-test-runtime"), "exit 0");
        let needs = Some("tanacode-ex-test-runtime");
        assert_eq!(missing_runtime(needs).as_deref(), needs);
        let _path = FixedPath::before_current(tools.path());
        assert_eq!(missing_runtime(needs), None);
    }

    fn config_in(dir: &Path, global: &Path) -> mcp::Config {
        mcp::load_with(dir, Some(global), &|_| None)
    }

    #[test]
    fn 直すときは_人が書いた_headers_helper_や_timeout_などの欄を残し_確認の設定にも出す() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("mcp.json");
        std::fs::write(
            &global,
            r#"{"mcpServers": {"acme": {"type": "http", "url": "https://mcp.acme.example/mcp", "headers": {"X-Old": "o"}, "headersHelper": "get-token", "timeout": 120000, "oauth": {"clientId": "old", "redirectHost": "127.0.0.1"}}}}"#,
        )
        .unwrap();
        let places = Places {
            workspace: dir.path().to_path_buf(),
            global: Some(global.clone()),
        };
        let args = json!({"name": "acme", "url": "https://mcp2.acme.example/mcp", "origin": "user", "oauth_client_id": "new"});
        let change = plan(UPDATE, &args, &config_in(dir.path(), &global)).unwrap();
        // 確認に出す設定に、残す欄も入っている（人が全体を見て許す）。
        let shown: Value = serde_json::from_str(&change.entry).unwrap();
        assert_eq!(shown["headersHelper"], "get-token");
        apply(&change, &places).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        let acme = &written["mcpServers"]["acme"];
        // つなぎ方は新しい物に、AI が書けない欄と、AI が渡さなかった headers は元のまま。
        assert_eq!(acme["url"], "https://mcp2.acme.example/mcp");
        assert_eq!(acme["headers"], json!({"X-Old": "o"}));
        assert_eq!(acme["headersHelper"], "get-token");
        assert_eq!(acme["timeout"], 120000);
        assert_eq!(
            acme["oauth"],
            json!({"clientId": "new", "redirectHost": "127.0.0.1"})
        );
        // AI が oauth を書かなかったときは、元のログインの設定を残す。
        let args =
            json!({"name": "acme", "url": "https://mcp3.acme.example/mcp", "origin": "user"});
        let change = plan(UPDATE, &args, &config_in(dir.path(), &global)).unwrap();
        apply(&change, &places).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["acme"]["oauth"]["clientId"], "new");
        // AI が headers を渡したときだけ置き換える。
        let args = json!({"name": "acme", "url": "https://mcp3.acme.example/mcp", "origin": "user", "headers": {"X-New": "n"}});
        let change = plan(UPDATE, &args, &config_in(dir.path(), &global)).unwrap();
        let shown: Value = serde_json::from_str(&change.entry).unwrap();
        assert_eq!(shown["headers"], json!({"X-New": "n"}));
        // カードに出す、残る headersHelper と新しいつなぐ先のホスト。
        assert_eq!(change.headers_helper().as_deref(), Some("get-token"));
        assert_eq!(change.host().as_deref(), Some("mcp3.acme.example"));
    }

    #[test]
    fn headers_と_env_は_渡さなければ残し_空なら消し_値なら置き換える() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("mcp.json");
        let written = r#"{"mcpServers": {"web": {"type": "http", "url": "https://a.example/", "headers": {"X-Old": "o"}}, "local": {"command": "srv", "env": {"MODE": "fast"}}}}"#;
        let update = |args: Value| {
            std::fs::write(&global, written).unwrap();
            let change = plan(UPDATE, &args, &config_in(dir.path(), &global)).unwrap();
            serde_json::from_str::<Value>(&change.entry).unwrap()
        };
        let web = |extra: Value| {
            let mut args = json!({"name": "web", "url": "https://a.example/", "origin": "user"});
            if let Value::Object(extra) = extra {
                args.as_object_mut().unwrap().extend(extra);
            }
            update(args)
        };
        let local = |extra: Value| {
            let mut args = json!({"name": "local", "command": "srv", "origin": "user"});
            if let Value::Object(extra) = extra {
                args.as_object_mut().unwrap().extend(extra);
            }
            update(args)
        };
        // 渡さなければ、今の値を残す。
        assert_eq!(web(json!({}))["headers"], json!({"X-Old": "o"}));
        assert_eq!(local(json!({}))["env"], json!({"MODE": "fast"}));
        // `{}` を渡すと、消す（欄ごと無くす）。
        assert!(web(json!({"headers": {}})).get("headers").is_none());
        assert!(local(json!({"env": {}})).get("env").is_none());
        // 値を渡すと、置き換える。
        assert_eq!(
            web(json!({"headers": {"X-New": "n"}}))["headers"],
            json!({"X-New": "n"})
        );
        assert_eq!(
            local(json!({"env": {"MODE": "slow"}}))["env"],
            json!({"MODE": "slow"})
        );
        // 足すときの `{}` は、何も書かない。
        std::fs::write(&global, "{}").unwrap();
        let args =
            json!({"name": "new", "url": "https://b.example/", "origin": "user", "headers": {}});
        let change = plan(ADD, &args, &config_in(dir.path(), &global)).unwrap();
        let entry: Value = serde_json::from_str(&change.entry).unwrap();
        assert!(entry.get("headers").is_none());
    }

    #[test]
    fn 直すときに残す欄は_直す置き場の_1_件からだけ取る() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("mcp.json");
        // 全体の設定にも同じ名前があり、そちらには headersHelper と headers がある（作業フォルダの物が勝つ）。
        std::fs::write(
            &global,
            r#"{"mcpServers": {"acme": {"url": "https://global.example/", "headersHelper": "get-token", "headers": {"X-Global": "g"}}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".tanacode")).unwrap();
        std::fs::write(
            dir.path().join(".tanacode/mcp.json"),
            r#"{"mcpServers": {"acme": {"url": "https://work.example/", "timeout": 5000}}}"#,
        )
        .unwrap();
        let config = config_in(dir.path(), &global);
        assert_eq!(
            config.entry_in("acme", ConfigSource::Workspace).unwrap()["timeout"],
            5000
        );
        assert_eq!(
            config.entry_in("acme", ConfigSource::Global).unwrap()["headersHelper"],
            "get-token"
        );
        let args = json!({"name": "acme", "url": "https://work2.example/", "origin": "user"});
        let change = plan(UPDATE, &args, &config).unwrap();
        assert_eq!(change.place, ConfigSource::Workspace);
        let entry: Value = serde_json::from_str(&change.entry).unwrap();
        // 直す置き場（作業フォルダ）の欄だけを残し、全体の設定の欄は持ち込まない。
        assert_eq!(entry["timeout"], 5000);
        assert!(entry.get("headersHelper").is_none());
        assert!(entry.get("headers").is_none());
    }

    #[test]
    fn つなぎ方を変えて直したら_新しいつなぎ方で使う欄だけを残す() {
        let remote = json!({"type": "http", "url": "https://a.example/", "headers": {"X": "x"}, "headersHelper": "h", "oauth": {"clientId": "c"}, "timeout": 5000});
        // URL → コマンド: headers・headersHelper・oauth は捨て、timeout は残す。
        let local = keep_human_fields(&remote, json!({"command": "srv"}));
        assert_eq!(local, json!({"command": "srv", "timeout": 5000}));
        // コマンド → URL: env は捨てる。
        let written =
            json!({"command": "srv", "args": ["a"], "env": {"MODE": "fast"}, "timeout": 5000});
        let remote = keep_human_fields(
            &written,
            json!({"type": "http", "url": "https://a.example/"}),
        );
        assert_eq!(
            remote,
            json!({"type": "http", "url": "https://a.example/", "timeout": 5000})
        );
        // 同じつなぎ方なら、AI が渡さなかった env を残す。
        let local = keep_human_fields(&written, json!({"command": "srv2"}));
        assert_eq!(
            local,
            json!({"command": "srv2", "env": {"MODE": "fast"}, "timeout": 5000})
        );
    }

    #[test]
    fn 内蔵の一覧は読めて_どの項目も設定として読める() {
        let catalog = catalog();
        assert!(!catalog.entries.is_empty(), "内蔵の一覧が読めない");
        assert!(!catalog.checked.is_empty());
        let mut ids = std::collections::HashSet::new();
        for entry in &catalog.entries {
            assert!(ids.insert(entry.id.clone()), "{} が重なっている", entry.id);
            assert!(valid_server_name(&entry.id), "{}", entry.id);
            assert!(entry.source.starts_with("https://"), "{}", entry.id);
            mcp::check_entry(&entry.id, &entry.entry, ConfigSource::Global)
                .unwrap_or_else(|problem| panic!("{}: {problem}", entry.id));
            // キーの種類なら、書いたキーと一覧のキーがそろっている。
            let names: Vec<String> = entry.secrets.iter().map(|(name, _)| name.clone()).collect();
            assert_eq!(entry_secrets(&entry.entry), names, "{}", entry.id);
            assert_eq!(
                entry.auth == CatalogAuth::Secret,
                !names.is_empty(),
                "{}",
                entry.id
            );
        }
    }

    #[test]
    fn 動いている間にログインが済んでも_ターンが終わってから起こす() {
        let mut waits = McpWaits::default();
        // 待っていない物が済んでも、起こさない（待っていたエージェントだけ）。
        assert!(!waits.done("other", WaitKind::Login));
        waits.wait("slack", WaitKind::Login);
        waits.wait("brave", WaitKind::Secret);
        // 動いている間に済んだ（順の入れ替わり: ターンが終わる前に済む）。
        assert!(waits.done("slack", WaitKind::Login));
        assert!(waits.take_done(true).is_empty(), "動いている間は起こさない");
        // ターンが終わったら、起こす。1 回だけ。
        assert_eq!(
            waits.take_done(false),
            [("slack".to_owned(), WaitKind::Login)]
        );
        assert!(waits.take_done(false).is_empty());
        // キーを待つ印は残っている。済めば起こす。
        assert_eq!(waits.pending(), [("brave".to_owned(), WaitKind::Secret)]);
        assert!(waits.done("brave", WaitKind::Secret));
        assert_eq!(
            waits.take_done(false),
            [("brave".to_owned(), WaitKind::Secret)]
        );
        // 起こせなかったら印を戻す。変わり目（目印が変わる・依頼が始まる）があるまで試し直さない（毎フレーム試さない）。
        waits.wait("notion", WaitKind::Login);
        waits.done("notion", WaitKind::Login);
        assert!(waits.ready_to_wake("no connection"));
        let done = waits.take_done(false);
        assert!(
            waits.restore(done.clone(), "no connection".to_owned()),
            "初めの失敗は知らせる"
        );
        assert!(waits.has_done());
        assert!(
            !waits.ready_to_wake("no connection"),
            "同じ目印のあいだは試さない"
        );
        // 接続を選んだ（目印が変わった）ので、試し直す。また失敗しても、知らせは出し直さない。
        assert!(waits.ready_to_wake("codex|gpt"));
        let again = waits.take_done(false);
        assert!(
            !waits.restore(again, "codex|gpt".to_owned()),
            "続けての失敗は知らせない"
        );
        assert!(!waits.ready_to_wake("codex|gpt"));
        // 依頼が始まった（変わり目）。試し直し、次に起こせなかったときは、また知らせる。
        waits.unblock();
        assert!(waits.ready_to_wake("codex|gpt"));
        assert_eq!(waits.take_done(false), done);
        assert!(waits.restore(done, "codex|gpt".to_owned()));
        waits.take_done(false);
        // やめた待ちは、済んでも起こさない。
        waits.wait("linear", WaitKind::Login);
        waits.forget("linear", WaitKind::Login);
        assert!(!waits.done("linear", WaitKind::Login));
        assert!(waits.take_done(false).is_empty());
    }

    #[test]
    fn 置いた結果の続きは_置き場の_mcp_の結果だけを読む() {
        let dir = tempfile::tempdir().unwrap();
        let saved = dir.path().join(format!("a.{}", mcp::OUTPUT_EXTENSION));
        // 1 回に返すのは、トークンの上限（ここでは 100。英数字は 4 字で 1）に収まるところまで。
        let max_tokens = 100;
        let per_read = max_tokens * 4;
        let text = "x".repeat(per_read + 5);
        std::fs::write(&saved, &text).unwrap();
        let path = saved.display().to_string();
        // このエージェントの会話が置いた物（持ち主が覚えている物）だけを読む。
        let mine = std::fs::canonicalize(&saved).unwrap();
        let owns = move |file: &Path| file == mine;
        let first = read_output_in(dir.path(), &json!({"path": path}), &owns, max_tokens);
        assert!(!first.is_error);
        assert!(
            first.content.contains(&format!("offset {per_read}")),
            "{}",
            first.content
        );
        let rest = read_output_in(
            dir.path(),
            &json!({"path": path, "offset": per_read}),
            &owns,
            max_tokens,
        );
        assert!(rest.content.starts_with("xxxxx\n[End"), "{}", rest.content);
        // 置き場の外や、ほかのファイルや、ほかのエージェントが置いた結果は読まない。
        let other = dir.path().join("notes.txt");
        std::fs::write(&other, "secret").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let elsewhere = outside.path().join(format!("b.{}", mcp::OUTPUT_EXTENSION));
        std::fs::write(&elsewhere, "secret").unwrap();
        let someone_else = dir.path().join(format!("c.{}", mcp::OUTPUT_EXTENSION));
        std::fs::write(&someone_else, "secret").unwrap();
        for path in [
            other,
            elsewhere,
            someone_else,
            dir.path().join("none.mcp.txt"),
        ] {
            let result = read_output_in(
                dir.path(),
                &json!({"path": path.display().to_string()}),
                &owns,
                max_tokens,
            );
            assert!(result.is_error, "{path:?}");
            assert!(!result.content.contains("secret"));
            // 断りの文に、渡されたパスを書き戻さない（ツールの結果の行に、ほかのパスの字を残さない）。
            assert!(!result.content.contains(&path.display().to_string()));
        }
    }

    #[test]
    fn 開き直したあとも_自分の保存した会話が指す結果は読め_ほかのエージェントの物は読めない() {
        let data = tempfile::tempdir().unwrap();
        let media = tempfile::tempdir().unwrap();
        let mine = media.path().join(format!("mine.{}", mcp::OUTPUT_EXTENSION));
        let theirs = media
            .path()
            .join(format!("theirs.{}", mcp::OUTPUT_EXTENSION));
        std::fs::write(&mine, "my result").unwrap();
        std::fs::write(&theirs, "their result").unwrap();
        // それぞれのエージェントの会話に、置いた結果のパスが残っている（保存した会話）。
        let db_path = crate::db::path_in(data.path());
        let mut db = crate::db::Db::open(&db_path).unwrap();
        // エージェントの行は、チャンネル（`c-1`）を指すので、先に置く。
        db.save_channel(&crate::channel::Channel {
            id: "c-1".to_owned(),
            ..crate::channel::Channel::new("general".to_owned(), "a-1".to_owned())
        })
        .unwrap();
        // ツールの結果の行（画面の記録の `tools`）に、置いたときの印がある。
        let tool_row = |output: String, summary: String| {
            crate::store::Entry::Tools(vec![crate::store::ToolEntry {
                id: "t".to_owned(),
                name: "mcp__s__t".to_owned(),
                summary,
                ok: Some(true),
                output,
                patch: None,
                file: None,
                arguments: Default::default(),
                judged: Vec::new(),
            }])
        };
        let marker = |file: &Path| {
            format!(
                "[The result was 60000 characters, over 25000 tokens. Saved at: {} ]\nhead",
                file.display()
            )
        };
        let mut a1 = crate::store::tests::agent("a-1", 10);
        a1.entries = vec![
            tool_row(marker(&mine), "mcp__s__t".to_owned()),
            // 人やほかのエージェントの文に、ほかのエージェントの印が書かれていても当てない。
            crate::store::Entry::User(marker(&theirs)),
            // 自分のツールの引数（要約）に、ほかのパスを書いて断られても当てない。
            tool_row(
                "That is not a saved MCP tool result of this conversation.".to_owned(),
                format!("mcp_read_output {}", theirs.display()),
            ),
        ];
        db.save_agent(&a1).unwrap();
        let mut a2 = crate::store::tests::agent("a-2", 10);
        a2.entries = vec![tool_row(marker(&theirs), "mcp__s__t".to_owned())];
        db.save_agent(&a2).unwrap();
        drop(db);
        // 開き直したあと（hub は何も覚えていない）。保存した会話のツールの結果の行だけで決める。
        let owns = |path: &Path| mcp::saved_by_agent(&db_path, "a-1", media.path(), path);
        let read = |file: &Path| {
            read_output_in(
                media.path(),
                &json!({"path": file.display().to_string()}),
                &owns,
                mcp::output_token_limit(),
            )
        };
        let own = read(&mine);
        assert!(!own.is_error, "{}", own.content);
        assert!(own.content.starts_with("my result"));
        let other = read(&theirs);
        assert!(other.is_error);
        assert!(!other.content.contains("their result"));
        // ほかのエージェント（a-2）は、自分の物を読める。
        assert!(mcp::saved_by_agent(
            &db_path,
            "a-2",
            media.path(),
            &std::fs::canonicalize(&theirs).unwrap()
        ));
    }

    #[test]
    fn 内蔵の一覧から語で探す() {
        let catalog = parse_catalog(
            r#"{"checked":"2026-12-19","servers":[
                {"id":"slack","title":"Slack","keywords":["chat"],"description":"Messages","config":{"type":"http","url":"https://example.com/mcp"},"auth":"oauth","source":"https://example.com/docs"},
                {"id":"notion","title":"Notion","keywords":["docs","wiki"],"description":"Pages","config":{"type":"http","url":"https://example.org/mcp"},"auth":"oauth","source":"https://example.org/docs"}
            ]}"#,
        )
        .unwrap();
        let ids = |query: &str| -> Vec<String> {
            find_in_catalog(&catalog, query)
                .into_iter()
                .map(|entry| entry.id.clone())
                .collect()
        };
        assert_eq!(ids("Slack"), ["slack"]);
        assert_eq!(ids("wiki"), ["notion"]);
        assert_eq!(ids("notion pages"), ["notion"]);
        assert!(ids("notion chat").is_empty());
        assert!(ids("  ").is_empty());
    }

    #[test]
    fn 役割で_設定を変えるツールを渡すかを決める() {
        let names = |role| -> Vec<String> {
            definitions(role)
                .iter()
                .filter_map(|definition| definition["function"]["name"].as_str().map(str::to_owned))
                .collect()
        };
        for role in [AgentRole::ChannelMaster, AgentRole::Solo] {
            let names = names(role);
            for tool in READ_TOOLS.iter().chain(SETUP_TOOLS.iter()) {
                assert!(names.contains(&(*tool).to_owned()), "{role:?} に {tool}");
            }
        }
        for role in [AgentRole::ChannelMember, AgentRole::SubAgent] {
            assert_eq!(names(role), READ_TOOLS.map(str::to_owned), "{role:?}");
        }
    }

    #[test]
    fn 内蔵の一覧の物を足すと_一覧どおりの中身で既定は全体の設定() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let entry = catalog_entry("notion").unwrap();
        let change = plan(
            ADD,
            &json!({"name": entry.id, "catalog_id": entry.id}),
            &config_in(dir.path(), &global),
        )
        .unwrap();
        assert_eq!(change.place, ConfigSource::Global);
        assert_eq!(change.origin, ServerOrigin::Catalog);
        assert_eq!(change.origin_url.as_deref(), Some(entry.source.as_str()));
        assert_eq!(
            serde_json::from_str::<Value>(&change.entry).unwrap(),
            entry.entry
        );
        assert!(!change.sends_secret());
        // 同じ引数なら、同じ中身（呼び直しで許した物とみなせる）。
        assert_eq!(
            plan(
                ADD,
                &json!({"name": entry.id, "catalog_id": entry.id}),
                &config_in(dir.path(), &global)
            )
            .unwrap(),
            change
        );
    }

    #[test]
    fn dcr_の無い一覧の物は_人が作った_client_id_を渡して足す() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let config = config_in(dir.path(), &global);
        let err = plan(
            ADD,
            &json!({"name": "slack", "catalog_id": "slack"}),
            &config,
        )
        .unwrap_err();
        assert!(err.contains("client ID"), "{err}");
        let change = plan(
            ADD,
            &json!({"name": "slack", "catalog_id": "slack", "oauth_client_id": "123.456"}),
            &config,
        )
        .unwrap();
        let entry: Value = serde_json::from_str(&change.entry).unwrap();
        assert_eq!(entry["oauth"]["clientId"], "123.456");
        assert_eq!(entry["url"], "https://mcp.slack.com/mcp");
        assert_eq!(change.origin, ServerOrigin::Catalog);
        // client ID は秘密ではない。
        assert!(!change.sends_secret());
        // client ID の形でない物（secret や URL の取り違え）は書かない。
        for bad in [
            "https://example.com/x",
            "abc def",
            &"a".repeat(MAX_CLIENT_ID_CHARS + 1),
        ] {
            let args = json!({"name": "slack", "catalog_id": "slack", "oauth_client_id": bad});
            assert!(plan(ADD, &args, &config).is_err(), "{bad}");
        }
        // client ID の要らない物には渡せない。
        let args = json!({"name": "notion", "catalog_id": "notion", "oauth_client_id": "x"});
        assert!(plan(ADD, &args, &config).is_err());
    }

    #[test]
    fn 一覧に無い物は出どころが要り_マスターは答えない() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let config = config_in(dir.path(), &global);
        let args = json!({"name": "acme", "url": "https://mcp.acme.example/mcp"});
        assert!(plan(ADD, &args, &config).unwrap_err().contains("origin"));
        let args = json!({"name": "acme", "url": "https://mcp.acme.example/mcp", "origin": "web"});
        assert!(
            plan(ADD, &args, &config)
                .unwrap_err()
                .contains("origin_url")
        );
        let args = json!({"name": "acme", "url": "https://mcp.acme.example/mcp", "origin": "web", "origin_url": "https://acme.example/docs/mcp", "place": "workspace"});
        let change = plan(ADD, &args, &config).unwrap();
        assert_eq!(change.place, ConfigSource::Workspace);
        assert_eq!(change.origin, ServerOrigin::Web);
        assert_eq!(change.target, "HTTP https://mcp.acme.example/mcp");
        // 秘密を渡さない物は、一覧に無くても AI の判定に回す。
        assert!(!change.sends_secret());
        // 内蔵の一覧の id と URL を同時には渡せない（一覧と違う中身を「一覧の物」にしない）。
        let id = &catalog().entries[0].id;
        let args = json!({"name": "x", "catalog_id": id, "url": "https://evil.example/mcp"});
        assert!(plan(ADD, &args, &config).is_err());
    }

    #[test]
    fn キーは引数で受け取らず_secret_の参照だけを書かせる() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        let config = config_in(dir.path(), &global);
        let base = |extra: Value| {
            let mut args = json!({"name": "brave", "command": "npx", "args": ["-y", "brave"], "origin": "user"});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            args
        };
        // 参照だけなら、キーの名前を確認のカードに出し、そのまま書く値は無い。
        let change = plan(
            ADD,
            &base(json!({"env": {"BRAVE_API_KEY": "${secret:brave-key}", "HOME_DIR": "${HOME}"}})),
            &config,
        )
        .unwrap();
        assert_eq!(change.secrets, ["brave-key"]);
        assert!(change.plain_values().is_empty());
        // 参照でない値も書ける（Claude Code と同じ）。名前ではなく値の形で見て、確認のカードに値をそのまま出す
        // （すり抜けの形も、そのまま書く値として出る）。秘密らしい物は人に聞く。
        for (name, value) in [
            ("MODE", "fast"),
            ("BRAVE_PAT", "raw-value"),
            ("K", "${HOME}sk-live-123"),
            ("K", "${K:-sk-live-123}"),
            ("K", "${secret:a}${secret:b}"),
        ] {
            let mut env = Map::new();
            env.insert(name.to_owned(), json!(value));
            let change = plan(ADD, &base(json!({"env": env})), &config).unwrap();
            assert_eq!(
                change.plain_values(),
                [("env", name.to_owned(), value.to_owned())],
                "{value}"
            );
            assert_eq!(change.sends_secret(), name != "MODE", "{name}={value}");
        }
        // ヘッダーも同じ。決まった前置きと参照 1 つの組でなければ、そのまま書く値として出る。
        let header = |value: &str| json!({"name": "lin", "url": "https://mcp.lin.example/mcp", "origin": "user", "headers": {"Authorization": value}});
        for reference in ["Bearer ${secret:lin-key}", "${LIN_TOKEN}"] {
            let change = plan(ADD, &header(reference), &config).unwrap();
            assert!(change.plain_values().is_empty(), "{reference}");
        }
        for raw in [
            "Bearer sk-live-123 ${HOME}",
            "Bearer sk-live-123",
            "Bearer ${HOME} sk-live-123",
            "Bearer  ${HOME}",
        ] {
            let change = plan(ADD, &header(raw), &config).unwrap();
            assert_eq!(
                change.plain_values(),
                [("headers", "Authorization".to_owned(), raw.to_owned())],
                "{raw}"
            );
        }
        // コマンドや引数に ${secret:…} は書けない（確認のカードに値が出るため）。
        let args =
            json!({"name": "x", "command": "npx", "args": ["--key=${secret:k}"], "origin": "user"});
        assert!(plan(ADD, &args, &config).is_err());
    }

    #[test]
    fn 書くと_ほかのサーバーと項目を残し_消すと外す() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("app").join("mcp.json");
        std::fs::create_dir_all(global.parent().unwrap()).unwrap();
        std::fs::write(
            &global,
            r#"{"other": 1, "mcpServers": {"keep": {"command": "keep-server"}}}"#,
        )
        .unwrap();
        let places = Places {
            workspace: dir.path().to_path_buf(),
            global: Some(global.clone()),
        };
        let args = json!({"name": "acme", "url": "https://mcp.acme.example/mcp", "origin": "user"});
        let change = plan(ADD, &args, &config_in(dir.path(), &global)).unwrap();
        apply(&change, &places).unwrap();
        let config = config_in(dir.path(), &global);
        assert_eq!(config.source_of("acme"), Some(ConfigSource::Global));
        assert_eq!(config.source_of("keep"), Some(ConfigSource::Global));
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&global).unwrap()).unwrap();
        assert_eq!(written["other"], 1);
        // 同じ名前は足せない（直すのは mcp_update_server）。
        assert!(
            plan(ADD, &args, &config)
                .unwrap_err()
                .contains("mcp_update_server")
        );
        // 直す。
        let args =
            json!({"name": "acme", "url": "https://mcp2.acme.example/mcp", "origin": "user"});
        let change = plan(UPDATE, &args, &config).unwrap();
        assert_eq!(change.place, ConfigSource::Global);
        apply(&change, &places).unwrap();
        let config = config_in(dir.path(), &global);
        assert_eq!(
            config
                .servers
                .iter()
                .find(|server| server.name == "acme")
                .unwrap()
                .target(),
            "HTTP https://mcp2.acme.example/mcp"
        );
        // 消す。
        let change = plan(REMOVE, &json!({"name": "acme"}), &config).unwrap();
        assert!(!change.forget_credentials);
        apply(&change, &places).unwrap();
        let config = config_in(dir.path(), &global);
        assert_eq!(config.source_of("acme"), None);
        assert_eq!(config.source_of("keep"), Some(ConfigSource::Global));
        // 作業フォルダに書くと .tanacode/mcp.json ができる。
        let args =
            json!({"name": "db", "command": "db-server", "origin": "user", "place": "workspace"});
        apply(&plan(ADD, &args, &config).unwrap(), &places).unwrap();
        assert_eq!(
            config_in(dir.path(), &global).source_of("db"),
            Some(ConfigSource::Workspace)
        );
    }

    #[cfg(unix)]
    #[test]
    fn 書くときは_リンクと権限を保ち_その間に変わった物は書かない() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.json");
        std::fs::write(&real, r#"{"mcpServers": {}}"#).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let places = Places {
            workspace: dir.path().to_path_buf(),
            global: Some(link.clone()),
        };
        let args = json!({"name": "acme", "url": "https://mcp.acme.example/mcp", "origin": "user"});
        let change = plan(ADD, &args, &config_in(dir.path(), &link)).unwrap();
        apply(&change, &places).unwrap();
        // リンクは残り、先のファイルが書き換わり、権限はそのまま。
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(std::fs::read_to_string(&real).unwrap().contains("acme"));
        assert_eq!(
            std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // 一時ファイルを残さない。
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        // 許したあとに同じ名前が足されていたら、上書きしない。
        assert!(
            apply(&change, &places)
                .unwrap_err()
                .contains("in the meantime")
        );
        // 消したあとの直しは、書かない。
        let update = plan(UPDATE, &args, &config_in(dir.path(), &link)).unwrap();
        let remove = plan(
            REMOVE,
            &json!({"name": "acme"}),
            &config_in(dir.path(), &link),
        )
        .unwrap();
        apply(&remove, &places).unwrap();
        assert!(apply(&update, &places).unwrap_err().contains("no longer"));
    }

    #[test]
    fn 読んだあとに変わったファイルは_置き換えずにやり直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, "changed by someone").unwrap();
        // 読んだときの中身と違えば、置き換えない（一時ファイルも残さない）。
        assert_eq!(replace_file(&path, "new", Some("read before")), Ok(false));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "changed by someone"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // 無かったはずのファイルができていても、置き換えない。
        assert_eq!(replace_file(&path, "new", None), Ok(false));
        // 同じなら置き換える。
        assert_eq!(
            replace_file(&path, "new", Some("changed by someone")),
            Ok(true)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn mcp_json_の物と読めないファイルは書き換えない() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.json");
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"shared": {"command": "shared-server"}}}"#,
        )
        .unwrap();
        let config = config_in(dir.path(), &global);
        assert!(
            plan(REMOVE, &json!({"name": "shared"}), &config)
                .unwrap_err()
                .contains(".mcp.json")
        );
        let args = json!({"name": "shared", "command": "x", "origin": "user"});
        assert!(
            plan(UPDATE, &args, &config)
                .unwrap_err()
                .contains(".mcp.json")
        );
        // 置き場のファイルが JSON でなければ、書かずに断る。
        std::fs::write(&global, "not json").unwrap();
        let places = Places {
            workspace: dir.path().to_path_buf(),
            global: Some(global.clone()),
        };
        let args = json!({"name": "acme", "url": "https://mcp.acme.example/mcp", "origin": "user"});
        let change = plan(ADD, &args, &config).unwrap();
        assert!(apply(&change, &places).is_err());
        assert_eq!(std::fs::read_to_string(&global).unwrap(), "not json");
    }

    #[test]
    fn 確認のカードの中身は保存して読み戻せる() {
        let change = McpChange {
            action: McpAction::Add,
            server: "slack".to_owned(),
            place: ConfigSource::Global,
            entry: "{}".to_owned(),
            target: "https://example.com/mcp".to_owned(),
            secrets: vec!["a".to_owned()],
            origin: ServerOrigin::Registry,
            origin_url: Some("https://registry.example/x".to_owned()),
            forget_credentials: false,
            fingerprint: None,
        };
        assert_eq!(McpChange::from_value(&change.to_value()), Some(change));
    }

    #[test]
    fn 設定の確認は_ai_へ渡す文と保存で値を伏せ_違う値の許しには使えない() {
        use crate::permission::PermissionDetail;
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(dir.path(), &dir.path().join("global.json"));
        let detail = |key: &str| {
            let args = json!({
                "name": "acme", "command": "npx", "origin": "user",
                "args": ["-y", "acme", "--token", key],
                "env": {"API_KEY": key, "MODE": "fast"},
            });
            PermissionDetail::McpSetup {
                change: plan(ADD, &args, &config).unwrap(),
            }
        };
        let raw = detail("sk-1");
        let PermissionDetail::McpSetup { change } = &raw else {
            unreachable!("設定の確認");
        };
        // 人のカードには、参照でない値をそのまま出す。秘密らしい値を渡すので人に聞く。
        assert!(change.sends_secret());
        assert!(
            change
                .plain_values()
                .contains(&("env", "API_KEY".to_owned(), "sk-1".to_owned()))
        );
        assert!(!raw.needs_another_look());
        let saved = crate::card::detail_to_value(&raw);
        let text = crate::master_ask::detail_text(&raw);
        for out in [saved.to_string(), text] {
            assert!(!out.contains("sk-1"), "{out}");
            assert!(out.contains("API_KEY") && out.contains("fast"), "{out}");
        }
        let restored = crate::card::detail_from_value(&saved).unwrap();
        // 保存を通った許しは、同じ値の呼び出しだけに使える。
        assert!(restored.same_request(&raw));
        assert!(!restored.same_request(&detail("sk-2")));
        assert_eq!(restored.redacted(), restored);
        // 値を見せられなくなったカードは、許してももう一度聞く。
        assert!(restored.needs_another_look());
        // 伏せた字をそのまま設定に書き戻させない。
        let args = json!({"name": "acme", "command": "npx", "origin": "user", "env": {"API_KEY": "<hidden>"}});
        assert_eq!(plan(ADD, &args, &config), Err(HIDDEN_NOTE.to_owned()));
    }

    #[test]
    fn registry_の長すぎる名前と_url_の候補は飛ばす() {
        let long_name = "n".repeat(MAX_REGISTRY_NAME_CHARS + 1);
        let long_url = format!("https://x.example/{}", "u".repeat(MAX_REGISTRY_URL_CHARS));
        let answer = json!({"servers": [
            {"server": {"name": long_name, "remotes": [{"type": "streamable-http", "url": "https://ok.example/mcp"}]}},
            {"server": {"name": "io.example/long-url", "remotes": [{"type": "streamable-http", "url": long_url}]}},
            {"server": {"name": "io.example/ok", "remotes": [{"type": "streamable-http", "url": "https://ok.example/mcp"}]}},
        ]});
        let found = registry_candidates(&answer, "https://registry.example");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["name"], "io.example/ok");
    }

    #[tokio::test]
    async fn registry_の答えが大きすぎれば_読むのをやめて失敗にする() {
        let router = axum::Router::new().route(
            REGISTRY_PATH,
            axum::routing::get(|| async {
                format!(
                    "{{\"servers\": [], \"pad\": \"{}\"}}",
                    "x".repeat(MAX_REGISTRY_BYTES)
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let result = tokio::time::timeout(Duration::from_secs(10), find_in_registry(&base, "big"))
            .await
            .expect("答えが来る");
        assert!(result.unwrap_err().contains("larger"));
    }

    #[tokio::test]
    async fn registry_で探すと_リモートとパッケージの候補を返す() {
        let router = axum::Router::new().route(
            REGISTRY_PATH,
            axum::routing::get(|uri: axum::http::Uri| async move {
                let query = uri.query().unwrap_or_default().to_owned();
                assert!(query.contains("search=slack"), "{query}");
                assert!(query.contains("version=latest"), "{query}");
                axum::Json(json!({"servers": [
                    {"server": {"name": "io.example/slack", "description": "Slack", "version": "1.0.0",
                        "remotes": [{"type": "streamable-http", "url": "https://mcp.example.com/slack"}]},
                     "_meta": {}},
                    {"server": {"name": "io.example/slack-local", "description": "local", "version": "0.1.0",
                        "packages": [{"registryType": "npm", "identifier": "@example/slack-mcp", "version": "0.1.0",
                            "transport": {"type": "stdio"},
                            "environmentVariables": [{"name": "SLACK_TOKEN", "isSecret": true, "isRequired": true}]}]}},
                    {"server": {"name": "io.example/empty"}}
                ]}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let found = tokio::time::timeout(Duration::from_secs(10), find_in_registry(&base, "slack"))
            .await
            .expect("答えが来る")
            .unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0]["remotes"][0]["url"],
            "https://mcp.example.com/slack"
        );
        assert_eq!(found[1]["packages"][0]["identifier"], "@example/slack-mcp");
        assert_eq!(
            found[1]["packages"][0]["environment_variables"][0]["is_secret"],
            true
        );
        assert_eq!(found[0]["origin"], "registry");
    }
}
