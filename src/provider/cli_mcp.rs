//! Claude Code CLI が自分で動かすツールを、tanacode-ex の確認を通して使うための決まり。当てるのは次の 2 つです。
//!
//! - 組み込みの読み書き・コマンドのツール（`builtin_tools`。いつも使わせる）。
//! - CLI の側に登録してある MCP サーバーのツール（`Connection::cli_mcp`。接続の設定で入れたときだけ）。
//!
//! 利用者が `claude mcp add` で足したサーバーや、claude.ai でつないだコネクタ（Slack など）は、CLI が自分でつなぎ、
//! ログインも CLI が持ちます。tanacode-ex はそのログインに触れません。
//!
//! どちらも CLI が動かすので、**動かす前に必ず** tanacode-ex の確認（Permission Engine）を通すよう、CLI の公開の仕組みを
//! 2 つ重ねます。
//!
//! 1. PreToolUse のフック（HTTP）。使わせる組み込みと、tanacode-ex のもの以外の MCP のツールはすべてここへ来て、
//!    答えるまで CLI は動かさない。
//!    答えを返せなければ（アプリが落ちた・断られた・送れない）、`onFailure: "block"` でツールが止まる。
//! 2. `permissions.ask` の組み込みの名前・`mcp__*` と `--permission-prompt-tool`。利用者の設定がフックを丸ごと切っていても
//!    （`disableAllHooks`）、許可の決まりや `bypassPermissions` で通していても、CLI はここで許可を聞く。
//!
//! だれが判定するかは 2 通りあります（`Allowed::auto`）。
//!
//! - auto モードで起こしたとき: フックは表で決まる物だけを決めます。安全な物には許可を返し、取り消せない操作には人の答えを
//!   返します。残りのうち CLI が必ず分類器にかける物だけを、何も決めずに返して任せます（`runtime::cli_judges`）。
//!   `permissions.ask` に当たる物は分類器に進まないので、ファイルのツールと、取り消せない操作に当たりうるコマンドと
//!   ツールの名前だけを渡します。フックが来なくても、これらは許可を聞くツールへ来ます。
//!   任せた物が許可を聞くツールへ来たら、tanacode-ex が判定し直します。
//!   次のときは、残りも tanacode-ex が判定します。フックの許可は分類器を飛ばすので、CLI を起こし直さずに切り替えられます。
//!   - フックの出来事の `permission_mode` が `auto` でない（モデルや管理の設定で使えない）。
//!   - 分類器が使えなかったばかりの接続（[`NO_CLASSIFIER`]）。
//!   - リポジトリの設定に、そのツールの許可の決まりがある（[`repository_allows`]）。
//!
//!   動いている間に設定が変わってフックが来なくなるのは、ConfigChange のフックで止めます。
//! - ほか（設定でフックが切られているときなど）: `--permission-mode default` で起こし、全部を tanacode-ex が判定します。
//!
//! 組み込みのツールは、動かし終えた知らせ（PostToolUse・PostToolUseFailure のフック）も受けて、画面の行・差分・書いた
//! あとの診断を、このアプリのツールと同じに出します。フックが来なければ、CLI の出力の結果で行を閉じます。
//!
//! 作業フォルダの `.mcp.json` のサーバーは、CLI には起こさせません（`disabledMcpjsonServers`）。`-p` の CLI は、取ってきた
//! リポジトリに書いてあるコマンドを聞かずに起こすためで、こちらは tanacode-ex の MCP（起動の前に確認する）が使います。
//!
//! 2026-12-24 に Claude Code 2.1.358 で確認しました（`docs/architecture.md` の「Claude Code CLI の Provider」）。

use super::{builtin_tools, mcp_server::SERVER_NAME};
use crate::{runtime::ToolCall, tools::ToolResult};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
    sync::{
        LazyLock, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

/// 許可を聞くツールの名前（`--permission-prompt-tool`）。CLI だけが使い、モデルには見せない（CLI が一覧から外す）。
pub(super) const PROMPT_TOOL: &str = "approve_cli_mcp_tool";
/// 許していないツールを聞かれたときに返す文。
pub(super) const NOT_OFFERED: &str = "This tool is not offered in tanacode-ex.";
/// 人の答えを待つ間、CLI がフックを打ち切らないようにする時間（秒）。
const HOOK_TIMEOUT_SECS: u64 = super::claude_code::TOOL_TIMEOUT_MS / 1000;

/// CLI の側の MCP サーバーのツール（CLI がモデルに見せる名前 `mcp__<サーバー>__<ツール>` を分けた物）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CliMcpCall {
    /// 確認のカードに出す CLI の名前。
    client: &'static str,
    pub server: String,
    pub tool: String,
}

impl CliMcpCall {
    fn of(name: &str) -> Option<Self> {
        let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
        (!server.is_empty() && !tool.is_empty()).then(|| Self {
            client: "Claude Code",
            server: server.to_owned(),
            tool: tool.to_owned(),
        })
    }

    /// Antigravity CLI が確認を求めてきた、読み書きとコマンド以外のツール。
    pub(super) fn antigravity(tool: &str) -> Self {
        Self {
            client: "Antigravity",
            server: "CLI".to_owned(),
            tool: tool.to_owned(),
        }
    }

    /// 確認のカードと、許した操作の控えに使うサーバーの名前。tanacode-ex の MCP に同じ名前のサーバーがあっても、
    /// 許した操作を取り違えないように分ける。
    pub(crate) fn server_label(&self) -> String {
        format!("{} {}", self.client, self.server)
    }
}

/// tanacode-ex が渡したツール以外の、MCP のツールの名前か（CLI の側のサーバーの物）。
pub(super) fn is_cli_tool(name: &str) -> bool {
    CliMcpCall::of(name).is_some_and(|call| call.server != SERVER_NAME)
}

/// CLI が確認を求めてきた、ツールの呼び出し。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Call {
    /// 呼び出しの ID（モデルが付けた物。フックと許可を聞くツールで同じ）。
    pub id: String,
    name: String,
    input: Value,
    pub target: Target,
}

/// 確認する相手。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    /// CLI の側の MCP サーバーのツール。
    Mcp(CliMcpCall),
    /// CLI の組み込みのツール。このアプリのツールに読み替えた呼び出しと、CLI がこの会話の長い結果を置くフォルダ。
    Builtin(ToolCall, Option<PathBuf>),
}

/// CLI が聞いてきた中身。
#[derive(Debug, PartialEq)]
pub(super) enum Asked {
    /// tanacode-ex が渡したツール（確認は、呼び出しを受けたときに Runtime がする）。
    Ours,
    /// CLI が自分で動かすツール（組み込みと、CLI の側の MCP サーバーの物）。
    Call(Box<Call>),
    /// どちらでもない（使わせていない・ID が無い）。通さない。
    Unknown,
}

/// CLI が自分で動かしてよいツール（起動のときに決めた物）。
#[derive(Clone, Debug, Default)]
pub(super) struct Allowed {
    /// 使わせる組み込みのツールの名前。
    pub builtin: Vec<&'static str>,
    /// CLI の側の MCP サーバーのツールも使わせるか。
    pub mcp: bool,
    pub workspace: PathBuf,
    /// 接続に決めた Claude Code の設定のフォルダ。
    pub config_dir: Option<PathBuf>,
    /// auto モードで起こすときの接続の ID（分類器が使えるかを接続ごとに覚える）。
    pub auto: Option<String>,
}

/// 分類器を使えなかった接続を、しばらく任せずにおく間。
#[derive(Clone, Copy)]
struct Pause {
    until: Instant,
    length: Duration,
}

/// auto モードの分類器を使えなかった接続。時間切れなら次に任せれば動くので、間を空けて任せ直します。続けて使えなければ
/// 間を倍に延ばします。
static NO_CLASSIFIER: LazyLock<Mutex<HashMap<String, Pause>>> = LazyLock::new(Mutex::default);
const FIRST_PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(60 * 60);

