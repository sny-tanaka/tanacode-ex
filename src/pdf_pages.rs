//! PDF の選んだページを、同梱の pdf.js で描いて PNG にする（`read_media::PdfPageRenderer` の中身）。
//!
//! pdf.js を同梱した自前のページで描き、`page.render().promise` が終わったら、canvas の PNG を `LocalPage::on_post` で
//! 送り返します（mermaid の図と同じ形）。描き終えたことがはっきり分かるようにするためで、決め打ちの時間の待ちと、
//! Chromium の PDF ビューアで撮る形は使いません。
//!
//! - ページは、アプリの中だけで開くページ（`cef_host::open_page`。ネットに出ない・人のプロファイルと分けた
//!   プロファイル）に、`assets/pdf_page/` の `index.html`・`render.js` と、同梱の pdf.js（`assets/vendor/pdfjs/`）・
//!   CMap・画像を解く部品（`wasm/`。JPEG 2000・JBIG2 など）・Foxit の標準の文字の形・描く PDF（`document.pdf`）・
//!   描くページと拡大率（`job.json`）を返して開きます（[`page`]）。
//! - 解けなかった画像などで一部が欠けたページは、PNG と一緒に欠けたわけを返します（[`Drawn::warning`]。黙って
//!   「添えた」にしない）。
//! - 描く PDF は、選んだページだけにした PDF です（作れなかったときだけ元の PDF。描くのは選んだページだけ）。
//! - ページが送り返した物（[`Posted`]）を受け取り、ページごとの PNG か、描けなかったわけにまとめます（[`collect`]）。
//!   送り返さないまま終わったページも、黙らずに「描けなかった」にします。
//! - CEF の本物の口（開く・閉じる）は `cef_host::PdfPageImages` にあります。ここは CEF を知りません。

use crate::local_page::{LocalFile, LocalPage, PostSink};
use std::sync::{Arc, LazyLock};
use tokio::sync::mpsc;

/// 描く拡大率（PDF の 1 ポイントを何画素にするか。2 倍で、文字が読める細かさにする）。
pub(crate) const RENDER_SCALE: f32 = 2.0;
/// 描いた絵の長い辺の上限（画素。大きなページは拡大率を下げて収める）。
pub(crate) const MAX_SIDE: u32 = 2000;
/// 返す PNG の data URL の大きさの上限（これを超える送り物は受けない）。
const MAX_POSTED_BYTES: usize = 32 * 1024 * 1024;
/// 描けなかったわけとして受ける字の数の上限。
const MAX_REASON_CHARS: usize = 300;

/// ページの中の名前。
const ENTRY: &str = "index.html";
const PDF_FILE: &str = "document.pdf";
const JOB_FILE: &str = "job.json";
/// CMap を置く場所（`render.js` の `cMapUrl` と同じ）。
const CMAP_DIR: &str = "cmaps/";
/// 画像を解く部品（JPEG 2000・JBIG2 など）を置く場所（`render.js` の `wasmUrl` と同じ）。
const WASM_DIR: &str = "wasm/";
/// 標準の文字の形を置く場所（`render.js` の `standardFontDataUrl` と同じ）。
const FONT_DIR: &str = "standard_fonts/";
/// ページが送り返す先の名前。
const PAGE_PREFIX: &str = "page-";
const PAGE_ERROR_PREFIX: &str = "page-error-";
const PAGE_WARNING_PREFIX: &str = "page-warning-";
const DONE_PATH: &str = "done";
const FAILED_PATH: &str = "failed";

const INDEX_HTML: &[u8] = include_bytes!("../assets/pdf_page/index.html");
const RENDER_JS: &[u8] = include_bytes!("../assets/pdf_page/render.js");
/// 解けなかった画像を数える部分（`scripts/pdfjs_check.mjs` も同じ物を使う）。
const MISSING_JS: &[u8] = include_bytes!("../assets/pdf_page/missing.js");
/// 同梱の pdf.js（版と作り方は `scripts/pdfjs_vendor.py`。許諾の文は `assets/vendor/pdfjs/THIRD_PARTY_NOTICES.txt`）。
static PDF_JS: LazyLock<Arc<[u8]>> =
    LazyLock::new(|| Arc::from(&include_bytes!("../assets/vendor/pdfjs/pdf.min.mjs")[..]));
