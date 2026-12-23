//! 補足の行。Provider から届いた、本文でもツールでもない出来事（警告・hooks の結果・知らない出来事など）を、
//! 会話の中で同じ 1 つの形（畳んだ 1 行。押すと中身を開く）にそろえて出すための共通の型です。
//!
//! 外部 CLI の出来事の名前を見て種類を決めるのは、各アダプター（`provider/` の下）だけです。
//! ここと画面は `AsideKind` だけを見ます。中身は大きすぎたり秘密が混じったりしうるので、
//! 作るときに長さを切り、秘密らしい欄の値と、秘密の形をした字（`Bearer …`・`sk-…` など）を伏せます。

use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex},
};

/// 見出しに出す名前の長さの上限（文字）。
pub(crate) const NAME_MAX_CHARS: usize = 120;
/// 開いたときに出す中身の長さの上限（文字）。超えた分は真ん中を切ります。
pub(crate) const DETAIL_MAX_CHARS: usize = 4_000;
/// 秘密を伏せた値の代わりに出す字。
const REDACTED: &str = "[redacted]";
/// 値を伏せる欄の名前に含まれる言葉（小文字にし、`-` を `_` にそろえて比べます）。
const SECRET_KEYS: [&str; 11] = [
    "token",
    "secret",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "authorization",
    "cookie",
    "private_key",
    "credential",
    "bearer",
];
/// 秘密の言葉を含んでも、値が数なら伏せない欄の名前の終わり（`input_tokens`・`max_tokens` などの数）。
/// 値が字や配列なら（`access_tokens` など）伏せます。
const COUNT_SUFFIX: &str = "tokens";
/// 秘密の形をした字。
/// 1. `Bearer` の後ろの値（1 つ目の組が頭）
/// 2. 名前が api_key・access_token・secret・password・credential などで終わる `名前=値`・`名前: 値`
///    （2 つ目の組が頭、3 つ目が値。数字だけの値も伏せる）
/// 3. `Authorization: Basic …` と `Cookie:`・`Set-Cookie:` の値
/// 4. よく知られたキーの頭（OpenAI・Anthropic・GitHub・Slack・AWS・Google）と JWT
static SECRET_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]{8,}",
        // 名前は秘密の言葉で「終わる」ものだけ（区切りは _ - . か語の境目）。`keyboard`・`monkey`・`primary_key`・
        // `TokenKind`・`max_tokens` は当たらない。`==`・`::` は値の頭に = と : を許さないので当たらない。
        // 空白は同じ行の中だけ。引用符で囲んだ値は囲みの中を全部（3 つ目の組）。
        // 大文字の環境変数の形（`OPENAI_KEY`・`PGPASSWORD`・`DB_PASS`）は、大文字のときだけ当てる。
        r#"|\b((?:[A-Za-z0-9]+[_.-])*(?:(?:api|access|secret|private|client|auth)[_.-]?key|apikey|token|secret|password|passwd|credentials?|secret_key_base|(?-i:KEY|[A-Z0-9]*PASS(?:WORD)?))["']?[ \t]*[=:][ \t]*)("[^"\n]*"|'[^'\n]*'|[^\s"',;=:][^\s"',;]*)"#,
        // `Authorization: Basic …`（4 つ目の組が頭）と、`Cookie:`・`Set-Cookie:` の行の残り（5 つ目の組が頭）。
        r"|\b(authorization:[ \t]*basic[ \t]+)[A-Za-z0-9+/=]+",
        r"|\b((?:set-)?cookie:[ \t]*)[^\n]+",
        r"|\b(?:sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{16,}|xox[abpr]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
    ))
    .expect("秘密の形の正規表現")
});

/// 型の注記に使う型の名前（`token: string` の `string` など）。値がこれなら伏せません。
const TYPE_NAMES: [&str; 22] = [
    "string",
    "String",
    "&str",
    "str",
    "number",
    "boolean",
    "bool",
    "any",
    "unknown",
    "object",
    "int",
    "float",
    "i32",
    "i64",
    "u8",
    "u32",
    "u64",
    "usize",
    "f64",
    "Option<String>",
    "Vec<u8>",
    "null",
];

