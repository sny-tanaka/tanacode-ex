//! 各社の Web 検索を持たない接続に渡す、共通の Web 検索（Claude Code の WebSearch に当たる `web_search`）。
//!
//! 検索は、画面に出さない CEF のページだけで行います。検索の API と、検索のページを fetch で読む形は使いません。
//!
//! - 同梱の CEF で、画面に出さないページ（[`HiddenBrowser`]。本物は `cef_host::HiddenSearch`）に検索の結果の
//!   ページ（[`SEARCH_URL`]。既定は Google）を開き、描き終えた DOM を HTML で受け取って読みます。ページは
//!   人の内蔵ブラウザのプロファイル・cookie と分けた、ディスクに書かないプロファイルで開きます。
//! - Runtime の中から呼ぶので、ブラウザのツールを切ったエージェントや子エージェントからも使えます。
//! - 結果は、題・URL・抜き書きの組です。Google の転送の包み（`/url?q=`）はほどきます。
//! - 確認の画面（キャプチャ）・同意の画面が出たとき、ページの形が読めないときは、黙って空を返さず、
//!   [`SearchFailure`] として画面の言語の文言で知らせます。結果のある形のページで結果が 0 件のときだけ、
//!   「結果なし」を返します。
//! - 時間の上限は [`SEARCH_TIMEOUT`]、同時に開くページの数は [`MAX_OPEN_PAGES`]。時間切れでも、使い終わった
//!   ページは必ず閉じます（本物のブラウザは、受け取りの口を落とすとページを閉じる）。

use crate::tools::ToolResult;
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, LazyLock, OnceLock},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// 検索の結果のページの URL（既定は Google）。検索語などは下の名前の引数で足します。
pub(crate) const SEARCH_URL: &str = "https://www.google.com/search";
/// 検索語の引数の名前。
const QUERY_PARAM: &str = "q";
/// 画面の言語の引数の名前（値は `ja`・`en`）。
const LANGUAGE_PARAM: &str = "hl";
/// 1 ページの結果の数の引数の名前と、その値。
const COUNT_PARAM: &str = "num";
const RESULTS_PER_PAGE: usize = 10;
/// 1 回の検索の時間の上限（ページを開く順番を待つ時間も入れる）。
pub(crate) const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
/// 同時に開く、見えない検索のページの数。
pub(crate) const MAX_OPEN_PAGES: usize = 2;
/// 返す結果の数の上限。
const MAX_RESULTS: usize = 10;
/// 抜き書きの字の数の上限。
const MAX_SNIPPET_CHARS: usize = 300;
/// 確認の画面（キャプチャ）の URL の道の頭（Google は `/sorry/index` に移す）。
const CAPTCHA_PATH_PREFIX: &str = "/sorry/";
/// 確認の画面の印（ページの中の部品）。
const CAPTCHA_SELECTOR: &str =
    "form#captcha-form, #recaptcha, .g-recaptcha, iframe[src*=\"recaptcha\"]";
