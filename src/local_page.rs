//! アプリの中だけで開くページ（PDF の表示・mermaid の図）を、内蔵ブラウザ（CEF）で描くときの決まりのうち、
//! CEF を起こさずに確かめられる所です。CEF とのつなぎは `cef_host.rs` にあります。
//!
//! - ページは 1 つずつ番号（[`PageId`]。世代の番号。使い回さない）を持ちます。閉じる・作り直すたびに新しい番号になるので、
//!   遅れて届いた片付け（CEF の `on_before_close` など）が、あとで作ったページを消しません。
//! - ページの中身（[`LocalFile`]）はアプリが持ち、`https://p<番号>.local.tanacode-ex.invalid/<名前>` の形の URL で返します。
//!   `.invalid` は名前を引けない決まりの名前なので、渡し損ねてもネットには出ません。名前は % で符号化して URL に入れ、
//!   引くときは符号を解いた字で比べます（日本語・空白の名前も引ける）。
//! - ネットに出さない（2 段）:
//!   1. 読み込みは、自分の番号の URL と、ネットに出ない Chromium の中の物（PDF のビューアの拡張機能と、それが使う
//!      `chrome://resources` など・`data:`・自分のページか PDF のビューアの `blob:`）だけを通し、ほかは止めます
//!      （[`allows_load`]）。移動（ナビゲーション）は、上の枠は自分の番号の URL だけを通します（[`allows_navigation`]）。
//!   2. 返すファイルには CSP（[`CONTENT_SECURITY_POLICY`]）を付け、ページの中から外へつなぐこと自体を止めます。
//! - ダウンロード: 保存してよいページ（PDF。tanacode と同じく保存できる）の、自分の番号の URL だけを、保存先を人に選ばせて
//!   保存します。ほか（スクリプトが始めた物を含む）は止めます（[`download`]）。

use std::{collections::HashMap, sync::Arc};

/// アプリの中だけで開くページの、名前の後ろの部分（頭に `p<番号>.` を付けます）。
const HOST_SUFFIX: &str = ".local.tanacode-ex.invalid";
/// 名前の頭（`p` のあとに番号）。
const HOST_PREFIX: &str = "p";

/// Chromium の組み込みの PDF ビューア（拡張機能）の id。ビューアの画面は `chrome-extension://<この id>/` で開きます。
/// CSP の文（[`CONTENT_SECURITY_POLICY`]）にも同じ id を入れるので、`concat!` で使えるようマクロにしています。
macro_rules! pdf_viewer_extension {
    () => {
        "mhjfbmdgcfjbbpaeojofohoefgiehjai"
    };
}
const PDF_VIEWER_EXTENSION: &str = pdf_viewer_extension!();
/// PDF のビューアが使う、Chromium の中の画面の部品（`chrome://<この名前>/`）。ほかの `chrome://` の画面
/// （設定・履歴など）は通しません。
const VIEWER_CHROME_HOSTS: [&str; 2] = ["resources", "theme"];

/// アプリの中だけのページが返すファイルに付ける CSP。自分（`'self'`）と `blob:`・`data:` のほかには、
/// 読み込みもつなぎ（fetch・WebSocket）も許しません。mermaid は図の色を `<style>` で入れるので、style だけ
/// `'unsafe-inline'` を許します。PDF は、ビューアの拡張機能の枠を入れるので、frame-src にその id を入れます。
pub(crate) const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' blob: data:; font-src 'self' data:; connect-src 'self' blob: data:; ",
    "object-src 'self'; frame-src 'self' chrome-extension://",
    pdf_viewer_extension!(),
    "; worker-src 'self' blob:; base-uri 'none'; form-action 'none'"
);

/// ページの番号（世代）。開くたびに新しい番号になり、使い回しません。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct PageId(u64);

impl PageId {
    /// ページの中の、この名前のファイルの URL（名前は % で符号化する）。
    pub(crate) fn url(self, path: &str) -> String {
        format!(
            "https://{HOST_PREFIX}{}{HOST_SUFFIX}/{}",
            self.0,
            encode_path(path.trim_start_matches('/'))
        )
    }
}

