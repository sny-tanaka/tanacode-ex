//! エディタのタブで画像（PNG・JPEG・GIF・WebP・BMP・ICO）を見せます。
//!
//! デコードは裏のスレッドで行い、終わったらテクスチャにします。テクスチャはタブ（`ImageFile`）と一緒に捨てます。
//! 見せ方は「枠に合わせる（幅と高さの両方に収め、拡大はしない）」と倍率の 2 通りで、⌘ ホイール・⌘＋／⌘−・ボタンで変えます。

use crate::icons::{ButtonStyle, Icon, icon_button};
use crate::status_ui::{EmptyPlace, EmptyState};
use crate::tokens::{self, TextRole};
use crate::{theme, widgets::Segment};
use eframe::egui::{self, Color32, Frame, Margin, Rect, Sense, Ui, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::SystemTime;

/// これより大きいファイルは開きません。
pub(crate) const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
/// 縦か横がこれより大きい画像は開きません（デコードすると何 GB にもなるため）。
pub(crate) const MAX_IMAGE_SIDE: u32 = 10_000;
/// テクスチャの一辺の上限。これを超える画像は縮めて見せます（GPU の上限がもっと小さければそちら）。
const MAX_TEXTURE_SIDE: usize = 8192;
/// 小さく出す絵（届いたファイルのカード）で、ディスクで変わったかを確かめる間隔（秒。描くたびには見ない）。
pub(crate) const THUMBNAIL_RECHECK_SECS: f64 = 3.0;
/// 小さく出す絵を同時にデコードする数の上限（画像の多い会話で、全部が一度に走らないように。残りは順に待つ）。
const MAX_THUMBNAIL_DECODES: usize = 2;
/// 小さく出す絵が順番を待っているとき、描き直して空きを見る間隔（秒）。
const THUMBNAIL_QUEUE_RETRY_SECS: f32 = 0.1;
/// 小さく出す絵の、いま走っているデコードの数（すべてのカードで分け合う）。
static THUMBNAIL_DECODES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 小さく出す絵のデコードの枠を 1 つ取ります（空きが無ければ `None`）。落としたら返します。
struct DecodeSlot;

impl DecodeSlot {
    fn take() -> Option<Self> {
        // `then_some(Self)` だと、取れなかったときも枠を作って落とし、返していない枠を返してしまう（数が負に回る）。
        if try_take(&THUMBNAIL_DECODES, MAX_THUMBNAIL_DECODES) {
            Some(Self)
        } else {
            None
        }
    }
}

/// `running` が `max` 未満なら 1 つ増やして真を返します（枠を取る）。
fn try_take(running: &std::sync::atomic::AtomicUsize, max: usize) -> bool {
    use std::sync::atomic::Ordering;
    running
        .try_update(Ordering::AcqRel, Ordering::Acquire, |now| {
            (now < max).then_some(now + 1)
        })
        .is_ok()
}

impl Drop for DecodeSlot {
    fn drop(&mut self) {
        THUMBNAIL_DECODES.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// これより画素の多い画像は、広げるのを同時に 1 枚だけにします（4096×4096。RGBA で約 64 MB）。
const BIG_DECODE_PIXELS: u64 = 4096 * 4096;
/// 大きな画像を広げる順番（`big_decode_turn`）。
static BIG_DECODE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 画素が `pixels` の画像を広げる順番を待って取ります（大きくなければ待たずに `None`）。裏の糸で呼びます。
fn big_decode_turn(pixels: u64) -> Option<std::sync::MutexGuard<'static, ()>> {
    (pixels > BIG_DECODE_PIXELS).then(|| {
        BIG_DECODE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    })
}

/// 倍率の下限と上限。
const MIN_SCALE: f32 = 0.05;
const MAX_SCALE: f32 = 8.0;
/// ＋／− で移る倍率。
const SCALE_STEPS: [f32; 13] = [
    0.05, 0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0,
];
/// 画像のまわりの余白。
const PAD: f32 = tokens::SP_16;
/// 市松模様の 1 マス（ポイント）。
const CHECKER_CELL: f32 = 8.0;
/// 下の帯（大きさ・倍率）の高さ。
const INFO_HEIGHT: f32 = 24.0;

/// 画面に出す文言（言語ごとの文言は呼び出す側が渡します）。
pub(crate) struct ImageTexts {
    pub fit: String,
    pub actual: String,
    pub zoom_in: String,
    pub zoom_out: String,
    pub loading: String,
    /// 開かない・読めないときの見出し。
    pub too_large: String,
    pub invalid: String,
    /// 読んでいる途中で止まったときの理由。
    pub crashed: String,
    /// `{size}` と `{max}` を入れる。
    pub too_large_bytes: String,
    /// `{width}`・`{height}`・`{max}` を入れる。
    pub too_large_pixels: String,
}

/// 画像とみなす拡張子と、その MIME（Mac の画像のタブと、遠隔操作のスマホの画面で使う一覧。tanacode と同じ）。
/// avif は Mac ではデコードできず「読めない」と出し、スマホ（ブラウザ）では見られる。
pub(crate) const IMAGE_TYPES: [(&str, &str); 8] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("bmp", "image/bmp"),
    ("ico", "image/x-icon"),
];

/// 画像の MIME（拡張子で決めます。画像でなければ `None`）。
pub(crate) fn image_mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    IMAGE_TYPES
        .iter()
        .find(|(known, _)| *known == extension)
        .map(|(_, mime)| *mime)
}