/// 同意の画面のホストの頭（`consent.google.com` など）。
const CONSENT_HOST_PREFIX: &str = "consent.";
/// 同意の画面の印（結果のページに重ねて出る同意の窓の送り先）。
const CONSENT_SELECTOR: &str = "form[action*=\"consent.google\"]";
/// 結果を入れる枠（先のものから探す。どれも無いページは、形が読めないとする）。
const RESULTS_SELECTORS: [&str; 2] = ["#rso", "#search"];
/// 結果が 0 件のときにページに出る文（`hl` で頼む日本語と英語）。結果のリンクも、これも無いページは、形が読めない
/// とする（黙って 0 件を返さない）。
///
/// 文の字で見るわけ: 0 件のページだけに出る、作りの要素の印が見当たらないため。0 件の文を入れる `#topstuff`・
/// `#botstuff` の枠は結果のあるページにも出て、中の要素の class は短い自動の名前（`card-section` など、変わる）で、
/// `id`・`role`・`data-*` の決まった印もありません。文は `hl` で言語を決めて頼むので、この 2 つの言語だけを持ちます。
const NO_RESULTS_TEXTS: [&str; 3] = [
    "did not match any documents",
    "No results found for",
    "に一致する情報は見つかりませんでした",
];
/// 結果の題（この中の見出し `h3` を持つリンクを、結果とみなす）。
const TITLE_SELECTOR: &str = "h3";
const LINK_SELECTOR: &str = "a[href]";
/// 抜き書きの部品。
const SNIPPET_SELECTOR: &str = "[data-sncf], .VwiC3b, [style*=\"-webkit-line-clamp\"]";
/// Google の転送の包みの道と、もとの URL を持つ引数の名前（先のものから見る）。
const REDIRECT_PATH: &str = "/url";
const REDIRECT_PARAMS: [&str; 2] = ["q", "url"];
/// Google の検索のホストの、国の接尾の前の名前。
const GOOGLE_NAME: &str = "google.";
/// 検索の画面のホストの頭（`google.<国の接尾>` と `www.google.<国の接尾>`）。
const SEARCH_HEADS: [&str; 2] = ["", "www."];
/// Google の検索の国の接尾（`.google.` の後ろの部分）。覚えから書いた。本物の一覧（supported_domains、
/// `https://www.google.com/supported_domains`）とは照らしていない。ここに無い接尾の `google.<接尾>`
/// （`google.example.com` の `example.com` など）は、Google の検索の画面とはみなしません。
const GOOGLE_SUFFIXES: &[&str] = &[
    "com", "ad", "ae", "com.af", "com.ag", "al", "am", "co.ao", "com.ar", "as", "at", "com.au",
    "az", "ba", "com.bd", "be", "bf", "bg", "com.bh", "bi", "bj", "com.bn", "com.bo", "com.br",
    "bs", "bt", "co.bw", "by", "com.bz", "ca", "cd", "cf", "cg", "ch", "ci", "co.ck", "cl", "cm",
    "cn", "com.co", "co.cr", "com.cu", "cv", "com.cy", "cz", "de", "dj", "dk", "dm", "com.do",
    "dz", "com.ec", "ee", "com.eg", "es", "com.et", "fi", "com.fj", "fm", "fr", "ga", "ge", "gg",
    "com.gh", "com.gi", "gl", "gm", "gr", "com.gt", "gy", "com.hk", "hn", "hr", "ht", "hu",
    "co.id", "ie", "co.il", "im", "co.in", "iq", "is", "it", "je", "com.jm", "jo", "co.jp",
    "co.ke", "com.kh", "ki", "kg", "co.kr", "com.kw", "kz", "la", "com.lb", "li", "lk", "co.ls",
    "lt", "lu", "lv", "com.ly", "co.ma", "md", "me", "mg", "mk", "ml", "com.mm", "mn", "com.mt",
    "mu", "mv", "mw", "com.mx", "com.my", "co.mz", "com.na", "com.ng", "com.ni", "ne", "nl", "no",
    "com.np", "nr", "nu", "co.nz", "com.om", "com.pa", "com.pe", "com.pg", "com.ph", "com.pk",
    "pl", "pn", "com.pr", "ps", "pt", "com.py", "com.qa", "ro", "ru", "rw", "com.sa", "com.sb",
    "sc", "se", "com.sg", "sh", "si", "sk", "com.sl", "sn", "so", "sm", "sr", "st", "com.sv", "td",
    "tg", "co.th", "com.tj", "tl", "tm", "tn", "to", "com.tr", "tt", "com.tw", "co.tz", "com.ua",
    "co.ug", "co.uk", "com.uy", "co.uz", "com.vc", "co.ve", "co.vi", "com.vn", "vu", "ws", "rs",
    "co.za", "co.zm", "co.zw", "cat",
];

pub(crate) fn definition() -> Value {
    crate::tools::function(
        crate::provider::WEB_SEARCH,
        "Search the web and return result titles, URLs and short snippets. Use web_fetch to read a result in full. Read-only.",
        json!({
            "query":{"type":"string","description":"Search query."},
            "allowed_domains":{"type":"array","items":{"type":"string"},"description":"Only return results from these domains (subdomains included). Optional."},
            "blocked_domains":{"type":"array","items":{"type":"string"},"description":"Never return results from these domains (subdomains included). Optional."}
        }),
        &["query"],
    )
}

/// 見えないページで描き終えた検索の結果のページ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rendered {
    /// 描き終えたときの URL（転送のあと）。
    pub url: String,
    /// 描き終えた DOM の HTML。
    pub html: String,
}

/// 見えないページを描けなかったわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RenderError {
    /// 内蔵ブラウザ（CEF）をまだ始めていない・終えている途中。
    NotReady,
    /// CEF を始められなかった・ページを作れなかった（CEF の側の原文）。
    Failed(String),
    /// ページを読み込めなかった（Chromium の原文）。
    LoadFailed(String),
    /// 描き終える前にページが閉じた。
    Closed,
}

/// 見えないページの描き終わりを待つもの。
pub(crate) type RenderFuture = Pin<Box<dyn Future<Output = Result<Rendered, RenderError>> + Send>>;

/// 画面に出さないページで URL を開き、描き終えた HTML を返すもの（本物は CEF。テストは偽物）。
/// 返した待ちを落とすと（時間切れなど）、ページを閉じます。
///
/// `permit` は同時に開くページの数の歯止めの 1 枠で、ページが閉じ終えるまで（CEF の `on_before_close`）持ち、
/// 閉じ終えたら離します（閉じている途中のページも数える）。
pub(crate) trait HiddenBrowser: Send + Sync {
    fn render(&self, url: String, permit: OwnedSemaphorePermit) -> RenderFuture;
}

/// アプリが入れた、見えないページのブラウザ（CEF を始めたときに入れる）。
static BROWSER: OnceLock<Arc<dyn HiddenBrowser>> = OnceLock::new();
/// 同時に開くページの数の歯止め。
static OPEN_PAGES: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_OPEN_PAGES)));

/// 見えないページのブラウザを入れます（CEF を始めたときに 1 回）。
pub(crate) fn install(browser: Arc<dyn HiddenBrowser>) {
    let _ = BROWSER.set(browser);
}