/// 補足の種類。印と見出しの文は、文ではなくこの種類で決めます。保存するときは `id` の文字で持ちます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsideKind {
    /// Provider の警告（CLI の知らせ・非推奨など）。
    Warning,
    /// 予備のモデルに切り替えた。
    Fallback,
    /// API の呼び出しをやり直している。
    Retry,
    /// hooks を実行した（成功）。
    Hook,
    /// hooks が失敗したか、止めた。
    HookFailed,
    /// hooks を実行したが、成否が分からない（成否の欄が無い版の CLI）。失敗とは見なしません。
    HookUnknown,
    /// tanacode-ex が知らない出来事（CLI の新しい版で増えたものなど）。
    Unknown,
    /// CLI のコマンドの記録（取り込んだ会話の `/model` などと、その出力）。モデルには渡さず、画面にだけ出します。
    Command,
    /// Remote Control のつながり（つないだ・切れた）と、スマホ・claude.ai から来た依頼。
    Remote,
    /// 入力欄の `/名前` のスキルの確認を待っていた依頼を、止めた・アーカイブしたので捨てた（名前はスキルの名前）。
    /// 画面の出来事で、モデルには渡しません。
    SkillDropped,
    /// 接続先のサーバーの起動（起動の途中・受け付けを始めた・起動できなかった）。
    Server,
}

/// サーバーの起動を待っている行の、見出しの文言の鍵。画面は、起動の終わりの行が届いたら、この行をそれに置き換える。
pub(crate) const SERVER_STARTING: &str = "server_starting";

impl AsideKind {
    const ALL: [Self; 11] = [
        Self::Warning,
        Self::Fallback,
        Self::Retry,
        Self::Hook,
        Self::HookFailed,
        Self::HookUnknown,
        Self::Unknown,
        Self::Command,
        Self::Remote,
        Self::SkillDropped,
        Self::Server,
    ];

    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Fallback => "fallback",
            Self::Retry => "retry",
            Self::Hook => "hook",
            Self::HookFailed => "hook_failed",
            Self::HookUnknown => "hook_unknown",
            Self::Unknown => "unknown",
            Self::Command => "command",
            Self::Remote => "remote",
            Self::SkillDropped => "skill_dropped",
            Self::Server => "server",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    /// 見出しの文の鍵（`{name}` に名前を差し込みます）。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Warning => "aside_warning",
            Self::Fallback => "aside_fallback",
            Self::Retry => "aside_retry",
            Self::Hook => "aside_hook",
            Self::HookFailed => "aside_hook_failed",
            Self::HookUnknown => "aside_hook_unknown",
            Self::Unknown => "aside_unknown",
            Self::Command => "aside_command",
            Self::Remote => "aside_remote",
            Self::SkillDropped => "aside_skill_dropped",
            Self::Server => "aside_server",
        }
    }
}

/// 補足の 1 行。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Aside {
    pub kind: AsideKind,
    /// 見出しに出す短い名前（hooks の名前・出来事の種類・警告の 1 行目など）。Provider の字のままで、訳しません。
    pub name: String,
    /// 開いたときに出す中身。空なら開けません。
    pub detail: String,
    /// tanacode-ex が出した行なら、見出しの文言の鍵（判定とテストは字でなく鍵で行う）。会話の行と一緒に保存し
    /// （`store::entry_to_value` の `key`）、画面は出すときにこの鍵で今の言葉を引く（`conversation::aside_title`）。
    /// 読み戻すときは、文言の正本にある鍵だけを使う（`locale::known_key`）。鍵の無い前の版の行は `name` で出す。
    pub key: Option<&'static str>,
}

impl Aside {
    /// tanacode-ex が出す行（見出しは文言の鍵 `key` の今の言葉）。
    pub(crate) fn keyed(kind: AsideKind, key: &'static str, detail: &str) -> Self {
        Self {
            key: Some(key),
            ..Self::new(kind, &crate::locale::text(key), detail)
        }
    }

