//! `read_workspace_file` が読む、文字だけでないファイル（画像・PDF・Jupyter のノートブック）と、ノートブックの
//! セルを直す `notebook_edit`（Claude Code の Read と NotebookEdit に当たる）。
//!
//! どの接続でも、Claude Code の Read と同じ物が見えるようにします（Claude Code よりできることを減らさない）。
//!
//! - 形は [`Kind::of`] で見分けます（画像は中身の印、PDF は `pdf_view::is_pdf`（エディタと同じ見分けの正本）、
//!   ノートブックは拡張子 `.ipynb`）。
//! - 画像: 結果に画像を添えます。[`attachment::MAX_BYTES`] を超える画像は断らずに縮めて添えます（Claude Code と同じ）。
//! - PDF: 文字を抜くのはどの接続でも共通で、選んだページ（`pages`。1 回に [`MAX_PDF_PAGES`] ページまで）だけを、
//!   ページごとに区切って返します。総ページ数は文字を抜くのと別に数え、抜けなかったページは「読めなかった」と書きます。
//!   - PDF を受け取れる接続（Gemini・OpenAI）には、選んだページだけの PDF を添えます（`Role::Pdf`）。
//!   - 受け取れない接続（Claude Code・Codex・Ollama・OpenAI 互換）には、選んだページを内蔵の CEF で PNG にして添えます
//!     （`Role::PdfPage`。1 回に [`MAX_PDF_IMAGE_PAGES`] ページまで）。作れなかった・上限を超えたときは、そう書きます。
//! - ノートブック: セルごとに、種類・id・中身・出力を返します。画像の出力も画像として添えます（[`MAX_NOTEBOOK_IMAGES`]
//!   まで）。長いノートブックは [`MAX_NOTEBOOK_CHARS`] 字で区切り、続きの読み方を添えます。
//! - `notebook_edit`: セルを置き換える・足す・消す。書き換えは `edit_workspace_file` と同じ確認と差分を通し、直した
//!   セルの所だけを書き換えます（ほかの所は元の字のまま）。

use crate::attachment::{self, Attached, Role};
use serde_json::{Value, json};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

/// ノートブックのセルを直すツールの名前。
pub(crate) const NOTEBOOK_EDIT: &str = "notebook_edit";
/// 1 回に文字を返す PDF のページの数の上限（Claude Code の Read と同じ 20）。
pub(crate) const MAX_PDF_PAGES: usize = 20;
/// 1 回に画像にする PDF のページの数の上限（1 ページを画像にするのに数秒かかり、画像はコンテキストも食うため）。
pub(crate) const MAX_PDF_IMAGE_PAGES: usize = 5;
/// 読む PDF の大きさの上限。
const MAX_READ_PDF_BYTES: u64 = 100 * 1024 * 1024;
/// PDF の文字を抜き終えるのを待つ上限。
const PDF_TEXT_TIMEOUT: Duration = Duration::from_secs(60);
/// 選んだページを画像にし終えるのを待つ上限（ページを開いてから、全部のページを描き終えるまで）。
const PDF_IMAGE_TIMEOUT: Duration = Duration::from_secs(60);
/// 同時に開く、PDF のページを描く見えないページの数。
const MAX_RENDER_PAGES_OPEN: usize = 2;
/// 作ったファイル（縮めた画像・PDF のページの画像・選んだページだけの PDF・ノートブックの画像）を残す長さ。
/// 会話の履歴がこれらを指すので、どの保存した会話も指していない、これより古い物だけを消します（[`prune_media`]）。
const MEDIA_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// 画像を縮めるときの、長い辺の大きさ（画素。先のものから試し、[`attachment::MAX_BYTES`] に収まった物を使う）。
const SHRINK_EDGES: [u32; 4] = [2048, 1568, 1024, 768];
/// 縮めた画像を JPEG にするときの質。
const SHRINK_JPEG_QUALITY: u8 = 85;
/// 読むノートブックの大きさの上限。
const MAX_NOTEBOOK_BYTES: u64 = 20 * 1024 * 1024;
/// ノートブックの 1 つの出力として返す字の数の上限。
const MAX_OUTPUT_CHARS: usize = 4_000;
/// 1 回に返すノートブックの字の数の上限（超えたら、そこで区切って続きの読み方を添える）。
pub(crate) const MAX_NOTEBOOK_CHARS: usize = 60_000;
/// 1 回に添えるノートブックの画像の出力の数の上限。
pub(crate) const MAX_NOTEBOOK_IMAGES: usize = 4;
/// ノートブックの画像の出力として読む形（`data` の鍵と、作るファイルの拡張子）。
const NOTEBOOK_IMAGE_TYPES: [(&str, &str); 2] = [("image/png", "png"), ("image/jpeg", "jpg")];
/// ノートブックのファイルの拡張子。
const NOTEBOOK_EXTENSION: &str = "ipynb";
/// 中身の頭を見るバイト数（画像の印が収まる長さ）。
const HEAD_BYTES: usize = 16;
/// Jupyter がノートブックを書く字下げ（空白 1 つ）。
const NOTEBOOK_INDENT: &[u8] = b" ";
/// セルに id を持たせる、ノートブックの形の版（nbformat 4.5 から）。
const CELL_ID_MINOR: u64 = 5;
/// 縮めた画像・PDF のページの画像・選んだページだけの PDF・ノートブックの画像を置くフォルダの名前（アプリのデータの
/// フォルダの下。会話の履歴がこれらを指すので、OS が片付ける一時フォルダには置かない）。
const MEDIA_DIR: &str = "media";

/// 読むファイルの形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Image(&'static str),
    Pdf,
    Notebook,
}

impl Kind {
    /// ファイルの頭と拡張子から決めます。
    pub(crate) fn of(path: &Path) -> Result<Self, String> {
        if crate::pdf_view::is_pdf(path) {
            return Ok(Self::Pdf);
        }
        let mut head = [0u8; HEAD_BYTES];
        let read = std::io::Read::read(
            &mut std::fs::File::open(path).map_err(|error| error.to_string())?,
            &mut head,
        )
        .map_err(|error| error.to_string())?;
        Ok(
            if let Some(media_type) = attachment::media_type(&head[..read]) {
                Self::Image(media_type)
            } else if path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case(NOTEBOOK_EXTENSION))
            {
                Self::Notebook
            } else {
                Self::Text
            },
        )
    }
}

/// 読んだ結果（モデルに返す文と、結果に添えるファイル）。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Read {
    pub text: String,
    pub attachments: Vec<Attached>,
}

impl Read {
    /// 添えた物を、頼み 1 回の残り `room`（base64 にしたあとのバイト。分からなければ `None`）に収めます。画像のファイル
    /// （`Kind::Image`）は、縮めても収まらない画像と同じくわけを返して断り、文も返す物（PDF・ノートブック）は、入らない
    /// 分だけを外して、そのわけを文に書きます。ファイルの大きさを見るので、裏のスレッドから呼びます。
    pub(crate) fn within(mut self, room: Option<u64>, kind: Kind) -> Result<Self, String> {
        let Some(room) = room else {
            return Ok(self);
        };
        let shown = crate::image_view::file_size_text;
        let mut left = room;
        let mut over = Vec::new();
        self.attachments.retain(|attached| {
            let size = attachment::encoded_size(std::slice::from_ref(attached));
            let fits = size <= left;
            if fits {
                left -= size;
            } else {
                over.push(size);
            }
            fits
        });
        let Some(first) = over.first() else {
            return Ok(self);
        };
        if let Kind::Image(_) = kind {
            return Err(crate::locale::text("read_over_request")
                .replace("{size}", &shown(*first))
                .replace("{left}", &shown(left)));
        }
        let reason = crate::locale::text("read_over_request_some")
            .replace("{count}", &over.len().to_string())
            .replace("{left}", &shown(left));
        self.text.push_str(&format!("\n[{reason}]\n"));
        Ok(self)
    }
}

/// データのフォルダが無いときに、作ったファイルを置く一時フォルダの中の名前（アプリだけの名前。片付けはしない）。
const FALLBACK_MEDIA_DIR: &str = "tanacode-ex-media";

/// 作ったファイルを置くフォルダ。テストのビルドでは一時フォルダの下にします（本物のデータのフォルダに書かない）。
/// データのフォルダが無いときは、一時フォルダの中のアプリだけの名前のフォルダに置きます。
pub(crate) fn media_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join("tanacode-ex-test-media");
    }
    match crate::settings::data_dir() {
        Some(data) => media_dir_in(&data),
        None => std::env::temp_dir().join(FALLBACK_MEDIA_DIR),
    }
}

/// データのフォルダの中の、作ったファイルを置くフォルダ。
fn media_dir_in(data: &Path) -> PathBuf {
    data.join(MEDIA_DIR)
}

/// 作ったファイル（`media/` の縮めた画像・PDF のページの画像・選んだページだけの PDF・ノートブックの画像・MCP の
/// ツールの結果の画像と長い結果（`.mcp.txt`）と、内蔵ブラウザのスクリーンショット）のうち、どの保存した会話も指していない、[`MEDIA_RETENTION`] より古い物を消します
/// （アプリを起動したときに、裏で 1 回）。
///
/// - 会話が指している物は、古くても消しません（添えた物は履歴に残し続けるため）。指しているかは、保存した会話の全部
///   （どのチャンネル・エージェントの物も、アーカイブも。`db::visit_saved_conversations`）の中身から集めます。
/// - データのフォルダが無いとき、保存した会話を読めないときは、何も消しません（指している物を消さないため）。
pub(crate) fn prune_media(data: Option<PathBuf>) {
    let Some(data) = data else {
        return;
    };
    std::thread::spawn(move || prune_data(&data, std::time::SystemTime::now()));
}