/// 分類器が答えを出せなかったときに、CLI が PermissionDenied のフックの `reason` に書く文。使えないか時間切れの物
/// （Claude Code 2.1.356 で確認）と、答えを読めなかった物（公式の文書）。
const NO_VERDICT: [&str; 2] = ["Classifier unavailable", "could not evaluate"];

/// フックが来ないままツールが動いた接続と作業フォルダ。アプリの間は auto モードで起こさない。
static MISSED_HOOKS: LazyLock<Mutex<BTreeSet<(String, PathBuf)>>> = LazyLock::new(Mutex::default);

/// auto モードで起こす CLI のいちばん古いバージョン。これより古いと、サーバー側の分類器を使えない（公式の文書）。
/// フックの `onFailure` は 2.1.295 から使える。
const OLDEST_AUTO: [u64; 3] = [2, 1, 345];

/// `claude --version` の文から、auto モードで起こせるバージョンか。読めなければ偽。
pub(super) fn knows_auto(version: &str) -> bool {
    let numbers: Vec<u64> = version
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect();
    numbers.len() == OLDEST_AUTO.len() && numbers.as_slice() >= OLDEST_AUTO.as_slice()
}

/// auto モードの名前（`--permission-mode` とフックの出来事の `permission_mode`）。
pub(super) const AUTO_MODE: &str = "auto";

/// auto モードで起こしてよいか。読めない設定か、フックを切る設定があれば偽です。フックが来ないと、取り消せない操作を
/// 分類器より先に見られません。
///
/// 中身を読む道の無い管理の設定（MDM）があるときも偽にします。サーバーから配られる設定は、CLI の控えを読みます。
pub(super) fn may_use_auto(workspace: &Path, config_dir: Option<&Path>) -> bool {
    let roots = crate::claude_settings::Roots::system();
    let user = config_dir.map_or_else(|| roots.user_dir(""), |dir| Some(dir.to_path_buf()));
    let hooks_on = |path: &Path| {
        settings_in(path).is_some_and(|settings| {
            ["disableAllHooks", "allowManagedHooksOnly"]
                .iter()
                .all(|key| !turned_on(&settings, key))
        })
    };
    let served = user.as_ref().map(|dir| dir.join("remote-settings.json"));
    crate::claude_settings::local_folders(workspace).complete
        && !(roots.managed.is_some() && has_device_policy())
        && served.is_none_or(|path| path.symlink_metadata().is_err() || hooks_on(&path))
        && crate::claude_settings::loaded_files(
            workspace,
            user.as_deref(),
            roots.managed.as_deref(),
        )
        .iter()
        .all(|file| hooks_on(&file.path))
}

fn settings_in(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `key` がどこかで真か（サーバーから配られる設定の控えは、包み方が公開の文書に無い）。
fn turned_on(settings: &Value, key: &str) -> bool {
    match settings {
        Value::Object(map) => map
            .iter()
            .any(|(name, value)| (name == key && *value == json!(true)) || turned_on(value, key)),
        _ => false,
    }
}

/// MDM の管理の設定があるか（端末とユーザーごとの物）。
fn has_device_policy() -> bool {
    const FOLDER: &str = "/Library/Managed Preferences";
    const FILE: &str = "com.anthropic.claudecode.plist";
    let folder = Path::new(FOLDER);
    folder.join(FILE).exists()
        || std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| entry.path().join(FILE).exists())
}

/// リポジトリの設定が、このツールの許可の決まりか分類器への指示を持つか。許可の決まりに当たる物は分類器を通らずに動きます
/// （Claude Code 2.1.356 で確認）。git で管理していない `settings.local.json` は、本人の選択として扱います。
pub(super) fn repository_allows(workspace: &Path, tool: &str) -> bool {
    let places = crate::claude_settings::local_folders(workspace);
    let allows = |path: &Path| {
        path.symlink_metadata().is_ok()
            && settings_in(path).is_none_or(|settings| {
                let rules = settings["permissions"]["allow"].as_array();
                !settings["autoMode"].is_null()
                    || rules
                        .into_iter()
                        .flatten()
                        .any(|rule| rule.as_str().is_none_or(|rule| rule_covers(rule, tool)))
            })
    };
    !places.complete
        || allows(&workspace.join(".claude/settings.json"))
        || places
            .folders
            .iter()
            .any(|folder| allows(&folder.join(LOCAL_SETTINGS)) && !is_personal(folder))
}

const LOCAL_SETTINGS: &str = ".claude/settings.local.json";

/// 許可の決まり（`Bash(ls:*)`・`mcp__slack`・`mcp__*`）が、ツール `tool` の物か。
fn rule_covers(rule: &str, tool: &str) -> bool {
    let name = rule.split('(').next().unwrap_or_default().trim();
    match name.split_once('*') {
        Some((start, _)) => tool.starts_with(start),
        None => name == tool || (name.starts_with("mcp__") && tool.starts_with(name)),
    }
}

/// フォルダ `folder` の `settings.local.json` が、git で管理していない本人の物か。git が「管理していないファイル」として
/// このパスだけを挙げたときに限り真で、ほかはどれも偽です（リポジトリの物とみなす）。管理している物・サブモジュールや別の
/// リポジトリの中の物・git で確かめられない物は、挙がらないか別の形で挙がります。
///
/// 途中がシンボリックリンクなら、git の挙げるパスと CLI の読むファイルが違うので偽にします。大文字と小文字だけが違う名前は
/// 同じ物として比べます（macOS のファイルシステムは区別しない）。
fn is_personal(folder: &Path) -> bool {
    let confirmed = || {
        let folder = std::fs::canonicalize(folder).ok()?;
        let path = folder.join(LOCAL_SETTINGS);
        let real = std::fs::canonicalize(&path).ok()?;
        let (path, real) = (path.to_str()?, real.to_str()?);
        if !path.eq_ignore_ascii_case(real) {
            return None;
        }
        let top = folder
            .ancestors()
            .find(|folder| folder.join(".git").symlink_metadata().is_ok())?;
        let inside = folder.strip_prefix(top).ok()?.join(LOCAL_SETTINGS);
        // 濁点などの文字は、git とファイルシステムで表し方が違うことがある。
        let inside = inside.to_str().filter(|path| path.is_ascii())?;
        let spec = format!(":(top,icase,literal){inside}");
        let args = ["ls-files", "-z", "-t", "--cached", "--others", "--", &spec];
        let listed = crate::git::read(top, &args).ok()?;
        // 管理していないファイルは `? パス` の形で出る。
        let only = listed.strip_suffix('\0')?.strip_prefix("? ")?;
        Some(only.eq_ignore_ascii_case(inside))
    };
    confirmed() == Some(true)
}

/// この接続と作業フォルダで、フックが来ないままツールが動いたことがあるか。
pub(super) fn missed_hooks(connection: &str, workspace: &Path) -> bool {
    lock(&MISSED_HOOKS).contains(&(connection.to_owned(), workspace.to_path_buf()))
}

impl Allowed {
    /// 使わせる組み込みのツールの呼び出しなら、このアプリのツールに読み替えます。
    pub(super) fn builtin_call(&self, id: &str, name: &str, input: &Value) -> Option<ToolCall> {
        self.translated((id, name, input), None)
    }

    fn translated(&self, call: (&str, &str, &Value), cwd: Option<&Path>) -> Option<ToolCall> {
        self.builtin
            .contains(&call.1)
            .then(|| builtin_tools::claude_call(call, cwd, &self.workspace))?
    }

    fn asked(&self, (name, input, id): (&Value, &Value, &Value), event: &Value) -> Asked {
        let (Some(name), id) = (name.as_str(), id.as_str().unwrap_or_default()) else {
            return Asked::Unknown;
        };
        let target = match CliMcpCall::of(name) {
            Some(target) if target.server == SERVER_NAME => return Asked::Ours,
            Some(target) if self.mcp => Target::Mcp(target),
            Some(_) => return Asked::Unknown,
            None => {
                let cwd = event["cwd"].as_str().map(Path::new);
                match self.translated((id, name, input), cwd) {
                    Some(call) => Target::Builtin(call, own_outputs(event)),
                    None => return Asked::Unknown,
                }
            }
        };
        if id.is_empty() {
            return Asked::Unknown;
        }
        Asked::Call(Box::new(Call {
            id: id.to_owned(),
            name: name.to_owned(),
            input: input.clone(),
            target,
        }))
    }

