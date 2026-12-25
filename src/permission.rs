//! 共通 Permission Engine。
//!
//! すべてのツール実行は、実行の前にここを通します。読み取りだけのツールは確認なしで通し、
//! ファイルの変更・コマンドの実行・子エージェントの起動は、利用者に確認を出します。
//! 確認の答えは待たずにエージェントへ返し（実行はしない）、許されたら、その中身と全く同じ呼び出しに
//! 1 回だけ使える許可（`grant`）を残します。Provider やモデルによる違いは持ちません。

use crate::ProviderKind;
use crate::masking::{Masker, hides};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// 確認で許した操作を、同じ呼び出しで実行できる時間。過ぎたら、もう一度確かめます。
pub(crate) const GRANT_TTL: Duration = Duration::from_secs(60 * 60);

/// DB の `agents.permission_mode`・`app_settings.permission_mode` の列に書く値。どのエージェントも auto で動き
/// （権限のモードの切り替えは無い）、この列は読みません。列は前の版のために残し、前の版はこの値を知らないので
/// 「標準」に読みます（戻しても壊れない）。
pub(crate) const STORED_MODE_ID: &str = "auto";

/// 利用者に見せる、許す中身。中身を見ずに許すことにならないよう、ツールの入力をそのまま持ちます。
/// 許したあとの実行は、この中身が全く同じ呼び出しだけに限ります（比べられるよう `PartialEq`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PermissionDetail {
    Command {
        command: String,
        timeout_secs: u64,
        /// 裏で動かす（時間切れは無い）。
        background: bool,
    },
    Write {
        path: String,
        content: String,
        overwrites: bool,
    },
    Edit {
        path: String,
        old: String,
        new: String,
        occurrences: usize,
    },
    /// 作業フォルダ・追加フォルダの外の、機微な場所かネットワークの場所を、ファイルのツールで読む・探す（ふつうの外は
    /// 確かめずに読む。どこかを決めるのは `delegation::outside_read_place`）。
    ReadOutside {
        tool: ReadTool,
        /// 読む先（ツールが解いた絶対パス。ネットワークの形なら、モデルが書いたまま）。
        path: String,
    },
    Delegate {
        provider: ProviderKind,
        model: String,
        task: String,
    },
    /// ワークフローのスクリプトを動かす（子エージェントを次々に動かすので、毎回確かめます）。
    Workflow { name: String, script: String },
    /// ワークスペースの設定に書かれた MCP サーバーの起動（コマンドの実行に当たります）。
    McpServer {
        name: String,
        /// 起動するコマンドか、つなぐ先（URL）。
        command: String,
        /// URL でつなぐサーバー。
        remote: bool,
        /// つなぐときに送る、キーチェーンのキーの名前（`${secret:…}`。値は持たない）。キーを送る起動は、
        /// チャンネルマスターに答えさせず、人に回します。
        secrets: Vec<String>,
        /// つなぐときにヘッダーで送る、環境変数の名前（`${名前}`。値は持たない）。これを送る起動も人に回します。
        header_variables: Vec<String>,
        /// つなぐたびにヘッダーを作るコマンド（`headersHelper`。コマンドは `command` に出す）を動かす。コマンドを
        /// 動かす起動なので、人に回します。
        headers_helper: bool,
        /// 値をそのまま書いたヘッダー（名前と値）。AI が直したあとの起動の確認（`connect_now`）でだけ入れ、名前と値を
        /// 見せて人に回します。ふだんの起動では空（秘密でない固定のヘッダーは、マスターが通せる）。
        plain_headers: Vec<(String, String)>,
        /// `command` を、`${…}` を置き換えずに書いてあったままの字にした物（同じなら `None`）。AI へ渡す文と保存には
        /// こちらを使う（[`PermissionDetail::redacted`]）。
        written: Option<String>,
        /// 判定に出す形の `command` と、伏せた値の数（`mcp::Config::judged_line`）。判定に見せられない物があり、人に
        /// 聞くなら `None`。保存しない。
        judged: Option<Box<(String, HiddenCounts)>>,
        /// 置き換えたあとの設定の指紋（`mcp::ServerConfig::fingerprint`）。値を出さずに、許したときと同じ値かを
        /// 照らし合わせる。前の版で保存したカードには無い。
        fingerprint: Option<String>,
    },
    /// MCP サーバーのツールの実行。
    McpTool {
        server: String,
        tool: String,
        arguments: String,
    },
    /// MCP サーバーの resource を読む（`mcp_read_resource`）。ツールとは別の種類で持ちます（同じ名前のツールと
    /// 「今後は聞かない」・設定の ID がぶつからないように）。
    McpResource { server: String, uri: String },
    /// 利用者のターミナルに打つ（tanacode と同じく、毎回確かめます）。
    Terminal {
        /// タブの名前（新しいタブなら空）。
        terminal: String,
        /// 打つ中身（Enter は ⏎）。
        typed: String,
    },
    /// GitHub の PR へのコメント（人に見えるので、毎回確かめます）。
    PostComment {
        /// 載せる先（PR の番号と URL）。
        target: String,
        body: String,
    },
    /// 内蔵ブラウザで、localhost の外のサイトを開く（毎回確かめます。許すと、そのタブではそのオリジンを聞かずに開けます）。
    Browser {
        /// 開くオリジン。
        origin: String,
        url: String,
    },
    /// 内蔵ブラウザで、localhost の外のページで JavaScript を実行する（毎回確かめます）。
    BrowserScript { url: String, expression: String },
    /// 内蔵ブラウザで、localhost の外のページにこの Mac のファイルを添える（毎回確かめます）。
    BrowserUpload { url: String, paths: Vec<String> },
    /// 内蔵ブラウザで、離れるのを止めた（beforeunload の）localhost の外のページを離れる（毎回確かめます）。
    BrowserLeave { url: String },
    /// この Mac の外のサイトのページを読む（`web_fetch`）。許して「今後は聞かない」とすると、セッションの間は
    /// 同じホストを聞きません。
    WebFetch {
        /// 読む先のホスト（覚えるときの単位）。
        host: String,
        url: String,
    },
    /// `allowed-tools`・`disallowed-tools`・`hooks` を持つスキルを使う（Claude Code と同じく、使う前に確かめます。
    /// 許して「今後は聞かない」とすると、セッションの間は同じスキルを聞きません）。
    Skill {
        name: String,
        allowed_tools: Vec<String>,
        disallowed_tools: Vec<String>,
        hooks: bool,
    },
    /// アプリの設定を変える（テンプレ・接続・既定のモデルなど。`config_tools`）。毎回確かめます。
    Setting {
        /// 変えるツールの名前（`create_template` など）。
        tool: String,
        /// 何をどう変えるか（画面の言語で書いた文）。
        change: String,
    },
    /// MCP サーバーを足す・直す・消す（`mcp_tools`）。毎回確かめます。
    McpSetup { change: crate::mcp_tools::McpChange },
    /// リポジトリが入れたプラグインの言語サーバーを初めて起こす（コマンドの実行に当たる。作業フォルダとサーバーごとに、
    /// アプリの間で 1 回だけ確かめる。`lsp::LspManager::admitted`）。
    LanguageServer {
        /// 設定を持つプラグイン（`<名前>@<マーケットプレイス>`）。
        plugin: String,
        /// 設定の名前（`gopls` など）。
        name: String,
        command: String,
        args: Vec<String>,
        /// サーバーの環境に足す変数（設定の `env` と、文書の「Exported to the process」の物。`PATH`・
        /// `DYLD_INSERT_LIBRARIES` なども動く物を変えるので、判定と人に見せる）。書いた順。
        env: Vec<(String, String)>,
        /// ほかに起こし方を決める物と、サーバーに送る設定（鍵の名前と文。`lsp::ServerConfig::sent_settings`）。
        /// `settings` などには、サーバーが動かすコマンドも書ける。前の版で保存したカードには無い（空）。
        sent: Vec<(String, String)>,
        /// 設定の中身の指紋（`lsp::ServerConfig::content_fingerprint`）。許したときと同じ値かを照らし合わせる。
        /// 前の版で保存したカードには無い。
        fingerprint: Option<String>,
    },
}

