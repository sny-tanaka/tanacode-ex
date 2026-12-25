//! エディタの PDF のタブ（tanacode の `PdfView` と同じく、Chromium の組み込みの PDF ビューアで出す）。
//!
//! - PDF とみなすのは、先頭の 1024 バイトに `%PDF-` があるファイルだけです（名前が .pdf でない物の決まりは
//!   [`has_magic`]）。名前だけ .pdf のファイルは、今までどおり文字か二進のファイルとして開きます。
//! - 50MB を超える PDF は開きません（tanacode の `MAX_PDF_BYTES` と同じ）。大きさは読む前（ディスクの大きさ）と、
//!   読んだあと（読んだバイト数。上限より 1 バイトだけ多く読む）の両方で見ます。
//! - 中身は、画像のタブと同じく裏のスレッドで読みます。読み直すたびに世代を進め、古い世代の結果は捨てます。
//! - ビューアは、アプリの中だけで開くページ（`cef_host::open_page`）で、タブごとに 1 つ持ちます。初めてタブを出すときに
//!   開き、タブを閉じたら（`PdfFile` を捨てたら）閉じます。ディスクで変わったら、新しい番号のページで開き直します
//!   （表示の位置は先頭に戻る。tanacode と同じ）。ページがもう無い（作れなかった・CEF の側で閉じた・アプリを終えて
//!   いる途中）ときは、待ち続けずに失敗として出します。失敗のあとは、読み直す（タブを開き直す・ファイルが変わる）と
//!   もう一度開きます。
//! - ページ送り・拡大・検索・印刷・保存は、ビューアのツールバーの物です（tanacode と同じ。保存は保存先を選ばせる）。

use crate::icons::Icon;
use crate::local_page::{LocalFile, LocalPage, PageError, PageId};
use crate::status_ui::{EmptyPlace, EmptyState};
use eframe::egui::{self, Ui};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime};

/// これより大きい PDF は開きません（tanacode と同じ 50MB）。
pub(crate) const MAX_PDF_BYTES: u64 = 50 * 1024 * 1024;
/// PDF の目印。仕様では、ファイルの先頭の 1024 バイトのどこかにあればよい。
const PDF_MAGIC: &[u8] = b"%PDF-";
/// 目印を探す、先頭のバイト数。
const PDF_MAGIC_WITHIN: usize = 1024;
/// ファイルの名前が取れないとき（パスが `..` で終わるなど）に、ページの中で使う名前。
const FALLBACK_NAME: &str = "document.pdf";
/// ビューアのブラウザを作り終えるのを待つ間、描き直す間隔（毎フレームは描き直さない）。
const VIEW_WAIT_REPAINT: Duration = Duration::from_millis(100);

/// 画面に出す文言（言語ごとの文言は呼び出す側が渡します）。
pub(crate) struct PdfTexts {
    pub loading: String,
    /// 開かないときの見出し（大きすぎる）と、その理由（`{size}`・`{max}` を入れる）。
    pub too_large: String,
    pub too_large_bytes: String,
    /// 開けないときの見出しと、理由（内蔵ブラウザの準備がまだ・ビューアが閉じた・読んでいる途中で止まった）。
    pub failed: String,
    pub not_ready: String,
    pub viewer_closed: String,
    pub crashed: String,
}

/// アプリの中だけのページを開く・閉じる・出す口（CEF。テストでは偽物に差し替える）。PDF のビューアと、
/// mermaid の図を描くページ（`diagram.rs`。出さないので place・has_view は使わない）が使います。
#[derive(Clone, Copy)]
pub(crate) struct PageBackend {
    pub open: fn(LocalPage) -> Result<PageId, PageError>,
    pub close: fn(PageId),
    pub place: fn(PageId, egui::Id),
    /// ブラウザを作り終えて、まだ開いているか（出せるか）。
    pub has_view: fn(PageId) -> bool,
    /// ページがまだ控えにあるか（作っている途中も含む。作れなかった・閉じたら false）。
    pub is_open: fn(PageId) -> bool,
}