/// 共通の Web 検索が失敗したわけ。文言は画面の言語（`assets/locales`）で出します。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SearchFailure {
    /// このエージェントには共通の Web 検索を渡していない（各社の検索を持つ・設定で切った）。
    NotOffered,
    NoQuery,
    /// 内蔵ブラウザ（CEF）の準備ができていない。
    NotReady,
    /// CEF がページを作れなかった（原文）。
    BrowserFailed(String),
    /// 検索のページを読み込めなかった（原文）。
    LoadFailed(String),
    /// 時間の上限のうちに描き終えなかった。
    Timeout,
    /// 描き終える前にページが閉じた。
    Closed,
    /// 確認の画面（キャプチャ）が出た。
    Captcha,
    /// 同意の画面が出た。
    Consent,
    /// ページの形が読めなかった（結果の枠が無い）。
    Unreadable,
}

impl SearchFailure {
    fn key(&self) -> &'static str {
        match self {
            Self::NotOffered => "web_search_not_offered",
            Self::NoQuery => "web_search_no_query",
            Self::NotReady => "web_search_not_ready",
            Self::BrowserFailed(_) => "web_search_browser_failed",
            Self::LoadFailed(_) => "web_search_load_failed",
            Self::Timeout => "web_search_timeout",
            Self::Closed => "web_search_closed",
            Self::Captcha => "web_search_captcha",
            Self::Consent => "web_search_consent",
            Self::Unreadable => "web_search_unreadable",
        }
    }

    /// 画面の言語の文言（原文のあるものは添える）。
    pub(crate) fn message(&self) -> String {
        let text =
            crate::locale::text(self.key()).replace("{n}", &SEARCH_TIMEOUT.as_secs().to_string());
        match self {
            Self::BrowserFailed(detail) | Self::LoadFailed(detail) => format!("{text} ({detail})"),
            _ => text,
        }
    }

    fn of(error: RenderError) -> Self {
        match error {
            RenderError::NotReady => Self::NotReady,
            RenderError::Failed(detail) => Self::BrowserFailed(detail),
            RenderError::LoadFailed(detail) => Self::LoadFailed(detail),
            RenderError::Closed => Self::Closed,
        }
    }
}

/// 共通の Web 検索（Runtime から呼ぶ）。
pub(crate) async fn search(args: &Value) -> ToolResult {
    match BROWSER.get() {
        Some(browser) => search_with(browser.as_ref(), &OPEN_PAGES, SEARCH_TIMEOUT, args).await,
        None => ToolResult::error(SearchFailure::NotReady.message()),
    }
}

/// [`search`] の中身。ブラウザ・同時に開く数の歯止め・時間の上限を外から受けます（テストで偽物を渡すため）。
async fn search_with(
    browser: &dyn HiddenBrowser,
    gate: &Arc<Semaphore>,
    timeout: Duration,
    args: &Value,
) -> ToolResult {
    match search_hits(browser, gate, timeout, args).await {
        Ok((query, hits)) => ToolResult::ok(present_hits(&query, &hits)),
        Err(failure) => ToolResult::error(failure.message()),
    }
}

async fn search_hits(
    browser: &dyn HiddenBrowser,
    gate: &Arc<Semaphore>,
    timeout: Duration,
    args: &Value,
) -> Result<(String, Vec<Hit>), SearchFailure> {
    let query = args["query"]
        .as_str()
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .ok_or(SearchFailure::NoQuery)?
        .to_owned();
    let allowed = domains(&args["allowed_domains"]);
    let blocked = domains(&args["blocked_domains"]);
    let url = search_url(&query, crate::locale::is_japanese());
    let rendered = tokio::time::timeout(timeout, async {
        // 枠はページに渡し、ページが閉じ終えたときに離す（ここで持ったままにすると、閉じている途中のページを数えない）。
        let permit = gate
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| RenderError::Closed)?;
        browser.render(url, permit).await
    })
    .await
    .map_err(|_| SearchFailure::Timeout)?
    .map_err(SearchFailure::of)?;
    let hits = tokio::task::spawn_blocking(move || read_page(&rendered))
        .await
        .map_err(|_| SearchFailure::Unreadable)??;
    let hits = hits
        .into_iter()
        .filter(|hit| keeps(&hit.url, &allowed, &blocked))
        .take(MAX_RESULTS)
        .collect();
    Ok((query, hits))
}

/// 検索の結果のページの URL。
fn search_url(query: &str, japanese: bool) -> String {
    let mut url = Url::parse(SEARCH_URL).expect("SEARCH_URL は URL");
    url.query_pairs_mut()
        .append_pair(QUERY_PARAM, query)
        .append_pair(LANGUAGE_PARAM, if japanese { "ja" } else { "en" })
        .append_pair(COUNT_PARAM, &RESULTS_PER_PAGE.to_string());
    url.to_string()
}

/// 検索の結果の 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hit {
    title: String,
    url: String,
    snippet: String,
}

fn selector(text: &str) -> scraper::Selector {
    scraper::Selector::parse(text).expect("決め打ちの CSS セレクター")
}

