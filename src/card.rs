//! 人に頼むカードの投稿（実行許可・質問）。
//!
//! チャンネルで頼まれた作業の確認と質問は、作業のきっかけの投稿のスレッドに、種類を持った投稿として出します。
//! 投稿なので保存され、アプリを開き直してもそこから答えられます。答えたかどうか（と答えの中身）も投稿に残し、
//! 二度は答えられません。答えると、頼んだエージェントへ新しい依頼として届けます。

use crate::ProviderKind;
use crate::permission::PermissionDetail;
use crate::question::{self, Question};
use serde_json::{Value, json};

/// 投稿に付いたカード。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Card {
    /// 頼んだエージェント（保存用 ID）。
    pub agent: String,
    /// どのエージェントからか（Provider とモデル。子エージェントのこともある）。
    pub label: String,
    /// 頼んだとき応えていた投稿の ID（届ける文に返す場所を添えるのに使う）。
    pub origin: Option<String>,
    pub kind: CardKind,
    /// 答えた時刻と答えの中身。まだなら `None`。
    pub answered: Option<CardAnswer>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CardKind {
    /// 実行許可。前の版の計画の承認（中身の種類 `"plan"`）は `PastPlan` として読みます。
    Permission {
        description: Option<String>,
        detail: PermissionDetail,
        /// このカードを出したスキルの呼び出し（スキルの本文の中のコマンドの確認）。許されたら、その呼び出しに結ぶ。
        skill_call: Option<crate::permission::SkillCall>,
    },
    Question {
        questions: Vec<Question>,
    },
    /// チャンネルマスターがメンバーの確認に答えた記録（メンバーの 1 ターンに 1 枚）。答えを待たない。
    MasterLog {
        /// 確認を出したメンバー（保存用 ID）。
        member: String,
        entries: Vec<LogEntry>,
    },
    /// 前の版のプランモードの計画の承認（`"permission"` の中身の種類 `"plan"`）。答える物ではなく、過ぎた記録として
    /// 描きます（答えるボタンは出さない）。保存し直すときは、読んだ中身（`raw`）をそのまま書き戻します（前の版でも読める）。
    PastPlan {
        /// 計画の本文。
        plan: String,
        /// 読んだままの `kind` の JSON。
        raw: Value,
    },
    /// この版の知らない種類（新しい版で足した種類）か、知っている種類でも中身が読めないもの。
    /// 画面には出さず、保存し直すときに中身をそのまま書き戻します。
    Unknown(Value),
}

/// 記録のカードの 1 枚に入れる行の上限。超えたら、次の行から新しいカードにします（1 枚の投稿が重くならないように）。
pub(crate) const MAX_LOG_ENTRIES: usize = 200;

/// 記録のカードの 1 行（確認 1 つ）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LogEntry {
    pub at: u64,
    /// 確認の種類（アイコン）。
    pub kind: LogKind,
    /// 何に（コマンド・パスなど、確認の中身の短い要約）。
    pub target: String,
    pub outcome: LogOutcome,
    /// マスターの理由（マスターが答えたとき）。
    pub reason: Option<String>,
}

/// 記録の行で、いくつかの質問や答えを 1 つの値にまとめるときのつなぎ。
pub(crate) const LOG_JOIN: &str = " / ";

/// 確認の種類（記録の行のアイコン）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogKind {
    Command,
    File,
    Agent,
    Workflow,
    Mcp,
    Terminal,
    Comment,
    Browser,
    /// 計画の承認（前の版のプランモードの記録。読み戻して描くだけで、新しくは作らない）。
    Plan,
    Setting,
    /// `allowed-tools` などを持つスキルを使う。
    Skill,
    /// メンバーの質問（`ask_user_question`）。
    Question,
}

impl LogKind {
    pub(crate) const ALL: [Self; 12] = [
        Self::Command,
        Self::File,
        Self::Agent,
        Self::Workflow,
        Self::Mcp,
        Self::Terminal,
        Self::Comment,
        Self::Browser,
        Self::Plan,
        Self::Setting,
        Self::Skill,
        Self::Question,
    ];

    /// マスターが答えた物の種類と、記録に残す対象の生の値。
    pub(crate) fn of_asked(asked: &crate::master_ask::AnsweredAsk) -> (Self, String) {
        use crate::master_ask::AnsweredAsk;
        match asked {
            AnsweredAsk::Permission { detail, .. } => (Self::of(detail), Self::target(detail)),
            AnsweredAsk::Question { questions } => (
                Self::Question,
                questions
                    .iter()
                    .map(|question| question.question.as_str())
                    .collect::<Vec<_>>()
                    .join(LOG_JOIN),
            ),
        }
    }

    pub(crate) fn of(detail: &PermissionDetail) -> Self {
        match detail {
            // 言語サーバーを起こすのは、コマンドを動かすことに当たる。
            PermissionDetail::Command { .. } | PermissionDetail::LanguageServer { .. } => {
                Self::Command
            }
            PermissionDetail::Write { .. }
            | PermissionDetail::Edit { .. }
            | PermissionDetail::ReadOutside { .. } => Self::File,
            PermissionDetail::Delegate { .. } => Self::Agent,
            PermissionDetail::Workflow { .. } => Self::Workflow,
            PermissionDetail::McpServer { .. }
            | PermissionDetail::McpTool { .. }
            | PermissionDetail::McpResource { .. }
            | PermissionDetail::McpSetup { .. } => Self::Mcp,
            PermissionDetail::Terminal { .. } => Self::Terminal,
            PermissionDetail::PostComment { .. } => Self::Comment,
            PermissionDetail::Browser { .. }
            | PermissionDetail::BrowserScript { .. }
            | PermissionDetail::BrowserUpload { .. }
            | PermissionDetail::BrowserLeave { .. }
            | PermissionDetail::WebFetch { .. } => Self::Browser,
            PermissionDetail::Skill { .. } => Self::Skill,
            PermissionDetail::Setting { .. } => Self::Setting,
        }
    }

