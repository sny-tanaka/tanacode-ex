//! サブスクリプションの利用枠（5 時間枠・週の枠・モデル別の週の枠）。
//!
//! 利用枠があるのは、CLI で動く接続（Claude Code・Codex）だけです。API キーの接続（OpenAI・Gemini・互換 API）は、
//! 普通のキーで残高や上限を読む方法が無いので出しません。Ollama には枠がありません。
//!
//! 値は、CLI が自分で出すものだけを使います（tanacode-ex がログイン情報を使ってサーバーに聞くことはしません）。
//! - Claude Code: 応答の流れの `rate_limit_event`（5 時間枠・週の枠）、依頼の最初に聞く `get_usage`（モデル別を含む枠の一覧）、
//!   Claude Code が `/usage` を開いたときに `.claude.json` に残す控え（`cachedUsageUtilization`）。
//!   設定フォルダ（`CLAUDE_CONFIG_DIR`）ごとにログインが分かれるので、枠もフォルダごとに持ちます。
//! - Codex: CLI が会話ごとに書く記録（`sessions/…/rollout-….jsonl`）の `token_count` に載る `rate_limits`。
//!   Codex の接続はアカウントを分けないので、アカウントは 1 つです。全体の枠と、モデル別などの別枠（`limit_id`）は、
//!   届く時が違うので置き場を分け、読むとき（`get`）に合わせます。
//!
//! 値はデータ領域の `usage-limits.json` に残し、起動し直しても前の値を出します（受け取った時刻を添えて）。

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// 枠の長さ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    FiveHour,
    Week,
    /// モデル別の週の枠（サーバーが付けた表示名）。
    WeekModel(String),
    /// そのほかの長さ（分）。Codex が 5 時間・週以外の枠を返したとき。
    Minutes(u64),
    /// 名前の付いた、週でない長さの枠（Codex のモデル別などの別枠。届いた名前のまま出す）。長さ（分）は分かれば。
    Named {
        name: String,
        minutes: Option<u64>,
    },
}

impl Window {
    /// アカウント全体でなく、モデルなど一部だけにかかる枠の名前。アカウント全体の枠なら `None`。
    fn scope(&self) -> Option<&str> {
        match self {
            Self::FiveHour | Self::Week | Self::Minutes(_) => None,
            Self::WeekModel(name) | Self::Named { name, .. } => Some(name),
        }
    }
}

/// 5 時間・週の枠の長さ（分）。
const FIVE_HOUR_MINUTES: u64 = 5 * 60;
const WEEK_MINUTES: u64 = 7 * 24 * 60;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Limit {
    pub window: Window,
    /// 使った割合（0〜100）。
    pub percent: f32,
    /// 枠が戻る時刻（UNIX 秒）。分からなければ `None`。
    pub resets_at: Option<u64>,
}

impl Limit {
    /// いまの割合。戻る時刻を過ぎていれば 0。
    pub(crate) fn percent_at(&self, now: u64) -> f32 {
        if self.resets_at.is_some_and(|at| at <= now) {
            0.0
        } else {
            self.percent.clamp(0.0, 100.0)
        }
    }
}

/// 1 つのアカウントの利用枠。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Limits {
    /// 5 時間枠・週の枠・そのほかの長さの枠・モデル別の週の枠・名前の付いた枠の順。
    pub limits: Vec<Limit>,
    /// 受け取った時刻（UNIX 秒）。
    pub updated_at: u64,
    /// プランの名前（CLI が返したもの。例: max・plus）。
    pub plan: Option<String>,
}

/// 届いた知らせが、どこまでの枠を知っているか。知らせに無い枠が「もともと無い」のか「この知らせでは取れていない」
/// だけなのかを、これで見分けます（無い枠は前の値を消し、取れていない枠は前の値を残す）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Coverage {
    /// 届いた枠のことだけ（応答の流れの知らせ）。
    #[default]
    Partial,
    /// アカウント全体の枠（5 時間・週・そのほかの長さ）はすべて。名前の付いた枠（モデル別など）のことは分からない。
    Account,
    /// すべての枠の一覧。
    All,
}

/// 届いた知らせ。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Report {
    pub limits: Vec<Limit>,
    pub plan: Option<String>,
    pub coverage: Coverage,
    /// 知らせに載っていたが、割合を読めなかった枠。無くなったのではないので、前の値を残す。
    pub unread: Vec<Window>,
}

/// 利用枠の上限に当たって依頼が止まったこと。Provider のアダプターが CLI の出力から見分け、失敗の理由
/// （`anyhow::Error` の中身）として共通 Runtime へ渡します。Runtime は `hit_of` で型として取り出し、字では見分けません。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LimitHit {
    /// 枠が戻る時刻（UNIX 秒）。CLI が知らせず、残した枠からも分からなければ `None`。
    pub resets_at: Option<u64>,
    /// 当たった枠（分かれば）。
    pub window: Option<Window>,
    /// CLI が出した文（エラーの知らせにそのまま出す）。
    pub message: String,
}

impl std::fmt::Display for LimitHit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LimitHit {}

/// 失敗の理由が利用枠の上限なら、その中身。
pub(crate) fn hit_of(error: &anyhow::Error) -> Option<&LimitHit> {
    error.downcast_ref::<LimitHit>()
}

/// モデル別の枠と、アカウント全体の枠の関係。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelQuota {
    /// モデル別の枠は、全体の枠の内数（Claude Code）。どちらかを使い切れば、そのモデルは動かない。
    Within,
    /// モデル別の枠は、全体の枠と別（Codex）。別枠を持つモデルは、別枠だけで決まる。
    Separate,
}