static PDF_WORKER_JS: LazyLock<Arc<[u8]>> =
    LazyLock::new(|| Arc::from(&include_bytes!("../assets/vendor/pdfjs/pdf.worker.min.mjs")[..]));
/// 同梱の CMap（`cmaps/*.bcmap` を 1 つにまとめた物。[`unpack`] で 1 つずつのファイルにする）。
static CMAPS: LazyLock<Vec<LocalFile>> = LazyLock::new(|| {
    packed(
        CMAP_DIR,
        include_bytes!("../assets/vendor/pdfjs/cmaps.pack"),
    )
});
/// 同梱の、画像を解く部品（pdfjs-dist の `wasm/` の中身を全部。WebAssembly と、使えないときの代わりの JS
/// `*_nowasm_fallback.js`）。アプリの中だけのページの CSP は WebAssembly を許さないので、pdf.js は代わりの JS で解きます。
static WASM: LazyLock<Vec<LocalFile>> =
    LazyLock::new(|| packed(WASM_DIR, include_bytes!("../assets/vendor/pdfjs/wasm.pack")));
/// 同梱の、標準の文字の形（Foxit の物だけ。Liberation の物は GPL なので入れていない）。
///
/// 使われる道: PDF が文字の形を埋め込まずに標準の 14 の形を名指ししたとき、pdf.js は `standardFontDataUrl` から読みます
/// （worker の `fetchStandardFontData`）。ブラウザでは `useSystemFonts` が既定で入るので、読むのは Symbol と
/// ZapfDingbats（`FoxitSymbol.pfb`・`FoxitDingbats.pfb`。OS に代わりの形が無い）のときだけで、Times・Courier・
/// Helvetica などは macOS の文字の形で描きます。ほかの `Foxit*.pfb` は、`useSystemFonts` を切ったときに Times と
/// Courier に使われます（Helvetica は Liberation を名指しするので、そのときも macOS の文字の形になる）。
static FONTS: LazyLock<Vec<LocalFile>> = LazyLock::new(|| {
    packed(
        FONT_DIR,
        include_bytes!("../assets/vendor/pdfjs/standard_fonts.pack"),
    )
});

/// まとめた物を、`dir` の下の 1 つずつのファイルにします（種類は拡張子から）。
fn packed(dir: &str, bytes: &[u8]) -> Vec<LocalFile> {
    unpack(bytes)
        .into_iter()
        .map(|(name, bytes)| {
            let mime = mime_of(&name);
            file(&format!("{dir}{name}"), mime, bytes)
        })
        .collect()
}

/// 同梱のファイルの種類（WebAssembly は `application/wasm` で返さないと、そのまま読み込めない）。
fn mime_of(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("wasm") => "application/wasm",
        Some("js" | "mjs") => "text/javascript",
        _ => "application/octet-stream",
    }
}

fn file(path: &str, mime: &'static str, bytes: Arc<[u8]>) -> LocalFile {
    LocalFile {
        path: path.to_owned(),
        mime,
        bytes,
    }
}

/// `scripts/pdfjs_vendor.py` がまとめた物を、名前と中身に戻します（名前の長さ・名前・中身の長さ・中身。長さは
/// 4 バイトの LE）。壊れていたら、そこまでの物を返します。
fn unpack(packed: &[u8]) -> Vec<(String, Arc<[u8]>)> {
    let mut files = Vec::new();
    let mut rest = packed;
    let take = |rest: &mut &[u8]| -> Option<Vec<u8>> {
        let length = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let body = rest.get(4..4 + length)?.to_vec();
        *rest = &rest[4 + length..];
        Some(body)
    };
    while !rest.is_empty() {
        let (Some(name), Some(body)) = (take(&mut rest), take(&mut rest)) else {
            break;
        };
        let Ok(name) = String::from_utf8(name) else {
            break;
        };
        files.push((name, Arc::from(body)));
    }
    files
}

