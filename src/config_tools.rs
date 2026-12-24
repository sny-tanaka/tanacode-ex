//! チャンネルマスターが、アプリの設定（エージェントのテンプレ・接続・既定のモデルなど）を読んだり変えたりするツール。
//!
//! - 読むツール（`list_templates`・`list_connections`・`get_app_settings`）は確認なしで答えます。
//! - 変えるツールは、まず画面が中身を確かめて「何をどう変えるか」の文を作り、それを利用者の確認のカード
//!   （`PermissionDetail::Setting`）に出します。許されたら、同じ呼び出しのし直しで 1 回だけ変えます。
//! - API キー・トークン・パスワードなどの秘密は、引数で受け取りません。接続を足すときも、作るのは接続の枠だけで、
//!   キーの入力や CLI へのログインは、利用者が設定の画面でします（キーはキーチェーンへ）。
//! - 確認なしで通すツール（「常に許可」）、遠隔操作、1Password のリンク、CLI の場所は、
//!   エージェント自身の確認の重さや外からの入り口に関わるので、ここからは変えません（読むだけ）。
//!
//! ここは画面の状態の写し（`Snapshot`）だけを見て、変更（`Change`）とその文を決めます。実際に変えるのは画面です。

use crate::ProviderKind;
use crate::persona::Persona;
use crate::settings::{ConnectionProfile, Settings};
use crate::store::StoredTemplate;
use crate::tools::{ToolResult, function};
use serde_json::{Value, json};
use std::collections::HashMap;

/// 読むだけのツール。
pub(crate) const READ_TOOLS: [&str; 4] = [
    "list_templates",
    "list_connections",
    "get_app_settings",
    "get_app_update",
];

/// 設定を変えるツール（毎回、利用者の確認のカードを出します）。
pub(crate) const WRITE_TOOLS: [&str; 9] = [
    "create_template",
    "update_template",
    "delete_template",
    "add_connection",
    "update_connection",
    "remove_connection",
    "update_app_settings",
    "configure_agent",
    "restart_app",
];

pub(crate) fn is_tool(name: &str) -> bool {
    READ_TOOLS.contains(&name) || WRITE_TOOLS.contains(&name)
}

pub(crate) fn is_write(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

/// 画面への、設定を読むか変える依頼。
pub(crate) struct ConfigRequest {
    pub tool: String,
    pub args: Value,
    /// `None` なら、確かめて変更の文を返すだけ（読むツールは結果を返す）。
    /// `Some(文)` なら、利用者が許したその文と、今の状態から作った文が同じときだけ変えます。
    pub approved: Option<String>,
    pub answer: tokio::sync::oneshot::Sender<ToolResult>,
}

/// 接続の今の様子（秘密は持ちません）。
#[derive(Clone, Debug, Default)]
pub(crate) struct ConnectionState {
    /// キーの要る接続はキーを保存しているか、互換 API は接続先が正しいか、CLI は見つかっているか。
    pub ready: bool,
    /// CLI で動く接続のログインの状態（分からなければ `None`）。
    pub logged_in: Option<bool>,
    /// 読めたモデルの一覧か、読めなかった訳。まだ読んでいなければ `None`。
    pub models: Option<Result<Vec<String>, String>>,
}

/// チャンネルのメンバーのエージェントの、変えられる設定。
#[derive(Clone, Debug)]
pub(crate) struct MemberView {
    pub key: String,
    pub name: String,
    pub busy: bool,
    pub connection: Option<(String, String)>,
    pub context_size: Option<usize>,
    pub builtins_off: Vec<String>,
}

/// アプリの版と更新の様子（`get_app_update`・`restart_app`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UpdateView {
    /// 動いているアプリの版。
    pub current: String,
    /// 更新の様子。Homebrew の更新を見ていなければ（ソースからのビルド・テスト）`None`。
    pub status: Option<crate::app_update::Status>,
}

/// 画面の状態の写し。
pub(crate) struct Snapshot<'a> {
    pub settings: &'a Settings,
    /// 既定のモデル（設定の窓で選んでいるもの。空なら選んでいない）。
    pub default_model: &'a str,
    pub templates: &'a [StoredTemplate],
    /// チャンネルマスターのチャンネルにいるエージェント。
    pub members: Vec<MemberView>,
    /// 接続の ID ごとの様子。
    pub states: HashMap<String, ConnectionState>,
    /// ワークスペースの人格（テンプレの `persona` に使う）。
    pub personas: Vec<Persona>,
    /// アプリの版と更新の様子。
    pub update: UpdateView,
    /// 新しいテンプレ・接続の ID と時刻（テストでは決まった値にします）。
    pub new_id: String,
    pub now: u64,
}

/// 決まった変更。画面がこれを行います。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Change {
    CreateTemplate(StoredTemplate),
    UpdateTemplate(StoredTemplate),
    DeleteTemplate {
        id: String,
    },
    AddConnection(ConnectionProfile),
    UpdateConnection(ConnectionProfile),
    RemoveConnection {
        id: String,
    },
    AppSettings(AppChange),
    ConfigureAgent {
        key: String,
        connection: Option<Option<(String, String)>>,
        context_size: Option<Option<usize>>,
        builtins_off: Option<Vec<String>>,
    },
    /// アプリを起動し直す。`update` は、入れ替える新しい版（用意できていれば）。作業中のエージェントは区切りで止め、
    /// 起動し直したあと続きから再開する（`update_wait`）。
    RestartApp {
        update: Option<String>,
    },
}

/// アプリ全体の設定の変更（`None` は変えない）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AppChange {
    /// 既定の接続の ID とモデル（空ならモデルは選ばない）。
    pub default: Option<(String, String)>,
    /// 既定のエフォート（`None` の中身はモデルの既定）。
    pub effort: Option<Option<String>>,
    pub auto_compact: Option<u8>,
    pub context_window: Option<Option<usize>>,
    pub notifications: Option<bool>,
    pub plain_notices: Option<bool>,
    pub language: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    /// 読むツールの答え。
    Read(String),
    /// 変更と、確認のカードに出す文。
    Change {
        change: Box<Change>,
        summary: String,
    },
}

type Tr<'a> = &'a dyn Fn(&str) -> String;

/// ツールを確かめ、読むツールなら答えを、変えるツールなら変更とその文を返します。
pub(crate) fn plan(tool: &str, args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    refuse_secrets(args)?;
    match tool {
        "list_templates" => Ok(Outcome::Read(list_templates(args, snap))),
        "list_connections" => Ok(Outcome::Read(list_connections(snap))),
        "get_app_settings" => Ok(Outcome::Read(app_settings(snap))),
        "create_template" => create_template(args, snap, t),
        "update_template" => update_template(args, snap, t),
        "delete_template" => delete_template(args, snap, t),
        "add_connection" => add_connection(args, snap, t),
        "update_connection" => update_connection(args, snap, t),
        "remove_connection" => remove_connection(args, snap, t),
        "update_app_settings" => update_app_settings(args, snap, t),
        "configure_agent" => configure_agent(args, snap, t),
        "get_app_update" => Ok(Outcome::Read(app_update(snap))),
        "restart_app" => Ok(restart_app(snap, t)),
        _ => Err(format!("{tool} という設定のツールはありません。")),
    }
}

/// 秘密らしい名前の引数を断ります（値は返す文に入れません）。
fn refuse_secrets(args: &Value) -> Result<(), String> {
    let secret = args.as_object().is_some_and(|args| {
        args.keys().any(|key| {
            let key = key.to_ascii_lowercase();
            ["key", "token", "password", "secret", "credential"]
                .iter()
                .any(|word| key.contains(word))
        })
    });
    if secret {
        return Err("API キー・トークン・パスワードなどの秘密は受け取りません。会話にも書かないでください。キーの入力や CLI へのログインは、ユーザーに tanacode-ex の設定画面（接続）で行ってもらってください。".to_owned());
    }
    Ok(())
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim)
}

fn flag(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(on)) => Ok(Some(*on)),
        Some(_) => Err(format!("{key} は true か false で指定してください。")),
    }
}