    /// 秘密の形をした字を伏せ、長さの上限で切って作ります（名前は 1 行目だけ）。
    pub(crate) fn new(kind: AsideKind, name: &str, detail: &str) -> Self {
        let name = redact_text(name);
        let line = name.lines().next().unwrap_or_default().trim();
        let name = if line.chars().count() > NAME_MAX_CHARS {
            let head: String = line.chars().take(NAME_MAX_CHARS).collect();
            format!("{head}…")
        } else {
            line.to_owned()
        };
        Self {
            kind,
            name,
            detail: crate::workflow::cut_middle(redact_text(detail).trim(), DETAIL_MAX_CHARS),
            key: None,
        }
    }

    /// 知らない出来事の行。中身は秘密らしい欄の値を伏せた JSON にします。
    pub(crate) fn unknown(name: &str, raw: &Value) -> Self {
        let mut raw = raw.clone();
        redact(&mut raw);
        let detail = serde_json::to_string_pretty(&raw).unwrap_or_default();
        Self::new(AsideKind::Unknown, name, &detail)
    }

    /// 開ける中身があるか。
    pub(crate) fn has_detail(&self) -> bool {
        !self.detail.is_empty()
    }
}

/// 1 回の依頼の間に補足の行に出した、知らない出来事の名前。CLI を始め直しても同じものを二度出さないよう、
/// 依頼ごとに 1 つ作って、各回の読み取りで分け合います。
#[derive(Clone, Default)]
pub(crate) struct Seen(Arc<Mutex<HashSet<String>>>);

impl Seen {
    /// 初めて見た名前なら真（覚えます）。
    pub(crate) fn first(&self, name: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(name.to_owned())
    }
}

/// 欄の名前が秘密らしいか（`x-api-key`・`private_key` など）。数の欄を除くのは `count_field`。
fn secret_key(key: &str) -> bool {
    let key = key.to_lowercase().replace('-', "_");
    SECRET_KEYS.iter().any(|secret| key.contains(secret))
}

/// 名前が `…tokens` で、値が数の欄（使った量などで、秘密ではない）。
fn count_field(key: &str, value: &Value) -> bool {
    value.is_number() && key.to_lowercase().ends_with(COUNT_SUFFIX)
}

/// 字の中の、秘密の形をした所を伏せます。
pub(crate) fn redact_text(text: &str) -> String {
    SECRET_TEXT
        .replace_all(text, |caps: &regex::Captures| {
            if let Some(prefix) = caps.get(1).or(caps.get(4)).or(caps.get(5)) {
                return format!("{}{REDACTED}", prefix.as_str());
            }
            if let (Some(prefix), Some(value)) = (caps.get(2), caps.get(3)) {
                // 型の注記（`token: string`・`secret: boolean`）は値ではない。
                let bare = value.as_str().trim_end_matches([')', ']', '}']);
                if TYPE_NAMES.contains(&bare) {
                    return caps[0].to_owned();
                }
                // 引用符で囲んだ値は、囲みを残して中を全部伏せる。
                let quote = value
                    .as_str()
                    .chars()
                    .next()
                    .filter(|c| *c == '"' || *c == '\'');
                return match quote {
                    Some(quote) => format!("{}{quote}{REDACTED}{quote}", prefix.as_str()),
                    None => format!("{}{REDACTED}", prefix.as_str()),
                };
            }
            REDACTED.to_owned()
        })
        .into_owned()
}

