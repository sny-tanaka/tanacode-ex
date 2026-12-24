//! Web のページを読むツール（Claude Code の WebFetch に当たる `web_fetch`）。
//! 共通の Web 検索は `web_search.rs` にあります。
//!
//! 共通 Runtime が動かし、どの接続（Provider）でも同じ形で使えます。
//!
//! - URL の中身を取り、HTML は Markdown に、そのほかの文字の形はそのまま返します。長いページは `offset` と
//!   `max_chars` で区切って読みます。Claude Code は小さなモデルで要約して返しますが、ここでは本文を返し、読むのは
//!   モデルに任せます（減らさない側）。
//! - この Mac の外の先は、先に判定（チャンネルマスターか判定役）に回り、決めきれなければ利用者に確かめます
//!   （`PermissionDetail::WebFetch`）。許す単位はホスト名だけで、ポートとスキーム（http・https）は分けません
//!   （内蔵ブラウザの許す先と同じ）。利用者が「このセッションでは聞かない」を選ぶと、セッションの間、同じホストは
//!   判定にも回しません。使っているスキルの `allowed-tools`（`WebFetch(domain:…)` など）に当たるホストも同じです。
//! - この Mac の中の名前（`localhost`・`*.localhost`）は、名前を引かずに loopback の番地へ向けます（Chromium と同じ）。
//!   確かめずに通すので、名前を引いて外の番地へ向かう道を無くすためです。
//! - 転送は、同じホストの中だけを追います。別のホストへの転送と、https から http へ下がる転送は追わず、転送先を
//!   モデルに返します（確かめていないホストを読まない・暗号の無い道へ下がらないため。Claude Code と同じ）。
//!
//! 画像や PDF などの文字でない形は、ここでは読みません。

use crate::permission::PermissionDetail;
use crate::tools::ToolResult;
use reqwest::Url;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

/// Web のページを読むツールの名前。
pub(crate) const FETCH_TOOL: &str = "web_fetch";

/// 取得の上限（テストでは小さな値を渡す）。
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// 1 回の取得の時間の上限。
    timeout: Duration,
    /// 読む中身の大きさの上限（バイト）。超えた分は読まずに捨てます。
    max_body_bytes: usize,
    /// 同じホストの中の転送を追う回数の上限。
    max_redirects: usize,
}

const LIMITS: Limits = Limits {
    timeout: Duration::from_secs(30),
    max_body_bytes: 10 * 1024 * 1024,
    max_redirects: 10,
};
/// つなぐまでの時間の上限。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 1 回に返す字の数の既定と上限。
const DEFAULT_MAX_CHARS: usize = 50_000;
const MAX_CHARS: usize = 100_000;
/// 失敗したときに添える、ページの中身の字の数。
const ERROR_BODY_CHARS: usize = 2_000;
/// 字の形（charset）を `<meta>` から探すときに見る、先頭のバイト数（HTML の決まりと同じ 1024）。
const META_SCAN_BYTES: usize = 1024;
/// 名乗り。
const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) tanacode-ex/",
    env!("CARGO_PKG_VERSION")
);
/// この Mac の中の名前を向ける番地（ポートは URL のものを使う）。
const LOOPBACK: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];
/// Markdown にするときに捨てるタグ（中身が本文でない物）。
const SKIPPED_TAGS: [&str; 8] = [
    "head", "script", "style", "noscript", "template", "svg", "iframe", "canvas",
];

pub(crate) fn fetch_definition() -> Value {
    crate::tools::function(
        FETCH_TOOL,
        "Fetch a web page or another text resource by URL and return its content. HTML is converted to Markdown; other text formats (JSON, XML, plain text) are returned as is. Long content is returned in parts: use offset and max_chars to read further. Sites outside this Mac need the user's approval once per host. A redirect to a different host, or from https to http, is not followed; call this tool again with the new URL. It does not run JavaScript; use the built-in browser tools for pages that need it. Images and PDFs are not supported.",
        json!({
            "url":{"type":"string","description":"Full http or https URL."},
            "offset":{"type":"integer","description":"Character offset to start from, for reading the next part of a long page. Optional; defaults to 0."},
            "max_chars":{"type":"integer","description":format!("Maximum number of characters to return. Optional; defaults to {DEFAULT_MAX_CHARS}, at most {MAX_CHARS}.")}
        }),
        &["url"],
    )
}

