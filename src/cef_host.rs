//! 内蔵ブラウザを CEF（アプリに組み込む Chromium）の本物のビューで動かす（macOS、feature `cef`）。
//!
//! tanacode は Electron の `<webview>` で、人もエージェントも同じページに直接触っていました。
//! tanacode-ex も同じ使い心地にするため、Chrome の画面を映す代わりに、CEF のブラウザのビュー（NSView）を
//! egui の窓の中の右の枠にそのまま置きます。スクロール・入力・IME・ドラッグは、ふつうのブラウザと同じです。
//!
//! - CDP は今までと同じ（`cdp.rs`）。違うのはつなぎ先だけで、Chrome を別に起動する代わりに、
//!   このプロセスの中の Chromium に `--remote-debugging-pipe` を付け、起動の最初に用意したパイプ（fd 3・4）でつなぎます。
//!   ポートを開けないので、Mac の中のほかのプロセスはブラウザを操れません（Chrome のときと同じ）。
//! - タブ（`Target.createTarget`）は、Chromium に任せると窓の外に Chrome の窓ができるので、ここで作ります。
//!   ブラウザのビューを窓の中に隠して作り、そのタブの targetId を CDP のつなぎに返します。
//!   ページが開いたポップアップ（`target=_blank` など）も、同じく窓の中に作ります。
//! - 右の枠には、選んでいるエージェントの今のタブのビューだけを出し、ほかは隠します（[`place`] と [`end_frame`]）。
//! - CEF の仕事は、メインスレッドの GCD のキューで回します（`external_message_pump`）。egui の描き直しとは別です。
//! - アプリの中だけで開くページ（PDF・mermaid の図。[`open_page`]）も、同じ Chromium のブラウザのビューで描きます。
//!   エージェントのタブとは別のプロファイル（ディスクに書かない、利用者のログインを持たない）で開き、ネットに出さず、
//!   移動とポップアップを許しません。決まりの中身は `local_page.rs` にあります。
//!   ビューは右の枠のタブと同時に出せます（[`place`] と [`place_page`]。どちらも [`end_frame`] が置く）。

use crate::browser_automation::{self as automation, FirstLoad, Load};
use crate::local_page::{self, LocalPage, PageError, PageId, Pages};
use crate::web_search::{HiddenBrowser, RenderError, RenderFuture, Rendered};
use cef::{
    App, BeforeDownloadCallback, Browser, BrowserProcessHandler, BrowserSettings, Callback,
    CefString, CefStringVisitor, Client, CommandLine, DevToolsMessageObserver, DictionaryValue,
    DownloadHandler, DownloadItem, DownloadItemCallback, Errorcode, Frame, ImplApp,
    ImplBeforeDownloadCallback, ImplBrowser, ImplBrowserHost, ImplBrowserProcessHandler,
    ImplCallback, ImplCefStringVisitor, ImplClient, ImplCommandLine, ImplCookieManager,
    ImplDevToolsMessageObserver, ImplDownloadHandler, ImplDownloadItem, ImplDownloadItemCallback,
    ImplFrame, ImplKeyboardHandler, ImplLifeSpanHandler, ImplLoadHandler, ImplPostData,
    ImplPostDataElement, ImplRequest, ImplRequestHandler, ImplResourceHandler,
    ImplResourceRequestHandler, ImplResponse, KeyEvent, KeyEventType, KeyboardHandler,
    LifeSpanHandler, LoadHandler, PopupFeatures, Registration, Request, RequestContext,
    RequestContextSettings, RequestHandler, ResourceHandler, ResourceReadCallback,
    ResourceRequestHandler, ResourceSkipCallback, Response, ReturnValue, Settings, WindowInfo,
    WindowOpenDisposition, WrapApp, WrapBrowserProcessHandler, WrapCefStringVisitor, WrapClient,
    WrapDevToolsMessageObserver, WrapDownloadHandler, WrapKeyboardHandler, WrapLifeSpanHandler,
    WrapLoadHandler, WrapRequestHandler, WrapResourceHandler, WrapResourceRequestHandler,
    rc::Rc as _, wrap_app, wrap_browser_process_handler, wrap_client,
    wrap_dev_tools_message_observer, wrap_download_handler, wrap_keyboard_handler,
    wrap_life_span_handler, wrap_load_handler, wrap_request_handler, wrap_resource_handler,
    wrap_resource_request_handler, wrap_string_visitor,
};
use dispatch2::{DispatchQueue, DispatchTime};
use eframe::egui;
use objc2::{MainThreadMarker, rc::Retained, runtime::AnyObject};
use objc2_app_kit::NSView;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::File,
    os::fd::FromRawFd,
    path::Path,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::Duration,
};
use tokio::sync::oneshot;

/// CEF が「次の仕事まで」と言ってくる待ちの上限。これより長くは待たずに一度回します。
const MAX_PUMP_DELAY: Duration = Duration::from_millis(1000 / 30);
/// タブを作ってから targetId が分かるまで待つ時間。
const CREATE_TIMEOUT: Duration = Duration::from_secs(15);
/// CEF をまだ始めていない（か、終えている途中の）ときのわけ（エージェントのブラウザのツールに返す。アプリの中だけの
/// ページは `PageError::NotReady` を返し、画面が言語ごとの文言で出す）。
const NOT_READY: &str = "内蔵ブラウザの準備ができていません。";
/// 見ていないタブのビューを置く x（窓の左の外）。
const PARKED_X: f64 = -20000.0;

// ---------------------------------------------------------------- 起動の前（main の最初）

/// アプリ側のパイプの口（書く: Chromium の fd 3 へ / 読む: Chromium の fd 4 から）。つなぎは 1 回だけ。
static PIPE: Mutex<Option<(File, File)>> = Mutex::new(None);
/// CEF の .framework を読み込んだもの（落とすと外れるので、終わるまで持つ）。
static LOADER: OnceLock<cef::library_loader::LibraryLoader> = OnceLock::new();
/// 起動に失敗したわけ（[`launch`] が返す）。
static FAILED: Mutex<Option<String>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
static QUITTING: AtomicBool = AtomicBool::new(false);

/// main の最初、ほかに何も開く前に呼びます。
///
/// - CDP のパイプを fd 3・4 に置く（Chromium はこのプロセスの fd 3 で頼みを読み、fd 4 に返事を書く）。
///   あとで開くファイル（データベースなど）が 3・4 を使わないよう、最初に取っておきます。
/// - CEF の .framework を読み込み、NSApplication に CEF が求める印（`CrAppControlProtocol`）を足す。
pub(crate) fn prepare() {
    if let Err(error) = reserve_pipe() {
        fail(format!("CDP のパイプを準備できませんでした: {error}"));
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        fail("アプリの場所を特定できません。".to_owned());
        return;
    };
    let loader = cef::library_loader::LibraryLoader::new(&exe, false);
    if !loader.load() {
        fail("Chromium Embedded Framework を読み込めませんでした（make app で作った .app から開いてください）。".to_owned());
        return;
    }
    let _ = LOADER.set(loader);
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    app_protocol::install();
}

fn fail(message: String) {
    *lock(&FAILED) = Some(message);
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn reserve_pipe() -> std::io::Result<()> {
    // 頼み: アプリが書き、Chromium が fd 3 で読む / 返事: Chromium が fd 4 に書き、アプリが読む。
    let (to_cef_read, to_cef_write) = pipe()?;
    let (from_cef_read, from_cef_write) = pipe()?;
    // SAFETY: どれも pipe で作ったばかりの fd。3・4 にそのまま重ねると、ほかの端を上書きすることがあるので、
    // いったん 10 以上に逃がしてから置く。dup2 で置いた 3・4 には FD_CLOEXEC が付かない（子プロセスには
    // Chromium が渡す fd しか渡らない）。
    unsafe {
        let high = |fd: i32| {
            let moved = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10);
            libc::close(fd);
            moved
        };
        let (to_cef_read, to_cef_write) = (high(to_cef_read), high(to_cef_write));
        let (from_cef_read, from_cef_write) = (high(from_cef_read), high(from_cef_write));
        if [to_cef_read, to_cef_write, from_cef_read, from_cef_write]
            .iter()
            .any(|fd| *fd < 0)
            || libc::dup2(to_cef_read, 3) < 0
            || libc::dup2(from_cef_write, 4) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        libc::close(to_cef_read);
        libc::close(from_cef_write);
        *lock(&PIPE) = Some((
            File::from_raw_fd(to_cef_write),
            File::from_raw_fd(from_cef_read),
        ));
    }
    Ok(())
}

fn pipe() -> std::io::Result<(i32, i32)> {
    let mut fds = [0; 2];
    // SAFETY: fds は 2 つの int。
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((fds[0], fds[1]))
}

// ---------------------------------------------------------------- 起動（eframe の窓ができたあと）

/// メインスレッドだけが触るもの。
struct Host {
    /// ブラウザのビューを置く親（eframe の窓の contentView）。
    parent: Retained<NSView>,
    client: Client,
    /// targetId ごとのブラウザ。
    browsers: HashMap<String, Browser>,
    /// ブラウザの番号（CEF の identifier）ごとの targetId。
    targets: HashMap<i32, String>,
    /// targetId を聞くためのつなぎ（落とすと外れる）。
    observers: HashMap<i32, Vec<Registration>>,
    /// このフレームで出すもの（右の枠のタブ・アプリの中だけのページと、egui の EmbeddedView の id）。
    wanted: Vec<(Slot, egui::Id)>,
    /// 今出しているもの（どれも、egui が空けた場所に置いている）。
    shown: Vec<(Slot, NSRect)>,
    /// アプリの中だけで開くページのプロファイル（初めて開くときに作る。ディスクに書かない）。
    page_context: Option<RequestContext>,
    /// 共通の Web 検索の見えないページのプロファイル（初めて開くときに作る。ディスクに書かず、人の内蔵ブラウザの
    /// プロファイルとも、アプリの中だけのページのプロファイルとも分ける）。
    search_context: Option<RequestContext>,
}

/// 重ねて出すビュー。
#[derive(Clone, Debug, PartialEq)]
enum Slot {
    /// 内蔵ブラウザのタブ（targetId）。
    Tab(String),
    /// アプリの中だけで開くページ。
    Page(PageId),
}

/// アプリの中だけで開くページ（PDF・mermaid の図）の控え。中身はリソースの読み込み（CEF の IO のスレッド）からも
/// 引くので、メインスレッドだけの [`Host`] とは別に持ちます。ロックを持ったままブラウザを閉じない
/// （閉じる間に CEF が `on_before_close` を呼び、同じロックを取る）。
static PAGES: LazyLock<Mutex<Pages<Browser>>> = LazyLock::new(Mutex::default);

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// タブを作り終えるのを待っているもの（ブラウザの番号ごと）。
static WAITERS: Mutex<Vec<(i32, Created)>> = Mutex::new(Vec::new());

/// 作り終えたタブの targetId（か、作れなかったわけ）を返す口。
type Created = oneshot::Sender<Result<String, String>>;
/// targetId を聞いた頼みの番号 → ブラウザの番号と、アプリの中だけのページなら、その番号
/// （作った受け口の種類で決める。返事の届く順や、ページの控えに入った時には頼らない）。
static ASKED: Mutex<Vec<(i32, i32, Option<PageId>)>> = Mutex::new(Vec::new());
static NEXT_MESSAGE: AtomicI32 = AtomicI32::new(1);