/// 上限で止まったエージェントを再開する時刻の控えと、当たった枠。当たった枠を CLI が知らせないときに、残した枠のうち
/// 使い切った（100%）物から選びます。戻る時刻を過ぎた枠は見ません（もう戻っているので、当たった理由ではない）。
///
/// 左下に出す枠の全部ではなく、そのエージェントを止める枠だけを見ます（ほかのモデルの枠で、再開を何日も遅らせない）。
/// - アカウント全体の枠と、名前が `model` に合う枠。その中で、いちばん遅く戻る物（`quota` が `Separate` で、合う枠を
///   使い切っていれば、合う枠だけ）。
/// - `model` が分からなければ、アカウント全体の枠。それも使い切っていなければ、名前の付いた枠のうち、いちばん早く
///   戻る物（外れていても、もう一度当たって待ち直すだけで済む）。
pub(crate) fn exhausted_reset(
    limits: &Limits,
    now: u64,
    model: Option<&str>,
    quota: ModelQuota,
) -> Option<(u64, Window)> {
    let exhausted = limits.limits.iter().filter_map(|limit| {
        let at = limit.resets_at.filter(|at| *at > now)?;
        (limit.percent >= 100.0).then(|| (at, limit.window.clone()))
    });
    let (account, scoped): (Vec<_>, Vec<_>) =
        exhausted.partition(|(_, window)| window.scope().is_none());
    let latest = |items: Vec<(u64, Window)>| items.into_iter().max_by_key(|(at, _)| *at);
    let Some(model) = model else {
        return latest(account).or_else(|| scoped.into_iter().min_by_key(|(at, _)| *at));
    };
    let mut own: Vec<_> = scoped
        .into_iter()
        .filter(|(_, window)| {
            window
                .scope()
                .is_some_and(|scope| scope_covers(scope, model))
        })
        .collect();
    if quota == ModelQuota::Within || own.is_empty() {
        own.extend(account);
    }
    latest(own)
}

/// 枠の名前（サーバーの表示名。例: Fable・GPT-5.3-Codex-Spark）が、モデルの ID（例: claude-fable-5-2）の枠か。
/// 枠とモデルを結ぶ ID は届かないので、名前の語がどれも ID に含まれるかで見ます。
fn scope_covers(scope: &str, model: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let (scope, model) = (words(scope), words(model));
    !scope.is_empty() && scope.iter().all(|word| model.contains(word))
}

/// Codex の枠の置き場の名前（アカウントは 1 つ）。
pub(crate) const CODEX_KEY: &str = "codex";
/// 利用枠を残すファイル（データ領域の中）。
const FILE_NAME: &str = "usage-limits.json";
/// `get_usage` を聞き直す間隔の下限（秒）。サーバーに聞くので、設定フォルダごとにこの間隔に 1 回まで。
const ASK_INTERVAL_SECS: u64 = 5 * 60;

static STORE: Mutex<Option<HashMap<String, Limits>>> = Mutex::new(None);
static ASKED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Claude Code の設定フォルダごとの置き場の名前。`None` は CLI の既定のフォルダ。
pub(crate) fn claude_key(dir: Option<&Path>) -> String {
    match dir {
        Some(dir) => format!("claude:{}", dir.display()),
        None => "claude:".to_owned(),
    }
}

fn with_store<T>(f: impl FnOnce(&mut HashMap<String, Limits>) -> T) -> T {
    let mut guard = STORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let store = guard.get_or_insert_with(|| load(&file_path()));
    f(store)
}

/// いまの利用枠。Codex は、別枠（`codex_key`）も合わせて返します。
pub(crate) fn get(key: &str) -> Option<Limits> {
    with_store(|store| {
        if key == CODEX_KEY {
            codex_combined(store)
        } else {
            store.get(key).cloned()
        }
    })
}

/// 届いた知らせで置き換えます。知らせが知らない枠は前の値を残し、無いと分かった枠は消します（`Coverage`）。
/// 古い知らせは無視します。
pub(crate) fn update(key: &str, report: Report, at: u64) {
    if report.limits.is_empty() && report.coverage != Coverage::All {
        return;
    }
    let changed = with_store(|store| {
        let merged = merge(store.get(key), report, at)?;
        store.insert(key.to_owned(), merged);
        Some(save_json(store))
    });
    if let (Some(text), Some(path)) = (changed, file_path()) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    }
}