/// 確かめ終えた、ページを読む依頼。
#[derive(Debug)]
pub(crate) struct FetchRequest {
    url: Url,
    host: String,
    offset: usize,
    max_chars: usize,
}

impl FetchRequest {
    /// 利用者に確かめる中身。この Mac の中の先は確かめません（内蔵ブラウザと同じ決め。名前は loopback に向ける）。
    pub(crate) fn permission(&self) -> Option<PermissionDetail> {
        if crate::browser_hosts::is_this_mac(self.url.as_str()) {
            return None;
        }
        Some(PermissionDetail::WebFetch {
            host: self.host.clone(),
            url: self.url.to_string(),
        })
    }
}

/// 引数を確かめます。
pub(crate) fn prepare(args: &Value) -> Result<FetchRequest, String> {
    let text = args["url"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "url を指定してください。".to_owned())?;
    let url = Url::parse(text).map_err(|error| format!("URL として読み込めません: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("http か https の URL を指定してください。".to_owned());
    }
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "ホスト名のない URL です。".to_owned())?
        .to_owned();
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let max_chars = args["max_chars"]
        .as_u64()
        .map(|max| (max as usize).clamp(1, MAX_CHARS))
        .unwrap_or(DEFAULT_MAX_CHARS);
    Ok(FetchRequest {
        url,
        host,
        offset,
        max_chars,
    })
}

/// 転送を追うか。
#[derive(Debug, PartialEq, Eq)]
enum Redirect {
    Follow,
    /// 追わずに、転送の返事のまま返す（`fetch` が転送先をモデルに伝える）。
    Stop,
    TooMany,
}

/// 転送の決め。`from` は始めの URL、`last` は今の URL、`hops` はもう追った回数。
fn redirect(from: &Url, last: &Url, next: &Url, hops: usize, max: usize) -> Redirect {
    if hops >= max {
        Redirect::TooMany
    } else if next.host_str() != from.host_str()
        || (last.scheme() == "https" && next.scheme() == "http")
    {
        Redirect::Stop
    } else {
        Redirect::Follow
    }
}

/// 名前を引かずに向ける番地（この Mac の中の名前は loopback。ほかは名前を引く）。
fn pinned_addrs(host: &str) -> Option<&'static [SocketAddr]> {
    crate::browser_hosts::is_this_mac_name(host).then_some(&LOOPBACK[..])
}

/// 取得の口。この Mac の中の名前は loopback に向けます。
fn client(limits: Limits, host: &str) -> Result<reqwest::Client, String> {
    client_pinned(limits, host, pinned_addrs(host))
}

/// 取得の口。`pin` があれば、`host` の名前を引かずにその番地へ向けます。
fn client_pinned(
    limits: Limits,
    host: &str,
    pin: Option<&[SocketAddr]>,
) -> Result<reqwest::Client, String> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        let previous = attempt.previous();
        let decision = match (previous.first(), previous.last()) {
            (Some(from), Some(last)) => redirect(
                from,
                last,
                attempt.url(),
                previous.len() - 1,
                limits.max_redirects,
            ),
            _ => Redirect::Stop,
        };
        match decision {
            Redirect::Follow => attempt.follow(),
            Redirect::Stop => attempt.stop(),
            Redirect::TooMany => attempt.error("リダイレクトが多すぎます。"),
        }
    });
    let mut builder = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(limits.timeout)
        .connect_timeout(CONNECT_TIMEOUT.min(limits.timeout))
        .redirect(policy);
    if let Some(addrs) = pin {
        builder = builder.resolve_to_addrs(host, addrs);
    }
    builder.build().map_err(|error| error.to_string())
}

/// 読んだ中身（上限まで）と、上限で切ったか。
async fn read_body(
    response: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), String> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("内容を読み取れませんでした: {error}"))?
    {
        let room = max_bytes - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}

/// ページを読みます。許しが要る先は、呼ぶ前に確かめておきます。
pub(crate) async fn fetch(request: FetchRequest) -> ToolResult {
    fetch_with(request, LIMITS).await
}

async fn fetch_with(request: FetchRequest, limits: Limits) -> ToolResult {
    match client(limits, &request.host) {
        Ok(client) => fetch_using(request, limits, client).await,
        Err(error) => ToolResult::error(error),
    }
}