/// CEF を始めます（[`prepare`] のあと、eframe の窓ができてから、メインスレッドで 1 回）。
/// `parent` は窓の contentView、`data` はアプリのデータのフォルダ。
pub(crate) fn start(parent: *mut std::ffi::c_void, data: Option<&Path>) {
    if lock(&FAILED).is_some() || STARTED.load(Ordering::SeqCst) {
        return;
    }
    if MainThreadMarker::new().is_none() {
        fail("CEF はメインスレッドで起動する必要があります。".to_owned());
        return;
    }
    // SAFETY: eframe（winit）の窓の contentView。窓はアプリが終わるまである。
    let Some(parent) = (unsafe { Retained::retain(parent.cast::<NSView>()) }) else {
        fail("ブラウザを表示するウインドウが見つかりません。".to_owned());
        return;
    };
    let Some(data) = data else {
        fail("ブラウザのプロファイルを保存するフォルダがありません。".to_owned());
        return;
    };
    let root = data.join("browser-cef");
    if let Err(error) = std::fs::create_dir_all(&root) {
        fail(format!(
            "ブラウザのプロファイルのフォルダを作成できませんでした: {error}"
        ));
        return;
    }
    let settings = Settings {
        external_message_pump: 1,
        root_cache_path: CefString::from(root.to_string_lossy().as_ref()),
        cache_path: CefString::from(root.join("Default").to_string_lossy().as_ref()),
        persist_session_cookies: 1,
        // クッキーを暗号化する鍵を、Chrome と分けてキーチェーンに置く。
        keychain_service_name: CefString::from("tanacode-ex Browser Safe Storage"),
        keychain_account_name: CefString::from("tanacode-ex Browser"),
        user_agent_product: CefString::from(user_agent_product().as_str()),
        ..Default::default()
    };
    let args = cef::args::Args::new();
    let mut app = TanacodeCefApp::new();
    if cef::initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    ) != 1
    {
        fail("Chromium Embedded Framework を開始できませんでした。".to_owned());
        return;
    }
    STARTED.store(true, Ordering::SeqCst);
    HOST.with(|host| {
        *host.borrow_mut() = Some(Host {
            parent,
            client: TanacodeClient::new(None, None),
            browsers: HashMap::new(),
            targets: HashMap::new(),
            observers: HashMap::new(),
            wanted: Vec::new(),
            shown: Vec::new(),
            page_context: None,
            search_context: None,
        });
    });
    crate::web_search::install(Arc::new(HiddenSearch));
    crate::read_media::install(Arc::new(PdfPageImages));
    heartbeat();
}

/// User-Agent の `Chrome/…` の部分に、このアプリの名前を加えます。User-Agent 全体（`user_agent`）を指定すると、
/// Client Hints の `fullVersionList` が空になり、User-Agent と食い違います。
fn user_agent_product() -> String {
    format!(
        "Chrome/{}.0.0.0 tanacode-ex/{}",
        cef::sys::CHROME_VERSION_MAJOR,
        env!("CARGO_PKG_VERSION")
    )
}

/// 内蔵ブラウザの [`crate::browser::Launcher`]。CDP のつなぎを返します（このプロセスの中なので、子プロセスは無し）。
pub(crate) fn launch() -> Result<(crate::cdp::Cdp, Option<std::process::Child>), String> {
    if let Some(message) = lock(&FAILED).clone() {
        return Err(message);
    }
    if !STARTED.load(Ordering::SeqCst) {
        return Err(NOT_READY.to_owned());
    }
    let (writer, reader) = lock(&PIPE)
        .take()
        .ok_or("内蔵ブラウザが停止しました。tanacode-ex を開き直すと再び使えます。")?;
    let cdp = crate::cdp::Cdp::over(reader, writer)
        .with_create_target(|params| Box::pin(create_target(params)));
    Ok((cdp, None))
}

/// `Target.createTarget` の代わり: 窓の中に隠したブラウザを作り、その targetId を返します。
async fn create_target(params: Value) -> Result<Value, crate::cdp::CdpError> {
    use crate::cdp::CdpError;
    let url = params["url"].as_str().unwrap_or("about:blank").to_owned();
    let (answer, answered) = oneshot::channel();
    DispatchQueue::main().exec_async(move || {
        // 作る間に CEF が受け口（on_after_created など）を呼ぶので、HOST は借りたままにしない。
        let made = HOST.with(|host| {
            host.borrow()
                .as_ref()
                .map(|host| (parked_child(&host.parent), host.client.clone()))
        });
        let created = made.and_then(|(window, mut client)| {
            cef::browser_host_create_browser_sync(
                Some(&window),
                Some(&mut client),
                Some(&CefString::from(url.as_str())),
                Some(&BrowserSettings::default()),
                Option::<&mut DictionaryValue>::None,
                None,
            )
        });
        match created {
            // targetId は on_after_created → Target.getTargetInfo の返事で分かる（[`remember_target`]）。
            Some(browser) => {
                let id = browser.identifier();
                let known = HOST.with(|host| {
                    host.borrow()
                        .as_ref()
                        .and_then(|host| host.targets.get(&id).cloned())
                });
                match known {
                    Some(target) => {
                        let _ = answer.send(Ok(target));
                    }
                    None => lock(&WAITERS).push((id, answer)),
                }
            }
            None => {
                let _ = answer.send(Err("ブラウザのタブを作成できませんでした。".to_owned()));
            }
        }
    });
    match tokio::time::timeout(CREATE_TIMEOUT, answered).await {
        Ok(Ok(Ok(target))) => Ok(json!({ "targetId": target })),
        Ok(Ok(Err(message))) => Err(CdpError::Protocol(message)),
        Ok(Err(_)) => Err(CdpError::Closed),
        Err(_) => Err(CdpError::Timeout),
    }
}

/// 窓の中の、見えないところ（左の外）に置くブラウザの WindowInfo（出す場所は [`end_frame`] が決めます）。
///
/// 隠す（setHidden）と Chromium が描くのを止め、見ていないタブのスクリーンショットが撮れなくなるので、
/// 見えないところへ動かすだけにします。
fn parked_child(parent: &NSView) -> WindowInfo {
    let parent = std::ptr::from_ref(parent).cast_mut().cast();
    let mut window = WindowInfo::default().set_as_child(
        parent,
        &cef::Rect {
            x: PARKED_X as i32,
            y: 0,
            width: 1280,
            height: 800,
        },
    );
    window.hidden = 0;
    window
}

/// 終わるとき: 開いているブラウザを閉じ、クッキーを書き出します。
pub(crate) fn quit() {
    if !STARTED.load(Ordering::SeqCst) || QUITTING.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(manager) = cef::cookie_manager_get_global_manager(None) {
        manager.flush_store(None);
    }
    // 閉じる間に CEF が on_before_close を呼ぶので、先に取り出してから閉じる。
    let mut browsers: Vec<Browser> = HOST.with(|host| {
        host.borrow()
            .as_ref()
            .map(|host| host.browsers.values().cloned().collect())
            .unwrap_or_default()
    });
    // アプリの中だけのページも閉じる（控えから外してから。ロックを持ったまま閉じない）。
    let pages = lock(&PAGES).drain();
    browsers.extend(pages);
    for browser in browsers {
        if let Some(browser_host) = browser.host() {
            browser_host.close_browser(1);
        }
    }
    cef::do_message_loop_work();
}

// ---------------------------------------------------------------- 右の枠に出す

/// 右の枠に、このタブを出すと決めます（ブラウザのタブを描くとき、`egui::EmbeddedView` と一緒に呼びます）。
/// 置く場所は、フレームの終わりに egui が教えます（[`end_frame`]）。
pub(crate) fn place(target: &str, view: egui::Id) {
    want(Slot::Tab(target.to_owned()), view);
}

/// アプリの中だけのページ（[`open_page`]）を、このフレームで egui の `EmbeddedView` が空けた場所に出すと決めます。
/// 右の枠のタブ（[`place`]）と一緒に出せます。
pub(crate) fn place_page(page: PageId, view: egui::Id) {
    want(Slot::Page(page), view);
}

fn want(slot: Slot, view: egui::Id) {
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            host.wanted.retain(|(known, _)| *known != slot);
            host.wanted.push((slot, view));
        }
    });
}

/// このタブがブラウザのビューで出せるか（作り終えて、まだ開いているか）。
pub(crate) fn has_view(target: &str) -> bool {
    HOST.with(|host| {
        host.borrow()
            .as_ref()
            .is_some_and(|host| host.browsers.contains_key(target))
    })
}

/// フレームの終わり（`output_hook`）に呼びます。[`place`] で頼まれたビューを、egui が空けた場所に出し、ほかを隠します。
/// egui のメニュー・ダイアログ・ヒントがビューに重なる間は、隠します（ビューは egui の絵より手前にあるため）。
pub(crate) fn end_frame(ctx: &egui::Context, output: &egui::FullOutput) {
    HOST.with(|host| {
        let mut host = host.borrow_mut();
        let Some(host) = host.as_mut() else {
            return;
        };
        let scale =
            f64::from(ctx.pixels_per_point() / ctx.native_pixels_per_point().unwrap_or(1.0));
        let wanted: Vec<(Slot, NSRect)> = std::mem::take(&mut host.wanted)
            .into_iter()
            .filter_map(|(slot, id)| {
                let shown = output
                    .platform_output
                    .embedded_views
                    .iter()
                    .find(|view| view.id == id)?;
                if !shown.egui_paint_areas.is_empty()
                    || shown.visible.width() < 1.0
                    || shown.visible.height() < 1.0
                {
                    return None;
                }
                Some((slot, to_appkit(&host.parent, shown.visible, scale)))
            })
            .collect();
        // ビューがまだ無い物（作り終える前のページ）は出した物に入れず、作り終えたあとのフレームで置く。
        let local_page::Frame {
            moves,
            shown: wanted,
        } = local_page::plan_frame(&host.shown, wanted, |slot| slot_view(host, slot).is_some());
        for step in moves {
            match step {
                local_page::Move::Park(slot) => {
                    if let Some(view) = slot_view(host, &slot) {
                        give_back_focus(&host.parent, &view);
                        park(&view);
                    }
                }
                local_page::Move::Place(slot, frame) => {
                    if let Some(view) = slot_view(host, &slot) {
                        view.setFrame(frame);
                    }
                }
            }
        }
        host.shown = wanted;
    });
}

/// 重ねて出すビューの NSView（ブラウザがもう無ければ None）。
fn slot_view(host: &Host, slot: &Slot) -> Option<Retained<NSView>> {
    match slot {
        Slot::Tab(target) => host.browsers.get(target).and_then(browser_view),
        // ロックはブラウザを取り出すまで（ビューを動かす間は持たない）。
        Slot::Page(page) => {
            let browser = lock(&PAGES).browser(*page);
            browser.as_ref().and_then(browser_view)
        }
    }
}

