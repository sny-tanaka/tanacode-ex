//! 共通 Permission Engine。
//!
//! すべてのツール実行は、実行の前にここを通します。読み取りだけのツールは確認なしで通し、
//! ファイルの変更・コマンドの実行・子エージェントの起動は、利用者に確認を出します。
//! 確認の答えは待たずにエージェントへ返し（実行はしない）、許されたら、その中身と全く同じ呼び出しに
//! 1 回だけ使える許可（`grant`）を残します。Provider やモデルによる違いは持ちません。

use crate::ProviderKind;
use crate::masking::{Masker, hides};
use std::{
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

    /// 判定（マスターと判定役）に出す形と、伏せた値の数。秘密らしい値があって判定に見せられないなら `None`
    /// （`masking::judged_launch`・`judged_url` の決まり。人に聞く）。長さは [`Self::too_long`] で見る。
    pub(crate) fn judged(&self) -> Option<(Self, HiddenCounts)> {
        let mut detail = self.clone();
        let hidden = match &mut detail {
            Self::McpServer {
                command, judged, ..
            } => {
                let (line, hidden) = *judged.take()?;
                *command = line;
                hidden
            }
            Self::LanguageServer {
                command,
                args,
                env,
                sent,
                ..
            } => {
                let (shown, hidden) = crate::masking::judged_launch(command, args, env, sent)?;
                *env = shown;
                vec![("env", hidden)]
            }
            Self::McpSetup { change } => (change.redacted() == *change).then(Vec::new)?,
            // ワイルドカードを使わない（種類が増えたら、見せられない値の扱いをここで決める）。
            Self::Command { .. }
            | Self::Workflow { .. }
            | Self::McpTool { .. }
            | Self::McpResource { .. }
            | Self::Terminal { .. }
            | Self::PostComment { .. }
            | Self::Browser { .. }
            | Self::BrowserScript { .. }
            | Self::BrowserUpload { .. }
            | Self::BrowserLeave { .. }
            | Self::WebFetch { .. }
            | Self::Setting { .. }
            | Self::Write { .. }
            | Self::Edit { .. }
            | Self::ReadOutside { .. }
            | Self::Delegate { .. }
            | Self::Skill { .. } => Vec::new(),
        };
        let hidden = hidden.into_iter().filter(|(_, count)| *count > 0);
        Some((detail, hidden.collect()))
    }

    /// 判定への文に全文が入らない長さか（省いた所のある物を判定させず、人に確認する）。
    pub(crate) fn too_long(&self) -> bool {
        crate::master_ask::detail_text(self).chars().count() > crate::master_ask::MAX_JUDGED_CHARS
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
    /// 手の空いたチャンネルマスターが、待っていた確認に答えた。許しは今回だけ。
    ByMaster { allowed: bool, reason: String },
    /// チャンネルマスターの答えを得られなかったので、理由を添えて確認を取り下げた（必要なら、エージェントが呼び直す）。
    Withdrawn { reason: String },
    /// カードを出した（同じ確認がすでに出ていた場合も）。答えはあとで届く。
    Pending,
    /// ほかの確認がまだ答えを待っているので、出さなかった。
    Busy,
}

impl PermissionAnswer {
    /// 許した答えか。
    pub(crate) fn allows(&self) -> bool {
        match self {
            Self::Allow | Self::AllowForSession => true,
            Self::ByMaster { allowed, .. } => *allowed,
            Self::Deny(_) | Self::Withdrawn { .. } | Self::Pending | Self::Busy => false,
        }
    }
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
    /// チャンネルのエージェントの確認なら、手が空いたマスターに聞くための材料。あれば、人には知らせません。
    pub late: Option<Box<crate::master_ask::LateAsk>>,
    /// このカードを出したスキルの呼び出し（スキルの本文の中のコマンドの確認のとき）。許されたら、1 回だけの許しを
    /// その呼び出しに結ぶ（モデルの `run_command` には効かせない）。
    pub skill_call: Option<SkillCall>,
    pub answer: tokio::sync::oneshot::Sender<PermissionAnswer>,
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Allow,
    Ask,
}

/// AI の判定が断った操作の控え。作業ごとに 1 つ持ちます（`work_words::Works`。
/// 回答・許可・再開などの続きと子エージェントは同じ物を使い、人が頼み直したら数え直す）。判定できずに
/// 断った分は数えません。
#[derive(Debug, Default)]
pub(crate) struct Refusals {
    details: Vec<Refusal>,
    /// 判定が通さないまま断り続けた回数（操作が違っても数える）。
    in_a_row: usize,
}

/// 断った操作。
#[derive(Debug)]
struct Refusal {
    detail: PermissionDetail,
    count: usize,
    /// 断った後に、状況を変える操作が動いた。理由が解けたかもしれないので、もう 1 回だけ判定に聞く。
    reopened: bool,
}

impl Refusal {
    fn reopens(&self) -> bool {
        self.count < MAX_SAME_REFUSALS + MAX_REOPENED
    }
}

impl Refusals {
    /// 同じ操作を断りすぎて、もう判定に聞かないか。
    pub(crate) fn stops(&self, detail: &PermissionDetail) -> bool {
        self.details.iter().any(|refusal| {
            refusal.detail == *detail && refusal.count >= MAX_SAME_REFUSALS && !refusal.reopened
        })
    }

    /// AI の判定が断ったことを数え、断り続けているか（繰り返さずに終えるよう伝えるか）を返します。
    pub(crate) fn refused(&mut self, detail: &PermissionDetail) -> bool {
        self.in_a_row += 1;
        let known = self
            .details
            .iter_mut()
            .find(|refusal| refusal.detail == *detail);
        let count = match known {
            Some(refusal) => {
                refusal.count += 1;
                refusal.reopened = false;
                refusal.count
            }
            None => {
                if self.details.len() >= MAX_REFUSED {
                    self.details.remove(0);
                }
                self.details.push(Refusal {
                    detail: detail.clone(),
                    count: 1,
                    reopened: false,
                });
                1
            }
        };
        count >= MAX_SAME_REFUSALS || self.in_a_row >= MAX_REFUSALS_IN_A_ROW
    }

    /// 操作 `detail` が通った（誰が通したかによらない）。`changes` は、読むだけの操作ではなく状況を変えうるか。聞き直すのは、
    /// 同じ操作につき [`MAX_REOPENED`] 回までです。
    pub(crate) fn passed(&mut self, detail: &PermissionDetail, changes: bool) {
        self.details.retain(|refusal| refusal.detail != *detail);
        for refusal in &mut self.details {
            refusal.reopened |= changes && refusal.reopens();
        }
    }

    /// 断った操作 `detail` を、状況が変わった後に判定へ聞き直せるか。
    pub(crate) fn may_reopen(&self, detail: &PermissionDetail) -> bool {
        self.details
            .iter()
            .find(|refusal| refusal.detail == *detail)
            .is_none_or(Refusal::reopens)
    }

    /// 判定が許したので、続けて断った数を数え直します。
    pub(crate) fn allowed(&mut self) {
        self.in_a_row = 0;
    }
}

/// 同じ操作をこの回数だけ断ったら、判定に聞かずに断る。
const MAX_SAME_REFUSALS: usize = 3;
/// 断るのをやめて判定に聞き直す回数の、同じ操作での上限。
const MAX_REOPENED: usize = 2;
/// 操作が違っても、この回数だけ続けて断ったら、作業を終えて報告するよう伝える。
const MAX_REFUSALS_IN_A_ROW: usize = 6;
/// 控えておく操作の数の上限。
const MAX_REFUSED: usize = 100;

/// このセッションで「今後は聞かない」とした物 1 つ（`PermissionEngine::remembered`）。同じ種類の操作に効く。取り消せない
/// 操作（`irreversible`）には効かない（`runtime` が許しを見る前に人に回す）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Remembered {
    /// 同じ文のコマンド。
    Command(String),
    /// 同じ種類のコマンド（`docker build` など。`command_policy::Checked::kinds`）。
    CommandKind(String),
    /// サーバーとツールの名前。
    McpTool((String, String)),
    /// サーバーの名前。
    McpResources(String),
    WebHost(String),
    Skill(String),
    /// 書き換えるか読むファイルのパス。
    File(String),
    /// 子エージェントのモデル。
    Delegate(String),
    /// ワークフローの名前。
    Workflow(String),
    Terminal,
    PostComment,
    /// 内蔵ブラウザのサイト（オリジン）。
    Site(String),
    /// アプリの設定を変えるツールの名前。
    Setting(String),
}