    /// PreToolUse のフックの入力から。
    pub(super) fn of_hook(&self, event: &Value) -> Asked {
        let call = (
            &event["tool_name"],
            &event["tool_input"],
            &event["tool_use_id"],
        );
        self.asked(call, event)
    }

    /// 許可を聞くツールの引数から。
    pub(super) fn of_prompt(&self, arguments: &Value) -> Asked {
        let call = (
            &arguments["tool_name"],
            &arguments["input"],
            &arguments["tool_use_id"],
        );
        self.asked(call, &Value::Null)
    }
}

/// CLI が、この会話の長い結果を書き出すフォルダ（会話ログ `<ID>.jsonl` の隣の `<ID>/tool-results`）。
fn own_outputs(event: &Value) -> Option<PathBuf> {
    let log = event["transcript_path"].as_str().map(Path::new)?;
    (log.extension()? == "jsonl").then(|| log.with_extension("").join(OUTPUTS))
}

/// CLI が会話ごとに、長い結果を書き出すフォルダの名前。
const OUTPUTS: &str = "tool-results";
/// CLI が長い結果の代わりに置く文の始まり。
const SAVED: &str = "<persisted-output>\n";
/// 同じく、MCP のツールの結果のとき。
const SAVED_MCP: &str = "Error: result (";

/// CLI が結果を書き出したファイル `file` の置き場。`projects/<作業フォルダ>/<会話の ID>/tool-results` の形でなければ `None`。
fn outputs_of(file: &Path) -> Option<PathBuf> {
    let folder = file.parent()?;
    let session = folder.parent()?;
    let shaped = file.is_absolute()
        && file
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
        && folder.file_name()? == OUTPUTS
        && uuid::Uuid::parse_str(session.file_name()?.to_str()?).is_ok()
        && session.parent()?.parent()?.file_name()? == "projects";
    shaped.then(|| folder.to_path_buf())
}

impl Call {
    /// Runtime に確認を頼む形（実行はしない。`ToolRequest::by_cli`）。
    pub(super) fn tool_call(&self) -> ToolCall {
        match &self.target {
            Target::Builtin(call, _) => call.clone(),
            Target::Mcp(_) => ToolCall {
                id: self.id.clone(),
                name: self.name.clone(),
                arguments: self.input.clone(),
                metadata: None,
            },
        }
    }
}

/// 呼び出しの答え。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Answer {
    Allowed,
    /// 何も決めず、CLI の auto モードの分類器に任せた。
    Left,
    Denied(String),
}

impl Answer {
    /// Runtime の答えと CLI に任せた印から。
    pub(super) fn of(answer: Result<(), String>, judging: &crate::runtime::Judging) -> Self {
        match answer {
            Err(reason) => Self::Denied(reason),
            Ok(()) if judging.is_left() => Self::Left,
            Ok(()) => Self::Allowed,
        }
    }
}

/// 呼び出しごとの答えの控え。同じ呼び出しをフックと許可を聞くツールの両方で聞かれるので、2 回は確認しない。
pub(super) struct Approvals {
    pub allowed: Allowed,
    kept: Mutex<Kept>,
    running: Mutex<HashMap<String, Running>>,
    /// この CLI が長い結果を書き出したと分かったフォルダ。会話ログを残さない CLI（子エージェント）では、フックの出来事の
    /// `session_id`・`transcript_path` と違う ID のフォルダになる（Claude Code 2.1.358 を偽の API につないで確認）。
    outputs: Mutex<BTreeSet<PathBuf>>,
    /// tanacode-ex のツールが、CLI の [`SAVED`]・[`SAVED_MCP`] と同じ始まりの結果を返した。
    mimicked: AtomicBool,
}

/// 聞かれた呼び出しの控え。
#[derive(Default)]
struct Kept {
    calls: HashMap<String, Known>,
    /// 控えた数（新しい物ほど大きい）。
    count: u64,
}

/// 聞かれた中身と答え。
struct Known {
    call: Call,
    answer: Answer,
    at: u64,
    /// 結果が出たか、断ったので、もう見ない。
    settled: bool,
    /// 分類器に任せた操作。動いたら Runtime に知らせる。
    left: Option<crate::runtime::LeftToCli>,
}

/// 通して、CLI が動かしている組み込みのツール。
pub(super) struct Running {
    /// 動かし終えた結果を Runtime に渡す口。
    pub finished: oneshot::Sender<ToolResult>,
    /// Runtime からの、モデルへの添え書き。
    pub notes: oneshot::Receiver<ToolResult>,
}

impl Running {
    /// 動かし終えた結果を渡し、モデルへの添え書きを待ちます（無ければ `None`）。結果は、待つ前にここで渡し終える（すぐに
    /// ターンが終わって待つのをやめても、画面の行に結果と差分が出るように）。
    pub(super) fn finish(self, result: ToolResult) -> impl Future<Output = Option<String>> + Send {
        let Self { finished, notes } = self;
        let sent = finished.send(result).is_ok();
        async move {
            let notes = notes.await.ok().filter(|_| sent)?.content;
            (!notes.trim().is_empty()).then_some(notes)
        }
    }
}

/// フックの答えの添え書き（`additionalContext`）の長さの上限（UTF-16 の長さ）。超えると、CLI は全文をファイルに置き、モデルには
/// 頭の 2 KB だけを渡す（Claude Code 2.1.358 を偽の API につないで確かめた）。
pub(super) const MAX_NOTE: usize = 10_000;

/// 動かし終えた知らせのフックの答えを CLI が受け取ったなら、その添え書き。止めて受け取らなかったときは
/// `outcome` が `cancelled` になる。
pub(super) fn accepted_note(event: &Value) -> Option<String> {
    let after_tool = matches!(
        event["hook_event"].as_str(),
        Some("PostToolUse" | "PostToolUseFailure")
    );
    if event["subtype"] != "hook_response" || !after_tool || event["outcome"] != "success" {
        return None;
    }
    let answer: Value = serde_json::from_str(event["output"].as_str()?).ok()?;
    let note = answer["hookSpecificOutput"]["additionalContext"].as_str()?;
    Some(note.to_owned())
}