/// ページを含め、いまあるブラウザのビューすべて（キーの受け手を探す・戻すときに）。
fn all_views(host: &Host) -> Vec<Retained<NSView>> {
    let pages = lock(&PAGES).browsers();
    host.browsers
        .values()
        .chain(&pages)
        .filter_map(browser_view)
        .collect()
}

/// このタブの開発者ツールを、独り立ちの窓で開きます（もう開いていれば、CEF がその窓を前に出す）。
/// タブのブラウザが無ければ何もせず `false`。
///
/// CEF は、`show_dev_tools` に client を渡さないと元のタブの client（`TanacodeClient`）を使います。そうすると
/// 開発者ツールの窓も `on_after_created` → [`ask_target`] でタブとして `Host` に登録され、⌘1〜⌘4 のキーの受け口も
/// 効いてしまうので、受け口を何も持たない [`DevToolsClient`] と、親の無い窓の [`dev_tools_window`] を必ず渡します。
pub(crate) fn show_dev_tools(target: &str) -> bool {
    // 開く間に CEF が受け口を呼ぶことがあるので、HOST は借りたままにしない。
    let browser_host = HOST.with(|host| {
        let host = host.borrow();
        host.as_ref()?.browsers.get(target)?.host()
    });
    let Some(browser_host) = browser_host else {
        return false;
    };
    let mut window = WindowInfo::default();
    let mut client = None;
    use_dev_tools_parts(Some(&mut window), Some(&mut client));
    browser_host.show_dev_tools(Some(&window), client.as_mut(), None, None);
    true
}

/// 開発者ツールの窓の大きさ（論理の点）。
const DEV_TOOLS_WIDTH: i32 = 1100;
const DEV_TOOLS_HEIGHT: i32 = 760;
/// 開発者ツールの窓の位置として CEF に渡す値（論理の点。画面のどこに出るかは CEF と macOS が決め、実機で確かめる）。
const DEV_TOOLS_ORIGIN: i32 = 120;

/// 開発者ツールの窓の作り方と受け口を、開発者ツール用の組（[`dev_tools_window`] と [`DevToolsClient`]）に差し替えます。
/// ボタンから開く [`show_dev_tools`] と、ページの右クリックの「検証」などで CEF が開くときの [`TanacodeLifeSpan`] の
/// `on_before_dev_tools_popup` の 2 つの道が、どちらもこの 1 つを通ります（正本の 1 か所）。
fn use_dev_tools_parts(window_info: Option<&mut WindowInfo>, client: Option<&mut Option<Client>>) {
    if let Some(window_info) = window_info {
        *window_info = dev_tools_window();
    }
    if let Some(client) = client {
        *client = Some(DevToolsClient::new());
    }
}

/// 開発者ツールの窓: 親のビューを持たない（CEF が独り立ちの窓を作る）、見える窓。
/// タブのように tanacode の窓の中の見えないところ（[`parked_child`]）には作りません。
fn dev_tools_window() -> WindowInfo {
    WindowInfo {
        parent_view: std::ptr::null_mut(),
        hidden: 0,
        bounds: cef::Rect {
            x: DEV_TOOLS_ORIGIN,
            y: DEV_TOOLS_ORIGIN,
            width: DEV_TOOLS_WIDTH,
            height: DEV_TOOLS_HEIGHT,
        },
        ..WindowInfo::default()
    }
}

/// ⌘4 でこのタブのページにキーの受け手を移します（ページの NSView を窓の first responder にし、
/// Chromium にもフォーカスを知らせる）。ビューが無ければ何もせず `false`。
pub(crate) fn focus_page(target: &str) -> bool {
    // フォーカスを移す間に CEF が受け口を呼ぶことがあるので、HOST は借りたままにしない。
    let found = HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref()?;
        let browser = host.browsers.get(target)?;
        Some((
            browser_view(browser)?,
            host.parent.window()?,
            browser.host(),
        ))
    });
    let Some((view, window, browser_host)) = found else {
        return false;
    };
    let moved = window.makeFirstResponder(Some(&view));
    if moved && let Some(browser_host) = browser_host {
        browser_host.set_focus(1);
    }
    moved
}

/// いまページ（どれかのタブのブラウザのビュー）がキーを受け取っているか（窓の first responder がページの中か）。
/// ページをクリックした・⌘4 で移ったあとは、egui の入力欄にフォーカスが残っていても、キーはページに入ります。
pub(crate) fn page_has_keys() -> bool {
    let found = HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref()?;
        Some((host.parent.window()?, all_views(host)))
    });
    let Some((window, views)) = found else {
        return false;
    };
    let Some(responder) = window.firstResponder() else {
        return false;
    };
    let responder: &AnyObject = &responder;
    responder
        .downcast_ref::<NSView>()
        .is_some_and(|focused| views.iter().any(|view| focused.isDescendantOf(view)))
}

/// ページがキーを受け取っていたら、egui の窓に戻します（⌘1〜⌘4 で egui の部品へ移るとき。
/// 戻さないと、egui のフォーカスは移ってもキーはページに入り続ける）。
pub(crate) fn release_page_focus() {
    // 戻す間に CEF が受け口を呼ぶことがあるので、HOST は借りたままにしない。
    let found = HOST.with(|host| {
        let host = host.borrow();
        let host = host.as_ref()?;
        Some((host.parent.clone(), all_views(host)))
    });
    let Some((parent, views)) = found else {
        return;
    };
    for view in &views {
        give_back_focus(&parent, view);
    }
}

/// egui の座標（左上が原点の点）を、親のビューの AppKit の座標にします。
fn to_appkit(parent: &NSView, rect: egui::Rect, scale: f64) -> NSRect {
    let (x, top) = (f64::from(rect.min.x) * scale, f64::from(rect.min.y) * scale);
    let (width, height) = (
        f64::from(rect.width()) * scale,
        f64::from(rect.height()) * scale,
    );
    // AppKit の座標は、ふつう左下が原点（winit のビューは上下を返さない）。
    let y = if parent.isFlipped() {
        top
    } else {
        parent.bounds().size.height - top - height
    };
    NSRect::new(
        NSPoint::new(x, y),
        NSSize::new(width.max(1.0), height.max(1.0)),
    )
}

/// ビューを見えないところへ動かします（大きさはそのまま。スクリーンショットはその大きさで撮れる）。
fn park(view: &NSView) {
    let mut frame = view.frame();
    frame.origin = NSPoint::new(PARKED_X, 0.0);
    view.setFrame(frame);
}

/// ブラウザの NSView。
fn browser_view(browser: &Browser) -> Option<Retained<NSView>> {
    let handle = browser.host()?.window_handle();
    // SAFETY: CEF のブラウザのビュー。ブラウザが閉じるまである（閉じたら browsers から外す）。
    unsafe { Retained::retain(handle.cast::<NSView>()) }
}

/// 隠すビューがキーを受け取っていたら、egui の窓に戻します（隠れたページに打ち込まれないように）。
fn give_back_focus(parent: &NSView, view: &NSView) {
    let Some(window) = parent.window() else {
        return;
    };
    let Some(responder) = window.firstResponder() else {
        return;
    };
    let responder: &AnyObject = &responder;
    let inside = responder
        .downcast_ref::<NSView>()
        .is_some_and(|focused| focused.isDescendantOf(view));
    if inside {
        window.makeFirstResponder(Some(parent));
    }
}

// ---------------------------------------------------------------- アプリの中だけで開くページ

/// アプリの中だけで開くページ（PDF・mermaid の図）を開きます。ブラウザは窓の外（見えない所）に作り、
/// 出す場所は [`place_page`] と [`end_frame`] が決めます。返す番号は開くたびに新しく、閉じるときに渡します（[`close_page`]）。
///
/// - プロファイルは、内蔵ブラウザ（利用者のログインを持つ）と分けた、ディスクに書かない物です。
/// - 読み込みは自分の番号の URL と、ネットに出ない Chromium の中の物だけを通します（`local_page::allows_load`）。
/// - 移動・ポップアップ・ダウンロードは許しません。
/// - エージェントのタブにはしません（右の枠のタブの控え `Host::browsers` に入れず、targetId はページの控えに入れる。
///   [`is_page_target`]）。
///
/// CEF を始められなかった・まだ始まっていない・終えている途中なら、そのわけを返します。
pub(crate) fn open_page(page: LocalPage) -> Result<PageId, PageError> {
    if let Some(message) = lock(&FAILED).clone() {
        return Err(PageError::Failed(message));
    }
    if !STARTED.load(Ordering::SeqCst) || QUITTING.load(Ordering::SeqCst) {
        return Err(PageError::NotReady);
    }
    let id = lock(&PAGES).open(page);
    // egui の描き直しの途中でブラウザを作らない（作る間に CEF が受け口を呼ぶ）。メインのキューは頼んだ順に回るので、
    // 作る前に閉じた（[`close_page`]）ページは、ここで作らずに終わる。
    DispatchQueue::main().exec_async(move || create_page(id));
    Ok(id)
}

fn create_page(id: PageId) {
    let Some(url) = lock(&PAGES).entry_url(id) else {
        return;
    };
    let _ = create_parked_browser(id, &url, Profile::Page, PageClient::new(id));
}

/// 窓の外に作るブラウザのプロファイル（どちらもディスクに書かず、人の内蔵ブラウザのプロファイルと分ける）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    /// アプリの中だけで開くページ（PDF・mermaid の図）。
    Page,
    /// 共通の Web 検索の見えないページ。
    Search,
}

/// 窓の外に作れなかったわけ。
#[derive(Debug)]
enum NotCreated {
    /// CEF の控え（`Host`）がまだ無い・もう無い。
    NoHost,
    /// CEF がブラウザを作らなかった。
    NoBrowser,
}

/// `PAGES` に控えたページのブラウザを、窓の外（見えない所）に作って控えに付けます（アプリの中だけのページと、
/// 見えない検索のページで共通）。作れなかったら控えを外します。作る間に閉じたページなら、作ったブラウザを閉じます
/// （閉じ終えたことは、受け口の `on_before_close` に届く）。
fn create_parked_browser(
    page: PageId,
    url: &str,
    profile: Profile,
    mut client: Client,
) -> Result<(), NotCreated> {
    let made = HOST.with(|host| {
        let mut host = host.borrow_mut();
        let host = host.as_mut()?;
        let context = match profile {
            Profile::Page => &mut host.page_context,
            Profile::Search => &mut host.search_context,
        };
        if context.is_none() {
            // cache_path を空にすると、ディスクに書かない（クッキーも残さない）プロファイルになる。
            *context =
                cef::request_context_create_context(Some(&RequestContextSettings::default()), None);
        }
        let context = context.clone()?;
        Some((parked_child(&host.parent), context))
    });
    let Some((window, mut context)) = made else {
        lock(&PAGES).close(page);
        return Err(NotCreated::NoHost);
    };
    let created = cef::browser_host_create_browser_sync(
        Some(&window),
        Some(&mut client),
        Some(&CefString::from(url)),
        Some(&BrowserSettings::default()),
        Option::<&mut DictionaryValue>::None,
        Some(&mut context),
    );
    let Some(browser) = created else {
        lock(&PAGES).close(page);
        return Err(NotCreated::NoBrowser);
    };
    let attached = lock(&PAGES).attach(page, browser.identifier(), browser);
    // 作り終える前に閉じたページ（作る間に閉じた）なら、ここで閉じる（ロックの外で）。
    if let Err(browser) = attached {
        close_browser(&browser);
    }
    Ok(())
}

