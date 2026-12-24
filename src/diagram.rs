//! エディタの Markdown のプレビューの mermaid の図（tanacode の `MarkdownPreview` の `renderMermaid` に当たる）。
//!
//! - 描くのは、内蔵ブラウザ（CEF）のアプリの中だけで開くページです。図ごとに 1 つ、見えない所にページを開き、
//!   同梱の `mermaid.min.js`（`assets/vendor/mermaid/`）で描いて PNG にし、自分の番号の URL へ送り返させます
//!   （`assets/diagram/render.js`）。受け取ったらページを閉じます。ネットには出ません（`local_page` の決まり）。
//! - CSP でインラインのスクリプトと eval が止まるので、ページのスクリプトはどれも外のファイルから始め、
//!   `securityLevel` は `'strict'` にします（`'sandbox'` は図を `data:` の iframe に入れるので使わない）。
//! - 色は tanacode と同じく mermaid の `base` テーマに、アプリの色（地・枠・字・線）を渡します（アプリは暗い色だけ）。
//! - 描いた絵は図の文ごとに覚え、打つたびに描き直しません（`MAX_DIAGRAMS` を超えたら、長く出していない物から捨てる）。
//!   打っている途中の文は描かず、変わらなくなってから `SETTLE_SECS` 待って描きます。一度に描くのは `MAX_RUNNING` まで。
//! - 描けるまではコードのまま出し、描けなければコードの下にわけを出します（tanacode と同じ）。わけはアプリが決めた
//!   種類（[`DiagramError`]）を言語ごとの文言にし、mermaid の原文だけはそのまま添えます。
//! - 一時的な失敗（時間切れ・ページが閉じた・準備がまだ）は、`RETRY_AFTER_SECS` 過ぎたあと次に出したときに、
//!   `MAX_ATTEMPTS` 回まで描き直します。図の文が変われば、別の図として描きます。
//! - 描くのを進めるのは [`Diagrams::pump`] で、エディタが毎フレーム呼びます（プレビューを出していなくても。
//!   描き終えたページを閉じ、終わらないページを片付けるため）。

use crate::local_page::{LocalFile, LocalPage, PageError, PageId, PostSink};
use crate::markdown::DiagramView;
use crate::pdf_view::PageBackend;
use crate::theme;
use eframe::egui::{self, Color32, Vec2};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;

/// 同梱の mermaid（12.3.0。版を上げるときは `scripts/mermaid_notices.py` で許諾の文も作り直す）。
static MERMAID_JS: LazyLock<Arc<[u8]>> =
    LazyLock::new(|| Arc::from(&include_bytes!("../assets/vendor/mermaid/mermaid.min.js")[..]));
/// 図を描くページと、その手順のスクリプト。
const INDEX_HTML: &[u8] = include_bytes!("../assets/diagram/index.html");
const RENDER_JS: &[u8] = include_bytes!("../assets/diagram/render.js");

/// 覚えておく図の数の上限。
const MAX_DIAGRAMS: usize = 64;
/// 一度に描く図の数の上限（図ごとにページを開くので、開きすぎない）。
const MAX_RUNNING: usize = 2;
/// 文が変わらなくなってから描き始めるまでの秒数（打っている途中の文を描かない）。
const SETTLE_SECS: f64 = 0.3;
/// これより長く出していない、描く前の図は、待ちの列から外す（打っている途中の文など）。
const STALE_SECS: f64 = 2.0;
/// 描き終わるのを待つ上限（秒）。過ぎたらページを閉じて、描けなかったとします。
const RENDER_TIMEOUT_SECS: f64 = 20.0;
/// 一時的な失敗のあと、描き直すまで待つ秒数と、描く回数の上限（初めの 1 回を含む）。
const RETRY_AFTER_SECS: f64 = 10.0;
const MAX_ATTEMPTS: u32 = 3;
/// 待ちの間、描き直して様子を見る間隔。
const PUMP_INTERVAL: Duration = Duration::from_millis(100);
/// 描く倍率（Retina でくっきり見えるよう 2 倍）と、絵の長い辺の上限（画素）。
const RENDER_SCALE: f32 = 2.0;
const MAX_SIDE: u32 = 4096;
/// ページが返す絵（PNG の data URL）の大きさの上限（バイト）。超えたら描けなかったとします。
const MAX_RESULT_BYTES: usize = 32 * 1024 * 1024;
/// 描けなかったわけ（mermaid の原文）の長さの上限（字）。
const MAX_REASON_CHARS: usize = 500;
/// 図の字体（mermaid に渡す CSS の字体の並び。Mac の字体）。
const FONT_FAMILY: &str = "-apple-system, 'Hiragino Sans', sans-serif";
/// ページが絵を返す名前・mermaid の原文を返す名前・絵にできなかったことを返す名前（`render.js` と同じ）。
const RESULT_PATH: &str = "result";
const ERROR_PATH: &str = "error";
const IMAGE_ERROR_PATH: &str = "image-error";
/// PNG の data URL の頭。
const PNG_DATA_URL: &str = "data:image/png;base64,";