/// ページが送り返した物。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Posted {
    /// 描いたページの PNG（PDF の中の 1 から数えたページ）。
    Page(usize, Vec<u8>),
    /// 描けなかったページと、pdf.js の原文。
    PageFailed(usize, String),
    /// 描いたが、一部（解けなかった画像など）が欠けたページと、pdf.js の原文。そのページの PNG より先に届きます。
    PageWarning(usize, String),
    /// PDF そのものを読めなかった（pdf.js の原文）。
    Failed(String),
    /// 全部のページを終えた。
    Done,
}

fn reason(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .chars()
        .take(MAX_REASON_CHARS)
        .collect()
}

/// 送り返された物を読みます（知らない名前・読めない中身は `None`）。
pub(crate) fn parse_post(path: &str, body: &[u8]) -> Option<Posted> {
    if body.len() > MAX_POSTED_BYTES {
        return None;
    }
    if path == DONE_PATH {
        return Some(Posted::Done);
    }
    if path == FAILED_PATH {
        return Some(Posted::Failed(reason(body)));
    }
    if let Some(number) = path.strip_prefix(PAGE_ERROR_PREFIX) {
        return Some(Posted::PageFailed(number.parse().ok()?, reason(body)));
    }
    if let Some(number) = path.strip_prefix(PAGE_WARNING_PREFIX) {
        return Some(Posted::PageWarning(number.parse().ok()?, reason(body)));
    }
    let number: usize = path.strip_prefix(PAGE_PREFIX)?.parse().ok()?;
    let text = std::str::from_utf8(body).ok()?;
    let encoded = text.strip_prefix("data:image/png;base64,")?;
    Some(Posted::Page(
        number,
        crate::attachment::decode_base64(encoded)?,
    ))
}

/// 描くページ（`pdf` は描く PDF、`pages` はその中の 1 から数えたページ）。送り返された物は `sender` へ届けます。
pub(crate) fn page(
    pdf: Arc<[u8]>,
    pages: &[usize],
    sender: mpsc::UnboundedSender<Posted>,
) -> LocalPage {
    let job = serde_json::json!({
        "pages": pages,
        "scale": RENDER_SCALE,
        "maxSide": MAX_SIDE,
    });
    let mut files = vec![
        file(ENTRY, "text/html", Arc::from(INDEX_HTML)),
        file("render.js", "text/javascript", Arc::from(RENDER_JS)),
        file("missing.js", "text/javascript", Arc::from(MISSING_JS)),
        file("pdf.min.mjs", "text/javascript", PDF_JS.clone()),
        file(
            "pdf.worker.min.mjs",
            "text/javascript",
            PDF_WORKER_JS.clone(),
        ),
        file(PDF_FILE, crate::attachment::PDF_MEDIA_TYPE, pdf),
        file(
            JOB_FILE,
            "application/json",
            Arc::from(job.to_string().into_bytes()),
        ),
    ];
    files.extend(CMAPS.iter().cloned());
    files.extend(WASM.iter().cloned());
    files.extend(FONTS.iter().cloned());
    let sink: PostSink = Arc::new(move |path: &str, body: Vec<u8>| {
        if let Some(posted) = parse_post(path, &body) {
            let _ = sender.send(posted);
        }
    });
    LocalPage {
        entry: ENTRY.to_owned(),
        files,
        allow_save: false,
        on_post: Some(sink),
    }
}

/// 描いたページ（PNG と、一部が欠けたときの pdf.js の原文）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Drawn {
    pub png: Vec<u8>,
    /// 解けなかった画像などで一部が欠けたときの、pdf.js の原文（欠けなければ `None`）。
    pub warning: Option<String>,
}

/// 1 ページの、描いた物か、描けなかったわけ。
pub(crate) type PageImage = Result<Drawn, String>;
/// ページごとの、描いた物か、描けなかったわけ。
pub(crate) type PageImages = Vec<(usize, PageImage)>;