/// アプリの中だけのページを閉じます（タブを閉じたとき）。もう閉じていれば何もしません。
/// ブラウザを作り終える前でも、作り終えたときに閉じます（`local_page::Pages::attach`）。
pub(crate) fn close_page(page: PageId) {
    let browser = lock(&PAGES).close(page);
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            let slot = Slot::Page(page);
            host.wanted.retain(|(wanted, _)| *wanted != slot);
            host.shown.retain(|(shown, _)| *shown != slot);
        }
    });
    if let Some(browser) = browser {
        if let (Some(view), Some(parent)) = (
            browser_view(&browser),
            HOST.with(|host| host.borrow().as_ref().map(|host| host.parent.clone())),
        ) {
            give_back_focus(&parent, &view);
        }
        close_browser(&browser);
    }
}

fn close_browser(browser: &Browser) {
    if let Some(browser_host) = browser.host() {
        browser_host.close_browser(1);
    }
}

/// このページのブラウザを作り終えて、まだ開いているか（作り終えるまでは、場所だけ空けて待つ）。
pub(crate) fn page_has_view(page: PageId) -> bool {
    lock(&PAGES).browser(page).is_some()
}

/// このページがまだ控えにあるか（作っている途中も含む）。ブラウザを作れなかった・CEF の側で閉じた・アプリを
/// 終えている途中なら false（PDF のタブは、待ち続けずに失敗として出す）。
pub(crate) fn page_is_open(page: PageId) -> bool {
    lock(&PAGES).is_open(page)
}

/// この targetId が、アプリの中だけで開くページか（エージェントのブラウザのツールと、人のタブの一覧から外す）。
pub(crate) fn is_page_target(target: &str) -> bool {
    lock(&PAGES).has_target(target)
}

// page: このブラウザが描く、アプリの中だけのページの番号。（cef の wrap マクロは、欄に注を付けられない）
wrap_client! {
    struct PageClient {
        page: PageId,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(PageLifeSpan::new(self.page))
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            // ⌘1〜⌘4 でページから出られるよう、タブと同じ受け口。
            Some(TanacodeKeys::new())
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(PageRequests::new(self.page))
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(PageDownloads::new(self.page))
        }
    }
}

wrap_life_span_handler! {
    struct PageLifeSpan {
        page: PageId,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            _target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            // ポップアップは開かない（1 で取り消す）。
            1
        }

        fn on_before_dev_tools_popup(
            &self,
            _browser: Option<&mut Browser>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _use_default_window: Option<&mut ::std::os::raw::c_int>,
        ) {
            // 右クリックの「検証」で開く開発者ツールも、タブと同じく受け口の無い独り立ちの窓にする。
            use_dev_tools_parts(window_info, client);
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                ask_target(browser, Some(self.page));
            }
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser else {
                return;
            };
            let id = browser.identifier();
            // このページの番号（世代）の物だけを外す（番号は使い回さないので、あとで作ったページには触らない）。
            HOST.with(|host| {
                if let Some(host) = host.borrow_mut().as_mut() {
                    host.observers.remove(&id);
                    let slot = Slot::Page(self.page);
                    host.wanted.retain(|(wanted, _)| *wanted != slot);
                    host.shown.retain(|(shown, _)| *shown != slot);
                }
            });
            // 閉じ終えたブラウザを持つページだけを外す（遅れて届いても、あとで作ったページには触らない）。
            lock(&PAGES).closed(id);
        }
    }
}

wrap_request_handler! {
    struct PageRequests {
        page: PageId,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let main_frame = frame.is_none_or(|frame| frame.is_main() != 0);
            let allowed = request.is_some_and(|request| {
                local_page::allows_navigation(self.page, &request_url(request), main_frame)
            });
            // 1 で移動を取り消す。
            i32::from(!allowed)
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _target_url: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            // ⌘ を押したクリックなどで新しいタブに開くのも取り消す。
            1
        }

        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            Some(PageResources::new(self.page))
        }
    }
}

wrap_resource_request_handler! {
    struct PageResources {
        page: PageId,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let allowed = request
                .is_some_and(|request| local_page::allows_load(self.page, &request_url(request)));
            if allowed {
                ReturnValue::CONTINUE
            } else {
                ReturnValue::CANCEL
            }
        }

        fn resource_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            // 自分の番号の URL は、ここで中身を返す（ネットに出さない）。無い名前は 404。
            let request = request?;
            let path = local_page::file_path(self.page, &request_url(request))?;
            // ページが送った中身（POST）は、受ける口のあるページだけが受け取る（mermaid の図のページが描いた絵）。
            // 受けたら中身の無い返事（204）を返す。口の無いページへの POST は 404。
            if CefString::from(&request.method()).to_string() == POST_METHOD {
                let sink = lock(&PAGES).post_sink(self.page);
                let status = match sink {
                    Some(sink) => {
                        sink(&path, post_body(request));
                        PAGE_POST_ACCEPTED
                    }
                    None => PAGE_FILE_MISSING,
                };
                return Some(PageFile::new(
                    status,
                    "text/plain",
                    Arc::from(&b""[..]),
                    Arc::new(Mutex::new(0)),
                ));
            }
            let file = lock(&PAGES).file(self.page, &path);
            Some(match file {
                Some(file) => PageFile::new(
                    PAGE_FILE_OK,
                    file.mime,
                    file.bytes,
                    Arc::new(Mutex::new(0)),
                ),
                None => PageFile::new(
                    PAGE_FILE_MISSING,
                    "text/plain",
                    Arc::from(&b""[..]),
                    Arc::new(Mutex::new(0)),
                ),
            })
        }
    }
}

/// ページが中身を送るときの方法。
const POST_METHOD: &str = "POST";
/// ページが送った中身を受け取ったときの HTTP の状態（中身の無い返事）。
const PAGE_POST_ACCEPTED: i32 = 204;

/// 頼みに付いて送られた中身（バイト列の部分だけをつなぐ。ファイルの部分は読まない）。
fn post_body(request: &Request) -> Vec<u8> {
    let Some(data) = request.post_data() else {
        return Vec::new();
    };
    let mut elements = Vec::with_capacity(data.element_count());
    data.elements(Some(&mut elements));
    let mut body = Vec::new();
    for element in elements.into_iter().flatten() {
        let size = element.bytes_count();
        let start = body.len();
        body.resize(start + size, 0);
        let copied = element.bytes(size, body[start..].as_mut_ptr());
        body.truncate(start + copied);
    }
    body
}

/// ページのファイルを返すときの HTTP の状態（ある・無い）。
const PAGE_FILE_OK: i32 = 200;
const PAGE_FILE_MISSING: i32 = 404;

// status: HTTP の状態、mime: 種類、bytes: 中身、read: 渡し終えたバイト数（CEF の IO のスレッドから読む）。
wrap_resource_handler! {
    struct PageFile {
        status: i32,
        mime: &'static str,
        bytes: Arc<[u8]>,
        read: Arc<Mutex<usize>>,
    }

    impl ResourceHandler {
        fn open(
            &self,
            _request: Option<&mut Request>,
            handle_request: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            // 中身は手元にあるので、すぐに返す。
            if let Some(handle_request) = handle_request {
                *handle_request = 1;
            }
            1
        }

        fn response_headers(
            &self,
            response: Option<&mut Response>,
            response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            if let Some(response) = response {
                response.set_status(self.status);
                response.set_mime_type(Some(&CefString::from(self.mime)));
                response.set_header_by_name(
                    Some(&CefString::from("Cache-Control")),
                    Some(&CefString::from("no-store")),
                    1,
                );
                // ネットに出さない 2 段目: 読み込みの受け口を通らない物（WebSocket など）も、ページの中から止める。
                response.set_header_by_name(
                    Some(&CefString::from("Content-Security-Policy")),
                    Some(&CefString::from(local_page::CONTENT_SECURITY_POLICY)),
                    1,
                );
            }
            if let Some(length) = response_length {
                *length = i64::try_from(self.bytes.len()).unwrap_or(i64::MAX);
            }
        }

        fn skip(
            &self,
            bytes_to_skip: i64,
            bytes_skipped: Option<&mut i64>,
            _callback: Option<&mut ResourceSkipCallback>,
        ) -> ::std::os::raw::c_int {
            let mut read = lock(&self.read);
            let left = self.bytes.len() - *read;
            let skip = usize::try_from(bytes_to_skip).unwrap_or(0).min(left);
            *read += skip;
            if let Some(skipped) = bytes_skipped {
                *skipped = i64::try_from(skip).unwrap_or(0);
            }
            i32::from(skip > 0)
        }

        fn read(
            &self,
            data_out: *mut u8,
            bytes_to_read: ::std::os::raw::c_int,
            bytes_read: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> ::std::os::raw::c_int {
            let mut read = lock(&self.read);
            let chunk = &self.bytes[*read..];
            let size = chunk.len().min(usize::try_from(bytes_to_read).unwrap_or(0));
            if size > 0 && !data_out.is_null() {
                // SAFETY: CEF が渡した、bytes_to_read バイトの書き込み先。size はそれを超えない。
                unsafe { std::ptr::copy_nonoverlapping(chunk.as_ptr(), data_out, size) };
            }
            *read += size;
            if let Some(bytes_read) = bytes_read {
                *bytes_read = i32::try_from(size).unwrap_or(0);
            }
            // 0 で「終わり」。
            i32::from(size > 0)
        }
    }
}

// ダウンロードは、人の操作で始まった物（can_download）も、スクリプトが始めた物（on_before_download から）も、
// どちらも `local_page::download` で決めます。保存してよいページ（PDF）の自分の中身だけを、保存先を人に選ばせて
// 保存します（tanacode の PDF の保存ボタンと同じ）。止める物は on_before_download で続けず、念のため
// on_download_updated でも取り消します。
wrap_download_handler! {
    struct PageDownloads {
        page: PageId,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            let url = url.map(ToString::to_string).unwrap_or_default();
            i32::from(page_download(self.page, &[&url]) == local_page::Download::AskWhere)
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            _suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let decision = download_item.map_or(local_page::Download::Refuse, |item| {
                item_download(self.page, item)
            });
            if decision == local_page::Download::AskWhere
                && let Some(callback) = callback
            {
                // 保存先は人が選ぶ（空の場所と、ダイアログを出す印）。
                callback.cont(Some(&CefString::from("")), 1);
            }
            // 1: こちらで扱った（止める物は続けないので、既定の処理にも回らない）。
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let refused = download_item.is_none_or(|item| {
                item_download(self.page, item) == local_page::Download::Refuse
            });
            if refused && let Some(callback) = callback {
                callback.cancel();
            }
        }
    }
}

/// このページで始まったダウンロード（URL）をどうするか。
fn page_download(page: PageId, urls: &[&str]) -> local_page::Download {
    let allow_save = lock(&PAGES).allows_save(page);
    local_page::download(page, urls, allow_save)
}