/// 描き終えたページを読みます。確認・同意の画面と、形の読めないページは失敗にします。
fn read_page(rendered: &Rendered) -> Result<Vec<Hit>, SearchFailure> {
    if let Ok(url) = Url::parse(&rendered.url) {
        if url.path().starts_with(CAPTCHA_PATH_PREFIX) {
            return Err(SearchFailure::Captcha);
        }
        if url
            .host_str()
            .is_some_and(|host| host.starts_with(CONSENT_HOST_PREFIX))
        {
            return Err(SearchFailure::Consent);
        }
    }
    let document = scraper::Html::parse_document(&rendered.html);
    if document
        .select(&selector(CAPTCHA_SELECTOR))
        .next()
        .is_some()
    {
        return Err(SearchFailure::Captcha);
    }
    if document
        .select(&selector(CONSENT_SELECTOR))
        .next()
        .is_some()
    {
        return Err(SearchFailure::Consent);
    }
    let container = RESULTS_SELECTORS
        .iter()
        .find_map(|results| document.select(&selector(results)).next())
        .ok_or(SearchFailure::Unreadable)?;
    let (hits, links) = hits_in(container);
    // 見出しのあるリンクが 1 つも無いのに、0 件の印も無いページは、形が変わったとみなす（黙って 0 件にしない）。
    if links == 0 {
        let page_text = text_of(document.root_element());
        if !NO_RESULTS_TEXTS.iter().any(|text| page_text.contains(text)) {
            return Err(SearchFailure::Unreadable);
        }
    }
    Ok(hits)
}

fn text_of(element: scraper::ElementRef) -> String {
    element
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 結果の枠の中の、見出し（`h3`）を持つリンクを結果として読みます。見出しのあるリンクの数（Google 自身の画面などで
/// 結果に入れなかった物も数える）も返します。
fn hits_in(container: scraper::ElementRef) -> (Vec<Hit>, usize) {
    let title = selector(TITLE_SELECTOR);
    let snippet = selector(SNIPPET_SELECTOR);
    let mut hits: Vec<Hit> = Vec::new();
    let mut links = 0;
    for link in container.select(&selector(LINK_SELECTOR)) {
        let Some(heading) = link.select(&title).next() else {
            continue;
        };
        links += 1;
        let Some(url) = link.value().attr("href").and_then(result_url) else {
            continue;
        };
        if hits.iter().any(|hit| hit.url == url) {
            continue;
        }
        let title = text_of(heading);
        let block = result_block(container, link);
        let snippet = block
            .select(&snippet)
            .next()
            .map(text_of)
            .unwrap_or_else(|| text_of(block).replacen(&title, "", 1).trim().to_owned());
        hits.push(Hit {
            title,
            url,
            snippet: crate::tools::truncate_chars(&snippet, MAX_SNIPPET_CHARS),
        });
    }
    (hits, links)
}

/// リンクを含む 1 つの結果の囲み（見出しを 1 つだけ持つ、いちばん外の祖先。結果の枠は越えない）。
fn result_block<'a>(
    container: scraper::ElementRef<'a>,
    link: scraper::ElementRef<'a>,
) -> scraper::ElementRef<'a> {
    let title = selector(TITLE_SELECTOR);
    let mut block = link;
    while let Some(parent) = block.parent().and_then(scraper::ElementRef::wrap) {
        if parent.id() == container.id() || parent.select(&title).count() > 1 {
            break;
        }
        block = parent;
    }
    block
}

/// 結果のリンクの URL。Google の転送の包み（`/url?q=…`）はほどき、Google の検索の画面とその周りの道
/// （[`EXCLUDED`]）と、http(s) でない物は除きます。
fn result_url(href: &str) -> Option<String> {
    let base = Url::parse(SEARCH_URL).ok()?;
    let url = base.join(href).ok()?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let target = if is_search_host(&host) && url.path() == REDIRECT_PATH {
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let wrapped = REDIRECT_PARAMS.iter().find_map(|name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        })?;
        Url::parse(&wrapped).ok()?
    } else {
        url
    };
    (matches!(target.scheme(), "http" | "https") && !is_excluded(&target))
        .then(|| target.to_string())
}