/// 名前が秘密らしい欄の値と、秘密の形をした字を伏せます（入れ子の中も）。
fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if secret_key(key) && !count_field(key, value) {
                    *value = Value::String(REDACTED.to_owned());
                } else {
                    redact(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        Value::String(text) => *text = redact_text(text),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 種類は_id_で保存して読み戻せる() {
        for kind in AsideKind::ALL {
            assert_eq!(AsideKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(AsideKind::from_id("no_such_kind"), None);
    }

    #[test]
    fn 名前は_1_行目だけを上限まで残す() {
        let long = "あ".repeat(NAME_MAX_CHARS + 10);
        let aside = Aside::new(AsideKind::Warning, &format!("{long}\n2 行目"), "");
        assert_eq!(aside.name.chars().count(), NAME_MAX_CHARS + 1);
        assert!(aside.name.ends_with('…'));
        assert!(!aside.has_detail());
    }

    #[test]
    fn 中身は上限を超えたら真ん中を切る() {
        let detail = "x".repeat(DETAIL_MAX_CHARS * 2);
        let aside = Aside::new(AsideKind::Hook, "PreToolUse:Bash", &detail);
        assert!(aside.detail.chars().count() < DETAIL_MAX_CHARS + 100);
        assert!(aside.detail.contains("characters cut"));
    }

    #[test]
    fn 知らない出来事は秘密らしい欄を伏せる() {
        let raw = json!({
            "type": "brand_new",
            "auth": { "access_token": "abc", "user": "me" },
            "items": [{ "API_KEY": "k" }],
        });
        let aside = Aside::unknown("brand_new", &raw);
        assert_eq!(aside.kind, AsideKind::Unknown);
        assert!(!aside.detail.contains("abc"));
        assert!(!aside.detail.contains("\"k\""));
        assert!(aside.detail.contains("\"me\""));
        assert!(aside.detail.contains(REDACTED));
    }

    #[test]
    fn 外部_cli_の出来事の名前を見るのはアダプターの中だけ() {
        // 共通の Runtime と画面は `AsideKind` と `UiEvent` だけを見る。CLI の出来事の名前が漏れていないか。
        let names = [
            "thinking_delta",
            "hook_response",
            "model_refusal_fallback",
            "reasoning_content",
            "api_retry",
        ];
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    // アダプターの中（`provider/`）だけは CLI の名前を見てよい。
                    if !path.ends_with("provider") {
                        sources(&path, out);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    // このファイルはこのテストの名前の表を持つので除く。
                    && !path.ends_with("aside.rs")
                {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        assert!(files.len() > 10);
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap();
            for name in names {
                assert!(
                    !text.contains(name),
                    "{} に CLI の出来事の名前 {name} がある",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn 欄の名前はハイフンとアンダーバーをそろえて比べ_数の欄は伏せない() {
        let raw = json!({
            "x-api-key": "a1",
            "api-key": "a2",
            "private_key": "a3",
            "aws_credentials": { "id": "a4" },
            "bearer": "a5",
            "input_tokens": 120,
            "max_tokens": 4096,
            "usage": { "output_tokens": 7 },
        });
        let detail = Aside::unknown("x", &raw).detail;
        for secret in ["a1", "a2", "a3", "a4", "a5"] {
            assert!(
                !detail.contains(&format!("\"{secret}\"")),
                "{secret} が残っている"
            );
        }
        assert!(
            detail.contains("120")
                && detail.contains("4096")
                && detail.contains("\"output_tokens\": 7")
        );
    }

    #[test]
    fn 値の中の秘密の形も伏せ_hooks_や警告の中身にも効く() {
        let key = format!("sk-ant-{}", "a".repeat(24));
        let aside = Aside::new(
            AsideKind::Hook,
            "PreToolUse:Bash",
            &format!("stdout:\ncurl -H 'Authorization: Bearer abcdef123456' x\nkey={key}\nok"),
        );
        assert!(!aside.detail.contains("abcdef123456"));
        assert!(!aside.detail.contains(&key));
        assert!(aside.detail.contains("Bearer [redacted]"));
        assert!(aside.detail.contains("ok"));
        let warning = Aside::new(AsideKind::Warning, &format!("鍵 {key} が古い"), "");
        assert!(!warning.name.contains(&key));
        let raw = json!({ "note": format!("token is {key}") });
        assert!(!Aside::unknown("x", &raw).detail.contains(&key));
        // 秘密の形でない字は変えない。
        assert_eq!(redact_text("task-sk-1 と bearer"), "task-sk-1 と bearer");
    }

    #[test]
    fn 同じ名前は依頼の間で_1_回だけ初めてと答える() {
        let seen = Seen::default();
        let again = seen.clone();
        assert!(seen.first("x"));
        assert!(!again.first("x"));
        assert!(again.first("y"));
    }

    #[test]
    fn tokens_で終わる欄も_値が数でなければ伏せる() {
        let raw = json!({
            "access_tokens": ["abc"],
            "tokens": "xyz",
            "refresh_tokens": { "a": "def" },
            "input_tokens": 12,
        });
        let detail = Aside::unknown("x", &raw).detail;
        for secret in ["abc", "xyz", "def"] {
            assert!(!detail.contains(secret), "{secret} が残っている");
        }
        assert!(detail.contains("\"input_tokens\": 12"));
    }

    #[test]
    fn 名前と値の形と_google_の鍵と_jwt_も伏せる() {
        let google = format!("AIza{}", "B".repeat(35));
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.c2lnbmF0dXJlLXZhbHVl";
        let text = format!(
            "API_KEY=abc123\npassword: hunter2\nclient_secret = \"s3cr3t\"\nkey {google}\nauth {jwt}\nmax_tokens: 4096"
        );
        let out = redact_text(&text);
        for secret in ["abc123", "hunter2", "s3cr3t", google.as_str(), jwt] {
            assert!(!out.contains(secret), "{secret} が残っている: {out}");
        }
        assert!(out.contains("API_KEY=[redacted]"));
        assert!(out.contains("password: [redacted]"));
        // 数の値は残す。
        assert!(out.contains("max_tokens: 4096"));
    }

    #[test]
    fn 名前と値の形は_秘密の言葉で終わる名前だけを_同じ行の中で伏せる() {
        // 伏せない（コードや別の意味の言葉、数の欄、改行をまたいだ値）。
        for text in [
            "let key = value;",
            "if key == other {",
            "TokenKind::Ident",
            "keyboard: us",
            "primary_key: id",
            "monkey: banana",
            "max_tokens: 4096",
            "a_token == b",
            "Missing token:\nnext line stays",
        ] {
            assert_eq!(redact_text(text), text, "伏せ過ぎ: {text}");
        }
        // 伏せる（数字だけの値も、引用符の中の空白を含む値も）。
        for (text, expected) in [
            ("password=123456", "password=[redacted]"),
            ("api_key: \"two words\"", "api_key: \"[redacted]\""),
            ("x-api-key: abc def", "x-api-key: [redacted] def"),
            ("ACCESS_TOKEN='a b c'", "ACCESS_TOKEN='[redacted]'"),
            (
                "aws.secret_access_key = q1w2",
                "aws.secret_access_key = [redacted]",
            ),
            ("{\"password\": \"x y\"}", "{\"password\": \"[redacted]\"}"),
            ("credentials: c1", "credentials: [redacted]"),
        ] {
            assert_eq!(redact_text(text), expected, "伏せ漏れ: {text}");
        }
    }

    #[test]
    fn basic_と_cookie_と大文字の環境変数の形も伏せ_型の注記は残す() {
        for (text, expected) in [
            (
                "Authorization: Basic dXNlcjpwYXNz",
                "Authorization: Basic [redacted]",
            ),
            ("Cookie: session=abc; theme=dark", "Cookie: [redacted]"),
            ("Set-Cookie: sid=xyz; HttpOnly", "Set-Cookie: [redacted]"),
            ("OPENAI_KEY=k1", "OPENAI_KEY=[redacted]"),
            ("PGPASSWORD=p1", "PGPASSWORD=[redacted]"),
            ("DB_PASS=p2", "DB_PASS=[redacted]"),
            ("secret_key_base: b1", "secret_key_base: [redacted]"),
        ] {
            assert_eq!(redact_text(text), expected, "伏せ漏れ: {text}");
        }
        for text in [
            "token: string",
            "password: string;",
            "secret: boolean",
            "api_key: Option<String>,",
            "fn f(token: &str)",
            "keyboard: us",
            "monkey: banana",
            "primary_key: id",
            "TokenKind::Ident",
            "let key = value;",
            "Basic setup: done",
        ] {
            assert_eq!(redact_text(text), text, "伏せ過ぎ: {text}");
        }
    }
}