    /// 記録に残す対象の生の値（コマンド・パス・URL など。画面の言葉は表示するときに組む）。
    pub(crate) fn target(detail: &PermissionDetail) -> String {
        let first_line = |text: &str| text.lines().next().unwrap_or_default().to_owned();
        // 記録は保存するので、秘密らしい値は伏せる。
        match &detail.redacted() {
            PermissionDetail::Command { command, .. } => command.clone(),
            PermissionDetail::Write { path, .. }
            | PermissionDetail::Edit { path, .. }
            | PermissionDetail::ReadOutside { path, .. } => path.clone(),
            PermissionDetail::Delegate { task, .. } => first_line(task),
            PermissionDetail::Workflow { name, .. } => name.clone(),
            PermissionDetail::McpServer { name, .. } => name.clone(),
            PermissionDetail::McpTool { server, tool, .. } => format!("{server}/{tool}"),
            PermissionDetail::McpResource { server, uri } => format!("{server} {uri}"),
            PermissionDetail::Terminal { typed, .. } => first_line(typed),
            PermissionDetail::PostComment { target, .. } => target.clone(),
            PermissionDetail::Browser { url, .. }
            | PermissionDetail::BrowserScript { url, .. }
            | PermissionDetail::BrowserUpload { url, .. }
            | PermissionDetail::BrowserLeave { url }
            | PermissionDetail::WebFetch { url, .. } => url.clone(),
            PermissionDetail::Skill { name, .. } => name.clone(),
            PermissionDetail::Setting { tool, .. } => tool.clone(),
            PermissionDetail::McpSetup { change } => change.server.clone(),
            PermissionDetail::LanguageServer { command, args, .. } => {
                crate::permission::command_line(command, args)
            }
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::File => "file",
            Self::Agent => "agent",
            Self::Workflow => "workflow",
            Self::Mcp => "mcp",
            Self::Terminal => "terminal",
            Self::Comment => "comment",
            Self::Browser => "browser",
            Self::Plan => "plan",
            Self::Setting => "setting",
            Self::Skill => "skill",
            Self::Question => "question",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }
}

/// 決まりの表で明らかに安全とした物の種類（`delegation::SafeKind` の大まかな種類。記録の行の言葉に使う）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SafeClass {
    /// 作業フォルダ・追加フォルダの中の書き換え。
    Edit,
    /// 読むだけのコマンド。
    ReadOnly,
    /// ビルド・テスト・整形・検査。
    Check,
}

impl SafeClass {
    pub(crate) const ALL: [Self; 3] = [Self::Edit, Self::ReadOnly, Self::Check];

    pub(crate) fn of(kind: crate::delegation::SafeKind) -> Self {
        use crate::delegation::SafeKind;
        match kind {
            SafeKind::RootEdit => Self::Edit,
            SafeKind::ReadOnlyCommand(_) => Self::ReadOnly,
            SafeKind::CheckCommand(_) => Self::Check,
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::ReadOnly => "read_only",
            Self::Check => "check",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.id() == id)
    }
}

/// すぐ通した物の種類（保存した形）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PassedClass {
    /// この版の知っている種類。
    Known(SafeClass),
    /// この版の知らない種類（新しい版で足した種類）。画面では種類なしとして出し、保存し直すときは生の値のまま書き戻す。
    Unknown(String),
}

impl PassedClass {
    /// 画面の言葉に使える種類（知らない種類は `None`）。
    pub(crate) fn known(&self) -> Option<SafeClass> {
        match self {
            Self::Known(class) => Some(*class),
            Self::Unknown(_) => None,
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::Known(class) => class.id(),
            Self::Unknown(raw) => raw,
        }
    }

    fn from_id(id: &str) -> Self {
        SafeClass::from_id(id).map_or_else(|| Self::Unknown(id.to_owned()), Self::Known)
    }
}

/// どう答えたか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LogOutcome {
    /// 決まりの表で明らかに安全だったので、マスターに聞かずに通した（どの種類か。種類を持たない前の版の記録は `None`）。
    Passed(Option<PassedClass>),
    /// マスターが通した（決まりの表が危ういとした物。行を目立たせる）。
    Allowed,
    /// マスターが断った。
    Denied,
    /// マスターが、言い切れないので人に回した。
    AskedHuman,
    /// マスターの答えを使えず、人に回した。
    Fallback(crate::master_ask::Fallback),
    /// マスターがメンバーの質問に答えた（何と答えたかを持つ。利用者の代わりに選んだので、行を目立たせる）。
    Answered(String),
}

impl LogOutcome {
    /// マスターの記録から、どう答えたかを決めます。
    pub(crate) fn of(by: &crate::master_ask::AnsweredBy) -> (Self, Option<String>) {
        use crate::master_ask::{AnsweredBy, MasterVerdict};
        match by {
            AnsweredBy::Rule(kind) => (
                Self::Passed(Some(PassedClass::Known(SafeClass::of(*kind)))),
                None,
            ),
            AnsweredBy::Master(MasterVerdict::Allow { reason }) => {
                (Self::Allowed, Some(reason.clone()))
            }
            AnsweredBy::Master(MasterVerdict::Deny { reason }) => {
                (Self::Denied, Some(reason.clone()))
            }
            AnsweredBy::Master(MasterVerdict::AskHuman { reason }) => {
                (Self::AskedHuman, Some(reason.clone()))
            }
            AnsweredBy::Master(MasterVerdict::Answered { answers, reason }) => (
                Self::Answered(
                    answers
                        .iter()
                        .map(|answer| answer.answer.as_str())
                        .collect::<Vec<_>>()
                        .join(LOG_JOIN),
                ),
                Some(reason.clone()),
            ),
            AnsweredBy::Fallback(fallback) => (Self::Fallback(*fallback), None),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Passed(class) => {
                json!({"type": "passed", "class": class.as_ref().map(PassedClass::id)})
            }
            Self::Allowed => json!({"type": "allowed"}),
            Self::Denied => json!({"type": "denied"}),
            Self::AskedHuman => json!({"type": "asked_human"}),
            Self::Fallback(fallback) => json!({"type": "fallback", "why": fallback.id()}),
            Self::Answered(answer) => json!({"type": "answered", "answer": answer}),
        }
    }