/// 判定に出すときに伏せた値の数（欄の名前と数。0 の欄は入れない）。
pub(crate) type HiddenCounts = Vec<(&'static str, usize)>;

impl PermissionDetail {
    /// 頼んだエージェントへ渡す文と保存に使う形。MCP の設定と起動・言語サーバーの、`${…}` を置き換えた値と秘密らしい値を
    /// 広く伏せる（`masking::Masker`）。人のカードには、伏せる前の物をそのまま出す。
    pub(crate) fn redacted(&self) -> Self {
        let mut masker = Masker::default();
        let mut detail = self.clone();
        match &mut detail {
            Self::McpServer {
                command,
                plain_headers,
                written,
                judged,
                ..
            } => {
                *command = masker.line(written.as_deref().unwrap_or(command));
                *written = None;
                *judged = None;
                *plain_headers = masker.env(plain_headers);
            }
            Self::McpSetup { change } => *change = change.redacted(),
            Self::LanguageServer {
                command,
                args,
                env,
                sent,
                ..
            } => {
                *command = masker.text(command);
                *args = masker.args(args);
                *env = masker.env(env);
                for (_, text) in sent {
                    *text = masker.text(text);
                }
            }
            _ => {}
        }
        detail
    }

    /// 判定（マスターと判定役）に出す形と、伏せた値の数。判定に見せられない物があり、人に聞くなら `None`
    /// （`masking::judged_launch`・`judged_url` の決まり）。動く物（コマンド・スクリプト・起動・ツールの引数など）と外へ
    /// 送る物が判定への文の上限を超えるときも、省いた所が見えないので人に聞く。子への依頼の文は長いのが普通なので
    /// 判定に回す（`master_ask::clip`）。ファイルの中身は書く先で扱いが変わるので [`Self::hides_file_content`] で見る。
    pub(crate) fn judged(&self) -> Option<(Self, HiddenCounts)> {
        let fits = |texts: &[&str]| {
            texts
                .iter()
                .all(|text| text.chars().count() <= crate::master_ask::MAX_CONTENT_CHARS)
        };
        let mut detail = self.clone();
        let hidden = match &mut detail {
            Self::McpServer {
                name,
                command,
                judged,
                ..
            } => {
                let (line, hidden) = *judged.take()?;
                *command = line;
                fits(&[name, command]).then_some(hidden)?
            }
            Self::LanguageServer {
                plugin,
                name,
                command,
                args,
                env,
                sent,
                ..
            } => {
                let (shown, hidden) = crate::masking::judged_launch(command, args, env, sent)?;
                *env = shown;
                let line = command_line(command, args);
                fits(&[plugin, name, &line, &env_lines(env), &sent_lines(sent)])
                    .then(|| vec![("env", hidden)])?
            }
            Self::McpSetup { change } => (change.redacted() == *change
                && fits(&[&change.summary(), &change.entry]))
            .then(Vec::new)?,
            // ワイルドカードを使わない（種類が増えたら、全部を見せられないときの扱いをここで決める）。
            Self::Command { command, .. } => fits(&[command]).then(Vec::new)?,
            Self::Workflow { name, script } => fits(&[name, script]).then(Vec::new)?,
            Self::McpTool {
                server,
                tool,
                arguments,
            } => fits(&[server, tool, arguments]).then(Vec::new)?,
            Self::McpResource { server, uri } => fits(&[server, uri]).then(Vec::new)?,
            Self::Terminal { terminal, typed } => fits(&[terminal, typed]).then(Vec::new)?,
            Self::PostComment { target, body } => fits(&[target, body]).then(Vec::new)?,
            Self::Browser { origin, url } => fits(&[origin, url]).then(Vec::new)?,
            Self::BrowserScript { url, expression } => fits(&[url, expression]).then(Vec::new)?,
            Self::BrowserUpload { url, paths } => fits(&[url, &paths.join(", ")]).then(Vec::new)?,
            Self::BrowserLeave { url } => fits(&[url]).then(Vec::new)?,
            Self::WebFetch { host, url } => fits(&[host, url]).then(Vec::new)?,
            Self::Setting { tool, change } => fits(&[tool, change]).then(Vec::new)?,
            Self::Write { path, .. } | Self::Edit { path, .. } | Self::ReadOutside { path, .. } => {
                fits(&[path]).then(Vec::new)?
            }
            Self::Delegate { model, .. } => fits(&[model]).then(Vec::new)?,
            Self::Skill { name, .. } => fits(&[name]).then(Vec::new)?,
        };
        let hidden = hidden.into_iter().filter(|(_, count)| *count > 0);
        Some((detail, hidden.collect()))
    }

    /// ファイルに書く中身が、判定への文に全部は入らないか。
    pub(crate) fn hides_file_content(&self) -> bool {
        let cut = |text: &str| text.chars().count() > crate::master_ask::MAX_CONTENT_CHARS;
        match self {
            Self::Write { content, .. } => cut(content),
            Self::Edit { old, new, .. } => cut(old) || cut(new),
            _ => false,
        }
    }

    /// 同じ呼び出しの確認か（許しの照らし合わせ）。片方が保存から読んだ、値を伏せた物でも、指紋で値まで比べる。
    pub(crate) fn same_request(&self, other: &Self) -> bool {
        self == other || self.redacted() == other.redacted()
    }

    /// 人が見て決める値を、保存で伏せたので、もう見せられないか（アプリを開き直したあとのカード）。この許しは使わず、
    /// し直した呼び出しで値を見せて聞き直す。
    pub(crate) fn needs_another_look(&self) -> bool {
        match self {
            Self::McpServer {
                command,
                plain_headers,
                ..
            } => hides(command) || hides_env(plain_headers),
            Self::McpSetup { change } => {
                change.fingerprint.is_some() && change.action != crate::mcp_tools::McpAction::Remove
            }
            Self::LanguageServer {
                command,
                args,
                env,
                sent,
                ..
            } => hides(command) || hides_args(args) || hides_env(env) || hides_env(sent),
            _ => false,
        }
    }
}

/// 外を読むファイルのツールの種類（`PermissionDetail::ReadOutside`。確認のカードの保存にも使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadTool {
    /// ファイルを読む（`read_workspace_file`）。
    Read,
    /// フォルダの中を並べる（`list_workspace_files`）。
    List,
    /// ファイルを名前で探す（`find_workspace_files`）。
    Find,
    /// ファイルの中身を探す（`search_workspace`）。
    Search,
}