/// URL の path に、そのまま置ける字（英数字と `-._~` と区切りの `/`）のほかを % で符号化します。
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// % の符号を解きます（解けない・UTF-8 にならない物は None）。
fn decode_path(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// アプリの中だけのページを開けないわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PageError {
    /// 内蔵ブラウザ（CEF）をまだ始めていない・終えている途中（画面には言語ごとの文言で出す）。
    NotReady,
    /// CEF を始められなかった（CEF の側の原文）。
    Failed(String),
}

/// ページの中の 1 つのファイル（URL の名前・種類・中身）。
#[derive(Clone, Debug)]
pub(crate) struct LocalFile {
    pub path: String,
    pub mime: &'static str,
    pub bytes: Arc<[u8]>,
}

/// ページから自分の番号の URL へ送られた中身（POST）を受ける口（ファイルの名前と、送られたバイト列）。
/// CEF の IO のスレッドから呼ばれるので、重い仕事は別のスレッドへ回します。
pub(crate) type PostSink = Arc<dyn Fn(&str, Vec<u8>) + Send + Sync>;

/// アプリの中だけで開くページ（最初に開くファイルの名前と、返すファイル）。
#[derive(Clone)]
pub(crate) struct LocalPage {
    pub entry: String,
    pub files: Vec<LocalFile>,
    /// 自分の中身を、保存先を人に選ばせて保存してよいか（PDF のビューアの保存ボタン。図のページは false）。
    pub allow_save: bool,
    /// ページが自分の番号の URL へ送った中身を受ける口（mermaid の図のページが、描いた絵を返す。無ければ受けない）。
    pub on_post: Option<PostSink>,
}

impl std::fmt::Debug for LocalPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPage")
            .field("entry", &self.entry)
            .field("files", &self.files)
            .field("allow_save", &self.allow_save)
            .field("on_post", &self.on_post.is_some())
            .finish()
    }
}

/// URL を読んだ結果。
#[derive(Debug, PartialEq, Eq)]
enum Address {
    /// アプリの中だけで開くページ（番号と、符号を解いたファイルの名前）。
    Page { page: PageId, path: String },
    /// アプリの中だけで開くページが作った `blob:`（そのページの番号）。
    PageBlob(PageId),
    /// PDF のビューア（拡張機能の画面・それが使う `chrome://` の部品・ビューアが作った `blob:`）。
    Viewer,
    /// `data:`（中身が URL に入っている。ネットに出ない）。
    Data,
    /// `about:blank`・`about:srcdoc`（中身の無い枠）。
    Blank,
    /// ほか（ネット・ファイル・ほかの `chrome://` の画面・読めない URL）。
    Outside,
}

fn address(url: &str) -> Address {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Address::Outside;
    };
    match parsed.scheme() {
        "data" => return Address::Data,
        "about" => {
            return if matches!(parsed.path(), "blank" | "srcdoc") {
                Address::Blank
            } else {
                Address::Outside
            };
        }
        // blob: の中身は、作ったページの物（`blob:<作った所>/<id>`）。作った所で見分ける。
        "blob" => {
            return match address(parsed.path()) {
                Address::Page { page, .. } => Address::PageBlob(page),
                Address::Viewer => Address::Viewer,
                _ => Address::Outside,
            };
        }
        "chrome-extension" if parsed.host_str() == Some(PDF_VIEWER_EXTENSION) => {
            return Address::Viewer;
        }
        "chrome"
            if parsed
                .host_str()
                .is_some_and(|host| VIEWER_CHROME_HOSTS.contains(&host)) =>
        {
            return Address::Viewer;
        }
        "https" if parsed.port().is_none() => {}
        _ => return Address::Outside,
    }
    let page = parsed
        .host_str()
        .and_then(|host| host.strip_suffix(HOST_SUFFIX))
        .and_then(|label| label.strip_prefix(HOST_PREFIX))
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|digits| digits.parse().ok())
        .map(PageId);
    let path = decode_path(parsed.path().trim_start_matches('/'));
    match (page, path) {
        (Some(page), Some(path)) => Address::Page { page, path },
        _ => Address::Outside,
    }
}