async fn fetch_using(request: FetchRequest, limits: Limits, client: reqwest::Client) -> ToolResult {
    let mut response = match client.get(request.url.clone()).send().await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => {
            return ToolResult::error(format!(
                "{} 秒以内に応答がありませんでした。",
                limits.timeout.as_secs_f32()
            ));
        }
        Err(error) => {
            return ToolResult::error(format!("取得できませんでした: {}", error_chain(&error)));
        }
    };
    let status = response.status();
    let final_url = response.url().clone();
    if status.is_redirection() {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| final_url.join(location).ok());
        return match location {
            Some(location) => ToolResult::ok(format!(
                "The page redirects to {location}, which is a different host or drops https. It was not followed.\nCall web_fetch again with that URL to read it."
            )),
            None => ToolResult::error(format!(
                "リダイレクトの応答（HTTP {status}）に、移動先がありません。"
            )),
        };
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let (body, cut) = match read_body(&mut response, limits.max_body_bytes).await {
        Ok(read) => read,
        Err(error) => return ToolResult::error(error),
    };
    let Some(format) = Format::of(&content_type, &body, cut) else {
        return ToolResult::error(format!(
            "この形式（{}）は web_fetch では読めません。テキスト形式のページ（HTML・JSON・テキストなど）だけを読めます。",
            mime(&content_type)
        ));
    };
    let page = match tokio::task::spawn_blocking(move || render(format, &content_type, &body, cut))
        .await
    {
        Ok(page) => page,
        Err(error) => return ToolResult::error(error.to_string()),
    };
    if !status.is_success() {
        return ToolResult::error(format!(
            "HTTP {status}（{final_url}）\n\n{}",
            crate::tools::truncate_chars(&page.text, ERROR_BODY_CHARS)
        ));
    }
    let cut_bytes = cut.then_some(limits.max_body_bytes);
    ToolResult::ok(present(
        &final_url,
        &page,
        request.offset,
        request.max_chars,
        cut_bytes,
    ))
}

/// 失敗のわけを、もとのわけ（転送の決めが返した文など）まで続けた文。
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// 中身の形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Html,
    Text,
}

impl Format {
    /// 返事の Content-Type（無ければ中身の頭）から決めます。文字でない形は `None`。`cut` は中身を上限で切ったか
    /// （切ったときは、終わりの字の途中で切れていても文字とみなす）。
    fn of(content_type: &str, body: &[u8], cut: bool) -> Option<Self> {
        let mime = mime(content_type);
        if mime.is_empty() {
            let head = String::from_utf8_lossy(&body[..body.len().min(META_SCAN_BYTES)])
                .trim_start()
                .to_ascii_lowercase();
            return if head.starts_with("<!doctype html") || head.starts_with("<html") {
                Some(Self::Html)
            } else if is_utf8(body, cut) {
                Some(Self::Text)
            } else {
                None
            };
        }
        if mime == "text/html" || mime == "application/xhtml+xml" {
            Some(Self::Html)
        } else if mime.starts_with("text/")
            || mime.ends_with("+json")
            || mime.ends_with("+xml")
            || matches!(
                mime.as_str(),
                "application/json"
                    | "application/xml"
                    | "application/javascript"
                    | "application/x-javascript"
                    | "application/ecmascript"
                    | "application/x-ndjson"
                    | "application/yaml"
                    | "application/x-yaml"
                    | "application/toml"
            )
        {
            Some(Self::Text)
        } else {
            None
        }
    }
}

/// UTF-8 として読めるか。`cut` なら、終わりが字の途中で切れているだけのものも読めるとします。
fn is_utf8(body: &[u8], cut: bool) -> bool {
    match std::str::from_utf8(body) {
        Ok(_) => true,
        Err(error) => cut && error.error_len().is_none(),
    }
}

/// 上限で切って字の途中で終わった UTF-8 の、終わりの切れた字を落とします。
fn without_partial_char(body: &[u8]) -> &[u8] {
    match std::str::from_utf8(body) {
        Err(error) if error.error_len().is_none() => &body[..error.valid_up_to()],
        _ => body,
    }
}