/// 人に出した確認の、「このセッションで許可」の範囲。
#[derive(Clone, Debug, PartialEq, Eq)]
enum AskedScope {
    /// 取り消せない操作なので選べない。
    Never,
    /// 判定が必要だったコマンドの種類。空なら同じ文だけ。
    Kinds(Vec<String>),
}

/// 人に出した確認（コマンドの文かファイルのパス）の範囲。カードが保存から戻っても、アプリを開き直すまで使う。
static ASKED_SCOPES: std::sync::LazyLock<Mutex<std::collections::HashMap<String, AskedScope>>> =
    std::sync::LazyLock::new(Mutex::default);
/// 覚えておく範囲の数の上限。
const MAX_ASKED_SCOPES: usize = 500;

/// 範囲を覚える鍵（文とパスだけを持つ確認）。
fn scope_key(detail: &PermissionDetail) -> Option<&String> {
    match detail {
        PermissionDetail::Command { command, .. } => Some(command),
        PermissionDetail::Write { path, .. }
        | PermissionDetail::Edit { path, .. }
        | PermissionDetail::ReadOutside { path, .. } => Some(path),
        PermissionDetail::Terminal { typed, .. } => Some(typed),
        _ => None,
    }
}

/// 人に出す確認の範囲を覚えます。`irreversible` なら「このセッションで許可」を選べません。
pub(crate) fn note_asked(detail: &PermissionDetail, irreversible: bool, kinds: Vec<String>) {
    let Some(key) = scope_key(detail) else {
        return;
    };
    let mut scopes = ASKED_SCOPES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if scopes.len() >= MAX_ASKED_SCOPES {
        scopes.clear();
    }
    let scope = if irreversible {
        AskedScope::Never
    } else {
        AskedScope::Kinds(kinds)
    };
    scopes.insert(key.clone(), scope);
}