/// [`prune_media`] の中身（`now` の時点で片付ける）。消した数を返します。保存した会話を読めなければ、何も消さずに `None`。
pub(crate) fn prune_data(data: &Path, now: std::time::SystemTime) -> Option<usize> {
    let dirs = [media_dir_in(data), crate::browser::shots_dir_in(data)];
    let mut referenced = std::collections::HashSet::new();
    crate::db::visit_saved_conversations(&crate::db::path_in(data), |text| {
        for dir in &dirs {
            collect_references(text, dir, &mut referenced);
        }
    })
    .ok()?;
    Some(
        dirs.iter()
            .map(|dir| prune_in(dir, now, MEDIA_RETENTION, &referenced))
            .sum(),
    )
}

/// 会話の中身 `text`（JSON の字）の中で、`dir` の中のファイルを指している所を集めます（`dir` の場所のすぐ後ろの、
/// ファイルの名前に使う字の続き。作るファイルの名前は英数字と `.`・`-`・`_` だけ）。
fn collect_references(text: &str, dir: &Path, referenced: &mut std::collections::HashSet<PathBuf>) {
    let prefix = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
    let mut rest = text;
    while let Some(at) = rest.find(&prefix) {
        let after = &rest[at + prefix.len()..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')))
            .unwrap_or(after.len());
        // 文の終わりの `.`（「… に置きました。」の英語の文など）は、名前に入れない（作る名前は `.` で終わらない）。
        let name = after[..end].trim_end_matches('.');
        if !name.is_empty() {
            referenced.insert(dir.join(name));
        }
        rest = &after[end..];
    }
}

/// `dir` の中の、`now` から見て `keep` より前に書いた、`referenced` に無いファイルを消します（フォルダの中の
/// フォルダには触らない）。
fn prune_in(
    dir: &Path,
    now: std::time::SystemTime,
    keep: Duration,
    referenced: &std::collections::HashSet<PathBuf>,
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > keep);
        let path = entry.path();
        if meta.is_file()
            && old
            && !referenced.contains(&path)
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// 作ったファイル（縮めた画像など）を置きます（書くので、裏のスレッドから呼びます）。
pub(crate) fn save_media(bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    save_media_in(&media_dir(), bytes, extension)
}

/// [`save_media`] の置き場を外から渡す形（テストでは一時フォルダに置く）。
pub(crate) fn save_media_in(dir: &Path, bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{}.{extension}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
    Ok(path)
}

/// 縮めた画像（中身・拡張子・大きさ）。
#[derive(Debug)]
struct Shrunk {
    bytes: Vec<u8>,
    extension: &'static str,
    width: u32,
    height: u32,
}

/// 画像を、base64 にしても [`attachment::MAX_BYTES`] に収まるまで縮めます（長い辺を [`SHRINK_EDGES`] の順に小さくし、
/// PNG で収まらなければ JPEG にする）。重い仕事なので、裏のスレッドから呼びます。
fn shrink_image(data: &[u8]) -> Result<Shrunk, String> {
    let image = image::load_from_memory(data)
        .map_err(|error| format!("画像を読み込めませんでした: {error}"))?;
    for edge in SHRINK_EDGES {
        let small = image.thumbnail(edge, edge);
        let (width, height) = (small.width(), small.height());
        let mut png = Vec::new();
        small
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|error| error.to_string())?;
        if attachment::fits(png.len() as u64) {
            return Ok(Shrunk {
                bytes: png,
                extension: "png",
                width,
                height,
            });
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, SHRINK_JPEG_QUALITY)
            .encode_image(&small.to_rgb8())
            .map_err(|error| error.to_string())?;
        if attachment::fits(jpeg.len() as u64) {
            return Ok(Shrunk {
                bytes: jpeg,
                extension: "jpg",
                width,
                height,
            });
        }
    }
    Err(format!(
        "画像を縮小しても {} MB に収まりませんでした。",
        attachment::MAX_BYTES / (1024 * 1024)
    ))
}

/// 画像のバイトを、添えられる大きさにして置きます（収まっていればそのまま）。縮めることがあるので、裏のスレッドから
/// 呼びます。
pub(crate) fn save_image(bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    save_image_in(&media_dir(), bytes, extension)
}

/// [`save_image`] の置き場を外から渡す形（テストでは一時フォルダに置く）。
pub(crate) fn save_image_in(dir: &Path, bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    if attachment::fits(bytes.len() as u64) {
        return save_media_in(dir, bytes, extension);
    }
    let shrunk = shrink_image(bytes)?;
    save_media_in(dir, &shrunk.bytes, shrunk.extension)
}

/// 画像を読みます（中身は結果に添え、文は何のファイルかだけ）。大きすぎる画像は縮めて添えます。
pub(crate) fn read_image(path: &Path, display: &str, media_type: &str) -> Result<Read, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if attachment::fits(size) {
        return Ok(Read {
            text: format!(
                "Image file {display} ({media_type}, {size} bytes). The image is attached to this result."
            ),
            attachments: vec![Attached::new(path.to_owned(), Role::Image)],
        });
    }
    let data = std::fs::read(path).map_err(|error| error.to_string())?;
    let shrunk = shrink_image(&data)?;
    let saved = save_media(&shrunk.bytes, shrunk.extension)?;
    Ok(Read {
        text: format!(
            "Image file {display} ({media_type}, {size} bytes). It is larger than {} MB when encoded, so a smaller copy ({}x{}) is attached to this result.",
            attachment::MAX_BYTES / (1024 * 1024),
            shrunk.width,
            shrunk.height
        ),
        attachments: vec![Attached::new(saved, Role::Image)],
    })
}

// ---------------------------------------------------------------- PDF

/// PDF のページの範囲（1 から数える。両端を含む）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pages {
    first: usize,
    /// 無ければ終わりまで。
    last: Option<usize>,
}

impl Pages {
    /// `"3"`・`"1-5"`・`"10-"` を読みます。書かなければ初めから。
    pub(crate) fn parse(text: Option<&str>) -> Result<Self, String> {
        let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
            return Ok(Self {
                first: 1,
                last: None,
            });
        };
        let number = |part: &str| -> Result<usize, String> {
            part.trim()
                .parse::<usize>()
                .ok()
                .filter(|number| *number >= 1)
                .ok_or_else(|| {
                    format!(
                        "pages は \"3\"・\"1-5\"・\"10-\" の形式で、1 から始まる番号で指定してください: {text}"
                    )
                })
        };
        let pages = match text.split_once('-') {
            None => {
                let page = number(text)?;
                Self {
                    first: page,
                    last: Some(page),
                }
            }
            Some((first, last)) if last.trim().is_empty() => Self {
                first: number(first)?,
                last: None,
            },
            Some((first, last)) => Self {
                first: number(first)?,
                last: Some(number(last)?),
            },
        };
        if pages.last.is_some_and(|last| last < pages.first) {
            return Err(format!("pages の終了ページが開始ページより前です: {text}"));
        }
        Ok(pages)
    }
}

/// PDF のページを PNG にし終えるのを待つもの（ページごとの PNG か、描けなかったわけ）。
pub(crate) type PageImagesFuture =
    Pin<Box<dyn Future<Output = Result<crate::pdf_pages::PageImages, PageImageError>> + Send>>;

/// PDF のページを PNG にできなかったわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PageImageError {
    /// 内蔵ブラウザ（CEF）の準備ができていない。
    NotReady,
    /// 作れなかった（原文）。
    Failed(String),
}

/// PDF のページを PNG にするもの（本物は内蔵の CEF の、pdf.js を同梱したページ。`cef_host::PdfPageImages` と
/// `pdf_pages.rs`。テストは偽物）。
pub(crate) trait PdfPageRenderer: Send + Sync {
    /// `pdf` の中の `pages`（1 から数えたページ）を描きます。`permit` は同時に開くページの数の枠で、ページを閉じるまで持ちます。
    fn render(
        &self,
        pdf: Arc<[u8]>,
        pages: Vec<usize>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> PageImagesFuture;
}

/// アプリが入れた、PDF のページを PNG にするもの（CEF を始めたときに入れる）。
static RENDERER: OnceLock<Arc<dyn PdfPageRenderer>> = OnceLock::new();
/// 同時に開く、PDF のページを描く見えないページの数の歯止め。
static RENDER_PAGES: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_RENDER_PAGES_OPEN)));

/// PDF のページを PNG にするものを入れます（CEF を始めたときに 1 回）。
pub(crate) fn install(renderer: Arc<dyn PdfPageRenderer>) {
    let _ = RENDERER.set(renderer);
}

/// 入れてある、PDF のページを PNG にするもの。
pub(crate) fn renderer() -> Option<Arc<dyn PdfPageRenderer>> {
    RENDERER.get().cloned()
}

/// 抜いた PDF の文字（総ページ数・返すページの範囲・ページごとの文字（抜けなかったページは `None`）・選んだページだけの PDF）。
#[derive(Debug)]
struct PdfText {
    total: usize,
    first: usize,
    last: usize,
    /// 頼まれた範囲の終わり（上限で区切る前）。
    wanted_last: usize,
    pages: Vec<(usize, Option<String>)>,
    /// 選んだページだけにした PDF（作れなかった・大きすぎるときは `None`）。
    subset: Option<Vec<u8>>,
}

/// 壊れた PDF で部品が止まっても、アプリは止めません。
fn guarded<T>(work: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).ok()
}