/// Content-Type の形の部分（`text/html; charset=…` の `text/html`）。小文字にそろえます。
fn mime(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// 字にしたページ。
#[derive(Debug, PartialEq)]
struct Page {
    title: Option<String>,
    text: String,
    /// 字の形のとおりに読めないバイトを、置き換えの字（U+FFFD）にしたか。
    replaced: bool,
}

/// 中身を字にします（HTML は Markdown に）。
fn render(format: Format, content_type: &str, body: &[u8], cut: bool) -> Page {
    let (text, replaced) = decode(content_type, body, format == Format::Html, cut);
    match format {
        Format::Text => Page {
            title: None,
            text,
            replaced,
        },
        Format::Html => Page {
            title: title_of(&text),
            text: to_markdown(&text),
            replaced,
        },
    }
}

/// バイトを字にします。字の形は Content-Type の charset、HTML なら `<meta>` の charset、どちらも無ければ UTF-8。
/// 読めないバイトを置き換えの字にしたかも返します（上限で切った UTF-8 の、終わりの切れた字は数えない）。
fn decode(content_type: &str, body: &[u8], html: bool, cut: bool) -> (String, bool) {
    let label = charset_param(content_type).or_else(|| html.then(|| meta_charset(body)).flatten());
    let encoding = label
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let body = if cut && encoding == encoding_rs::UTF_8 {
        without_partial_char(body)
    } else {
        body
    };
    let (text, _, replaced) = encoding.decode(body);
    (text.into_owned(), replaced)
}

fn charset_param(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key.trim().eq_ignore_ascii_case("charset"))
            .then(|| value.trim().trim_matches(['"', '\'']).to_owned())
    })
}

/// HTML の先頭の `<meta charset="…">` か `<meta http-equiv="Content-Type" content="…; charset=…">` の字の形。
fn meta_charset(body: &[u8]) -> Option<String> {
    let head =
        String::from_utf8_lossy(&body[..body.len().min(META_SCAN_BYTES)]).to_ascii_lowercase();
    let start = head.find("charset=")? + "charset=".len();
    let value: String = head[start..]
        .trim_start_matches(['"', '\''])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        .collect();
    (!value.is_empty()).then_some(value)
}

fn title_of(html: &str) -> Option<String> {
    let document = scraper::Html::parse_document(html);
    let selector = scraper::Selector::parse("title").ok()?;
    let title = document
        .select(&selector)
        .next()?
        .text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!title.is_empty()).then_some(title)
}

fn to_markdown(html: &str) -> String {
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(SKIPPED_TAGS.to_vec())
        .build();
    let markdown = converter.convert(html).unwrap_or_default();
    squeeze_blank_lines(&markdown)
}

/// 3 行以上続く空の行を 1 行にします（Markdown にしたページは空の行が多い）。
fn squeeze_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