/// コンテキストの大きさの引数。0 は自動（`Some(None)`）、1000 以上はその大きさ。
fn size(args: &Value, key: &str) -> Result<Option<Option<usize>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_u64() {
            Some(0) => Ok(Some(None)),
            Some(size) if size >= 1_000 => Ok(Some(Some(size as usize))),
            _ => Err(format!(
                "{key} はトークン数（1000 以上）を指定し、自動に戻す場合は 0 を指定してください。"
            )),
        },
    }
}

fn connections_list(settings: &Settings) -> String {
    if settings.connections.is_empty() {
        return "なし".to_owned();
    }
    settings
        .connections
        .iter()
        .map(|profile| format!("{}（{}）", profile.name, profile.kind.id()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 接続を ID・名前・種類（その種類が 1 つだけのとき）で探します。
fn find_connection<'a>(
    settings: &'a Settings,
    query: &str,
) -> Result<&'a ConnectionProfile, String> {
    let query = query.trim();
    let found = settings
        .connections
        .iter()
        .find(|profile| profile.id == query)
        .or_else(|| {
            settings
                .connections
                .iter()
                .find(|profile| profile.name.trim().eq_ignore_ascii_case(query))
        });
    if let Some(found) = found {
        return Ok(found);
    }
    let of_kind: Vec<&ConnectionProfile> = settings
        .connections
        .iter()
        .filter(|profile| {
            profile.kind.id().eq_ignore_ascii_case(query)
                || profile.kind.label().eq_ignore_ascii_case(query)
        })
        .collect();
    match of_kind.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "接続 {query} が見つかりません。登録した接続: {}",
            connections_list(settings)
        )),
        _ => Err(format!(
            "{query} の接続が複数あります。名前か ID で指定してください。登録した接続: {}",
            connections_list(settings)
        )),
    }
}

/// モデルが接続で使えるかを、読めた一覧があればそれで確かめます。
fn check_model(snap: &Snapshot, profile: &ConnectionProfile, model: &str) -> Result<(), String> {
    if model.is_empty() {
        return Err(format!(
            "{} で使うモデルも指定してください。{}",
            profile.name,
            models_hint(snap, &profile.id)
        ));
    }
    if let Some(Some(Ok(models))) = snap.states.get(&profile.id).map(|state| &state.models)
        && !models.is_empty()
        && !models.iter().any(|known| known == model)
    {
        return Err(format!(
            "{} にモデル {model} はありません。{}",
            profile.name,
            models_hint(snap, &profile.id)
        ));
    }
    Ok(())
}

fn models_hint(snap: &Snapshot, id: &str) -> String {
    match snap.states.get(id).and_then(|state| state.models.as_ref()) {
        Some(Ok(models)) if !models.is_empty() => format!("使えるモデル: {}", models.join(", ")),
        Some(Err(error)) => format!("モデル一覧は取得できていません（{error}）。"),
        _ => "モデル一覧はまだ取得できていません。".to_owned(),
    }
}

/// 接続とモデルの引数から、使う接続とモデルを決めます。`default` か空の接続は既定（`Some(None)`）。
fn connection_choice(
    args: &Value,
    snap: &Snapshot,
) -> Result<Option<Option<(String, String)>>, String> {
    let connection = text(args, "connection");
    let model = text(args, "model").unwrap_or_default();
    match connection {
        None if model.is_empty() => Ok(None),
        None => Err("model を変更するときは connection も指定してください。".to_owned()),
        Some(query) if query.is_empty() || query.eq_ignore_ascii_case("default") => Ok(Some(None)),
        Some(query) => {
            let profile = find_connection(snap.settings, query)?;
            check_model(snap, profile, model)?;
            Ok(Some(Some((profile.id.clone(), model.to_owned()))))
        }
    }
}

fn connection_text(snap: &Snapshot, connection: &Option<(String, String)>, t: Tr) -> String {
    match connection {
        Some((id, model)) => {
            let name = snap
                .settings
                .connections
                .iter()
                .find(|profile| &profile.id == id)
                .map_or_else(|| id.clone(), |profile| profile.name.clone());
            format!("{name} / {model}")
        }
        None => t("cfg_value_default"),
    }
}

fn size_text(size: Option<usize>, t: Tr) -> String {
    size.map_or_else(|| t("cfg_value_auto"), |size| size.to_string())
}

fn builtins_text(off: &[String], t: Tr) -> String {
    let builtins = crate::provider::Builtins::from_off(off);
    let mark = |on: bool| {
        if on {
            t("cfg_value_on")
        } else {
            t("cfg_value_off")
        }
    };
    format!(
        "{} {} · {} {}",
        t("agent_builtin_web_search"),
        mark(builtins.web_search),
        t("agent_builtin_image_generation"),
        mark(builtins.image_generation)
    )
}

/// `web_search`・`image_generation` の引数から、切るものの一覧を作ります（どちらも無ければ `None`）。
fn builtins_choice(args: &Value, current: &[String]) -> Result<Option<Vec<String>>, String> {
    let web = flag(args, "web_search")?;
    let image = flag(args, "image_generation")?;
    if web.is_none() && image.is_none() {
        return Ok(None);
    }
    let mut builtins = crate::provider::Builtins::from_off(current);
    if let Some(on) = web {
        builtins.web_search = on;
    }
    if let Some(on) = image {
        builtins.image_generation = on;
    }
    Ok(Some(builtins.off()))
}

/// カードの文。1 行目に何をするか、あとに「項目: 値」を並べます。
/// 新しい版が用意できていれば、その版。
fn ready_version(snap: &Snapshot) -> Option<String> {
    match &snap.update.status {
        Some(crate::app_update::Status::Ready(version)) => Some(version.clone()),
        _ => None,
    }
}

/// アプリの版と、更新の様子。
fn app_update(snap: &Snapshot) -> String {
    use crate::app_update::Status;
    let (state, version) = match &snap.update.status {
        None | Some(Status::Unmanaged) => ("not_managed", None),
        Some(Status::Detecting | Status::Checking) => ("checking", None),
        Some(Status::Latest) => ("latest", None),
        Some(Status::Downloading(version)) => ("downloading", Some(version.clone())),
        Some(Status::Ready(version)) => ("ready", Some(version.clone())),
        Some(Status::Failed) => ("check_failed", None),
    };
    json!({
        "current_version": snap.update.current,
        "update": state,
        "new_version": version,
    })
    .to_string()
}

/// アプリを起動し直す（用意できた新しい版があれば入れ替える）。
fn restart_app(snap: &Snapshot, t: Tr) -> Outcome {
    // 確認のカードの文は、許したあとの照らし合わせに使うので、待つ間に変わりうること（新しい版が用意できたか、
    // 作業中のエージェントの数）は入れない。新しい版が用意できていれば入れ替える、と決まった言い方で書く。
    Outcome::Change {
        change: Box::new(Change::RestartApp {
            update: ready_version(snap),
        }),
        summary: format!("{}\n\n{}", t("cfg_restart"), t("cfg_restart_pause")),
    }
}

fn summary(headline: String, lines: Vec<(String, String)>) -> String {
    let mut text = headline;
    if !lines.is_empty() {
        text.push('\n');
        for (label, value) in lines {
            text.push_str(&format!("\n{label}: {value}"));
        }
    }
    text
}

fn changed(label: String, before: String, after: String) -> Option<(String, String)> {
    (before != after).then(|| (label, format!("{before} → {after}")))
}

fn first_lines(text: &str, chars: usize) -> String {
    let text = text.trim();
    let mut short: String = text.chars().take(chars).collect();
    if text.chars().count() > chars {
        short.push('…');
    }
    short
}

// ---- 読むツール ----

fn list_templates(args: &Value, snap: &Snapshot) -> String {
    if let Some(name) = text(args, "name").filter(|name| !name.is_empty()) {
        let Some(template) = snap.templates.iter().find(|t| t.name == name) else {
            return format!("エージェント定義 {name} はありません。");
        };
        let mut out = template_line(snap, template);
        out.push_str("\n指示（全文）:\n");
        out.push_str(if template.persona_prompt.trim().is_empty() {
            "（なし）"
        } else {
            &template.persona_prompt
        });
        return out;
    }
    if snap.templates.is_empty() {
        return "エージェント定義はまだありません。create_template で作成できます。".to_owned();
    }
    let mut out = format!(
        "エージェント定義（{} 件）。チャンネルでは create_agent の template で使います。\n",
        snap.templates.len()
    );
    for template in snap.templates {
        out.push_str("- ");
        out.push_str(&template_line(snap, template));
        out.push('\n');
    }
    out
}