fn asked_scope(detail: &PermissionDetail) -> Option<AskedScope> {
    let scopes = ASKED_SCOPES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    scopes.get(scope_key(detail)?).cloned()
}

/// URL のオリジン（読めなければ URL のまま）。
fn origin_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|_| url.to_owned())
}

impl Remembered {
    /// 「このセッションで許可」で覚える物。選べない確認は空。
    pub(crate) fn of(detail: &PermissionDetail) -> Vec<Self> {
        let asked = asked_scope(detail);
        if asked == Some(AskedScope::Never) || crate::irreversible::of_detail(detail).is_some() {
            return Vec::new();
        }
        match detail {
            PermissionDetail::Command { command, .. } => match asked {
                Some(AskedScope::Kinds(kinds)) if !kinds.is_empty() => {
                    kinds.into_iter().map(Self::CommandKind).collect()
                }
                _ => vec![Self::Command(command.clone())],
            },
            // 取り消せない操作かどうかは、確認を出したときに分かる。
            PermissionDetail::Write { path, .. }
            | PermissionDetail::Edit { path, .. }
            | PermissionDetail::ReadOutside { path, .. } => asked
                .map(|_| Self::File(path.clone()))
                .into_iter()
                .collect(),
            PermissionDetail::Terminal { .. } => {
                asked.map(|_| Self::Terminal).into_iter().collect()
            }
            PermissionDetail::McpTool { server, tool, .. } => {
                vec![Self::McpTool((server.clone(), tool.clone()))]
            }
            PermissionDetail::McpResource { server, .. } => {
                vec![Self::McpResources(server.clone())]
            }
            PermissionDetail::WebFetch { host, .. } => vec![Self::WebHost(host.clone())],
            PermissionDetail::Skill { name, .. } => vec![Self::Skill(name.clone())],
            PermissionDetail::Delegate {
                provider, model, ..
            } => vec![Self::Delegate(format!("{} {model}", provider.id()))],
            PermissionDetail::Workflow { name, .. } => vec![Self::Workflow(name.clone())],
            PermissionDetail::PostComment { .. } => vec![Self::PostComment],
            PermissionDetail::Browser { origin, .. } => vec![Self::Site(origin.clone())],
            PermissionDetail::BrowserScript { url, .. }
            | PermissionDetail::BrowserLeave { url } => vec![Self::Site(origin_of(url))],
            PermissionDetail::Setting { tool, .. } => vec![Self::Setting(tool.clone())],
            // 起動の許しは、同じ設定の間ずっと効く形で別に覚える（`mcp::AnsweredLaunch`・`lsp`）。
            PermissionDetail::McpServer { .. }
            | PermissionDetail::McpSetup { .. }
            | PermissionDetail::LanguageServer { .. }
            // いつも取り消せない操作。
            | PermissionDetail::BrowserUpload { .. } => Vec::new(),
        }
    }