/// 画像として見せるファイルか（拡張子で決めます。中身の形式はデコードのときに中身から見分けます）。
pub(crate) fn is_image(path: &Path) -> bool {
    image_mime(path).is_some()
}

/// 見せる倍率。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Zoom {
    /// タブの幅と高さに収まるように縮める（元より大きくはしない）。
    Fit,
    /// 決めた倍率（1.0 で 1 ピクセルを 1 ポイント）。
    Scale(f32),
}

/// 開かない・読めない理由。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ImageError {
    /// ファイルが大きすぎる（バイト）。
    TooManyBytes(u64),
    /// 縦か横が大きすぎる。
    TooManyPixels { width: u32, height: u32 },
    /// 画像として読めない（読み込みかデコードの失敗の、ライブラリの原文）。
    Unreadable(String),
    /// 読んでいる途中で裏のスレッドが落ちた。
    Crashed,
}

/// 裏のスレッドがデコードした結果。
struct Decoded {
    /// テクスチャにする絵（大きすぎれば縮めたもの）。
    image: egui::ColorImage,
    /// 元の大きさ。
    width: u32,
    height: u32,
}

/// 裏のスレッドから届く結果（読み始めたときの世代を付ける）。
type Loaded = (u64, Result<Decoded, ImageError>);

enum State {
    /// まだ読み始めていない（最初に描くときに裏で読み始める）。
    Waiting,
    Loading,
    Ready {
        texture: egui::TextureHandle,
        width: u32,
        height: u32,
    },
    Failed(ImageError),
}

/// 画像のタブの中身。
pub(crate) struct ImageFile {
    /// 読んだときのディスクの印（大きさと更新時刻）。変わったら読み直します。
    stamp: Option<(u64, SystemTime)>,
    /// ファイルの大きさ（バイト）。
    pub(crate) bytes: u64,
    state: State,
    pub(crate) zoom: Zoom,
    /// 前に描いたときの実際の倍率（「合わせる」のときの倍率を、帯と ＋／− で使う）。
    shown_scale: f32,
    /// 読み直した回数（世代）。古い世代の結果は捨てます。
    pub(crate) generation: u64,
    /// 裏のスレッドが読んでいる最中か。読み直しが重なっても、デコードは一度に 1 つだけ走らせます。
    in_flight: bool,
    /// 裏で読み始めた回数。
    started: u64,
    /// 絵の一辺の上限（画素）。エディタのタブは `MAX_TEXTURE_SIDE`、小さく出す絵（届いたファイルのカード）は
    /// それより小さくして、デコードしたあとすぐ縮める。
    side_limit: usize,
    /// 小さく出す絵か（同時に動くデコードの数を `MAX_THUMBNAIL_DECODES` までにし、残りは順に待たせる）。
    queued: bool,
    /// 小さく出す絵で、最後にディスクを確かめた時刻（画面の時計の秒）。
    last_check: Option<f64>,
    /// 元の縦横（ファイルの頭だけを読んで分かったもの）。読み終わる前に絵の場所を取っておくのに使う。
    source_size: Option<(u32, u32)>,
    /// ファイルの大きさ（`MAX_IMAGE_BYTES`）と縦横（`MAX_IMAGE_SIDE`）の上限で断るか。投稿の画像は断らず
    /// （`open_unlimited`。前から出していた物を出なくしない）、テクスチャの上限までは縮めて出す。
    limits: bool,
    /// ディスクの様子が分かっているか。小さく出す絵と拡大の画像は、最初に描くときに裏のスレッドで確かめる。
    looked: bool,
    /// 裏のスレッドが確かめている最中の、ディスクの様子の受け取り口（変わっていなければ `None` が届く）。
    looking: Option<mpsc::Receiver<Option<Look>>>,
    /// 元の縦横から、絵の一辺の上限を決める（無ければ `side_limit` のまま）。
    fit: Option<Fit>,
    sender: mpsc::Sender<Loaded>,
    receiver: mpsc::Receiver<Loaded>,
}

/// 元の縦横から、絵の一辺の上限を決める関数。
type Fit = Box<dyn Fn((u32, u32)) -> usize>;

/// ディスクのファイルの様子。
struct Look {
    stamp: Option<(u64, SystemTime)>,
    bytes: u64,
    state: State,
    source_size: Option<(u32, u32)>,
}

impl Look {
    /// ディスクを見るので、裏のスレッドで呼びます。
    fn at(path: &Path, limits: bool) -> Self {
        let (stamp, bytes, state) = first_state(path, limits);
        // 名前付きパイプなどは、開くと戻らない。
        if !path.is_file() {
            return Self {
                stamp,
                bytes,
                state: match state {
                    State::Failed(_) => state,
                    _ => State::Failed(ImageError::Unreadable(String::new())),
                },
                source_size: None,
            };
        }
        Self {
            stamp,
            bytes,
            state,
            source_size: source_size(path, bytes, limits),
        }
    }
}

/// 小さく出す絵（届いたファイルのカード）の今の様子。
pub(crate) enum Thumbnail<'a> {
    /// 裏で読んでいる（順番を待っているときも）。元の縦横が分かっていれば添える。
    Loading(Option<(u32, u32)>),
    Ready(&'a egui::TextureHandle),
    /// 読めない（大きすぎる・壊れている・消えた）。
    Failed,
}

fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// 元の縦横（ファイルの頭だけを読む）。大きすぎるファイル（`limits` のとき）・読めないファイルは `None`。
fn source_size(path: &Path, bytes: u64, limits: bool) -> Option<(u32, u32)> {
    (!limits || bytes <= MAX_IMAGE_BYTES)
        .then(|| image::image_dimensions(path).ok())
        .flatten()
}