/// 画面に出す文言（言語ごとの文言は呼び出す側が渡します）。
pub(crate) struct DiagramTexts {
    /// `{error}` を入れる。
    pub failed: String,
    pub not_ready: String,
    pub timed_out: String,
    pub viewer_closed: String,
    pub too_large: String,
    pub image_failed: String,
    pub unreadable: String,
}

/// 描けなかったわけ。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DiagramError {
    /// mermaid が描けなかった（mermaid の原文。そのまま添える）。
    Render(String),
    /// 内蔵ブラウザの準備がまだ。
    NotReady,
    /// 内蔵ブラウザで開けない（CEF の原文）。
    Failed(String),
    /// 描き終わらなかった。
    TimedOut,
    /// 描いている途中で、ページが無くなった（作れなかった・閉じた）。
    ViewerClosed,
    /// 返った絵が大きすぎる。
    TooLarge,
    /// SVG は描けたが、絵（PNG）にできなかった（ページが `image-error` を返した・PNG でない物を返した）。
    ImageFailed,
    /// 返った絵を読めない（壊れた PNG・符号が解けない）。
    Unreadable,
}

impl DiagramError {
    /// 時間をおけば直るかもしれない失敗か（描き直す）。
    fn is_transient(&self) -> bool {
        matches!(self, Self::TimedOut | Self::ViewerClosed | Self::NotReady)
    }

    /// 画面に出すわけ（言語ごとの文言。原文は添える）。
    fn text(&self, texts: &DiagramTexts) -> String {
        let reason = match self {
            Self::Render(message) | Self::Failed(message) => message.clone(),
            Self::NotReady => texts.not_ready.clone(),
            Self::TimedOut => texts.timed_out.clone(),
            Self::ViewerClosed => texts.viewer_closed.clone(),
            Self::TooLarge => texts.too_large.clone(),
            Self::ImageFailed => texts.image_failed.clone(),
            Self::Unreadable => texts.unreadable.clone(),
        };
        texts.failed.replace("{error}", &reason)
    }
}

/// 1 つの図の様子。
enum State {
    /// 描くのを待っている（`since` から文が変わっていない）。
    Queued { since: f64 },
    /// 描いている（ページと、始めた時刻と、この回の番号）。
    Running {
        page: PageId,
        started: f64,
        job: u64,
    },
    /// 描いた絵（テクスチャにするのは、初めて出すとき）。
    Ready {
        image: Option<egui::ColorImage>,
        texture: Option<egui::TextureHandle>,
        size: Vec2,
    },
    /// 描けなかった（わけと、失敗にした時刻）。
    Failed { error: DiagramError, at: f64 },
}

struct Entry {
    state: State,
    /// 最後に出した時刻（画面の時計の秒）。
    seen: f64,
    /// 描き始めた回数（一時的な失敗のやり直しを `MAX_ATTEMPTS` までにする）。
    attempts: u32,
}

impl Entry {
    fn fail(&mut self, error: DiagramError, now: f64) {
        self.state = State::Failed { error, at: now };
    }
}

/// 裏で描いた結果（この回の番号と、絵かわけ）。
type Rendered = (u64, Result<egui::ColorImage, DiagramError>);

/// エディタの Markdown のプレビューの図（図の文ごと）。
pub(crate) struct Diagrams {
    entries: HashMap<String, Entry>,
    next_job: u64,
    sender: mpsc::Sender<Rendered>,
    receiver: mpsc::Receiver<Rendered>,
    backend: PageBackend,
}