fn template_line(snap: &Snapshot, template: &StoredTemplate) -> String {
    let connection = template
        .connection_id
        .clone()
        .zip(template.model.clone())
        .map(|(id, model)| {
            let name = snap
                .settings
                .connections
                .iter()
                .find(|profile| profile.id == id)
                .map_or_else(|| format!("{id}（削除された接続）"), |p| p.name.clone());
            format!("{name} / {model}")
        })
        .unwrap_or_else(|| "既定".to_owned());
    let mut line = format!("{}: 接続 {connection}", template.name);
    if let Some(persona) = &template.persona {
        line.push_str(&format!("、人格 {persona}"));
    }
    if let Some(size) = template.context_size {
        line.push_str(&format!("、コンテキスト {size}"));
    }
    let builtins = crate::provider::Builtins::from_off(&template.builtins_off);
    if !builtins.web_search {
        line.push_str("、Web 検索なし");
    }
    if !builtins.image_generation {
        line.push_str("、画像生成なし");
    }
    let prompt = first_lines(&template.persona_prompt.replace('\n', " "), 100);
    if !prompt.is_empty() {
        line.push_str(&format!("。指示: {prompt}"));
    }
    line
}

fn list_connections(snap: &Snapshot) -> String {
    let settings = snap.settings;
    let mut out = String::new();
    if settings.connections.is_empty() {
        out.push_str("接続はまだありません。\n");
    } else {
        let default = settings
            .provider
            .as_deref()
            .and_then(|id| settings.connections.iter().find(|p| p.id == id))
            .or_else(|| settings.connections.first());
        out.push_str(&format!("接続（{} 件）", settings.connections.len()));
        if let Some(default) = default {
            let model = if snap.default_model.is_empty() {
                "モデル未選択"
            } else {
                snap.default_model
            };
            out.push_str(&format!("。既定: {} / {model}", default.name));
        }
        out.push('\n');
        for profile in &settings.connections {
            let state = snap.states.get(&profile.id).cloned().unwrap_or_default();
            out.push_str(&format!(
                "- {}: id={} 種類={}（{}）",
                profile.name,
                profile.id,
                profile.kind.id(),
                profile.kind.label()
            ));
            if !profile.base_url.is_empty() {
                out.push_str(&format!(" 接続先={}", profile.base_url));
            }
            if profile.kind == ProviderKind::Claude {
                let dir = if profile.claude_dir.is_empty() {
                    "CLI の既定（~/.claude）"
                } else {
                    &profile.claude_dir
                };
                out.push_str(&format!(" 設定フォルダ={dir}"));
            }
            out.push_str(&format!(" 状態={}", state_text(profile.kind, &state)));
            match &state.models {
                Some(Ok(models)) if !models.is_empty() => {
                    out.push_str(&format!(" モデル: {}", models.join(", ")));
                }
                Some(Err(error)) => out.push_str(&format!(" モデル一覧を取得できません: {error}")),
                _ => {}
            }
            out.push('\n');
        }
    }
    out.push_str("\n追加できる種類（add_connection の kind）: ");
    out.push_str(
        &ProviderKind::ALL
            .iter()
            .map(|kind| format!("{}（{}）", kind.id(), kind.label()))
            .collect::<Vec<_>>()
            .join(", "),
    );
    out.push_str("\nキーの入力と CLI へのログインは、ユーザーが設定画面で行います。キーを尋ねたり受け取ったりしないでください。");
    out
}

fn state_text(kind: ProviderKind, state: &ConnectionState) -> &'static str {
    match kind {
        ProviderKind::Claude | ProviderKind::Codex => match (state.ready, state.logged_in) {
            (false, _) => "CLI が見つからない",
            (true, Some(true)) => "ログイン済み",
            (true, Some(false)) => "未ログイン（ユーザーが設定画面でログインする）",
            (true, None) => "ログインの状態は不明",
        },
        ProviderKind::OpenAI | ProviderKind::Gemini => {
            if state.ready {
                "キーあり"
            } else {
                "キー未入力（ユーザーが設定画面で入力する）"
            }
        }
        ProviderKind::Compatible => {
            if state.ready {
                "接続先あり"
            } else {
                "接続先が正しくない"
            }
        }
        ProviderKind::Ollama => "ローカルの Ollama",
    }
}

fn app_settings(snap: &Snapshot) -> String {
    let settings = snap.settings;
    let default = settings
        .provider
        .as_deref()
        .and_then(|id| settings.connections.iter().find(|p| p.id == id))
        .or_else(|| settings.connections.first())
        .map_or_else(|| "なし".to_owned(), |profile| profile.name.clone());
    let auto = if settings.auto_compact == 0 {
        "切る".to_owned()
    } else {
        format!("{}%", settings.auto_compact)
    };
    let window = settings
        .context_window
        .map_or_else(|| "接続ごとの既定".to_owned(), |size| size.to_string());
    let on = |on: bool| if on { "入" } else { "切" };
    let always: Vec<&str> = settings.always_allow.iter().map(String::as_str).collect();
    // 外した群は ID のまま並べる（この版の知らない ID もそのまま見せる）。
    let groups_off: Vec<&str> = settings
        .tool_groups_off
        .iter()
        .map(String::as_str)
        .collect();
    format!(
        "変えられる設定（update_app_settings）:\n\
         - default_connection: {default}\n\
         - default_model: {}\n\
         - default_effort: {}\n\
         - auto_compact（自動の最適化圧縮を始める割合。0・40・60・80）: {auto}\n\
         - context_window（コンテキストの大きさの上限。0 で既定）: {window}\n\
         - notifications（Mac の通知）: {}\n\
         - plain_notices（報告の無い完了の通知）: {}\n\
         - language（system・ja・en）: {}\n\
         \n読むだけの設定（ユーザーが設定画面で変えます）:\n\
         - 確認なしで通すツール: {}\n\
         - エージェントに渡さないツールの群（{}）: {}\n\
         - リモート操作: {}\n\
         - 自分（人）の名前: {}",
        if snap.default_model.is_empty() {
            "未選択"
        } else {
            snap.default_model
        },
        settings.effort.as_deref().unwrap_or("モデルの既定"),
        on(settings.notifications),
        on(settings.plain_notices),
        settings.language,
        if always.is_empty() {
            "なし".to_owned()
        } else {
            always.join(", ")
        },
        crate::tool_groups::ToolGroup::ALL
            .map(crate::tool_groups::ToolGroup::id)
            .join("・"),
        if groups_off.is_empty() {
            "なし".to_owned()
        } else {
            groups_off.join(", ")
        },
        on(settings.remote_enabled),
        settings.user_name,
    )
}

// ---- テンプレ ----

/// 指示か人格の引数から、テンプレの人格と指示を決めます（どちらも無ければ `None`）。
fn instructions_choice(
    args: &Value,
    snap: &Snapshot,
) -> Result<Option<(Option<String>, String)>, String> {
    let instructions = args.get("instructions").and_then(Value::as_str);
    let persona = text(args, "persona").filter(|name| !name.is_empty());
    match (instructions, persona) {
        (Some(_), Some(_)) => Err(
            "instructions と persona は一緒に指定できません。どちらかにしてください。".to_owned(),
        ),
        (Some(instructions), None) => Ok(Some((None, instructions.trim().to_owned()))),
        (None, Some(name)) => {
            let Some(found) = snap.personas.iter().find(|persona| persona.name == name) else {
                let names: Vec<&str> = snap.personas.iter().map(|p| p.name.as_str()).collect();
                return Err(format!(
                    "人格 {name} が見つかりません。使える人格: {}",
                    if names.is_empty() {
                        "なし".to_owned()
                    } else {
                        names.join(", ")
                    }
                ));
            };
            Ok(Some((Some(found.name.clone()), found.prompt.clone())))
        }
        (None, None) => Ok(None),
    }
}