/// モデルに返す文。長い中身は `offset` から `max_chars` 字だけ返し、続きの読み方を添えます。
/// `cut_bytes` は、中身を上限で切ったときの上限（バイト）。
fn present(
    url: &Url,
    page: &Page,
    offset: usize,
    max_chars: usize,
    cut_bytes: Option<usize>,
) -> String {
    let total = page.text.chars().count();
    let start = offset.min(total);
    let part: String = page.text.chars().skip(start).take(max_chars).collect();
    let end = start + part.chars().count();
    let mut out = format!("URL: {url}\n");
    if let Some(title) = &page.title {
        out.push_str(&format!("Title: {title}\n"));
    }
    out.push('\n');
    if part.is_empty() {
        out.push_str(if total == 0 {
            "(The page has no text content.)"
        } else {
            "(No content at this offset.)"
        });
    } else {
        out.push_str(&part);
    }
    if start > 0 || end < total {
        out.push_str(&format!("\n\n[Showed characters {start}-{end} of {total}."));
        if end < total {
            out.push_str(&format!(" Call web_fetch with offset={end} to read more."));
        }
        out.push(']');
    }
    if let Some(bytes) = cut_bytes {
        out.push_str(&format!(
            "\n\n[The response was larger than {bytes} bytes; only the first part was read.]"
        ));
    }
    if page.replaced {
        out.push_str(&format!(
            "\n\n[{}]",
            crate::locale::text("web_fetch_replaced_chars")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_は_http_と_https_だけを受け_ホストを持つ() {
        let request = prepare(&json!({"url":" https://Example.com/a?b=1 "})).unwrap();
        assert_eq!(request.host, "example.com");
        assert_eq!(request.offset, 0);
        assert_eq!(request.max_chars, DEFAULT_MAX_CHARS);
        assert!(prepare(&json!({"url":"file:///etc/passwd"})).is_err());
        assert!(prepare(&json!({"url":"ftp://example.com/"})).is_err());
        assert!(prepare(&json!({"url":"example.com"})).is_err());
        assert!(prepare(&json!({})).is_err());
        let big =
            prepare(&json!({"url":"https://a.test/","offset":5,"max_chars":10_000_000})).unwrap();
        assert_eq!((big.offset, big.max_chars), (5, MAX_CHARS));
    }

    #[test]
    fn この_mac_の外の先だけを確かめる() {
        let outside = prepare(&json!({"url":"https://docs.rs/serde"})).unwrap();
        assert_eq!(
            outside.permission(),
            Some(PermissionDetail::WebFetch {
                host: "docs.rs".to_owned(),
                url: "https://docs.rs/serde".to_owned(),
            })
        );
        for local in [
            "http://localhost:3000/",
            "http://127.0.0.1:8080/x",
            "http://app.localhost/",
        ] {
            assert_eq!(
                prepare(&json!({"url":local})).unwrap().permission(),
                None,
                "{local}"
            );
        }
    }

    #[test]
    fn 転送は同じホストの中だけ追い_https_から_http_へは下がらない() {
        let url = |text: &str| Url::parse(text).unwrap();
        let from = url("https://a.test/start");
        assert_eq!(
            redirect(&from, &from, &url("https://a.test/next"), 0, 10),
            Redirect::Follow
        );
        // ポート違いは同じホスト。
        assert_eq!(
            redirect(&from, &from, &url("https://a.test:8443/next"), 0, 10),
            Redirect::Follow
        );
        assert_eq!(
            redirect(&from, &from, &url("http://a.test/next"), 0, 10),
            Redirect::Stop
        );
        assert_eq!(
            redirect(&from, &from, &url("https://b.test/next"), 0, 10),
            Redirect::Stop
        );
        // http から https へ上がるのは追う。
        let plain = url("http://a.test/");
        assert_eq!(
            redirect(&plain, &plain, &url("https://a.test/"), 0, 10),
            Redirect::Follow
        );
        assert_eq!(
            redirect(&from, &from, &url("https://a.test/next"), 10, 10),
            Redirect::TooMany
        );
    }

    #[test]
    fn 形は_content_type_で決め_無ければ中身の頭で決める() {
        assert_eq!(
            Format::of("text/html; charset=utf-8", b"", false),
            Some(Format::Html)
        );
        assert_eq!(
            Format::of("application/json", b"", false),
            Some(Format::Text)
        );
        assert_eq!(
            Format::of("application/ld+json", b"", false),
            Some(Format::Text)
        );
        assert_eq!(Format::of("text/plain", b"", false), Some(Format::Text));
        assert_eq!(Format::of("application/pdf", b"%PDF", false), None);
        assert_eq!(Format::of("image/png", b"", false), None);
        assert_eq!(
            Format::of("", b"<!DOCTYPE html><p>x", false),
            Some(Format::Html)
        );
        assert_eq!(Format::of("", b"plain", false), Some(Format::Text));
        assert_eq!(Format::of("", &[0xff, 0xfe, 0x00], false), None);
    }

    #[test]
    fn 上限で字の途中で切れた本文も文字として読み_切れた字は落とす() {
        // 「あい」の「い」の 3 バイトのうち 2 バイトで切れた。
        let mut body = "あい".as_bytes().to_vec();
        body.truncate(5);
        assert_eq!(Format::of("", &body, false), None);
        assert_eq!(Format::of("", &body, true), Some(Format::Text));
        assert_eq!(decode("", &body, false, true), ("あ".to_owned(), false));
        // 途中の壊れたバイトは、切ったときでも文字とはみなさない。
        assert_eq!(Format::of("", &[b'a', 0xff, b'b'], true), None);
    }

    #[test]
    fn html_は題を取り_本文を_markdown_にし_スクリプトと見た目を捨てる() {
        let html = "<html><head><title> 例の  ページ </title><style>p{}</style></head><body>\
            <script>alert(1)</script><h1>見出し</h1><p>本文と<a href=\"https://a.test/\">リンク</a></p>\
            <ul><li>一</li><li>二</li></ul></body></html>";
        let page = render(Format::Html, "text/html", html.as_bytes(), false);
        assert_eq!(page.title.as_deref(), Some("例の ページ"));
        assert!(page.text.contains("# 見出し"), "{}", page.text);
        assert!(
            page.text.contains("[リンク](https://a.test/)"),
            "{}",
            page.text
        );
        assert!(page.text.contains("一"), "{}", page.text);
        assert!(!page.text.contains("alert"), "{}", page.text);
        assert!(!page.text.contains("p{}"), "{}", page.text);
        assert!(!page.replaced);
    }

    #[test]
    fn 字の形は_content_type_か_meta_から読み_読めない字は置き換えたと知らせる() {
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("日本語");
        assert_eq!(
            decode("text/plain; charset=Shift_JIS", &sjis, false, false),
            ("日本語".to_owned(), false)
        );
        let mut html = b"<html><head><meta charset=\"shift_jis\"></head><body>".to_vec();
        html.extend_from_slice(&sjis);
        assert!(decode("text/html", &html, true, false).0.contains("日本語"));
        assert_eq!(
            decode("text/plain", "そのまま".as_bytes(), false, false),
            ("そのまま".to_owned(), false)
        );
        // 字の形を書かない Shift_JIS は UTF-8 として読めず、置き換えの字になる。
        let (text, replaced) = decode("text/plain", &sjis, false, false);
        assert!(replaced && text.contains('\u{FFFD}'), "{text}");
        let url = Url::parse("https://a.test/").unwrap();
        let page = Page {
            title: None,
            text,
            replaced,
        };
        let shown = present(&url, &page, 0, 100, None);
        assert!(
            shown.contains(&crate::locale::text("web_fetch_replaced_chars")),
            "{shown}"
        );
    }

    #[test]
    fn 長い中身は区切って返し_続きの読み方を添える() {
        let url = Url::parse("https://a.test/").unwrap();
        let page = Page {
            title: None,
            text: "あいうえおかきくけこ".to_owned(),
            replaced: false,
        };
        let first = present(&url, &page, 0, 4, None);
        assert!(first.contains("あいうえ\n"), "{first}");
        assert!(first.contains("characters 0-4 of 10"), "{first}");
        assert!(first.contains("offset=4"), "{first}");
        let last = present(&url, &page, 8, 4, None);
        assert!(last.contains("けこ"), "{last}");
        assert!(!last.contains("offset="), "{last}");
        let whole = present(&url, &page, 0, 100, Some(1024));
        assert!(!whole.contains("Showed"), "{whole}");
        assert!(whole.contains("larger than 1024 bytes"), "{whole}");
    }

    /// この Mac の中だけで答える、試しのサーバー（外のネットワークには出ない）。
    async fn serve(router: axum::Router) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        port
    }

    fn response(status: u16, content_type: &str, body: Vec<u8>) -> axum::response::Response {
        let mut builder = axum::response::Response::builder().status(status);
        if !content_type.is_empty() {
            builder = builder.header("content-type", content_type);
        }
        builder.body(axum::body::Body::from(body)).unwrap()
    }

    fn redirect_to(location: String) -> axum::response::Response {
        axum::response::Response::builder()
            .status(302)
            .header("location", location)
            .body(axum::body::Body::empty())
            .unwrap()
    }

    /// 試しのサーバーの道（`/page`・`/same`・`/other`・`/missing`・`/pdf`・`/big`・`/slow`・`/loop`）。
    fn router(port: std::sync::Arc<std::sync::OnceLock<u16>>) -> axum::Router {
        use axum::routing::get;
        axum::Router::new()
            .route(
                "/page",
                get(|| async {
                    response(200, "text/html; charset=utf-8", "<h1>着いた</h1>".into())
                }),
            )
            .route("/same", get(|| async { redirect_to("/page".to_owned()) }))
            .route(
                "/other",
                get(move || {
                    let port = *port.get().unwrap();
                    async move { redirect_to(format!("http://localhost:{port}/page")) }
                }),
            )
            .route(
                "/missing",
                get(|| async { response(404, "text/plain", "ありません".into()) }),
            )
            .route(
                "/pdf",
                get(|| async { response(200, "application/pdf", b"%PDF-1.7".to_vec()) }),
            )
            // Content-Type の無い、上限より大きい本文（字の途中で上限に当たる）。
            .route(
                "/big",
                get(|| async { response(200, "", "あ".repeat(100).into_bytes()) }),
            )
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    response(200, "text/plain", Vec::new())
                }),
            )
            .route("/loop", get(|| async { redirect_to("/loop".to_owned()) }))
    }

    async fn run(port: u16, path: &str, limits: Limits) -> ToolResult {
        let request = prepare(&json!({"url": format!("http://127.0.0.1:{port}{path}")})).unwrap();
        fetch_with(request, limits).await
    }

    #[tokio::test]
    async fn 同じホストの転送は追い_別のホストへは追わずに転送先を返す() {
        let shared = std::sync::Arc::new(std::sync::OnceLock::<u16>::new());
        let port = serve(router(shared.clone())).await;
        shared.set(port).unwrap();

        let same = run(port, "/same", LIMITS).await;
        assert!(!same.is_error, "{}", same.content);
        assert!(same.content.contains("# 着いた"), "{}", same.content);
        assert!(
            same.content
                .contains(&format!("URL: http://127.0.0.1:{port}/page"))
        );

        let other = run(port, "/other", LIMITS).await;
        assert!(!other.is_error, "{}", other.content);
        assert!(
            other
                .content
                .contains(&format!("redirects to http://localhost:{port}/page")),
            "{}",
            other.content
        );

        let missing = run(port, "/missing", LIMITS).await;
        assert!(missing.is_error);
        assert!(missing.content.contains("404"), "{}", missing.content);
        assert!(
            missing.content.contains("ありません"),
            "{}",
            missing.content
        );

        let pdf = run(port, "/pdf", LIMITS).await;
        assert!(pdf.is_error);
        assert!(pdf.content.contains("application/pdf"), "{}", pdf.content);
    }

    #[tokio::test]
    async fn 大きさと時間と転送の回数の上限で止める() {
        let shared = std::sync::Arc::new(std::sync::OnceLock::<u16>::new());
        let port = serve(router(shared.clone())).await;
        shared.set(port).unwrap();

        // 3 バイトの「あ」が 100 字。上限の 100 バイトは 34 字目の途中。
        let small = Limits {
            max_body_bytes: 100,
            ..LIMITS
        };
        let big = run(port, "/big", small).await;
        assert!(!big.is_error, "{}", big.content);
        assert!(big.content.contains(&"あ".repeat(33)), "{}", big.content);
        assert!(!big.content.contains(&"あ".repeat(34)), "{}", big.content);
        assert!(
            big.content.contains("larger than 100 bytes"),
            "{}",
            big.content
        );
        assert!(!big.content.contains('\u{FFFD}'), "{}", big.content);

        let quick = Limits {
            timeout: Duration::from_millis(200),
            ..LIMITS
        };
        let slow = run(port, "/slow", quick).await;
        assert!(slow.is_error, "{}", slow.content);
        assert!(slow.content.contains("0.2"), "{}", slow.content);

        let few = Limits {
            max_redirects: 2,
            ..LIMITS
        };
        let looped = run(port, "/loop", few).await;
        assert!(looped.is_error, "{}", looped.content);
        assert!(
            looped.content.contains("リダイレクトが多すぎます"),
            "{}",
            looped.content
        );
    }

    #[tokio::test]
    async fn localhost_の名前は名前を引かずにこの_mac_へ向ける() {
        // この Mac の中の名前だけを loopback に決め打ちで向け、ほかは名前を引く。
        for name in ["localhost", "tanacode-test.localhost", "A.LOCALHOST"] {
            assert_eq!(pinned_addrs(name), Some(&LOOPBACK[..]), "{name}");
        }
        for name in ["example.com", "localhost.example.com", "127.0.0.1"] {
            assert_eq!(pinned_addrs(name), None, "{name}");
        }
        assert_eq!(
            prepare(&json!({"url": "http://tanacode-test.localhost/"}))
                .unwrap()
                .permission(),
            None
        );

        // 向け先を決めるのが `resolve_to_addrs` だけであることを、決して引けない名前（`.invalid`）で確かめる。
        // 名前を引いていたら届かない（系の名前の引き方が `*.localhost` を loopback にしても、この試しは左右されない）。
        let shared = std::sync::Arc::new(std::sync::OnceLock::<u16>::new());
        let port = serve(router(shared.clone())).await;
        shared.set(port).unwrap();
        let host = "web-fetch-test.invalid";
        let request = prepare(&json!({"url": format!("http://{host}:{port}/page")})).unwrap();
        let client = client_pinned(LIMITS, host, Some(&LOOPBACK)).unwrap();
        let result = fetch_using(request, LIMITS, client).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("# 着いた"), "{}", result.content);
    }
}