/// ディスクの印・大きさ・始めの状態（`limits` のとき、大きすぎるファイルは読まずに理由を持つ）。
fn first_state(path: &Path, limits: bool) -> (Option<(u64, SystemTime)>, u64, State) {
    let stamp = stamp(path);
    let bytes = stamp.map_or(0, |(len, _)| len);
    let state = match std::fs::metadata(path) {
        Err(error) => State::Failed(ImageError::Unreadable(error.to_string())),
        Ok(_) if limits && bytes > MAX_IMAGE_BYTES => {
            State::Failed(ImageError::TooManyBytes(bytes))
        }
        Ok(_) => State::Waiting,
    };
    (stamp, bytes, state)
}

impl ImageFile {
    /// 開きます。デコードは描くときに裏で始めます。
    pub(crate) fn open(path: &Path) -> Self {
        let mut file = Self::unlooked(true);
        (file.stamp, file.bytes, file.state) = first_state(path, true);
        file.looked = true;
        file
    }

    /// ファイルの大きさと縦横の上限で断らずに開きます（投稿の画像の拡大のダイアログ。`thumbnail` で描く）。テクスチャの上限を
    /// 超える物は、上限まで縮めて出します。
    pub(crate) fn open_unlimited() -> Self {
        Self::unlooked(false)
    }