fn check_template_name(snap: &Snapshot, name: &str, except: Option<&str>) -> Result<(), String> {
    if !crate::channel::valid_name(name) {
        return Err(format!(
            "エージェント定義の名前 {name} は使えません。1〜32 文字の英数字・ハイフン・アンダースコアにしてください。"
        ));
    }
    if snap
        .templates
        .iter()
        .any(|template| template.name == name && Some(template.id.as_str()) != except)
    {
        return Err(format!(
            "エージェント定義 {name} は既に存在します。update_template で変更するか、別の名前を指定してください。"
        ));
    }
    Ok(())
}

fn find_template<'a>(snap: &'a Snapshot, name: &str) -> Result<&'a StoredTemplate, String> {
    snap.templates
        .iter()
        .find(|template| template.name == name)
        .ok_or_else(|| {
            let names: Vec<&str> = snap.templates.iter().map(|t| t.name.as_str()).collect();
            format!(
                "エージェント定義 {name} が見つかりません。登録済みのエージェント定義: {}",
                if names.is_empty() {
                    "なし".to_owned()
                } else {
                    names.join(", ")
                }
            )
        })
}

fn template_lines(snap: &Snapshot, template: &StoredTemplate, t: Tr) -> Vec<(String, String)> {
    let connection = template.connection_id.clone().zip(template.model.clone());
    let mut lines = vec![(
        t("cfg_field_connection"),
        connection_text(snap, &connection, t),
    )];
    if let Some(persona) = &template.persona {
        lines.push((t("cfg_field_persona"), persona.clone()));
    }
    lines.push((
        t("cfg_field_instructions"),
        if template.persona_prompt.is_empty() {
            t("cfg_value_none")
        } else {
            first_lines(&template.persona_prompt, 600)
        },
    ));
    lines.push((t("cfg_field_context"), size_text(template.context_size, t)));
    lines.push((
        t("cfg_field_builtins"),
        builtins_text(&template.builtins_off, t),
    ));
    lines
}

fn create_template(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let name = text(args, "name")
        .unwrap_or_default()
        .trim_start_matches('@');
    check_template_name(snap, name, None)?;
    let (persona, prompt) = instructions_choice(args, snap)?.unwrap_or((None, String::new()));
    let connection = connection_choice(args, snap)?.flatten();
    let context_size = size(args, "context_size")?.flatten();
    let builtins_off = builtins_choice(args, &[])?.unwrap_or_default();
    let template = StoredTemplate {
        id: snap.new_id.clone(),
        name: name.to_owned(),
        persona,
        persona_prompt: prompt,
        icon: None,
        connection_id: connection.as_ref().map(|(id, _)| id.clone()),
        model: connection.map(|(_, model)| model),
        builtins_off,
        context_size,
        effort: None,
        created_at: snap.now,
        updated_at: snap.now,
    };
    let summary = summary(
        t("cfg_create_template").replace("{name}", name),
        template_lines(snap, &template, t),
    );
    Ok(Outcome::Change {
        change: Box::new(Change::CreateTemplate(template)),
        summary,
    })
}

fn update_template(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let name = text(args, "name")
        .unwrap_or_default()
        .trim_start_matches('@');
    let before = find_template(snap, name)?;
    let mut after = before.clone();
    if let Some(new_name) = text(args, "new_name").filter(|new| !new.is_empty() && *new != name) {
        let new_name = new_name.trim_start_matches('@');
        check_template_name(snap, new_name, Some(&before.id))?;
        after.name = new_name.to_owned();
    }
    if let Some((persona, prompt)) = instructions_choice(args, snap)? {
        after.persona = persona;
        after.persona_prompt = prompt;
    }
    if let Some(connection) = connection_choice(args, snap)? {
        after.connection_id = connection.as_ref().map(|(id, _)| id.clone());
        after.model = connection.map(|(_, model)| model);
    }
    if let Some(size) = size(args, "context_size")? {
        after.context_size = size;
    }
    if let Some(off) = builtins_choice(args, &before.builtins_off)? {
        after.builtins_off = off;
    }
    let mut lines = Vec::new();
    lines.extend(changed(
        t("cfg_field_name"),
        before.name.clone(),
        after.name.clone(),
    ));
    let connection = |template: &StoredTemplate| {
        connection_text(
            snap,
            &template.connection_id.clone().zip(template.model.clone()),
            t,
        )
    };
    lines.extend(changed(
        t("cfg_field_connection"),
        connection(before),
        connection(&after),
    ));
    let persona = |template: &StoredTemplate| {
        template
            .persona
            .clone()
            .unwrap_or_else(|| t("cfg_value_none"))
    };
    lines.extend(changed(
        t("cfg_field_persona"),
        persona(before),
        persona(&after),
    ));
    if before.persona_prompt != after.persona_prompt {
        lines.push((
            t("cfg_field_instructions"),
            if after.persona_prompt.is_empty() {
                t("cfg_value_none")
            } else {
                first_lines(&after.persona_prompt, 600)
            },
        ));
    }
    lines.extend(changed(
        t("cfg_field_context"),
        size_text(before.context_size, t),
        size_text(after.context_size, t),
    ));
    lines.extend(changed(
        t("cfg_field_builtins"),
        builtins_text(&before.builtins_off, t),
        builtins_text(&after.builtins_off, t),
    ));
    if lines.is_empty() {
        return Err(format!(
            "エージェント定義 {name} は変わりません。変更する項目を指定してください。"
        ));
    }
    after.updated_at = snap.now.max(before.updated_at);
    let summary = summary(t("cfg_update_template").replace("{name}", name), lines);
    Ok(Outcome::Change {
        change: Box::new(Change::UpdateTemplate(after)),
        summary,
    })
}

fn delete_template(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let name = text(args, "name")
        .unwrap_or_default()
        .trim_start_matches('@');
    let template = find_template(snap, name)?;
    let summary = summary(
        t("cfg_delete_template").replace("{name}", name),
        template_lines(snap, template, t),
    );
    Ok(Outcome::Change {
        change: Box::new(Change::DeleteTemplate {
            id: template.id.clone(),
        }),
        summary,
    })
}

// ---- 接続 ----