impl ReadTool {
    pub(crate) const ALL: [Self; 4] = [Self::Read, Self::List, Self::Find, Self::Search];

    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::List => "list",
            Self::Find => "find",
            Self::Search => "search",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.id() == id)
    }

    /// 下のフォルダをたどって探すか（ホームフォルダそのものを探すと、ホームの下の機微な場所までまとめて読むことになる）。
    pub(crate) fn walks(self) -> bool {
        match self {
            Self::Find | Self::Search => true,
            Self::Read | Self::List => false,
        }
    }
}

/// スキルの確認に見せる中身（名前と、前書きの `allowed-tools`・`disallowed-tools`・`hooks`。項目の名前は SKILL.md の
/// 書き方のまま見せる）。
pub(crate) fn skill_text(
    name: &str,
    allowed_tools: &[String],
    disallowed_tools: &[String],
    hooks: bool,
) -> String {
    let mut text = format!("/{name}");
    if !allowed_tools.is_empty() {
        text.push_str(&format!("\nallowed-tools: {}", allowed_tools.join(", ")));
    }
    if !disallowed_tools.is_empty() {
        text.push_str(&format!(
            "\ndisallowed-tools: {}",
            disallowed_tools.join(", ")
        ));
    }
    if hooks {
        text.push_str("\nhooks");
    }
    text
}

/// 確認への画面の返事。ふだんの画面は、カードを出したら `Pending`（答えはあとで別の依頼として届く）か、
/// ほかの確認がまだ答えを待っていれば `Busy` をすぐ返し、利用者の答えは待ちません。
/// `Allow` などは、その場で答えが決まったとき（テストなど）に返します。
#[derive(Debug)]
pub(crate) enum PermissionAnswer {
    /// 今回だけ許す。
    Allow,
    /// 許して、このセッションでは同じ操作を聞かない。
    AllowForSession,
    /// 断る。理由があればモデルに伝える。
    Deny(Option<String>),
    /// カードを出した（同じ確認がすでに出ていた場合も）。答えはあとで届く。
    Pending,
    /// ほかの確認がまだ答えを待っているので、出さなかった。
    Busy,
}

/// 画面へ送る確認。画面は `answer` にすぐ返事をします（利用者の答えは待たない）。
pub(crate) struct PermissionRequest {
    /// どのエージェントからの確認か（Provider とモデル）。
    pub agent: String,
    /// モデルが付けた説明（あれば）。
    pub description: Option<String>,
    pub detail: PermissionDetail,
    /// チャンネルマスターが答えるときの判定（`delegation::classify`）。保存はしません。
    #[allow(
        dead_code,
        reason = "確認の知らせに判定を載せておく物で、今は画面が読まない"
    )]
    pub route: crate::delegation::Route,
    /// チャンネルマスターに任せていて、マスターが人に回した（か、答えを使えなかった）ときの 1 行。カードに添えます。
    pub master_note: Option<crate::master_ask::MasterNote>,
    /// このカードを出したスキルの呼び出し（スキルの本文の中のコマンドの確認のとき）。許されたら、1 回だけの許しを
    /// その呼び出しに結ぶ（モデルの `run_command` には効かせない）。
    pub skill_call: Option<SkillCall>,
    pub answer: tokio::sync::oneshot::Sender<PermissionAnswer>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Ask,
}

/// このセッションで「今後は聞かない」とした物 1 つ（`PermissionEngine::remembered`）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Remembered {
    Command(String),
    /// サーバーとツールの名前。
    McpTool((String, String)),
    /// サーバーの名前。
    McpResources(String),
    WebHost(String),
    Skill(String),
}

impl Remembered {
    /// この許しで通る操作か。
    fn covers(&self, detail: &PermissionDetail) -> bool {
        match (self, detail) {
            // 1 回だけの許しは、秘密を伏せた形でも同じ物とみなすので（`same_request`）、ここでもそろえる。
            (
                Self::Command(known),
                PermissionDetail::Command {
                    timeout_secs,
                    background,
                    ..
                },
            ) => PermissionDetail::Command {
                command: known.clone(),
                timeout_secs: *timeout_secs,
                background: *background,
            }
            .same_request(detail),
            (
                Self::McpTool((server, tool)),
                PermissionDetail::McpTool {
                    server: s, tool: t, ..
                },
            ) => server == s && tool == t,
            (Self::McpResources(known), PermissionDetail::McpResource { server, .. }) => {
                known == server
            }
            (Self::WebHost(known), PermissionDetail::WebFetch { host, .. }) => known == host,
            (Self::Skill(known), PermissionDetail::Skill { name, .. }) => known == name,
            _ => false,
        }
    }
}

#[derive(Default)]
pub(crate) struct PermissionEngine {
    /// このセッションで「今後は聞かない」としたコマンド（文字列が完全に同じものだけ）。
    session_commands: HashSet<String>,
    /// このセッションで「今後は聞かない」とした MCP のツール（サーバーとツールの名前）。
    session_mcp_tools: HashSet<(String, String)>,
    /// このセッションで「今後は聞かない」とした、resources を読むサーバー（サーバーの名前。そのサーバーのどの
    /// resource も聞かない）。
    session_mcp_resources: HashSet<String>,
    /// このセッションで「今後は聞かない」とした、ページを読む先のホスト。
    session_web_hosts: HashSet<String>,
    /// このセッションで「今後は聞かない」としたスキル（名前）。
    session_skills: HashSet<String>,
    /// 設定で「常に許可」にしたツール（`tool_id` の形）。セッションによらず通します。
    standing: std::collections::BTreeSet<String>,
    /// 確認で許された、1 回だけ使える許可（中身と、許した時刻）。
    grants: Vec<(PermissionDetail, Instant)>,
    /// スキルの呼び出しに結んだ、1 回だけ使える許可（そのスキルの前処理でしか使わない）。
    skill_grants: Vec<(SkillCall, PermissionDetail, Instant)>,
    /// 判定（チャンネルマスターと判定役）が断った数（このエージェントと子で分け合う。保存しない）。
    denies: crate::judge::DenyCount,
}