/// このページで始まったダウンロード（CEF のダウンロード）をどうするか（ダウンロードの URL と元の URL の両方で見る）。
fn item_download(page: PageId, item: &DownloadItem) -> local_page::Download {
    let url = CefString::from(&item.url()).to_string();
    let original = CefString::from(&item.original_url()).to_string();
    page_download(page, &[&url, &original])
}

// ---------------------------------------------------------------- 共通の Web 検索の見えないページ

/// 読み込みが止んでから DOM を読むまで待つ時間（結果を描くスクリプトが動き終えるのを待つ）。
const SEARCH_SETTLE: Duration = Duration::from_millis(500);

/// 共通の Web 検索の見えないページ（`web_search::HiddenBrowser` の本物）。
///
/// - ページは窓の外（見えない所）に作り、画面には出しません（右の枠のタブにも、アプリの中だけのページの枠にも入れない）。
/// - プロファイルは、人の内蔵ブラウザのプロファイル・cookie と分けた、ディスクに書かない物です（`Host::search_context`）。
/// - 控えはアプリの中だけのページと同じ `PAGES` に入れ（中身のファイルは無い）、CDP の targetId もそこに控えるので、
///   エージェントのブラウザのツールと人のタブの一覧には出ません（[`is_page_target`]）。
/// - 移動は http・https だけ、ポップアップ・新しいタブ・ダウンロードは許しません。
/// - 読み込みが止んで [`SEARCH_SETTLE`] たったら、上の枠の DOM を HTML で受け取って返します。
/// - 返した待ちを落とすと（読み終えた・時間切れ）、ページを閉じます（[`HiddenPage`]）。
pub(crate) struct HiddenSearch;

/// 描き終えた中身を返す口（1 回だけ使う。読み込みの失敗・閉じたときにも使う）。
type SearchReply = Arc<Mutex<Option<oneshot::Sender<Result<Rendered, RenderError>>>>>;

fn reply_once(reply: &SearchReply, result: Result<Rendered, RenderError>) {
    if let Some(sender) = lock(reply).take() {
        let _ = sender.send(result);
    }
}

/// 見えないページ（検索のページ・PDF のページを描くページ）の番号。落とすとページを閉じます（メインのキューで）。
/// 同時に開くページの数の枠を持たせたら、閉じるのを頼んだあとで離します。
struct HiddenPage(PageId, Option<tokio::sync::OwnedSemaphorePermit>);

impl Drop for HiddenPage {
    fn drop(&mut self) {
        let page = self.0;
        let permit = self.1.take();
        DispatchQueue::main().exec_async(move || {
            close_page(page);
            drop(permit);
        });
    }
}

// ---------------------------------------------------------------- PDF のページを pdf.js で描く

/// PDF の選んだページを、同梱の pdf.js で PNG にする（`read_media::PdfPageRenderer` の本物）。ページの作りと、
/// 送り返された物の読み方は `pdf_pages.rs` にあり、ここは開く・閉じるだけです。
pub(crate) struct PdfPageImages;

impl crate::read_media::PdfPageRenderer for PdfPageImages {
    fn render(
        &self,
        pdf: Arc<[u8]>,
        pages: Vec<usize>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> crate::read_media::PageImagesFuture {
        use crate::read_media::PageImageError;
        Box::pin(async move {
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            let page = crate::pdf_pages::page(pdf, &pages, sender);
            let id = open_page(page).map_err(|error| match error {
                PageError::NotReady => PageImageError::NotReady,
                PageError::Failed(message) => PageImageError::Failed(message),
            })?;
            let _page = HiddenPage(id, Some(permit));
            crate::pdf_pages::collect(&mut receiver, &pages)
                .await
                .map_err(PageImageError::Failed)
        })
    }
}

/// 同時に開くページの数の枠（`web_search::OPEN_PAGES` の 1 枠）。ページが閉じ終えたとき（`on_before_close`）か、
/// ブラウザを作らずに終えたときに離します。
type SearchHold = Arc<Mutex<Option<tokio::sync::OwnedSemaphorePermit>>>;

fn release(hold: &SearchHold) {
    lock(hold).take();
}

impl HiddenBrowser for HiddenSearch {
    fn render(&self, url: String, permit: tokio::sync::OwnedSemaphorePermit) -> RenderFuture {
        let hold: SearchHold = Arc::new(Mutex::new(Some(permit)));
        Box::pin(async move {
            if let Some(message) = lock(&FAILED).clone() {
                return Err(RenderError::Failed(message));
            }
            if !STARTED.load(Ordering::SeqCst) || QUITTING.load(Ordering::SeqCst) {
                return Err(RenderError::NotReady);
            }
            let (sender, receiver) = oneshot::channel();
            let reply: SearchReply = Arc::new(Mutex::new(Some(sender)));
            let page = lock(&PAGES).open(LocalPage {
                entry: String::new(),
                files: Vec::new(),
                allow_save: false,
                on_post: None,
            });
            // 検索のページの枠は、閉じ終えたとき（`on_before_close`）に離すので、ここでは持たせない。
            let _page = HiddenPage(page, None);
            // egui の描き直しの途中でブラウザを作らない（作る間に CEF が受け口を呼ぶ）。作る前に閉じたページ
            // （時間切れ）は、作らずに終わる。
            DispatchQueue::main().exec_async(move || create_search_page(page, &url, reply, hold));
            receiver.await.unwrap_or(Err(RenderError::Closed))
        })
    }
}

/// 検索のページを作るときの空のページ。
const BLANK_PAGE: &str = "about:blank";

/// 検索のページが `url` へ移ってよいか。空のページは、検索の URL を開き始める前（`opened` が false）だけ。
fn search_may_open(url: &str, opened: bool) -> bool {
    url.starts_with("https://") || url.starts_with("http://") || (url == BLANK_PAGE && !opened)
}

/// 検索のページの始め方。検索はエージェントの操作なので、空のページで作って `navigator.webdriver` を true にし、
/// 済んでから `url` を開きます（`url` で作ると、最初のスクリプトに間に合わない）。
#[derive(Clone)]
struct SearchStart {
    url: String,
    /// `url` を開き始めたか。
    opened: Arc<AtomicBool>,
}

fn send_dev_tools(browser: &Browser, method: &str, params: &Value) -> Option<i32> {
    let id = NEXT_MESSAGE.fetch_add(1, Ordering::SeqCst);
    send_dev_tools_as(browser, id, method, params).then_some(id)
}

fn send_dev_tools_as(browser: &Browser, id: i32, method: &str, params: &Value) -> bool {
    let text = automation::message(id, method, params);
    browser
        .host()
        .is_some_and(|host| host.send_dev_tools_message(Some(text.as_bytes())) != 0)
}

/// 検索のページを「自動操作中」にします。返事は [`SearchAutomation`] に届きます。
fn automate_search(browser: &mut Browser, reply: &SearchReply, start: &SearchStart) {
    let failed = || {
        reply_once(
            reply,
            Err(RenderError::Failed(SEARCH_NOT_STARTED.to_owned())),
        );
    };
    let Some(browser_host) = browser.host() else {
        return failed();
    };
    let asked = NEXT_MESSAGE.fetch_add(1, Ordering::SeqCst);
    let mut observer = SearchAutomation::new(asked, reply.clone(), start.clone());
    let Some(registration) = browser_host.add_dev_tools_message_observer(Some(&mut observer))
    else {
        return failed();
    };
    let id = browser.identifier();
    HOST.with(|host| {
        if let Some(host) = host.borrow_mut().as_mut() {
            host.observers.entry(id).or_default().push(registration);
        }
    });
    // フレームは止めずに設定する（この接続では、止めたフレームを動かせない）。
    let frames = automation::auto_attach_params(true, false, false);
    if send_dev_tools(browser, automation::AUTO_ATTACH, &frames).is_none()
        || !send_dev_tools_as(
            browser,
            asked,
            automation::OVERRIDE,
            &automation::override_params(true),
        )
    {
        failed();
    }
}

const SEARCH_NOT_STARTED: &str = "検索のページを自動操作中の状態にできませんでした。";

// asked: `navigator.webdriver` を true にするメッセージの番号。
wrap_dev_tools_message_observer! {
    struct SearchAutomation {
        asked: i32,
        reply: SearchReply,
        start: SearchStart,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            browser: Option<&mut Browser>,
            message_id: ::std::os::raw::c_int,
            success: ::std::os::raw::c_int,
            _result: Option<&[u8]>,
        ) {
            if message_id != self.asked {
                return;
            }
            let frame = browser
                .filter(|_| success != 0)
                .and_then(|browser| browser.main_frame());
            let Some(frame) = frame else {
                reply_once(
                    &self.reply,
                    Err(RenderError::Failed(SEARCH_NOT_STARTED.to_owned())),
                );
                return;
            };
            self.start.opened.store(true, Ordering::SeqCst);
            frame.load_url(Some(&CefString::from(self.start.url.as_str())));
        }

        fn on_dev_tools_event(
            &self,
            browser: Option<&mut Browser>,
            method: Option<&CefString>,
            params: Option<&[u8]>,
        ) {
            let (Some(browser), Some(method)) = (browser, method) else {
                return;
            };
            let Ok(params) = serde_json::from_slice::<Value>(params.unwrap_or_default()) else {
                return;
            };
            let Some(path) = automation::attached_frame(&method.to_string(), &params) else {
                return;
            };
            for (method, params) in [
                (automation::OVERRIDE, automation::override_params(true)),
                (
                    automation::AUTO_ATTACH,
                    automation::auto_attach_params(true, false, false),
                ),
            ] {
                let (method, params) = automation::to_frame(&path, method, &params);
                let _ = send_dev_tools(browser, &method, &params);
            }
        }
    }
}

fn create_search_page(page: PageId, url: &str, reply: SearchReply, hold: SearchHold) {
    // 作る前に閉じたページ（時間切れ）は作らない。ブラウザが無いので、枠はここで離す。
    if !lock(&PAGES).is_open(page) {
        release(&hold);
        return;
    }
    let start = SearchStart {
        url: url.to_owned(),
        opened: Arc::default(),
    };
    let client = SearchClient::new(page, reply.clone(), hold.clone(), start);
    let failure = match create_parked_browser(page, BLANK_PAGE, Profile::Search, client) {
        Ok(()) => return,
        Err(NotCreated::NoHost) => RenderError::NotReady,
        Err(NotCreated::NoBrowser) => {
            RenderError::Failed("検索のページのブラウザを作成できませんでした。".to_owned())
        }
    };
    release(&hold);
    reply_once(&reply, Err(failure));
}

/// 見えない検索のページの、上の枠の DOM を読んで返します（読み込みが止んでから）。
fn read_search_source(page: PageId, reply: SearchReply) {
    if lock(&reply).is_none() {
        return;
    }
    let Some(browser) = lock(&PAGES).browser(page) else {
        return;
    };
    let Some(frame) = browser.main_frame() else {
        return;
    };
    let url = CefString::from(&frame.url()).to_string();
    if url == BLANK_PAGE {
        return;
    }
    let mut visitor = SearchSource::new(url, reply);
    frame.source(Some(&mut visitor));
}