/// PDF の選んだページの文字を抜き、そのページだけの PDF を作ります。
fn pdf_text(data: &[u8], pages: Pages) -> Result<PdfText, String> {
    let mut document = guarded(|| pdf_extract::Document::load_mem(data))
        .ok_or_else(|| {
            "PDF を読み込めませんでした（ファイルが破損している可能性があります）。".to_owned()
        })?
        .map_err(|error| format!("PDF を読み込めませんでした: {error}"))?;
    if document.is_encrypted() {
        // 開くのにパスワードの要らない（空のパスワードの）暗号は解いて読む。要る物は断る。
        let opened = guarded(|| document.decrypt("")).is_some_and(|result| result.is_ok());
        if !opened || document.is_encrypted() {
            return Err("パスワードで保護された PDF は読み込めません。".to_owned());
        }
    }
    let numbers: Vec<u32> = document.get_pages().keys().copied().collect();
    let total = numbers.len();
    if total == 0 {
        return Ok(PdfText {
            total,
            first: 1,
            last: 0,
            wanted_last: 0,
            pages: Vec::new(),
            subset: None,
        });
    }
    if pages.first > total {
        return Err(format!(
            "この PDF は {total} ページです。pages は {total} 以下で指定してください。"
        ));
    }
    let wanted_last = pages.last.unwrap_or(total).min(total);
    let last = wanted_last.min(pages.first + MAX_PDF_PAGES - 1);
    let texts = (pages.first..=last)
        .map(|page| {
            let text = guarded(|| {
                let mut text = String::new();
                let mut output = pdf_extract::PlainTextOutput::new(&mut text);
                pdf_extract::output_doc_page(&document, &mut output, page as u32).map(|()| text)
            })
            .and_then(Result::ok);
            (page, text)
        })
        .collect();
    let subset = guarded(|| {
        let mut subset = document.clone();
        let others: Vec<u32> = numbers
            .iter()
            .copied()
            .filter(|number| (*number as usize) < pages.first || *number as usize > last)
            .collect();
        subset.delete_pages(&others);
        subset.prune_objects();
        let mut bytes = Vec::new();
        subset.save_to(&mut bytes).ok().map(|_| bytes)
    })
    .flatten()
    .filter(|bytes| bytes.len() as u64 <= attachment::MAX_PDF_BYTES);
    Ok(PdfText {
        total,
        first: pages.first,
        last,
        wanted_last,
        pages: texts,
        subset,
    })
}

/// 抜いたページの文字を、返す文にします。
fn present_pdf(display: &str, text: &PdfText) -> String {
    if text.total == 0 {
        return format!("PDF file {display} has no pages.");
    }
    let mut out = format!(
        "PDF file {display} ({} pages). Showing pages {}-{}.\n",
        text.total, text.first, text.last
    );
    let mut any_text = false;
    for (number, page) in &text.pages {
        match page {
            Some(page) => {
                let page = page.trim();
                any_text |= !page.is_empty();
                out.push_str(&format!("\n--- Page {number} ---\n{page}\n"));
            }
            None => out.push_str(&format!(
                "\n--- Page {number} ---\n[The text of this page could not be read.]\n"
            )),
        }
    }
    if !any_text {
        out.push_str(
            "\n[No text could be extracted from these pages; they may be scanned images.]\n",
        );
    }
    if text.last < text.wanted_last {
        out.push_str(&format!(
            "\n[Showed at most {MAX_PDF_PAGES} pages. Call read_workspace_file with pages=\"{}-{}\" to read more.]\n",
            text.last + 1,
            text.wanted_last.min(text.last + MAX_PDF_PAGES)
        ));
    }
    out
}

/// PDF を読みます。結果を受け取る接続が PDF を読めれば（`accepts`）選んだページだけの PDF を、読めなければ（か、
/// 選んだページだけの PDF を作れなければ）選んだページの画像を添えます。何を添えたかは文にも書きます。
pub(crate) async fn read_pdf(
    path: &Path,
    display: &str,
    pages: Pages,
    accepts: attachment::Accepts,
    renderer: Option<Arc<dyn PdfPageRenderer>>,
) -> Result<Read, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_READ_PDF_BYTES {
        return Err(format!(
            "{} MB を超える PDF は読めません。",
            MAX_READ_PDF_BYTES / (1024 * 1024)
        ));
    }
    // 100 MB まで読むので、読むのも文字を抜くのも裏のスレッドで。
    let owned = path.to_owned();
    let (data, text) = tokio::time::timeout(
        PDF_TEXT_TIMEOUT,
        tokio::task::spawn_blocking(move || -> Result<(Arc<[u8]>, PdfText), String> {
            let data: Arc<[u8]> =
                Arc::from(std::fs::read(&owned).map_err(|error| error.to_string())?);
            let text = pdf_text(&data, pages)?;
            Ok((data, text))
        }),
    )
    .await
    .map_err(|_| {
        format!(
            "PDF のテキストを {} 秒以内に抽出できませんでした。pages でページを絞ってください。",
            PDF_TEXT_TIMEOUT.as_secs()
        )
    })?
    .map_err(|error| error.to_string())??;
    let mut read = Read {
        text: present_pdf(display, &text),
        attachments: Vec::new(),
    };
    attach_pdf(&mut read, &data, &text, accepts, renderer).await?;
    Ok(read)
}

/// スマホの画面に出す、PDF の 1 ページ（全部のページの数と、描いた絵）。
pub(crate) async fn pdf_page(
    path: &Path,
    page: usize,
    renderer: Option<Arc<dyn PdfPageRenderer>>,
) -> Result<(usize, crate::pdf_pages::Drawn), PageImageError> {
    let failed = |error: String| PageImageError::Failed(error);
    let renderer = renderer.ok_or(PageImageError::NotReady)?;
    let owned = path.to_owned();
    let read = tokio::task::spawn_blocking(move || -> Result<(usize, Arc<[u8]>), String> {
        let data = std::fs::read(&owned).map_err(|error| error.to_string())?;
        let total = guarded(|| pdf_extract::Document::load_mem(&data))
            .and_then(Result::ok)
            .map_or(0, |document| document.get_pages().len());
        Ok((total, Arc::from(data)))
    });
    let (total, data) = read
        .await
        .map_err(|error| failed(error.to_string()))?
        .map_err(failed)?;
    if page == 0 || page > total {
        return Err(failed("no such page".to_owned()));
    }
    let drawn = tokio::time::timeout(PDF_IMAGE_TIMEOUT, async {
        let permit = RENDER_PAGES
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| failed("closed".to_owned()))?;
        renderer.render(data, vec![page], permit).await
    })
    .await
    .map_err(|_| failed("timed out".to_owned()))??;
    let (_, image) = drawn
        .into_iter()
        .next()
        .ok_or_else(|| failed("no image".to_owned()))?;
    Ok((total, image.map_err(failed)?))
}

/// 読んだ PDF に、接続が受け取れる物を添え、何を添えたかを文に書きます（文と、実際に渡す物を合わせる）。
async fn attach_pdf(
    read: &mut Read,
    data: &Arc<[u8]>,
    text: &PdfText,
    accepts: attachment::Accepts,
    renderer: Option<Arc<dyn PdfPageRenderer>>,
) -> Result<(), String> {
    if text.total == 0 {
        return Ok(());
    }
    match (&text.subset, accepts) {
        // PDF を読める接続には、選んだページだけの PDF を渡す。
        (Some(subset), attachment::Accepts::ImagesAndPdf) => {
            // 14 MiB まで書くので、裏のスレッドで。
            let subset = subset.clone();
            let saved = tokio::task::spawn_blocking(move || save_media(&subset, "pdf"))
                .await
                .map_err(|error| error.to_string())??;
            read.attachments
                .push(Attached::pdf(saved, text.last + 1 - text.first));
            read.text.push_str(&format!(
                "\n[Pages {}-{} are attached to this result as a PDF.]\n",
                text.first, text.last
            ));
        }
        // PDF を読めない接続と、選んだページだけの PDF を作れなかったとき（PDF を読める接続にも）は、ページの画像を渡す。
        _ => attach_page_images(read, data, text, renderer).await,
    }
    Ok(())
}

/// 選んだページを PNG にして添えます。描くのは選んだページだけにした PDF（作れなければ元の PDF の選んだページ）です。
/// 描けなかったページと、上限で添えなかったページは、文に書きます（黙らない）。
async fn attach_page_images(
    read: &mut Read,
    data: &Arc<[u8]>,
    text: &PdfText,
    renderer: Option<Arc<dyn PdfPageRenderer>>,
) {
    let Some(renderer) = renderer else {
        read.text.push_str(
            "\n[The pages could not be attached as images: the in-app browser is not ready.]\n",
        );
        return;
    };
    let last_image = text.last.min(text.first + MAX_PDF_IMAGE_PAGES - 1);
    let wanted: Vec<usize> = (text.first..=last_image).collect();
    // 選んだページだけの PDF なら、その中のページは 1 から数え直す（元のページの番号へは `wanted` で戻す）。
    let (source, numbers): (Arc<[u8]>, Vec<usize>) = match &text.subset {
        Some(subset) => (Arc::from(subset.as_slice()), (1..=wanted.len()).collect()),
        None => (data.clone(), wanted.clone()),
    };
    let rendered = tokio::time::timeout(PDF_IMAGE_TIMEOUT, async {
        let permit = RENDER_PAGES
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| PageImageError::Failed("closed".to_owned()))?;
        renderer.render(source, numbers.clone(), permit).await
    })
    .await;
    let images = match rendered {
        Ok(Ok(images)) => images,
        Ok(Err(error)) => {
            let reason = match error {
                PageImageError::NotReady => "the in-app browser is not ready".to_owned(),
                PageImageError::Failed(message) => message,
            };
            read.text.push_str(&format!(
                "\n[The pages could not be attached as images: {reason}]\n"
            ));
            return;
        }
        Err(_) => {
            read.text.push_str(&format!(
                "\n[The pages could not be attached as images: they did not finish within {} seconds.]\n",
                PDF_IMAGE_TIMEOUT.as_secs()
            ));
            return;
        }
    };
    let mut attached = Vec::new();
    for (number, page) in numbers.iter().zip(&wanted) {
        let image = images
            .iter()
            .find(|(known, _)| known == number)
            .map(|(_, result)| result.clone())
            .unwrap_or_else(|| Err("the page sent no image".to_owned()));
        let (saved, warning) = match image {
            Ok(drawn) => {
                let png = drawn.png;
                let saved = tokio::task::spawn_blocking(move || save_image(&png, "png"))
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|saved| saved);
                (saved, drawn.warning)
            }
            Err(reason) => (Err(reason), None),
        };
        match saved {
            Ok(saved) => {
                read.attachments.push(Attached::new(saved, Role::PdfPage));
                attached.push(*page);
                // 一部が欠けたページは、欠けたことを書く（黙って「添えた」にしない）。
                if let Some(warning) = warning {
                    read.text.push_str(&format!(
                        "\n[Page {page} is attached as an image, but part of it (such as an image that could not be decoded) may be missing: {warning}]\n"
                    ));
                }
            }
            Err(reason) => read.text.push_str(&format!(
                "\n[Page {page} could not be attached as an image: {reason}]\n"
            )),
        }
    }
    if !attached.is_empty() {
        let list: Vec<String> = attached.iter().map(ToString::to_string).collect();
        read.text.push_str(&format!(
            "\n[Pages {} are attached to this result as images.]\n",
            list.join(", ")
        ));
    }
    if last_image < text.last {
        read.text.push_str(&format!(
            "\n[Only {MAX_PDF_IMAGE_PAGES} pages are attached as images per call. Call read_workspace_file with pages=\"{}-{}\" to see the next pages as images.]\n",
            last_image + 1,
            text.last.min(last_image + MAX_PDF_IMAGE_PAGES)
        ));
    }
}