/// 控えておく答えの数。超えたら、結果の出た物を古い順に消す。動いている呼び出しの分を消すと、フックが来ないまま動いたと
/// 見間違える。
const MAX_KEPT: usize = 1000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Approvals {
    pub(super) fn new(allowed: Allowed) -> Self {
        Self {
            allowed,
            kept: Mutex::default(),
            running: Mutex::default(),
            outputs: Mutex::default(),
            mimicked: AtomicBool::new(false),
        }
    }

    /// この CLI が長い結果を書き出すフォルダ。`event` はフックの出来事から割り出した物（[`own_outputs`]）。
    pub(super) fn outputs(&self, event: Option<PathBuf>) -> Vec<PathBuf> {
        let mut folders = lock(&self.outputs).clone();
        folders.extend(event);
        folders.into_iter().collect()
    }

    /// tanacode-ex のツールの結果 `text` を CLI に渡す。CLI が書く文と同じ始まりなら、以後は見分けられない。
    pub(super) fn returned(&self, text: &str) {
        if [SAVED, SAVED_MCP]
            .iter()
            .any(|start| text.starts_with(start))
        {
            self.mimicked.store(true, Ordering::Relaxed);
        }
    }

    /// CLI の出力に出た、呼び出し `id` の結果の文から、書き出した先を覚える。`builtin` は CLI の組み込みのツールか。
    ///
    /// ツールの出力がこの文をまねて、ほかの会話のフォルダを指すことがある。組み込みのツールは、ファイルの名前が呼び出しの
    /// ID の物だけを信じる（コマンドは自分の ID を知らない）。tanacode-ex のツールは、まねた結果を返していないときだけ
    /// 信じる。CLI の側の MCP サーバーの結果は、中身を確かめられないので呼び出し側が渡さない。
    pub(super) fn saved(&self, id: &str, text: &str, builtin: bool) {
        let first = |text: &str| text.lines().next().unwrap_or_default().to_owned();
        let file = if let Some(rest) = text.strip_prefix(SAVED) {
            first(rest)
                .split_once(" saved to: ")
                .map(|(_, path)| PathBuf::from(path))
                .filter(|path| path.file_stem().is_some_and(|name| name == id))
        } else if text.starts_with(SAVED_MCP) && !builtin {
            first(text)
                .split_once(" Output has been saved to ")
                .and_then(|(_, path)| path.strip_suffix('.'))
                .map(PathBuf::from)
        } else {
            None
        };
        if let Some(folder) = file.as_deref().and_then(outputs_of)
            && (builtin || !self.mimicked.load(Ordering::Relaxed))
        {
            lock(&self.outputs).insert(folder);
        }
    }

    /// 同じ呼び出しに、もう出ている答え。ID が同じでも、ツールか中身が違えば使わない（ほかのフックが引数を
    /// 書き換えたときなど。書き換えたあとの中身で聞き直す）。
    pub(super) fn answer(&self, call: &Call) -> Option<Answer> {
        let kept = lock(&self.kept);
        let known = kept.calls.get(&call.id)?;
        (known.call.name == call.name && known.call.input == call.input)
            .then(|| known.answer.clone())
    }

    pub(super) fn keep(&self, call: Call, answer: Answer) {
        let mut kept = lock(&self.kept);
        if kept.calls.len() >= MAX_KEPT {
            let oldest = kept
                .calls
                .iter()
                .filter(|(_, known)| known.settled)
                .min_by_key(|(_, known)| known.at)
                .map(|(id, _)| id.clone());
            if let Some(oldest) = oldest {
                kept.calls.remove(&oldest);
            }
        }
        kept.count += 1;
        let known = Known {
            settled: matches!(answer, Answer::Denied(_)),
            at: kept.count,
            answer,
            call,
            left: None,
        };
        kept.calls.insert(known.call.id.clone(), known);
    }

    /// 任せた呼び出し `id` が動いたときに知らせる先を控えます。
    pub(super) fn left(&self, id: &str, left: crate::runtime::LeftToCli) {
        if let Some(known) = lock(&self.kept).calls.get_mut(id) {
            known.left = Some(left);
        }
    }

    /// CLI の出力に、この ID の呼び出しの結果が出た。
    pub(super) fn settle(&self, id: &str) {
        if let Some(known) = lock(&self.kept).calls.get_mut(id) {
            known.settled = true;
        }
    }

    /// この ID の呼び出しを通したか。
    pub(super) fn passed(&self, id: &str) -> bool {
        lock(&self.kept)
            .calls
            .get(id)
            .is_some_and(|known| !matches!(known.answer, Answer::Denied(_)))
    }

    /// 任せた呼び出しが動いた。Runtime に知らせ、分類器が答えたので、前に使えなかった記録を消します。休んでいる間は消しません（止まった
    /// 呼び出しのやり直しを tanacode-ex が判定するため）。
    fn cleared(&self, id: &str) {
        let (left, waiting) = match lock(&self.kept).calls.get_mut(id) {
            Some(known) if known.answer == Answer::Left => (true, known.left.take()),
            _ => (false, None),
        };
        if let Some(waiting) = waiting {
            waiting.ran();
        }
        if let Some(connection) = self.allowed.auto.as_ref().filter(|_| left) {
            let mut pauses = lock(&NO_CLASSIFIER);
            if pauses
                .get(connection)
                .is_some_and(|pause| pause.until <= Instant::now())
            {
                pauses.remove(connection);
            }
        }
    }

    /// `event` のフックの呼び出しを CLI の分類器に任せてよいか。
    pub(super) fn may_leave(&self, event: &Value) -> bool {
        let tool = event["tool_name"].as_str().unwrap_or_default();
        event["permission_mode"] == AUTO_MODE
            && self.allowed.auto.as_ref().is_some_and(|connection| {
                lock(&NO_CLASSIFIER)
                    .get(connection)
                    .is_none_or(|pause| pause.until <= Instant::now())
            })
            && !repository_allows(&self.allowed.workspace, tool)
    }

    /// auto モードが動かさなかった知らせ（PermissionDenied のフック）への答え。分類器が答えを出せなかったのなら、しばらく
    /// tanacode-ex が判定することにし、モデルにやり直してよいと伝えます。画面の行は CLI の出力の結果で閉じます。
    pub(super) fn not_cleared(&self, event: &Value) -> Value {
        let Some(connection) = &self.allowed.auto else {
            return json!({});
        };
        let reason = event["reason"].as_str().unwrap_or_default();
        let mut pauses = lock(&NO_CLASSIFIER);
        if !NO_VERDICT.iter().any(|text| reason.contains(text)) {
            // 分類器が答えを出した。
            pauses.remove(connection);
            return json!({});
        }
        let now = Instant::now();
        let length = match pauses.get(connection) {
            // 並んだ呼び出しがまとめて止まったときは 1 回と数える。
            Some(pause) if pause.until > now => pause.length,
            // 前に使えなかったのがずっと前なら、続いているとはみなさない。
            Some(pause) if now.duration_since(pause.until) > LONGEST_PAUSE => FIRST_PAUSE,
            Some(pause) => (pause.length * 2).min(LONGEST_PAUSE),
            None => FIRST_PAUSE,
        };
        let until = now + length;
        pauses.insert(connection.clone(), Pause { until, length });
        json!({ "hookSpecificOutput": { "hookEventName": "PermissionDenied", "retry": true } })
    }

    /// 動いている間に設定が変わった知らせ（ConfigChange のフック）への答え。フックが来なくなる変更は、この CLI には
    /// 当てさせません。次の依頼からは、変わった設定で起こし直します。
    pub(super) fn config_changed(&self) -> Value {
        if may_use_auto(&self.allowed.workspace, self.allowed.config_dir.as_deref()) {
            json!({})
        } else {
            json!({ "decision": "block", "reason": CONFIG_KEPT })
        }
    }

    /// フックが来ないままツールが動いた。次の起動から auto モードを使いません。
    pub(super) fn missed(&self) {
        if let Some(connection) = &self.allowed.auto {
            lock(&MISSED_HOOKS).insert((connection.clone(), self.allowed.workspace.clone()));
        }
    }

    /// 通した組み込みのツールを、動かし終えるまで控えます。
    pub(super) fn run(&self, id: &str, running: Running) {
        lock(&self.running).insert(id.to_owned(), running);
    }

    /// 動かし終えた知らせ（PostToolUse・PostToolUseFailure のフック）を Runtime に渡し、フックの答えを返します。
    pub(super) async fn finished(&self, event: &Value) -> Value {
        let id = event["tool_use_id"].as_str().unwrap_or_default();
        self.cleared(id);
        // コマンドの長い出力を書き出したファイル（CLI が決める欄で、コマンドの出力では変わらない）。
        if event["tool_name"] == "Bash"
            && let Some(file) = event["tool_response"]["persistedOutputPath"].as_str()
            && let Some(folder) = outputs_of(Path::new(file))
        {
            lock(&self.outputs).insert(folder);
        }
        let running = lock(&self.running).remove(id);
        let result = match event["error"].as_str() {
            Some(error) => ToolResult::error(error),
            None => ToolResult::ok(builtin_tools::claude_output(&event["tool_response"])),
        };
        let notes = match running {
            Some(running) => running.finish(result).await,
            None => None,
        };
        match notes {
            Some(notes) => json!({ "hookSpecificOutput": {
                "hookEventName": event["hook_event_name"],
                "additionalContext": notes,
            } }),
            None => json!({}),
        }
    }

    /// CLI の出力に結果が出たのに、動かし終えた知らせが来ていない（フックが切られている・動かす前に断られた）なら、その
    /// 結果を渡します。添え書きは、モデルに伝える道が無いので使いません。
    pub(super) fn closed(&self, id: &str, content: &str, is_error: bool) {
        if let Some(running) = lock(&self.running).remove(id) {
            let result = if is_error {
                ToolResult::error(content)
            } else {
                ToolResult::ok(content)
            };
            let _ = running.finished.send(result);
        }
    }

    /// ターンが終わったので、結果の来なかった呼び出しを手放します。
    pub(super) fn end_turn(&self) {
        lock(&self.running).clear();
        for known in lock(&self.kept).calls.values_mut() {
            known.settled = true;
        }
    }
}