impl SkillCall {
    /// 保存の形（チャンネルのカード）。
    pub(crate) fn to_value(&self) -> serde_json::Value {
        match self {
            Self::Invoked(call) => serde_json::json!({ "invoked": call }),
            Self::Tool(skill) => serde_json::json!({ "tool": skill }),
        }
    }

    /// 保存の形から（無い・読めなければ `None`）。
    pub(crate) fn from_value(value: &serde_json::Value) -> Option<Self> {
        if let Some(call) = value["invoked"].as_u64() {
            return Some(Self::Invoked(call));
        }
        value["tool"]
            .as_str()
            .map(|skill| Self::Tool(skill.to_owned()))
    }
}

/// スキルの呼び出し（本文の中のコマンドの 1 回だけの許しを結ぶ先）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SkillCall {
    /// 入力欄の `/名前`（`skills::Invoked::call`。始め直しても同じ値）。
    Invoked(u64),
    /// モデルの `use_skill`（答えが届いたらモデルが同じスキルをもう一度呼ぶので、スキルの名前で結ぶ）。
    Tool(String),
}

/// 言語サーバーのコマンドと引数を、見せる 1 行にします（空白や引用符を含む物は `'` で囲む）。
pub(crate) fn command_line(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .map(|part| {
            if !part.is_empty() && !part.contains(|c: char| c.is_whitespace() || "'\"".contains(c))
            {
                part.to_owned()
            } else {
                format!("'{}'", part.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 値を隠した変数があるか（伏せたあとの物。カードに、隠したことを書き添える）。
pub(crate) fn hides_env(env: &[(String, String)]) -> bool {
    env.iter().any(|(_, value)| hides(value))
}

/// 値を隠した引数があるか（伏せたあとの物。カードに、隠したことを書き添える）。
pub(crate) fn hides_args(args: &[String]) -> bool {
    args.iter().any(|arg| hides(arg))
}

/// 言語サーバーの環境に足す変数を、`名前=値` の 1 行ずつにします（判定・マスターへの文と人のカードで同じ形）。
pub(crate) fn env_lines(env: &[(String, String)]) -> String {
    env.iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 言語サーバーに送る設定を、鍵の名前と中身で並べます（判定・マスターへの文と人のカードで同じ形）。
pub(crate) fn sent_lines(sent: &[(String, String)]) -> String {
    sent.iter()
        .map(|(key, text)| format!("{key}: {text}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 「常に許可」を選べるツール（外の MCP サーバーのツール）の名前。
pub(crate) fn mcp_tool_id(server: &str, tool: &str) -> String {
    format!("mcp:{server}/{tool}")
}

/// 設定で「常に許可」にできる、tanacode-ex のツール（ID・文言のキー・その行が属する群）。既定は毎回確認です。
/// 群は、設定の画面でその群を外しているあいだ、この行を選べなくするためだけに持ちます。
/// どのツールがどの群かの正本は `tool_groups` のモジュールの説明にある判定と `AgentEnv` の欄で、ここではありません。
/// ID（`terminal`・`browser`）は群の ID と同じ字ですが、別の設定です。
pub(crate) const BUILTIN_TOOLS: [(&str, &str, crate::tool_groups::ToolGroup); 3] = [
    (
        "terminal",
        "always_allow_terminal",
        crate::tool_groups::ToolGroup::Terminal,
    ),
    (
        "browser",
        "always_allow_browser",
        crate::tool_groups::ToolGroup::Browser,
    ),
    (
        "post_comment",
        "always_allow_post_comment",
        crate::tool_groups::ToolGroup::Walkthrough,
    ),
];

/// 確認の中身が、設定の「常に許可」のどれに当たるか。当たる設定が無い確認は `None`。
pub(crate) fn tool_id(detail: &PermissionDetail) -> Option<String> {
    match detail {
        PermissionDetail::McpTool { server, tool, .. } => Some(mcp_tool_id(server, tool)),
        PermissionDetail::Terminal { .. } => Some("terminal".to_owned()),
        PermissionDetail::Browser { .. }
        | PermissionDetail::BrowserScript { .. }
        | PermissionDetail::BrowserUpload { .. }
        | PermissionDetail::BrowserLeave { .. } => Some("browser".to_owned()),
        PermissionDetail::PostComment { .. } => Some("post_comment".to_owned()),
        _ => None,
    }
}

pub(crate) type SharedPermissions = Arc<Mutex<PermissionEngine>>;

impl PermissionEngine {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 確認で「許可」された操作を、同じ中身で 1 回だけ通せるようにします（モデルの呼び出しの許し）。
    pub(crate) fn grant(&mut self, detail: PermissionDetail) {
        self.grants.push((detail, Instant::now()));
    }

    /// 確認のカードへの「許可」を、そのカードを出した呼び出しに入れます（カードがスキルの呼び出しの物なら
    /// その呼び出しに結び、ほかはモデルの呼び出しの許し。中身では振り分けない）。
    pub(crate) fn grant_answered(&mut self, call: Option<&SkillCall>, detail: PermissionDetail) {
        match call {
            Some(call) => self.grant_for_skill(call, detail),
            None => self.grant(detail),
        }
    }

    /// スキルの呼び出し `call` に、`detail` の 1 回だけの許しを結びます（そのスキルの前処理でしか使わない）。
    /// 同じ呼び出しに同じ中身の許しがもうあれば、足さずに時刻だけ新しくする（1 つの答えが、待っている依頼の道と
    /// カードの道の両方を通っても、許しは 1 回分だけ）。
    pub(crate) fn grant_for_skill(&mut self, call: &SkillCall, detail: PermissionDetail) {
        let now = Instant::now();
        match self
            .skill_grants
            .iter_mut()
            .find(|(known, granted, _)| known == call && *granted == detail)
        {
            Some((_, _, at)) => *at = now,
            None => self.skill_grants.push((call.clone(), detail, now)),
        }
    }

    /// スキルの呼び出し `call` に結んだ、`detail` の許しの数（試しで、許しを 2 回結んでいないかを見る）。
    #[cfg(test)]
    pub(crate) fn skill_grant_count(&self, call: &SkillCall, detail: &PermissionDetail) -> usize {
        self.skill_grants
            .iter()
            .filter(|(known, granted, _)| known == call && granted == detail)
            .count()
    }

    /// スキルの呼び出し `call` に、期限の内の `detail` の許しが残っているか（使いません）。
    pub(crate) fn has_skill_grant(&self, call: &SkillCall, detail: &PermissionDetail) -> bool {
        self.skill_grants.iter().any(|(known, granted, at)| {
            known == call && granted == detail && at.elapsed() < GRANT_TTL
        })
    }

    /// どれかのスキルの呼び出しに、`detail` の許しが残っているか（画面の試しで、呼び出しの番号を持たないときに見る）。
    #[cfg(test)]
    pub(crate) fn has_any_skill_grant(&self, detail: &PermissionDetail) -> bool {
        self.skill_grants
            .iter()
            .any(|(_, granted, _)| granted == detail)
    }

    /// スキルの呼び出し `call` の許しを全部捨てます（前処理を終えた・断った）。
    pub(crate) fn drop_skill_call(&mut self, call: &SkillCall) {
        self.skill_grants.retain(|(known, _, _)| known != call);
    }

    /// どのスキルの呼び出しの許しも全部捨てます（止めた・アーカイブした）。
    pub(crate) fn drop_skill_calls(&mut self) {
        self.skill_grants.clear();
    }

    /// モデルの `use_skill` の呼び出し（`SkillCall::Tool`）の許しのうち、`before` より前に許した物を捨てます（ターン
    /// の終わり。そのターンの間に許した物は、答えを受けて呼び直す次のターンのために残す）。
    pub(crate) fn drop_tool_skill_calls(&mut self, before: Instant) {
        self.skill_grants
            .retain(|(call, _, at)| !(matches!(call, SkillCall::Tool(_)) && *at < before));
    }

    /// 中身が全く同じ、期限の内の許可がまだ残っているか（使いません）。
    pub(crate) fn has_grant(&self, detail: &PermissionDetail) -> bool {
        self.grants
            .iter()
            .any(|(known, granted)| known.same_request(detail) && granted.elapsed() < GRANT_TTL)
    }

    /// 中身が全く同じ許可が残っていれば、使って（消して）真を返します。古いものはここで捨てます。
    pub(crate) fn take_grant(&mut self, detail: &PermissionDetail) -> bool {
        self.grants
            .retain(|(_, granted)| granted.elapsed() < GRANT_TTL);
        match self
            .grants
            .iter()
            .position(|(known, _)| known.same_request(detail))
        {
            Some(index) => {
                self.grants.remove(index);
                true
            }
            None => false,
        }
    }

    /// 中身が同じ許可を全部使い（消し）、いちばん新しい物をもらった時刻を返します（あとで断っていないかを見るため）。
    pub(crate) fn take_grants(&mut self, detail: &PermissionDetail) -> Option<Instant> {
        let (taken, left): (Vec<_>, Vec<_>) = std::mem::take(&mut self.grants)
            .into_iter()
            .filter(|(_, granted)| granted.elapsed() < GRANT_TTL)
            .partition(|(known, _)| known.same_request(detail));
        self.grants = left;
        taken.into_iter().map(|(_, granted)| granted).max()
    }

    /// まだ使われていない 1 回だけの許可を外して返します（許してからの時間と一緒に）。アップデートで閉じる直前に、
    /// 予約へ持ち越すためのもので、写しを残さないよう Engine からは消します。古いものと、`keeps`（中身と、許した時刻）が
    /// 偽のもの（あとで断った）は入れません。
    pub(crate) fn take_unused_grants(
        &mut self,
        keeps: impl Fn(&PermissionDetail, Instant) -> bool,
    ) -> Vec<(PermissionDetail, Duration)> {
        std::mem::take(&mut self.grants)
            .into_iter()
            .filter(|(detail, granted)| keeps(detail, *granted))
            .map(|(detail, granted)| (detail, granted.elapsed()))
            .filter(|(_, age)| *age < GRANT_TTL)
            .collect()
    }

    /// 持ち越した 1 回だけの許可を戻します（起動し直したあと）。許した時刻は `age` だけ前にし、`GRANT_TTL` は通しで数えます。
    pub(crate) fn restore_grant(&mut self, detail: PermissionDetail, age: Duration) {
        if age >= GRANT_TTL {
            return;
        }
        let now = Instant::now();
        self.grants
            .push((detail, now.checked_sub(age).unwrap_or(now)));
    }

    /// 判定（マスターか判定役）が断った数が多ければ、判定に回さずに人に聞くわけ（`judge::DenyCount::limit`）。
    pub(crate) fn deny_limit(&self) -> Option<crate::judge::DenyLimit> {
        self.denies.limit()
    }

    /// 判定が断った。
    pub(crate) fn judge_denied(&mut self) {
        self.denies.denied();
    }

    /// 判定が通した（続けて断った数を 0 に戻す）。
    pub(crate) fn judge_allowed(&mut self) {
        self.denies.approved();
    }

    /// 人が確認のカードで許した（続けて断った数を 0 に戻す。合わせての数は戻さない）。
    pub(crate) fn human_approved(&mut self) {
        self.denies.approved();
    }

    /// 設定の「常に許可」を差し替えます。
    pub(crate) fn set_standing(&mut self, tools: &std::collections::BTreeSet<String>) {
        self.standing = tools.clone();
    }

    pub(crate) fn shared() -> SharedPermissions {
        Arc::new(Mutex::new(Self::new()))
    }

    /// 人が決めた許し（「常に許可」と「このセッションでは聞かない」）で通すか。ここで `Ask` になった物は、
    /// 1 段目の表（`delegation::classify`）と、その先の判定に回ります。
    pub(crate) fn decide(&self, detail: &PermissionDetail) -> Decision {
        if tool_id(detail).is_some_and(|id| self.standing.contains(&id)) {
            return Decision::Allow;
        }
        let allowed = match detail {
            // 作業フォルダの中の書き換えは 1 段目の表で通す。表で通らない書き換え（大事な場所・外）は、
            // 毎回確かめる（セッションで覚えさせると、大事な場所への書き込みまで黙って通ってしまう）。
            PermissionDetail::Write { .. } | PermissionDetail::Edit { .. } => false,
            // 外の機微な場所・ネットワークの場所を読むのは、毎回確かめる（覚えさせると、鍵などを黙って読めてしまう）。
            PermissionDetail::ReadOutside { .. } => false,
            PermissionDetail::Command { command, .. } => self.session_commands.contains(command),
            // 子エージェントは別の Provider に料金がかかりうるので、毎回確かめる。
            PermissionDetail::Delegate { .. } => false,
            // 子エージェントを次々に動かし、利用枠を使うので、毎回確かめる。
            PermissionDetail::Workflow { .. } => false,
            // ワークスペースのファイルに書かれたコマンドを動かすので、毎回確かめる。
            PermissionDetail::McpServer { .. } => false,
            // 外のサービスに書き込むツールもあるので、確かめる。
            PermissionDetail::McpTool { server, tool, .. } => self
                .session_mcp_tools
                .contains(&(server.clone(), tool.clone())),
            // 読むだけでも外のサービスの中身がモデルに渡るので、確かめる（覚えるのはサーバーごと）。
            PermissionDetail::McpResource { server, .. } => {
                self.session_mcp_resources.contains(server)
            }
            // 人が使うシェルに打つので、毎回確かめる。
            PermissionDetail::Terminal { .. } => false,
            // 他の人にも見えるところへ書くので、毎回確かめる。
            PermissionDetail::PostComment { .. } => false,
            // 外のサイトは、開くだけでも何かが起きうるので、毎回確かめる。
            PermissionDetail::Browser { .. } => false,
            // ページの中で何でもできる（送信・購入なども）ので、毎回確かめる。
            PermissionDetail::BrowserScript { .. } => false,
            // この Mac のファイルを外のサイトへ送るので、毎回確かめる。
            PermissionDetail::BrowserUpload { .. } => false,
            // 利用者が入力したものが消えるかもしれないので、毎回確かめる。
            PermissionDetail::BrowserLeave { .. } => false,
            // 読むだけでも外のサイトに届くので、確かめる（Claude Code の WebFetch と同じ）。
            PermissionDetail::WebFetch { host, .. } => self.session_web_hosts.contains(host),
            // 確認なしに通すツールを足すので、確かめる（Claude Code の Skill と同じ）。
            PermissionDetail::Skill { name, .. } => self.session_skills.contains(name),
            // アプリそのものの設定なので、毎回確かめる。
            PermissionDetail::Setting { .. } => false,
            // どの作業フォルダでも効く設定を書き、手元でコマンドを動かすこともあるので、毎回確かめる。
            PermissionDetail::McpSetup { .. } => false,
            // 起こすのは作業フォルダとサーバーごとに 1 回だけで、許したら言語サーバーの側が覚える（`lsp`）。
            PermissionDetail::LanguageServer { .. } => false,
        };
        if allowed {
            Decision::Allow
        } else {
            Decision::Ask
        }
    }

    /// 「今後は聞かない」を選べる確認か。
    pub(crate) fn can_remember(detail: &PermissionDetail) -> bool {
        !matches!(
            detail,
            PermissionDetail::Write { .. }
                | PermissionDetail::Edit { .. }
                | PermissionDetail::ReadOutside { .. }
                | PermissionDetail::Delegate { .. }
                | PermissionDetail::Workflow { .. }
                | PermissionDetail::McpServer { .. }
                | PermissionDetail::Terminal { .. }
                | PermissionDetail::PostComment { .. }
                | PermissionDetail::Browser { .. }
                | PermissionDetail::BrowserScript { .. }
                | PermissionDetail::BrowserUpload { .. }
                | PermissionDetail::BrowserLeave { .. }
                | PermissionDetail::Setting { .. }
                | PermissionDetail::McpSetup { .. }
                | PermissionDetail::LanguageServer { .. }
        )
    }

    /// このセッションで「今後は聞かない」とした物（種類と名前の順）。
    pub(crate) fn remembered(&self) -> Vec<Remembered> {
        // 覚える物を増やしたら、ここで一覧に足し忘れないよう、欄を全部並べる。
        let Self {
            session_commands,
            session_mcp_tools,
            session_mcp_resources,
            session_web_hosts,
            session_skills,
            standing: _,
            grants: _,
            skill_grants: _,
            denies: _,
        } = self;
        let mut list: Vec<Remembered> = Vec::new();
        list.extend(session_commands.iter().cloned().map(Remembered::Command));
        list.extend(session_mcp_tools.iter().cloned().map(Remembered::McpTool));
        list.extend(
            session_mcp_resources
                .iter()
                .cloned()
                .map(Remembered::McpResources),
        );
        list.extend(session_web_hosts.iter().cloned().map(Remembered::WebHost));
        list.extend(session_skills.iter().cloned().map(Remembered::Skill));
        list.sort();
        list
    }

    /// 「今後は聞かない」を取り消し、次からまた確認します。まだ使っていない 1 回だけの許しも、同じ操作の物は捨てます（残すと
    /// 次の 1 回が確認なしで通る）。
    pub(crate) fn forget(&mut self, item: &Remembered) {
        self.grants.retain(|(detail, _)| !item.covers(detail));
        self.skill_grants
            .retain(|(_, detail, _)| !item.covers(detail));
        match item {
            Remembered::Command(command) => self.session_commands.remove(command),
            Remembered::McpTool(tool) => self.session_mcp_tools.remove(tool),
            Remembered::McpResources(server) => self.session_mcp_resources.remove(server),
            Remembered::WebHost(host) => self.session_web_hosts.remove(host),
            Remembered::Skill(name) => self.session_skills.remove(name),
        };
    }

    /// 「許して、このセッションでは聞かない」を覚えます。
    pub(crate) fn remember(&mut self, detail: &PermissionDetail) {
        match detail {
            PermissionDetail::Command { command, .. } => {
                self.session_commands.insert(command.clone());
            }
            PermissionDetail::McpTool { server, tool, .. } => {
                self.session_mcp_tools
                    .insert((server.clone(), tool.clone()));
            }
            PermissionDetail::McpResource { server, .. } => {
                self.session_mcp_resources.insert(server.clone());
            }
            PermissionDetail::WebFetch { host, .. } => {
                self.session_web_hosts.insert(host.clone());
            }
            PermissionDetail::Skill { name, .. } => {
                self.session_skills.insert(name.clone());
            }
            PermissionDetail::Write { .. }
            | PermissionDetail::Edit { .. }
            | PermissionDetail::ReadOutside { .. }
            | PermissionDetail::Delegate { .. }
            | PermissionDetail::Workflow { .. }
            | PermissionDetail::McpServer { .. }
            | PermissionDetail::Terminal { .. }
            | PermissionDetail::PostComment { .. }
            | PermissionDetail::Browser { .. }
            | PermissionDetail::BrowserScript { .. }
            | PermissionDetail::BrowserUpload { .. }
            | PermissionDetail::BrowserLeave { .. }
            | PermissionDetail::Setting { .. }
            | PermissionDetail::McpSetup { .. }
            | PermissionDetail::LanguageServer { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(text: &str) -> PermissionDetail {
        PermissionDetail::Command {
            command: text.to_owned(),
            timeout_secs: 120,
            background: false,
        }
    }

    #[test]
    fn use_skill_の呼び出しの許しはターンの終わりに捨て_そのターンに許した物と名前の呼び出しは残す()
    {
        let mut engine = PermissionEngine::new();
        let tool = SkillCall::Tool("deploy".to_owned());
        let typed = SkillCall::Invoked(7);
        engine.grant_answered(Some(&tool), command("git push"));
        engine.grant_answered(Some(&typed), command("git push"));
        // このターンの始まり（前の許しのあと）。
        let started = Instant::now();
        engine.grant_answered(Some(&tool), command("make"));
        engine.drop_tool_skill_calls(started);
        // 前に許した `use_skill` の物は捨て、このターンに許した物（次のターンで呼び直す）と `/名前` の物は残す。
        assert!(!engine.has_skill_grant(&tool, &command("git push")));
        assert!(engine.has_skill_grant(&tool, &command("make")));
        assert!(engine.has_skill_grant(&typed, &command("git push")));
        // スキルの呼び出しの許しは、モデルの呼び出しの許しに入れない。
        assert!(!engine.has_grant(&command("git push")));
        // 保存の形を戻せる（チャンネルのカード）。
        for call in [tool, typed] {
            assert_eq!(SkillCall::from_value(&call.to_value()), Some(call));
        }
        assert_eq!(SkillCall::from_value(&serde_json::Value::Null), None);
    }

    fn edit() -> PermissionDetail {
        PermissionDetail::Edit {
            path: "a.txt".to_owned(),
            old: "a".to_owned(),
            new: "b".to_owned(),
            occurrences: 1,
        }
    }

    fn write() -> PermissionDetail {
        PermissionDetail::Write {
            path: "a.txt".to_owned(),
            content: "a".to_owned(),
            overwrites: false,
        }
    }

    fn delegate() -> PermissionDetail {
        PermissionDetail::Delegate {
            provider: ProviderKind::Ollama,
            model: "m".to_owned(),
            task: "t".to_owned(),
        }
    }

    #[test]
    fn 人が許していなければ変更もコマンドも表と判定に回す() {
        // 作業フォルダの中の書き換えを通すのは 1 段目の表（`delegation::classify`）で、ここではない。
        let engine = PermissionEngine::new();
        assert_eq!(engine.decide(&edit()), Decision::Ask);
        assert_eq!(engine.decide(&write()), Decision::Ask);
        assert_eq!(engine.decide(&command("ls")), Decision::Ask);
        assert_eq!(engine.decide(&delegate()), Decision::Ask);
    }

    #[test]
    fn 覚えたコマンドは完全に同じものだけ通す() {
        let mut engine = PermissionEngine::new();
        engine.remember(&command("git status"));
        assert_eq!(engine.decide(&command("git status")), Decision::Allow);
        assert_eq!(engine.decide(&command("git status --short")), Decision::Ask);
        assert_eq!(engine.decide(&command("git push --force")), Decision::Ask);
        assert_eq!(engine.decide(&edit()), Decision::Ask);
    }

    #[test]
    fn 覚えた変更は別のセッションには持ち越さない() {
        // 「今後は聞かない」はセッションごとの PermissionEngine が覚える。
        let mut engine = PermissionEngine::new();
        engine.remember(&command("ls"));
        assert_eq!(engine.decide(&command("ls")), Decision::Allow);
        let other = PermissionEngine::new();
        assert_eq!(other.decide(&command("ls")), Decision::Ask);
    }

    #[test]
    fn ファイルの変更はセッションで覚えられない() {
        // 表で通らない書き換え（大事な場所・作業フォルダの外）は毎回確かめる。覚えさせても通らない。
        let mut engine = PermissionEngine::new();
        assert!(!PermissionEngine::can_remember(&edit()));
        assert!(!PermissionEngine::can_remember(&write()));
        engine.remember(&edit());
        engine.remember(&write());
        assert_eq!(engine.decide(&edit()), Decision::Ask);
        assert_eq!(engine.decide(&write()), Decision::Ask);
    }

    #[test]
    fn 子エージェントの起動は覚えられない() {
        let mut engine = PermissionEngine::new();
        assert!(!PermissionEngine::can_remember(&delegate()));
        engine.remember(&delegate());
        assert_eq!(engine.decide(&delegate()), Decision::Ask);
    }

    #[test]
    fn mcp_は確かめ_覚えたツールだけ通す() {
        let tool = |name: &str| PermissionDetail::McpTool {
            server: "slack".to_owned(),
            tool: name.to_owned(),
            arguments: "{}".to_owned(),
        };
        let server = PermissionDetail::McpServer {
            name: "slack".to_owned(),
            command: "slack-mcp".to_owned(),
            remote: false,
            secrets: Vec::new(),
            header_variables: Vec::new(),
            headers_helper: false,
            plain_headers: Vec::new(),
            written: None,
            judged: None,
            fingerprint: None,
        };
        let mut engine = PermissionEngine::new();
        assert_eq!(engine.decide(&tool("send")), Decision::Ask);
        assert_eq!(engine.decide(&server), Decision::Ask);
        assert!(!PermissionEngine::can_remember(&server));
        engine.remember(&tool("read"));
        assert_eq!(engine.decide(&tool("read")), Decision::Allow);
        assert_eq!(engine.decide(&tool("send")), Decision::Ask);
    }

    #[test]
    fn ページを読むのは確かめ_覚えたホストだけ通す() {
        let fetch = |host: &str| PermissionDetail::WebFetch {
            host: host.to_owned(),
            url: format!("https://{host}/a"),
        };
        let mut engine = PermissionEngine::new();
        assert_eq!(engine.decide(&fetch("docs.rs")), Decision::Ask);
        assert!(PermissionEngine::can_remember(&fetch("docs.rs")));
        engine.remember(&fetch("docs.rs"));
        assert_eq!(engine.decide(&fetch("docs.rs")), Decision::Allow);
        assert_eq!(engine.decide(&fetch("example.com")), Decision::Ask);
    }

    #[test]
    fn スキルは確かめ_覚えたスキルだけ通す() {
        let skill = |name: &str| PermissionDetail::Skill {
            name: name.to_owned(),
            allowed_tools: vec!["Bash(git *)".to_owned()],
            disallowed_tools: Vec::new(),
            hooks: false,
        };
        let mut engine = PermissionEngine::new();
        assert_eq!(engine.decide(&skill("deploy")), Decision::Ask);
        assert!(PermissionEngine::can_remember(&skill("deploy")));
        engine.remember(&skill("deploy"));
        assert_eq!(engine.decide(&skill("deploy")), Decision::Allow);
        assert_eq!(engine.decide(&skill("other")), Decision::Ask);
        assert_eq!(
            skill_text(
                "deploy",
                &["Bash(git *)".to_owned()],
                &["WebSearch".to_owned()],
                true
            ),
            "/deploy\nallowed-tools: Bash(git *)\ndisallowed-tools: WebSearch\nhooks"
        );
    }

    #[test]
    fn 内蔵ブラウザの外のサイトと_javascript_は毎回確かめ_常に許可でだけ通す() {
        let open = PermissionDetail::Browser {
            origin: "https://example.com".to_owned(),
            url: "https://example.com/a".to_owned(),
        };
        let script = PermissionDetail::BrowserScript {
            url: "https://example.com/a".to_owned(),
            expression: "document.title".to_owned(),
        };
        let upload = PermissionDetail::BrowserUpload {
            url: "https://example.com/a".to_owned(),
            paths: vec!["/tmp/a.png".to_owned()],
        };
        let leave = PermissionDetail::BrowserLeave {
            url: "https://example.com/a".to_owned(),
        };
        let mut engine = PermissionEngine::new();
        for detail in [&open, &script, &upload, &leave] {
            assert_eq!(engine.decide(detail), Decision::Ask);
            assert!(!PermissionEngine::can_remember(detail));
        }
        engine.set_standing(&["browser".to_owned()].into_iter().collect());
        assert_eq!(engine.decide(&open), Decision::Allow);
        assert_eq!(engine.decide(&script), Decision::Allow);
        assert_eq!(engine.decide(&upload), Decision::Allow);
    }

    #[test]
    fn mcp_の_resource_を読む確認はツールと別の種類で_覚えるのはサーバーごと() {
        let resource = |server: &str, uri: &str| PermissionDetail::McpResource {
            server: server.to_owned(),
            uri: uri.to_owned(),
        };
        // 本物の `resources/read` という名前のツール。
        let same_name = PermissionDetail::McpTool {
            server: "docs".to_owned(),
            tool: "resources/read".to_owned(),
            arguments: "{}".to_owned(),
        };
        let mut engine = PermissionEngine::new();
        assert_eq!(engine.decide(&resource("docs", "docs://a")), Decision::Ask);
        assert!(PermissionEngine::can_remember(&resource(
            "docs", "docs://a"
        )));
        // 設定の「常に許可」の ID は持たない（同じ名前のツールの ID とぶつからない）。
        assert_eq!(tool_id(&resource("docs", "docs://a")), None);
        engine.set_standing(
            &[mcp_tool_id("docs", "resources/read")]
                .into_iter()
                .collect(),
        );
        assert_eq!(engine.decide(&resource("docs", "docs://a")), Decision::Ask);
        assert_eq!(engine.decide(&same_name), Decision::Allow);
        engine.set_standing(&Default::default());
        // 覚えるとそのサーバーのどの resource も通し、ほかのサーバーと同じ名前のツールは通さない。
        engine.remember(&resource("docs", "docs://a"));
        assert_eq!(
            engine.decide(&resource("docs", "docs://b")),
            Decision::Allow
        );
        assert_eq!(engine.decide(&resource("other", "docs://a")), Decision::Ask);
        assert_eq!(engine.decide(&same_name), Decision::Ask);
        // 同じ名前のツールを覚えても、resource は通さない。
        let mut engine = PermissionEngine::new();
        engine.remember(&same_name);
        assert_eq!(engine.decide(&resource("docs", "docs://a")), Decision::Ask);
    }

    #[test]
    fn 常に許可にしたツールだけは確かめずに通す() {
        let mut engine = PermissionEngine::new();
        let tool = |name: &str| PermissionDetail::McpTool {
            server: "github".to_owned(),
            tool: name.to_owned(),
            arguments: "{}".to_owned(),
        };
        let terminal = PermissionDetail::Terminal {
            terminal: String::new(),
            typed: "ls⏎".to_owned(),
        };
        engine.set_standing(
            &["mcp:github/search".to_owned(), "terminal".to_owned()]
                .into_iter()
                .collect(),
        );
        assert_eq!(engine.decide(&tool("search")), Decision::Allow);
        assert_eq!(engine.decide(&tool("create_issue")), Decision::Ask);
        assert_eq!(engine.decide(&terminal), Decision::Allow);
        assert_eq!(engine.decide(&command("ls")), Decision::Ask);
        assert_eq!(engine.decide(&delegate()), Decision::Ask);
        engine.set_standing(&Default::default());
        assert_eq!(engine.decide(&terminal), Decision::Ask);
    }

    #[test]
    fn 動く物と外へ送る物は_全部を見せられない長さなら判定に出さない() {
        let long = "x".repeat(crate::master_ask::MAX_CONTENT_CHARS + 1);
        let text = || long.clone();
        let short = || "x".to_owned();
        for detail in [
            command(&long),
            PermissionDetail::Workflow {
                name: short(),
                script: text(),
            },
            PermissionDetail::McpTool {
                server: short(),
                tool: short(),
                arguments: text(),
            },
            PermissionDetail::Terminal {
                terminal: short(),
                typed: text(),
            },
            PermissionDetail::PostComment {
                target: short(),
                body: text(),
            },
            PermissionDetail::BrowserScript {
                url: short(),
                expression: text(),
            },
            PermissionDetail::WebFetch {
                host: short(),
                url: text(),
            },
            PermissionDetail::Setting {
                tool: short(),
                change: text(),
            },
        ] {
            assert!(detail.judged().is_none(), "{detail:?}");
        }
        // ファイルの中身は長いのが普通なので、判定に出す（先頭と末尾を見せる）。
        let write = PermissionDetail::Write {
            path: short(),
            content: text(),
            overwrites: false,
        };
        assert!(write.judged().is_some());
        assert!(command(&long[1..]).judged().is_some());
    }

    #[test]
    fn 今後は聞かないとした物を一覧し_取り消すとまた聞く() {
        let mut engine = PermissionEngine::new();
        let detail = PermissionDetail::Command {
            command: "cargo publish".to_owned(),
            timeout_secs: 120,
            background: false,
        };
        engine.remember(&detail);
        let item = Remembered::Command("cargo publish".to_owned());
        assert_eq!(engine.remembered(), std::slice::from_ref(&item));
        assert!(engine.decide(&detail) == Decision::Allow);
        engine.forget(&item);
        assert!(engine.remembered().is_empty());
        assert!(engine.decide(&detail) == Decision::Ask);
        // 選べる種類はどれも、一覧に 1 つ出て、取り消すと通らなくなる。使っていない 1 回だけの許しも残さない。
        let text = |text: &str| text.to_owned();
        let resource = |server: &str| PermissionDetail::McpResource {
            server: text(server),
            uri: text("docs://a"),
        };
        let skill = |name: &str| PermissionDetail::Skill {
            name: text(name),
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            hooks: false,
        };
        for (detail, other) in [
            (command("ls\nrm -rf ./dist"), command("ls")),
            (
                PermissionDetail::McpTool {
                    server: text("docs"),
                    tool: text("write"),
                    arguments: text("{}"),
                },
                PermissionDetail::McpTool {
                    server: text("docs"),
                    tool: text("read"),
                    arguments: text("{}"),
                },
            ),
            (
                PermissionDetail::WebFetch {
                    host: text("docs.rs"),
                    url: text("https://docs.rs/a"),
                },
                PermissionDetail::WebFetch {
                    host: text("example.com"),
                    url: text("https://example.com/"),
                },
            ),
            (resource("docs"), resource("other")),
            (skill("deploy"), skill("review")),
        ] {
            assert!(PermissionEngine::can_remember(&detail));
            let mut engine = PermissionEngine::new();
            engine.remember(&detail);
            engine.grant(detail.clone());
            engine.grant(other.clone());
            engine.grant_for_skill(&SkillCall::Invoked(1), detail.clone());
            let items = engine.remembered();
            assert_eq!(items.len(), 1, "{detail:?}");
            assert!(engine.decide(&detail) == Decision::Allow);
            engine.forget(&items[0]);
            assert!(engine.remembered().is_empty());
            assert!(engine.decide(&detail) == Decision::Ask, "{detail:?}");
            assert!(!engine.has_grant(&detail), "{detail:?}");
            assert!(!engine.has_any_skill_grant(&detail), "{detail:?}");
            assert!(engine.has_grant(&other), "ほかの操作の許しは残す");
        }
    }
}