/// `page` のブラウザに、この URL の読み込みを通すか（自分の番号のページと、ネットに出ない中の物だけ）。
pub(crate) fn allows_load(page: PageId, url: &str) -> bool {
    match address(url) {
        Address::Page { page: own, .. } | Address::PageBlob(own) => own == page,
        Address::Viewer | Address::Data | Address::Blank => true,
        Address::Outside => false,
    }
}

/// `page` のブラウザに、この移動を通すか。上の枠（main frame）は自分の番号のページだけ、
/// 中の枠は、自分のページ・PDF のビューア・中身の無い枠だけです。
pub(crate) fn allows_navigation(page: PageId, url: &str, main_frame: bool) -> bool {
    match address(url) {
        Address::Page { page: own, .. } => own == page,
        Address::Viewer | Address::Blank => !main_frame,
        Address::PageBlob(_) | Address::Data | Address::Outside => false,
    }
}

/// ページの中のファイルを引くときの名前（符号を解いた字。自分の番号のページの URL でなければ None）。
pub(crate) fn file_path(page: PageId, url: &str) -> Option<String> {
    match address(url) {
        Address::Page { page: own, path } if own == page => Some(path),
        _ => None,
    }
}

/// ダウンロードをどうするか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Download {
    /// 保存先を人に選ばせて保存する（選ばなければ保存しない）。
    AskWhere,
    /// 止める。
    Refuse,
}

/// `page` のブラウザで始まったダウンロード（`urls` は、ダウンロードの URL と元の URL）をどうするか。
/// 保存してよいページ（`allow_save`）の、自分の番号の URL（アプリが返した中身）だけを、保存先を人に選ばせて
/// 保存します。ページが作った `blob:` は、中身をページのスクリプトが決められるので通しません。人の操作で始まったか、
/// スクリプトが始めたかに関わらず、ほかは止めます。
pub(crate) fn download(page: PageId, urls: &[&str], allow_save: bool) -> Download {
    let own = |url: &&str| matches!(address(url), Address::Page { page: own, .. } if own == page);
    if allow_save && !urls.is_empty() && urls.iter().all(own) {
        Download::AskWhere
    } else {
        Download::Refuse
    }
}

/// 開いているページの控え（`B` は CEF のブラウザ。テストでは数で代える）。
///
/// 作る（[`Pages::open`]）→ CEF がブラウザを作り終える（[`Pages::attach`]）→ 閉じる（[`Pages::close`]）→
/// CEF が閉じ終える（[`Pages::closed`]）の順ですが、閉じるのが作り終えるより先のことも、閉じ終えた知らせが
/// あとで作ったページより遅れて届くこともあります。どちらも番号とブラウザの番号（CEF の identifier）で見分けます。
pub(crate) struct Pages<B> {
    next: u64,
    open: HashMap<PageId, Entry<B>>,
}

struct Entry<B> {
    page: LocalPage,
    /// 作り終えたブラウザ（CEF の identifier と、ブラウザ）。
    browser: Option<(i32, B)>,
    /// CDP の targetId（分かったら）。エージェントのブラウザのツールと、人のタブの一覧から外すのに使います。
    target: Option<String>,
}

impl<B> Default for Pages<B> {
    fn default() -> Self {
        Self {
            next: 1,
            open: HashMap::new(),
        }
    }
}

impl<B: Clone> Pages<B> {
    /// 新しい番号でページを控えます（ブラウザはまだ無い）。
    pub(crate) fn open(&mut self, page: LocalPage) -> PageId {
        let id = PageId(self.next);
        self.next += 1;
        self.open.insert(
            id,
            Entry {
                page,
                browser: None,
                target: None,
            },
        );
        id
    }

    /// まだ開いている（閉じていない）ページか。
    pub(crate) fn is_open(&self, id: PageId) -> bool {
        self.open.contains_key(&id)
    }

    /// CEF がブラウザを作り終えた。もう閉じたページなら、ブラウザを返します（呼んだ側が閉じる）。
    pub(crate) fn attach(&mut self, id: PageId, identifier: i32, browser: B) -> Result<(), B> {
        match self.open.get_mut(&id) {
            Some(entry) if entry.browser.is_none() => {
                entry.browser = Some((identifier, browser));
                Ok(())
            }
            _ => Err(browser),
        }
    }

