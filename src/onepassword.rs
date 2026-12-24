//! 内蔵ブラウザのログイン欄に入れる値を、1Password から読みます（browser_fill_credential）。
//!
//! tanacode と同じく、1Password の SDK のデスクトップアプリ連携を使います（1Password の設定 → 開発者 →
//! 「1Password SDKs と連携」をオンにするだけ。読むたびに 1Password アプリが承認を求めます）。1Password CLI（op）は使いません。
//! SDK は、1Password アプリに入っている `libop_sdk_ipc_client` の `op_sdk_ipc_send_message` に JSON を渡して話すので、
//! それを直に呼びます（Python の SDK の desktop_core.py と同じつなぎ方）。
//! - 値はエージェントに返さず、エラー文・ログにも出しません（`Login` に `Debug` を付けないのもそのため）
//! - アイテムに登録された URL と、今のページが合うときだけ入れます（呼ぶ側の `matching_url`）

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;

/// アイテムの参照（1Password の「プライベートリンクをコピー」の a・v・i）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemRef {
    pub account: String,
    pub vault: String,
    pub item: String,
}

/// 欄の種類。otp はワンタイムパスワード（値は今のコード）、secret は隠す欄。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Otp,
    Secret,
    Text,
}

/// アイテムの欄。値は持つが、表に出さない。
pub(crate) struct Field {
    pub title: String,
    pub section: Option<String>,
    pub kind: Kind,
    pub value: Option<String>,
    /// ワンタイムパスワードを求められなかった訳。
    pub error: Option<String>,
}

impl Field {
    fn name(&self) -> String {
        match &self.section {
            Some(section) => format!("{section}/{}", self.title),
            None => self.title.clone(),
        }
    }
}

/// 読んだログイン。username・password は、アイテムにその欄が無ければ None。
pub(crate) struct Login {
    pub title: String,
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub fields: Vec<Field>,
}

/// 値の取り出し役。待つこと（1Password の承認）があるので、別のスレッドで呼びます。失敗は、エージェントに返す文（値を入れない）。
pub(crate) trait Source: Send + Sync {
    fn read(&self, item: &ItemRef) -> Result<Login, String>;
}

fn is_id(text: &str) -> bool {
    text.len() == 26 && text.chars().all(|c| c.is_ascii_alphanumeric())
}

/// 1Password のアイテムのリンク（https://start.1password.com/open/i?a=…&v=…&i=…）を読みます。
pub(crate) fn parse_item_ref(input: &str) -> Result<ItemRef, String> {
    let text = input.trim();
    let rest = text.strip_prefix("https://").ok_or(
        "1Password のアイテムのリンク（アイテムの「プライベートリンクをコピー」: https://start.1password.com/open/i?...）を指定してください。",
    )?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let known = ["1password.com", "1password.ca", "1password.eu"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    if !known || path != "open/i" {
        return Err("1Password のアイテムのリンクではありません（https://start.1password.com/open/i?a=...&v=...&i=... の形です）。".to_owned());
    }
    let query = query.split('#').next().unwrap_or("");
    let get = |key: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
            .unwrap_or("")
            .to_owned()
    };
    let item = ItemRef {
        account: get("a"),
        vault: get("v"),
        item: get("i"),
    };
    if ![&item.account, &item.vault, &item.item]
        .iter()
        .all(|id| is_id(id))
    {
        return Err("1Password のアイテムのリンクに、アカウント・保管庫・アイテムの ID がないか、形式が正しくありません。".to_owned());
    }
    Ok(item)
}