fn kind_arg(args: &Value) -> Result<ProviderKind, String> {
    let kind = text(args, "kind").unwrap_or_default();
    ProviderKind::ALL
        .into_iter()
        .find(|candidate| {
            candidate.id().eq_ignore_ascii_case(kind)
                || candidate.label().eq_ignore_ascii_case(kind)
        })
        .ok_or_else(|| {
            format!(
                "接続の種類 {kind} はありません。種類: {}",
                ProviderKind::ALL
                    .iter()
                    .map(|kind| kind.id())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// 接続の名前・接続先・設定フォルダ・エフォートの引数を、プロフィールに当てます。
fn apply_profile_args(args: &Value, profile: &mut ConnectionProfile) -> Result<(), String> {
    if let Some(name) = text(args, "name").filter(|name| !name.is_empty()) {
        profile.name = name.chars().take(64).collect();
    }
    if let Some(url) = text(args, "base_url") {
        if profile.kind != ProviderKind::Compatible {
            return Err(
                "base_url は OpenAI 互換 API（compatible）の接続だけで使います。".to_owned(),
            );
        }
        profile.base_url = crate::provider::normalize_base_url(url).ok_or_else(|| {
            "base_url は http:// か https:// で始まる URL にしてください。".to_owned()
        })?;
    }
    if let Some(dir) = text(args, "claude_dir") {
        if profile.kind != ProviderKind::Claude {
            return Err("claude_dir は Claude Code（claude）の接続だけで使います。".to_owned());
        }
        profile.claude_dir = crate::provider::claude_dir(dir)
            .map_err(|()| {
                "claude_dir は絶対パスか ~/ で始まるパスを指定してください（空欄の場合は CLI の既定）。"
                    .to_owned()
            })?
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    Ok(())
}

/// 同じ Claude Code の設定フォルダ（同じログイン）の接続と、2 つ目の Codex を断ります。
fn check_duplicate(snap: &Snapshot, profile: &ConnectionProfile) -> Result<(), String> {
    let same = snap.settings.connections.iter().find(|other| {
        other.id != profile.id
            && other.kind == profile.kind
            && match profile.kind {
                ProviderKind::Claude => other.claude_dir == profile.claude_dir,
                ProviderKind::Codex => true,
                _ => false,
            }
    });
    match (same, profile.kind) {
        (Some(other), ProviderKind::Claude) => Err(format!(
            "同じ設定フォルダの Claude Code の接続（{}）があります。別のサブスクリプションでログインするなら、claude_dir に別のフォルダ（例: ~/.claude-work）を指定してください。",
            other.name
        )),
        (Some(other), _) => Err(format!(
            "Codex の接続（{}）は既に存在します。Codex のログインは 1 つのため、2 つ目は追加できません。",
            other.name
        )),
        (None, _) => Ok(()),
    }
}

fn profile_lines(profile: &ConnectionProfile, t: Tr) -> Vec<(String, String)> {
    let mut lines = vec![
        (t("cfg_field_name"), profile.name.clone()),
        (t("cfg_field_kind"), profile.kind.label().to_owned()),
    ];
    if profile.kind == ProviderKind::Compatible {
        lines.push((t("cfg_field_base_url"), profile.base_url.clone()));
    }
    if profile.kind == ProviderKind::Claude {
        lines.push((
            t("cfg_field_claude_dir"),
            if profile.claude_dir.is_empty() {
                t("cfg_value_default")
            } else {
                profile.claude_dir.clone()
            },
        ));
    }
    lines
}

fn add_connection(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let kind = kind_arg(args)?;
    let mut profile = ConnectionProfile {
        id: snap.new_id.clone(),
        name: kind.label().to_owned(),
        kind,
        base_url: String::new(),
        claude_dir: String::new(),
        // 画面で足すときと同じく、まだ使っていない最初の色。
        color: crate::settings::ProfileColor::next_free(&snap.settings.connections),
        // Remote Control は、人が設定の画面で入れる（エージェントの設定のツールからは切のまま足す）。
        remote_control: false,
        cli_mcp: false,
        // 起動コマンドも、人が設定の画面で入れる（ツールの引数には無く、入れることも読むこともできない）。
        server: Default::default(),
    };
    apply_profile_args(args, &mut profile)?;
    if kind == ProviderKind::Compatible && profile.base_url.is_empty() {
        return Err("OpenAI 互換 API の接続には base_url（接続先の URL）が必要です。".to_owned());
    }
    check_duplicate(snap, &profile)?;
    let mut lines = profile_lines(&profile, t);
    let next = if kind.uses_cli() {
        "cfg_next_login"
    } else if kind.accepts_key() {
        "cfg_next_key"
    } else {
        "cfg_next_none"
    };
    lines.push((t("cfg_field_next"), t(next)));
    let summary = summary(
        t("cfg_add_connection").replace("{name}", &profile.name),
        lines,
    );
    Ok(Outcome::Change {
        change: Box::new(Change::AddConnection(profile)),
        summary,
    })
}

fn update_connection(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let query = text(args, "connection").unwrap_or_default();
    let before = find_connection(snap.settings, query)?;
    let mut after = before.clone();
    apply_profile_args(args, &mut after)?;
    check_duplicate(snap, &after)?;
    let before_lines = profile_lines(before, t);
    let lines: Vec<(String, String)> = profile_lines(&after, t)
        .into_iter()
        .zip(before_lines)
        .filter_map(|((label, now), (_, was))| changed(label, was, now))
        .collect();
    if lines.is_empty() {
        return Err(format!(
            "接続 {} は変わりません。変更する項目を指定してください。",
            before.name
        ));
    }
    let summary = summary(
        t("cfg_update_connection").replace("{name}", &before.name),
        lines,
    );
    Ok(Outcome::Change {
        change: Box::new(Change::UpdateConnection(after)),
        summary,
    })
}

fn remove_connection(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let query = text(args, "connection").unwrap_or_default();
    let profile = find_connection(snap.settings, query)?;
    if let Some(busy) = snap.members.iter().find(|member| {
        member.busy
            && member
                .connection
                .as_ref()
                .is_some_and(|(id, _)| id == &profile.id)
    }) {
        return Err(format!(
            "@{} がこの接続で作業中のため、削除できません。作業が終わってから、もう一度試してください。",
            busy.name
        ));
    }
    let mut lines = profile_lines(profile, t);
    let templates: Vec<&str> = snap
        .templates
        .iter()
        .filter(|template| template.connection_id.as_deref() == Some(profile.id.as_str()))
        .map(|template| template.name.as_str())
        .collect();
    if !templates.is_empty() {
        lines.push((t("cfg_field_templates_using"), templates.join(", ")));
    }
    let summary = summary(
        format!(
            "{}\n{}",
            t("cfg_remove_connection").replace("{name}", &profile.name),
            t("cfg_remove_connection_note")
        ),
        lines,
    );
    Ok(Outcome::Change {
        change: Box::new(Change::RemoveConnection {
            id: profile.id.clone(),
        }),
        summary,
    })
}

// ---- アプリ全体の設定 ----

fn update_app_settings(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let settings = snap.settings;
    let mut change = AppChange::default();
    let mut lines = Vec::new();
    let default_profile = settings
        .provider
        .as_deref()
        .and_then(|id| settings.connections.iter().find(|p| p.id == id))
        .or_else(|| settings.connections.first());
    let connection = text(args, "default_connection").filter(|query| !query.is_empty());
    let model = text(args, "default_model");
    if connection.is_some() || model.is_some() {
        let profile = match connection {
            Some(query) => find_connection(settings, query)?,
            None => default_profile.ok_or("接続がまだありません。".to_owned())?,
        };
        let model = model.unwrap_or_default();
        if !model.is_empty() {
            check_model(snap, profile, model)?;
        }
        let before = format!(
            "{} / {}",
            default_profile.map_or("-", |p| p.name.as_str()),
            snap.default_model
        );
        let after = format!("{} / {model}", profile.name);
        if let Some(line) = changed(t("cfg_field_default"), before, after) {
            lines.push(line);
            change.default = Some((profile.id.clone(), model.to_owned()));
        }
    }
    // 既定のエフォート。既定の接続（変えるならその後の接続）の種類で選べる値だけ。
    if let Some(effort) = text(args, "default_effort") {
        let profile = match &change.default {
            Some((id, _)) => settings.connections.iter().find(|p| &p.id == id),
            None => default_profile,
        }
        .ok_or("接続がまだありません。".to_owned())?;
        let after = if effort.is_empty() || effort.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(
                crate::provider::clean_effort(profile.kind, effort).ok_or_else(|| {
                    format!(
                        "エフォート {effort} は {} では選択できません。選択できる値: {}",
                        profile.kind.label(),
                        crate::provider::efforts(profile.kind).join(", ")
                    )
                })?,
            )
        };
        let shown =
            |effort: &Option<String>| effort.clone().unwrap_or_else(|| t("cfg_value_default"));
        if let Some(line) = changed(t("default_effort"), shown(&settings.effort), shown(&after)) {
            lines.push(line);
            change.effort = Some(after);
        }
    }
    if let Some(value) = args.get("auto_compact").filter(|value| !value.is_null()) {
        let percent = value
            .as_u64()
            .and_then(|percent| u8::try_from(percent).ok())
            .filter(|percent| crate::compact::AUTO_PERCENTS.contains(percent))
            .ok_or("auto_compact は 0・40・60・80 のいずれかを指定してください。".to_owned())?;
        let text = |percent: u8| {
            if percent == 0 {
                t("auto_compact_off")
            } else {
                format!("{percent}%")
            }
        };
        if let Some(line) = changed(
            t("auto_compact"),
            text(settings.auto_compact),
            text(percent),
        ) {
            lines.push(line);
            change.auto_compact = Some(percent);
        }
    }
    if let Some(window) = size(args, "context_window")?
        && let Some(line) = changed(
            t("context_window"),
            size_text(settings.context_window, t),
            size_text(window, t),
        )
    {
        lines.push(line);
        change.context_window = Some(window);
    }
    let on = |on: bool| {
        if on {
            t("cfg_value_on")
        } else {
            t("cfg_value_off")
        }
    };
    if let Some(value) = flag(args, "notifications")?
        && let Some(line) = changed(
            t("cfg_field_notifications"),
            on(settings.notifications),
            on(value),
        )
    {
        lines.push(line);
        change.notifications = Some(value);
    }
    if let Some(value) = flag(args, "plain_notices")?
        && let Some(line) = changed(
            t("notifications_plain"),
            on(settings.plain_notices),
            on(value),
        )
    {
        lines.push(line);
        change.plain_notices = Some(value);
    }
    if let Some(language) = text(args, "language") {
        if !crate::settings::LANGUAGES.contains(&language) {
            return Err("language は system・ja・en のいずれかを指定してください。".to_owned());
        }
        if let Some(line) = changed(
            t("language"),
            settings.language.clone(),
            language.to_owned(),
        ) {
            lines.push(line);
            change.language = Some(language.to_owned());
        }
    }
    if lines.is_empty() {
        return Err(
            "変更される設定がありません。get_app_settings で現在の値を確認してください。"
                .to_owned(),
        );
    }
    Ok(Outcome::Change {
        change: Box::new(Change::AppSettings(change)),
        summary: summary(t("cfg_update_app_settings"), lines),
    })
}

// ---- チャンネルのエージェント ----

fn configure_agent(args: &Value, snap: &Snapshot, t: Tr) -> Result<Outcome, String> {
    let name = text(args, "name")
        .unwrap_or_default()
        .trim_start_matches('@');
    let Some(member) = snap.members.iter().find(|member| member.name == name) else {
        let names: Vec<&str> = snap.members.iter().map(|m| m.name.as_str()).collect();
        return Err(format!(
            "チャンネルに @{name} はいません。メンバー: {}",
            names.join(", ")
        ));
    };
    if member.busy {
        return Err(format!(
            "@{name} は作業中のため、設定を変更できません。作業が終わってから、もう一度試してください（自分の設定は、自分の作業中は変更できません）。"
        ));
    }
    let connection = connection_choice(args, snap)?;
    let context_size = size(args, "context_size")?;
    let builtins_off = builtins_choice(args, &member.builtins_off)?;
    let mut lines = Vec::new();
    let mut change = Change::ConfigureAgent {
        key: member.key.clone(),
        connection: None,
        context_size: None,
        builtins_off: None,
    };
    if let Change::ConfigureAgent {
        connection: set_connection,
        context_size: set_size,
        builtins_off: set_off,
        ..
    } = &mut change
    {
        if let Some(connection) = connection
            && let Some(line) = changed(
                t("cfg_field_connection"),
                connection_text(snap, &member.connection, t),
                connection_text(snap, &connection, t),
            )
        {
            lines.push(line);
            *set_connection = Some(connection);
        }
        if let Some(size) = context_size
            && let Some(line) = changed(
                t("cfg_field_context"),
                size_text(member.context_size, t),
                size_text(size, t),
            )
        {
            lines.push(line);
            *set_size = Some(size);
        }
        if let Some(off) = builtins_off
            && let Some(line) = changed(
                t("cfg_field_builtins"),
                builtins_text(&member.builtins_off, t),
                builtins_text(&off, t),
            )
        {
            lines.push(line);
            *set_off = Some(off);
        }
    }
    if lines.is_empty() {
        return Err(format!(
            "@{name} の設定は変わりません。変更する項目を指定してください。"
        ));
    }
    Ok(Outcome::Change {
        change: Box::new(change),
        summary: summary(t("cfg_configure_agent").replace("{name}", name), lines),
    })
}

// ---- ツールの定義 ----

pub(crate) fn definitions() -> Vec<Value> {
    let connection = json!({"type":"string","description":"Connection to use: its name, its id, or its kind (claude, codex, openai, gemini, ollama, compatible) when only one connection of that kind exists. Use \"default\" to follow the app's default connection. See list_connections."});
    let model = json!({"type":"string","description":"Model to use with the connection, from the model list that list_connections shows. Required with connection unless connection is \"default\"."});
    let context = json!({"type":"integer","description":"Context window size in tokens (1000 or more) to fix by hand, or 0 to go back to automatic."});
    let web =
        json!({"type":"boolean","description":"Whether the provider's own web search is on."});
    let image = json!({"type":"boolean","description":"Whether the provider's own image generation is on."});
    let confirm = " The user is asked to allow the change on a permission card first; this call does not wait. If they allow it, call this tool again with exactly the same arguments and the change is made once.";
    let no_secret = " Never ask the user for an API key, token or password and never put one in arguments or messages: the user types keys and logs in to CLIs themselves in tanacode-ex's settings window.";
    vec![
        function(
            "list_templates",
            "List the agent definitions (templates in these tools) registered in tanacode-ex, shown to the user as \"Agent definitions\" (「エージェント定義」 in Japanese); to the user, \"agents\" are the ones working in channels. Shows: name, connection and model, persona, context size, provider tools and the start of the instructions. Give name to read one definition's full instructions. Agent definitions are app-wide and are copied when an agent is created from them in a channel (create_agent with template).",
            json!({"name":{"type":"string","description":"Name of the agent definition to read in full. Optional."}}),
            &[],
        ),
        function(
            "list_connections",
            "List the connections registered in tanacode-ex (Claude Code subscriptions, Codex, OpenAI, Gemini, Ollama, OpenAI-compatible APIs): name, id, kind, settings, whether each is ready (key saved, CLI logged in) and the models it offers, plus the default connection and model. No secrets are shown.",
            json!({}),
            &[],
        ),
        function(
            "get_app_settings",
            "Read tanacode-ex's app-wide settings: the default connection and model, automatic compaction, context window limit, notifications and language (which update_app_settings can change), and read-only ones such as the permission mode and the always-allowed tools.",
            json!({}),
            &[],
        ),
        function(
            "get_app_update",
            "Read tanacode-ex's version and whether a newer version is ready to install: update is not_managed (not installed with Homebrew, so the app cannot update itself), checking, latest, downloading, ready (new_version is downloaded and is installed by restart_app) or check_failed.",
            json!({}),
            &[],
        ),
        function(
            "create_template",
            &format!(
                "Create a new agent definition in tanacode-ex. Channels can then create agents from it with create_agent and template.{confirm}"
            ),
            json!({
                "name":{"type":"string","description":"Agent definition name: 1 to 32 letters, digits, hyphens or underscores, not used by another agent definition. Agents made from it are named after it."},
                "instructions":{"type":"string","description":"Instructions (system prompt) for agents made from the definition: their role, how they work. Optional; do not combine with persona."},
                "persona":{"type":"string","description":"Name of a persona from the workspace's .tanacode/agents or .claude/agents to use as the instructions. Optional; do not combine with instructions."},
                "connection":connection,
                "model":model,
                "context_size":context,
                "web_search":web,
                "image_generation":image
            }),
            &["name"],
        ),
        function(
            "update_template",
            &format!(
                "Change an agent definition: its name, instructions, connection and model, context size or provider tools. Agents already created from it do not change.{confirm}"
            ),
            json!({
                "name":{"type":"string","description":"Name of the agent definition to change."},
                "new_name":{"type":"string","description":"New name. Optional."},
                "instructions":{"type":"string","description":"New instructions, replacing the old ones whole. Optional; do not combine with persona."},
                "persona":{"type":"string","description":"Name of a workspace persona to use as the instructions instead. Optional."},
                "connection":connection,
                "model":model,
                "context_size":context,
                "web_search":web,
                "image_generation":image
            }),
            &["name"],
        ),
        function(
            "delete_template",
            &format!(
                "Delete an agent definition. Agents already created from it stay as they are.{confirm}"
            ),
            json!({"name":{"type":"string","description":"Name of the agent definition to delete."}}),
            &["name"],
        ),
        function(
            "add_connection",
            &format!(
                "Add a connection to tanacode-ex, for example Codex when only Claude Code is connected, or a second Claude Code subscription with its own config folder. This only creates the connection; afterwards the settings window opens so the user can type the API key (saved in the OS keychain) or log in to the CLI themselves.{no_secret}{confirm}"
            ),
            json!({
                "kind":{"type":"string","enum":["claude","codex","openai","gemini","ollama","compatible"],"description":"Kind of connection."},
                "name":{"type":"string","description":"Name shown in the app, such as \"Claude (work)\". Optional; the default is the kind's name."},
                "base_url":{"type":"string","description":"Endpoint URL of an OpenAI-compatible API (kind compatible only, required there), such as https://openrouter.ai/api/v1."},
                "claude_dir":{"type":"string","description":"Claude Code config folder (kind claude only), absolute or starting with ~/. Each folder has its own login, so use a new folder such as ~/.claude-work for another Claude subscription. Optional; empty means the CLI's default ~/.claude."}
            }),
            &["kind"],
        ),
        function(
            "update_connection",
            &format!(
                "Change a connection's name, endpoint URL or Claude Code config folder. Keys and logins cannot be changed here.{no_secret}{confirm}"
            ),
            json!({
                "connection":{"type":"string","description":"Connection to change: its name, id, or kind when only one of that kind exists."},
                "name":{"type":"string","description":"New name. Optional."},
                "base_url":{"type":"string","description":"New endpoint URL (compatible only). Optional."},
                "claude_dir":{"type":"string","description":"New Claude Code config folder (claude only). Optional; empty for the CLI's default."}
            }),
            &["connection"],
        ),
        function(
            "remove_connection",
            &format!(
                "Remove a connection (and its saved key). Agents that used it go back to the default connection.{confirm}"
            ),
            json!({"connection":{"type":"string","description":"Connection to remove: its name, id, or kind when only one of that kind exists."}}),
            &["connection"],
        ),
        function(
            "update_app_settings",
            &format!(
                "Change tanacode-ex's app-wide settings. Give only what should change. The permission mode, always-allowed tools, remote access and 1Password links cannot be changed here; the user changes them in the settings window.{confirm}"
            ),
            json!({
                "default_connection":{"type":"string","description":"Default connection for new agents and agents without their own connection: name, id or kind."},
                "default_model":{"type":"string","description":"Default model of that connection."},
                "default_effort":{"type":"string","description":"Default reasoning effort for that model (for claude and codex: low, medium, high, xhigh or max), or \"default\" for the model's default. Agents without their own effort use it."},
                "auto_compact":{"type":"integer","enum":[0,40,60,80],"description":"Context usage percentage at which automatic compaction starts; 0 turns it off."},
                "context_window":{"type":"integer","description":"Upper limit of the context window in tokens (1000 or more), or 0 for the per-connection default."},
                "notifications":{"type":"boolean","description":"Whether to show OS notifications."},
                "plain_notices":{"type":"boolean","description":"Whether to also notify plain \"work finished\" without a report."},
                "language":{"type":"string","enum":["system","ja","en"],"description":"Language of the app's screens."}
            }),
            &[],
        ),
        function(
            "configure_agent",
            &format!(
                "Change the connection and model, context size or provider tools of an agent in your channel (not an agent definition). You cannot change an agent while it is working, including yourself.{confirm}"
            ),
            json!({
                "name":{"type":"string","description":"Name of the agent in your channel, without the leading @."},
                "connection":connection,
                "model":model,
                "context_size":context,
                "web_search":web,
                "image_generation":image
            }),
            &["name"],
        ),
        function(
            "restart_app",
            &format!(
                "Restart tanacode-ex, installing the new version first if one is ready (see get_app_update). Agents that are working, including you, are not killed: each stops after the tool it is running, the app restarts, and each continues from where it stopped. Use it when the user asks to restart or update the app. After the restart is accepted, end your turn; you are sent a message to continue after the restart.{confirm}"
            ),
            json!({}),
            &[],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(key: &str) -> String {
        key.to_owned()
    }

    fn profile(id: &str, name: &str, kind: ProviderKind) -> ConnectionProfile {
        ConnectionProfile {
            id: id.to_owned(),
            name: name.to_owned(),
            kind,
            base_url: String::new(),
            claude_dir: String::new(),
            color: crate::settings::ProfileColor::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        }
    }

    fn settings() -> Settings {
        Settings {
            connections: vec![profile("c1", "Claude", ProviderKind::Claude)],
            provider: Some("c1".to_owned()),
            ..Settings::default()
        }
    }

    fn template(name: &str) -> StoredTemplate {
        StoredTemplate {
            id: format!("t-{name}"),
            name: name.to_owned(),
            persona: None,
            persona_prompt: "コードを読む".to_owned(),
            icon: None,
            connection_id: None,
            model: None,
            builtins_off: Vec::new(),
            context_size: None,
            effort: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    fn snapshot<'a>(settings: &'a Settings, templates: &'a [StoredTemplate]) -> Snapshot<'a> {
        let mut states = HashMap::new();
        states.insert(
            "c1".to_owned(),
            ConnectionState {
                ready: true,
                logged_in: Some(true),
                models: Some(Ok(vec!["opus".to_owned(), "sonnet".to_owned()])),
            },
        );
        Snapshot {
            update: UpdateView {
                current: "0.1.0".to_owned(),
                status: Some(crate::app_update::Status::Ready("0.2.0".to_owned())),
            },
            settings,
            default_model: "sonnet",
            templates,
            members: vec![
                MemberView {
                    key: "a1".to_owned(),
                    name: "master".to_owned(),
                    busy: true,
                    connection: None,
                    context_size: None,
                    builtins_off: Vec::new(),
                },
                MemberView {
                    key: "a2".to_owned(),
                    name: "reviewer".to_owned(),
                    busy: false,
                    connection: None,
                    context_size: None,
                    builtins_off: Vec::new(),
                },
            ],
            states,
            personas: Vec::new(),
            new_id: "new".to_owned(),
            now: 10,
        }
    }

    fn expect_change(outcome: Result<Outcome, String>) -> (Change, String) {
        match outcome {
            Ok(Outcome::Change { change, summary }) => (*change, summary),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn アプリの設定には外したツールの群を見せる() {
        let mut settings = settings();
        let line = |settings: &Settings| {
            app_settings(&snapshot(settings, &[]))
                .lines()
                .find(|line| line.contains("エージェントに渡さないツールの群"))
                .unwrap()
                .to_owned()
        };
        assert!(line(&settings).ends_with(": なし"), "{}", line(&settings));
        crate::tool_groups::set(
            &mut settings.tool_groups_off,
            crate::tool_groups::ToolGroup::Browser,
            false,
        );
        assert!(
            line(&settings).ends_with(": browser"),
            "{}",
            line(&settings)
        );
    }

    #[test]
    fn テンプレを作る変更は接続とモデルを確かめる() {
        let settings = settings();
        let snap = snapshot(&settings, &[]);
        let args = json!({"name":"reviewer","instructions":"PR を読む","connection":"claude","model":"opus","context_size":500000,"web_search":false});
        let (change, summary) = expect_change(plan("create_template", &args, &snap, &t));
        let Change::CreateTemplate(template) = change else {
            panic!()
        };
        assert_eq!(template.connection_id.as_deref(), Some("c1"));
        assert_eq!(template.model.as_deref(), Some("opus"));
        assert_eq!(template.context_size, Some(500_000));
        assert_eq!(template.builtins_off, vec!["web_search".to_owned()]);
        assert!(summary.starts_with("cfg_create_template"));
        assert!(summary.contains("Claude / opus"));
        let bad = json!({"name":"x","connection":"claude","model":"gpt-5"});
        assert!(
            plan("create_template", &bad, &snap, &t)
                .unwrap_err()
                .contains("opus, sonnet")
        );
        let no_model = json!({"name":"x","connection":"claude"});
        assert!(plan("create_template", &no_model, &snap, &t).is_err());
    }

    #[test]
    fn テンプレの名前は重ならず_直すと前後を出す() {
        let settings = settings();
        let templates = [template("reviewer"), template("tester")];
        let snap = snapshot(&settings, &templates);
        let taken = json!({"name":"tester"});
        assert!(plan("create_template", &taken, &snap, &t).is_err());
        let rename = json!({"name":"reviewer","new_name":"tester"});
        assert!(plan("update_template", &rename, &snap, &t).is_err());
        let args = json!({"name":"reviewer","new_name":"critic","context_size":0,"image_generation":false});
        let (change, summary) = expect_change(plan("update_template", &args, &snap, &t));
        let Change::UpdateTemplate(after) = change else {
            panic!()
        };
        assert_eq!(after.id, "t-reviewer");
        assert_eq!(after.name, "critic");
        assert!(summary.contains("reviewer → critic"));
        assert!(!summary.contains("cfg_field_context"));
        let same = json!({"name":"reviewer","context_size":0});
        assert!(plan("update_template", &same, &snap, &t).is_err());
    }

    #[test]
    fn 秘密らしい引数は値を返さずに断る() {
        let settings = settings();
        let snap = snapshot(&settings, &[]);
        let args = json!({"kind":"openai","api_key":"sk-secret-123"});
        let error = plan("add_connection", &args, &snap, &t).unwrap_err();
        assert!(!error.contains("sk-secret-123"));
        assert!(error.contains("設定画面"));
    }

    #[test]
    fn 接続は枠だけ作り_同じログインの重なりを断る() {
        let settings = settings();
        let snap = snapshot(&settings, &[]);
        let same = json!({"kind":"claude"});
        assert!(plan("add_connection", &same, &snap, &t).is_err());
        let work =
            json!({"kind":"claude","name":"Claude（仕事）","claude_dir":"/Users/me/.claude-work"});
        let (change, summary) = expect_change(plan("add_connection", &work, &snap, &t));
        let Change::AddConnection(profile) = change else {
            panic!()
        };
        assert_eq!(profile.claude_dir, "/Users/me/.claude-work");
        assert!(summary.contains("cfg_next_login"));
        let codex = json!({"kind":"codex"});
        let (change, _) = expect_change(plan("add_connection", &codex, &snap, &t));
        assert!(matches!(change, Change::AddConnection(ref p) if p.kind == ProviderKind::Codex));
        let compatible = json!({"kind":"compatible"});
        assert!(plan("add_connection", &compatible, &snap, &t).is_err());
    }

    #[test]
    fn 二つ目の_codex_は足せない() {
        let mut settings = settings();
        settings
            .connections
            .push(profile("x1", "Codex", ProviderKind::Codex));
        let snap = snapshot(&settings, &[]);
        assert!(plan("add_connection", &json!({"kind":"codex"}), &snap, &t).is_err());
    }

    #[test]
    fn 接続を消すときは使っているテンプレを添え_作業中なら断る() {
        let settings = settings();
        let mut using = template("reviewer");
        using.connection_id = Some("c1".to_owned());
        using.model = Some("opus".to_owned());
        let templates = [using];
        let mut snap = snapshot(&settings, &templates);
        let (change, summary) = expect_change(plan(
            "remove_connection",
            &json!({"connection":"Claude"}),
            &snap,
            &t,
        ));
        assert_eq!(
            change,
            Change::RemoveConnection {
                id: "c1".to_owned()
            }
        );
        assert!(summary.contains("reviewer"));
        snap.members[0].connection = Some(("c1".to_owned(), "opus".to_owned()));
        assert!(plan("remove_connection", &json!({"connection":"c1"}), &snap, &t).is_err());
    }

    #[test]
    fn アプリの設定は変わるものだけを並べる() {
        let settings = settings();
        let snap = snapshot(&settings, &[]);
        let args =
            json!({"default_model":"opus","auto_compact":60,"notifications":true,"language":"en"});
        let (change, summary) = expect_change(plan("update_app_settings", &args, &snap, &t));
        let Change::AppSettings(change) = change else {
            panic!()
        };
        assert_eq!(change.default, Some(("c1".to_owned(), "opus".to_owned())));
        assert_eq!(change.auto_compact, Some(60));
        assert_eq!(change.notifications, None);
        assert_eq!(change.language.as_deref(), Some("en"));
        assert!(!summary.contains("cfg_field_notifications"));
        assert!(
            plan(
                "update_app_settings",
                &json!({"auto_compact":50}),
                &snap,
                &t
            )
            .is_err()
        );
        assert!(
            plan(
                "update_app_settings",
                &json!({"notifications":true}),
                &snap,
                &t
            )
            .is_err()
        );
    }

    #[test]
    fn 作業中のエージェントは設定を変えない() {
        let settings = settings();
        let snap = snapshot(&settings, &[]);
        let busy = json!({"name":"master","connection":"claude","model":"opus"});
        assert!(plan("configure_agent", &busy, &snap, &t).is_err());
        let args =
            json!({"name":"@reviewer","connection":"claude","model":"opus","web_search":false});
        let (change, summary) = expect_change(plan("configure_agent", &args, &snap, &t));
        assert_eq!(
            change,
            Change::ConfigureAgent {
                key: "a2".to_owned(),
                connection: Some(Some(("c1".to_owned(), "opus".to_owned()))),
                context_size: None,
                builtins_off: Some(vec!["web_search".to_owned()]),
            }
        );
        assert!(summary.contains("cfg_value_default → Claude / opus"));
    }

    #[test]
    fn 更新の様子を読み_起動し直すときは用意できた版を入れ替える() {
        let settings = settings();
        let templates = [template("reviewer")];
        let mut snap = snapshot(&settings, &templates);
        let Ok(Outcome::Read(text)) = plan("get_app_update", &json!({}), &snap, &t) else {
            panic!()
        };
        let read: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(read["current_version"], "0.1.0");
        assert_eq!(read["update"], "ready");
        assert_eq!(read["new_version"], "0.2.0");
        let Ok(Outcome::Change { change, summary }) = plan("restart_app", &json!({}), &snap, &t)
        else {
            panic!()
        };
        assert_eq!(
            *change,
            Change::RestartApp {
                update: Some("0.2.0".to_owned())
            }
        );
        assert_eq!(summary, "cfg_restart\n\ncfg_restart_pause");
        // 許したあとの照らし合わせに使うので、待つ間に変わること（作業中のエージェントの数・新しい版の用意）で
        // カードの文が変わらない。
        snap.members
            .iter_mut()
            .for_each(|member| member.busy = false);
        let Ok(Outcome::Change { summary: idle, .. }) = plan("restart_app", &json!({}), &snap, &t)
        else {
            panic!()
        };
        assert_eq!(idle, summary);
        // 新しい版が無ければ（Homebrew で入れていない）、入れ替えずに起動し直す。
        snap.update.status = None;
        let Ok(Outcome::Read(text)) = plan("get_app_update", &json!({}), &snap, &t) else {
            panic!()
        };
        assert!(text.contains("\"update\":\"not_managed\""));
        let Ok(Outcome::Change { change, summary }) = plan("restart_app", &json!({}), &snap, &t)
        else {
            panic!()
        };
        assert_eq!(*change, Change::RestartApp { update: None });
        assert_eq!(summary, "cfg_restart\n\ncfg_restart_pause");
        assert!(is_write("restart_app") && !is_write("get_app_update"));
    }

    #[test]
    fn 読むツールは秘密を出さず_足せる種類を示す() {
        let settings = settings();
        let templates = [template("reviewer")];
        let snap = snapshot(&settings, &templates);
        let Ok(Outcome::Read(text)) = plan("list_connections", &json!({}), &snap, &t) else {
            panic!()
        };
        assert!(text.contains("ログイン済み"));
        assert!(text.contains("codex（Codex）"));
        let Ok(Outcome::Read(text)) =
            plan("list_templates", &json!({"name":"reviewer"}), &snap, &t)
        else {
            panic!()
        };
        assert!(text.contains("コードを読む"));
    }

    #[test]
    fn 定義の名前はツールの一覧と一致する() {
        let names: Vec<String> = definitions()
            .iter()
            .map(|definition| definition["function"]["name"].as_str().unwrap().to_owned())
            .collect();
        let expected: Vec<&str> = READ_TOOLS
            .iter()
            .chain(WRITE_TOOLS.iter())
            .copied()
            .collect();
        assert_eq!(names, expected);
    }
}