    fn from_value(value: &Value) -> Option<Self> {
        Some(match value.get("type")?.as_str()? {
            // 種類の無い前の版の記録は種類なし。知らない種類は生の値のまま持ち、書き戻す（読めなければ残す）。
            "passed" => Self::Passed(
                value
                    .get("class")
                    .and_then(Value::as_str)
                    .map(PassedClass::from_id),
            ),
            "allowed" => Self::Allowed,
            "denied" => Self::Denied,
            "asked_human" => Self::AskedHuman,
            "fallback" => Self::Fallback(crate::master_ask::Fallback::from_id(
                value.get("why")?.as_str()?,
            )?),
            "answered" => Self::Answered(value.get("answer")?.as_str()?.to_owned()),
            _ => return None,
        })
    }
}

fn entry_to_value(entry: &LogEntry) -> Value {
    json!({
        "at": entry.at,
        "kind": entry.kind.id(),
        "target": entry.target,
        "outcome": entry.outcome.to_value(),
        "reason": entry.reason,
    })
}

fn entry_from_value(value: &Value) -> Option<LogEntry> {
    Some(LogEntry {
        at: value.get("at")?.as_u64()?,
        kind: LogKind::from_id(value.get("kind")?.as_str()?)?,
        target: value.get("target")?.as_str()?.to_owned(),
        outcome: LogOutcome::from_value(value.get("outcome")?)?,
        reason: value
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CardAnswer {
    pub at: u64,
    /// 画面に出す答えの中身（「許可しました」など）。
    pub text: String,
    /// 質問に答えたときの、質問ごとの答え（カードに「質問・答え」を並べて出す）。前の版の記録と、
    /// 実行許可・取り下げでは空で、そのときは `text` を出します。
    pub answers: Vec<crate::question::Answer>,
    /// 断った（実行許可を断った・質問を取り下げた。前の版では計画を続けさせたも）か。畳んだカードの印の色に使います。
    /// 前の版の記録には無く、そのときは偽（答えた）として読みます。
    pub declined: bool,
    /// 人が答えたのでなく、アプリが閉じた（プランモードを外した版が、答えを待っていた計画のカードを読んだとき）。
    /// 真のときだけ保存します（前の版の記録と、人が答えたカードの形は変えない。前の版はこの鍵を読まない）。
    pub closed: bool,
}

/// 前の版の計画の承認の、実行許可の中身の種類。
const PAST_PLAN_TYPE: &str = "plan";

/// `CardAnswer::closed` の保存の鍵。
const CLOSED_KEY: &str = "closed";

impl Card {
    /// まだ答えを待っているか。知らない種類・記録・前の版の計画は、答えるものではないので待っていない扱いにします。
    pub(crate) fn waiting(&self) -> bool {
        self.answered.is_none()
            && !matches!(
                self.kind,
                CardKind::Unknown(_) | CardKind::MasterLog { .. } | CardKind::PastPlan { .. }
            )
    }

    /// 前の版の計画のカードで、まだ答えを待っていたものを、アプリが閉じた記録にします（`note` は閉じたわけの文）。
    /// 閉じたら真（そのカードを出したエージェントに、プランモードが無くなったことを伝える）。
    pub(crate) fn close_past_plan(&mut self, at: u64, note: &str) -> bool {
        if !matches!(self.kind, CardKind::PastPlan { .. }) || self.answered.is_some() {
            return false;
        }
        self.answered = Some(CardAnswer {
            at,
            text: note.to_owned(),
            answers: Vec::new(),
            declined: true,
            closed: true,
        });
        true
    }
}

/// 実行許可のカードの、出したスキルの呼び出しの保存の鍵（`permission::SkillCall`）。
const SKILL_CALL_KEY: &str = "skill_call";

pub(crate) fn to_value(card: &Card) -> Value {
    let kind = match &card.kind {
        CardKind::Permission {
            description,
            detail,
            skill_call,
        } => {
            json!({
                "type": "permission",
                "description": description,
                "detail": detail_to_value(detail),
                SKILL_CALL_KEY: skill_call.as_ref().map(crate::permission::SkillCall::to_value),
            })
        }
        CardKind::Question { questions } => {
            json!({"type": "question", "questions": questions_to_value(questions)})
        }
        CardKind::MasterLog { member, entries } => json!({
            "type": "master_log",
            "member": member,
            "entries": entries.iter().map(entry_to_value).collect::<Vec<_>>(),
        }),
        CardKind::PastPlan { raw, .. } | CardKind::Unknown(raw) => raw.clone(),
    };
    json!({
        "agent": card.agent,
        "label": card.label,
        "origin": card.origin,
        "kind": kind,
        "answered": card.answered.as_ref().map(|answer| {
            let mut value = json!({
                "at": answer.at,
                "text": answer.text,
                "declined": answer.declined,
                "answers": answer.answers.iter().map(|item| json!({
                    "question": item.question,
                    "answer": item.answer,
                    "notes": item.notes,
                })).collect::<Vec<_>>(),
            });
            if answer.closed {
                value[CLOSED_KEY] = json!(true);
            }
            value
        }),
    })
}

/// 前の版のプランモードの計画の承認（`"permission"` で中身の種類が `"plan"`）なら、その本文。
fn past_plan(raw: &Value) -> Option<String> {
    let detail = raw.get("detail")?;
    let is_plan = raw.get("type").and_then(Value::as_str) == Some("permission")
        && detail.get("type").and_then(Value::as_str) == Some(PAST_PLAN_TYPE);
    if !is_plan {
        return None;
    }
    detail.get("plan")?.as_str().map(str::to_owned)
}

pub(crate) fn from_value(value: &Value) -> Option<Card> {
    let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
    let raw = value.get("kind")?;
    let known = |raw: &Value| -> Option<CardKind> {
        if let Some(plan) = past_plan(raw) {
            return Some(CardKind::PastPlan {
                plan,
                raw: raw.clone(),
            });
        }
        Some(match raw.get("type")?.as_str()? {
            // 出した呼び出しの鍵は前の版のカードには無い（モデルの呼び出しのカード）。
            "permission" => CardKind::Permission {
                description: text(raw, "description"),
                detail: detail_from_value(raw.get("detail")?)?,
                skill_call: crate::permission::SkillCall::from_value(&raw[SKILL_CALL_KEY]),
            },
            "question" => CardKind::Question {
                questions: question::parse(&json!({"questions": raw.get("questions")?})).ok()?,
            },
            // 1 行でも読めなければ、カードごと生の JSON のまま持つ（消さない）。
            "master_log" => CardKind::MasterLog {
                member: text(raw, "member")?,
                entries: raw
                    .get("entries")?
                    .as_array()?
                    .iter()
                    .map(entry_from_value)
                    .collect::<Option<Vec<_>>>()?,
            },
            _ => return None,
        })
    };
    // 知らない種類も、知っている種類で中身が読めないものも、消さずに生の JSON のまま持つ。
    let kind = known(raw).unwrap_or_else(|| CardKind::Unknown(raw.clone()));
    let answered = value.get("answered").and_then(|answer| {
        Some(CardAnswer {
            at: answer.get("at")?.as_u64()?,
            text: text(answer, "text")?,
            answers: answer
                .get("answers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    Some(crate::question::Answer {
                        question: text(item, "question")?,
                        answer: text(item, "answer")?,
                        notes: text(item, "notes"),
                        preview: None,
                    })
                })
                .collect(),
            declined: answer
                .get("declined")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            closed: answer
                .get(CLOSED_KEY)
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    });
    Some(Card {
        agent: text(value, "agent")?,
        label: text(value, "label").unwrap_or_default(),
        origin: text(value, "origin"),
        kind,
        answered,
    })
}

/// 質問を `ask_user_question` の入力と同じ形にします（読み戻しは `question::parse`）。
fn questions_to_value(questions: &[Question]) -> Value {
    Value::Array(
        questions
            .iter()
            .map(|question| {
                json!({
                    "question": question.question,
                    "header": question.header,
                    "multiSelect": question.multi_select,
                    "options": question.options.iter().map(|choice| {
                        let mut option = json!({"label": choice.label, "description": choice.description});
                        if let Some(preview) = &choice.preview {
                            option["preview"] = json!(preview);
                        }
                        option
                    }).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// 保存の形。秘密らしい値は伏せて書きます（[`PermissionDetail::redacted`]）。
pub(crate) fn detail_to_value(detail: &PermissionDetail) -> Value {
    match &detail.redacted() {
        PermissionDetail::Command {
            command,
            timeout_secs,
            background,
        } => {
            json!({"type": "command", "command": command, "timeout_secs": timeout_secs, "background": background})
        }
        PermissionDetail::Write {
            path,
            content,
            overwrites,
        } => json!({"type": "write", "path": path, "content": content, "overwrites": overwrites}),
        // 前の版はこの種類を知らないので、読み戻すとカードを読み飛ばす（`detail_from_value` が `None`）。
        PermissionDetail::ReadOutside { tool, path } => {
            json!({"type": "read_outside", "tool": tool.id(), "path": path})
        }
        PermissionDetail::Edit {
            path,
            old,
            new,
            occurrences,
        } => {
            json!({"type": "edit", "path": path, "old": old, "new": new, "occurrences": occurrences})
        }
        PermissionDetail::Delegate {
            provider,
            model,
            task,
        } => json!({"type": "delegate", "provider": provider.id(), "model": model, "task": task}),
        PermissionDetail::Workflow { name, script } => {
            json!({"type": "workflow", "name": name, "script": script})
        }
        PermissionDetail::McpServer {
            name,
            command,
            remote,
            secrets,
            header_variables,
            headers_helper,
            plain_headers,
            // 伏せた形では `command` に入っている。
            written: _,
            judged: _,
            fingerprint,
        } => {
            json!({"type": "mcp_server", "name": name, "command": command, "remote": remote, "secrets": secrets, "header_variables": header_variables, "headers_helper": headers_helper, "plain_headers": plain_headers, "fingerprint": fingerprint})
        }
        PermissionDetail::McpTool {
            server,
            tool,
            arguments,
        } => json!({"type": "mcp_tool", "server": server, "tool": tool, "arguments": arguments}),
        PermissionDetail::McpResource { server, uri } => {
            json!({"type": "mcp_resource", "server": server, "uri": uri})
        }
        PermissionDetail::Terminal { terminal, typed } => {
            json!({"type": "terminal", "terminal": terminal, "typed": typed})
        }
        PermissionDetail::PostComment { target, body } => {
            json!({"type": "post_comment", "target": target, "body": body})
        }
        PermissionDetail::Browser { origin, url } => {
            json!({"type": "browser", "origin": origin, "url": url})
        }
        PermissionDetail::BrowserScript { url, expression } => {
            json!({"type": "browser_script", "url": url, "expression": expression})
        }
        PermissionDetail::BrowserUpload { url, paths } => {
            json!({"type": "browser_upload", "url": url, "paths": paths})
        }
        PermissionDetail::BrowserLeave { url } => json!({"type": "browser_leave", "url": url}),
        PermissionDetail::WebFetch { host, url } => {
            json!({"type": "web_fetch", "host": host, "url": url})
        }
        PermissionDetail::Skill {
            name,
            allowed_tools,
            disallowed_tools,
            hooks,
        } => json!({
            "type": "skill",
            "name": name,
            "allowed_tools": allowed_tools,
            "disallowed_tools": disallowed_tools,
            "hooks": hooks,
        }),
        PermissionDetail::Setting { tool, change } => {
            json!({"type": "setting", "tool": tool, "change": change})
        }
        PermissionDetail::McpSetup { change } => {
            json!({"type": "mcp_setup", "change": change.to_value()})
        }
        PermissionDetail::LanguageServer {
            plugin,
            name,
            command,
            args,
            env,
            sent,
            fingerprint,
        } => json!({
            "type": "language_server",
            "fingerprint": fingerprint,
            "plugin": plugin,
            "name": name,
            "command": command,
            "args": args,
            // `[名前, 値]` の並び（書いた順を保つ）。
            "env": env,
            "sent": sent,
        }),
    }
}

pub(crate) fn detail_from_value(value: &Value) -> Option<PermissionDetail> {
    let text = |key: &str| value.get(key)?.as_str().map(str::to_owned);
    let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
    // 名前の並び（無ければ空）。
    let names = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    // `[名前, 値]` の並び（無ければ空。形の崩れた組は捨てる）。
    let pairs = |key: &str| -> Vec<(String, String)> {
        value
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|pair| {
                let pair = pair.as_array().filter(|pair| pair.len() == 2)?;
                Some((pair[0].as_str()?.to_owned(), pair[1].as_str()?.to_owned()))
            })
            .collect()
    };
    Some(match value.get("type")?.as_str()? {
        "command" => PermissionDetail::Command {
            command: text("command")?,
            timeout_secs: value.get("timeout_secs")?.as_u64()?,
            background: flag("background"),
        },
        "write" => PermissionDetail::Write {
            path: text("path")?,
            content: text("content")?,
            overwrites: flag("overwrites"),
        },
        "edit" => PermissionDetail::Edit {
            path: text("path")?,
            old: text("old")?,
            new: text("new")?,
            occurrences: value.get("occurrences")?.as_u64()? as usize,
        },
        "read_outside" => PermissionDetail::ReadOutside {
            tool: crate::permission::ReadTool::from_id(&text("tool")?)?,
            path: text("path")?,
        },
        "delegate" => PermissionDetail::Delegate {
            provider: ProviderKind::from_id(&text("provider")?)?,
            model: text("model")?,
            task: text("task")?,
        },
        "workflow" => PermissionDetail::Workflow {
            name: text("name")?,
            script: text("script")?,
        },
        "mcp_server" => PermissionDetail::McpServer {
            name: text("name")?,
            command: text("command")?,
            remote: flag("remote"),
            // 前の版で保存したカードには無い（キーも環境変数も送らない起動）。
            secrets: names("secrets"),
            header_variables: names("header_variables"),
            // 前の版で保存したカードには無い（コマンドを動かさない起動）。
            headers_helper: flag("headers_helper"),
            // 前の版で保存したカードには無い（値をそのまま書いたヘッダーを見せない起動）。`[[名前, 値], …]` の形。
            plain_headers: value
                .get("plain_headers")
                .and_then(Value::as_array)
                .map(|pairs| {
                    pairs
                        .iter()
                        .filter_map(|pair| {
                            let pair = pair.as_array()?;
                            Some((
                                pair.first()?.as_str()?.to_owned(),
                                pair.get(1)?.as_str()?.to_owned(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            written: None,
            judged: None,
            // 前の版で保存したカードには無い（許しても値を照らし合わせられないので、起動のときに聞き直す）。
            fingerprint: text("fingerprint"),
        },
        "mcp_tool" => PermissionDetail::McpTool {
            server: text("server")?,
            tool: text("tool")?,
            arguments: text("arguments")?,
        },
        "mcp_resource" => PermissionDetail::McpResource {
            server: text("server")?,
            uri: text("uri")?,
        },
        "terminal" => PermissionDetail::Terminal {
            terminal: text("terminal")?,
            typed: text("typed")?,
        },
        "post_comment" => PermissionDetail::PostComment {
            target: text("target")?,
            body: text("body")?,
        },
        "browser" => PermissionDetail::Browser {
            origin: text("origin")?,
            url: text("url")?,
        },
        "browser_script" => PermissionDetail::BrowserScript {
            url: text("url")?,
            expression: text("expression")?,
        },
        "browser_upload" => PermissionDetail::BrowserUpload {
            url: text("url")?,
            paths: value
                .get("paths")?
                .as_array()?
                .iter()
                .filter_map(|path| path.as_str().map(str::to_owned))
                .collect(),
        },
        "browser_leave" => PermissionDetail::BrowserLeave { url: text("url")? },
        "web_fetch" => PermissionDetail::WebFetch {
            host: text("host")?,
            url: text("url")?,
        },
        "skill" => {
            let names = |key: &str| -> Vec<String> {
                value
                    .get(key)
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            PermissionDetail::Skill {
                name: text("name")?,
                allowed_tools: names("allowed_tools"),
                disallowed_tools: names("disallowed_tools"),
                hooks: flag("hooks"),
            }
        }
        // 前の版のプランモードの計画の承認（`"plan"`）は、実行許可の中身としては読まない（`None`）。カードなら
        // `CardKind::PastPlan` として過ぎた記録で読み、生の JSON のまま書き戻す（`from_value`）。
        "setting" => PermissionDetail::Setting {
            tool: text("tool")?,
            change: text("change")?,
        },
        "mcp_setup" => PermissionDetail::McpSetup {
            change: crate::mcp_tools::McpChange::from_value(value.get("change")?)?,
        },
        "language_server" => PermissionDetail::LanguageServer {
            plugin: text("plugin")?,
            name: text("name")?,
            command: text("command")?,
            args: names("args"),
            // 前の版の記録には無い（許しても値を照らし合わせられないので、起こすときに聞き直す）。
            fingerprint: text("fingerprint"),
            // 前の版の記録には無い（空として読む）。
            env: pairs("env"),
            sent: pairs("sent"),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(kind: CardKind) -> Card {
        Card {
            agent: "a1".to_owned(),
            label: "Ollama · qwen".to_owned(),
            origin: Some("p1".to_owned()),
            kind,
            answered: None,
        }
    }

    #[test]
    fn ページを読む確認は保存した形から同じものに読み戻せる() {
        let detail = PermissionDetail::WebFetch {
            host: "docs.rs".to_owned(),
            url: "https://docs.rs/serde?x=1".to_owned(),
        };
        let saved = detail_to_value(&detail);
        assert_eq!(saved["type"], "web_fetch");
        assert_eq!(detail_from_value(&saved), Some(detail));
        // 欠けた物は読まない。
        assert_eq!(
            detail_from_value(&json!({"type": "web_fetch", "url": "https://a.test/"})),
            None
        );
        let skill = PermissionDetail::Skill {
            name: "toolkit:deploy".to_owned(),
            allowed_tools: vec!["Bash(git add *)".to_owned(), "Read".to_owned()],
            disallowed_tools: vec!["WebSearch".to_owned()],
            hooks: true,
        };
        let saved = detail_to_value(&skill);
        assert_eq!(saved["type"], "skill");
        assert_eq!(detail_from_value(&saved), Some(skill.clone()));
        assert_eq!(LogKind::of(&skill), LogKind::Skill);
        assert_eq!(LogKind::target(&skill), "toolkit:deploy");
    }

    #[test]
    fn 外を読む確認はツールの種類ごとに読み戻せ_知らない種類は読まない() {
        for tool in crate::permission::ReadTool::ALL {
            let detail = PermissionDetail::ReadOutside {
                tool,
                path: "/Users/me/.ssh/config".to_owned(),
            };
            let saved = detail_to_value(&detail);
            assert_eq!(saved["type"], "read_outside");
            assert_eq!(saved["tool"], tool.id());
            assert_eq!(detail_from_value(&saved), Some(detail.clone()));
            assert_eq!(LogKind::of(&detail), LogKind::File);
            assert_eq!(LogKind::target(&detail), "/Users/me/.ssh/config");
        }
        assert_eq!(
            detail_from_value(&json!({"type": "read_outside", "tool": "peek", "path": "/x"})),
            None
        );
    }

    #[test]
    fn mcp_サーバーの起動の確認は_headers_helper_を往復し_前の版の物は_false_で読む() {
        let detail = PermissionDetail::McpServer {
            name: "web".to_owned(),
            command: "HTTP https://mcp.example/\nheadersHelper: get-token".to_owned(),
            remote: true,
            secrets: Vec::new(),
            header_variables: Vec::new(),
            headers_helper: true,
            plain_headers: vec![("X-Client".to_owned(), "fixed".to_owned())],
            written: None,
            judged: None,
            fingerprint: Some("f".to_owned()),
        };
        let saved = detail_to_value(&detail);
        assert_eq!(saved["headers_helper"], true);
        assert_eq!(detail_from_value(&saved), Some(detail));
        // 前の版で保存したカード（欄が無い）は、コマンドを動かさない起動として読む。
        let old = json!({"type": "mcp_server", "name": "s", "command": "s", "remote": false, "secrets": [], "header_variables": []});
        assert!(matches!(
            detail_from_value(&old),
            Some(PermissionDetail::McpServer {
                headers_helper: false,
                ref plain_headers,
                ..
            }) if plain_headers.is_empty()
        ));
    }

    #[test]
    fn 言語サーバーの確認は環境変数を往復し_前の版の物は空で読む() {
        let detail = PermissionDetail::LanguageServer {
            plugin: "tax-lsp@team-market".to_owned(),
            name: "tax-ls".to_owned(),
            command: "/repo/bin/tax-ls".to_owned(),
            args: vec!["--stdio".to_owned()],
            env: vec![
                ("PATH".to_owned(), "/repo/bin".to_owned()),
                (
                    "DYLD_INSERT_LIBRARIES".to_owned(),
                    "/repo/x.dylib".to_owned(),
                ),
            ],
            sent: vec![("settings".to_owned(), "{\"a\":1}".to_owned())],
            fingerprint: Some("f".to_owned()),
        };
        let saved = detail_to_value(&detail);
        assert_eq!(detail_from_value(&saved), Some(detail));
        // 前の版で保存したカード（`env` が無い）も読める。
        let old = json!({"type": "language_server", "plugin": "p@m", "name": "r", "command": "r", "args": ["--stdio"]});
        assert!(matches!(
            detail_from_value(&old),
            Some(PermissionDetail::LanguageServer { ref env, .. }) if env.is_empty()
        ));
    }

    #[test]
    fn カードは保存した形から同じものに読み戻せる() {
        let details = [
            PermissionDetail::Command {
                command: "cargo build".to_owned(),
                timeout_secs: 60,
                background: true,
            },
            PermissionDetail::Edit {
                path: "src/a.rs".to_owned(),
                old: "a".to_owned(),
                new: "b".to_owned(),
                occurrences: 2,
            },
            PermissionDetail::Delegate {
                provider: ProviderKind::Ollama,
                model: "qwen".to_owned(),
                task: "調べる".to_owned(),
            },
            PermissionDetail::BrowserUpload {
                url: "https://example.com".to_owned(),
                paths: vec!["/tmp/a.png".to_owned()],
            },
            PermissionDetail::Setting {
                tool: "add_connection".to_owned(),
                change: "接続 Codex を足します".to_owned(),
            },
            PermissionDetail::McpSetup {
                change: crate::mcp_tools::McpChange {
                    action: crate::mcp_tools::McpAction::Add,
                    server: "notion".to_owned(),
                    place: crate::mcp::ConfigSource::Global,
                    entry: "{\"url\":\"https://mcp.notion.com/mcp\"}".to_owned(),
                    target: "https://mcp.notion.com/mcp".to_owned(),
                    secrets: Vec::new(),
                    origin: crate::mcp_tools::ServerOrigin::Catalog,
                    origin_url: Some("https://developers.notion.com/".to_owned()),
                    forget_credentials: false,
                    fingerprint: None,
                },
            },
            PermissionDetail::McpResource {
                server: "docs".to_owned(),
                uri: "docs://readme".to_owned(),
            },
        ];
        // 出したスキルの呼び出しも、保存して戻せる（無ければモデルの呼び出しのカード）。
        let calls = [
            None,
            Some(crate::permission::SkillCall::Invoked(42)),
            Some(crate::permission::SkillCall::Tool("deploy".to_owned())),
        ];
        for (index, detail) in details.into_iter().enumerate() {
            let mut card = card(CardKind::Permission {
                description: Some("ビルドします".to_owned()),
                detail,
                skill_call: calls[index % calls.len()].clone(),
            });
            assert_eq!(from_value(&to_value(&card)).as_ref(), Some(&card));
            card.answered = Some(CardAnswer {
                at: 10,
                text: "許可しました".to_owned(),
                answers: Vec::new(),
                declined: false,
                closed: false,
            });
            assert_eq!(from_value(&to_value(&card)).as_ref(), Some(&card));
            card.answered = Some(CardAnswer {
                at: 11,
                text: "断りました".to_owned(),
                answers: Vec::new(),
                declined: true,
                closed: false,
            });
            assert_eq!(from_value(&to_value(&card)), Some(card));
        }
        let card = card(CardKind::Question {
            questions: vec![Question {
                question: "どれにしますか?".to_owned(),
                header: "方式".to_owned(),
                multi_select: true,
                options: vec![
                    question::Choice {
                        label: "A".to_owned(),
                        description: "速い".to_owned(),
                        preview: Some("fn a() {}".to_owned()),
                    },
                    question::Choice {
                        label: "B".to_owned(),
                        description: "安全".to_owned(),
                        preview: None,
                    },
                ],
            }],
        });
        assert_eq!(from_value(&to_value(&card)), Some(card.clone()));
        // 答えた質問は、質問ごとの答え（と補足）も読み戻せる。
        let mut card = card;
        card.answered = Some(CardAnswer {
            at: 20,
            text: "答えました".to_owned(),
            answers: vec![question::Answer {
                question: "どれにしますか?".to_owned(),
                answer: "A, B".to_owned(),
                notes: Some("急ぎで".to_owned()),
                preview: None,
            }],
            declined: false,
            closed: false,
        });
        assert_eq!(from_value(&to_value(&card)), Some(card.clone()));
        // 人が答えたカードは、閉じた印の鍵を書かない（前の版と同じ形）。
        assert!(to_value(&card)["answered"].get(CLOSED_KEY).is_none());
        // 前の版の記録（断ったかを持たない）は、答えたものとして読む。
        let mut old = to_value(&card);
        old["answered"].as_object_mut().unwrap().remove("declined");
        assert_eq!(
            from_value(&old)
                .and_then(|card| card.answered)
                .map(|answer| answer.declined),
            Some(false)
        );
        assert_eq!(from_value(&json!({"agent": "a"})), None);
    }

    #[test]
    fn 知らない種類のカードは中身を消さずに書き戻す() {
        let saved = json!({
            "agent": "a1",
            "label": "マスター",
            "origin": null,
            "kind": {"type": "future_kind", "entries": [{"at": 1, "target": "src/a.rs"}]},
            "answered": null,
        });
        let card = from_value(&saved).expect("知らない種類でも読める");
        assert!(matches!(card.kind, CardKind::Unknown(_)));
        // 答えられないので、待っているカードとして数えない。
        assert!(!card.waiting());
        assert_eq!(to_value(&card), saved);
    }

    /// プランモードを消す前の版が保存した、計画の承認のカード。
    fn saved_plan_card(answered: Value) -> Value {
        json!({
            "agent": "a1",
            "label": "alice",
            "origin": "p1",
            "kind": {
                "type": "permission",
                "description": null,
                "detail": {"type": "plan", "plan": "1. README を直す"},
                SKILL_CALL_KEY: null,
            },
            "answered": answered,
        })
    }

    #[test]
    fn 前の版の答えた計画のカードは過ぎた記録として読み_中身を消さずに書き戻す() {
        let saved = saved_plan_card(
            json!({"at": 5, "text": "送りました", "declined": false, "answers": []}),
        );
        let mut card = from_value(&saved).expect("前の版の計画のカードも読める");
        assert!(matches!(
            &card.kind,
            CardKind::PastPlan { plan, .. } if plan == "1. README を直す"
        ));
        assert!(!card.waiting());
        let answered = card.answered.clone().unwrap();
        assert!(!answered.closed);
        // 答えてあるので、閉じ直さない。
        assert!(!card.close_past_plan(9, "閉じました"));
        assert_eq!(card.answered, Some(answered));
        assert_eq!(to_value(&card), saved);
        // 計画の中身だけを読んでも、実行許可の中身ではない（`None`）。
        assert_eq!(
            detail_from_value(&json!({"type": "plan", "plan": "1. 直す"})),
            None
        );
    }

    #[test]
    fn 前の版の答えを待っていた計画のカードは閉じた記録になり_前の版でも読める形で書き戻す() {
        let saved = saved_plan_card(Value::Null);
        let mut card = from_value(&saved).expect("前の版の計画のカードも読める");
        assert!(matches!(card.kind, CardKind::PastPlan { .. }));
        // 答えるボタンは出さない（待っている数にも入れない）。
        assert!(!card.waiting());
        // 書き戻すまでは、読んだ形のまま。
        assert_eq!(to_value(&card), saved);
        assert!(card.close_past_plan(7, "プランモードは無くなりました"));
        let answered = card.answered.clone().unwrap();
        assert!(answered.closed);
        assert!(answered.declined);
        assert_eq!(answered.text, "プランモードは無くなりました");
        // 2 度目は閉じない（次の依頼への 1 行も 1 回だけ）。
        assert!(!card.close_past_plan(8, "x"));
        // 中身の種類は読んだまま（前の版が読める形）で、答えの欄だけが増える。
        let value = to_value(&card);
        assert_eq!(value["kind"], saved["kind"]);
        assert_eq!(value["answered"]["at"], json!(7));
        assert_eq!(value["answered"][CLOSED_KEY], json!(true));
        // 読み戻しても、閉じた記録のまま。
        assert_eq!(from_value(&value), Some(card));
    }

    fn log_card() -> Card {
        use crate::master_ask::Fallback;
        let entry = |outcome, reason: Option<&str>| LogEntry {
            at: 10,
            kind: LogKind::Command,
            target: "git push".to_owned(),
            outcome,
            reason: reason.map(str::to_owned),
        };
        Card {
            agent: "a1".to_owned(),
            label: "alice".to_owned(),
            origin: None,
            kind: CardKind::MasterLog {
                member: "a1".to_owned(),
                entries: vec![
                    entry(
                        LogOutcome::Passed(Some(PassedClass::Known(SafeClass::Edit))),
                        None,
                    ),
                    entry(LogOutcome::Allowed, Some("README だけ")),
                    entry(LogOutcome::Denied, Some("main へ直接 push しない")),
                    entry(LogOutcome::AskedHuman, Some("force push かもしれない")),
                    entry(LogOutcome::Fallback(Fallback::TimedOut), None),
                    // メンバーの質問にマスターが答えた行（何と答えたかを持つ）。
                    LogEntry {
                        at: 11,
                        kind: LogKind::Question,
                        target: "端数はどう扱いますか？".to_owned(),
                        outcome: LogOutcome::Answered("切り捨て".to_owned()),
                        reason: Some("今の請求書に合わせる".to_owned()),
                    },
                ],
            },
            answered: None,
        }
    }

    #[test]
    fn 記録のカードは保存した形から同じものに読み戻せて_答えを待たない() {
        let card = log_card();
        assert_eq!(from_value(&to_value(&card)), Some(card.clone()));
        // 質問に答えた行は、種類 question・答え方 answered と答えの生の値で残る。
        let saved = to_value(&card);
        let rows = saved["kind"]["entries"].as_array().unwrap();
        let last = rows.last().unwrap();
        assert_eq!(last["kind"], "question");
        assert_eq!(
            last["outcome"],
            json!({"type": "answered", "answer": "切り捨て"})
        );
        assert!(!card.waiting());
        // どの答え方も、保存の ID から戻る。
        for fallback in crate::master_ask::Fallback::ALL {
            let mut card = log_card();
            if let CardKind::MasterLog { entries, .. } = &mut card.kind {
                entries[0].outcome = LogOutcome::Fallback(fallback);
            }
            assert_eq!(from_value(&to_value(&card)), Some(card), "{fallback:?}");
        }
    }

    /// 種類ごとの番号（ワイルドカードを使わない）。種類を足すと、ここが通らなくなる。足したら `ALL` にも足し、
    /// 下の `COUNT` を増やす。
    fn kind_number(kind: LogKind) -> usize {
        match kind {
            LogKind::Command => 0,
            LogKind::File => 1,
            LogKind::Agent => 2,
            LogKind::Workflow => 3,
            LogKind::Mcp => 4,
            LogKind::Terminal => 5,
            LogKind::Comment => 6,
            LogKind::Browser => 7,
            LogKind::Plan => 8,
            LogKind::Setting => 9,
            LogKind::Question => 10,
            LogKind::Skill => 11,
        }
    }

    fn class_number(class: SafeClass) -> usize {
        match class {
            SafeClass::Edit => 0,
            SafeClass::ReadOnly => 1,
            SafeClass::Check => 2,
        }
    }

    #[test]
    fn 種類の一覧はどの種類も一度ずつ持つ() {
        const KINDS: usize = 12;
        const CLASSES: usize = 3;
        let mut kinds: Vec<usize> = LogKind::ALL.into_iter().map(kind_number).collect();
        kinds.sort_unstable();
        assert_eq!(kinds, (0..KINDS).collect::<Vec<_>>());
        let mut classes: Vec<usize> = SafeClass::ALL.into_iter().map(class_number).collect();
        classes.sort_unstable();
        assert_eq!(classes, (0..CLASSES).collect::<Vec<_>>());
        // 保存の ID から戻る。
        for kind in LogKind::ALL {
            assert_eq!(LogKind::from_id(kind.id()), Some(kind));
        }
        for class in SafeClass::ALL {
            assert_eq!(SafeClass::from_id(class.id()), Some(class));
        }
    }

    #[test]
    fn 前の版のすぐ通した記録は種類なしで読む() {
        let mut saved = to_value(&log_card());
        saved["kind"]["entries"][0]["outcome"] = json!({"type": "passed"});
        let card = from_value(&saved).expect("読める");
        let CardKind::MasterLog { entries, .. } = card.kind else {
            panic!("記録のカードのはず");
        };
        assert_eq!(entries[0].outcome, LogOutcome::Passed(None));
    }

    #[test]
    fn 知らない種類のすぐ通した記録は生の値のまま書き戻す() {
        let mut saved = to_value(&log_card());
        saved["kind"]["entries"][0]["outcome"] = json!({"type": "passed", "class": "network"});
        let card = from_value(&saved).expect("読める");
        let CardKind::MasterLog { entries, .. } = &card.kind else {
            panic!("記録のカードのはず");
        };
        assert_eq!(
            entries[0].outcome,
            LogOutcome::Passed(Some(PassedClass::Unknown("network".to_owned())))
        );
        // 画面では種類なしとして出す。
        assert_eq!(PassedClass::Unknown("network".to_owned()).known(), None);
        assert_eq!(to_value(&card), saved, "保存し直しても消えない");
    }

    #[test]
    fn 記録のカードで読めない行があればカードごと生の_json_のまま残す() {
        let mut saved = to_value(&log_card());
        saved["kind"]["entries"][1]["outcome"] = json!({"type": "from_the_future"});
        let card = from_value(&saved).expect("消さずに読める");
        assert!(matches!(card.kind, CardKind::Unknown(_)));
        assert_eq!(to_value(&card), saved);
    }
}