/// SDK のアイテム（JSON）から、ログインの値を取り出します。ユーザー名とパスワードは、組み込みの欄（ID が username・password で、セクションに入っていないもの）。
pub(crate) fn login_from_item(item: &Value) -> Login {
    let raw: Vec<&Value> = item["fields"].as_array().into_iter().flatten().collect();
    let builtin = |id: &str| {
        raw.iter()
            .find(|f| {
                f["id"] == id
                    && f["sectionId"].as_str().is_none_or(str::is_empty)
                    && f["value"].as_str().is_some_and(|v| !v.is_empty())
            })
            .and_then(|f| f["value"].as_str().map(str::to_owned))
    };
    let sections: HashMap<&str, &str> = item["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["id"].as_str()?, s["title"].as_str()?)))
        .collect();
    let fields = raw
        .iter()
        .map(|f| {
            let section = f["sectionId"]
                .as_str()
                .and_then(|id| sections.get(id).copied())
                .filter(|title| !title.is_empty())
                .map(str::to_owned);
            let title = f["title"]
                .as_str()
                .filter(|t| !t.is_empty())
                .or(f["id"].as_str())
                .unwrap_or("")
                .to_owned();
            if f["fieldType"] == "Totp" {
                let content = &f["details"]["content"];
                let code = (f["details"]["type"] == "Otp")
                    .then(|| content["code"].as_str())
                    .flatten()
                    .filter(|c| !c.is_empty());
                return Field {
                    title,
                    section,
                    kind: Kind::Otp,
                    value: code.map(str::to_owned),
                    error: code.is_none().then(|| {
                        content["errorMessage"]
                            .as_str()
                            .unwrap_or("コードを取得できませんでした")
                            .to_owned()
                    }),
                };
            }
            Field {
                title,
                section,
                kind: if f["fieldType"] == "Concealed" {
                    Kind::Secret
                } else {
                    Kind::Text
                },
                value: f["value"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned),
                error: None,
            }
        })
        .collect();
    Login {
        title: item["title"]
            .as_str()
            .filter(|t| !t.is_empty())
            .unwrap_or("（名前なし）")
            .to_owned(),
        urls: item["websites"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| {
                w["url"]
                    .as_str()
                    .filter(|u| !u.is_empty())
                    .map(str::to_owned)
            })
            .collect(),
        username: builtin("username"),
        password: builtin("password"),
        fields,
    }
}

/// browser_fill_credential の fields で名指しされた欄（「セクション名/欄の名前」か、欄の名前。大文字・小文字は問わない）。
pub(crate) fn find_field<'a>(login: &'a Login, name: &str) -> Result<&'a Field, String> {
    let want = name.trim().to_lowercase();
    let mut found: Vec<&Field> = login
        .fields
        .iter()
        .filter(|f| f.name().to_lowercase() == want)
        .collect();
    if found.is_empty() {
        found = login
            .fields
            .iter()
            .filter(|f| f.title.to_lowercase() == want)
            .collect();
    }
    let names = || {
        let mut names: Vec<String> = login.fields.iter().map(Field::name).collect();
        names.dedup();
        if names.is_empty() {
            "（なし）".to_owned()
        } else {
            names.join("・")
        }
    };
    match found.as_slice() {
        [] => Err(format!(
            "1Password のアイテム「{}」に {name} という欄はありません（欄: {}）。何も入力していません。",
            login.title,
            names()
        )),
        [field] => {
            if field.kind == Kind::Otp && field.value.is_none() {
                return Err(format!(
                    "1Password がアイテム「{}」のワンタイムパスワードを取得できませんでした（{}）。何も入力していません。",
                    login.title,
                    field.error.as_deref().unwrap_or("")
                ));
            }
            if field.value.is_none() {
                return Err(format!(
                    "1Password のアイテム「{}」の {name} は空です。何も入力していません。",
                    login.title
                ));
            }
            Ok(field)
        }
        _ => Err(format!(
            "1Password のアイテム「{}」に {name} という欄が複数あります。「セクション/欄」の形式で 1 つを指定してください（欄: {}）。何も入力していません。",
            login.title,
            names()
        )),
    }
}

/// アイテムのワンタイムパスワード（今のコード）。
pub(crate) fn one_time_password(login: &Login) -> Result<String, String> {
    let otp = login
        .fields
        .iter()
        .find(|f| f.kind == Kind::Otp && f.value.is_some())
        .or_else(|| login.fields.iter().find(|f| f.kind == Kind::Otp))
        .ok_or_else(|| {
            format!(
                "1Password のアイテム「{}」にワンタイムパスワードはありません。何も入力していません。",
                login.title
            )
        })?;
    otp.value.clone().ok_or_else(|| {
        format!(
            "1Password がアイテム「{}」のワンタイムパスワードを取得できませんでした（{}）。何も入力していません。",
            login.title,
            otp.error.as_deref().unwrap_or("")
        )
    })
}