impl Default for Diagrams {
    fn default() -> Self {
        Self::new(crate::pdf_view::CEF_BACKEND)
    }
}

impl Drop for Diagrams {
    fn drop(&mut self) {
        for entry in self.entries.values() {
            if let State::Running { page, .. } = entry.state {
                (self.backend.close)(page);
            }
        }
    }
}

impl Diagrams {
    pub(crate) fn new(backend: PageBackend) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            entries: HashMap::new(),
            next_job: 1,
            sender,
            receiver,
            backend,
        }
    }

    /// この図を出したことにします（初めての図は描く列に入れ、一時的な失敗は、間をおいて列へ戻す）。
    fn touch(&mut self, source: &str, now: f64) -> &mut Entry {
        self.receive(now);
        let entry = self.entries.entry(source.to_owned()).or_insert(Entry {
            state: State::Queued { since: now },
            seen: now,
            attempts: 0,
        });
        entry.seen = now;
        // 一時的な失敗は、少し待ってから、回数の上限まで描き直す（次に出したときに列へ戻す）。
        if let State::Failed { error, at } = &entry.state
            && error.is_transient()
            && now - at >= RETRY_AFTER_SECS
            && entry.attempts < MAX_ATTEMPTS
        {
            entry.state = State::Queued { since: now };
        }
        entry
    }

    /// スマホに送る図の絵（PNG）。まだなら `None`、描けなければわけを返します。
    pub(crate) fn png(
        &mut self,
        source: &str,
        now: f64,
        texts: &DiagramTexts,
    ) -> Option<Result<Vec<u8>, String>> {
        match &self.touch(source, now).state {
            State::Ready { image, .. } => {
                let image = image.as_ref()?;
                let [width, height] = image.resolution();
                let pixels: Vec<u8> = image
                    .pixels()
                    .iter()
                    .flat_map(|pixel| pixel.to_srgba_unmultiplied())
                    .collect();
                let mut png = std::io::Cursor::new(Vec::new());
                let written = image::RgbaImage::from_raw(width as u32, height as u32, pixels)
                    .is_some_and(|image| image.write_to(&mut png, image::ImageFormat::Png).is_ok());
                Some(if written {
                    Ok(png.into_inner())
                } else {
                    Err(DiagramError::ImageFailed.text(texts))
                })
            }
            State::Failed { error, .. } => Some(Err(error.text(texts))),
            State::Queued { .. } | State::Running { .. } => None,
        }
    }

    /// 描く図が無いか。
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// この図の今の様子（初めての図は、描く列に入れる）。`now` は画面の時計の秒。
    pub(crate) fn view(
        &mut self,
        ctx: &egui::Context,
        source: &str,
        now: f64,
        texts: &DiagramTexts,
    ) -> DiagramView {
        let entry = self.touch(source, now);
        match &mut entry.state {
            State::Ready {
                image,
                texture,
                size,
            } => {
                if let Some(image) = image.take() {
                    *texture = Some(ctx.load_texture(
                        "markdown_diagram",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                match texture {
                    Some(texture) => DiagramView::Ready {
                        texture: texture.clone(),
                        size: *size,
                    },
                    None => DiagramView::Pending,
                }
            }
            State::Failed { error, .. } => DiagramView::Failed(error.text(texts)),
            State::Queued { .. } | State::Running { .. } => DiagramView::Pending,
        }
    }

    /// 描くのを進めます（プレビューを描いたあと、毎フレーム呼ぶ）。届いた結果を受け取り、終わらない・ページが
    /// 無くなった物を失敗にし、空きがあれば待っている図を描き始め、覚えすぎた物を捨てます。
    pub(crate) fn pump(&mut self, ctx: &egui::Context, now: f64) {
        self.receive(now);
        let mut running = 0;
        for entry in self.entries.values_mut() {
            let State::Running { page, started, .. } = entry.state else {
                continue;
            };
            if now - started > RENDER_TIMEOUT_SECS {
                (self.backend.close)(page);
                entry.fail(DiagramError::TimedOut, now);
            } else if !(self.backend.is_open)(page) {
                entry.fail(DiagramError::ViewerClosed, now);
            } else {
                running += 1;
            }
        }
        // 出さなくなった、描く前の図（打っている途中の文など）は外す（また出したら、列に入れ直す）。
        self.entries.retain(|_, entry| {
            !matches!(entry.state, State::Queued { .. }) || now - entry.seen <= STALE_SECS
        });
        let mut ready: Vec<(f64, String)> = self
            .entries
            .iter()
            .filter_map(|(source, entry)| match entry.state {
                State::Queued { since } if now - since >= SETTLE_SECS => {
                    Some((since, source.clone()))
                }
                _ => None,
            })
            .collect();
        ready.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, source) in ready.into_iter().take(MAX_RUNNING.saturating_sub(running)) {
            let state = self.start(ctx, &source, now);
            if let Some(entry) = self.entries.get_mut(&source) {
                entry.state = state;
                entry.attempts += 1;
            }
        }
        self.evict();
        let waiting = self
            .entries
            .values()
            .any(|entry| matches!(entry.state, State::Queued { .. } | State::Running { .. }));
        if waiting {
            ctx.request_repaint_after(PUMP_INTERVAL);
        }
    }

    /// 1 つの図を描き始めます（ページを開く）。
    fn start(&mut self, ctx: &egui::Context, source: &str, now: f64) -> State {
        let job = self.next_job;
        self.next_job += 1;
        let page = LocalPage {
            entry: "index.html".to_owned(),
            files: vec![
                file("index.html", "text/html", Arc::from(INDEX_HTML)),
                file("render.js", "text/javascript", Arc::from(RENDER_JS)),
                file("mermaid.min.js", "text/javascript", MERMAID_JS.clone()),
                file(
                    "job.json",
                    "application/json",
                    Arc::from(job_json(source).into_bytes()),
                ),
            ],
            // 図のページからは保存しない。
            allow_save: false,
            on_post: Some(sink(job, self.sender.clone(), ctx.clone())),
        };
        match (self.backend.open)(page) {
            Ok(page) => State::Running {
                page,
                started: now,
                job,
            },
            Err(PageError::NotReady) => State::Failed {
                error: DiagramError::NotReady,
                at: now,
            },
            Err(PageError::Failed(message)) => State::Failed {
                error: DiagramError::Failed(message),
                at: now,
            },
        }
    }

    /// 届いた結果を受け取り、描いた回のページを閉じます（今の回でない結果は捨てる）。
    fn receive(&mut self, now: f64) {
        while let Ok((job, result)) = self.receiver.try_recv() {
            let Some(entry) = self.entries.values_mut().find(
                |entry| matches!(entry.state, State::Running { job: running, .. } if running == job),
            ) else {
                continue;
            };
            if let State::Running { page, .. } = entry.state {
                (self.backend.close)(page);
            }
            entry.state = match result {
                Ok(image) => {
                    let [width, height] = image.resolution();
                    let size = Vec2::new(width as f32, height as f32) / RENDER_SCALE;
                    State::Ready {
                        image: Some(image),
                        texture: None,
                        size,
                    }
                }
                Err(error) => State::Failed { error, at: now },
            };
        }
    }

    /// 覚えすぎたら、描いている物を除いて、長く出していない物から捨てます。
    fn evict(&mut self) {
        while self.entries.len() > MAX_DIAGRAMS {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| !matches!(entry.state, State::Running { .. }))
                .min_by(|a, b| a.1.seen.total_cmp(&b.1.seen))
                .map(|(source, _)| source.clone());
            let Some(oldest) = oldest else {
                return;
            };
            self.entries.remove(&oldest);
        }
    }

    /// 裏で読んでいる結果が届くまで待ちます（テスト。止まり続けないよう上限を付けるが、ふつうはすぐ届く）。
    #[cfg(test)]
    fn wait_result(&mut self, now: f64) {
        let rendered = self
            .receiver
            .recv_timeout(tests::RESULT_WAIT)
            .expect("描いた結果が届きません");
        self.sender.send(rendered).unwrap();
        self.receive(now);
    }
}