    /// この許しで通る操作か。コマンドの種類は、部分に分けて調べた結果と [`PermissionEngine::allows_kinds`] で照らす。
    fn covers(&self, detail: &PermissionDetail) -> bool {
        match (self, detail) {
            (Self::Command(known), PermissionDetail::Command { command, .. }) => known == command,
            (
                Self::File(known),
                PermissionDetail::Write { path, .. }
                | PermissionDetail::Edit { path, .. }
                | PermissionDetail::ReadOutside { path, .. },
            ) => known == path,
            (Self::Terminal, PermissionDetail::Terminal { .. }) => true,
            (Self::Command(_) | Self::CommandKind(_) | Self::File(_) | Self::Terminal, _) => false,
            _ => Self::of(detail).contains(self),
        }
    }
}

#[derive(Default)]
pub(crate) struct PermissionEngine {
    /// このセッションで「今後は聞かない」とした物。
    session: std::collections::BTreeSet<Remembered>,
    /// 設定で「常に許可」にしたツール（`tool_id` の形）。セッションによらず通します。
    standing: std::collections::BTreeSet<String>,
    /// 設定で登録した、確認なしに書いてよい `.claude/` の下のフォルダ（`output_folders`）。
    output_folders: Vec<String>,
    /// 確認で許された、1 回だけ使える許可（中身と、許した時刻）。
    grants: Vec<(PermissionDetail, Instant)>,
    /// スキルの呼び出しに結んだ、1 回だけ使える許可（そのスキルの前処理でしか使わない）。
    skill_grants: Vec<(SkillCall, PermissionDetail, Instant)>,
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

    /// 設定の「常に許可」を差し替えます。
    pub(crate) fn set_standing(&mut self, tools: &std::collections::BTreeSet<String>) {
        self.standing = tools.clone();
    }

    /// 設定で登録した成果物の置き場を差し替えます。
    pub(crate) fn set_output_folders(&mut self, folders: &[String]) {
        self.output_folders = folders.to_vec();
    }

    pub(crate) fn output_folders(&self) -> &[String] {
        &self.output_folders
    }

    pub(crate) fn shared() -> SharedPermissions {
        Arc::new(Mutex::new(Self::new()))
    }

    /// 設定の「常に許可」で通すか。
    pub(crate) fn always_allows(&self, detail: &PermissionDetail) -> bool {
        tool_id(detail).is_some_and(|id| self.standing.contains(&id))
    }

    /// 「このセッションで許可」で通すか。取り消せない操作には使わないこと（先に表で見分ける）。
    pub(crate) fn allows_for_session(&self, detail: &PermissionDetail) -> bool {
        self.session.iter().any(|item| item.covers(detail))
    }

    /// 判定が必要だったコマンドの種類が、どれもこのセッションで許した物か。
    pub(crate) fn allows_kinds(&self, kinds: &std::collections::BTreeSet<String>) -> bool {
        !kinds.is_empty()
            && kinds.iter().all(|kind| {
                self.session
                    .contains(&Remembered::CommandKind(kind.clone()))
            })
    }

    /// 人が決めた許し（「常に許可」と「このセッションでは聞かない」）で通すか。
    #[cfg(test)]
    pub(crate) fn decide(&self, detail: &PermissionDetail) -> Decision {
        if self.always_allows(detail) || self.allows_for_session(detail) {
            Decision::Allow
        } else {
            Decision::Ask
        }
    }

    /// 「今後は聞かない」を選べる確認か。
    pub(crate) fn can_remember(detail: &PermissionDetail) -> bool {
        !Remembered::of(detail).is_empty()
    }

    /// このセッションで「今後は聞かない」とした物（種類と名前の順）。
    pub(crate) fn remembered(&self) -> Vec<Remembered> {
        self.session.iter().cloned().collect()
    }

    /// 「今後は聞かない」を取り消し、次からまた確認します。まだ使っていない 1 回だけの許しも、同じ操作の物は捨てます（残すと
    /// 次の 1 回が確認なしで通る）。
    pub(crate) fn forget(&mut self, item: &Remembered) {
        self.grants.retain(|(detail, _)| !item.covers(detail));
        self.skill_grants
            .retain(|(_, detail, _)| !item.covers(detail));
        self.session.remove(item);
    }