    /// ページを閉じます。ブラウザを作り終えていれば、それを返します（呼んだ側が閉じる）。
    pub(crate) fn close(&mut self, id: PageId) -> Option<B> {
        self.open.remove(&id)?.browser.map(|(_, browser)| browser)
    }

    /// CEF がブラウザを閉じ終えた（`on_before_close`）。そのブラウザを持つページがまだ控えにあれば
    /// （Chromium の側で閉じた・描く子プロセスが落ちた）、ページも外します。閉じたあとで同じ番号は使わないので、
    /// あとで作ったページには触りません。
    pub(crate) fn closed(&mut self, identifier: i32) {
        self.open.retain(|_, entry| {
            entry
                .browser
                .as_ref()
                .is_none_or(|(known, _)| *known != identifier)
        });
    }

    /// 作り終えたページのブラウザ。
    pub(crate) fn browser(&self, id: PageId) -> Option<B> {
        self.open
            .get(&id)?
            .browser
            .as_ref()
            .map(|(_, browser)| browser.clone())
    }

    /// 作り終えたページのブラウザすべて（キーの受け手を探す・戻すときに）。
    pub(crate) fn browsers(&self) -> Vec<B> {
        self.open
            .values()
            .filter_map(|entry| entry.browser.as_ref().map(|(_, browser)| browser.clone()))
            .collect()
    }

    /// ページの中のファイル。
    pub(crate) fn file(&self, id: PageId, path: &str) -> Option<LocalFile> {
        let entry = self.open.get(&id)?;
        entry
            .page
            .files
            .iter()
            .find(|file| file.path.trim_start_matches('/') == path)
            .cloned()
    }

    /// ページが送った中身を受ける口（閉じたページ・口の無いページは None。送られた物は捨てる）。
    pub(crate) fn post_sink(&self, id: PageId) -> Option<PostSink> {
        self.open.get(&id)?.page.on_post.clone()
    }

    /// 自分の中身を保存してよいページか（閉じたページは false）。
    pub(crate) fn allows_save(&self, id: PageId) -> bool {
        self.open
            .get(&id)
            .is_some_and(|entry| entry.page.allow_save)
    }

    /// 最初に開くファイルの URL（まだ開いているページなら）。
    pub(crate) fn entry_url(&self, id: PageId) -> Option<String> {
        Some(id.url(&self.open.get(&id)?.page.entry))
    }

    /// ページの CDP の targetId が分かった（閉じたページなら捨てる）。
    pub(crate) fn set_target(&mut self, id: PageId, target: String) {
        if let Some(entry) = self.open.get_mut(&id) {
            entry.target = Some(target);
        }
    }

    /// この targetId が、アプリの中だけで開くページか。
    pub(crate) fn has_target(&self, target: &str) -> bool {
        self.open
            .values()
            .any(|entry| entry.target.as_deref() == Some(target))
    }

    /// 開いているページの数（作り終える前の物も入れる）。
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.open.len()
    }

    /// すべて外して、作り終えたブラウザを返します（アプリを終えるとき。呼んだ側が閉じる）。
    pub(crate) fn drain(&mut self) -> Vec<B> {
        self.open
            .drain()
            .filter_map(|(_, entry)| entry.browser.map(|(_, browser)| browser))
            .collect()
    }
}

/// 重ねるビューを動かす手順。
#[derive(Debug, PartialEq)]
pub(crate) enum Move<K, R> {
    /// 見えない所へ動かす（このフレームでは出さない）。
    Park(K),
    /// この場所に出す（新しく出す・場所が変わった）。
    Place(K, R),
}

/// 前のフレームに出していた物（`shown`）と、このフレームに出したい物（`wanted`）から、ビューを動かす手順と、
/// 次の `shown` を作ります。ビューがまだ無い物（作り終える前のページ）は出した物に入れないので、作り終えた
/// あとのフレームで置かれます（入れてしまうと、場所が変わらない限り置かれない）。
pub(crate) fn plan_frame<K: PartialEq + Clone, R: PartialEq + Copy>(
    shown: &[(K, R)],
    wanted: Vec<(K, R)>,
    has_view: impl Fn(&K) -> bool,
) -> Frame<K, R> {
    let ready: Vec<(K, R)> = wanted
        .into_iter()
        .filter(|(key, _)| has_view(key))
        .collect();
    Frame {
        moves: plan_moves(shown, &ready),
        shown: ready,
    }
}