/// URL を（スキーム, ホスト, ポート）に分けます。スキームが無ければ https とみなします。URL の読み方は、
/// 内蔵ブラウザに許す先と同じ `browser_hosts::url_parts`（正本 1 か所）で、既定のポート（http 80・https 443）は空にします。
fn split_url(url: &str) -> Option<(String, String, String)> {
    use crate::browser_hosts::Written;
    let url = url.trim();
    // スキームがあるかの見分けは browser_hosts::written（正本 1 か所）。`mailto:a@b.com` のような http(s) でない
    // スキームは、https を付けてホストと読まない（b.com のサイトと取り違えない）。
    let with_scheme = match crate::browser_hosts::written(url) {
        Written::Url => url.to_owned(),
        Written::Host => format!("https://{url}"),
        Written::OtherScheme => return None,
    };
    let (scheme, host, port) = crate::browser_hosts::url_parts(&with_scheme)?;
    Some((
        scheme,
        host,
        port.map(|port| port.to_string()).unwrap_or_default(),
    ))
}

/// アイテムの URL のうち、今のページに合うもの。ホストが同じか、ページがその下のサブドメイン（1Password の拡張と同じ考え）。
/// アイテムの URL にポートがあれば、ポートも合わせます。ページは https に限ります（localhost と、アイテムの URL が http のものは http も可）。
pub(crate) fn matching_url<'a>(page: &str, item_urls: &'a [String]) -> Option<&'a str> {
    let (scheme, page_host, page_port) = split_url(page)?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let local = crate::browser::origin_of(page)
        .is_ok_and(|origin| crate::browser::is_local_origin(&origin));
    item_urls.iter().map(String::as_str).find(|raw| {
        let Some((item_scheme, host, port)) = split_url(raw) else {
            return false;
        };
        if item_scheme != "http" && item_scheme != "https" {
            return false;
        }
        let sub = host.contains('.') && page_host.ends_with(&format!(".{host}"));
        if page_host != host && !sub {
            return false;
        }
        if !port.is_empty() && port != page_port {
            return false;
        }
        scheme == "https" || local || (item_scheme == "http" && page_host == host)
    })
}

/// サイトごとに控えた 1Password のアイテムのリンク（fill_credential で item を渡さずに入れられるように）。
/// 控えるのはリンクだけで、秘密は控えません。足すのは人だけ（設定と、入れたあとの「次からも使う」の帯）。
/// site はホスト名（ポートを付けたときは host:port。localhost の開発サーバーを分けるため）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CredentialLink {
    pub site: String,
    pub link: String,
}

/// サイトの書き方をそろえます。example.com・https://example.com/login・localhost:3000 → ホスト名（とポート）。書き方が違えば None。
pub(crate) fn normalize_site(input: &str) -> Option<String> {
    use crate::browser_hosts::Written;
    let text = input.trim().to_ascii_lowercase();
    // サイトの欄は、ホスト（とポート）か URL を打つ所。バックスラッシュの入った書き方（`http:\\evil.test`）は、
    // 打ち間違いか紛らわしい書き方なので、サイトとして読まずに断る。
    if text.is_empty() || text.chars().any(char::is_whitespace) || text.contains('\\') {
        return None;
    }
    // スキームがあるかの見分けは browser_hosts::written（正本 1 か所）。
    let url = match crate::browser_hosts::written(&text) {
        Written::Url => text,
        Written::Host => format!("http://{text}"),
        Written::OtherScheme => return None,
    };
    let (scheme, host, port) = split_url(&url)?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let label = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.ends_with('-')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let ipv6 = host.starts_with('[')
        && host.ends_with(']')
        && host[1..host.len() - 1]
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
    if !ipv6 && !host.split('.').all(label) {
        return None;
    }
    if !port.is_empty() && port.parse::<u16>().is_err() {
        return None;
    }
    Some(if port.is_empty() {
        host
    } else {
        format!("{host}:{port}")
    })
}

/// ページの URL に合う控え（無ければ None）。ポートを付けて控えたものを先に見ます。照合はホスト名（とポート）がそのまま合うもの。
pub(crate) fn link_for_page<'a>(
    links: &'a [CredentialLink],
    page: &str,
) -> Option<&'a CredentialLink> {
    let (scheme, host, port) = split_url(page)?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let with_port = (!port.is_empty()).then(|| format!("{host}:{port}"));
    with_port
        .and_then(|site| links.iter().find(|link| link.site == site))
        .or_else(|| links.iter().find(|link| link.site == host))
}