// page: このブラウザが描く、見えない検索のページの番号。reply: 描き終えた中身を返す口。
// hold: 同時に開くページの数の枠（閉じ終えたときに離す）。start: ページの始め方。
wrap_client! {
    struct SearchClient {
        page: PageId,
        reply: SearchReply,
        hold: SearchHold,
        start: SearchStart,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(SearchLifeSpan::new(
                self.page,
                self.reply.clone(),
                self.hold.clone(),
                self.start.clone(),
            ))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(SearchLoad::new(self.page, self.reply.clone(), self.start.clone()))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(SearchRequests::new(self.start.clone()))
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(NoDownloads::new())
        }
    }
}

wrap_life_span_handler! {
    struct SearchLifeSpan {
        page: PageId,
        reply: SearchReply,
        hold: SearchHold,
        start: SearchStart,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            _target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            // ポップアップは開かない（1 で取り消す）。
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                // targetId を控えて、エージェントのブラウザのツールと人のタブの一覧から外す。
                ask_target(browser, Some(self.page));
                automate_search(browser, &self.reply, &self.start);
            }
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser else {
                return;
            };
            let id = browser.identifier();
            HOST.with(|host| {
                if let Some(host) = host.borrow_mut().as_mut() {
                    host.observers.remove(&id);
                }
            });
            lock(&PAGES).closed(id);
            reply_once(&self.reply, Err(RenderError::Closed));
            // 閉じ終えたので、同時に開くページの数の枠を離す。
            release(&self.hold);
        }
    }
}

wrap_load_handler! {
    struct SearchLoad {
        page: PageId,
        reply: SearchReply,
        start: SearchStart,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            _can_go_back: ::std::os::raw::c_int,
            _can_go_forward: ::std::os::raw::c_int,
        ) {
            // 検索の URL を開く前の、空のページの読み込みは数えない。
            if is_loading != 0 || !self.start.opened.load(Ordering::SeqCst) {
                return;
            }
            let (page, reply) = (self.page, self.reply.clone());
            if let Ok(when) = DispatchTime::try_from(SEARCH_SETTLE) {
                let _ = DispatchQueue::main().after(when, move || read_search_source(page, reply));
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            _failed_url: Option<&CefString>,
        ) {
            // 中の枠の失敗と、移動を取り消した物（ABORTED）は、検索の失敗にしない。
            if frame.is_none_or(|frame| frame.is_main() == 0) || error_code == Errorcode::ABORTED {
                return;
            }
            let text = error_text.map(ToString::to_string).unwrap_or_default();
            reply_once(&self.reply, Err(RenderError::LoadFailed(text)));
        }
    }
}

wrap_request_handler! {
    struct SearchRequests {
        start: SearchStart,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let web = request.is_some_and(|request| {
                let opened = self.start.opened.load(Ordering::SeqCst);
                search_may_open(&request_url(request), opened)
            });
            // 1 で移動を取り消す（最初の空のページと、http・https のほかへは移らない）。
            i32::from(!web)
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _target_url: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            // 新しいタブに開くのも取り消す。
            1
        }
    }
}

wrap_download_handler! {
    struct NoDownloads;

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            0
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            _download_item: Option<&mut DownloadItem>,
            _suggested_name: Option<&CefString>,
            _callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            // 1: こちらで扱った（続けないので、保存しない）。
            1
        }
    }
}

// url: 読んだときの上の枠の URL。reply: 描き終えた中身を返す口。
wrap_string_visitor! {
    struct SearchSource {
        url: String,
        reply: SearchReply,
    }

    impl CefStringVisitor {
        fn visit(&self, string: Option<&CefString>) {
            let html = string.map(ToString::to_string).unwrap_or_default();
            reply_once(
                &self.reply,
                Ok(Rendered {
                    url: self.url.clone(),
                    html,
                }),
            );
        }
    }
}

/// CEF の頼みの URL。
fn request_url(request: &Request) -> String {
    CefString::from(&request.url()).to_string()
}

// ---------------------------------------------------------------- CEF の仕事を回す

static IN_WORK: AtomicBool = AtomicBool::new(false);

fn work() {
    if !STARTED.load(Ordering::SeqCst) || IN_WORK.swap(true, Ordering::SeqCst) {
        return;
    }
    cef::do_message_loop_work();
    IN_WORK.store(false, Ordering::SeqCst);
}

/// CEF が「この時間のあとに回して」と言ってきたとき（どのスレッドからも来る）。
fn schedule(delay_ms: i64) {
    let delay = Duration::from_millis(delay_ms.max(0).unsigned_abs()).min(MAX_PUMP_DELAY);
    if delay.is_zero() {
        DispatchQueue::main().exec_async(work);
    } else if let Ok(when) = DispatchTime::try_from(delay) {
        let _ = DispatchQueue::main().after(when, work);
    }
}

/// 知らせが来なくても、ときどき回します（取りこぼしの保険）。
fn heartbeat() {
    if QUITTING.load(Ordering::SeqCst) {
        return;
    }
    work();
    if let Ok(when) = DispatchTime::try_from(Duration::from_millis(500)) {
        let _ = DispatchQueue::main().after(when, heartbeat);
    }
}

// ---------------------------------------------------------------- CEF の受け口

wrap_app! {
    struct TanacodeCefApp;

    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(command_line) = command_line else {
                return;
            };
            // 子プロセス（描画・GPU など）には付けない。
            if process_type.is_some_and(|kind| !kind.to_string().is_empty()) {
                return;
            }
            for switch in [
                // CDP は fd 3・4 のパイプで（ポートは開けない）。
                "remote-debugging-pipe",
                // Chrome の窓を勝手に出さない（タブはこちらで作る）。
                "no-startup-window",
                "noerrdialogs",
                "hide-crash-restore-bubble",
                "no-first-run",
                "no-default-browser-check",
                "disable-sync",
                // この Mac の中の先（localhost など）だけは、証明書を確かめられなくても開く（Chrome のときと同じ）。
                "allow-insecure-localhost",
                // 窓が隠れた・画面のロック中・見ていないタブでも描き、タイマーを遅くしない（スマホに映している間に
                // 絵が止まらないように。tanacode の unthrottle（backgroundThrottling を切る）に当たる）。
                // CEF では起動時にしか決められないので、映していないときも効く（そのぶん電池を使う）
                "disable-backgrounding-occluded-windows",
                "disable-renderer-backgrounding",
                "disable-background-timer-throttling",
            ] {
                command_line.append_switch(Some(&CefString::from(switch)));
            }
            // `remote-debugging-pipe` を付けると、人が操作しているタブの `navigator.webdriver` も true になる。
            // 全体の設定は切り、エージェントが操作するタブだけを true にする（`browser::Browsers::automate`）。
            command_line.append_switch_with_value(
                Some(&CefString::from("disable-blink-features")),
                Some(&CefString::from("AutomationControlled")),
            );
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(TanacodeProcessHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct TanacodeProcessHandler;

    impl BrowserProcessHandler {
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            schedule(delay_ms);
        }
    }
}

// opened: ページが開いたポップアップのブラウザなら、Chromium がどう開くと決めたか（[`opened_as`]。ほかは None）。
// first_load: エージェントが操作しているページが開いたポップアップなら、最初の読み込みを止める物。
// （cef の wrap マクロは、欄に注を付けられない）
wrap_client! {
    struct TanacodeClient {
        opened: Option<crate::browser::OpenedAs>,
        first_load: Option<PopupLoad>,
    }

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(TanacodeLifeSpan::new(self.opened, self.first_load.clone()))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            self.first_load.clone().map(PopupRequests::new)
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(TanacodeKeys::new())
        }
    }
}

// 開発者ツールの窓の受け口。タブの登録（`TanacodeLifeSpan`）もキーの受け口（`TanacodeKeys`）も持たないので、
// この受け口で作った窓は `on_after_created` が呼ばれず `Host` の browsers・targets に入らない（右の枠にも出ない）。
// ⌘1〜⌘4 も横取りしない。
wrap_client! {
    struct DevToolsClient;

    impl Client {}
}

/// ページにキーを渡す前に、アプリが拾うかを聞く口（[`set_key_hook`]）。
type KeyHook = Box<dyn Fn(egui::Key, egui::Modifiers, bool) -> bool>;

thread_local! {
    static KEY_HOOK: RefCell<Option<KeyHook>> = const { RefCell::new(None) };
}

/// ページにキーを渡す前に呼ぶものを決めます。`hook` は（キー、修飾キー、押し続けたくり返しか）を受け、
/// アプリで拾ったら `true`（ページには渡しません）。ページがキーを持っていると、OS はメニューより先に
/// ページのビューにキーを渡すので、⌘1〜⌘4 でページから出られるよう、ここで先に拾います。
pub(crate) fn set_key_hook(hook: impl Fn(egui::Key, egui::Modifiers, bool) -> bool + 'static) {
    KEY_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

/// 数字のキー（Windows の仮想キーの番号 `0x30`〜`0x39`）の順に並べた egui のキー。
const DIGIT_KEYS: [egui::Key; 10] = {
    use egui::Key::*;
    [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9]
};

/// 英字のキー（Windows の仮想キーの番号 `0x41`〜`0x5A`）の順に並べた egui のキー。
const LETTER_KEYS: [egui::Key; 26] = {
    use egui::Key::*;
    [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ]
};

/// CEF のキーの出来事を、egui のキーと修飾キーと、押し続けたくり返しかにします。
/// キーを押したとき（`RAWKEYDOWN`）の英字と数字だけ。ほかは拾いません。
fn egui_key(event: &KeyEvent) -> Option<(egui::Key, egui::Modifiers, bool)> {
    use cef::sys::cef_event_flags_t as Flags;
    if event.type_ != KeyEventType::RAWKEYDOWN {
        return None;
    }
    let code = u8::try_from(event.windows_key_code).ok()?;
    let key = match code {
        b'0'..=b'9' => DIGIT_KEYS[usize::from(code - b'0')],
        b'A'..=b'Z' => LETTER_KEYS[usize::from(code - b'A')],
        _ => return None,
    };
    let on = |flag: Flags| event.modifiers & flag.0 != 0;
    let modifiers = egui::Modifiers {
        alt: on(Flags::EVENTFLAG_ALT_DOWN),
        ctrl: on(Flags::EVENTFLAG_CONTROL_DOWN),
        shift: on(Flags::EVENTFLAG_SHIFT_DOWN),
        mac_cmd: on(Flags::EVENTFLAG_COMMAND_DOWN),
        command: on(Flags::EVENTFLAG_COMMAND_DOWN),
    };
    Some((key, modifiers, on(Flags::EVENTFLAG_IS_REPEAT)))
}

wrap_keyboard_handler! {
    struct TanacodeKeys;

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: *mut u8,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let Some((key, modifiers, repeat)) = event.and_then(egui_key) else {
                return 0;
            };
            let taken = KEY_HOOK.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|hook| hook(key, modifiers, repeat))
            });
            i32::from(taken)
        }
    }
}

/// 自動操作中のページが開いたポップアップの、最初の読み込みを止める物。
type PopupLoad = Arc<FirstLoad<Callback>>;