fn file(path: &str, mime: &'static str, bytes: Arc<[u8]>) -> LocalFile {
    LocalFile {
        path: path.to_owned(),
        mime,
        bytes,
    }
}

/// CSS の色（`#rrggbb`）。
fn css(color: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

/// ページに渡す図の文と、色・字体・倍率。
fn job_json(source: &str) -> String {
    serde_json::json!({
        "source": source,
        "fontFamily": FONT_FAMILY,
        "scale": RENDER_SCALE,
        "maxSide": MAX_SIDE,
        // tanacode と同じ組み合わせ（地・枠・字・線）。
        "themeVariables": {
            "background": css(theme::BG_SURFACE),
            "primaryColor": css(theme::BG_SURFACE),
            "primaryBorderColor": css(theme::BORDER_STRONG),
            "primaryTextColor": css(theme::TEXT_PRIMARY),
            "textColor": css(theme::TEXT_PRIMARY),
            "lineColor": css(theme::TEXT_SECONDARY),
            "secondaryColor": css(theme::BG_HOVER),
            "tertiaryColor": css(theme::BG_PANEL),
        },
    })
    .to_string()
}

/// ページが送った絵かわけを受ける口。PNG を読むのは別のスレッドで行います（CEF の IO のスレッドを止めない）。
fn sink(job: u64, sender: mpsc::Sender<Rendered>, ctx: egui::Context) -> PostSink {
    Arc::new(move |path: &str, body: Vec<u8>| {
        let result = match path {
            RESULT_PATH => None,
            ERROR_PATH => Some(Err(DiagramError::Render(reason(&body)))),
            IMAGE_ERROR_PATH => Some(Err(DiagramError::ImageFailed)),
            // ほかの名前への送り物は受けない。
            _ => return,
        };
        let sender = sender.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = result.unwrap_or_else(|| decode(&body));
            let _ = sender.send((job, result));
            ctx.request_repaint();
        });
    })
}