/// 控えの一覧をそろえます（形の違うものを除き、同じサイトは後のものを残し、サイトの順に並べます）。
pub(crate) fn clean_links(links: impl IntoIterator<Item = CredentialLink>) -> Vec<CredentialLink> {
    let mut by_site = std::collections::BTreeMap::new();
    for link in links {
        let Some(site) = normalize_site(&link.site) else {
            continue;
        };
        if parse_item_ref(&link.link).is_err() {
            continue;
        }
        by_site.insert(
            site.clone(),
            CredentialLink {
                site,
                link: link.link.trim().to_owned(),
            },
        );
    }
    by_site.into_values().collect()
}

/// SDK の失敗を、エージェントに返す文にします（SDK のエラー文は値を含みません）。
pub(crate) fn failure(text: &str) -> String {
    let lower = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["desktop application not found", "could not load"]) {
        return "1Password アプリが見つかりません（/Applications に入っていないか、連携のライブラリを読み込めませんでした）。ユーザーに、Mac 用の 1Password アプリをインストールするよう依頼してください。".to_owned();
    }
    if is_denied(&lower) {
        return "ユーザーが 1Password で承認しなかったため、何も入力していません。ユーザーから依頼されない限り、再試行しないでください。".to_owned();
    }
    if has(&["channel is closed", "dropped", "not enabled", "connect"]) {
        return "1Password アプリに接続できませんでした。ユーザーに、1Password アプリを開いてロックを解除し、設定 → 開発者 の「1Password SDKs と連携」をオンにするよう依頼してください。".to_owned();
    }
    if lower.contains("locked") {
        return "1Password アプリがロックされています。ユーザーにロックを解除してもらってから、もう一度お試しください。".to_owned();
    }
    if lower.contains("account") && has(&["not found", "no account", "unknown"]) {
        return "リンクの 1Password のアカウントが、1Password アプリに見つかりません（ユーザーがそのアカウントにサインインしていない可能性があります）。".to_owned();
    }
    if has(&["not found", "no item", "invalid"]) {
        return "1Password のアイテムが見つかりません（リンクを確認するか、ユーザーに正しいアイテムを確認してください）。".to_owned();
    }
    let first: String = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect();
    format!("1Password がアイテムを読み込めませんでした: {first}")
}

fn is_denied(lower: &str) -> bool {
    ["denied", "declined", "dismiss", "cancel", "reject"]
        .iter()
        .any(|w| lower.contains(w))
}

/// 1Password アプリと話す相手（ライブラリの関数）。読み込みは初めて使うときに 1 回だけ。
pub(crate) struct Desktop {
    version: String,
    /// アカウント → SDK のクライアントの ID（承認はプロセスとアカウントごと）。
    clients: Mutex<HashMap<String, Value>>,
    library: std::sync::OnceLock<Result<ipc::Library, String>>,
}

impl Desktop {
    pub(crate) fn new(version: &str) -> Self {
        Self {
            version: version.to_owned(),
            clients: Mutex::default(),
            library: std::sync::OnceLock::new(),
        }
    }

    fn library(&self) -> Result<&ipc::Library, String> {
        self.library
            .get_or_init(ipc::Library::open)
            .as_ref()
            .map_err(Clone::clone)
    }

    fn client(&self, library: &ipc::Library, account: &str) -> Result<Value, String> {
        if let Some(id) = lock(&self.clients).get(account) {
            return Ok(id.clone());
        }
        // Python の SDK と同じ設定（SDK のつなぎ方を、その版に合わせています）。名前は 1Password の承認と連携の一覧に出ます。
        let config = json!({
            "programmingLanguage": "Python",
            "sdkVersion": "0050001",
            "integrationName": "tanacode-ex",
            "integrationVersion": self.version,
            "requestLibraryName": "reqwest",
            "requestLibraryVersion": "0.11.24",
            "os": std::env::consts::OS,
            "osVersion": "0.0.0",
            "architecture": std::env::consts::ARCH,
        });
        let answer = library.call(account, "init_client", &config.to_string())?;
        let id: Value = serde_json::from_str(&answer).map_err(|e| e.to_string())?;
        lock(&self.clients).insert(account.to_owned(), id.clone());
        Ok(id)
    }