    /// まだディスクを見ていない画像。
    fn unlooked(limits: bool) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            stamp: None,
            bytes: 0,
            state: State::Waiting,
            zoom: Zoom::Fit,
            shown_scale: 1.0,
            generation: 0,
            in_flight: false,
            started: 0,
            side_limit: MAX_TEXTURE_SIDE,
            queued: false,
            last_check: None,
            source_size: None,
            limits,
            looked: false,
            looking: None,
            fit: None,
            sender,
            receiver,
        }
    }

    /// 絵の一辺を `side_limit` 画素までに縮めて読む、小さく出す絵として開きます。読み込みの決まり（ファイルと
    /// 縦横の上限・裏のスレッドでのデコード・落ちても止まらない）はエディタのタブと同じで、そのほかに、同時に動く
    /// デコードの数を抑え、ディスクを確かめるのは `THUMBNAIL_RECHECK_SECS` ごとにし、元の縦横を先に読みます。確かめるのも
    /// 裏のスレッドです。
    pub(crate) fn open_limited(side_limit: usize) -> Self {
        let mut file = Self::unlooked(true);
        file.side_limit = side_limit.max(1);
        file.queued = true;
        file
    }

    /// 小さく出す絵として開きます（`open_limited` と同じ。ただしファイルの大きさと縦横の上限では断らない。投稿の
    /// 画像）。絵の一辺の上限は、元の縦横（ファイルの頭から読む）から `fit` が決めます（描く大きさに合わせて縮める。
    /// 縦横が読めなければ `MAX_TEXTURE_SIDE`）。
    pub(crate) fn open_fitted(fit: impl Fn((u32, u32)) -> usize + 'static) -> Self {
        let mut file = Self::open_unlimited();
        file.queued = true;
        file.fit = Some(Box::new(fit));
        file
    }

    /// 裏のスレッドが確かめたディスクの様子を受け取り、変わっていれば読み直します。`THUMBNAIL_RECHECK_SECS` ごとに、次を
    /// 確かめ始めます。
    fn look(&mut self, ctx: &egui::Context, path: &Path, now: f64) {
        if let Some(looking) = &self.looking {
            let found = match looking.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(found) => found,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            self.looking = None;
            let first = !self.looked;
            self.looked = true;
            match found {
                Some(found) => {
                    self.stamp = found.stamp;
                    self.bytes = found.bytes;
                    self.state = found.state;
                    self.source_size = found.source_size;
                    if let (Some(fit), Some(size)) = (&self.fit, self.source_size) {
                        self.side_limit = fit(size).clamp(1, MAX_TEXTURE_SIDE);
                    }
                    self.generation += u64::from(!first);
                }
                None if first => self.state = State::Failed(ImageError::Crashed),
                None => {}
            }
        }
        if self
            .last_check
            .is_some_and(|checked| now - checked < THUMBNAIL_RECHECK_SECS)
        {
            return;
        }
        self.last_check = Some(now);
        let (sender, receiver) = mpsc::channel();
        self.looking = Some(receiver);
        let known = self.looked.then_some(self.stamp);
        let (ctx, path, limits) = (ctx.clone(), path.to_path_buf(), self.limits);
        std::thread::spawn(move || {
            // 変わっていなければ中身は読まず、描き直しも頼まない（描くたびに確かめ続けない）。
            let changed = known != Some(stamp(&path));
            let _ = sender.send(changed.then(|| Look::at(&path, limits)));
            if changed {
                ctx.request_repaint();
            }
        });
    }

    /// 小さく出す絵の今の様子。`now`（画面の時計の秒）が前に確かめてから `THUMBNAIL_RECHECK_SECS` 以上たっていれば、
    /// ディスクで変わったかを裏のスレッドで確かめて読み直し（`look`）、まだなら裏で読み始めます（空きを待つこともある）。
    pub(crate) fn thumbnail(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        now: f64,
    ) -> Thumbnail<'_> {
        self.look(ctx, path, now);
        if !self.looked {
            return Thumbnail::Loading(None);
        }
        self.poll(ctx, path);
        match &self.state {
            State::Waiting | State::Loading => Thumbnail::Loading(self.source_size),
            State::Ready { texture, .. } => Thumbnail::Ready(texture),
            State::Failed(_) => Thumbnail::Failed,
        }
    }

    /// ディスクで変わっていたら読み直します（倍率はそのまま。世代を 1 つ進める）。読み直したら真。
    pub(crate) fn refresh(&mut self, path: &Path) -> bool {
        if stamp(path) == self.stamp {
            return false;
        }
        let (stamp, bytes, state) = first_state(path, self.limits);
        self.stamp = stamp;
        self.bytes = bytes;
        self.state = state;
        self.generation += 1;
        true
    }

    /// 元の大きさ（読み終えたときだけ）。
    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        match &self.state {
            State::Ready { width, height, .. } => Some((*width, *height)),
            _ => None,
        }
    }

    /// 読み終えた絵（試しで、縮めた大きさを確かめる）。
    #[cfg(test)]
    pub(crate) fn texture(&self) -> Option<&egui::TextureHandle> {
        match &self.state {
            State::Ready { texture, .. } => Some(texture),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&ImageError> {
        match &self.state {
            State::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// 届いた結果を受け取り（古い世代は捨てる）、まだなら裏で読み始めます。
    fn poll(&mut self, ctx: &egui::Context, path: &Path) {
        while let Ok((generation, result)) = self.receiver.try_recv() {
            self.in_flight = false;
            if generation != self.generation || !matches!(self.state, State::Loading) {
                continue;
            }
            self.state = match result {
                Ok(decoded) => State::Ready {
                    texture: ctx.load_texture(
                        format!("editor_image:{}", path.display()),
                        decoded.image,
                        egui::TextureOptions {
                            // 拡大したときはピクセルの角を残し、縮めたときはなめらかに。
                            magnification: egui::TextureFilter::Nearest,
                            minification: egui::TextureFilter::Linear,
                            mipmap_mode: Some(egui::TextureFilter::Linear),
                            ..Default::default()
                        },
                    ),
                    width: decoded.width,
                    height: decoded.height,
                },
                Err(error) => State::Failed(error),
            };
        }
        // 前の世代のデコードが走っている間は、新しいのを始めずに待つ（終われば上で捨てて、次の描画で始める）。
        if matches!(self.state, State::Waiting) && !self.in_flight {
            // 小さく出す絵は、デコードの枠が空くまで待つ（空いたかは少しあとに描き直して見る）。
            let slot = if self.queued {
                match DecodeSlot::take() {
                    Some(slot) => Some(slot),
                    None => {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f32(
                            THUMBNAIL_QUEUE_RETRY_SECS,
                        ));
                        return;
                    }
                }
            } else {
                None
            };
            let sender = self.sender.clone();
            let generation = self.generation;
            let ctx = ctx.clone();
            let path: PathBuf = path.to_path_buf();
            let max_side = ctx
                .input(|input| input.max_texture_side)
                .min(self.side_limit);
            let limits = self.limits;
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(|| load(&path, max_side, limits))
                    .unwrap_or(Err(ImageError::Crashed));
                // デコードが終わったら（落ちても）枠を返す。
                drop(slot);
                // タブが先に閉じられていたら、送れなくてもかまわない。
                let _ = sender.send((generation, result));
                ctx.request_repaint();
            });
            self.in_flight = true;
            self.started += 1;
            self.state = State::Loading;
        }
    }

    /// 今の倍率（「合わせる」なら前に描いたときの倍率）。
    fn current_scale(&self) -> f32 {
        match self.zoom {
            Zoom::Fit => self.shown_scale,
            Zoom::Scale(scale) => scale,
        }
    }

    fn zoom_in(&mut self) {
        let now = self.current_scale();
        let next = SCALE_STEPS
            .iter()
            .copied()
            .find(|step| *step > now + 0.001)
            .unwrap_or(MAX_SCALE);
        self.zoom = Zoom::Scale(next);
    }

    fn zoom_out(&mut self) {
        let now = self.current_scale();
        let next = SCALE_STEPS
            .iter()
            .rev()
            .copied()
            .find(|step| *step < now - 0.001)
            .unwrap_or(MIN_SCALE);
        self.zoom = Zoom::Scale(next);
    }
}

/// ファイルを読んでデコードします（裏のスレッドで呼びます）。
fn load(path: &Path, max_texture_side: usize, limits: bool) -> Result<Decoded, ImageError> {
    let bytes = std::fs::read(path).map_err(|error| ImageError::Unreadable(error.to_string()))?;
    if limits && bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(ImageError::TooManyBytes(bytes.len() as u64));
    }
    decode(bytes, max_texture_side, limits)
}