// ---------------------------------------------------------------- ノートブック

/// ノートブックの JSON を読みます。
fn parse_notebook(text: &str) -> Result<Value, String> {
    let notebook: Value = serde_json::from_str(text)
        .map_err(|error| format!("ノートブック（JSON）として読み込めません: {error}"))?;
    if !notebook["cells"].is_array() {
        return Err("ノートブックに cells がありません。".to_owned());
    }
    Ok(notebook)
}

/// セルの中身などの、字か字の並び（Jupyter は行の並びでも書く）を 1 つの字にします。
fn joined(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// ノートブックを読みます。`start` は 1 から数えた、返し始めるセルの番号。
pub(crate) fn read_notebook(path: &Path, display: &str, start: usize) -> Result<Read, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_NOTEBOOK_BYTES {
        return Err(format!(
            "{} MB を超えるノートブックは読めません。",
            MAX_NOTEBOOK_BYTES / (1024 * 1024)
        ));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|_| "テキスト（UTF-8）として読み込めないファイルです。".to_owned())?;
    let shown = present_notebook(display, &parse_notebook(&text)?, start)?;
    let mut read = Read {
        text: shown.text,
        attachments: Vec::new(),
    };
    for (bytes, extension) in shown.images {
        match save_image(&bytes, extension) {
            Ok(saved) => read.attachments.push(Attached::new(saved, Role::Image)),
            Err(reason) => read.text.push_str(&format!(
                "\n[An image output could not be attached: {reason}]\n"
            )),
        }
    }
    Ok(read)
}

/// 返すノートブックの文と、添える画像の出力（中身と拡張子）。
#[derive(Debug, PartialEq, Eq)]
struct ShownNotebook {
    text: String,
    images: Vec<(Vec<u8>, &'static str)>,
}

fn present_notebook(
    display: &str,
    notebook: &Value,
    start: usize,
) -> Result<ShownNotebook, String> {
    let cells = notebook["cells"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if start > cells.len().max(1) {
        return Err(format!(
            "このノートブックのセルは {} 個です。offset は {} 以下で指定してください。",
            cells.len(),
            cells.len()
        ));
    }
    let language = notebook["metadata"]["language_info"]["name"]
        .as_str()
        .or(notebook["metadata"]["kernelspec"]["language"].as_str())
        .unwrap_or("unknown");
    let mut text = format!(
        "Jupyter notebook {display} ({} cells, language: {language}). Cells are numbered from 1; use the id (or the number) as cell_id in notebook_edit.\n",
        cells.len()
    );
    let mut images = Vec::new();
    let mut skipped_images = 0;
    for (index, cell) in cells.iter().enumerate().skip(start.saturating_sub(1)) {
        let number = index + 1;
        let kind = cell["cell_type"].as_str().unwrap_or("unknown");
        let id = cell["id"]
            .as_str()
            .map(|id| format!(" id={id}"))
            .unwrap_or_default();
        let mut block = format!(
            "\n### Cell {number} [{kind}]{id}\n{}\n",
            joined(&cell["source"])
        );
        let mut cell_images = Vec::new();
        for output in cell["outputs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            if let Some(output_text) = output_text(output) {
                block.push_str(&format!(
                    "\n[output]\n{}\n",
                    crate::tools::truncate_chars(output_text.trim_end(), MAX_OUTPUT_CHARS)
                ));
            }
            if let Some(image) = output_image(output) {
                cell_images.push(image);
            }
        }
        // 区切るのはセルの境だけ（1 つ目のセルは、長くても返す）。
        if number > start && text.chars().count() + block.chars().count() > MAX_NOTEBOOK_CHARS {
            text.push_str(&format!(
                "\n[Showed cells {start}-{}. Call read_workspace_file with offset={number} to read from cell {number}.]\n",
                number - 1
            ));
            break;
        }
        for image in cell_images {
            if images.len() < MAX_NOTEBOOK_IMAGES {
                images.push(image);
                block.push_str(&format!(
                    "[image output {} is attached to this result]\n",
                    images.len()
                ));
            } else {
                skipped_images += 1;
            }
        }
        text.push_str(&block);
    }
    if skipped_images > 0 {
        text.push_str(&format!(
            "\n[{skipped_images} more image outputs were not attached (at most {MAX_NOTEBOOK_IMAGES} per call). Use offset to read later cells.]\n"
        ));
    }
    Ok(ShownNotebook { text, images })
}

/// セルの 1 つの出力を、字にします（字の無い画像などの出力は、その形の印）。
fn output_text(output: &Value) -> Option<String> {
    match output["output_type"].as_str()? {
        "stream" => Some(joined(&output["text"])),
        "error" => Some(format!(
            "{}: {}",
            output["ename"].as_str().unwrap_or_default(),
            output["evalue"].as_str().unwrap_or_default()
        )),
        "execute_result" | "display_data" => {
            let data = output["data"].as_object()?;
            match data.get("text/plain") {
                Some(text) => Some(joined(text)),
                None => {
                    let kinds: Vec<&str> = data.keys().map(String::as_str).collect();
                    Some(format!("[{} output]", kinds.join(", ")))
                }
            }
        }
        _ => None,
    }
}

/// セルの 1 つの出力の画像（中身と拡張子）。base64 の字の中の改行も読みます。
fn output_image(output: &Value) -> Option<(Vec<u8>, &'static str)> {
    let data = output["data"].as_object()?;
    NOTEBOOK_IMAGE_TYPES
        .iter()
        .find_map(|(media_type, extension)| {
            let encoded: String = joined(data.get(*media_type)?)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            attachment::decode_base64(&encoded).map(|bytes| (bytes, *extension))
        })
}

/// セルの直し方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditMode {
    Replace,
    Insert,
    Delete,
}

impl EditMode {
    fn parse(text: Option<&str>) -> Result<Self, String> {
        match text.unwrap_or("replace") {
            "replace" => Ok(Self::Replace),
            "insert" => Ok(Self::Insert),
            "delete" => Ok(Self::Delete),
            other => Err(format!(
                "edit_mode は replace・insert・delete のいずれかです: {other}"
            )),
        }
    }
}

/// セルの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellType {
    Code,
    Markdown,
}

impl CellType {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "code" => Ok(Self::Code),
            "markdown" => Ok(Self::Markdown),
            other => Err(format!("cell_type は code か markdown です: {other}")),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
        }
    }
}

/// ノートブックを直した結果（確認に見せる前後のセルの中身と、書く中身）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NotebookEdit {
    pub old_source: String,
    pub new_source: String,
    pub after: String,
}

/// `cell_id` に当たるセルの位置（id か、1 から数えた番号）。
fn cell_index(cells: &[Value], cell_id: &str) -> Result<usize, String> {
    cells
        .iter()
        .position(|cell| cell["id"].as_str() == Some(cell_id))
        .or_else(|| {
            cell_id
                .parse::<usize>()
                .ok()
                .filter(|number| (1..=cells.len()).contains(number))
                .map(|number| number - 1)
        })
        .ok_or_else(|| format!("cell_id に該当するセルがありません: {cell_id}"))
}

/// セルの中身を、Jupyter と同じく行の並びにします（各行は改行を含む）。
fn source_lines(text: &str) -> Value {
    Value::Array(
        text.split_inclusive('\n')
            .map(|line| Value::String(line.to_owned()))
            .collect(),
    )
}

/// 新しいセル。
fn new_cell(cell_type: CellType, source: &str, with_id: bool) -> Value {
    let mut cell = json!({
        "cell_type": cell_type.id(),
        "metadata": {},
        "source": source_lines(source),
    });
    if cell_type == CellType::Code {
        cell["execution_count"] = Value::Null;
        cell["outputs"] = json!([]);
    }
    if with_id {
        cell["id"] = json!(uuid::Uuid::new_v4().simple().to_string()[..8].to_owned());
    }
    cell
}