/// ポップアップの最初の読み込みを止めておく上限。`Browsers` が引き取らなければ、`navigator.webdriver` が正しくない
/// まま開かないように取り消す。
const FIRST_LOAD_LIMIT: Duration = Duration::from_secs(10);

/// 「自動操作中」のタブと、最初の読み込みを止めているポップアップ（どちらも targetId）。
#[derive(Default)]
struct AutomatedTabs {
    on: HashSet<String>,
    holding: HashMap<String, PopupLoad>,
    /// targetId が CEF に分かる前に、`Browsers` が決め終えたポップアップ（[`MAX_OPENED`] まで）。
    decided: Vec<String>,
}

impl AutomatedTabs {
    /// このタブが開いたポップアップの最初の読み込みを止めるか（人が操作しているタブからなら止めない）。
    fn holds_popups_of(&self, opener: Option<&str>) -> bool {
        opener.is_some_and(|opener| self.on.contains(opener))
    }
}

static AUTOMATED: LazyLock<Mutex<AutomatedTabs>> = LazyLock::new(Mutex::default);

/// `Browsers` が、タブを「自動操作中」にするかを決めた（設定は済んでいる）。止めている読み込みがあれば続けます。
pub(crate) fn note_automated(target: &str, on: bool) {
    let load = {
        let mut tabs = lock(&AUTOMATED);
        if on {
            tabs.on.insert(target.to_owned());
        } else {
            tabs.on.remove(target);
        }
        let load = tabs.holding.remove(target);
        if load.is_none() {
            if tabs.decided.len() >= MAX_OPENED {
                tabs.decided.remove(0);
            }
            tabs.decided.push(target.to_owned());
        }
        load
    };
    if let Some(callback) = load.and_then(|load| load.release()) {
        callback.cont();
    }
}

/// ポップアップの targetId が分かった。`Browsers` が既に決めていれば読み込みを続け、まだなら決まるのを待ちます。
fn hold_first_load(target: &str, load: PopupLoad) {
    let decided = {
        let mut tabs = lock(&AUTOMATED);
        let index = tabs.decided.iter().position(|known| known == target);
        match index {
            Some(index) => {
                tabs.decided.remove(index);
                true
            }
            None => {
                tabs.holding.insert(target.to_owned(), load.clone());
                false
            }
        }
    };
    if decided && let Some(callback) = load.release() {
        callback.cont();
    }
}

/// このブラウザのページが開くポップアップの、最初の読み込みを止めるか。
fn holds_popups(browser: &Browser) -> bool {
    let id = browser.identifier();
    let target = HOST.with(|host| host.borrow().as_ref()?.targets.get(&id).cloned());
    lock(&AUTOMATED).holds_popups_of(target.as_deref())
}

wrap_request_handler! {
    struct PopupRequests {
        load: PopupLoad,
    }

    impl RequestHandler {
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            let main = is_navigation != 0 && frame.is_none_or(|frame| frame.is_main() != 0);
            main.then(|| PopupResources::new(self.load.clone()))
        }
    }
}

wrap_resource_request_handler! {
    struct PopupResources {
        load: PopupLoad,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let Some(callback) = callback else {
                return ReturnValue::CONTINUE;
            };
            match self.load.arrive(callback.clone()) {
                Load::Continue => ReturnValue::CONTINUE,
                Load::Wait => ReturnValue::CONTINUE_ASYNC,
                Load::Cancel => ReturnValue::CANCEL,
            }
        }
    }
}

// opened・first_load: このブラウザが、ページが開いたポップアップのときの値（[`TanacodeClient`] から）。
wrap_life_span_handler! {
    struct TanacodeLifeSpan {
        opened: Option<crate::browser::OpenedAs>,
        first_load: Option<PopupLoad>,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            _target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            // ポップアップも窓の中に隠して作る（エージェントのタブになる。CDP の Target.targetCreated で分かる）。
            if let Some(window_info) = window_info {
                HOST.with(|host| {
                    if let Some(host) = host.borrow().as_ref() {
                        *window_info = parked_child(&host.parent);
                    }
                });
            }
            // Chromium が決めた開き方を、このポップアップのブラウザだけの受け口に持たせる（作り終えて targetId が
            // 分かったら [`remember_target`] が結び付ける。順に組み合わせない）。
            if let Some(client) = client {
                let first_load = browser
                    .is_some_and(|browser| holds_popups(browser))
                    .then(|| Arc::new(FirstLoad::new()));
                *client = Some(TanacodeClient::new(
                    Some(opened_as(target_disposition)),
                    first_load,
                ));
            }
            0
        }

        fn on_before_dev_tools_popup(
            &self,
            _browser: Option<&mut Browser>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _use_default_window: Option<&mut ::std::os::raw::c_int>,
        ) {
            // CEF は client と settings を元のタブの物にしてから呼ぶ。ボタン以外（右クリックの「検証」など）で
            // 開くときも、開発者ツールの窓をタブとして登録しないよう、[`show_dev_tools`] と同じ組に差し替える。
            use_dev_tools_parts(window_info, client);
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                if let Some(opened) = self.opened {
                    let mut by_id = lock(&OPENED_BY_ID);
                    if by_id.len() >= MAX_OPENED {
                        by_id.remove(0);
                    }
                    by_id.push((browser.identifier(), opened));
                }
                if let Some(load) = &self.first_load {
                    lock(&FIRST_LOADS).push((browser.identifier(), load.clone()));
                    let load = load.clone();
                    if let Ok(when) = DispatchTime::try_from(FIRST_LOAD_LIMIT) {
                        let _ = DispatchQueue::main().after(when, move || {
                            if let Some(callback) = load.expire() {
                                callback.cancel();
                            }
                        });
                    }
                }
                ask_target(browser, None);
            }
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser else {
                return;
            };
            let id = browser.identifier();
            // targetId が分からないまま閉じたポップアップの控えも残さない。
            lock(&OPENED_BY_ID).retain(|(known, _)| *known != id);
            lock(&FIRST_LOADS).retain(|(known, _)| *known != id);
            HOST.with(|host| {
                if let Some(host) = host.borrow_mut().as_mut() {
                    host.observers.remove(&id);
                    if let Some(target) = host.targets.remove(&id) {
                        host.browsers.remove(&target);
                        let mut tabs = lock(&AUTOMATED);
                        tabs.on.remove(&target);
                        tabs.holding.remove(&target);
                        drop(tabs);
                        let slot = Slot::Tab(target);
                        host.shown.retain(|(shown, _)| *shown != slot);
                    }
                }
            });
        }
    }
}

wrap_dev_tools_message_observer! {
    struct TargetObserver;

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            browser: Option<&mut Browser>,
            message_id: ::std::os::raw::c_int,
            success: ::std::os::raw::c_int,
            result: Option<&[u8]>,
        ) {
            let Some(browser) = browser else {
                return;
            };
            let asked = {
                let mut asked = lock(&ASKED);
                let found = asked.iter().position(|(message, _, _)| *message == message_id);
                found.map(|index| asked.remove(index).2)
            };
            let Some(page) = asked else {
                return;
            };
            let target = (success != 0)
                .then(|| serde_json::from_slice::<Value>(result.unwrap_or_default()).ok())
                .flatten()
                .and_then(|value| value["targetInfo"]["targetId"].as_str().map(str::to_owned));
            remember_target(browser, target, page);
        }
    }
}

/// 作ったブラウザの targetId を、そのブラウザの DevTools に聞きます（返事は TargetObserver に来る）。
fn ask_target(browser: &mut Browser, page: Option<PageId>) {
    let Some(browser_host) = browser.host() else {
        return;
    };
    let id = browser.identifier();
    let mut observer = TargetObserver::new();
    if let Some(registration) = browser_host.add_dev_tools_message_observer(Some(&mut observer)) {
        HOST.with(|host| {
            if let Some(host) = host.borrow_mut().as_mut() {
                host.observers.entry(id).or_default().push(registration);
            }
        });
    }
    let message = NEXT_MESSAGE.fetch_add(1, Ordering::SeqCst);
    lock(&ASKED).push((message, id, page));
    let sent = browser_host.execute_dev_tools_method(
        message,
        Some(&CefString::from("Target.getTargetInfo")),
        None,
    );
    if sent == 0 {
        lock(&ASKED).retain(|(asked, _, _)| *asked != message);
        remember_target(browser, None, page);
    }
}

/// Chromium が決めた開き方（`target_disposition`）を、内蔵ブラウザの扱いに直します（tanacode の browser-windows.ts の
/// open と同じ見分け。features を付けた window.open は NEW_POPUP、ほかはタブ）。
fn opened_as(disposition: WindowOpenDisposition) -> crate::browser::OpenedAs {
    if disposition == WindowOpenDisposition::NEW_POPUP {
        crate::browser::OpenedAs::Popup
    } else if disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB {
        crate::browser::OpenedAs::BackgroundTab
    } else {
        crate::browser::OpenedAs::Tab
    }
}

/// ページが開いたポップアップのブラウザの番号 → 開き方（targetId が分かるまでの控え）。
static OPENED_BY_ID: Mutex<Vec<(i32, crate::browser::OpenedAs)>> = Mutex::new(Vec::new());
/// 最初の読み込みを止めているポップアップのブラウザの番号（targetId が分かるまで）。
static FIRST_LOADS: Mutex<Vec<(i32, PopupLoad)>> = Mutex::new(Vec::new());
/// ページが開いたポップアップの targetId → 開き方（[`take_opened_as`] で受け取る）。
static OPENED: Mutex<Vec<(String, crate::browser::OpenedAs)>> = Mutex::new(Vec::new());
/// 受け取られずに残った控えの上限（[`OPENED_BY_ID`]・[`OPENED`] とも。溜まり続けないように、古い物から捨てる）。
const MAX_OPENED: usize = 50;

/// ページが開いたポップアップ（targetId）を、Chromium がどう開くと決めたか（1 度だけ受け取る）。分からなければ None。
pub(crate) fn take_opened_as(target: &str) -> Option<crate::browser::OpenedAs> {
    let mut opened = lock(&OPENED);
    let index = opened.iter().position(|(known, _)| known == target)?;
    Some(opened.remove(index).1)
}