/// 画像をデコードします。GIF は最初の 1 枚です。縦横が大きすぎるものは、デコードする前に断ります。
/// テクスチャの一辺の上限（`max_texture_side`）を超えるものは縮めます（元の大きさは `width`・`height` に残す）。
/// メモリを抑えるため、ファイルの中身はデコードしたらすぐ捨てます。絵の写しは、RGBA8 の画像なら egui の形への 1 回だけ、
/// RGB8 などは `into_rgba8` でもう 1 回、縮めるときは `resize` でもう 1 回増えます。
fn decode(bytes: Vec<u8>, max_texture_side: usize, limits: bool) -> Result<Decoded, ImageError> {
    let unreadable = |error: image::ImageError| ImageError::Unreadable(error.to_string());
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .map_err(|error| ImageError::Unreadable(error.to_string()))?;
    let (width, height) = reader.into_dimensions().map_err(unreadable)?;
    // 大きな画像は、広げる（全部の画素を持つ）のを同時に 1 枚だけにする（使っている image の版には、縮めながら
    // 読む道が無い）。縮め終えて、元の絵を捨てるまで順番を持つ。
    let _turn = big_decode_turn(u64::from(width) * u64::from(height));
    if limits && (width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE) {
        return Err(ImageError::TooManyPixels { width, height });
    }
    let mut image = image::load_from_memory(&bytes).map_err(unreadable)?;
    drop(bytes);
    let max_side = u32::try_from(max_texture_side).unwrap_or(u32::MAX).max(1);
    if width > max_side || height > max_side {
        image = image.resize(max_side, max_side, image::imageops::FilterType::Triangle);
    }
    // RGBA8 の画像ならそのまま中身を受け取る（写さない）。ほかの形は RGBA8 に写す。
    let rgba = image.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(Decoded {
        image: egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
        width,
        height,
    })
}

/// ファイルの大きさ（画像の帯）。1024 で区切り、KB 以上は小数 1 桁、1 KB 未満は B で。
pub(crate) fn file_size_text(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KB.powi(3) {
        format!("{:.1} GB", value / KB.powi(3))
    } else if value >= KB.powi(2) {
        format!("{:.1} MB", value / KB.powi(2))
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// ⌘＋／⌘−を画像の拡大・縮小に使うか。文字を打つ欄にフォーカスがあるときは、アプリ全体の拡大に任せます。
pub(crate) fn takes_zoom(ctx: &egui::Context, file: &ImageFile) -> bool {
    file.size().is_some() && ctx.memory(|memory| memory.focused().is_none())
}

/// ⌘＋／⌘−で拡大・縮小します。
pub(crate) fn shortcuts(ui: &Ui, file: &mut ImageFile) {
    if !takes_zoom(ui.ctx(), file) {
        return;
    }
    use egui::gui_zoom::kb_shortcuts::{ZOOM_IN, ZOOM_IN_SECONDARY, ZOOM_OUT};
    let (zoom_in, zoom_out) = ui.input_mut(|input| {
        let zoom_in =
            input.consume_shortcut(&ZOOM_IN) || input.consume_shortcut(&ZOOM_IN_SECONDARY);
        (zoom_in, input.consume_shortcut(&ZOOM_OUT))
    });
    if zoom_in {
        file.zoom_in();
    }
    if zoom_out {
        file.zoom_out();
    }
}

/// パンくずの右に置く操作（右から左へ並べる帯の中で呼びます）: ＋・−・「合わせる／100%」。
pub(crate) fn controls(ui: &mut Ui, file: &mut ImageFile, texts: &ImageTexts) {
    let ready = file.size().is_some();
    if icon_button(ui, Icon::Add, ButtonStyle::Ghost, &texts.zoom_in, ready).clicked() {
        file.zoom_in();
    }
    if icon_button(ui, Icon::Minus, ButtonStyle::Ghost, &texts.zoom_out, ready).clicked() {
        file.zoom_out();
    }
    ui.add_space(tokens::SP_4);
    ui.add_enabled_ui(ready, |ui| {
        crate::widgets::segmented(
            ui,
            "editor_image_zoom",
            &mut file.zoom,
            &[
                Segment {
                    value: Zoom::Fit,
                    icon: Icon::Fit,
                    label: &texts.fit,
                },
                Segment {
                    value: Zoom::Scale(1.0),
                    icon: Icon::ActualSize,
                    label: &texts.actual,
                },
            ],
            true,
        );
    });
}

/// 下の帯: 「幅 × 高さ · ファイルの大きさ · 倍率」。読み終えたときだけ出します。
pub(crate) fn info_bar(ui: &mut Ui, file: &ImageFile) {
    let Some((width, height)) = file.size() else {
        return;
    };
    let text = format!(
        "{width} × {height} · {} · {}%",
        file_size_text(file.bytes),
        (file.current_scale() * 100.0).round()
    );
    egui::Panel::bottom("editor_image_info")
        .exact_size(INFO_HEIGHT)
        .frame(
            Frame::new()
                .fill(theme::BG_PANEL)
                .inner_margin(Margin::symmetric(tokens::SP_16 as i8, 0)),
        )
        .show(ui, |ui| {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(text)
                            .font(TextRole::MonoSmall.font())
                            .color(theme::TEXT_SECONDARY),
                    )
                    .selectable(false),
                );
            });
        });
}