/// セルの種類を変えます（コードのセルにだけ、実行の番号と出力の欄がある）。
fn set_cell_type(cell: &mut Value, cell_type: CellType) {
    cell["cell_type"] = json!(cell_type.id());
    let Some(object) = cell.as_object_mut() else {
        return;
    };
    match cell_type {
        CellType::Code => {
            object.entry("execution_count").or_insert(Value::Null);
            object.entry("outputs").or_insert(json!([]));
        }
        CellType::Markdown => {
            object.remove("execution_count");
            object.remove("outputs");
        }
    }
}

/// Jupyter と同じ形（字下げ 1）で書きます。
fn pretty(value: &Value) -> Result<String, String> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(NOTEBOOK_INDENT);
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    serde::Serialize::serialize(value, &mut serializer).map_err(|error| error.to_string())?;
    String::from_utf8(out).map_err(|error| error.to_string())
}

/// ノートブック全体を Jupyter と同じ形（字下げ 1・終わりに改行）で書きます（元の字に直した所を差し込めないとき）。
fn write_notebook(notebook: &Value) -> Result<String, String> {
    let mut text = pretty(notebook)?;
    text.push('\n');
    Ok(text)
}

/// ノートブックの字の中の、`cells` の並びの位置（`[` と `]` の位置と、各セルの字の範囲。どれもバイト）。
#[derive(Debug, PartialEq, Eq)]
struct CellSpans {
    open: usize,
    close: usize,
    cells: Vec<(usize, usize)>,
}