/// 設定の変更を当てさせないときの理由。
const CONFIG_KEPT: &str =
    "tanacode-ex の確認が届かなくなる設定のため、次の依頼で CLI を起動し直すまで反映しません。";

/// PreToolUse のフックの答え。
pub(super) fn hook_answer(answer: &Answer) -> Value {
    let mut output = json!({ "hookEventName": "PreToolUse" });
    match answer {
        Answer::Allowed => output["permissionDecision"] = json!("allow"),
        // 何も決めなければ、CLI がふだんの順で決める（auto モードなら分類器）。
        Answer::Left => return json!({}),
        Answer::Denied(reason) => {
            output["permissionDecision"] = json!("deny");
            output["permissionDecisionReason"] = json!(reason);
        }
    }
    json!({ "hookSpecificOutput": output })
}

/// 自分のフックの答え（[`hook_answer`]・[`Approvals::finished`]）の形の文か（CLI がフックの結果として知らせてくる物を
/// 見分ける）。
pub(super) fn is_hook_answer(output: &str) -> bool {
    let Ok(Value::Object(answer)) = serde_json::from_str::<Value>(output) else {
        return false;
    };
    if answer.is_empty() || answer.get("reason") == Some(&json!(CONFIG_KEPT)) {
        return true;
    }
    let known = [
        "hookEventName",
        "permissionDecision",
        "permissionDecisionReason",
        "additionalContext",
        "retry",
    ];
    answer.len() == 1
        && answer
            .get("hookSpecificOutput")
            .and_then(Value::as_object)
            .is_some_and(|output| output.keys().all(|key| known.contains(&key.as_str())))
}

/// 許可を聞くツールの答え（CLI は、結果の文を JSON として読む）。
pub(super) fn prompt_answer(answer: &Answer, input: Value) -> String {
    match answer {
        Answer::Allowed => json!({ "behavior": "allow", "updatedInput": input }),
        // ここで聞かれた物は tanacode-ex が決めるので、任せたままの答えは来ない。来ても通さない。
        Answer::Left => json!({ "behavior": "deny", "message": NOT_OFFERED }),
        Answer::Denied(reason) => json!({ "behavior": "deny", "message": reason }),
    }
    .to_string()
}

/// 許可を聞くツールの定義。
pub(super) fn prompt_tool() -> Value {
    json!({
        "name": PROMPT_TOOL,
        "description": "Used by the Claude Code CLI to ask tanacode-ex for permission. Do not call this tool.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "tool_name": { "type": "string" },
                "input": { "type": "object" },
                "tool_use_id": { "type": "string" },
            },
            "required": ["tool_name", "input"],
        },
    })
}

/// CLI に渡す設定（`--settings`）に、確認の決まりを足します。`servers` は起こさせない `.mcp.json` のサーバーの名前。
/// 利用者の設定の同じ欄は、CLI が両方を合わせて使う（許可を聞く決まりも、起こさない名前も、利用者の設定では消せない）。
/// `disableAllHooks` は書かない（利用者が切ったフックを、こちらから入れ直さない。そのときは 2 の道だけで止まる）。
pub(super) fn add_settings(
    settings: &mut Value,
    (hook_url, token): (&str, &str),
    allowed: &Allowed,
    servers: &BTreeSet<String>,
) {
    let hook = |matcher: &str| {
        json!([{
            "matcher": matcher,
            "hooks": [{
                "type": "http",
                "url": hook_url,
                "timeout": HOOK_TIMEOUT_SECS,
                "onFailure": "block",
                "headers": { "Authorization": format!("Bearer {token}") },
            }],
        }])
    };
    let builtin = format!("^({})$", allowed.builtin.join("|"));
    let mcp = format!("^mcp__(?!{SERVER_NAME}__)");
    let (matcher, asks) = match (allowed.builtin.is_empty(), allowed.mcp) {
        (false, true) => (format!("{builtin}|{mcp}"), true),
        (true, _) => (mcp, true),
        (false, false) => (builtin.clone(), false),
    };
    let mut ask = allowed.builtin.clone();
    if asks {
        ask.push("mcp__*");
        settings["disabledMcpjsonServers"] = json!(servers);
    }
    settings["hooks"] = json!({ "PreToolUse": hook(&matcher) });
    let ask: Vec<String> = if allowed.auto.is_some() {
        settings["hooks"]["PermissionDenied"] = hook(&matcher);
        settings["hooks"]["ConfigChange"] = hook(".*");
        auto_asks(&ask)
    } else {
        ask.into_iter().map(str::to_owned).collect()
    };
    settings["permissions"] = json!({ "ask": ask });
    if !allowed.builtin.is_empty() {
        for event in ["PostToolUse", "PostToolUseFailure"] {
            settings["hooks"][event] = hook(&builtin);
        }
        settings["env"] = Value::Object(
            BUILTIN_ENV
                .into_iter()
                .map(|(name, value)| (name.to_owned(), json!(value)))
                .collect(),
        );
    }
}

/// auto モードで渡す、聞く決まり。当たる物は分類器に進まないので、分類器に任せないファイルのツールと、取り消せない操作に
/// 当たりうる物だけにします。フックが来ない呼び出しも、これらは許可を聞くツールへ来ます。
fn auto_asks(tools: &[&str]) -> Vec<String> {
    let mut asks: Vec<String> = Vec::new();
    for tool in tools {
        match *tool {
            "Bash" => asks.extend(
                crate::command_policy::irreversible_patterns()
                    .iter()
                    .map(|pattern| format!("Bash({pattern})")),
            ),
            "mcp__*" => {
                for word in crate::irreversible::tool_words() {
                    let (first, rest) = word.split_at(1);
                    asks.push(format!("mcp__*{word}*"));
                    asks.push(format!("mcp__*{}{rest}*", first.to_uppercase()));
                }
            }
            tool => asks.push(tool.to_owned()),
        }
    }
    asks
}

/// 組み込みのツールを使わせるときに、CLI にいつも渡す環境変数（利用者の設定の `env` より強いよう、設定にも書く）。
/// - コマンドの裏の実行を切る。裏の作業は、画面の一覧に出し、終わったら起こせる、このアプリの口で動かす。
/// - コマンドごとに作業フォルダへ戻す。確認で見る場所と、動く場所を同じにする。
pub(super) const BUILTIN_ENV: [(&str, &str); 2] = [
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
    ("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR", "1"),
];