/// 描けなかったわけ（長すぎれば切る）。
fn reason(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .chars()
        .take(MAX_REASON_CHARS)
        .collect()
}

/// ページが返した PNG の data URL を、絵にします。
fn decode(body: &[u8]) -> Result<egui::ColorImage, DiagramError> {
    use base64::Engine as _;
    if body.len() > MAX_RESULT_BYTES {
        return Err(DiagramError::TooLarge);
    }
    let Some(encoded) = body.strip_prefix(PNG_DATA_URL.as_bytes()) else {
        return Err(DiagramError::ImageFailed);
    };
    let png = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| DiagramError::Unreadable)?;
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .map_err(|_| DiagramError::Unreadable)?;
    if image.width() > MAX_SIDE || image.height() > MAX_SIDE {
        return Err(DiagramError::TooLarge);
    }
    let rgba = image.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// テストで、裏のスレッドの結果を待つ上限（止まり続けないため。ふつうはすぐ届くので、長さで落ちることはない）。
    pub(super) const RESULT_WAIT: Duration = Duration::from_secs(30);

    #[derive(Default)]
    struct Calls {
        /// 開いたページ（番号と、渡した中身）。
        opened: Vec<(PageId, LocalPage)>,
        closed: Vec<PageId>,
        /// 開いているとみなさないページ（作れなかった・閉じた）。
        gone: Vec<PageId>,
    }

    thread_local! {
        static CALLS: RefCell<Calls> = RefCell::default();
    }

    const FAKE: PageBackend = PageBackend {
        open: |page| {
            Ok(CALLS.with(|calls| {
                let mut calls = calls.borrow_mut();
                let id = crate::local_page::tests::page_id(calls.opened.len() as u64 + 1);
                calls.opened.push((id, page));
                id
            }))
        },
        close: |page| CALLS.with(|calls| calls.borrow_mut().closed.push(page)),
        place: |_, _| {},
        has_view: |_| false,
        is_open: |page| CALLS.with(|calls| !calls.borrow().gone.contains(&page)),
    };

    fn reset() {
        CALLS.with(|calls| *calls.borrow_mut() = Calls::default());
    }

    fn opened() -> usize {
        CALLS.with(|calls| calls.borrow().opened.len())
    }

    fn closed() -> Vec<PageId> {
        CALLS.with(|calls| calls.borrow().closed.clone())
    }

    /// `index` 番目に開いたページが、`path` へ `body` を送る。
    fn post(index: usize, path: &str, body: Vec<u8>) {
        let sink = CALLS.with(|calls| calls.borrow().opened[index].1.on_post.clone().unwrap());
        sink(path, body);
    }

    fn texts() -> DiagramTexts {
        DiagramTexts {
            failed: "failed: {error}".into(),
            not_ready: "not ready".into(),
            timed_out: "timed out".into(),
            viewer_closed: "closed".into(),
            too_large: "too large".into(),
            image_failed: "no image".into(),
            unreadable: "unreadable".into(),
        }
    }

    fn png_data_url(width: u32, height: u32) -> Vec<u8> {
        use base64::Engine as _;
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(width, height))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        format!(
            "{PNG_DATA_URL}{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        )
        .into_bytes()
    }

    fn is_pending(view: &DiagramView) -> bool {
        matches!(view, DiagramView::Pending)
    }

    #[test]
    fn 図は文が落ち着いてから描き始め_描いた絵を返したらページを閉じて覚える() {
        reset();
        let ctx = egui::Context::default();
        let mut diagrams = Diagrams::new(FAKE);
        let source = "graph TD; A-->B";
        assert!(is_pending(&diagrams.view(&ctx, source, 10.0, &texts())));
        // 落ち着くまでは描かない
        diagrams.pump(&ctx, 10.1);
        assert_eq!(opened(), 0);
        diagrams.view(&ctx, source, 10.4, &texts());
        diagrams.pump(&ctx, 10.4);
        assert_eq!(opened(), 1);
        // ページには、外のファイルから始める HTML・手順・mermaid・図の文を渡し、保存はさせない
        CALLS.with(|calls| {
            let page = &calls.borrow().opened[0].1;
            let names: Vec<&str> = page.files.iter().map(|file| file.path.as_str()).collect();
            assert_eq!(
                names,
                ["index.html", "render.js", "mermaid.min.js", "job.json"]
            );
            assert!(!page.allow_save);
            let job: serde_json::Value = serde_json::from_slice(&page.files[3].bytes).unwrap();
            assert_eq!(job["source"], source);
            assert_eq!(job["themeVariables"]["textColor"], css(theme::TEXT_PRIMARY));
            let html = String::from_utf8_lossy(&page.files[0].bytes);
            assert!(html.contains(r#"<script src="mermaid.min.js"></script>"#));
            assert!(!html.contains("<script>"));
        });
        post(0, RESULT_PATH, png_data_url(40, 20));
        diagrams.wait_result(10.5);
        let page = CALLS.with(|calls| calls.borrow().opened[0].0);
        assert_eq!(closed(), vec![page]);
        let DiagramView::Ready { size, .. } = diagrams.view(&ctx, source, 11.0, &texts()) else {
            panic!("描けていません");
        };
        assert_eq!(size, Vec2::new(20.0, 10.0));
        // 同じ文は描き直さない
        diagrams.pump(&ctx, 12.0);
        assert_eq!(opened(), 1);
    }

    #[test]
    fn 打っている途中の文は描かず_一度に描くのは上限まで() {
        reset();
        let ctx = egui::Context::default();
        let mut diagrams = Diagrams::new(FAKE);
        // 打っている途中の文（すぐに変わって、出さなくなる）
        diagrams.view(&ctx, "graph T", 0.0, &texts());
        for (index, source) in ["graph A", "graph B", "graph C"].iter().enumerate() {
            diagrams.view(&ctx, source, 5.0 + index as f64 * 0.01, &texts());
        }
        diagrams.pump(&ctx, 5.5);
        assert_eq!(opened(), MAX_RUNNING);
        // 出さなくなった途中の文は、列から外れている
        assert!(!diagrams.entries.contains_key("graph T"));
    }

    #[test]
    fn 描けない図はわけを出し_終わらない図と消えたページは待ち続けない() {
        reset();
        let ctx = egui::Context::default();
        let mut diagrams = Diagrams::new(FAKE);
        for source in ["bad", "slow"] {
            diagrams.view(&ctx, source, 0.0, &texts());
        }
        diagrams.pump(&ctx, 1.0);
        assert_eq!(opened(), 2);
        let first = CALLS.with(|calls| {
            let calls = calls.borrow();
            let source = |index: usize| {
                let job: serde_json::Value =
                    serde_json::from_slice(&calls.opened[index].1.files[3].bytes).unwrap();
                job["source"].as_str().unwrap().to_owned()
            };
            source(0)
        });
        let (bad, slow) = if first == "bad" { (0, 1) } else { (1, 0) };
        post(bad, ERROR_PATH, b"Parse error on line 1".to_vec());
        diagrams.wait_result(1.2);
        let DiagramView::Failed(reason) = diagrams.view(&ctx, "bad", 1.5, &texts()) else {
            panic!("失敗になっていません");
        };
        assert_eq!(reason, "failed: Parse error on line 1");
        // 終わらない図は、上限を過ぎたらページを閉じて失敗にする
        diagrams.view(&ctx, "slow", 30.0, &texts());
        diagrams.pump(&ctx, 1.0 + RENDER_TIMEOUT_SECS + 1.0);
        let slow_page = CALLS.with(|calls| calls.borrow().opened[slow].0);
        assert!(closed().contains(&slow_page));
        assert!(matches!(
            diagrams.view(&ctx, "slow", 30.0, &texts()),
            DiagramView::Failed(reason) if reason == "failed: timed out"
        ));
        // 描いている途中にページが無くなった
        diagrams.view(&ctx, "gone", 40.0, &texts());
        diagrams.pump(&ctx, 41.0);
        let gone = CALLS.with(|calls| calls.borrow().opened.last().unwrap().0);
        CALLS.with(|calls| calls.borrow_mut().gone.push(gone));
        diagrams.pump(&ctx, 41.1);
        assert!(matches!(
            diagrams.view(&ctx, "gone", 41.2, &texts()),
            DiagramView::Failed(reason) if reason == "failed: closed"
        ));
    }

    #[test]
    fn 内蔵ブラウザの準備がまだならわけを出し_遅れて届いた古い回の結果は捨てる() {
        reset();
        let ctx = egui::Context::default();
        let not_ready = PageBackend {
            open: |_| Err(PageError::NotReady),
            ..FAKE
        };
        let mut diagrams = Diagrams::new(not_ready);
        diagrams.view(&ctx, "graph", 0.0, &texts());
        diagrams.pump(&ctx, 1.0);
        assert!(matches!(
            diagrams.view(&ctx, "graph", 1.0, &texts()),
            DiagramView::Failed(reason) if reason == "failed: not ready"
        ));
        // どの回にも当たらない結果は捨てる
        let mut diagrams = Diagrams::new(FAKE);
        diagrams
            .sender
            .send((99, Err(DiagramError::TimedOut)))
            .unwrap();
        diagrams.view(&ctx, "graph", 0.0, &texts());
        assert!(is_pending(&diagrams.view(&ctx, "graph", 0.1, &texts())));
    }

    #[test]
    fn 一時的な失敗は間をおいて上限の回数まで描き直し_mermaid_の失敗は描き直さない() {
        reset();
        let ctx = egui::Context::default();
        let mut diagrams = Diagrams::new(FAKE);
        let mut now = 0.0;
        diagrams.view(&ctx, "slow", now, &texts());
        for attempt in 1..=MAX_ATTEMPTS {
            now += 1.0;
            diagrams.pump(&ctx, now);
            assert_eq!(opened(), attempt as usize);
            // 時間切れにする
            now += RENDER_TIMEOUT_SECS + 1.0;
            diagrams.pump(&ctx, now);
            assert!(matches!(
                diagrams.view(&ctx, "slow", now, &texts()),
                DiagramView::Failed(_)
            ));
            // 間をおく前は、出しても描き直さない
            now += RETRY_AFTER_SECS / 2.0;
            diagrams.view(&ctx, "slow", now, &texts());
            diagrams.pump(&ctx, now + 1.0);
            assert_eq!(opened(), attempt as usize);
            // 間をおいたあとに出すと、列へ戻す（上限の回数までだけ）
            now += RETRY_AFTER_SECS;
            let view = diagrams.view(&ctx, "slow", now, &texts());
            assert_eq!(is_pending(&view), attempt < MAX_ATTEMPTS);
        }
        now += 1.0;
        diagrams.pump(&ctx, now);
        assert_eq!(opened(), MAX_ATTEMPTS as usize);
        // mermaid が描けなかった物は、間をおいても描き直さない（文が変われば別の図）
        diagrams.view(&ctx, "bad", now, &texts());
        now += 1.0;
        diagrams.pump(&ctx, now);
        let index = opened() - 1;
        post(index, ERROR_PATH, b"Parse error".to_vec());
        diagrams.wait_result(now);
        now += RETRY_AFTER_SECS * 2.0;
        assert!(matches!(
            diagrams.view(&ctx, "bad", now, &texts()),
            DiagramView::Failed(_)
        ));
        diagrams.pump(&ctx, now + 1.0);
        assert_eq!(opened(), index + 1);
    }

    #[test]
    fn プレビューを出していなくても_描き終えたページを閉じ_終わらないページを片付ける() {
        reset();
        let ctx = egui::Context::default();
        let mut diagrams = Diagrams::new(FAKE);
        for source in ["a", "b"] {
            diagrams.view(&ctx, source, 0.0, &texts());
        }
        diagrams.pump(&ctx, 1.0);
        assert_eq!(opened(), 2);
        // ここから先は view（プレビュー）を呼ばず、pump（エディタの毎フレーム）だけ
        post(0, RESULT_PATH, png_data_url(2, 2));
        let first = CALLS.with(|calls| calls.borrow().opened[0].0);
        let second = CALLS.with(|calls| calls.borrow().opened[1].0);
        let rendered = diagrams
            .receiver
            .recv_timeout(RESULT_WAIT)
            .expect("描いた結果が届きません");
        diagrams.sender.send(rendered).unwrap();
        diagrams.pump(&ctx, 2.0);
        assert_eq!(closed(), vec![first]);
        diagrams.pump(&ctx, 2.0 + RENDER_TIMEOUT_SECS);
        assert_eq!(closed(), vec![first, second]);
    }

    #[test]
    fn アプリが決めたわけは種類ごとの文言にし_mermaid_の原文だけそのまま添える() {
        let texts = texts();
        let cases = [
            (DiagramError::NotReady, "failed: not ready"),
            (DiagramError::TimedOut, "failed: timed out"),
            (DiagramError::ViewerClosed, "failed: closed"),
            (DiagramError::TooLarge, "failed: too large"),
            (DiagramError::ImageFailed, "failed: no image"),
            (DiagramError::Unreadable, "failed: unreadable"),
            (
                DiagramError::Render("Parse error".into()),
                "failed: Parse error",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.text(&texts), text);
        }
        // ページが絵にできなかったと返した
        let (sender, receiver) = mpsc::channel();
        sink(7, sender, egui::Context::default())(IMAGE_ERROR_PATH, Vec::new());
        assert_eq!(
            receiver.recv_timeout(RESULT_WAIT).unwrap(),
            (7, Err(DiagramError::ImageFailed))
        );
    }

    #[test]
    fn 返った絵は_png_の_data_url_で上限の大きさまでだけ読む() {
        assert_eq!(decode(&png_data_url(3, 2)).unwrap().resolution(), [3, 2]);
        assert_eq!(
            decode(b"data:image/svg+xml;base64,AAAA").err(),
            Some(DiagramError::ImageFailed)
        );
        assert_eq!(
            decode(b"data:image/png;base64,!!!").err(),
            Some(DiagramError::Unreadable)
        );
        assert_eq!(
            decode(&png_data_url(MAX_SIDE + 1, 1)).err(),
            Some(DiagramError::TooLarge)
        );
        assert_eq!(
            reason(&vec![b'a'; MAX_REASON_CHARS * 2]).len(),
            MAX_REASON_CHARS
        );
    }

    #[test]
    fn 覚えすぎたら長く出していない物から捨てる() {
        reset();
        let ctx = egui::Context::default();
        let mut diagrams = Diagrams::new(FAKE);
        for index in 0..=MAX_DIAGRAMS {
            let source = format!("graph {index}");
            diagrams.entries.insert(
                source,
                Entry {
                    state: State::Failed {
                        error: DiagramError::TimedOut,
                        at: index as f64,
                    },
                    seen: index as f64,
                    attempts: MAX_ATTEMPTS,
                },
            );
        }
        diagrams.pump(&ctx, 100.0);
        assert_eq!(diagrams.entries.len(), MAX_DIAGRAMS);
        assert!(!diagrams.entries.contains_key("graph 0"));
    }
}