/// 1 フレームで重ねるビューを動かす手順と、そのあと出している物（[`plan_frame`]）。
#[derive(Debug, PartialEq)]
pub(crate) struct Frame<K, R> {
    pub moves: Vec<Move<K, R>>,
    pub shown: Vec<(K, R)>,
}

/// 前のフレームに出していた物（`shown`）と、このフレームに出したい物（`wanted`）から、ビューを動かす手順を作ります。
/// 出さなくなった物を先に隠し、そのあとで出す物を置きます（同じ場所に入れ替わるときに、2 つが重ならないように）。
/// 場所が変わらない物は動かしません。
fn plan_moves<K: PartialEq + Clone, R: PartialEq + Copy>(
    shown: &[(K, R)],
    wanted: &[(K, R)],
) -> Vec<Move<K, R>> {
    let parks = shown
        .iter()
        .filter(|(key, _)| !wanted.iter().any(|(want, _)| want == key))
        .map(|(key, _)| Move::Park(key.clone()));
    let places = wanted
        .iter()
        .filter(|(key, rect)| !shown.iter().any(|(was, at)| was == key && at == rect))
        .map(|(key, rect)| Move::Place(key.clone(), *rect));
    parks.chain(places).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// テストで使う、この番号のページ（偽のビューアの口が返す）。
    pub(crate) fn page_id(number: u64) -> PageId {
        PageId(number)
    }

    fn page(entry: &str) -> LocalPage {
        LocalPage {
            entry: entry.to_owned(),
            files: vec![LocalFile {
                path: entry.to_owned(),
                mime: "application/pdf",
                bytes: Arc::from(&b"%PDF-1.7"[..]),
            }],
            allow_save: true,
            on_post: None,
        }
    }

    #[test]
    fn ページの番号は開くたびに新しく_閉じた番号を使い回さない() {
        let mut pages = Pages::<u32>::default();
        let a = pages.open(page("a.pdf"));
        assert!(pages.close(a).is_none());
        let b = pages.open(page("b.pdf"));
        assert_ne!(a, b);
        assert!(!pages.is_open(a));
        assert!(pages.is_open(b));
        assert_eq!(pages.len(), 1);
    }

    #[test]
    fn 作り終える前に閉じたページのブラウザは_作り終えたときに返して閉じさせる() {
        let mut pages = Pages::<u32>::default();
        let id = pages.open(page("a.pdf"));
        assert!(pages.close(id).is_none());
        assert_eq!(pages.attach(id, 7, 70), Err(70));
        assert_eq!(pages.len(), 0);
        // 一度作り終えたページに、もう一度は付けない
        let id = pages.open(page("a.pdf"));
        assert_eq!(pages.attach(id, 8, 80), Ok(()));
        assert_eq!(pages.attach(id, 9, 90), Err(90));
        assert_eq!(pages.browser(id), Some(80));
    }

    #[test]
    fn 遅れて届いた閉じ終えの知らせは_あとで作ったページを消さない() {
        let mut pages = Pages::<u32>::default();
        let old = pages.open(page("a.pdf"));
        pages.attach(old, 7, 70).unwrap();
        // タブを閉じる → 同じファイルを開き直す（新しい番号・新しいブラウザ）
        assert_eq!(pages.close(old), Some(70));
        let new = pages.open(page("a.pdf"));
        pages.attach(new, 8, 80).unwrap();
        // 古いブラウザの閉じ終えの知らせが、あとから届く
        pages.closed(7);
        assert!(pages.is_open(new));
        assert_eq!(pages.browser(new), Some(80));
        // Chromium の側で閉じたブラウザは、ページごと外す
        pages.closed(8);
        assert!(!pages.is_open(new));
        assert_eq!(pages.len(), 0);
    }

    #[test]
    fn 終えるときはすべて外し_作り終えたブラウザだけを閉じさせる() {
        let mut pages = Pages::<u32>::default();
        let a = pages.open(page("a.pdf"));
        let _b = pages.open(page("b.pdf"));
        pages.attach(a, 1, 10).unwrap();
        assert_eq!(pages.drain(), vec![10]);
        assert_eq!(pages.len(), 0);
        assert!(pages.browsers().is_empty());
    }

    #[test]
    fn ターゲットの番号で_アプリの中だけのページかが分かり_閉じたら外れる() {
        let mut pages = Pages::<u32>::default();
        let id = pages.open(page("a.pdf"));
        pages.attach(id, 1, 10).unwrap();
        pages.set_target(id, "T9".to_owned());
        assert!(pages.has_target("T9"));
        assert!(!pages.has_target("T1"));
        pages.close(id);
        assert!(!pages.has_target("T9"));
        // 閉じたページの targetId は控えない
        pages.set_target(id, "T10".to_owned());
        assert!(!pages.has_target("T10"));
    }

    #[test]
    fn ページのファイルは自分の番号のページの住所からだけ引ける() {
        let mut pages = Pages::<u32>::default();
        let a = pages.open(page("doc.pdf"));
        let b = pages.open(page("other.pdf"));
        let url = pages.entry_url(a).unwrap();
        assert_eq!(url, a.url("doc.pdf"));
        let path = file_path(a, &url).unwrap();
        assert_eq!(pages.file(a, &path).unwrap().mime, "application/pdf");
        // ほかのページの番号の URL では引けない
        assert_eq!(file_path(b, &url), None);
        assert!(pages.file(a, "missing.js").is_none());
    }

    #[test]
    fn 日本語と空白と記号の名前も_符号化した住所から元の名前で引ける() {
        let mut pages = Pages::<u32>::default();
        for name in ["資料 1.pdf", "a#b?c%d.pdf", "dir/図 2.svg"] {
            let id = pages.open(page(name));
            let url = pages.entry_url(id).unwrap();
            // URL として読める形（# や ? で切れない・空白を含まない）
            assert!(
                !url.contains(' ') && !url.contains('#') && !url.contains('?'),
                "{url}"
            );
            let path = file_path(id, &url).unwrap();
            assert_eq!(path, name);
            assert_eq!(pages.file(id, &path).unwrap().path, name);
            assert!(allows_load(id, &url));
        }
        // 解けない符号の住所は、ページの物として扱わない
        assert_eq!(
            file_path(PageId(1), "https://p1.local.tanacode-ex.invalid/%E8%B3"),
            None
        );
    }

    #[test]
    fn 読み込みは自分のページとビューアとネットに出ない物だけを通す() {
        let a = PageId(3);
        let b = PageId(4);
        let viewer = "chrome-extension://mhjfbmdgcfjbbpaeojofohoefgiehjai/index.html";
        assert!(allows_load(a, &a.url("doc.pdf")));
        assert!(allows_load(a, &a.url("dir/mermaid.min.js")));
        assert!(allows_load(a, viewer));
        assert!(allows_load(a, "chrome://resources/js/load_time_data.js"));
        assert!(allows_load(
            a,
            "blob:https://p3.local.tanacode-ex.invalid/1234"
        ));
        assert!(allows_load(
            a,
            "blob:chrome-extension://mhjfbmdgcfjbbpaeojofohoefgiehjai/1234"
        ));
        assert!(allows_load(a, "data:image/png;base64,AAAA"));
        assert!(allows_load(a, "about:blank"));
        // ほかのページ・ほかの拡張機能・ほかの chrome:// の画面・ネット・ファイル・WebSocket・似た名前は止める
        assert!(!allows_load(a, &b.url("doc.pdf")));
        assert!(!allows_load(
            a,
            "blob:https://p4.local.tanacode-ex.invalid/1234"
        ));
        assert!(!allows_load(a, "blob:https://example.com/1234"));
        assert!(!allows_load(
            a,
            "chrome-extension://aaaabbbbccccddddeeeeffffgggghhhh/x.js"
        ));
        assert!(!allows_load(a, "chrome://settings/"));
        assert!(!allows_load(a, "chrome://downloads/"));
        assert!(!allows_load(a, "about:version"));
        assert!(!allows_load(a, "https://example.com/x.js"));
        assert!(!allows_load(
            a,
            "http://p3.local.tanacode-ex.invalid/doc.pdf"
        ));
        assert!(!allows_load(
            a,
            "https://p3.local.tanacode-ex.invalid:8443/doc.pdf"
        ));
        assert!(!allows_load(
            a,
            "https://p3.local.tanacode-ex.invalid.example.com/"
        ));
        assert!(!allows_load(a, "https://xp3.local.tanacode-ex.invalid/"));
        assert!(!allows_load(a, "https://p.local.tanacode-ex.invalid/"));
        assert!(!allows_load(a, "https://p3x.local.tanacode-ex.invalid/"));
        assert!(!allows_load(a, "file:///etc/passwd"));
        assert!(!allows_load(a, "wss://example.com/socket"));
        assert!(!allows_load(a, "ws://p3.local.tanacode-ex.invalid/socket"));
        assert!(!allows_load(a, "not a url"));
    }

    #[test]
    fn 上の枠の移動は自分のページだけ_中の枠はビューアと空の枠も通す() {
        let a = PageId(3);
        let viewer = "chrome-extension://mhjfbmdgcfjbbpaeojofohoefgiehjai/index.html";
        assert!(allows_navigation(a, &a.url("doc.pdf"), true));
        assert!(!allows_navigation(a, &PageId(4).url("doc.pdf"), true));
        assert!(!allows_navigation(a, "https://example.com/", true));
        assert!(!allows_navigation(a, "chrome://settings", true));
        assert!(!allows_navigation(a, viewer, true));
        assert!(!allows_navigation(a, "about:blank", true));
        assert!(allows_navigation(a, viewer, false));
        assert!(allows_navigation(a, "about:srcdoc", false));
        assert!(!allows_navigation(a, "https://example.com/", false));
        assert!(!allows_navigation(a, "data:text/html,<p>x</p>", false));
        assert!(!allows_navigation(
            a,
            "blob:https://p3.local.tanacode-ex.invalid/1234",
            false
        ));
    }

    #[test]
    fn ダウンロードは保存してよいページの自分の中身だけ保存先を選ばせ_ほかはスクリプトの物も止める()
    {
        let a = PageId(3);
        let own = a.url("資料.pdf");
        let blob = "blob:https://p3.local.tanacode-ex.invalid/1234";
        // PDF のビューアの保存ボタン（自分の URL）
        assert_eq!(download(a, &[&own, &own], true), Download::AskWhere);
        // 自分のページが作った blob: も、中身をスクリプトが決められるので止める
        assert_eq!(download(a, &[blob, &own], true), Download::Refuse);
        assert_eq!(download(a, &[blob, blob], true), Download::Refuse);
        // 保存しないページ（図）は、自分の中身でも止める
        assert_eq!(download(a, &[&own, &own], false), Download::Refuse);
        // スクリプトが始めた、ほかの所の物・ほかのページの物・data: は止める
        assert_eq!(
            download(a, &["https://example.com/x.exe", &own], true),
            Download::Refuse
        );
        assert_eq!(
            download(
                a,
                &["blob:https://p4.local.tanacode-ex.invalid/1", &own],
                true
            ),
            Download::Refuse
        );
        assert_eq!(
            download(a, &["data:application/octet-stream,AAAA"], true),
            Download::Refuse
        );
        assert_eq!(download(a, &[], true), Download::Refuse);
    }

    #[test]
    fn 返すファイルの_csp_は自分とblobとdataのほかに読み込みもつなぎも許さない() {
        let csp = CONTENT_SECURITY_POLICY;
        for directive in csp.split(';').map(str::trim) {
            let mut words = directive.split_whitespace();
            let name = words.next().unwrap();
            for source in words {
                let allowed = [
                    "'self'",
                    "'unsafe-inline'",
                    "'none'",
                    "blob:",
                    "data:",
                    concat!("chrome-extension://", pdf_viewer_extension!()),
                ];
                assert!(allowed.contains(&source), "{name} {source}");
            }
        }
        assert!(csp.contains("default-src 'self'"));
        assert!(csp.contains("connect-src 'self' blob: data:"));
        assert!(csp.contains("script-src 'self';"));
        assert!(csp.contains(concat!(
            "frame-src 'self' chrome-extension://",
            pdf_viewer_extension!()
        )));
    }

    #[test]
    fn 保存してよいかはページごとで_閉じたページは保存させない() {
        let mut pages = Pages::<u32>::default();
        let pdf = pages.open(page("a.pdf"));
        let diagram = pages.open(LocalPage {
            allow_save: false,
            ..page("index.html")
        });
        assert!(pages.allows_save(pdf));
        assert!(!pages.allows_save(diagram));
        pages.close(pdf);
        assert!(!pages.allows_save(pdf));
    }

    #[test]
    fn 送った中身を受ける口は_口を持つ開いたページにだけあり_閉じたら無くなる() {
        let mut pages = Pages::<u32>::default();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = received.clone();
        let diagram = pages.open(LocalPage {
            allow_save: false,
            on_post: Some(Arc::new(move |path: &str, body: Vec<u8>| {
                log.lock().unwrap().push((path.to_owned(), body));
            })),
            ..page("index.html")
        });
        // 口の無いページ（PDF）は受けない
        let pdf = pages.open(page("a.pdf"));
        assert!(pages.post_sink(pdf).is_none());
        // 口のあるページは受ける
        pages.post_sink(diagram).unwrap()("result", b"x".to_vec());
        assert_eq!(
            *received.lock().unwrap(),
            vec![("result".to_owned(), b"x".to_vec())]
        );
        // 閉じたページ・知らない番号は受けない
        pages.close(diagram);
        assert!(pages.post_sink(diagram).is_none());
        assert!(pages.post_sink(PageId(999)).is_none());
    }

    #[test]
    fn 重ねるビューは_出さなくなった物を先に隠し_場所が変わった物と新しい物だけを置く() {
        let shown = [("tab", 1), ("pdf", 2)];
        // 同じなら何もしない
        assert!(plan_moves(&shown, &shown).is_empty());
        // 右の枠はそのまま、エディタの PDF が別のタブの PDF に替わる
        assert_eq!(
            plan_moves(&shown, &[("tab", 1), ("pdf2", 2)]),
            vec![Move::Park("pdf"), Move::Place("pdf2", 2)]
        );
        // 場所が変わった物だけを置き直す
        assert_eq!(
            plan_moves(&shown, &[("tab", 1), ("pdf", 3)]),
            vec![Move::Place("pdf", 3)]
        );
        // メニューが重なった（このフレームでは出さない）
        assert_eq!(plan_moves(&shown, &[("tab", 1)]), vec![Move::Park("pdf")]);
        assert_eq!(
            plan_moves::<&str, i32>(&[], &[("tab", 1), ("pdf", 2)]),
            vec![Move::Place("tab", 1), Move::Place("pdf", 2)]
        );
    }

    #[test]
    fn ビューがまだ無い物は出した物に入れず_作り終えたあとのフレームで置く() {
        // 1 フレーム目: PDF のブラウザはまだ作っている途中
        let Frame { moves, shown } =
            plan_frame(&[("tab", 1)], vec![("tab", 1), ("pdf", 2)], |key| {
                *key == "tab"
            });
        assert!(moves.is_empty());
        assert_eq!(shown, vec![("tab", 1)]);
        // 2 フレーム目: 作り終えた（場所は同じでも置く）
        let Frame { moves, shown } = plan_frame(&shown, vec![("tab", 1), ("pdf", 2)], |_| true);
        assert_eq!(moves, vec![Move::Place("pdf", 2)]);
        assert_eq!(shown, vec![("tab", 1), ("pdf", 2)]);
        // ブラウザが閉じた物は、出した物から外れて、また作り終えたら置く
        let Frame { moves, shown } =
            plan_frame(&shown, vec![("tab", 1), ("pdf", 2)], |key| *key == "tab");
        assert_eq!(moves, vec![Move::Park("pdf")]);
        assert_eq!(shown, vec![("tab", 1)]);
    }
}