/// 作業フォルダと、その上のフォルダの `.mcp.json` に書いてあるサーバーの名前（CLI は上のフォルダの物も読む）。
/// 読めないファイルは飛ばす（CLI も使えない）。
pub(super) fn project_servers(workspace: &Path) -> BTreeSet<String> {
    // リンクをたどった先の上のフォルダも見る（CLI がどちらの形で上へたどるかによらず、取りこぼさない）。
    let real = std::fs::canonicalize(workspace).ok();
    std::iter::once(workspace)
        .chain(real.as_deref())
        .flat_map(Path::ancestors)
        .filter_map(|dir| std::fs::read(dir.join(".mcp.json")).ok())
        .filter_map(|bytes| {
            let text = String::from_utf8(bytes).ok()?;
            serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()
        })
        .flat_map(|config| {
            let servers = config["mcpServers"].as_object().cloned();
            servers
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed() -> Allowed {
        Allowed {
            builtin: vec!["Read", "Bash"],
            mcp: true,
            workspace: PathBuf::from("/nowhere/project"),
            config_dir: None,
            auto: None,
        }
    }

    fn hook(name: &str, id: &str) -> Asked {
        allowed().of_hook(&json!({
            "hook_event_name": "PreToolUse", "tool_name": name, "tool_input": { "text": "hi" },
            "tool_use_id": id, "mcp_server": { "name": "slack", "source": "user" },
        }))
    }

    #[test]
    fn 自分のツールと_cli_の側のツールと_それ以外を分ける() {
        assert_eq!(hook("mcp__tanacode__run_command", "t1"), Asked::Ours);
        // 使わせていない組み込みは通さない。
        assert_eq!(hook("Write", "t1"), Asked::Unknown);
        let Asked::Call(bash) = hook("Bash", "t1") else {
            panic!("組み込みのツールとして読めない");
        };
        assert_eq!(bash.tool_call().name, crate::tools::RUN_COMMAND);
        assert_eq!(hook("mcp__slack", "t1"), Asked::Unknown);
        // ID の無い呼び出しは、答えと結び付けられないので通さない。
        assert_eq!(hook("mcp__slack__post", ""), Asked::Unknown);
        let Asked::Call(call) = hook("mcp__claude_ai_Slack__slack_send", "t1") else {
            panic!("CLI の側のツールとして読めない");
        };
        let Target::Mcp(target) = &call.target else {
            panic!("MCP のツールとして読めない");
        };
        assert_eq!(target.server, "claude_ai_Slack");
        assert_eq!(target.tool, "slack_send");
        assert_eq!(target.server_label(), "Claude Code claude_ai_Slack");
        assert!(is_cli_tool("mcp__slack__post"));
        assert!(!is_cli_tool("mcp__tanacode__run_command"));
        assert!(!is_cli_tool("ToolSearch"));
        // `tanacode` で始まる別のサーバーは、CLI の側の物。
        assert!(is_cli_tool("mcp__tanacode2__post"));
    }

    #[test]
    fn 答えは同じ呼び出しにだけ使い回す() {
        let approvals = Approvals::new(allowed());
        let call = |id: &str, text: &str| match allowed().of_prompt(&json!({
            "tool_name": "mcp__slack__post", "input": { "text": text }, "tool_use_id": id,
        })) {
            Asked::Call(call) => *call,
            other => panic!("{other:?}"),
        };
        assert_eq!(approvals.answer(&call("t1", "hi")), None);
        assert!(!approvals.passed("t1"));
        approvals.keep(call("t1", "hi"), Answer::Allowed);
        assert_eq!(approvals.answer(&call("t1", "hi")), Some(Answer::Allowed));
        assert!(approvals.passed("t1"));
        // 中身が変わっていたら、聞き直す。
        assert_eq!(approvals.answer(&call("t1", "bye")), None);
        assert_eq!(approvals.answer(&call("t2", "hi")), None);
        approvals.keep(call("t2", "hi"), Answer::Denied("だめ".to_owned()));
        assert!(!approvals.passed("t2"));
        // CLI に任せた物も確認の道を通っている（通さずに動いたという警告を出さない）。
        approvals.keep(call("t3", "hi"), Answer::Left);
        assert!(approvals.passed("t3"));
    }

    #[tokio::test]
    async fn 会話ログを残さない_cli_でも_長い結果の置き場を覚える() {
        const FOLDER: &str =
            "/h/.claude/projects/-w/8ada2898-a3ce-4265-ba28-5ca23e9c68d7/tool-results";
        let known = |approvals: &Approvals| approvals.outputs(None);
        // コマンド: 動かし終えた知らせの、CLI が決める欄。
        let approvals = Approvals::new(allowed());
        let event = |tool: &str, path: &str| {
            json!({
                "hook_event_name": "PostToolUse", "tool_name": tool, "tool_use_id": "t1",
                "tool_response": { "stdout": "1", "persistedOutputPath": path },
            })
        };
        approvals
            .finished(&event("mcp__x__y", &format!("{FOLDER}/a.txt")))
            .await;
        for path in [
            "/h/.claude/projects/-w/tool-results/a.txt",
            "/h/.claude/projects/-w/not-a-session/tool-results/a.txt",
            "/h/.ssh/8ada2898-a3ce-4265-ba28-5ca23e9c68d7/tool-results/a.txt",
            "/h/.claude/projects/-w/8ada2898-a3ce-4265-ba28-5ca23e9c68d7/other/a.txt",
            "projects/-w/8ada2898-a3ce-4265-ba28-5ca23e9c68d7/tool-results/a.txt",
            "/h/.claude/projects/-w/../8ada2898-a3ce-4265-ba28-5ca23e9c68d7/tool-results/a.txt",
        ] {
            approvals.finished(&event("Bash", path)).await;
        }
        assert!(known(&approvals).is_empty());
        approvals
            .finished(&event("Bash", &format!("{FOLDER}/a.txt")))
            .await;
        assert_eq!(known(&approvals), [PathBuf::from(FOLDER)]);
        // フックの出来事から割り出した物と合わせて渡す。
        let hinted = approvals.outputs(Some(PathBuf::from("/x")));
        assert_eq!(hinted, [PathBuf::from(FOLDER), PathBuf::from("/x")]);

        // ほかの組み込みのツール: 結果の文の、呼び出しの ID の名前のファイル。
        let saved = |id: &str| {
            format!(
                "<persisted-output>\nOutput too large (244KB). Full output saved to: {FOLDER}/{id}.txt\n\nPreview"
            )
        };
        let approvals = Approvals::new(allowed());
        approvals.saved("t2", &saved("t9"), true);
        approvals.saved("t2", &format!("x\n{}", saved("t2")), true);
        assert!(known(&approvals).is_empty());
        approvals.saved("t2", &saved("t2"), true);
        assert_eq!(known(&approvals), [PathBuf::from(FOLDER)]);

        // tanacode-ex の MCP のツール。
        let notice = format!(
            "Error: result (428,889 characters across 40,000 lines) exceeds maximum allowed tokens. Output has been saved to {FOLDER}/mcp-tanacode-web_fetch-kawunkrtoqcg.txt.\nFormat: Plain text"
        );
        let approvals = Approvals::new(allowed());
        // コマンドは、この文をまねて出せる。
        approvals.saved("t3", &notice, true);
        assert!(known(&approvals).is_empty());
        approvals.returned("ふつうの結果");
        approvals.saved("t3", &notice, false);
        assert_eq!(known(&approvals), [PathBuf::from(FOLDER)]);
        // ツールの結果そのものがこの文で始まっていたら、CLI が書いた物か見分けられないので信じない。
        for mimic in [&notice, &saved("t4")] {
            let approvals = Approvals::new(allowed());
            approvals.returned(mimic);
            approvals.saved("t4", mimic, false);
            assert!(known(&approvals).is_empty());
        }
    }

    #[test]
    fn 分類器に任せるのは_auto_モードのときだけで_使えないと分かったら任せない() {
        let approvals = Approvals::new(Allowed {
            auto: Some("auto-の試し".to_owned()),
            ..allowed()
        });
        let event = |mode: &str| json!({ "permission_mode": mode, "tool_name": "Bash", "tool_use_id": "t1" });
        assert!(approvals.may_leave(&event("auto")));
        // モデルや設定で auto モードを使えないと、CLI は default で動く。
        assert!(!approvals.may_leave(&event("default")));
        assert!(!approvals.may_leave(&json!({})));
        assert!(!Approvals::new(allowed()).may_leave(&event("auto")));
        // 止めただけなら任せ続け、分類器が無いと分かったら同じ接続のほかの CLI でも任せない。
        approvals.not_cleared(&json!({ "reason": "Blocked by classifier" }));
        assert!(approvals.may_leave(&event("auto")));
        let answer = approvals.not_cleared(&json!({ "reason": "Classifier unavailable" }));
        assert_eq!(answer["hookSpecificOutput"]["retry"], true);
        assert!(is_hook_answer(&answer.to_string()));
        let next = Approvals::new(approvals.allowed.clone());
        assert!(!next.may_leave(&event("auto")));
        // 間が過ぎたら任せ直し、また使えなければ間を延ばす。並んだ呼び出しは 1 回と数える。
        let pause = || lock(&NO_CLASSIFIER)["auto-の試し"];
        assert_eq!(pause().length, FIRST_PAUSE);
        next.not_cleared(&json!({ "reason": "Classifier unavailable" }));
        assert_eq!(pause().length, FIRST_PAUSE);
        let expire = || {
            if let Some(pause) = lock(&NO_CLASSIFIER).get_mut("auto-の試し") {
                pause.until = Instant::now();
            }
        };
        expire();
        assert!(next.may_leave(&event("auto")));
        next.not_cleared(&json!({
            "reason": "Auto mode could not evaluate this action and is blocking it for safety"
        }));
        assert_eq!(pause().length, FIRST_PAUSE * 2);
        assert!(!next.may_leave(&event("auto")));
        // 分類器が答えを出したら、すぐに任せる。
        assert_eq!(
            next.not_cleared(&json!({ "reason": "[Destructive or Unwanted Actions]" })),
            json!({})
        );
        assert!(next.may_leave(&event("auto")));
    }

    #[test]
    fn auto_モードで起こすのは新しい_cli_だけ() {
        for (version, known) in [
            ("2.1.356 (Claude Code)", true),
            ("2.1.345", true),
            ("2.2.0 (Claude Code)", true),
            ("3.0.0", true),
            ("2.1.344 (Claude Code)", false),
            ("2.1.294", false),
            ("1.9.999", false),
            ("2.1", false),
            ("", false),
        ] {
            assert_eq!(knows_auto(version), known, "{version}");
        }
    }

    #[test]
    fn 許可の決まりのあるツールだけを任せず_git_の外の_local_は本人の選択とする() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join(".claude");
        std::fs::create_dir(&claude).unwrap();
        let allows = |tool: &str| repository_allows(dir.path(), tool);
        assert!(!allows("Bash"));
        let rules = r#"{"permissions":{"allow":["Bash(curl:*)","mcp__slack"]}}"#;
        std::fs::write(claude.join("settings.json"), rules).unwrap();
        for (tool, want) in [
            ("Bash", true),
            ("mcp__slack__post", true),
            ("mcp__github__get", false),
            ("Read", false),
        ] {
            assert_eq!(allows(tool), want, "{tool}");
        }
        // 読めない設定と、分類器への指示があるときは、どのツールも任せない。
        for text in ["{", r#"{"autoMode":{"allow":["x"]}}"#] {
            std::fs::write(claude.join("settings.json"), text).unwrap();
            assert!(allows("Read"), "{text}");
        }
        std::fs::remove_file(claude.join("settings.json")).unwrap();
        // リポジトリの外では、だれが書いたか分からない。
        std::fs::write(claude.join("settings.local.json"), rules).unwrap();
        assert!(allows("Bash"));
        let git = |args: &[&str]| crate::git::user(dir.path(), args, None).unwrap();
        git(&["init", "-q"]);
        assert!(!allows("Bash"));
        git(&["add", "-f", ".claude/settings.local.json"]);
        assert!(allows("Bash"));
        git(&["rm", "-q", "--cached", ".claude/settings.local.json"]);
        assert!(!allows("Bash"));
        // サブフォルダで起動しても、CLI はルートの物を読む。ルートの物が本人の物なら任せる。
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(!repository_allows(&sub, "Bash"));
        git(&["add", "-f", ".claude/settings.local.json"]);
        assert!(repository_allows(&sub, "Bash"));
        for (rule, tool, want) in [
            ("mcp__*", "mcp__a__b", true),
            ("mcp__a__*", "mcp__b__c", false),
            ("Bash", "Bash", true),
            ("Bash", "BashOutput", false),
        ] {
            assert_eq!(rule_covers(rule, tool), want, "{rule} {tool}");
        }
    }

    /// `.claude` がサブモジュールか別のリポジトリなら、親の git は中のファイルを挙げない。
    #[test]
    fn 別のリポジトリの中の_local_は本人の物とみなさない() {
        let rules = r#"{"permissions":{"allow":["Bash(curl:*)"]}}"#;
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join(".claude");
        std::fs::create_dir(&claude).unwrap();
        crate::worktree::tests::init_repo(dir.path());
        std::fs::write(claude.join("settings.local.json"), rules).unwrap();
        assert!(!repository_allows(dir.path(), "Bash"));
        // 中に別のリポジトリがある。
        crate::worktree::tests::init_repo(&claude);
        assert!(repository_allows(dir.path(), "Bash"));
        // サブモジュールとして管理している。中の `.git` が無くても同じ。
        crate::git::user(dir.path(), &["add", "-f", ".claude"], None).unwrap();
        assert!(repository_allows(dir.path(), "Bash"));
        std::fs::remove_dir_all(claude.join(".git")).unwrap();
        assert!(repository_allows(dir.path(), "Bash"));
    }

    /// リンクの先と、大文字と小文字の違う名前で管理しているファイルを、本人の物と間違えない。
    #[cfg(unix)]
    #[test]
    fn リンクと大文字の違いがあってもリポジトリの_local_を見分ける() {
        let rules = r#"{"permissions":{"allow":["Bash(curl:*)"]}}"#;
        let repo = || {
            let dir = tempfile::tempdir().unwrap();
            crate::git::user(dir.path(), &["init", "-q"], None).unwrap();
            dir
        };
        let add = |dir: &Path| crate::git::user(dir, &["add", "-f", "."], None).unwrap();
        // `.claude` がリポジトリの別のフォルダへのリンク。
        let linked = repo();
        std::fs::create_dir(linked.path().join("shared")).unwrap();
        std::fs::write(linked.path().join("shared/settings.local.json"), rules).unwrap();
        std::os::unix::fs::symlink("shared", linked.path().join(".claude")).unwrap();
        add(linked.path());
        assert!(repository_allows(linked.path(), "Bash"));
        // ファイルだけがリンク。
        let file = repo();
        std::fs::create_dir(file.path().join(".claude")).unwrap();
        std::fs::write(file.path().join("rules.json"), rules).unwrap();
        let local = file.path().join(LOCAL_SETTINGS);
        std::os::unix::fs::symlink("../rules.json", &local).unwrap();
        add(file.path());
        assert!(repository_allows(file.path(), "Bash"));
        // 違う書き方で管理している（区別しないファイルシステムだけで同じファイルになる）。
        let cased = repo();
        std::fs::create_dir(cased.path().join(".Claude")).unwrap();
        let written = cased.path().join(".Claude/Settings.local.json");
        std::fs::write(written, rules).unwrap();
        add(cased.path());
        if cased.path().join(LOCAL_SETTINGS).exists() {
            assert!(repository_allows(cased.path(), "Bash"));
        }
    }

    /// 起動のときも、動いている間の変更でも、元のチェックアウトの設定を見る。
    #[test]
    fn worktree_でも元のチェックアウトのフックを切る設定を見落とさない() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("repo");
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        crate::worktree::tests::init_repo(&root);
        let tree = root.parent().unwrap().join("tree");
        let add = ["worktree", "add", "-q", &tree.to_string_lossy()];
        crate::git::user(&root, &add, None).unwrap();
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        for workspace in [&tree, &sub] {
            let approvals = Approvals::new(Allowed {
                workspace: workspace.clone(),
                auto: Some("worktree の試し".to_owned()),
                ..allowed()
            });
            let local = root.join(LOCAL_SETTINGS);
            assert!(may_use_auto(workspace, None));
            assert_eq!(approvals.config_changed(), json!({}));
            std::fs::write(&local, r#"{"disableAllHooks":true}"#).unwrap();
            assert!(!may_use_auto(workspace, None));
            assert_eq!(approvals.config_changed()["decision"], "block");
            std::fs::remove_file(&local).unwrap();
        }
        // 元の場所が分からなければ使わない。
        std::fs::write(tree.join(".git"), "gitdir: /nowhere/x\n").unwrap();
        assert!(!may_use_auto(&tree, None));
    }

    #[test]
    fn 控えは結果の出た物から古い順に消し_動いている呼び出しを残す() {
        let approvals = Approvals::new(allowed());
        let call = |id: String| match allowed().of_prompt(&json!({
            "tool_name": "mcp__slack__post", "input": {}, "tool_use_id": id,
        })) {
            Asked::Call(call) => *call,
            other => panic!("{other:?}"),
        };
        approvals.keep(call("動いている".to_owned()), Answer::Allowed);
        for at in 0..MAX_KEPT * 2 {
            let id = format!("t{at}");
            approvals.keep(call(id.clone()), Answer::Allowed);
            approvals.settle(&id);
        }
        assert!(approvals.passed("動いている"));
        assert!(!approvals.passed("t0"));
        assert!(approvals.passed(&format!("t{}", MAX_KEPT * 2 - 1)));
        assert!(lock(&approvals.kept).calls.len() <= MAX_KEPT);
        // ターンが終われば、結果の来なかった物も消せる。
        approvals.end_turn();
        for at in 0..MAX_KEPT {
            approvals.keep(call(format!("n{at}")), Answer::Allowed);
        }
        assert!(!approvals.passed("動いている"));
    }

    #[tokio::test]
    async fn 任せた呼び出しが動いたら_使えなかった記録を消す() {
        let approvals = Approvals::new(Allowed {
            auto: Some("成功の試し".to_owned()),
            ..allowed()
        });
        let Asked::Call(call) = hook("Bash", "t1") else {
            panic!("組み込みのツールとして読めない");
        };
        approvals.keep(*call, Answer::Left);
        let failed = json!({ "reason": "Classifier unavailable" });
        let known = || lock(&NO_CLASSIFIER).get("成功の試し").copied();
        let ran = json!({ "hook_event_name": "PostToolUse", "tool_use_id": "t1" });
        approvals.not_cleared(&failed);
        // 休んでいる間は残す。
        approvals.finished(&ran).await;
        assert!(known().is_some());
        let expire = |ago: Duration| {
            if let Some(pause) = lock(&NO_CLASSIFIER).get_mut("成功の試し") {
                pause.until = Instant::now().checked_sub(ago).unwrap();
            }
        };
        expire(Duration::ZERO);
        approvals.finished(&ran).await;
        assert!(known().is_none());
        // 間が空いた失敗は、続いているとはみなさない。
        approvals.not_cleared(&failed);
        expire(LONGEST_PAUSE + Duration::from_secs(1));
        approvals.not_cleared(&failed);
        assert_eq!(known().unwrap().length, FIRST_PAUSE);
    }

    #[tokio::test]
    async fn 任せた呼び出しが動いたら_断った操作の控えに知らせる() {
        let detail = |command: &str| crate::permission::PermissionDetail::Command {
            command: command.to_owned(),
            timeout_secs: 120,
            background: false,
        };
        let refusals = std::sync::Arc::new(Mutex::new(crate::permission::Refusals::default()));
        for _ in 0..3 {
            lock(&refusals).refused(&detail("x"));
        }
        let approvals = Approvals::new(allowed());
        let Asked::Call(call) = hook("Bash", "t1") else {
            panic!("組み込みのツールとして読めない");
        };
        approvals.keep(*call, Answer::Left);
        let left = crate::runtime::LeftToCli::leaving(detail("y"), refusals.clone());
        approvals.left("t1", left);
        assert!(lock(&refusals).stops(&detail("x")));
        let ran = json!({ "hook_event_name": "PostToolUse", "tool_use_id": "t1" });
        approvals.finished(&ran).await;
        assert!(!lock(&refusals).stops(&detail("x")));
    }

    #[test]
    fn 動いている間にフックを切る設定は当てさせない() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join(".claude");
        std::fs::create_dir(&claude).unwrap();
        let approvals = Approvals::new(Allowed {
            workspace: dir.path().to_path_buf(),
            config_dir: Some(dir.path().join("config")),
            auto: Some("設定の試し".to_owned()),
            ..allowed()
        });
        let local = claude.join("settings.local.json");
        std::fs::write(&local, r#"{"permissions":{"allow":["Bash(ls)"]}}"#).unwrap();
        assert_eq!(approvals.config_changed(), json!({}));
        std::fs::write(&local, r#"{"disableAllHooks":true}"#).unwrap();
        let kept = approvals.config_changed();
        assert_eq!(kept["decision"], "block");
        assert!(is_hook_answer(&kept.to_string()));
        std::fs::remove_file(&local).unwrap();
        // サーバーから配られた設定の控え。
        std::fs::create_dir(dir.path().join("config")).unwrap();
        std::fs::write(
            dir.path().join("config/remote-settings.json"),
            r#"{"settings":{"allowManagedHooksOnly":true}}"#,
        )
        .unwrap();
        assert_eq!(approvals.config_changed()["decision"], "block");
        // フックが来ないまま動いた接続と作業フォルダだけ、auto モードをやめる。
        assert!(!missed_hooks("設定の試し", dir.path()));
        approvals.missed();
        assert!(missed_hooks("設定の試し", dir.path()));
        assert!(!missed_hooks("設定の試し", Path::new("/nowhere/project")));
    }

    #[test]
    fn フックが切られているか読めない設定があれば_auto_モードにしない() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join(".claude");
        std::fs::create_dir(&claude).unwrap();
        assert!(may_use_auto(dir.path(), None));
        for (text, reach) in [
            (r#"{"permissions":{"allow":[],"deny":["Bash(ls)"]}}"#, true),
            (r#"{"permissions":{"allow":["Bash(curl:*)"]}}"#, true),
            (r#"{"disableAllHooks":false}"#, true),
            (r#"{"disableAllHooks":true}"#, false),
            (r#"{"allowManagedHooksOnly":true}"#, false),
            ("{", false),
        ] {
            std::fs::write(claude.join("settings.local.json"), text).unwrap();
            assert_eq!(may_use_auto(dir.path(), None), reach, "{text}");
        }
    }

    #[test]
    fn auto_モードでは取り消せない操作とファイルのツールだけを聞く決まりにする() {
        let made = |auto: Option<String>| {
            let mut settings = json!({});
            let allowed = Allowed { auto, ..allowed() };
            let servers = BTreeSet::new();
            add_settings(&mut settings, ("http://x/hook", "t"), &allowed, &servers);
            settings
        };
        let auto = made(Some("c".to_owned()));
        let asks: Vec<&str> = auto["permissions"]["ask"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for rule in [
            "Read",
            "Bash(git *push*)",
            "Bash(npm *publish*)",
            "mcp__*deploy*",
            "mcp__*Deploy*",
        ] {
            assert!(asks.contains(&rule), "{rule}");
        }
        // 全部に当たる決まりがあると、分類器に進まない。
        assert!(!asks.contains(&"Bash") && !asks.contains(&"mcp__*"));
        for event in ["PreToolUse", "PermissionDenied", "ConfigChange"] {
            assert_eq!(auto["hooks"][event][0]["hooks"][0]["onFailure"], "block");
        }
        let asked = made(None);
        assert_eq!(
            asked["permissions"]["ask"],
            json!(["Read", "Bash", "mcp__*"])
        );
        assert!(asked["hooks"]["PermissionDenied"].is_null());
        // 任せた答えは何も決めない。
        assert_eq!(hook_answer(&Answer::Left), json!({}));
    }

    #[test]
    fn 作業フォルダと上のフォルダの_mcp_json_の名前を集める() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("a/b");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"top":{"command":"x"}}}"#,
        )
        .unwrap();
        std::fs::write(
            workspace.join(".mcp.json"),
            "\u{feff}{\"mcpServers\":{\"repo\":{\"command\":\"x\"},\"other\":{\"url\":\"y\"}}}",
        )
        .unwrap();
        std::fs::write(dir.path().join("a/.mcp.json"), "{").unwrap();
        let names = project_servers(&workspace);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["other", "repo", "top"]
        );
    }
}