/// 内蔵ブラウザ（CEF）の口。macOS のほかでは、いつも「準備がまだ」です。
#[cfg(target_os = "macos")]
pub(crate) const CEF_BACKEND: PageBackend = PageBackend {
    open: crate::cef_host::open_page,
    close: crate::cef_host::close_page,
    place: crate::cef_host::place_page,
    has_view: crate::cef_host::page_has_view,
    is_open: crate::cef_host::page_is_open,
};
#[cfg(not(target_os = "macos"))]
pub(crate) const CEF_BACKEND: PageBackend = PageBackend {
    open: |_| Err(PageError::NotReady),
    close: |_| {},
    place: |_, _| {},
    has_view: |_| false,
    is_open: |_| false,
};

/// PDF として開くファイルか（決まりは [`has_magic`]）。読めなければ false。
pub(crate) fn is_pdf(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = Vec::with_capacity(PDF_MAGIC_WITHIN);
    if file
        .take(PDF_MAGIC_WITHIN as u64)
        .read_to_end(&mut head)
        .is_err()
    {
        return false;
    }
    has_magic(&head, path)
}

/// 中身の頭と名前から、PDF か（PDF の見分けの正本。エディタ・読むツール・添えたファイルの種類が使う）。目印は先頭の
/// 1024 バイトのどこかにあればよい。名前が .pdf でなければ、前に字（英数字）がある物は、PDF の目印の話を書いた文や、
/// PDF を中に持つ zip などなので、PDF としない（名前が .pdf なら、前に何があっても開く）。
pub(crate) fn has_magic(head: &[u8], name: &Path) -> bool {
    let head = &head[..head.len().min(PDF_MAGIC_WITHIN)];
    let named = name
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"));
    head.windows(PDF_MAGIC.len())
        .position(|window| window == PDF_MAGIC)
        .is_some_and(|at| named || !head[..at].iter().any(u8::is_ascii_alphanumeric))
}

/// 開けない・開かない理由。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PdfError {
    /// ファイルが大きすぎる（バイト。読んで分かったときは、上限より 1 バイト多い数）。
    TooLarge(u64),
    /// ファイルを読めない（OS の原文）。
    Unreadable(String),
    /// 読んでいる途中で裏のスレッドが落ちた。
    Crashed,
    /// 内蔵ブラウザの準備がまだ（CEF を始めていない）。
    NotReady,
    /// 内蔵ブラウザで開けない（CEF の原文）。
    Failed(String),
    /// ビューアのページがもう無い（作れなかった・CEF の側で閉じた・アプリを終えている途中）。
    ViewerClosed,
}

/// 今の状態。
enum State {
    /// まだ読み始めていない（初めてタブを出すときに裏で読み始める）。
    Waiting,
    /// 裏で読んでいる。
    Reading,
    /// 読んだが、まだビューアのページを開いていない。
    Read(Arc<[u8]>),
    /// ビューアのページを開いた（ブラウザは作っている途中かもしれない）。
    Open(PageId),
    Failed(PdfError),
}

/// 裏のスレッドから届く結果（読み始めたときの世代を付ける）。
type Loaded = (u64, Result<Arc<[u8]>, PdfError>);

/// PDF のタブ。捨てると、ビューアのページを閉じます。
pub(crate) struct PdfFile {
    state: State,
    /// 読んだときのディスクの大きさと更新時刻（変わったら開き直す）。
    stamp: Option<(u64, Option<SystemTime>)>,
    /// 読み直した回数（世代）。古い世代の結果は捨てます。
    generation: u64,
    /// 裏のスレッドが読んでいる最中か（読み直しが重なっても、一度に 1 つだけ読む）。
    in_flight: bool,
    sender: mpsc::Sender<Loaded>,
    receiver: mpsc::Receiver<Loaded>,
    backend: PageBackend,
}

type Stamp = Option<(u64, Option<SystemTime>)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// 読み始める前の状態（ディスクの大きさが上限を超えていれば、読まずに理由を持つ）。
fn first_state(stamp: Stamp) -> State {
    match stamp {
        Some((size, _)) if size > MAX_PDF_BYTES => State::Failed(PdfError::TooLarge(size)),
        _ => State::Waiting,
    }
}