    /// 「許して、このセッションでは聞かない」を覚えます。
    pub(crate) fn remember(&mut self, detail: &PermissionDetail) {
        self.session.extend(Remembered::of(detail));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 断り続けた操作は判定に聞くのをやめ_ほかの操作が通れば_1_回だけ聞き直す() {
        let mut refusals = Refusals::default();
        let detail = command("docker build .");
        for _ in 0..2 {
            assert!(!refusals.refused(&detail));
            assert!(!refusals.stops(&detail));
        }
        assert!(refusals.refused(&detail));
        assert!(refusals.stops(&detail));
        assert!(!refusals.stops(&command("docker build x")));
        // コミットなどで理由が解けたかもしれない。
        refusals.passed(&command("git status"), false);
        assert!(refusals.stops(&detail));
        refusals.passed(&command("git commit -m x"), true);
        assert!(!refusals.stops(&detail));
        assert!(refusals.refused(&detail));
        assert!(refusals.stops(&detail));
        // 聞き直すのは 2 回まで。
        refusals.passed(&command("git commit -m y"), true);
        assert!(!refusals.stops(&detail));
        assert!(refusals.refused(&detail));
        refusals.passed(&command("git commit -m z"), true);
        assert!(refusals.stops(&detail));
        // 通った操作は数え直す（操作によらず続けて断った数は、判定が許したときに戻る）。
        refusals.allowed();
        refusals.passed(&detail, true);
        assert!(!refusals.refused(&detail));
    }

    #[test]
    fn 操作が違っても続けて断れば伝え_許したら数え直す() {
        let mut refusals = Refusals::default();
        for at in 0..5 {
            assert!(!refusals.refused(&command(&format!("x {at}"))));
        }
        // 安全な操作が通っただけでは数え直さない。
        refusals.passed(&command("ls"), false);
        assert!(refusals.refused(&command("y")));
        refusals.allowed();
        assert!(!refusals.refused(&command("z")));
    }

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
    fn 覚えたコマンドは同じ文か同じ種類だけ通し_取り消せない操作は覚えない() {
        let mut engine = PermissionEngine::new();
        // 種類が分かっていれば、同じ種類のコマンドに効く。
        let build = command("docker build . # 種類の試し");
        note_asked(&build, false, vec!["docker build".to_owned()]);
        engine.remember(&build);
        let kinds = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        assert!(engine.allows_kinds(&kinds(&["docker build"])));
        assert!(!engine.allows_kinds(&kinds(&["docker build", "docker run"])));
        assert!(!engine.allows_kinds(&kinds(&[])));
        let forced = command("git push --force # 種類の試し");
        note_asked(&forced, true, Vec::new());
        assert!(!PermissionEngine::can_remember(&forced));
        engine.remember(&forced);
        assert_eq!(engine.decide(&forced), Decision::Ask);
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
    fn 取り消せない操作か分からないファイルの変更は覚えられない() {
        // 出した確認の範囲を覚えていない（アプリを開き直した）。
        let mut engine = PermissionEngine::new();
        assert!(!PermissionEngine::can_remember(&edit()));
        assert!(!PermissionEngine::can_remember(&write()));
        engine.remember(&edit());
        engine.remember(&write());
        assert_eq!(engine.decide(&edit()), Decision::Ask);
        assert_eq!(engine.decide(&write()), Decision::Ask);
        // 作業フォルダの中の機微なファイルは、そのファイルだけ覚えられる。
        let env = PermissionDetail::Write {
            path: "範囲の試し/.env".to_owned(),
            content: "A=1".to_owned(),
            overwrites: true,
        };
        note_asked(&env, false, Vec::new());
        engine.remember(&env);
        assert_eq!(engine.decide(&env), Decision::Allow);
        assert_eq!(engine.decide(&write()), Decision::Ask);
    }

    #[test]
    fn 子エージェントの起動は同じモデルだけ覚える() {
        let mut engine = PermissionEngine::new();
        assert!(PermissionEngine::can_remember(&delegate()));
        engine.remember(&delegate());
        assert_eq!(engine.decide(&delegate()), Decision::Allow);
        let other = PermissionDetail::Delegate {
            provider: ProviderKind::Ollama,
            model: "other".to_owned(),
            task: "t".to_owned(),
        };
        assert_eq!(engine.decide(&other), Decision::Ask);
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
    fn 内蔵ブラウザの操作は同じサイトだけ覚え_ファイルの送信は覚えない() {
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
            assert_eq!(PermissionEngine::can_remember(detail), detail != &upload);
        }
        let mut session = PermissionEngine::new();
        session.remember(&open);
        session.remember(&upload);
        assert_eq!(session.decide(&script), Decision::Allow);
        assert_eq!(session.decide(&upload), Decision::Ask);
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
    fn 判定への文に入らない長さの物だけを長すぎるとみなす() {
        let limit = crate::master_ask::MAX_JUDGED_CHARS;
        assert!(command(&"x".repeat(limit + 1)).too_long());
        assert!(!command(&"x".repeat(limit / 2)).too_long());
        let write = PermissionDetail::Write {
            path: "x".to_owned(),
            content: "x".repeat(limit + 1),
            overwrites: false,
        };
        assert!(write.too_long());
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