/// 本文: 読み込み中・開かない理由・画像（透明が分かる市松模様の上）。
pub(crate) fn show(ui: &mut Ui, path: &Path, file: &mut ImageFile, texts: &ImageTexts) {
    file.poll(ui.ctx(), path);
    match &file.state {
        // 1 秒より短い待ちには何も出さない（status_ui::loading の決まり）。
        State::Waiting | State::Loading => crate::status_ui::loading(ui, &texts.loading),
        State::Failed(error) => {
            let reason = match error {
                ImageError::TooManyBytes(bytes) => texts
                    .too_large_bytes
                    .replace("{size}", &file_size_text(*bytes))
                    .replace("{max}", &file_size_text(MAX_IMAGE_BYTES)),
                ImageError::TooManyPixels { width, height } => texts
                    .too_large_pixels
                    .replace("{width}", &width.to_string())
                    .replace("{height}", &height.to_string())
                    .replace("{max}", &MAX_IMAGE_SIDE.to_string()),
                // 詳細はライブラリの原文（英語）のまま出す。
                ImageError::Unreadable(message) => message.clone(),
                ImageError::Crashed => texts.crashed.clone(),
            };
            let state = match error {
                ImageError::Unreadable(_) | ImageError::Crashed => {
                    EmptyState::error(Icon::Image, &texts.invalid, &reason)
                }
                _ => EmptyState::new(Icon::Image, &texts.too_large).body(&reason),
            };
            state.place(EmptyPlace::Center).show(ui);
        }
        State::Ready {
            texture,
            width,
            height,
        } => {
            let natural = Vec2::new(*width as f32, *height as f32);
            let texture = texture.id();
            let mut scale = file.current_scale();
            // 「合わせる」は、スクロールの枠（今の描く場所）の幅と高さの両方に収める。
            let room = ui.available_size() - Vec2::splat(PAD * 2.0);
            egui::ScrollArea::both()
                .id_salt(("editor_image", path))
                .auto_shrink(false)
                .show(ui, |ui| {
                    if file.zoom == Zoom::Fit {
                        scale = fit_scale(natural, room);
                    }
                    let size = natural * scale;
                    let outer = Vec2::new(
                        (size.x + PAD * 2.0).max(ui.available_width()),
                        size.y + PAD * 2.0,
                    );
                    let (rect, response) = ui.allocate_exact_size(outer, Sense::hover());
                    // 幅に余りがあれば真ん中に置く。
                    let image_rect = Rect::from_min_size(
                        egui::pos2(rect.center().x - size.x / 2.0, rect.top() + PAD),
                        size,
                    );
                    if ui.is_rect_visible(image_rect) {
                        paint_checker(ui, image_rect);
                        ui.painter().image(
                            texture,
                            image_rect,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    // ⌘ ホイール（とピンチ）で拡大・縮小する。
                    let delta = ui.input(|input| input.zoom_delta());
                    if response.contains_pointer() && (delta - 1.0).abs() > f32::EPSILON {
                        file.zoom = Zoom::Scale((scale * delta).clamp(MIN_SCALE, MAX_SCALE));
                    }
                });
            file.shown_scale = scale;
        }
    }
}

/// 「合わせる」の倍率: 幅と高さの両方に収まるように縮め、元より大きくはしません。
fn fit_scale(natural: Vec2, room: Vec2) -> f32 {
    let fit = (room.x / natural.x.max(1.0)).min(room.y / natural.y.max(1.0));
    fit.clamp(MIN_SCALE, 1.0)
}

/// 透明が分かる市松模様。2×2 の小さなテクスチャを繰り返して貼ります（マスごとに描くと重いため）。
fn paint_checker(ui: &Ui, rect: Rect) {
    let id = egui::Id::unique("editor_image_checker");
    let ctx = ui.ctx();
    let checker = ctx.data_mut(|data| data.get_temp::<egui::TextureHandle>(id));
    let checker = checker.unwrap_or_else(|| {
        let (light, dark) = (theme::BG_SURFACE, theme::BG_INPUT);
        let image = egui::ColorImage::new([2, 2], vec![light, dark, dark, light]);
        let texture = ctx.load_texture(
            "editor_image_checker",
            image,
            egui::TextureOptions::NEAREST_REPEAT,
        );
        ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    let uv = Rect::from_min_max(
        egui::pos2(0.0, 0.0),
        egui::pos2(
            rect.width() / (CHECKER_CELL * 2.0),
            rect.height() / (CHECKER_CELL * 2.0),
        ),
    );
    ui.painter().image(checker.id(), rect, uv, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 小さく出す絵を、読み終わるまで（読めたか読めないか）描き直します。読めた絵の大きさを返します。
    fn thumbnail_size(
        file: &mut ImageFile,
        ctx: &egui::Context,
        path: &Path,
    ) -> Option<[usize; 2]> {
        thumbnail_size_at(file, ctx, path, 0.0)
    }

    /// `thumbnail_size` と同じですが、画面の時計（`now`。ディスクを確かめる間隔に使う）を決めて描きます。
    fn thumbnail_size_at(
        file: &mut ImageFile,
        ctx: &egui::Context,
        path: &Path,
        now: f64,
    ) -> Option<[usize; 2]> {
        for _ in 0..2000 {
            match file.thumbnail(ctx, path, now) {
                Thumbnail::Ready(texture) => return Some(texture.resolution()),
                Thumbnail::Failed => return None,
                Thumbnail::Loading(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        panic!("読み終わりません");
    }

    #[test]
    fn 小さく出す絵は一辺の上限まで縮め_大きすぎ・壊れた絵は落ちずに読めないとする() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        // テクスチャの上限（8192）を超える辺も、決めた上限（480）まで縮める（比は保つ）
        let wide = dir.path().join("wide.png");
        std::fs::write(&wide, png(9_000, 30)).unwrap();
        let mut file = ImageFile::open_limited(480);
        let size = thumbnail_size(&mut file, &ctx, &wide).unwrap();
        assert_eq!(size[0], 480);
        assert!(size[1] <= 2);
        // 縦横の上限（MAX_IMAGE_SIDE）を超える絵は、デコードせずに読めないとする
        let huge = dir.path().join("huge.png");
        std::fs::write(&huge, png(MAX_IMAGE_SIDE + 1, 1)).unwrap();
        let mut file = ImageFile::open_limited(480);
        assert_eq!(thumbnail_size(&mut file, &ctx, &huge), None);
        // 壊れた中身・無いファイルも、落ちずに読めないとする
        let broken = dir.path().join("broken.png");
        std::fs::write(&broken, b"not a png").unwrap();
        let mut file = ImageFile::open_limited(480);
        assert_eq!(thumbnail_size(&mut file, &ctx, &broken), None);
        let gone = dir.path().join("gone.png");
        let mut file = ImageFile::open_limited(480);
        assert_eq!(thumbnail_size(&mut file, &ctx, &gone), None);
        // 描くたびにディスクを見て、変わっていれば読み直す（tanacode は出すたびに読む）
        // ディスクを確かめるのは `THUMBNAIL_RECHECK_SECS` ごと（画面の時計を渡して確かめる。待たない）
        let changing = dir.path().join("changing.png");
        std::fs::write(&changing, png(10, 10)).unwrap();
        let mut file = ImageFile::open_limited(480);
        assert_eq!(
            thumbnail_size_at(&mut file, &ctx, &changing, 100.0),
            Some([10, 10])
        );
        std::fs::write(&changing, png(20, 5)).unwrap();
        let soon = 100.0 + THUMBNAIL_RECHECK_SECS / 2.0;
        assert_eq!(
            thumbnail_size_at(&mut file, &ctx, &changing, soon),
            Some([10, 10])
        );
        let later = 100.0 + THUMBNAIL_RECHECK_SECS;
        // 確かめ終わるまでは前の絵のまま。
        for _ in crate::test_wait::tries() {
            if thumbnail_size_at(&mut file, &ctx, &changing, later) == Some([20, 5]) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(file.size(), Some((20, 5)));
        assert_eq!(file.source_size, Some((20, 5)));
    }

    #[test]
    fn 小さく出す絵は_ディスクを画面のスレッドで見ず_開くと戻らない物でも止まらない() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipe.png");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        for mut file in [
            ImageFile::open_limited(480),
            ImageFile::open_fitted(|_| 480),
            ImageFile::open_unlimited(),
        ] {
            assert!(matches!(
                file.thumbnail(&ctx, &path, 0.0),
                Thumbnail::Loading(None)
            ));
            assert_eq!(thumbnail_size(&mut file, &ctx, &path), None);
        }
        // できた画像は、次に確かめたときに出す。
        let mut file = ImageFile::open_fitted(|(width, _)| width as usize / 2);
        let made = dir.path().join("made.png");
        assert_eq!(thumbnail_size_at(&mut file, &ctx, &made, 0.0), None);
        std::fs::write(&made, png(40, 20)).unwrap();
        for _ in crate::test_wait::tries() {
            if thumbnail_size_at(&mut file, &ctx, &made, THUMBNAIL_RECHECK_SECS).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(file.texture().unwrap().resolution(), [20, 10]);
    }

    #[test]
    fn 小さく出す絵のデコードの枠は上限までで_返すとまた取れる() {
        let running = std::sync::atomic::AtomicUsize::new(0);
        assert!(try_take(&running, 2));
        assert!(try_take(&running, 2));
        // 上限に達したら取れない（残りは順に待つ）
        assert!(!try_take(&running, 2));
        running.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        assert!(try_take(&running, 2));
        assert_eq!(running.load(std::sync::atomic::Ordering::Acquire), 2);
    }

    #[test]
    fn 大きな画像を広げるのは同時に1枚だけにし_小さい画像は待たない() {
        // 小さい画像は順番を取らない（ほかの糸が大きな画像を広げていても待たない）。
        assert!(big_decode_turn(BIG_DECODE_PIXELS).is_none());
        let turn = big_decode_turn(BIG_DECODE_PIXELS + 1);
        assert!(turn.is_some());
        // 持っている間は、ほかの大きな画像は順番を取れない。
        assert!(matches!(
            BIG_DECODE.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        assert!(big_decode_turn(16).is_none());
        drop(turn);
    }

    #[test]
    fn 枠が空いていないときに取ろうとしても_数を減らさない() {
        // 全体の数はほかの試しとも分け合うので、枠を全部この試しが持ってから確かめる（ほかの試しの枠は、デコードが
        // 終われば返る）。
        let mut held = Vec::new();
        for _ in 0..10_000 {
            if held.len() == MAX_THUMBNAIL_DECODES {
                break;
            }
            match DecodeSlot::take() {
                Some(slot) => held.push(slot),
                None => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
        assert_eq!(held.len(), MAX_THUMBNAIL_DECODES);
        assert!(DecodeSlot::take().is_none());
        assert!(DecodeSlot::take().is_none());
        assert_eq!(
            THUMBNAIL_DECODES.load(std::sync::atomic::Ordering::Acquire),
            MAX_THUMBNAIL_DECODES
        );
        drop(held);
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([255, 0, 0, 128]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn 画像の拡張子を見分ける() {
        for name in [
            "a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp", "f.bmp", "g.ico",
        ] {
            assert!(is_image(Path::new(name)), "{name}");
        }
        for name in ["a.svg", "b.pdf", "c.txt", "png"] {
            assert!(!is_image(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn デコードし_大きすぎるものと読めないものは理由を返す() {
        let decoded = decode(png(3, 2), 8192, true).unwrap();
        assert_eq!((decoded.width, decoded.height), (3, 2));
        assert_eq!(decoded.image.resolution(), [3, 2]);
        // GPU が持てる大きさを超えたら縮めるが、元の大きさは残す。
        let decoded = decode(png(40, 20), 10, true).unwrap();
        assert_eq!((decoded.width, decoded.height), (40, 20));
        assert_eq!(decoded.image.resolution(), [10, 5]);
        assert_eq!(
            decode(png(MAX_IMAGE_SIDE + 1, 1), 16384, true).err(),
            Some(ImageError::TooManyPixels {
                width: MAX_IMAGE_SIDE + 1,
                height: 1
            })
        );
        // 上限で断らないとき（投稿の画像）は、テクスチャの上限まで縮めて読む。
        let decoded = decode(png(MAX_IMAGE_SIDE + 1, 1), 1000, false).unwrap();
        assert_eq!((decoded.width, decoded.height), (MAX_IMAGE_SIDE + 1, 1));
        assert_eq!(decoded.image.resolution()[0], 1000);
        assert!(matches!(
            decode(b"not an image".to_vec(), 8192, true),
            Err(ImageError::Unreadable(_))
        ));
    }

    #[test]
    fn 大きすぎるファイルは開かず_変わったら読み直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, png(2, 2)).unwrap();
        let mut file = ImageFile::open(&path);
        assert!(file.error().is_none());
        assert!(matches!(file.state, State::Waiting));
        file.zoom = Zoom::Scale(2.0);
        let before = file.bytes;
        // 中身が変わったら読み直し、倍率は残す。
        std::fs::write(&path, png(20, 20)).unwrap();
        file.refresh(&path);
        assert_ne!(file.bytes, before);
        assert_eq!(file.generation, 1);
        assert_eq!(file.zoom, Zoom::Scale(2.0));
        // 変わっていなければ読み直さない。
        file.refresh(&path);
        assert_eq!(file.generation, 1);

        let big = dir.path().join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES + 1)
            .unwrap();
        let file = ImageFile::open(&big);
        assert_eq!(
            file.error(),
            Some(&ImageError::TooManyBytes(MAX_IMAGE_BYTES + 1))
        );
    }

    #[test]
    fn 裏で読み_テクスチャにする() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, png(4, 3)).unwrap();
        let mut file = ImageFile::open(&path);
        let ctx = egui::Context::default();
        for _ in crate::test_wait::tries() {
            file.poll(&ctx, &path);
            if file.size().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(file.size(), Some((4, 3)));
    }

    /// 結果が届くまで描き直す。
    fn wait(file: &mut ImageFile, ctx: &egui::Context, path: &Path) {
        for _ in crate::test_wait::tries() {
            file.poll(ctx, path);
            if matches!(file.state, State::Ready { .. } | State::Failed(_)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("読み終わりません");
    }

    #[test]
    fn 古い世代の結果は捨て_読み直しは前のデコードが終わるまで待つ() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, png(7, 5)).unwrap();
        let ctx = egui::Context::default();
        let mut file = ImageFile::open(&path);
        // 世代 0 のデコードが走っている最中に、ディスクが変わって読み直した、とする
        // （世代 0 の結果は、このテストが手で送る）。
        file.in_flight = true;
        file.generation = 1;
        for _ in 0..20 {
            file.poll(&ctx, &path);
            assert!(matches!(file.state, State::Waiting));
            assert_eq!(file.started, 0, "前のデコードが終わる前に始めた");
        }
        // 世代 0 の結果（4×3）が届いたら、それは捨てて、世代 1 を読み始める。
        file.sender
            .send((0, decode(png(4, 3), 8192, true)))
            .unwrap();
        file.poll(&ctx, &path);
        assert_eq!(file.started, 1);
        assert!(matches!(file.state, State::Loading));
        wait(&mut file, &ctx, &path);
        assert_eq!(file.size(), Some((7, 5)));
    }

    #[test]
    fn 合わせるは幅と高さの両方に収め_拡大しない() {
        let room = Vec2::new(400.0, 300.0);
        // 横に長い: 幅で決まる。
        assert_eq!(fit_scale(Vec2::new(800.0, 100.0), room), 0.5);
        // 縦に長い: 高さで決まる。
        assert_eq!(fit_scale(Vec2::new(100.0, 600.0), room), 0.5);
        // 小さい画像は大きくしない。
        assert_eq!(fit_scale(Vec2::new(40.0, 30.0), room), 1.0);
        // 枠がつぶれていても、下限より小さくしない。
        assert_eq!(fit_scale(Vec2::new(800.0, 600.0), Vec2::ZERO), MIN_SCALE);
    }

    #[test]
    fn ファイルの大きさは_kb_以上を小数1桁で出す() {
        assert_eq!(file_size_text(512), "512 B");
        assert_eq!(file_size_text(1024), "1.0 KB");
        assert_eq!(file_size_text(1536), "1.5 KB");
        assert_eq!(file_size_text(1024 * 1024), "1.0 MB");
        assert_eq!(file_size_text(1536 * 1024), "1.5 MB");
        assert_eq!(file_size_text(50 * 1024 * 1024), "50.0 MB");
        assert_eq!(file_size_text(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    #[test]
    fn 拡大と縮小は段で動く() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, png(1, 1)).unwrap();
        let mut file = ImageFile::open(&path);
        file.shown_scale = 0.6;
        file.zoom_in();
        assert_eq!(file.zoom, Zoom::Scale(0.75));
        file.zoom = Zoom::Scale(1.0);
        file.zoom_out();
        assert_eq!(file.zoom, Zoom::Scale(0.75));
        file.zoom = Zoom::Scale(MAX_SCALE);
        file.zoom_in();
        assert_eq!(file.zoom, Zoom::Scale(MAX_SCALE));
    }
}