impl PdfFile {
    pub(crate) fn open(path: &Path, backend: PageBackend) -> Self {
        let stamp = stamp(path);
        let (sender, receiver) = mpsc::channel();
        Self {
            state: first_state(stamp),
            stamp,
            generation: 0,
            in_flight: false,
            sender,
            receiver,
            backend,
        }
    }

    /// ディスクで変わっていたら、または前に失敗していたら、読み直します（開いていたページは閉じ、新しい世代で
    /// 読み、次に出すときに新しい番号で開く）。
    pub(crate) fn refresh(&mut self, path: &Path) {
        let now = stamp(path);
        let failed = matches!(self.state, State::Failed(_));
        if now == self.stamp && !failed {
            return;
        }
        self.close_page();
        self.stamp = now;
        self.state = first_state(now);
        self.generation += 1;
    }

    /// 開いているビューアのページの番号。
    #[cfg(test)]
    pub(crate) fn page(&self) -> Option<PageId> {
        match self.state {
            State::Open(page) => Some(page),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&PdfError> {
        match &self.state {
            State::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// 裏で読んでいる物が届くまで待ちます（テスト。時間では待たず、届くまで）。
    #[cfg(test)]
    pub(crate) fn wait_read(&mut self, ctx: &egui::Context, path: &Path) {
        loop {
            self.poll(ctx, path);
            if !matches!(self.state, State::Waiting | State::Reading) {
                return;
            }
            // 前の世代の結果が先に届くこともある（捨てて、次の回で今の世代を読む）。
            match self.receiver.recv() {
                Ok(loaded) => self.accept(loaded),
                Err(_) => return,
            }
        }
    }

    /// 届いた結果を受け取り（古い世代は捨てる）、まだなら裏で読み始めます。
    fn poll(&mut self, ctx: &egui::Context, path: &Path) {
        while let Ok(loaded) = self.receiver.try_recv() {
            self.accept(loaded);
        }
        // 前の世代を読んでいる間は、新しいのを始めずに待つ（終われば上で捨てて、次の描画で始める）。
        if matches!(self.state, State::Waiting) && !self.in_flight {
            let sender = self.sender.clone();
            let generation = self.generation;
            let ctx = ctx.clone();
            let path: PathBuf = path.to_path_buf();
            std::thread::spawn(move || {
                let result =
                    std::panic::catch_unwind(|| load(&path)).unwrap_or(Err(PdfError::Crashed));
                // タブが先に閉じられていたら、送れなくてもかまわない。
                let _ = sender.send((generation, result));
                ctx.request_repaint();
            });
            self.in_flight = true;
            self.state = State::Reading;
        }
    }

    fn accept(&mut self, (generation, result): Loaded) {
        self.in_flight = false;
        if generation != self.generation || !matches!(self.state, State::Reading) {
            return;
        }
        self.state = match result {
            Ok(bytes) => State::Read(bytes),
            Err(error) => State::Failed(error),
        };
    }

    /// 読み終えていて、まだ開いていなければ、ビューアのページを開きます。
    fn ensure_page(&mut self, name: &str) {
        let State::Read(bytes) = &self.state else {
            return;
        };
        let page = LocalPage {
            entry: name.to_owned(),
            files: vec![LocalFile {
                path: name.to_owned(),
                mime: crate::attachment::PDF_MEDIA_TYPE,
                bytes: bytes.clone(),
            }],
            // ビューアの保存ボタン（tanacode と同じく、保存先を人に選ばせて保存できる）。
            allow_save: true,
            on_post: None,
        };
        self.state = match (self.backend.open)(page) {
            Ok(page) => State::Open(page),
            Err(PageError::NotReady) => State::Failed(PdfError::NotReady),
            Err(PageError::Failed(message)) => State::Failed(PdfError::Failed(message)),
        };
    }

    /// 開いたページのブラウザが出せるか。出せず、ページももう無い（作れなかった・閉じた）なら失敗にします
    /// （「開いています」のまま待ち続けない）。
    fn view(&mut self) -> View {
        let State::Open(page) = self.state else {
            return View::None;
        };
        if (self.backend.has_view)(page) {
            View::Ready(page)
        } else if (self.backend.is_open)(page) {
            View::Creating
        } else {
            self.state = State::Failed(PdfError::ViewerClosed);
            View::None
        }
    }

    fn close_page(&mut self) {
        if let State::Open(page) = self.state {
            (self.backend.close)(page);
        }
    }
}

/// 開いたページのブラウザの様子。
#[derive(Debug, PartialEq)]
enum View {
    Ready(PageId),
    /// 作っている途中。
    Creating,
    /// ページを開いていない（読んでいる・失敗した）。
    None,
}

impl Drop for PdfFile {
    fn drop(&mut self) {
        self.close_page();
    }
}

/// ファイルを読みます（裏のスレッドで呼びます）。上限より 1 バイトだけ多く読み、超えていたら大きすぎるとします
/// （読む前に確かめたあとで、ファイルが大きくなっていても読み切らない）。
fn load(path: &Path) -> Result<Arc<[u8]>, PdfError> {
    use std::io::Read;
    let file =
        std::fs::File::open(path).map_err(|error| PdfError::Unreadable(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| PdfError::Unreadable(error.to_string()))?;
    let read = bytes.len() as u64;
    if read > MAX_PDF_BYTES {
        return Err(PdfError::TooLarge(read));
    }
    Ok(Arc::from(bytes))
}

/// PDF のタブの中身を出します。ビューアのページは、egui が空けた場所に重ねます（メニューなどが重なる間は隠れる）。
pub(crate) fn show(ui: &mut Ui, path: &Path, file: &mut PdfFile, texts: &PdfTexts) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| FALLBACK_NAME.to_owned());
    file.poll(ui.ctx(), path);
    file.ensure_page(&name);
    match file.view() {
        View::Ready(page) => {
            let id = ui.scope_id().with(("pdf_view", page));
            let rect = crate::overlay::clear_of_lasting(ui.ctx(), ui.available_rect_before_wrap());
            ui.put(rect, egui::EmbeddedView::new(id).above());
            (file.backend.place)(page, id);
            return;
        }
        View::Creating => {
            // ブラウザを作っている途中（作り終えたら置く。CEF は egui に知らせないので、少しあとに描き直して見る）。
            crate::status_ui::loading(ui, &texts.loading);
            ui.ctx().request_repaint_after(VIEW_WAIT_REPAINT);
            return;
        }
        View::None => {}
    }
    let State::Failed(error) = &file.state else {
        // 読んでいる途中。
        crate::status_ui::loading(ui, &texts.loading);
        return;
    };
    let too_large;
    let state = match error {
        PdfError::TooLarge(size) => {
            too_large = texts
                .too_large_bytes
                .replace("{size}", &crate::image_view::file_size_text(*size))
                .replace("{max}", &crate::image_view::file_size_text(MAX_PDF_BYTES));
            EmptyState::new(Icon::File, &texts.too_large).body(&too_large)
        }
        PdfError::NotReady => EmptyState::error(Icon::File, &texts.failed, &texts.not_ready),
        PdfError::ViewerClosed => {
            EmptyState::error(Icon::File, &texts.failed, &texts.viewer_closed)
        }
        PdfError::Crashed => EmptyState::error(Icon::File, &texts.failed, &texts.crashed),
        // 詳細は OS・CEF の原文のまま出す。
        PdfError::Unreadable(message) | PdfError::Failed(message) => {
            EmptyState::error(Icon::File, &texts.failed, message)
        }
    };
    state.place(EmptyPlace::Center).show(ui);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 偽のビューアの口が受けた頼み（開いた番号・閉じた番号）。
    #[derive(Default)]
    pub(crate) struct Calls {
        pub opened: Vec<PageId>,
        pub closed: Vec<PageId>,
        pub next: u64,
    }

    thread_local! {
        pub(crate) static CALLS: RefCell<Calls> = RefCell::default();
    }

    /// 開くたびに新しい番号を返し、頼みを控える偽の口（ブラウザはいつも作り終えている）。
    pub(crate) const FAKE: PageBackend = PageBackend {
        open: |_| {
            Ok(CALLS.with(|calls| {
                let mut calls = calls.borrow_mut();
                calls.next += 1;
                let page = crate::local_page::tests::page_id(calls.next);
                calls.opened.push(page);
                page
            }))
        },
        close: |page| CALLS.with(|calls| calls.borrow_mut().closed.push(page)),
        place: |_, _| {},
        has_view: |_| true,
        is_open: |_| true,
    };

    /// 開けたが、ブラウザを作れなかった（か、作る前に CEF の側で閉じた）偽の口。
    pub(crate) const FAKE_NOT_CREATED: PageBackend = PageBackend {
        has_view: |_| false,
        is_open: |_| false,
        ..FAKE
    };

    /// ブラウザを作っている途中のままの偽の口。
    const FAKE_CREATING: PageBackend = PageBackend {
        has_view: |_| false,
        is_open: |_| true,
        ..FAKE
    };

    pub(crate) fn reset() {
        CALLS.with(|calls| *calls.borrow_mut() = Calls::default());
    }

    pub(crate) fn opened() -> Vec<PageId> {
        CALLS.with(|calls| calls.borrow().opened.clone())
    }

    pub(crate) fn closed() -> Vec<PageId> {
        CALLS.with(|calls| calls.borrow().closed.clone())
    }

    /// 読み終えるまで待ってから、ページを開く（描くときと同じ順）。
    fn read_and_open(file: &mut PdfFile, path: &Path) {
        let ctx = egui::Context::default();
        file.wait_read(&ctx, path);
        file.ensure_page("a.pdf");
    }

    #[test]
    fn 先頭に目印があれば_名前によらず_pdf_として開く() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(is_pdf(&write("a.pdf", b"%PDF-1.7\n...")));
        assert!(is_pdf(&write("B.PDF", b"%PDF-1.4")));
        // 目印は先頭の 1024 バイトのどこかにあればよい
        let mut late = vec![b' '; 1000];
        late.extend_from_slice(b"%PDF-1.7");
        assert!(is_pdf(&write("late.pdf", &late)));
        let mut too_late = vec![b' '; 1024];
        too_late.extend_from_slice(b"%PDF-1.7");
        assert!(!is_pdf(&write("too-late.pdf", &too_late)));
        // 名前が違っても、中身が PDF なら PDF
        assert!(is_pdf(&write("a.txt", b"%PDF-1.7")));
        assert!(is_pdf(&write("report", b"\xef\xbb\xbf%PDF-1.7")));
        // 名前が .pdf なら、目印の前に英数字があっても開く
        assert!(is_pdf(&write(
            "mail.pdf",
            b"HTTP/1.1 200 OK\r\n\r\n%PDF-1.7"
        )));
        // 名前だけ .pdf・目印の話を書いた文・PDF を中に持つ zip・無いファイル
        assert!(!is_pdf(&write("fake.pdf", b"hello")));
        assert!(!is_pdf(&write("memo.md", b"PDF starts with %PDF-1.7")));
        assert!(!is_pdf(&write("a.zip", b"PK\x03\x04a.pdf%PDF-1.7")));
        assert!(!is_pdf(&dir.path().join("missing.pdf")));
    }

    #[test]
    fn 中身は裏で読み_読み終えてからビューアのページを開き_捨てたら閉じる() {
        reset();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        let mut file = PdfFile::open(&path, FAKE);
        // 読み終える前は開かない
        file.ensure_page("a.pdf");
        assert!(opened().is_empty());
        read_and_open(&mut file, &path);
        file.ensure_page("a.pdf");
        assert_eq!(opened().len(), 1);
        let page = file.page().unwrap();
        assert_eq!(file.view(), View::Ready(page));
        drop(file);
        assert_eq!(closed(), vec![page]);
    }

    #[test]
    fn ディスクで変わったら古いページを閉じて_新しい世代で読み_新しい番号で開き直す() {
        reset();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        let mut file = PdfFile::open(&path, FAKE);
        read_and_open(&mut file, &path);
        let old = file.page().unwrap();
        // 変わっていなければ何もしない
        file.refresh(&path);
        assert_eq!(file.page(), Some(old));
        assert!(closed().is_empty());
        // 大きさが変わった（作り直された）
        std::fs::write(&path, b"%PDF-1.7 new").unwrap();
        file.refresh(&path);
        assert_eq!(closed(), vec![old]);
        assert_eq!(file.page(), None);
        read_and_open(&mut file, &path);
        let new = file.page().unwrap();
        assert_ne!(old, new);
        drop(file);
        assert_eq!(closed(), vec![old, new]);
    }

    #[test]
    fn 読んでいる途中に作り直されたら_古い世代の結果は捨てる() {
        reset();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, b"%PDF-1.7 old").unwrap();
        let mut file = PdfFile::open(&path, FAKE);
        let ctx = egui::Context::default();
        file.poll(&ctx, &path);
        // 古い世代の結果が、新しい世代の読み直しのあとで届いた
        std::fs::write(&path, b"%PDF-1.7 newer").unwrap();
        file.refresh(&path);
        file.accept((0, Ok(Arc::from(&b"%PDF-1.7 old"[..]))));
        assert!(matches!(file.state, State::Waiting));
        // 新しい世代を読む（前の世代の本当の結果が遅れて届いても捨てる）
        file.wait_read(&ctx, &path);
        let State::Read(bytes) = &file.state else {
            panic!("読めていません");
        };
        assert_eq!(&bytes[..], b"%PDF-1.7 newer");
    }

    #[test]
    fn 大きすぎる_pdf_は読む前にも読んだあとにも断る() {
        reset();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.pdf");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_PDF_BYTES + 1).unwrap();
        let big = PdfFile::open(&path, FAKE);
        assert_eq!(big.error(), Some(&PdfError::TooLarge(MAX_PDF_BYTES + 1)));
        // 読んだあと（読む前に確かめたあとで大きくなった）: 上限より 1 バイトだけ多く読んで断る
        let grown = dir.path().join("grown.pdf");
        let file = std::fs::File::create(&grown).unwrap();
        file.set_len(MAX_PDF_BYTES + 10).unwrap();
        assert_eq!(load(&grown), Err(PdfError::TooLarge(MAX_PDF_BYTES + 1)));
        assert!(opened().is_empty());
    }

    #[test]
    fn 準備がまだ_作れなかった_閉じたビューアは待ち続けずにわけを出し_読み直すともう一度開く() {
        reset();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        // 準備がまだ
        let not_ready = PageBackend {
            open: |_| Err(PageError::NotReady),
            ..FAKE
        };
        let mut file = PdfFile::open(&path, not_ready);
        read_and_open(&mut file, &path);
        assert_eq!(file.error(), Some(&PdfError::NotReady));
        assert!(closed().is_empty());
        // 開けたが、ブラウザを作れなかった（ページが控えから消えた）
        let mut file = PdfFile::open(&path, FAKE_NOT_CREATED);
        read_and_open(&mut file, &path);
        assert!(file.page().is_some());
        assert_eq!(file.view(), View::None);
        assert_eq!(file.error(), Some(&PdfError::ViewerClosed));
        // ファイルが変わっていなくても、失敗のあとは読み直して、もう一度開く
        file.backend = FAKE;
        file.refresh(&path);
        read_and_open(&mut file, &path);
        let page = file.page().unwrap();
        assert_eq!(file.view(), View::Ready(page));
        // 作っている途中のままなら、待つ（失敗にしない）
        let mut creating = PdfFile::open(&path, FAKE_CREATING);
        read_and_open(&mut creating, &path);
        assert_eq!(creating.view(), View::Creating);
        assert!(creating.error().is_none());
    }

    #[test]
    fn 読めないファイルも_読み直すともう一度読む() {
        reset();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        let mut file = PdfFile::open(&path, FAKE);
        file.wait_read(&egui::Context::default(), &path);
        assert!(matches!(file.error(), Some(PdfError::Unreadable(_))));
        std::fs::write(&path, b"%PDF-1.7").unwrap();
        file.refresh(&path);
        read_and_open(&mut file, &path);
        assert!(file.page().is_some());
    }
}