/// 送り返された物を、全部のページを終えるまで（か、PDF を読めなかったと届くか、ページが閉じるまで）受け取ります。
/// 送り返さないまま終わったページも、描けなかったページにします（黙らない）。時間の上限は呼ぶ側が付けます。
pub(crate) async fn collect(
    receiver: &mut mpsc::UnboundedReceiver<Posted>,
    pages: &[usize],
) -> Result<PageImages, String> {
    let mut results: Vec<(usize, Option<PageImage>)> =
        pages.iter().map(|page| (*page, None)).collect();
    let mut warnings: Vec<(usize, String)> = Vec::new();
    let mut store = |page: usize, result: PageImage| {
        if let Some((_, slot)) = results.iter_mut().find(|(known, _)| *known == page) {
            *slot = Some(result);
        }
    };
    loop {
        match receiver.recv().await {
            Some(Posted::Page(page, png)) => {
                let warning = warnings
                    .iter()
                    .position(|(known, _)| *known == page)
                    .map(|index| warnings.remove(index).1);
                store(page, Ok(Drawn { png, warning }));
            }
            Some(Posted::PageWarning(page, reason)) => warnings.push((page, reason)),
            Some(Posted::PageFailed(page, reason)) => store(page, Err(reason)),
            Some(Posted::Failed(reason)) => return Err(reason),
            Some(Posted::Done) | None => break,
        }
    }
    Ok(results
        .into_iter()
        .map(|(page, result)| {
            (
                page,
                result.unwrap_or_else(|| Err("the page sent no image".to_owned())),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Drawn {
        /// 欠けずに描いたページ。
        fn whole(png: Vec<u8>) -> Self {
            Self { png, warning: None }
        }
    }

    #[test]
    fn まとめた_cmap_を_1_つずつのファイルに戻す() {
        let mut packed = Vec::new();
        for (name, body) in [
            ("UniJIS-UCS2-H.bcmap", &b"abc"[..]),
            ("Adobe-Japan1-0.bcmap", b""),
        ] {
            packed.extend_from_slice(&(name.len() as u32).to_le_bytes());
            packed.extend_from_slice(name.as_bytes());
            packed.extend_from_slice(&(body.len() as u32).to_le_bytes());
            packed.extend_from_slice(body);
        }
        let files = unpack(&packed);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].0, "UniJIS-UCS2-H.bcmap");
        assert_eq!(&files[0].1[..], b"abc");
        // 途中で切れていたら、そこまで。
        assert_eq!(unpack(&packed[..packed.len() - 3]).len(), 1);
        // 同梱の物は、日本語の CMap を持つ。
        assert!(
            CMAPS
                .iter()
                .any(|file| file.path == "cmaps/UniJIS-UCS2-H.bcmap")
        );
    }

    #[test]
    fn 送り返された物を読む() {
        let png = crate::attachment::base64(b"\x89PNG\r\n\x1a\nxx");
        assert_eq!(
            parse_post("page-3", format!("data:image/png;base64,{png}").as_bytes()),
            Some(Posted::Page(3, b"\x89PNG\r\n\x1a\nxx".to_vec()))
        );
        assert_eq!(
            parse_post("page-error-2", b"Invalid page"),
            Some(Posted::PageFailed(2, "Invalid page".to_owned()))
        );
        assert_eq!(
            parse_post("page-warning-4", b"JpxError"),
            Some(Posted::PageWarning(4, "JpxError".to_owned()))
        );
        assert_eq!(
            parse_post("failed", b"Invalid PDF structure"),
            Some(Posted::Failed("Invalid PDF structure".to_owned()))
        );
        assert_eq!(parse_post("done", b""), Some(Posted::Done));
        assert_eq!(parse_post("page-x", b""), None);
        assert_eq!(parse_post("other", b""), None);
        assert_eq!(parse_post("page-1", b"data:image/jpeg;base64,AA=="), None);
    }

    #[test]
    fn ページは同梱の_pdf_js_と_cmap_と描く_pdf_とページを返し_送り物を受け取る() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let page = page(Arc::from(&b"%PDF-1.7"[..]), &[1, 2], sender);
        let names: Vec<&str> = page.files.iter().map(|file| file.path.as_str()).collect();
        for name in [
            ENTRY,
            "render.js",
            "missing.js",
            "pdf.min.mjs",
            "pdf.worker.min.mjs",
            PDF_FILE,
            JOB_FILE,
        ] {
            assert!(names.contains(&name), "{name}");
        }
        assert!(names.iter().any(|name| name.starts_with(CMAP_DIR)));
        // JPEG 2000・JBIG2 を解く部品（WebAssembly と、代わりの JS）と、Foxit の文字の形も返す。Liberation は返さない。
        for name in [
            "wasm/openjpeg.wasm",
            "wasm/openjpeg_nowasm_fallback.js",
            "wasm/jbig2.wasm",
            "wasm/jbig2_nowasm_fallback.js",
            "standard_fonts/FoxitSerif.pfb",
        ] {
            assert!(names.contains(&name), "{name}");
        }
        assert!(!names.iter().any(|name| name.contains("Liberation")));
        let mime = |path: &str| {
            page.files
                .iter()
                .find(|file| file.path == path)
                .unwrap()
                .mime
        };
        assert_eq!(mime("wasm/openjpeg.wasm"), "application/wasm");
        assert_eq!(mime("wasm/openjpeg_nowasm_fallback.js"), "text/javascript");
        let job = page
            .files
            .iter()
            .find(|file| file.path == JOB_FILE)
            .unwrap();
        let job: serde_json::Value = serde_json::from_slice(&job.bytes).unwrap();
        assert_eq!(job["pages"], serde_json::json!([1, 2]));
        assert_eq!(job["scale"], serde_json::json!(RENDER_SCALE));
        assert!(!page.allow_save);
        let sink = page.on_post.unwrap();
        sink("done", Vec::new());
        sink("unknown", Vec::new());
        assert_eq!(receiver.try_recv(), Ok(Posted::Done));
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn 受け取った物をページごとにまとめ_送られなかったページも描けなかったにする() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender.send(Posted::Page(1, b"png".to_vec())).unwrap();
        sender
            .send(Posted::PageFailed(2, "bad".to_owned()))
            .unwrap();
        sender.send(Posted::Done).unwrap();
        let images = collect(&mut receiver, &[1, 2, 3]).await.unwrap();
        assert_eq!(images[0], (1, Ok(Drawn::whole(b"png".to_vec()))));
        assert_eq!(images[1], (2, Err("bad".to_owned())));
        assert!(images[2].1.is_err());

        // 一部が欠けたページは、PNG に欠けたわけを付ける（ほかのページには付けない）。
        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender
            .send(Posted::PageWarning(2, "JpxError: broken".to_owned()))
            .unwrap();
        sender.send(Posted::Page(2, b"png2".to_vec())).unwrap();
        sender.send(Posted::Page(1, b"png1".to_vec())).unwrap();
        sender.send(Posted::Done).unwrap();
        let images = collect(&mut receiver, &[1, 2]).await.unwrap();
        assert_eq!(images[0], (1, Ok(Drawn::whole(b"png1".to_vec()))));
        assert_eq!(
            images[1],
            (
                2,
                Ok(Drawn {
                    png: b"png2".to_vec(),
                    warning: Some("JpxError: broken".to_owned()),
                })
            )
        );

        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender
            .send(Posted::Failed("Invalid PDF".to_owned()))
            .unwrap();
        assert_eq!(
            collect(&mut receiver, &[1]).await,
            Err("Invalid PDF".to_owned())
        );

        // ページが閉じた（送り口が落ちた）ら、そこまでの物でまとめる。
        let (sender, mut receiver) = mpsc::unbounded_channel();
        sender.send(Posted::Page(1, b"png".to_vec())).unwrap();
        drop(sender);
        let images = collect(&mut receiver, &[1, 2]).await.unwrap();
        assert!(images[0].1.is_ok() && images[1].1.is_err());
    }
}