/// いちばん外の `"cells": [...]` の中の、各セルの字の範囲を探します（JSON の字と括弧だけを数える）。
fn cell_spans(text: &str) -> Option<CellSpans> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut index = 0;
    // いちばん外の物の、直前に読んだ鍵（`"cells"` の次の `[` を見つけるため）。
    let mut last_key: Option<(usize, usize)> = None;
    let mut cells_open: Option<(usize, usize)> = None;
    let mut cells = Vec::new();
    let mut cell_start = None;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let start = index;
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    if bytes[index] == b'\\' {
                        index += 1;
                    }
                    index += 1;
                }
                if depth == 1 {
                    last_key = Some((start + 1, index));
                }
            }
            b'{' | b'[' => {
                if let Some((_, cells_depth)) = cells_open
                    && depth == cells_depth
                    && bytes[index] == b'{'
                {
                    cell_start = Some(index);
                }
                if depth == 1
                    && bytes[index] == b'['
                    && cells_open.is_none()
                    && last_key.is_some_and(|(start, end)| &text[start..end] == "cells")
                {
                    cells_open = Some((index, depth + 1));
                }
                depth += 1;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if let Some((open, cells_depth)) = cells_open {
                    if depth == cells_depth && bytes[index] == b'}' {
                        cells.push((cell_start.take()?, index + 1));
                    } else if depth + 1 == cells_depth && bytes[index] == b']' {
                        return Some(CellSpans {
                            open,
                            close: index,
                            cells,
                        });
                    }
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// 字の `at` のある行の、頭の字下げ。
fn indent_at(text: &str, at: usize) -> &str {
    let line_start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let line = &text[line_start..at];
    &line[..line.len() - line.trim_start().len()]
}

/// 1 つのセルを、元のセルと同じ字下げで書きます。
fn cell_text(cell: &Value, indent: &str) -> Result<String, String> {
    Ok(pretty(cell)?.replace('\n', &format!("\n{indent}")))
}

/// 直した所だけを、元の字に差し込みます（ほかの所は元の字のまま）。差し込めなければ `None`。
fn splice(before: &str, mode: EditMode, index: usize, cell: Option<&Value>) -> Option<String> {
    let spans = cell_spans(before)?;
    let fallback_indent = format!("{} ", indent_at(before, spans.open));
    let indent = spans
        .cells
        .first()
        .map_or(fallback_indent.as_str(), |(start, _)| {
            indent_at(before, *start)
        })
        .to_owned();
    let mut after = before.to_owned();
    match mode {
        EditMode::Replace => {
            let (start, end) = *spans.cells.get(index)?;
            after.replace_range(start..end, &cell_text(cell?, &indent).ok()?);
        }
        EditMode::Insert => {
            let text = cell_text(cell?, &indent).ok()?;
            match (index, spans.cells.as_slice()) {
                // 空の並び: `[` と `]` の間に入れる。
                (_, []) => {
                    let closing = indent_at(before, spans.open).to_owned();
                    after.replace_range(
                        spans.open + 1..spans.close,
                        &format!("\n{indent}{text}\n{closing}"),
                    );
                }
                // 先頭: 今の 1 つ目の前に入れる。
                (0, [(first, _), ..]) => {
                    after.insert_str(*first, &format!("{text},\n{indent}"));
                }
                // ほか: 前のセルの後ろに入れる。
                (at, cells) => {
                    let (_, end) = *cells.get(at - 1)?;
                    after.insert_str(end, &format!(",\n{indent}{text}"));
                }
            }
        }
        EditMode::Delete => {
            let cells = &spans.cells;
            let (start, end) = *cells.get(index)?;
            let range = if let Some((next, _)) = cells.get(index + 1) {
                start..*next
            } else if index > 0 {
                cells[index - 1].1..end
            } else {
                spans.open + 1..spans.close
            };
            after.replace_range(range, "");
        }
    }
    Some(after)
}

/// `notebook_edit` の引数で、ノートブック（`before` は今の中身）を直します。直したセルの所だけを書き換え、
/// ほかの所は元の字のまま残します（差し込めない形のときだけ、全体を Jupyter の形で書き直す）。
pub(crate) fn edit_notebook(before: &str, args: &Value) -> Result<NotebookEdit, String> {
    let mut notebook = parse_notebook(before)?;
    let with_id = notebook["nbformat"].as_u64() == Some(4)
        && notebook["nbformat_minor"]
            .as_u64()
            .is_some_and(|minor| minor >= CELL_ID_MINOR);
    let mode = EditMode::parse(args["edit_mode"].as_str())?;
    let cell_type = args["cell_type"]
        .as_str()
        .map(CellType::parse)
        .transpose()?;
    let new_source = args["new_source"].as_str();
    let cell_id = args["cell_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let cells = notebook["cells"]
        .as_array_mut()
        .ok_or_else(|| "ノートブックに cells がありません。".to_owned())?;
    let (old_source, new_source, index, written) = match mode {
        EditMode::Replace => {
            let index = cell_index(cells, cell_id.ok_or("cell_id を指定してください。")?)?;
            let new_source = new_source.ok_or("new_source を指定してください。")?;
            let cell = &mut cells[index];
            let old = joined(&cell["source"]);
            if old == new_source && cell_type.is_none() {
                return Err("new_source が現在のセルの内容と同じです。".to_owned());
            }
            cell["source"] = source_lines(new_source);
            if let Some(cell_type) = cell_type {
                set_cell_type(cell, cell_type);
            }
            // コードを置き換えたら、前の出力と実行の番号は消す（Claude Code の NotebookEdit と同じ）。
            if cell["cell_type"] == CellType::Code.id() {
                cell["outputs"] = json!([]);
                cell["execution_count"] = Value::Null;
            }
            (old, new_source.to_owned(), index, Some(cell.clone()))
        }
        EditMode::Insert => {
            let new_source = new_source.ok_or("new_source を指定してください。")?;
            let cell_type = cell_type
                .ok_or("追加するときは cell_type（code か markdown）を指定してください。")?;
            // cell_id のセルの後ろに足す。書かなければ先頭に足す。
            let at = match cell_id {
                Some(id) => cell_index(cells, id)? + 1,
                None => 0,
            };
            let cell = new_cell(cell_type, new_source, with_id);
            cells.insert(at, cell.clone());
            (String::new(), new_source.to_owned(), at, Some(cell))
        }
        EditMode::Delete => {
            let index = cell_index(cells, cell_id.ok_or("cell_id を指定してください。")?)?;
            let removed = cells.remove(index);
            (joined(&removed["source"]), String::new(), index, None)
        }
    };
    // 差し込んだ字が、直したノートブックと同じ中身になったときだけ使う（違えば、全体を書き直す）。
    let after = splice(before, mode, index, written.as_ref())
        .filter(|after| serde_json::from_str::<Value>(after).ok().as_ref() == Some(&notebook))
        .map_or_else(|| write_notebook(&notebook), Ok)?;
    Ok(NotebookEdit {
        old_source,
        new_source,
        after,
    })
}

pub(crate) fn notebook_edit_definition() -> Value {
    crate::tools::function(
        NOTEBOOK_EDIT,
        "Edit a cell of a Jupyter notebook (.ipynb): replace its source, insert a new cell, or delete it. Read the notebook with read_workspace_file first to see the cell ids. Replacing a code cell clears its outputs. May require user approval. A notebook outside the workspace (absolute path or ~/...) can be edited too, but every edit outside is checked before it runs.",
        json!({
            "path":{"type":"string","description":"Notebook path relative to the workspace root, or an absolute path."},
            "cell_id":{"type":"string","description":"Id of the cell (or its 1-based number) to replace or delete. For insert, the new cell goes after this cell; omit it to insert at the beginning."},
            "new_source":{"type":"string","description":"New source of the cell. Required for replace and insert."},
            "cell_type":{"type":"string","enum":["code","markdown"],"description":"Cell type. Required for insert; for replace, changes the type. Optional."},
            "edit_mode":{"type":"string","enum":["replace","insert","delete"],"description":"Optional; defaults to replace."}
        }),
        &["path"],
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// ページごとに「Page N」と書いた、試しの PDF（Helvetica。xref の位置は作りながら数える）。`encrypt` なら、
    /// 暗号の辞書を持つ（中身は暗号にしない。読めないパスワードの PDF として扱われる）。
    pub(crate) fn sample_pdf_with(pages: usize, encrypt: bool) -> Vec<u8> {
        let mut objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            String::new(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut kids = Vec::new();
        for page in 1..=pages {
            let stream = format!("BT /F1 24 Tf 72 720 Td (Page {page}) Tj ET");
            let content_id = objects.len() + 2;
            let page_id = objects.len() + 1;
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
            kids.push(format!("{page_id} 0 R"));
        }
        objects[1] = format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        );
        let encrypt_id = objects.len() + 1;
        if encrypt {
            objects.push(
                "<< /Filter /Standard /V 2 /R 3 /Length 128 /P -4 /O (0123456789abcdef0123456789abcdef) /U (0123456789abcdef0123456789abcdef) >>"
                    .to_owned(),
            );
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        let encrypt_entry = if encrypt {
            format!(
                " /Encrypt {encrypt_id} 0 R /ID [<00112233445566778899aabbccddeeff> <00112233445566778899aabbccddeeff>]"
            )
        } else {
            String::new()
        };
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R{encrypt_entry} >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    pub(crate) fn sample_pdf(pages: usize) -> Vec<u8> {
        sample_pdf_with(pages, false)
    }

    /// 1 画素の PNG（`image` で作る）。
    pub(crate) fn tiny_png() -> Vec<u8> {
        let mut png = Vec::new();
        image::RgbImage::from_pixel(1, 1, image::Rgb([255, 255, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    /// 偽の、PDF のページを PNG にするもの（本物は CEF の pdf.js のページ）。渡された PDF のページの数と、頼まれた
    /// ページを控え、決めた返事をします。
    #[derive(Default)]
    struct FakeRenderer {
        /// 頼まれた（描く PDF のページの数, そのページ）。
        asked: Mutex<Vec<(usize, Vec<usize>)>>,
        /// 描けなかったことにする、描く PDF の中のページ。
        failing: Vec<usize>,
        /// 一部が欠けたことにする、描く PDF の中のページ。
        partial: Vec<usize>,
    }

    impl PdfPageRenderer for FakeRenderer {
        fn render(
            &self,
            pdf: Arc<[u8]>,
            pages: Vec<usize>,
            permit: tokio::sync::OwnedSemaphorePermit,
        ) -> PageImagesFuture {
            let count = pdf_extract::Document::load_mem(&pdf)
                .map(|document| document.get_pages().len())
                .unwrap_or(0);
            self.asked.lock().unwrap().push((count, pages.clone()));
            let failing = self.failing.clone();
            let partial = self.partial.clone();
            Box::pin(async move {
                let _permit = permit;
                Ok(pages
                    .into_iter()
                    .map(|page| {
                        let image = if failing.contains(&page) {
                            Err("描けませんでした".to_owned())
                        } else {
                            Ok(crate::pdf_pages::Drawn {
                                png: tiny_png(),
                                warning: partial
                                    .contains(&page)
                                    .then(|| "JpxError: 解けませんでした".to_owned()),
                            })
                        };
                        (page, image)
                    })
                    .collect())
            })
        }
    }

    fn roles(read: &Read) -> Vec<Role> {
        read.attachments
            .iter()
            .map(|attached| attached.role)
            .collect()
    }

    const NOTEBOOK: &str = r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": [
    "# 題\n",
    "説明"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": 1,
   "id": "calc",
   "metadata": {},
   "outputs": [
    {"name": "stdout", "output_type": "stream", "text": ["3\n"]},
    {"data": {"image/png": "iVBORw0KGgo=\n", "text/plain": ["<Figure>"]}, "metadata": {}, "output_type": "display_data"},
    {"ename": "ZeroDivisionError", "evalue": "division by zero", "output_type": "error", "traceback": []}
   ],
   "source": "print(1 + 2)"
  }
 ],
 "metadata": {"language_info": {"name": "python"}, "note": "é é"},
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;

    #[test]
    fn 形はエディタと同じ_pdf_の見分けと_中身の頭と拡張子で見分ける() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, data: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, data).unwrap();
            path
        };
        assert_eq!(
            Kind::of(&write("a.bin", b"\x89PNG\r\n\x1a\nxxxx")).unwrap(),
            Kind::Image("image/png")
        );
        assert_eq!(Kind::of(&write("a.pdf", b"%PDF-1.7\n")).unwrap(), Kind::Pdf);
        // エディタと同じく、印が先頭の 1024 バイトの中にあればよく、名前は見ない。
        let mut late = vec![b' '; 100];
        late.extend_from_slice(b"%PDF-1.7");
        assert_eq!(Kind::of(&write("late.pdf", &late)).unwrap(), Kind::Pdf);
        assert_eq!(Kind::of(&write("a.dat", b"%PDF-1.7\n")).unwrap(), Kind::Pdf);
        assert_eq!(Kind::of(&write("a.ipynb", b"{}")).unwrap(), Kind::Notebook);
        assert_eq!(Kind::of(&write("a.txt", b"hello")).unwrap(), Kind::Text);
        assert_eq!(Kind::of(&write("empty.txt", b"")).unwrap(), Kind::Text);
    }

    #[test]
    fn 大きな画像は断らずに縮めて添える() {
        let dir = tempfile::tempdir().unwrap();
        // 縮めない大きさでは 5 MB を超える、乱れた画素の PNG。
        let side = 1400;
        let mut seed: u32 = 7;
        let noisy = image::RgbImage::from_fn(side, side, |_, _| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let [a, b, c, _] = seed.to_le_bytes();
            image::Rgb([a, b, c])
        });
        let path = dir.path().join("big.png");
        noisy.save(&path).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > attachment::MAX_BYTES);
        let read = read_image(&path, "big.png", "image/png").unwrap();
        assert!(read.text.contains("a smaller copy"), "{}", read.text);
        assert_eq!(roles(&read), vec![Role::Image]);
        let attached = &read.attachments[0].path;
        assert_ne!(attached, &path);
        assert!(std::fs::metadata(attached).unwrap().len() <= attachment::MAX_BYTES);

        let small = dir.path().join("small.png");
        std::fs::write(&small, tiny_png()).unwrap();
        let read = read_image(&small, "small.png", "image/png").unwrap();
        assert_eq!(read.attachments, vec![Attached::new(small, Role::Image)]);
    }

    #[test]
    fn 頼みの残りに入らない添付だけを外し_文にわけを書く() {
        let dir = tempfile::tempdir().unwrap();
        // base64 で 400・4,000・400 バイト
        let attachments: Vec<Attached> = [300, 3_000, 300]
            .into_iter()
            .enumerate()
            .map(|(index, size)| {
                let path = dir.path().join(format!("{index}.png"));
                std::fs::write(&path, vec![0; size]).unwrap();
                Attached::new(path, Role::PdfPage)
            })
            .collect();
        let read = || Read {
            text: "pages".to_owned(),
            attachments: attachments.clone(),
        };
        // 上限が分からない・全部が入るなら、そのまま
        assert_eq!(read().within(None, Kind::Pdf), Ok(read()));
        assert_eq!(read().within(Some(4_800), Kind::Pdf), Ok(read()));
        let some = read().within(Some(1_000), Kind::Pdf).unwrap();
        assert_eq!(
            some.attachments,
            [attachments[0].clone(), attachments[2].clone()]
        );
        let reason = crate::locale::text("read_over_request_some")
            .replace("{count}", "1")
            .replace("{left}", &crate::image_view::file_size_text(200));
        assert_eq!(some.text, format!("pages\n[{reason}]\n"));
        // 画像のファイルは、文を返さずに断る
        assert!(
            read()
                .within(Some(1_000), Kind::Image("image/png"))
                .is_err()
        );
    }

    #[test]
    fn ページの範囲を読む() {
        let pages = |text: &str| Pages::parse(Some(text));
        assert_eq!(
            pages("3"),
            Ok(Pages {
                first: 3,
                last: Some(3)
            })
        );
        assert_eq!(
            pages(" 1-5 "),
            Ok(Pages {
                first: 1,
                last: Some(5)
            })
        );
        assert_eq!(
            pages("10-"),
            Ok(Pages {
                first: 10,
                last: None
            })
        );
        assert_eq!(
            Pages::parse(None),
            Ok(Pages {
                first: 1,
                last: None
            })
        );
        assert!(pages("0").is_err());
        assert!(pages("5-2").is_err());
        assert!(pages("a-b").is_err());
    }

    #[test]
    fn pdf_は選んだページだけ文字を抜き_総ページは別に数え_そのページだけの_pdf_を作る() {
        let data = sample_pdf(3);
        let text = pdf_text(&data, Pages::parse(Some("2-3")).unwrap()).unwrap();
        assert_eq!((text.total, text.first, text.last), (3, 2, 3));
        assert_eq!(text.pages.len(), 2);
        assert!(text.pages[0].1.as_deref().unwrap().contains("Page 2"));
        let subset = pdf_extract::Document::load_mem(text.subset.as_deref().unwrap()).unwrap();
        assert_eq!(subset.get_pages().len(), 2);
        let shown = present_pdf("doc.pdf", &text);
        assert!(shown.contains("(3 pages). Showing pages 2-3."), "{shown}");
        assert!(shown.contains("--- Page 3 ---\nPage 3"), "{shown}");
        assert!(!shown.contains("Page 1\n"), "{shown}");
        assert!(pdf_text(&data, Pages::parse(Some("4")).unwrap()).is_err());

        // 抜けなかったページは「読めなかった」と書き、上限を超える分は続きの読み方を添える。
        let many = PdfText {
            total: MAX_PDF_PAGES + 5,
            first: 1,
            last: MAX_PDF_PAGES,
            wanted_last: MAX_PDF_PAGES + 5,
            pages: (1..=MAX_PDF_PAGES)
                .map(|page| (page, (page != 2).then(|| format!("p{page}"))))
                .collect(),
            subset: None,
        };
        let shown = present_pdf("big.pdf", &many);
        assert!(
            shown.contains("--- Page 2 ---\n[The text of this page could not be read.]"),
            "{shown}"
        );
        assert!(
            shown.contains(&format!(
                "pages=\"{}-{}\"",
                MAX_PDF_PAGES + 1,
                MAX_PDF_PAGES + 5
            )),
            "{shown}"
        );
    }

    #[test]
    fn jpeg_2000_の画像を含む_pdf_は_選んだページだけの_pdf_にしても画像が残る() {
        // 試しの PDF（scripts/make_jpx_pdf.py）。pdf.js が同梱の wasm/ の部品で解けることは
        // scripts/pdfjs_check.mjs で確かめる（Node。本物の CEF は使わない）。
        let data = include_bytes!("../testdata/pdf/jpx.pdf");
        let text = pdf_text(data, Pages::parse(None).unwrap()).unwrap();
        assert_eq!(text.total, 1);
        let subset = text.subset.expect("選んだページだけの PDF");
        assert!(
            subset
                .windows(b"JPXDecode".len())
                .any(|window| window == b"JPXDecode")
        );
        let document = pdf_extract::Document::load_mem(&subset).unwrap();
        assert_eq!(document.get_pages().len(), 1);
    }

    #[test]
    fn 壊れた_pdf_とパスワードの要る_pdf_は止まらずに断る() {
        assert!(
            pdf_text(
                "%PDF-1.4\nこわれた中身".as_bytes(),
                Pages::parse(None).unwrap()
            )
            .is_err()
        );
        let error = pdf_text(&sample_pdf_with(1, true), Pages::parse(None).unwrap()).unwrap_err();
        assert!(error.contains("パスワード"), "{error}");
    }

    #[tokio::test]
    async fn pdf_を受け取れない接続には_選んだページを画像にして添え_上限と失敗を知らせる() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, sample_pdf(MAX_PDF_IMAGE_PAGES + 2)).unwrap();
        let renderer = Arc::new(FakeRenderer {
            failing: vec![2],
            partial: vec![3],
            ..Default::default()
        });
        let read = read_pdf(
            &path,
            "doc.pdf",
            Pages::parse(None).unwrap(),
            attachment::Accepts::Images,
            Some(renderer.clone()),
        )
        .await
        .unwrap();
        // 描かせるのは、選んだページだけにした PDF（上限のページ数だけ）の、その全部のページ。
        assert_eq!(
            *renderer.asked.lock().unwrap(),
            vec![(
                MAX_PDF_PAGES.min(MAX_PDF_IMAGE_PAGES + 2),
                (1..=MAX_PDF_IMAGE_PAGES).collect::<Vec<_>>()
            )]
        );
        // PDF を読めない接続には、ページの画像だけを添える（PDF は添えない）。描けなかったページは書く。
        let pages = roles(&read)
            .iter()
            .filter(|role| **role == Role::PdfPage)
            .count();
        assert_eq!(pages, MAX_PDF_IMAGE_PAGES - 1);
        assert!(!roles(&read).contains(&Role::Pdf));
        assert!(
            read.text
                .contains("Page 2 could not be attached as an image: 描けませんでした"),
            "{}",
            read.text
        );
        assert!(
            read.text
                .contains("[Pages 1, 3, 4, 5 are attached to this result as images.]"),
            "{}",
            read.text
        );
        // 一部が欠けたページ（解けなかった画像など）は、添えたうえで欠けたことを書く。
        assert!(
            read.text.contains(
                "[Page 3 is attached as an image, but part of it (such as an image that could not be decoded) may be missing: JpxError: 解けませんでした]"
            ),
            "{}",
            read.text
        );
        assert!(!read.text.contains("Page 1 is attached as an image, but"));
        assert!(
            read.text.contains(&format!(
                "pages=\"{}-{}\"",
                MAX_PDF_IMAGE_PAGES + 1,
                MAX_PDF_IMAGE_PAGES + 2
            )),
            "{}",
            read.text
        );
        assert!(
            read.text.contains("--- Page 1 ---\nPage 1"),
            "{}",
            read.text
        );

        // PDF を受け取れる接続には、選んだページだけの PDF を添え、画像は作らない。
        let quiet = Arc::new(FakeRenderer::default());
        let read = read_pdf(
            &path,
            "doc.pdf",
            Pages::parse(Some("1")).unwrap(),
            attachment::Accepts::ImagesAndPdf,
            Some(quiet.clone()),
        )
        .await
        .unwrap();
        assert!(quiet.asked.lock().unwrap().is_empty());
        assert_eq!(roles(&read), vec![Role::Pdf]);
        assert!(
            read.text
                .contains("[Pages 1-1 are attached to this result as a PDF.]"),
            "{}",
            read.text
        );

        // 内蔵ブラウザが無いときも、黙らずに書く。
        let read = read_pdf(
            &path,
            "doc.pdf",
            Pages::parse(Some("1")).unwrap(),
            attachment::Accepts::Images,
            None,
        )
        .await
        .unwrap();
        assert!(
            read.text.contains("in-app browser is not ready"),
            "{}",
            read.text
        );
    }

    #[tokio::test]
    async fn ページだけの_pdf_を作れなかったときは_pdf_を読める接続にもページの画像を渡し_文と合わせる()
     {
        let data: Arc<[u8]> = Arc::from(sample_pdf(3));
        let text = PdfText {
            total: 3,
            first: 2,
            last: 3,
            wanted_last: 3,
            pages: vec![
                (2, Some("Page 2".to_owned())),
                (3, Some("Page 3".to_owned())),
            ],
            subset: None,
        };
        let renderer = Arc::new(FakeRenderer::default());
        let mut read = Read::default();
        attach_pdf(
            &mut read,
            &data,
            &text,
            attachment::Accepts::ImagesAndPdf,
            Some(renderer.clone()),
        )
        .await
        .unwrap();
        // 元の PDF の、選んだページだけを描かせる。
        assert_eq!(*renderer.asked.lock().unwrap(), vec![(3, vec![2, 3])]);
        assert_eq!(roles(&read), vec![Role::PdfPage, Role::PdfPage]);
        assert!(
            read.text
                .contains("[Pages 2, 3 are attached to this result as images.]"),
            "{}",
            read.text
        );
        // 書いたとおりに、PDF を読める接続にもページの画像が渡る。
        let files = attachment::files_for(&read.attachments, attachment::Accepts::ImagesAndPdf);
        assert_eq!(files.len(), 2);
        assert!(
            files
                .iter()
                .all(|file| matches!(file, attachment::ToolFile::Image(_)))
        );
    }

    #[test]
    fn 古い作ったファイルだけを片付け_指されている物は残す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.png"), b"x").unwrap();
        std::fs::write(dir.path().join("kept.png"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("keep")).unwrap();
        let referenced = std::collections::HashSet::from([dir.path().join("kept.png")]);
        let now = std::time::SystemTime::now();
        // 書いたばかりの物は残す。
        assert_eq!(prune_in(dir.path(), now, MEDIA_RETENTION, &referenced), 0);
        // 残す長さを過ぎた物は消す（指されている物と、フォルダには触らない）。
        let later = now + MEDIA_RETENTION + Duration::from_secs(60);
        assert_eq!(prune_in(dir.path(), later, MEDIA_RETENTION, &referenced), 1);
        assert!(!dir.path().join("a.png").exists());
        assert!(dir.path().join("kept.png").exists());
        assert!(dir.path().join("keep").exists());
        assert_eq!(
            prune_in(
                &dir.path().join("none"),
                later,
                MEDIA_RETENTION,
                &referenced
            ),
            0
        );
    }

    #[test]
    fn 会話の中身から_フォルダの中のファイルを指している所を集める() {
        let dir = Path::new("/data/media");
        let mut found = std::collections::HashSet::new();
        let text = r#"{"attachments":[{"path":"/data/media/ab12.png","role":"image"}],"content":"保存したファイル: /data/media/c-3_d.pdf\nほか /data/mediax/no.png /data/media/"}"#;
        collect_references(text, dir, &mut found);
        assert_eq!(
            found,
            std::collections::HashSet::from([dir.join("ab12.png"), dir.join("c-3_d.pdf")])
        );
    }

    #[test]
    fn データのフォルダが無いときは片付けない() {
        // 一時フォルダの中を消しに行かない（呼んでも何もしない）。
        prune_media(None);
        assert_ne!(
            media_dir(),
            std::env::temp_dir().join(MEDIA_DIR),
            "一時フォルダの中では、アプリだけの名前のフォルダに置く"
        );
        assert_ne!(FALLBACK_MEDIA_DIR, MEDIA_DIR);
    }

    #[test]
    fn 会話が指す_mcp_の長い結果は_文の終わりの点が付いていても片付けない() {
        let data = tempfile::tempdir().unwrap();
        let dir = media_dir_in(data.path());
        std::fs::create_dir_all(&dir).unwrap();
        let kept = dir.join("aaa.mcp.txt");
        let dotted = dir.join("bbb.mcp.txt");
        let unused = dir.join("ccc.mcp.txt");
        for file in [&kept, &dotted, &unused] {
            std::fs::write(file, "result").unwrap();
        }
        // 今の文の形（パスのあとに空白）と、前の文の形（パスのすぐ後ろに `.`）の両方を、指している物として集める。
        let text = format!(
            "Saved at: {} ] / The full result is saved at {}. Read the rest",
            kept.display(),
            dotted.display()
        );
        let mut referenced = std::collections::HashSet::new();
        collect_references(&text, &dir, &mut referenced);
        assert!(referenced.contains(&kept));
        assert!(referenced.contains(&dotted));
        // 古くても、指している物は残し、指していない物だけ片付ける。
        let later = std::time::SystemTime::now() + MEDIA_RETENTION + Duration::from_secs(60);
        assert_eq!(prune_in(&dir, later, MEDIA_RETENTION, &referenced), 1);
        assert!(kept.exists());
        assert!(dotted.exists());
        assert!(!unused.exists());
    }

    #[test]
    fn ノートブックはセルと出力を読み_画像の出力も添える() {
        let shown = present_notebook("a.ipynb", &parse_notebook(NOTEBOOK).unwrap(), 1).unwrap();
        let text = &shown.text;
        assert!(text.contains("(2 cells, language: python)"), "{text}");
        assert!(
            text.contains("### Cell 1 [markdown] id=intro\n# 題\n説明"),
            "{text}"
        );
        assert!(
            text.contains("### Cell 2 [code] id=calc\nprint(1 + 2)"),
            "{text}"
        );
        assert!(text.contains("[output]\n3\n"), "{text}");
        assert!(text.contains("[output]\n<Figure>\n"), "{text}");
        assert!(
            text.contains("ZeroDivisionError: division by zero"),
            "{text}"
        );
        assert!(
            text.contains("[image output 1 is attached to this result]"),
            "{text}"
        );
        assert_eq!(shown.images.len(), 1);
        assert!(shown.images[0].0.starts_with(b"\x89PNG"));
        assert_eq!(shown.images[0].1, "png");
        assert!(parse_notebook("{}").is_err());
        // 2 つ目のセルから読む。
        let later = present_notebook("a.ipynb", &parse_notebook(NOTEBOOK).unwrap(), 2).unwrap();
        assert!(!later.text.contains("### Cell 1"), "{}", later.text);
        assert!(present_notebook("a.ipynb", &parse_notebook(NOTEBOOK).unwrap(), 9).is_err());
    }

    #[test]
    fn 長いノートブックはセルの境で区切り_画像の出力は上限まで() {
        let long = "x".repeat(MAX_NOTEBOOK_CHARS / 3);
        let image = json!({"data": {"image/png": "iVBORw0KGgo="}, "metadata": {}, "output_type": "display_data"});
        let cells: Vec<Value> = (0..5)
            .map(|_| json!({"cell_type": "code", "metadata": {}, "source": long, "outputs": [image.clone(), image.clone()]}))
            .collect();
        let notebook = json!({"cells": cells, "metadata": {}, "nbformat": 4, "nbformat_minor": 4});
        let shown = present_notebook("long.ipynb", &notebook, 1).unwrap();
        assert!(
            shown.text.chars().count() <= MAX_NOTEBOOK_CHARS + 200,
            "{}",
            shown.text.len()
        );
        assert!(
            shown.text.contains("offset=3"),
            "{}",
            &shown.text[shown.text.len() - 200..]
        );
        assert!(shown.images.len() <= MAX_NOTEBOOK_IMAGES);
    }

    #[test]
    fn セルを置き換え_足し_消し_直した所のほかは元の字のまま() {
        let cells = |text: &str| -> Vec<Value> {
            serde_json::from_str::<Value>(text).unwrap()["cells"]
                .as_array()
                .unwrap()
                .clone()
        };
        let replaced = edit_notebook(
            NOTEBOOK,
            &json!({"cell_id": "calc", "new_source": "x = 1\ny = 2"}),
        )
        .unwrap();
        assert_eq!(replaced.old_source, "print(1 + 2)");
        assert_eq!(replaced.new_source, "x = 1\ny = 2");
        let cell = &cells(&replaced.after)[1];
        assert_eq!(cell["source"], json!(["x = 1\n", "y = 2"]));
        // コードを置き換えたら、前の出力と実行の番号は消す。
        assert_eq!(cell["outputs"], json!([]));
        assert_eq!(cell["execution_count"], Value::Null);
        // 直していないセルと、ノートブックの終わりの字（`é` の書き方も）は、元の字のまま。
        let intro_end = NOTEBOOK
            .find("  },\n  {\n   \"cell_type\": \"code\"")
            .unwrap();
        assert!(
            replaced.after.starts_with(&NOTEBOOK[..intro_end]),
            "{}",
            replaced.after
        );
        let tail = &NOTEBOOK[NOTEBOOK.find("\n ],\n \"metadata\"").unwrap()..];
        assert!(replaced.after.ends_with(tail), "{}", replaced.after);

        // 番号でも指せ、種類を変えるとコードの欄を外す。
        let to_markdown = edit_notebook(
            NOTEBOOK,
            &json!({"cell_id": "2", "new_source": "メモ", "cell_type": "markdown"}),
        )
        .unwrap();
        let cell = &cells(&to_markdown.after)[1];
        assert_eq!(cell["cell_type"], "markdown");
        assert!(cell.get("outputs").is_none() && cell.get("execution_count").is_none());

        let inserted = edit_notebook(
            NOTEBOOK,
            &json!({"edit_mode": "insert", "cell_id": "intro", "new_source": "import os\n", "cell_type": "code"}),
        )
        .unwrap();
        let after = cells(&inserted.after);
        assert_eq!(after.len(), 3);
        assert_eq!(after[1]["cell_type"], "code");
        assert_eq!(after[1]["outputs"], json!([]));
        assert_eq!(after[1]["id"].as_str().map(str::len), Some(8));
        assert!(inserted.after.ends_with(tail), "{}", inserted.after);
        let first = edit_notebook(
            NOTEBOOK,
            &json!({"edit_mode": "insert", "new_source": "先頭", "cell_type": "markdown"}),
        )
        .unwrap();
        assert_eq!(cells(&first.after)[0]["source"], json!(["先頭"]));
        assert!(first.after.ends_with(tail), "{}", first.after);

        let deleted = edit_notebook(
            NOTEBOOK,
            &json!({"edit_mode": "delete", "cell_id": "intro"}),
        )
        .unwrap();
        assert_eq!(deleted.old_source, "# 題\n説明");
        assert_eq!(deleted.new_source, "");
        assert_eq!(cells(&deleted.after).len(), 1);
        assert!(deleted.after.ends_with(tail), "{}", deleted.after);
        let last =
            edit_notebook(NOTEBOOK, &json!({"edit_mode": "delete", "cell_id": "calc"})).unwrap();
        assert_eq!(cells(&last.after).len(), 1);
        assert!(
            last.after.starts_with(&NOTEBOOK[..intro_end]),
            "{}",
            last.after
        );

        assert!(edit_notebook(NOTEBOOK, &json!({"cell_id": "none", "new_source": "a"})).is_err());
        assert!(
            edit_notebook(NOTEBOOK, &json!({"edit_mode": "insert", "new_source": "a"})).is_err()
        );
        assert!(
            edit_notebook(NOTEBOOK, &json!({"edit_mode": "move", "cell_id": "intro"})).is_err()
        );
        assert!(
            edit_notebook(
                NOTEBOOK,
                &json!({"cell_id": "calc", "new_source": "print(1 + 2)"})
            )
            .is_err()
        );
    }

    #[test]
    fn 空のノートブックにセルを足せる() {
        let empty = "{\n \"cells\": [],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 4\n}\n";
        let inserted = edit_notebook(
            empty,
            &json!({"edit_mode": "insert", "new_source": "a", "cell_type": "markdown"}),
        )
        .unwrap();
        let notebook: Value = serde_json::from_str(&inserted.after).unwrap();
        assert_eq!(notebook["cells"][0]["source"], json!(["a"]));
        assert!(
            inserted.after.ends_with(
                "\n ],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 4\n}\n"
            ),
            "{}",
            inserted.after
        );
    }

    #[test]
    fn 最後のセルと_ただ_1_つのセルも消せ_ほかの所は元の字のまま() {
        let tail = "\n ],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 4\n}\n";
        let notebook = |cells: &str| format!("{{\n \"cells\": [\n{cells}{tail}");
        let cell = |id: &str| {
            format!(
                "  {{\n   \"cell_type\": \"markdown\",\n   \"id\": \"{id}\",\n   \"metadata\": {{}},\n   \"source\": [\n    \"{id}\"\n   ]\n  }}"
            )
        };
        let cells_of = |text: &str| -> Vec<String> {
            serde_json::from_str::<Value>(text).unwrap()["cells"]
                .as_array()
                .unwrap()
                .iter()
                .map(|cell| cell["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let three = notebook(&format!("{},\n{},\n{}", cell("a"), cell("b"), cell("c")));
        // 最後のセルを消すと、前のセルまでの字はそのまま。
        let last = edit_notebook(&three, &json!({"edit_mode": "delete", "cell_id": "c"})).unwrap();
        assert_eq!(cells_of(&last.after), vec!["a", "b"]);
        assert_eq!(
            last.after,
            notebook(&format!("{},\n{}", cell("a"), cell("b")))
        );
        // 真ん中のセルを消す。
        let middle =
            edit_notebook(&three, &json!({"edit_mode": "delete", "cell_id": "b"})).unwrap();
        assert_eq!(
            middle.after,
            notebook(&format!("{},\n{}", cell("a"), cell("c")))
        );
        // ただ 1 つのセルを消すと、空の並びになる（ほかの所はそのまま）。
        let one = notebook(&cell("a"));
        let only = edit_notebook(&one, &json!({"edit_mode": "delete", "cell_id": "a"})).unwrap();
        assert!(cells_of(&only.after).is_empty());
        assert_eq!(
            only.after,
            "{\n \"cells\": [],\n \"metadata\": {},\n \"nbformat\": 4,\n \"nbformat_minor\": 4\n}\n"
        );
    }
}