/// ブラウザと targetId を結び、作り終えるのを待っているもの（[`create_target`]）に知らせます。
/// アプリの中だけのページ（`page`）なら、targetId をページの控えにだけ入れます（右の枠のタブにはしない）。
fn remember_target(browser: &mut Browser, target: Option<String>, page: Option<PageId>) {
    if let Some(page) = page {
        if let Some(target) = target {
            lock(&PAGES).set_target(page, target);
            // アプリの中だけのページ（PDF・mermaid）も、できたかを画面が毎フレーム読む。
            crate::wake::wake();
        }
        return;
    }
    let id = browser.identifier();
    let opened = {
        let mut by_id = lock(&OPENED_BY_ID);
        let index = by_id.iter().position(|(known, _)| *known == id);
        index.map(|index| by_id.remove(index).1)
    };
    if let (Some(target), Some(opened)) = (&target, opened) {
        let mut list = lock(&OPENED);
        if list.len() >= MAX_OPENED {
            list.remove(0);
        }
        list.push((target.clone(), opened));
    }
    if let Some(target) = &target {
        HOST.with(|host| {
            if let Some(host) = host.borrow_mut().as_mut() {
                host.targets.insert(id, target.clone());
                host.browsers.insert(target.clone(), browser.clone());
            }
        });
        let load = {
            let mut loads = lock(&FIRST_LOADS);
            let index = loads.iter().position(|(known, _)| *known == id);
            index.map(|index| loads.remove(index).1)
        };
        if let Some(load) = load {
            hold_first_load(target, load);
        }
        // 画面は、タブのビューができたか（`has_view`）を毎フレーム読むので、控えに入れたら起こす。
        crate::wake::wake();
    }
    let waiter = {
        let mut waiters = lock(&WAITERS);
        let found = waiters.iter().position(|(waiting, _)| *waiting == id);
        found.map(|index| waiters.remove(index).1)
    };
    if let Some(waiter) = waiter {
        let _ = waiter.send(target.ok_or_else(|| "タブの番号を取得できませんでした。".to_owned()));
    }
}

// ---------------------------------------------------------------- NSApplication に足す印

/// Chromium は、NSApp が `CrAppControlProtocol`（`isHandlingSendEvent` と `setHandlingSendEvent:`）を
/// 持つことを前提にしています。winit は自分の NSApplication の子クラスを使うので（差し替えられない）、
/// NSApplication そのものに、そのメソッドを足し、`sendEvent:` の間だけ印を立てます。
mod app_protocol {
    use objc2::{
        ffi,
        runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Imp, Sel},
        sel,
    };
    use std::sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    };

    static HANDLING: AtomicBool = AtomicBool::new(false);
    static ORIGINAL_SEND_EVENT: OnceLock<usize> = OnceLock::new();

    extern "C-unwind" fn is_handling(_this: &AnyObject, _cmd: Sel) -> Bool {
        Bool::new(HANDLING.load(Ordering::SeqCst))
    }

    extern "C-unwind" fn set_handling(_this: &AnyObject, _cmd: Sel, value: Bool) {
        HANDLING.store(value.as_bool(), Ordering::SeqCst);
    }

    extern "C-unwind" fn send_event(this: &AnyObject, cmd: Sel, event: *mut AnyObject) {
        let Some(original) = ORIGINAL_SEND_EVENT.get() else {
            return;
        };
        // SAFETY: もとの -[NSApplication sendEvent:] の実装。
        let original: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) =
            unsafe { std::mem::transmute(*original) };
        let was = HANDLING.swap(true, Ordering::SeqCst);
        original(this, cmd, event);
        HANDLING.store(was, Ordering::SeqCst);
    }

    pub(super) fn install() {
        let Some(class) = AnyClass::get(c"NSApplication") else {
            return;
        };
        let class = std::ptr::from_ref(class).cast_mut();
        // SAFETY: メソッドの型の文字列は、引数と返り値に合わせてある（c: BOOL、v: void、@: id、:: SEL）。
        unsafe {
            ffi::class_addMethod(
                class,
                sel!(isHandlingSendEvent),
                std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> Bool, Imp>(
                    is_handling,
                ),
                c"c@:".as_ptr(),
            );
            ffi::class_addMethod(
                class,
                sel!(setHandlingSendEvent:),
                std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, Bool), Imp>(
                    set_handling,
                ),
                c"v@:c".as_ptr(),
            );
            let method = ffi::class_getInstanceMethod(class, sel!(sendEvent:));
            if !method.is_null() {
                let replacement = std::mem::transmute::<
                    extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(send_event);
                let original = ffi::method_setImplementation(method.cast_mut(), replacement);
                if let Some(original) = original {
                    let _ = ORIGINAL_SEND_EVENT.set(original as usize);
                }
            }
            for name in [c"CrAppProtocol", c"CrAppControlProtocol", c"CefAppProtocol"] {
                if let Some(protocol) = AnyProtocol::get(name) {
                    ffi::class_addProtocol(class, protocol);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cef::sys::cef_event_flags_t as Flags;

    fn event(kind: KeyEventType, code: u8, flags: &[Flags]) -> KeyEvent {
        KeyEvent {
            type_: kind,
            windows_key_code: i32::from(code),
            modifiers: flags.iter().fold(0, |all, flag| all | flag.0),
            ..KeyEvent::default()
        }
    }

    #[test]
    fn 開発者ツールは親の無い見える窓に作り_タブのように窓の外へ隠さない() {
        let window = dev_tools_window();
        // 親のビューが無いので、CEF が独り立ちの窓を作る（tanacode の窓の子にしない）
        assert!(window.parent_view.is_null());
        assert_eq!(window.hidden, 0);
        assert_eq!(window.windowless_rendering_enabled, 0);
        assert!(window.bounds.width > 0 && window.bounds.height > 0);
        assert!(window.bounds.x >= 0 && window.bounds.y >= 0);
        // タブは見えないところ（PARKED_X）に作る。開発者ツールはそこに置かない
        assert_ne!(window.bounds.x, PARKED_X as i32);
    }

    #[test]
    fn 開発者ツールの道はタブの受け口と隠した子の窓を_受け口の無い組に差し替える() {
        // CEF が on_before_dev_tools_popup に渡すのと同じ、元のタブの値（隠した子の窓と TanacodeClient）から始める。
        // ボタンの道（show_dev_tools）も同じ関数を通る。
        let mut parent = 0_u8;
        let mut window = WindowInfo {
            parent_view: std::ptr::from_mut(&mut parent).cast(),
            bounds: cef::Rect {
                x: PARKED_X as i32,
                y: 0,
                width: 1280,
                height: 800,
            },
            ..WindowInfo::default()
        };
        let mut client = Some(TanacodeClient::new(None, None));
        assert!(client.as_ref().unwrap().life_span_handler().is_some());
        use_dev_tools_parts(Some(&mut window), Some(&mut client));
        assert!(window.parent_view.is_null());
        assert_eq!(window.bounds.x, dev_tools_window().bounds.x);
        assert_eq!(window.bounds.width, dev_tools_window().bounds.width);
        // タブの登録（life span）もキーの受け口も持たない受け口になる
        let client = client.expect("開発者ツールの受け口");
        assert!(client.life_span_handler().is_none());
        assert!(client.keyboard_handler().is_none());
        // 渡されなかった物（None）には触らない
        use_dev_tools_parts(None, None);
    }

    #[test]
    fn user_agent_は_chrome_のバージョンを残してアプリの名前を加える() {
        let product = user_agent_product();
        let version = env!("CARGO_PKG_VERSION");
        assert!(product.starts_with("Chrome/"));
        assert!(product.ends_with(&format!(".0.0.0 tanacode-ex/{version}")));
    }

    #[test]
    fn 読み込みを止めるのは自動操作中のタブが開いたポップアップだけ() {
        let mut tabs = AutomatedTabs::default();
        tabs.on.insert("agent".to_owned());
        assert!(tabs.holds_popups_of(Some("agent")));
        assert!(!tabs.holds_popups_of(Some("human")));
        assert!(!tabs.holds_popups_of(None));
    }

    #[test]
    fn 検索のページは最初の空のページと_http_だけへ移る() {
        assert!(search_may_open(BLANK_PAGE, false));
        assert!(!search_may_open(BLANK_PAGE, true));
        for opened in [false, true] {
            assert!(search_may_open("https://www.google.com/search?q=a", opened));
            assert!(!search_may_open("file:///etc/hosts", opened));
        }
    }

    #[test]
    fn ポップアップの読み込みは_browsers_が決めるのと_targetid_が分かるのと_どちらが先でも続く() {
        for decided_first in [true, false] {
            let target = format!("automation-test-{decided_first}");
            let load: PopupLoad = Arc::new(FirstLoad::new());
            if decided_first {
                note_automated(&target, true);
                hold_first_load(&target, load.clone());
            } else {
                hold_first_load(&target, load.clone());
                assert!(lock(&AUTOMATED).holding.contains_key(&target));
                note_automated(&target, true);
            }
            assert!(!lock(&AUTOMATED).holding.contains_key(&target));
            assert!(lock(&AUTOMATED).on.contains(&target));
            // 続けた後は、時間切れになっても取り消さない
            assert!(load.expire().is_none());
            note_automated(&target, false);
            assert!(!lock(&AUTOMATED).on.contains(&target));
        }
    }

    #[test]
    fn ページのキーは押したときの英字と数字だけを修飾キーとくり返しの印つきで拾う() {
        let down = KeyEventType::RAWKEYDOWN;
        let cmd = [Flags::EVENTFLAG_COMMAND_DOWN];
        let (key, modifiers, repeat) = egui_key(&event(down, b'1', &cmd)).unwrap();
        assert_eq!(key, egui::Key::Num1);
        assert!(modifiers.mac_cmd && modifiers.command && !repeat);
        assert!(!modifiers.alt && !modifiers.ctrl && !modifiers.shift);
        assert_eq!(
            egui_key(&event(down, b'4', &cmd)).unwrap().0,
            egui::Key::Num4
        );
        assert_eq!(
            egui_key(&event(down, b'0', &cmd)).unwrap().0,
            egui::Key::Num0
        );
        assert_eq!(egui_key(&event(down, b'A', &cmd)).unwrap().0, egui::Key::A);
        assert_eq!(egui_key(&event(down, b'Z', &cmd)).unwrap().0, egui::Key::Z);
        // ⌥・⌃・⇧ は修飾キーとして渡る（当たるかは表で照らすので、⌘1 には当たらない）。
        let extra = [
            Flags::EVENTFLAG_COMMAND_DOWN,
            Flags::EVENTFLAG_ALT_DOWN,
            Flags::EVENTFLAG_CONTROL_DOWN,
            Flags::EVENTFLAG_SHIFT_DOWN,
        ];
        let (key, modifiers, _) = egui_key(&event(down, b'1', &extra)).unwrap();
        assert!(modifiers.alt && modifiers.ctrl && modifiers.shift);
        assert_eq!(crate::shortcuts::page_shortcut(key, modifiers), None);
        assert_eq!(
            crate::shortcuts::page_shortcut(key, egui_key(&event(down, b'1', &cmd)).unwrap().1),
            Some(crate::shortcuts::Shortcut::FocusList)
        );
        // くり返しの印が渡る。
        let repeat = [Flags::EVENTFLAG_COMMAND_DOWN, Flags::EVENTFLAG_IS_REPEAT];
        assert!(egui_key(&event(down, b'2', &repeat)).unwrap().2);
        // 押したとき以外（字・離した）と、英字と数字でないキー（Tab・矢印・小文字の番号）は拾わない。
        assert!(egui_key(&event(KeyEventType::CHAR, b'1', &cmd)).is_none());
        assert!(egui_key(&event(KeyEventType::KEYUP, b'1', &cmd)).is_none());
        assert!(egui_key(&event(KeyEventType::KEYDOWN, b'1', &cmd)).is_none());
        assert!(egui_key(&event(down, 0x09, &cmd)).is_none());
        assert!(egui_key(&event(down, 0x26, &cmd)).is_none());
        assert!(egui_key(&event(down, b'a', &cmd)).is_none());
    }
}