/// 結果から除く、Google の検索の画面とその周りの道の 1 つの決まり（表は [`EXCLUDED`]）。
#[derive(Clone, Copy, Debug)]
enum Excluded {
    /// 検索の画面のホスト（`google.<国の接尾>`・`www.google.<国の接尾>`）の、この道（とその下）。`/` はその道だけ。
    SearchPath(&'static str),
    /// `<この名前>.google.<国の接尾>` のすべての道（`maps.google.*`）。
    GoogleSubdomain(&'static str),
    /// このホストのすべての道。
    Host(&'static str),
    /// このホストの、この道（とその下）。
    HostPath(&'static str, &'static str),
    /// このドメインとその下のホストのすべて（広告）。
    Domain(&'static str),
}

/// 結果から除く物の表（ここ 1 か所）。これに当たらない Google のページ（`cloud.google.com`・
/// `developers.google.com`・`support.google.com` のほかの道・`ai.google.dev`・`blog.google` など）は、答えのページ
/// として残します。
const EXCLUDED: [Excluded; 21] = [
    Excluded::SearchPath("/"),
    Excluded::SearchPath("/search"),
    Excluded::SearchPath(REDIRECT_PATH),
    Excluded::SearchPath("/imgres"),
    Excluded::SearchPath("/preferences"),
    Excluded::SearchPath("/setprefs"),
    Excluded::SearchPath("/advanced_search"),
    Excluded::SearchPath("/webhp"),
    Excluded::SearchPath("/sorry"),
    Excluded::SearchPath("/maps"),
    Excluded::SearchPath("/intl"),
    Excluded::SearchPath("/history"),
    // 広告のクリックの道。
    Excluded::SearchPath("/aclk"),
    Excluded::GoogleSubdomain("maps"),
    Excluded::Host("accounts.google.com"),
    Excluded::Host("policies.google.com"),
    Excluded::Host("webcache.googleusercontent.com"),
    Excluded::HostPath("support.google.com", "/websearch"),
    Excluded::Domain("googleadservices.com"),
    Excluded::Domain("doubleclick.net"),
    Excluded::Domain("googlesyndication.com"),
];

/// `path` が `prefix` の道か、その下か（`/` はその道だけ）。
fn path_under(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return path == "/" || path.is_empty();
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl Excluded {
    fn matches(self, host: &str, path: &str) -> bool {
        match self {
            Self::SearchPath(prefix) => is_search_host(host) && path_under(path, prefix),
            Self::GoogleSubdomain(name) => {
                google_head(host).is_some_and(|head| head.strip_suffix('.') == Some(name))
            }
            Self::Host(known) => host == known,
            Self::HostPath(known, prefix) => host == known && path_under(path, prefix),
            Self::Domain(domain) => under(host, domain),
        }
    }
}

/// 結果から除く物か。
fn is_excluded(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    EXCLUDED.iter().any(|rule| rule.matches(&host, url.path()))
}

/// `host` が `<頭>google.<国の接尾>` なら、その頭（`""`・`"www."`・`"maps."` など）。国の接尾は [`GOOGLE_SUFFIXES`]。
fn google_head(host: &str) -> Option<&str> {
    GOOGLE_SUFFIXES.iter().find_map(|suffix| {
        let head = host.strip_suffix(suffix)?.strip_suffix(GOOGLE_NAME)?;
        (head.is_empty() || head.ends_with('.')).then_some(head)
    })
}

/// 検索の画面のホスト（`google.<国の接尾>`・`www.google.<国の接尾>`）か。
fn is_search_host(host: &str) -> bool {
    google_head(host).is_some_and(|head| SEARCH_HEADS.contains(&head))
}

fn domains(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(normalize_domain)
                .filter(|domain| !domain.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// `https://Example.com/` や `*.example.com` を `example.com` にそろえます。
fn normalize_domain(domain: &str) -> String {
    let domain = domain.trim().to_ascii_lowercase();
    let domain = domain
        .split_once("://")
        .map_or(domain.as_str(), |(_, rest)| rest);
    domain
        .split('/')
        .next()
        .unwrap_or_default()
        .trim_start_matches("*.")
        .trim_end_matches('.')
        .to_owned()
}

/// `host` が `domain` か、その下のホストか。
fn under(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// 絞り込み（`allowed`・`blocked`）に合う結果か。
fn keeps(url: &str, allowed: &[String], blocked: &[String]) -> bool {
    let Some(host) = Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
    else {
        return false;
    };
    (allowed.is_empty() || allowed.iter().any(|domain| under(&host, domain)))
        && !blocked.iter().any(|domain| under(&host, domain))
}

fn present_hits(query: &str, hits: &[Hit]) -> String {
    if hits.is_empty() {
        return format!("No results for \"{query}\".");
    }
    let mut out = format!("Results for \"{query}\":\n");
    for (index, hit) in hits.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n   {}\n", index + 1, hit.title, hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
    }
    out.push_str("\nUse web_fetch to read a result in full.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    /// 偽の見えないブラウザ。開いた数・閉じた数・同時に開いていた数の最大を数えます。
    #[derive(Default)]
    struct FakeBrowser {
        /// 返す物（無ければ、いつまでも描き終えない）。
        reply: Option<Result<Rendered, RenderError>>,
        /// 描き終えるまでの時間。
        delay: Duration,
        /// 描き終えて返してから、ページが閉じ終えるまでの時間（本物の `on_before_close` が遅れて届くのと同じ）。
        close_delay: Duration,
        opened: Arc<AtomicUsize>,
        closed: Arc<AtomicUsize>,
        open_now: Arc<AtomicUsize>,
        most_open: Arc<AtomicUsize>,
        urls: Arc<Mutex<Vec<String>>>,
        /// ページが閉じ終えるたびに鳴らす合図（待つ側は時間でなく、これで起きる）。
        closed_signal: Arc<tokio::sync::Notify>,
    }

    /// 偽のページ。落とすと閉じ終えたと数え、同時に開く数の枠を離します（本物が `on_before_close` で離すのと同じ）。
    struct FakePage {
        closed: Arc<AtomicUsize>,
        open_now: Arc<AtomicUsize>,
        closed_signal: Arc<tokio::sync::Notify>,
        _permit: OwnedSemaphorePermit,
    }

    impl Drop for FakePage {
        fn drop(&mut self) {
            self.open_now.fetch_sub(1, Ordering::SeqCst);
            self.closed.fetch_add(1, Ordering::SeqCst);
            self.closed_signal.notify_waiters();
        }
    }

    impl HiddenBrowser for FakeBrowser {
        fn render(&self, url: String, permit: OwnedSemaphorePermit) -> RenderFuture {
            self.urls.lock().unwrap().push(url);
            self.opened.fetch_add(1, Ordering::SeqCst);
            let now = self.open_now.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_open.fetch_max(now, Ordering::SeqCst);
            let page = FakePage {
                closed: self.closed.clone(),
                open_now: self.open_now.clone(),
                closed_signal: self.closed_signal.clone(),
                _permit: permit,
            };
            let reply = self.reply.clone();
            let (delay, close_delay) = (self.delay, self.close_delay);
            Box::pin(async move {
                // 待ちを落とされたら（時間切れ）、ページもすぐ閉じる。
                let page = page;
                tokio::time::sleep(delay).await;
                let Some(reply) = reply else {
                    return std::future::pending().await;
                };
                // 返したあとで、閉じ終える。
                tokio::spawn(async move {
                    tokio::time::sleep(close_delay).await;
                    drop(page);
                });
                reply
            })
        }
    }

    fn page(url: &str, html: &str) -> Option<Result<Rendered, RenderError>> {
        Some(Ok(Rendered {
            url: url.to_owned(),
            html: html.to_owned(),
        }))
    }

    const RESULTS: &str = r##"<html><body><div id="search"><div id="rso">
        <div class="g"><div><a href="/url?q=https://www.rust-lang.org/ja/&amp;sa=U&amp;ved=x"><h3>Rust  プログラミング言語</h3><cite>www.rust-lang.org › ja</cite></a></div>
          <div class="VwiC3b">速く、 信頼できる。</div></div>
        <div class="g"><a href="https://doc.rust-lang.org/book/"><h3>The Book</h3></a><span>本の説明</span></div>
        <div class="g"><a href="https://doc.rust-lang.org/book/"><h3>The Book（重なり）</h3></a></div>
        <div><a href="/search?q=rust+tutorial"><h3>関連する検索</h3></a></div>
        <div><a href="https://maps.google.com/x"><h3>地図</h3></a></div>
        <div><a href="javascript:void(0)"><h3>壊れた</h3></a></div>
        <a href="https://example.com/no-heading">見出しの無いリンク</a>
      </div></div></body></html>"##;

    #[test]
    fn 結果の枠から題_url_抜き書きを読み_転送の包みをほどく() {
        let hits = read_page(&Rendered {
            url: "https://www.google.com/search?q=rust".to_owned(),
            html: RESULTS.to_owned(),
        })
        .unwrap();
        assert_eq!(
            hits,
            vec![
                Hit {
                    title: "Rust プログラミング言語".to_owned(),
                    url: "https://www.rust-lang.org/ja/".to_owned(),
                    snippet: "速く、 信頼できる。".to_owned(),
                },
                Hit {
                    title: "The Book".to_owned(),
                    url: "https://doc.rust-lang.org/book/".to_owned(),
                    snippet: "本の説明".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn 確認と同意の画面と_形の読めないページは失敗にする() {
        let read = |url: &str, html: &str| {
            read_page(&Rendered {
                url: url.to_owned(),
                html: html.to_owned(),
            })
        };
        let ok = "<div id=\"search\"></div>";
        assert_eq!(
            read("https://www.google.com/sorry/index?continue=x", ok),
            Err(SearchFailure::Captcha)
        );
        assert_eq!(
            read(
                "https://www.google.com/search?q=a",
                "<div id=\"search\"></div><form id=\"captcha-form\"></form>"
            ),
            Err(SearchFailure::Captcha)
        );
        assert_eq!(
            read("https://consent.google.com/ml?continue=x", ok),
            Err(SearchFailure::Consent)
        );
        assert_eq!(
            read(
                "https://www.google.com/search?q=a",
                "<div id=\"search\"></div><form action=\"https://consent.google.com/save\"></form>"
            ),
            Err(SearchFailure::Consent)
        );
        assert_eq!(
            read("https://www.google.com/search?q=a", "<p>何か別のページ</p>"),
            Err(SearchFailure::Unreadable)
        );
        // 結果の枠があっても、リンクも 0 件の印も無ければ、黙って 0 件にしない。
        assert_eq!(
            read("https://www.google.com/search?q=a", ok),
            Err(SearchFailure::Unreadable)
        );
    }

    #[test]
    fn 検索の_url_は検索語と画面の言語と件数を持つ() {
        let url = Url::parse(&search_url("東京 天気", true)).unwrap();
        assert_eq!(url.host_str(), Some("www.google.com"));
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert!(pairs.contains(&("q".to_owned(), "東京 天気".to_owned())));
        assert!(pairs.contains(&("hl".to_owned(), "ja".to_owned())));
        assert!(pairs.contains(&("num".to_owned(), "10".to_owned())));
        assert!(search_url("a", false).contains("hl=en"));
    }

    #[test]
    fn 検索の結果はドメインで絞れる() {
        let allowed = vec![normalize_domain("https://Rust-Lang.org/")];
        assert_eq!(allowed, vec!["rust-lang.org".to_owned()]);
        assert!(keeps("https://doc.rust-lang.org/book/", &allowed, &[]));
        assert!(!keeps("https://example.com/", &allowed, &[]));
        let blocked = vec![normalize_domain("*.example.com")];
        assert!(!keeps("https://example.com/", &[], &blocked));
        assert!(!keeps("https://www.example.com/", &[], &blocked));
        assert!(keeps("https://notexample.com/", &[], &blocked));
    }

    #[test]
    fn 失敗の文言は日本語と英語の両方にある() {
        for failure in [
            SearchFailure::NotOffered,
            SearchFailure::NoQuery,
            SearchFailure::NotReady,
            SearchFailure::BrowserFailed(String::new()),
            SearchFailure::LoadFailed(String::new()),
            SearchFailure::Timeout,
            SearchFailure::Closed,
            SearchFailure::Captcha,
            SearchFailure::Consent,
            SearchFailure::Unreadable,
        ] {
            for japanese in [true, false] {
                let text = crate::locale::text_in(japanese, failure.key());
                assert_ne!(text, failure.key(), "{failure:?} {japanese}");
            }
        }
    }

    #[tokio::test]
    async fn 偽のブラウザで検索し_結果を返して_ページを閉じる() {
        let browser = FakeBrowser {
            reply: page("https://www.google.com/search?q=rust", RESULTS),
            ..Default::default()
        };
        let gate = Arc::new(Semaphore::new(MAX_OPEN_PAGES));
        let result = search_with(
            &browser,
            &gate,
            SEARCH_TIMEOUT,
            &json!({"query":" rust ","blocked_domains":["doc.rust-lang.org"]}),
        )
        .await;
        closed_soon(&browser, 1).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.contains("1. Rust プログラミング言語\n   https://www.rust-lang.org/ja/\n   速く、 信頼できる。"),
            "{}",
            result.content
        );
        assert!(!result.content.contains("The Book"), "{}", result.content);
        assert!(browser.urls.lock().unwrap()[0].starts_with(SEARCH_URL));
        assert_eq!(browser.opened.load(Ordering::SeqCst), 1);
        assert_eq!(browser.closed.load(Ordering::SeqCst), 1);
    }

    /// 閉じ終えるのを待つ上限（合図が来ないまま止まったときに、試しを失敗にするためだけの歯止め）。
    const CLOSE_WAIT: Duration = crate::test_wait::LIMIT;

    /// `count` 枚のページが閉じ終えるのを、閉じ終えた合図で待ちます。合図が来ないまま上限を過ぎたら、その場で失敗。
    async fn closed_soon(browser: &FakeBrowser, count: usize) {
        loop {
            // 数を見る前に待ちを作る（見たあと待つまでの間に鳴った合図も受ける）。
            let signal = browser.closed_signal.notified();
            let closed = browser.closed.load(Ordering::SeqCst);
            if closed >= count {
                return;
            }
            if tokio::time::timeout(CLOSE_WAIT, signal).await.is_err() {
                panic!(
                    "{count} 枚のページが閉じ終えるのを待ちましたが、{closed} 枚しか閉じませんでした。"
                );
            }
        }
    }

    #[tokio::test]
    async fn 失敗は黙らずに文言で返し_時間切れでもページを閉じる() {
        let gate = Arc::new(Semaphore::new(MAX_OPEN_PAGES));
        let captcha = FakeBrowser {
            reply: page(
                "https://www.google.com/sorry/index",
                "<form id=\"captcha-form\">",
            ),
            ..Default::default()
        };
        let result = search_with(&captcha, &gate, SEARCH_TIMEOUT, &json!({"query":"a"})).await;
        assert!(result.is_error);
        assert_eq!(result.content, SearchFailure::Captcha.message());

        let load = FakeBrowser {
            reply: Some(Err(RenderError::LoadFailed(
                "ERR_NAME_NOT_RESOLVED".to_owned(),
            ))),
            ..Default::default()
        };
        let result = search_with(&load, &gate, SEARCH_TIMEOUT, &json!({"query":"a"})).await;
        assert!(result.is_error);
        assert!(
            result.content.contains("ERR_NAME_NOT_RESOLVED"),
            "{}",
            result.content
        );

        let stuck = FakeBrowser::default();
        let result = search_with(
            &stuck,
            &gate,
            Duration::from_millis(20),
            &json!({"query":"a"}),
        )
        .await;
        assert!(result.is_error);
        assert_eq!(result.content, SearchFailure::Timeout.message());
        assert_eq!(stuck.opened.load(Ordering::SeqCst), 1);
        assert_eq!(stuck.closed.load(Ordering::SeqCst), 1);

        let none = search_with(&stuck, &gate, SEARCH_TIMEOUT, &json!({"query":" "})).await;
        assert_eq!(none.content, SearchFailure::NoQuery.message());
    }

    #[tokio::test]
    async fn 同時に開くページは上限までで_閉じ終えるまで枠を持つ() {
        // 返してから閉じ終えるまでが長いページ。枠を返した時に離すと、閉じている途中のページが上限を超えて重なる。
        let browser = Arc::new(FakeBrowser {
            reply: page("https://www.google.com/search?q=a", RESULTS),
            delay: Duration::from_millis(5),
            close_delay: Duration::from_millis(40),
            ..Default::default()
        });
        let gate = Arc::new(Semaphore::new(MAX_OPEN_PAGES));
        let runs: Vec<_> = (0..MAX_OPEN_PAGES * 3)
            .map(|_| {
                let (browser, gate) = (browser.clone(), gate.clone());
                tokio::spawn(async move {
                    search_with(
                        browser.as_ref(),
                        &gate,
                        SEARCH_TIMEOUT,
                        &json!({"query":"a"}),
                    )
                    .await
                })
            })
            .collect();
        for run in runs {
            let result = run.await.unwrap();
            assert!(!result.is_error, "{}", result.content);
        }
        closed_soon(&browser, MAX_OPEN_PAGES * 3).await;
        assert_eq!(browser.most_open.load(Ordering::SeqCst), MAX_OPEN_PAGES);
        assert_eq!(
            browser.closed.load(Ordering::SeqCst),
            browser.opened.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn 結果の枠は_rso_を先に探し_無ければ_search_を見る() {
        let read = |html: &str| {
            read_page(&Rendered {
                url: "https://www.google.com/search?q=a".to_owned(),
                html: html.to_owned(),
            })
        };
        // #search の中の #rso の外にある物（広告の欄など）は読まない。
        let both = r#"<div id="search"><a href="https://ad.test/"><h3>枠の外</h3></a>
            <div id="rso"><a href="https://a.test/"><h3>結果</h3></a></div></div>"#;
        let hits = read(both).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://a.test/");
        let only_search = r#"<div id="search"><a href="https://b.test/"><h3>結果</h3></a></div>"#;
        assert_eq!(read(only_search).unwrap()[0].url, "https://b.test/");
    }

    #[test]
    fn 枠があってもリンクも_0_件の印も無ければ_形が読めないとする() {
        let read = |html: &str| {
            read_page(&Rendered {
                url: "https://www.google.com/search?q=a".to_owned(),
                html: html.to_owned(),
            })
        };
        assert_eq!(
            read("<div id=\"rso\"><p>形の変わったページ</p></div>"),
            Err(SearchFailure::Unreadable)
        );
        for marker in NO_RESULTS_TEXTS {
            let html = format!(
                "<div id=\"search\"><div id=\"topstuff\"><p>「zzz」{marker}。</p></div></div>"
            );
            assert_eq!(read(&html), Ok(Vec::new()), "{marker}");
        }
        // 見出しのあるリンクが Google 自身の画面だけなら、形は読めていて結果が 0 件。
        assert_eq!(
            read(r#"<div id="rso"><a href="/search?q=b"><h3>関連する検索</h3></a></div>"#),
            Ok(Vec::new())
        );
    }

    #[test]
    fn 除くのは_google_の検索の画面と周りの道だけで_答えのページは残す() {
        for url in [
            "https://www.google.com/search?q=a",
            "https://www.google.co.jp/url?q=x",
            "https://google.de/imgres?imgurl=x",
            "https://www.google.com/preferences",
            "https://www.google.com/setprefs?hl=ja",
            "https://www.google.com/advanced_search",
            "https://www.google.com/webhp",
            "https://www.google.com/sorry/index",
            "https://www.google.com/aclk?sa=l&ai=x&adurl=https://ad.test/",
            "https://www.google.com.br/",
            "https://maps.google.com/x",
            "https://maps.google.co.jp/maps?q=a",
            "https://accounts.google.com/ServiceLogin",
            "https://policies.google.com/privacy",
            "https://support.google.com/websearch/answer/1",
            "https://www.googleadservices.com/pagead/aclk",
            "https://ad.doubleclick.net/x",
            "https://tpc.googlesyndication.com/x",
            "https://webcache.googleusercontent.com/search?q=cache:x",
        ] {
            assert_eq!(result_url(url), None, "{url}");
        }
        for url in [
            "https://support.google.com/a/answer/60216",
            "https://cloud.google.com/run/docs",
            "https://developers.google.com/search/docs",
            "https://ai.google.dev/gemini-api/docs",
            "https://blog.google/technology/",
            "https://www.google.com/intlx",
            "https://google.example.com/a",
            "https://www.google.com.evil.test/search",
            "https://mygoogle.com/search",
            "https://lh3.googleusercontent.com/x",
        ] {
            assert_eq!(result_url(url).as_deref(), Some(url), "{url}");
        }
        // 転送の包みは、検索の画面のホストのものだけほどく。
        assert_eq!(
            result_url("/url?q=https://cloud.google.com/run/docs&sa=U").as_deref(),
            Some("https://cloud.google.com/run/docs")
        );
        assert_eq!(
            result_url("https://google.example.com/url?q=https://a.test/").as_deref(),
            Some("https://google.example.com/url?q=https://a.test/")
        );
    }

    #[test]
    fn 国の接尾は_google_の検索のドメインの表で見る() {
        assert_eq!(google_head("www.google.co.uk"), Some("www."));
        assert_eq!(google_head("google.com.br"), Some(""));
        assert_eq!(google_head("maps.google.co.jp"), Some("maps."));
        assert_eq!(google_head("google.example.com"), None);
        assert_eq!(google_head("evilgoogle.com"), None);
        assert_eq!(google_head("www.google.invalid"), None);
        for suffix in GOOGLE_SUFFIXES {
            assert!(
                !suffix.starts_with('.') && !suffix.ends_with('.'),
                "{suffix}"
            );
        }
    }
}