    fn get(&self, item: &ItemRef) -> Result<Value, String> {
        let library = self.library()?;
        let client = self.client(library, &item.account)?;
        let invoke = json!({ "invocation": { "clientId": client, "parameters": {
            "name": "ItemsGet",
            "parameters": { "vault_id": item.vault, "item_id": item.item }
        } } });
        let answer = library.call(&item.account, "invoke", &invoke.to_string())?;
        serde_json::from_str(&answer)
            .map_err(|_| "1Password の応答を読み取れませんでした。".to_owned())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Source for Desktop {
    fn read(&self, item: &ItemRef) -> Result<Login, String> {
        let first = self.get(item);
        let got = match first {
            Ok(got) => Ok(got),
            // 承認が切れた・1Password アプリを開き直したなどで、古いクライアントが失敗し続けることがあるので、作り直して 1 回だけやり直す。
            // 断られたときは、また承認を求めることになるので、やり直さない。
            Err(error) if !is_denied(&error.to_lowercase()) && self.library().is_ok() => {
                lock(&self.clients).remove(&item.account);
                self.get(item)
            }
            Err(error) => Err(error),
        };
        got.map(|item| login_from_item(&item))
            .map_err(|error| failure(&error))
    }
}

/// 1Password アプリの `libop_sdk_ipc_client` を呼ぶところ。
mod ipc {
    use serde_json::{Value, json};

    /// macOS で 1Password アプリが連携のライブラリを置く場所（SDK と同じ）。
    fn candidates() -> Vec<std::path::PathBuf> {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        if cfg!(target_os = "macos") {
            paths.push(
                "/Applications/1Password.app/Contents/Frameworks/libop_sdk_ipc_client.dylib".into(),
            );
            if let Some(home) = home {
                paths.push(home.join(
                    "Applications/1Password.app/Contents/Frameworks/libop_sdk_ipc_client.dylib",
                ));
            }
        } else {
            paths.push("/usr/bin/1password/libop_sdk_ipc_client.so".into());
            paths.push("/opt/1Password/libop_sdk_ipc_client.so".into());
        }
        paths
    }

    type Send = unsafe extern "C" fn(*const u8, usize, *mut *mut u8, *mut usize, *mut usize) -> i32;
    type Free = unsafe extern "C" fn(*mut u8, usize, usize);

    pub(crate) struct Library {
        send: Send,
        free: Free,
    }

    impl Library {
        #[cfg(unix)]
        pub(crate) fn open() -> Result<Self, String> {
            let path = candidates()
                .into_iter()
                .find(|path| path.exists())
                .ok_or("1Password desktop application not found")?;
            let name = std::ffi::CString::new(path.to_string_lossy().as_bytes())
                .map_err(|e| e.to_string())?;
            // SAFETY: 1Password アプリのライブラリを開き、SDK と同じ形の関数を 2 つ引きます。閉じずに、アプリが終わるまで持ちます。
            unsafe {
                let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if handle.is_null() {
                    return Err("could not load the 1Password integration library".to_owned());
                }
                let send = libc::dlsym(handle, c"op_sdk_ipc_send_message".as_ptr());
                let free = libc::dlsym(handle, c"op_sdk_ipc_free_response".as_ptr());
                if send.is_null() || free.is_null() {
                    return Err("could not load the 1Password integration library".to_owned());
                }
                Ok(Self {
                    send: std::mem::transmute::<*mut libc::c_void, Send>(send),
                    free: std::mem::transmute::<*mut libc::c_void, Free>(free),
                })
            }
        }

        #[cfg(not(unix))]
        pub(crate) fn open() -> Result<Self, String> {
            Err("1Password desktop application not found".to_owned())
        }

        /// 1 回話します。1Password アプリが承認を求めると、答えるまで返りません。返すのは答えの中身（文字列）。
        pub(crate) fn call(
            &self,
            account: &str,
            kind: &str,
            payload: &str,
        ) -> Result<String, String> {
            let message = json!({
                "kind": kind,
                "account_name": account,
                "payload": crate::attachment::base64(payload.as_bytes()),
            })
            .to_string();
            let mut out: *mut u8 = std::ptr::null_mut();
            let mut len = 0usize;
            let mut cap = 0usize;
            // SAFETY: SDK と同じ引数で呼び、返った領域は読み終えてからライブラリに返します。
            let code = unsafe {
                (self.send)(
                    message.as_ptr(),
                    message.len(),
                    &mut out,
                    &mut len,
                    &mut cap,
                )
            };
            if code != 0 {
                let closed = if cfg!(target_os = "macos") { -3 } else { -2 };
                let dropped = if cfg!(target_os = "macos") { -7 } else { -5 };
                return Err(if code == closed {
                    "desktop app connection channel is closed".to_owned()
                } else if code == dropped {
                    "connection was unexpectedly dropped by the desktop app".to_owned()
                } else {
                    format!("internal error (return code {code})")
                });
            }
            // SAFETY: ライブラリが返した len バイトを写してから、返します。
            let bytes = unsafe {
                let bytes = std::slice::from_raw_parts(out, len).to_vec();
                (self.free)(out, len, cap);
                bytes
            };
            let answer: Value =
                serde_json::from_slice(&bytes).map_err(|_| "unreadable answer".to_owned())?;
            let payload: Vec<u8> = answer["payload"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
                .collect();
            let payload = String::from_utf8(payload).map_err(|_| "unreadable answer".to_owned())?;
            if answer["success"] == true {
                return Ok(payload);
            }
            // 失敗の中身は {"name": ..., "message": ...} のことがある。
            let typed: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
            Err(match (typed["name"].as_str(), typed["message"].as_str()) {
                (Some(name), Some(message)) => format!("{name}: {message}"),
                (None, Some(message)) => message.to_owned(),
                _ => payload,
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const LINK: &str = "https://start.1password.com/open/i?a=AAAAAAAAAAAAAAAAAAAAAAAAAA&v=bbbbbbbbbbbbbbbbbbbbbbbbbb&i=cccccccccccccccccccccccccc&h=my.1password.com";

    #[test]
    fn アイテムのリンクから_アカウント_保管庫_アイテムを読む() {
        let item = parse_item_ref(LINK).unwrap();
        assert_eq!(item.account, "AAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert_eq!(item.item, "cccccccccccccccccccccccccc");
        assert!(
            parse_item_ref("https://evil.example/open/i?a=AAAAAAAAAAAAAAAAAAAAAAAAAA").is_err()
        );
        assert!(parse_item_ref("https://start.1password.com/open/i?a=short&v=x&i=y").is_err());
        assert!(parse_item_ref("op://vault/item").is_err());
    }

    pub(crate) fn sample() -> Value {
        json!({
            "title": "社内ポータル",
            "websites": [{ "url": "https://example.com" }],
            "sections": [{ "id": "s1", "title": "追加" }],
            "fields": [
                { "id": "username", "title": "username", "fieldType": "Text", "value": "taro" },
                { "id": "password", "title": "password", "fieldType": "Concealed", "value": "hunter2" },
                { "id": "f1", "title": "顧客番号", "fieldType": "Text", "value": "C-42", "sectionId": "s1" },
                { "id": "f2", "title": "合言葉", "fieldType": "Concealed", "value": "ひみつ", "sectionId": "s1" },
                { "id": "f3", "title": "ワンタイムパスワード", "fieldType": "Totp", "value": "otpauth://x",
                  "details": { "type": "Otp", "content": { "code": "123456" } } }
            ]
        })
    }

    #[test]
    fn アイテムから値と欄を取り出し_名前で探す() {
        let login = login_from_item(&sample());
        assert_eq!(login.username.as_deref(), Some("taro"));
        assert_eq!(login.password.as_deref(), Some("hunter2"));
        assert_eq!(login.urls, ["https://example.com"]);
        assert_eq!(one_time_password(&login).unwrap(), "123456");
        assert_eq!(
            find_field(&login, "追加/顧客番号")
                .unwrap()
                .value
                .as_deref(),
            Some("C-42")
        );
        assert!(find_field(&login, "合言葉").unwrap().kind == Kind::Secret);
        let missing = find_field(&login, "暗証番号").err().unwrap();
        assert!(
            missing.contains("追加/顧客番号") && !missing.contains("C-42"),
            "{missing}"
        );
    }

    #[test]
    fn アイテムの_url_とページが合うときだけ入れる() {
        let urls = vec![
            "example.com".to_owned(),
            "http://intranet.local:8080".to_owned(),
        ];
        assert_eq!(
            matching_url("https://example.com/login", &urls),
            Some("example.com")
        );
        assert_eq!(
            matching_url("https://login.example.com/", &urls),
            Some("example.com")
        );
        assert_eq!(matching_url("https://example.com.evil.net/", &urls), None);
        assert_eq!(matching_url("http://example.com/", &urls), None);
        assert_eq!(
            matching_url("http://intranet.local:8080/a", &urls),
            Some("http://intranet.local:8080")
        );
        assert_eq!(matching_url("http://intranet.local:9090/a", &urls), None);
        let local = vec!["http://localhost:3000".to_owned()];
        assert!(matching_url("http://localhost:3000/login", &local).is_some());
    }

    #[test]
    fn 失敗の文には訳を書き_元の文は_1_行だけ添える() {
        assert!(failure("User denied the request").contains("承認しなかった"));
        assert!(failure("desktop app connection channel is closed").contains("SDKs と連携"));
        assert!(failure("weird\nsecond line").ends_with("weird"));
    }

    #[test]
    fn サイトの書き方をそろえ_ページに合う控えを選ぶ() {
        assert_eq!(
            normalize_site("Example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            normalize_site("https://example.com/login?x=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            normalize_site("localhost:3000").as_deref(),
            Some("localhost:3000")
        );
        assert_eq!(
            normalize_site("https://example.com:443/").as_deref(),
            Some("example.com")
        );
        for bad in [
            "",
            "ftp://example.com",
            "exa mple.com",
            "-a.com",
            "a..com",
            "a.com:99999",
        ] {
            assert_eq!(normalize_site(bad), None, "{bad}");
        }
        let link = |site: &str, id: char| CredentialLink {
            site: site.to_owned(),
            link: format!(
                "https://start.1password.com/open/i?a={}&v={}&i={}",
                "A".repeat(26),
                "b".repeat(26),
                id.to_string().repeat(26)
            ),
        };
        let links = clean_links([
            link("localhost", 'c'),
            link("http://localhost:3000/x", 'd'),
            link("bad site", 'e'),
            CredentialLink {
                site: "a.com".to_owned(),
                link: "https://example.com".to_owned(),
            },
            link("localhost", 'f'),
        ]);
        assert_eq!(
            links.iter().map(|l| l.site.as_str()).collect::<Vec<_>>(),
            ["localhost", "localhost:3000"]
        );
        assert!(links[0].link.ends_with(&"f".repeat(26)));
        assert_eq!(
            link_for_page(&links, "http://localhost:3000/a")
                .unwrap()
                .site,
            "localhost:3000"
        );
        assert_eq!(
            link_for_page(&links, "http://localhost:4000/a")
                .unwrap()
                .site,
            "localhost"
        );
        assert!(link_for_page(&links, "https://sub.localhost.test/").is_none());
        assert!(link_for_page(&links, "file:///localhost").is_none());
    }

    #[test]
    fn サイトの欄と照合は_http_でないスキームとバックスラッシュをサイトとして読まない() {
        // バックスラッシュの入った書き方は、`http` というサイトにも evil.test にもせず断る
        assert_eq!(normalize_site("http:\\\\evil.test"), None);
        assert_eq!(normalize_site("evil.test\\x"), None);
        // http(s) でないスキームは断る（ホストとポートの形は今までどおり受ける）
        assert_eq!(normalize_site("mailto:a@b.com"), None);
        assert_eq!(normalize_site("javascript:alert(1)"), None);
        assert_eq!(
            normalize_site("localhost:3000").as_deref(),
            Some("localhost:3000")
        );
        assert_eq!(
            normalize_site("https://Login.Example.com/a").as_deref(),
            Some("login.example.com")
        );
        // 照合でも、mailto: に https を付けて b.com と読まない（控えたサイトと取り違えない）
        let link = format!(
            "https://start.1password.com/open/i?a={}&v={}&i={}",
            "A".repeat(26),
            "b".repeat(26),
            "c".repeat(26)
        );
        let links = vec![CredentialLink {
            site: "b.com".to_owned(),
            link,
        }];
        assert!(link_for_page(&links, "mailto:a@b.com").is_none());
        assert!(link_for_page(&links, "javascript:location='https://b.com'").is_none());
        assert!(link_for_page(&links, "https://b.com/login").is_some());
        assert!(link_for_page(&links, "b.com").is_some());
    }
}