fn merge(before: Option<&Limits>, report: Report, at: u64) -> Option<Limits> {
    if before.is_some_and(|before| before.updated_at > at) {
        return None;
    }
    let arrived = |old: &Limit| {
        report
            .limits
            .iter()
            .any(|limit| same_window(&limit.window, &old.window))
    };
    let mut kept: Vec<Limit> = before
        .map(|before| {
            before
                .limits
                .iter()
                .filter(|old| !arrived(old))
                .filter(|old| {
                    let unread = &report.unread;
                    if unread.iter().any(|window| same_window(window, &old.window)) {
                        return true;
                    }
                    match (report.coverage, old.window.scope()) {
                        (Coverage::All, _) => false,
                        // 名前の付いた枠は、一覧を持たない知らせでは戻る時刻まで残す。
                        (_, Some(_)) => old.resets_at.is_none_or(|reset| reset > at),
                        (Coverage::Account, None) => false,
                        (Coverage::Partial, None) => true,
                    }
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut limits = report.limits;
    limits.append(&mut kept);
    limits.sort_by_key(|limit| order(&limit.window));
    Some(Limits {
        limits,
        updated_at: at,
        plan: report
            .plan
            .or_else(|| before.and_then(|before| before.plan.clone())),
    })
}

fn same_window(a: &Window, b: &Window) -> bool {
    match (a, b) {
        (Window::WeekModel(a), Window::WeekModel(b)) => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}

fn order(window: &Window) -> u8 {
    match window {
        Window::FiveHour => 0,
        Window::Week => 1,
        Window::Minutes(_) => 2,
        Window::WeekModel(_) => 3,
        Window::Named { .. } => 4,
    }
}

/// `get_usage` を聞いてよいか（前に聞いてから `ASK_INTERVAL_SECS` 経ったか）。聞くことにしたら時刻を覚えます。
pub(crate) fn should_ask(key: &str, now: u64) -> bool {
    let mut guard = ASKED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let asked = guard.get_or_insert_with(HashMap::new);
    if asked
        .get(key)
        .is_some_and(|at| now.saturating_sub(*at) < ASK_INTERVAL_SECS)
    {
        return false;
    }
    asked.insert(key.to_owned(), now);
    true
}

fn file_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    crate::settings::data_dir().map(|dir| dir.join(FILE_NAME))
}

fn load(path: &Option<PathBuf>) -> HashMap<String, Limits> {
    path.as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|value| from_json(&value))
        .unwrap_or_default()
}

fn save_json(store: &HashMap<String, Limits>) -> String {
    let accounts: serde_json::Map<String, Value> = store
        .iter()
        .map(|(key, limits)| {
            let rows: Vec<Value> = limits
                .limits
                .iter()
                .map(|limit| {
                    let (kind, value) = match &limit.window {
                        Window::FiveHour => ("five_hour", Value::Null),
                        Window::Week => ("week", Value::Null),
                        Window::WeekModel(model) => ("week_model", json!(model)),
                        Window::Minutes(minutes) => ("minutes", json!(minutes)),
                        Window::Named { name, minutes } => {
                            ("named", json!({"name": name, "minutes": minutes}))
                        }
                    };
                    json!({"kind": kind, "value": value, "percent": limit.percent, "resets_at": limit.resets_at})
                })
                .collect();
            (
                key.clone(),
                json!({"limits": rows, "updated_at": limits.updated_at, "plan": limits.plan}),
            )
        })
        .collect();
    serde_json::to_string_pretty(&Value::Object(accounts)).unwrap_or_default()
}

fn from_json(value: &Value) -> HashMap<String, Limits> {
    let Some(accounts) = value.as_object() else {
        return HashMap::new();
    };
    accounts
        .iter()
        .filter_map(|(key, account)| {
            let limits = account["limits"]
                .as_array()?
                .iter()
                .filter_map(|row| {
                    let window = match row["kind"].as_str()? {
                        "five_hour" => Window::FiveHour,
                        "week" => Window::Week,
                        "week_model" => Window::WeekModel(row["value"].as_str()?.to_owned()),
                        "minutes" => Window::Minutes(row["value"].as_u64()?),
                        "named" => Window::Named {
                            name: row["value"]["name"].as_str()?.to_owned(),
                            minutes: row["value"]["minutes"].as_u64(),
                        },
                        _ => return None,
                    };
                    Some(Limit {
                        window,
                        percent: row["percent"].as_f64()? as f32,
                        resets_at: row["resets_at"].as_u64(),
                    })
                })
                .collect();
            Some((
                key.clone(),
                Limits {
                    limits,
                    updated_at: account["updated_at"].as_u64()?,
                    plan: account["plan"].as_str().map(str::to_owned),
                },
            ))
        })
        .collect()
}

// ---- Claude Code ----

/// `get_usage` の制御の頼みの ID。
pub(crate) const CLAUDE_REQUEST_ID: &str = "tanacode-usage";

/// `get_usage` を聞く制御の頼み（1 行）。`skip_behaviors` を付けないと、CLI が手元の会話ログを毎回読んで集計します。
pub(crate) fn claude_request() -> String {
    let line = json!({
        "type": "control_request",
        "request_id": CLAUDE_REQUEST_ID,
        "request": {"subtype": "get_usage", "skip_behaviors": true},
    });
    format!("{line}\n")
}

/// 知らせの 1 つの枠を足します。割合を読めなければ、載っていたことだけを控えます（`Report::unread`）。
fn push_row(report: &mut Report, window: Window, percent: &Value, resets_at: Option<u64>) {
    match percent.as_f64() {
        Some(percent) => report.limits.push(Limit {
            window,
            percent: percent as f32,
            resets_at,
        }),
        None => report.unread.push(window),
    }
}

/// `get_usage` の答え（`control_response`）を読みます。利用枠の無いログイン（API キーなど）なら `None`。
/// 出す枠は Claude Code の `/usage` と同じです。モデル別の枠は、CLI が `/usage` の許可リストを通した `model_scoped` だけを
/// 使います（サーバーの生の一覧 `limits[]` には `/usage` に出ない行も混ざるので、読まない）。`seven_day_opus` は読まず、
/// `seven_day_sonnet` は Max・Team のときだけ読みます。
pub(crate) fn claude_usage_response(event: &Value) -> Option<Report> {
    let response = &event["response"];
    if response["request_id"].as_str() != Some(CLAUDE_REQUEST_ID)
        || response["subtype"].as_str() != Some("success")
    {
        return None;
    }
    let body = &response["response"];
    if body["rate_limits_available"] != true {
        return None;
    }
    let limits = &body["rate_limits"];
    let plan = body["subscription_type"].as_str().map(str::to_owned);
    // 欄があって `null` なら、その枠は無い。欄ごと無ければ、この答えでは分からない。
    let coverage = if limits.get("five_hour").is_none() || limits.get("seven_day").is_none() {
        Coverage::Partial
    } else if limits["model_scoped"].is_array() {
        Coverage::All
    } else {
        Coverage::Account
    };
    let mut report = Report {
        coverage,
        ..Report::default()
    };
    let mut add = |window: Window, value: &Value| {
        if value.is_object() {
            let resets_at = value["resets_at"]
                .as_str()
                .and_then(crate::scheduled::parse_iso);
            push_row(&mut report, window, &value["utilization"], resets_at);
        }
    };
    add(Window::FiveHour, &limits["five_hour"]);
    add(Window::Week, &limits["seven_day"]);
    let mut sonnet_named = false;
    for model in limits["model_scoped"].as_array().into_iter().flatten() {
        if let Some(name) = model["display_name"]
            .as_str()
            .filter(|name| !name.is_empty())
        {
            sonnet_named |= name.eq_ignore_ascii_case("sonnet");
            add(Window::WeekModel(name.to_owned()), model);
        }
    }
    if matches!(plan.as_deref(), Some("max" | "team") | None) && !sonnet_named {
        add(
            Window::WeekModel("Sonnet".to_owned()),
            &limits["seven_day_sonnet"],
        );
    }
    report.plan = plan;
    Some(report)
}

/// 応答の流れの `rate_limit_event` を読みます（使った割合は 0〜1、戻る時刻は秒）。
pub(crate) fn claude_rate_limit_event(event: &Value) -> Option<Report> {
    if event["type"] != "rate_limit_event" {
        return None;
    }
    let windows = &event["rate_limit_info"]["unifiedWindows"];
    let of = |window: Window, value: &Value| {
        Some(Limit {
            window,
            percent: (value["utilization"].as_f64()? * 100.0) as f32,
            resets_at: value["resetsAt"].as_u64(),
        })
    };
    let limits: Vec<Limit> = [
        of(Window::FiveHour, &windows["five_hour"]),
        of(Window::Week, &windows["seven_day"]),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!limits.is_empty()).then_some(Report {
        limits,
        ..Report::default()
    })
}

/// `rate_limit_event` が「断った」（`status: rejected`）なら、戻る時刻（秒）と当たった枠。
/// Claude Code は利用枠に当たると、この知らせと、`error: rate_limit` の付いた合成の発言を出してターンを終えます。
pub(crate) fn claude_rejected(event: &Value) -> Option<(Option<u64>, Option<Window>)> {
    let info = &event["rate_limit_info"];
    if event["type"] != "rate_limit_event" || info["status"] != "rejected" {
        return None;
    }
    let window = match info["rateLimitType"].as_str() {
        Some("five_hour") => Some(Window::FiveHour),
        Some(kind) if kind.starts_with("seven_day") => Some(Window::Week),
        _ => None,
    };
    Some((info["resetsAt"].as_u64().filter(|at| *at > 0), window))
}

/// Claude Code の `.claude.json` の場所（設定フォルダの中。既定ならホーム）。
fn claude_json(dir: Option<&Path>) -> Option<PathBuf> {
    match dir {
        Some(dir) => Some(dir.join(".claude.json")),
        None => std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .or_else(|| std::env::var_os("HOME").filter(|home| !home.is_empty()))
            .map(|dir| PathBuf::from(dir).join(".claude.json")),
    }
}

/// Claude Code が `/usage` を開いたときに残す控えを読みます。受け取った時刻（秒）を添えて返します。
/// 控えはサーバーの生の一覧で、`/usage` に出ない行も混ざります。モデル別の行は、`get_usage` の答え（許可リストを
/// 通した物）で前に見た枠（`known`）と同じ名前のときだけ使い、ほかの行は読みません。
fn claude_cache(json: &Value, known: Option<&Limits>) -> Option<(Report, u64)> {
    let cache = &json["cachedUsageUtilization"];
    let fetched = cache["fetchedAtMs"].as_u64()? / 1000;
    let rows = cache["utilization"]["limits"].as_array()?;
    let mut report = Report {
        coverage: Coverage::Account,
        ..Report::default()
    };
    for row in rows {
        let window = match row["kind"].as_str() {
            Some("session") => Window::FiveHour,
            Some("weekly_all") => Window::Week,
            Some("weekly_scoped") => {
                let Some(name) = row["scope"]["model"]["display_name"].as_str() else {
                    continue;
                };
                let window = Window::WeekModel(name.to_owned());
                let shown = known.is_some_and(|known| {
                    let mut limits = known.limits.iter();
                    limits.any(|limit| same_window(&limit.window, &window))
                });
                if !shown {
                    continue;
                }
                window
            }
            Some(_) => continue,
            // 何の枠か読めない行があれば、載っていない枠が無いとは言えない。
            None => {
                report.coverage = Coverage::Partial;
                continue;
            }
        };
        let resets_at = row["resets_at"]
            .as_str()
            .and_then(crate::scheduled::parse_iso);
        push_row(&mut report, window, &row["percent"], resets_at);
    }
    Some((report, fetched))
}

/// Claude Code の控えを読み、こちらの値より新しければ使います。
pub(crate) fn refresh_claude(dir: Option<&Path>) {
    let Some(text) = claude_json(dir).and_then(|path| std::fs::read_to_string(path).ok()) else {
        return;
    };
    let key = claude_key(dir);
    if let Some((report, at)) = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|json| claude_cache(&json, get(&key).as_ref()))
    {
        update(&key, report, at);
    }
}

// ---- Codex ----

/// Codex のアカウント全体の枠の ID（`limit_id`）。ほかの ID は、モデル別などの別の枠。
const CODEX_MAIN_LIMIT: &str = "codex";

/// `limit_id` ごとの置き場の名前。別枠は全体の枠と別の時に届くので、置き場（受け取った時刻）も分けます。
fn codex_key(limit_id: &str) -> String {
    if limit_id == CODEX_MAIN_LIMIT {
        CODEX_KEY.to_owned()
    } else {
        format!("{CODEX_KEY}:{limit_id}")
    }
}

/// アカウント全体の枠に、別枠を足した物。受け取った時刻とプランは全体の枠の物です（全体の枠が無ければ、いちばん
/// 新しい別枠の物）。全体の枠を受け取ったときにもう戻っていた別枠は、使わなくなった物なので足しません。
fn codex_combined(store: &HashMap<String, Limits>) -> Option<Limits> {
    let main = store.get(CODEX_KEY);
    let mut others: Vec<(&String, &Limits)> = store
        .iter()
        .filter(|(key, _)| {
            key.strip_prefix(CODEX_KEY)
                .is_some_and(|rest| rest.starts_with(':'))
        })
        .collect();
    others.sort_by_key(|(key, _)| *key);
    let newest = others.iter().map(|(_, limits)| *limits);
    let base = main.or_else(|| newest.max_by_key(|limits| limits.updated_at))?;
    let mut all = Limits {
        limits: main.map(|main| main.limits.clone()).unwrap_or_default(),
        ..base.clone()
    };
    let since = main.map_or(0, |main| main.updated_at);
    for (_, other) in others {
        let live = other.limits.iter();
        all.limits.extend(
            live.filter(|limit| limit.resets_at.is_none_or(|at| at > since))
                .cloned(),
        );
    }
    all.limits.sort_by_key(|limit| order(&limit.window));
    Some(all)
}

/// Codex の記録の 1 行（`token_count`）から、利用枠と、その `limit_id` を読みます。1 行に載るのは 1 つの
/// `limit_id` の枠だけで、その枠は `primary`・`secondary` ですべてです（プランが変わって無くなった枠を残さない）。
fn codex_rate_limits(line: &Value) -> Option<(&str, Report)> {
    if line["type"] != "event_msg" || line["payload"]["type"] != "token_count" {
        return None;
    }
    let limits = &line["payload"]["rate_limits"];
    let id = limits["limit_id"].as_str().unwrap_or(CODEX_MAIN_LIMIT);
    // アカウント全体の枠でなければ、その名前（無ければ ID）を付けて分ける。
    let name = (id != CODEX_MAIN_LIMIT).then(|| limits["limit_name"].as_str().unwrap_or(id));
    let mut report = Report {
        plan: limits["plan_type"].as_str().map(str::to_owned),
        coverage: Coverage::All,
        ..Report::default()
    };
    for value in [&limits["primary"], &limits["secondary"]] {
        if !value.is_object() {
            continue;
        }
        let Some(minutes) = value["window_minutes"].as_u64() else {
            // 何の枠か読めないので、載っていない枠が無いとは言えない。
            report.coverage = Coverage::Partial;
            continue;
        };
        let window = match (minutes, name) {
            (WEEK_MINUTES, Some(name)) => Window::WeekModel(name.to_owned()),
            (minutes, Some(name)) => Window::Named {
                name: name.to_owned(),
                minutes: Some(minutes),
            },
            (FIVE_HOUR_MINUTES, None) => Window::FiveHour,
            (WEEK_MINUTES, None) => Window::Week,
            (minutes, None) => Window::Minutes(minutes),
        };
        let resets_at = value["resets_at"].as_u64();
        push_row(&mut report, window, &value["used_percent"], resets_at);
    }
    (!report.limits.is_empty()).then_some((id, report))
}

/// 記録の中身から、`limit_id` ごとにいちばん新しい枠を、置き場の名前と受け取った時刻を添えて集めます。
/// 時刻は行に書かれた物です（ファイルの更新時刻は、枠と関わりの無い行でも進む）。行に無ければ `fallback`。
fn codex_latest(text: &str, fallback: u64) -> Vec<(String, Report, u64)> {
    let mut found: Vec<(String, Report, u64)> = Vec::new();
    let lines = text
        .lines()
        .rev()
        // 記録には会話の中身の大きな行もあるので、枠を載せる行だけを JSON として読む。
        .filter(|line| line.contains("\"rate_limits\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    for line in lines {
        let Some((id, report)) = codex_rate_limits(&line) else {
            continue;
        };
        let key = codex_key(id);
        if found.iter().any(|(seen, ..)| *seen == key) {
            continue;
        }
        let at = line["timestamp"]
            .as_str()
            .and_then(crate::scheduled::parse_iso)
            .unwrap_or(fallback);
        found.push((key, report, at));
    }
    found
}

/// 記録のファイルの最後の利用枠を読み、こちらの値より新しければ使います。
pub(crate) fn update_codex(file: &Path) {
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    let written = std::fs::metadata(file)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|time| time.as_secs())
        .unwrap_or_else(crate::store::now_secs);
    for (key, report, at) in codex_latest(&text, written) {
        update(&key, report, at);
    }
}

/// Codex の記録のうち、いちばん新しいものから利用枠を読みます（アプリの外で Codex を使ったあとにも新しくなる）。
pub(crate) fn refresh_codex(home: Option<&Path>) {
    if let Some(file) = home.and_then(|home| newest_rollout(&home.join("sessions"))) {
        update_codex(&file);
    }
}

/// `sessions/年/月/日/rollout-….jsonl` のうち、いちばん新しいもの。名前に日時が入るので、名前の順で決めます。
fn newest_rollout(sessions: &Path) -> Option<PathBuf> {
    let newest = |dir: &Path, file: bool| -> Option<PathBuf> {
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                if file {
                    path.extension().is_some_and(|ext| ext == "jsonl")
                } else {
                    path.is_dir()
                }
            })
            .max()
    };
    let year = newest(sessions, false)?;
    let month = newest(&year, false)?;
    let day = newest(&month, false)?;
    newest(&day, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 断った知らせから戻る時刻と枠を読む() {
        let event = json!({"type":"rate_limit_event","rate_limit_info":{
            "status":"rejected","resetsAt":1_800_000_000u64,"rateLimitType":"five_hour"}});
        assert_eq!(
            claude_rejected(&event),
            Some((Some(1_800_000_000), Some(Window::FiveHour)))
        );
        let week = json!({"type":"rate_limit_event","rate_limit_info":{
            "status":"rejected","rateLimitType":"seven_day_opus"}});
        assert_eq!(claude_rejected(&week), Some((None, Some(Window::Week))));
        let allowed =
            json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}});
        assert_eq!(claude_rejected(&allowed), None);
    }

    #[test]
    fn 使い切った枠のうち遅く戻る時刻を控えにする() {
        let limit = |window, percent, resets_at| Limit {
            window,
            percent,
            resets_at,
        };
        let limits = Limits {
            limits: vec![
                limit(Window::FiveHour, 100.0, Some(2_000)),
                limit(Window::Week, 100.0, Some(9_000)),
                limit(Window::WeekModel("Sonnet".into()), 50.0, Some(20_000)),
            ],
            ..Limits::default()
        };
        for quota in [ModelQuota::Within, ModelQuota::Separate] {
            let reset = |now| exhausted_reset(&limits, now, Some("claude-sonnet-5-6"), quota);
            assert_eq!(reset(1_000), Some((9_000, Window::Week)));
            // 戻る時刻を過ぎた枠は見ない。
            assert_eq!(reset(9_000), None);
        }
    }

    #[test]
    fn 枠の名前の語が全部モデルの_id_にあれば_そのモデルの枠() {
        assert!(scope_covers("Fable", "claude-fable-5-2[1m]"));
        assert!(scope_covers("Claude Fable 5", "claude-fable-5-2"));
        assert!(scope_covers("GPT-5.3-Codex-Spark", "gpt-5.3-codex-spark"));
        assert!(!scope_covers("GPT-5.3-Codex-Spark", "gpt-5.3-codex"));
        assert!(!scope_covers("Fable", "claude-opus-5-6"));
        assert!(!scope_covers("", "claude-opus-5-6"));
    }

    #[test]
    fn 上限の失敗は型で取り出せる() {
        let hit = LimitHit {
            resets_at: Some(5),
            window: None,
            message: "You've hit your limit".into(),
        };
        let error = anyhow::Error::new(hit.clone());
        assert_eq!(hit_of(&error), Some(&hit));
        assert_eq!(error.to_string(), "You've hit your limit");
        assert_eq!(hit_of(&anyhow::anyhow!("他の失敗")), None);
    }

    #[test]
    fn reads_claude_get_usage() {
        let event = json!({"type":"control_response","response":{"subtype":"success","request_id":CLAUDE_REQUEST_ID,"response":{
            "subscription_type":"max","rate_limits_available":true,
            "rate_limits":{
                "five_hour":{"utilization":42.0,"resets_at":"2026-12-14T18:00:00+00:00"},
                "seven_day":{"utilization":18.5,"resets_at":"2026-12-18T00:00:00Z"},
                "seven_day_sonnet":{"utilization":3.0,"resets_at":null},
                "model_scoped":[{"display_name":"Fable","utilization":7.0,"resets_at":null}]}}}});
        let report = claude_usage_response(&event).unwrap();
        assert_eq!(report.coverage, Coverage::All);
        assert_eq!(report.plan.as_deref(), Some("max"));
        assert_eq!(report.limits.len(), 4);
        assert_eq!(report.limits[0].window, Window::FiveHour);
        assert_eq!(
            report.limits[0].resets_at,
            crate::scheduled::parse_iso("2026-12-14T18:00:00Z")
        );
        assert_eq!(report.limits[2].window, Window::WeekModel("Fable".into()));
        assert_eq!(report.limits[3].window, Window::WeekModel("Sonnet".into()));
        let api_key = json!({"type":"control_response","response":{"subtype":"success","request_id":CLAUDE_REQUEST_ID,"response":{"rate_limits_available":false}}});
        assert_eq!(claude_usage_response(&api_key), None);
    }

    #[test]
    fn reads_claude_rate_limit_event() {
        let event = json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{
            "five_hour":{"utilization":0.25,"resetsAt":1_800_000_000u64},"seven_day":{"utilization":0.5}}}});
        let report = claude_rate_limit_event(&event).unwrap();
        assert_eq!(report.limits[0].percent, 25.0);
        assert_eq!(report.limits[0].resets_at, Some(1_800_000_000));
        assert_eq!(report.limits[1].percent, 50.0);
    }

    #[test]
    fn reads_claude_cache() {
        let json = json!({"cachedUsageUtilization":{"fetchedAtMs":1_700_000_000_000u64,"utilization":{"limits":[
            {"kind":"session","percent":12.0,"resets_at":"2026-12-14T18:00:00Z"},
            {"kind":"weekly_all","percent":30.0},
            {"kind":"weekly_scoped","percent":5.0,"scope":{"model":{"display_name":"Fable"}}}]}}});
        // モデル別の行は、公式の一覧（`get_usage` の `model_scoped`）で前に見た名前でなければ使わない。
        let (report, at) = claude_cache(&json, None).unwrap();
        assert_eq!(at, 1_700_000_000);
        assert_eq!(windows(&report.limits), [Window::FiveHour, Window::Week]);
        assert_eq!(report.coverage, Coverage::Account);
        let fable = Window::WeekModel("Fable".into());
        let known = Limits {
            limits: vec![Limit {
                window: fable.clone(),
                percent: 1.0,
                resets_at: None,
            }],
            ..Limits::default()
        };
        let (report, _) = claude_cache(&json, Some(&known)).unwrap();
        assert_eq!(
            windows(&report.limits),
            [Window::FiveHour, Window::Week, fable]
        );
        assert_eq!(report.limits[2].percent, 5.0);
    }

    #[test]
    fn 割合を読めない枠は_前の値を残す() {
        let limit = |window, percent| Limit {
            window,
            percent,
            resets_at: None,
        };
        let fable = Window::WeekModel("Fable".into());
        let before = Limits {
            limits: vec![
                limit(Window::FiveHour, 10.0),
                limit(Window::Week, 20.0),
                limit(fable.clone(), 30.0),
            ],
            ..Limits::default()
        };
        // 5 時間枠は無くなり（null）、週は届き、Fable は載っているが割合が無い。
        let event = json!({"response":{"subtype":"success","request_id":CLAUDE_REQUEST_ID,"response":{
            "subscription_type":"max","rate_limits_available":true,"rate_limits":{
                "five_hour":null,
                "seven_day":{"utilization":25.0,"resets_at":null},
                "model_scoped":[{"display_name":"Fable","utilization":null,"resets_at":null}]}}}});
        let report = claude_usage_response(&event).unwrap();
        assert_eq!(report.unread, std::slice::from_ref(&fable));
        let after = merge(Some(&before), report, 10).unwrap();
        assert_eq!(
            after.limits,
            [limit(Window::Week, 25.0), limit(fable, 30.0)]
        );
        // 控えと Codex の記録でも同じ。
        let cache = json!({"cachedUsageUtilization":{"fetchedAtMs":1_000,"utilization":{"limits":[
            {"kind":"session","percent":null},{"kind":"weekly_all","percent":30.0}]}}});
        let (report, _) = claude_cache(&cache, None).unwrap();
        assert_eq!(report.unread, [Window::FiveHour]);
        let line = json!({"type":"event_msg","payload":{"type":"token_count","rate_limits":{
            "primary":{"window_minutes":300},
            "secondary":{"used_percent":40.0,"window_minutes":10080}}}});
        let (_, report) = codex_rate_limits(&line).unwrap();
        assert_eq!(report.unread, [Window::FiveHour]);
        assert_eq!(windows(&report.limits), [Window::Week]);
    }

    fn windows(limits: &[Limit]) -> Vec<Window> {
        limits.iter().map(|limit| limit.window.clone()).collect()
    }

    #[test]
    fn 公式の画面に出る枠だけを読み_モデルの名前は決め打ちにしない() {
        // 5 時間枠の無いプランの答えの形（`five_hour` は null）。生の一覧には、`/usage` に出ない行も混ざる。
        let event = json!({"type":"control_response","response":{"subtype":"success","request_id":CLAUDE_REQUEST_ID,"response":{
            "subscription_type":"max","rate_limits_available":true,
            "rate_limits":{
                "five_hour":null,
                "seven_day":{"utilization":88,"resets_at":"2026-12-26T00:00:00+00:00"},
                "limits":[
                    {"kind":"weekly_all","group":"weekly","percent":88,"resets_at":"2026-12-26T00:00:00+00:00","scope":null},
                    {"kind":"weekly_scoped","group":"weekly","percent":0,"resets_at":null,"scope":{"model":{"id":null,"display_name":"Fable"},"surface":null}},
                    {"kind":"weekly_scoped","group":"weekly","percent":4,"resets_at":null,"scope":{"model":null,"surface":{"display_name":"Cowork"}}},
                    {"kind":"monthly_all","group":"monthly","percent":7,"resets_at":null,"scope":null}],
                "model_scoped":[
                    {"display_name":"Fable","utilization":0,"resets_at":null},
                    {"display_name":"NextModel","utilization":3,"resets_at":null}]}}}});
        let report = claude_usage_response(&event).unwrap();
        assert_eq!(report.coverage, Coverage::All);
        assert_eq!(
            windows(&report.limits),
            [
                Window::Week,
                Window::WeekModel("Fable".into()),
                Window::WeekModel("NextModel".into()),
            ]
        );
        // 残して読み直しても同じ（Codex の、名前と長さの付いた枠も）。
        let mut limits = merge(None, report, 10).unwrap();
        limits.limits.push(Limit {
            window: Window::Named {
                name: "Spark".into(),
                minutes: Some(300),
            },
            percent: 5.0,
            resets_at: Some(20),
        });
        let store = HashMap::from([("k".to_owned(), limits.clone())]);
        let back = from_json(&serde_json::from_str(&save_json(&store)).unwrap());
        assert_eq!(back.get("k"), Some(&limits));
    }

    #[test]
    fn 無いと分かった枠は消し_取れていないだけの枠は残す() {
        let limit = |window| Limit {
            window,
            percent: 10.0,
            resets_at: None,
        };
        let fable = Window::WeekModel("Fable".into());
        let before = Limits {
            limits: vec![
                limit(Window::FiveHour),
                limit(Window::Week),
                limit(fable.clone()),
            ],
            ..Limits::default()
        };
        let after = |coverage| {
            let report = Report {
                limits: vec![limit(Window::Week)],
                coverage,
                ..Report::default()
            };
            windows(&merge(Some(&before), report, 10).unwrap().limits)
        };
        assert_eq!(
            after(Coverage::Partial),
            [Window::FiveHour, Window::Week, fable.clone()]
        );
        assert_eq!(after(Coverage::Account), [Window::Week, fable]);
        assert_eq!(after(Coverage::All), [Window::Week]);
    }

    #[test]
    fn 一覧の無い版の答えは_欄が_null_なら枠が無い_欄が無ければ分からない() {
        let coverage = |limits: Value| {
            let event = json!({"response":{"subtype":"success","request_id":CLAUDE_REQUEST_ID,"response":{
                "subscription_type":"max","rate_limits_available":true,"rate_limits":limits}}});
            claude_usage_response(&event).unwrap().coverage
        };
        let week = json!({"utilization":1.0,"resets_at":null});
        assert_eq!(
            coverage(json!({"five_hour":null,"seven_day":week,"model_scoped":[]})),
            Coverage::All
        );
        assert_eq!(
            coverage(json!({"five_hour":null,"seven_day":week})),
            Coverage::Account
        );
        assert_eq!(coverage(json!({"seven_day":week})), Coverage::Partial);
    }

    #[test]
    fn codex_の別の枠はアカウント全体の枠を上書きしない() {
        let line = |second: u64, id: &str, name: Value, minutes: u64, percent: f64| {
            json!({"timestamp":format!("2026-12-15T07:00:{second:02}.477Z"),
                "type":"event_msg","payload":{"type":"token_count","rate_limits":{
                "limit_id":id,"limit_name":name,"plan_type":"free",
                "primary":{"used_percent":percent,"window_minutes":minutes,"resets_at":null},"secondary":null}}})
            .to_string()
        };
        let main = |second, percent| line(second, "codex", Value::Null, 43_200, percent);
        let spark = |second, percent| line(second, "codex_spark", json!("Spark"), 300, percent);
        let base = crate::scheduled::parse_iso("2026-12-15T07:00:00Z").unwrap();
        let mut store = HashMap::new();
        // ファイルの更新時刻（`fallback`）は、どれも行の時刻よりずっと後。
        let mut read = |lines: &[String]| {
            for (key, report, at) in codex_latest(&lines.join("\n"), base + 9_000) {
                if let Some(merged) = merge(store.get(&key), report, at) {
                    store.insert(key, merged);
                }
            }
            codex_combined(&store).unwrap()
        };
        let spark_window = Window::Named {
            name: "Spark".into(),
            minutes: Some(300),
        };
        let all = read(&[main(1, 50.0), main(20, 92.0), spark(5, 5.0)]);
        assert_eq!(
            windows(&all.limits),
            [Window::Minutes(43_200), spark_window.clone()]
        );
        assert_eq!(all.limits[0].percent, 92.0);
        assert_eq!(all.updated_at, base + 20);
        // 古い会話の記録を後から読んでも、全体の枠は戻らず、新しく届いた別枠だけが変わる。
        let all = read(&[main(10, 60.0), spark(30, 8.0)]);
        assert_eq!(all.limits[0].percent, 92.0);
        assert_eq!(all.limits[1].percent, 8.0);
        // プランが変わったら、前の長さの枠は残さず、別枠は残す。
        let all = read(&[line(40, "codex", Value::Null, WEEK_MINUTES, 1.0)]);
        assert_eq!(windows(&all.limits), [Window::Week, spark_window]);
        // 時刻の無い行は、ファイルの更新時刻で見る。
        let bare = json!({"type":"event_msg","payload":{"type":"token_count","rate_limits":{
            "primary":{"used_percent":3.0,"window_minutes":300,"resets_at":null}}}});
        assert_eq!(codex_latest(&bare.to_string(), 7)[0].2, 7);
        assert!(codex_latest("{}", 0).is_empty());
    }

    #[test]
    fn reads_codex_token_count() {
        let line = json!({"type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{
            "primary":{"used_percent":12.0,"window_minutes":300,"resets_at":1_800_000_000u64},
            "secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1_800_500_000u64},
            "plan_type":"plus"}}});
        let (id, report) = codex_rate_limits(&line).unwrap();
        assert_eq!(codex_key(id), CODEX_KEY);
        assert_eq!(report.coverage, Coverage::All);
        assert_eq!(report.plan.as_deref(), Some("plus"));
        assert_eq!(report.limits[0].window, Window::FiveHour);
        assert_eq!(report.limits[1].window, Window::Week);
        let none = json!({"type":"event_msg","payload":{"type":"token_count","rate_limits":null}});
        assert_eq!(codex_rate_limits(&none), None);
    }

    #[test]
    fn merge_keeps_what_did_not_arrive() {
        let limit = |window, percent| Limit {
            window,
            percent,
            resets_at: None,
        };
        let first = merge(
            None,
            Report {
                limits: vec![
                    limit(Window::FiveHour, 10.0),
                    limit(Window::Week, 20.0),
                    limit(Window::WeekModel("Fable".into()), 5.0),
                ],
                plan: Some("max".into()),
                coverage: Coverage::All,
                ..Report::default()
            },
            100,
        )
        .unwrap();
        // 5 時間枠だけ届いた。週とモデル別は前の値を残す。
        let second = merge(
            Some(&first),
            Report {
                limits: vec![limit(Window::FiveHour, 30.0)],
                ..Report::default()
            },
            200,
        )
        .unwrap();
        assert_eq!(second.limits.len(), 3);
        assert_eq!(second.limits[0].percent, 30.0);
        assert_eq!(second.plan.as_deref(), Some("max"));
        // すべての枠の一覧を持つ知らせでは、無くなった枠を残さない。
        let third = merge(
            Some(&second),
            Report {
                limits: vec![limit(Window::Week, 25.0)],
                coverage: Coverage::All,
                ..Report::default()
            },
            300,
        )
        .unwrap();
        assert_eq!(third.limits.len(), 1);
        // 古い知らせは無視する。
        assert!(merge(Some(&third), Report::default(), 50).is_none());
        // 保存して読み直しても同じ。
        let store = HashMap::from([("k".to_owned(), third.clone())]);
        let back = from_json(&serde_json::from_str(&save_json(&store)).unwrap());
        assert_eq!(back.get("k"), Some(&third));
    }

    #[test]
    fn percent_is_zero_after_reset() {
        let limit = Limit {
            window: Window::FiveHour,
            percent: 80.0,
            resets_at: Some(100),
        };
        assert_eq!(limit.percent_at(99), 80.0);
        assert_eq!(limit.percent_at(100), 0.0);
    }
}
