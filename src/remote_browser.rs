//! 遠隔操作のスマホの画面に、Mac の内蔵ブラウザのタブを映す。
//! tanacode の `browser-mirror.ts`（BrowserMirrorTabs・Start・Stop・Done・Input・Navigate）と同じ作りです。
//!
//! 決めたこと（tanacode と同じ）:
//! - スマホが映すと頼んだときだけ映す。止めた・切れた・裏に回った・タブが消えたら止める
//! - 絵は、変わったときだけ JPEG で送る（CDP の `Page.startScreencast`）。次の絵は、スマホが描き終えたと知らせ（`done`）、
//!   決めた間隔がたつまで受け取らない（ack を遅らせる）。知らせが来なくても `DONE_TIMEOUT` で次へ進む。節約は間隔をあけて画質を下げる
//! - 1 つの接続が映すのは 1 つのタブ。1 つのタブの screencast は 1 本なので、別の接続が同じタブを映し始めたら、前の接続は止める
//! - どのページも映す。操作はタップ・スクロール・文字・決まったキー・戻る・進む・読み込み直し・URL への移動
//!   （http と https だけ。tanacode と同じ）。スマホから開いた先は、エージェントに許す先には足さない（tanacode と同じ）
//! - 絵は記録に残さない
//! - ブラウザへの頼み（始める・ack・止める）は待ち受けのループで待たない（ブラウザが返事をしなくても、会話や確認を送り続ける）。
//!   タブごとの 1 本の列に積み、積んだ順に送る（古い「止める」が新しい「始める」を追い越さない）

use crate::browser::MirrorTab;
use crate::browser_act::PageWidth;
use crate::cdp::{Cdp, Event};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;

/// 絵の間隔と JPEG の画質（tanacode と同じ。ふつう: 毎秒 5 枚まで / 節約: 毎秒 1 枚まで）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mode {
    pub interval: Duration,
    pub quality: u8,
}

pub(crate) const NORMAL: Mode = Mode {
    interval: Duration::from_millis(200),
    quality: 70,
};
pub(crate) const SAVER: Mode = Mode {
    interval: Duration::from_millis(1000),
    quality: 40,
};
/// スマホが描き終えたと知らせてこないときに、次の絵を受け取るまでの長さ（tanacode と同じ）。
pub(crate) const DONE_TIMEOUT: Duration = Duration::from_secs(3);
/// 送る絵の大きさの上限（画素。スマホの値が壊れていても、大きすぎる絵を作らないように）。
const MAX_FRAME_SIZE: f64 = 2400.0;
/// スマホが渡す映し方の大きさの範囲（画素。tanacode と同じ）。
const MAX_OPTION_SIZE: f64 = 4000.0;
/// スマホから打つ字の長さの上限（tanacode と同じ）。
const MAX_TEXT_CHARS: usize = 10_000;
/// スクロールの量の上限（絵の幅・高さの何倍か。tanacode と同じ）。
const MAX_DELTA: f64 = 10.0;
/// 1 つの接続で、まだブラウザに送っていない操作を並べておける数（超えたら捨てる。1 つは多くても `MAX_TEXT_CHARS` 字）。
pub(crate) const MAX_QUEUED_INPUT: usize = 256;
/// 映し始めるとき、タブを探す（ブラウザの控えの鍵を待つ）のを待つ長さ。エージェントのツールが控えを使っている間も、
/// 同じタブの列の「止める」や ack をこれより長く待たせない（越えたら始めず、スマホは映し直せる）。
const FIND_TIMEOUT: Duration = Duration::from_secs(2);
/// ack・頼み直しをブラウザが断ったが、タブはまだあるときに、やり直す回数と間（一時的な断りに備える）。
const MAX_RETRIES: u32 = 3;
const RETRY_WAIT: Duration = Duration::from_millis(200);

/// ブラウザのタブの持ち主（Mac のブラウザのタブと同じ。鍵と、スマホに出す名前）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    pub key: String,
    pub label: String,
}

/// スマホが渡す映し方（絵の大きさと節約）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Options {
    pub width: f64,
    pub height: f64,
    pub saver: bool,
}

/// 映し方の形を確かめる（大きさは 1〜4000 の画素。壊れていれば `None`）。
pub(crate) fn options(value: &Value) -> Option<Options> {
    let size = |key: &str| {
        value[key]
            .as_f64()
            .filter(|size| size.is_finite() && (1.0..=MAX_OPTION_SIZE).contains(size))
    };
    Some(Options {
        width: size("width")?,
        height: size("height")?,
        saver: value["saver"].as_bool().unwrap_or(false),
    })
}

/// スマホの補助のキー（文字のキーは `Input::Text` で送る。tanacode と同じ 8 個）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Enter,
    Backspace,
    Tab,
    Escape,
    ArrowLeft,
    ArrowUp,
    ArrowRight,
    ArrowDown,
}

/// キーの ID（DOM の `key`。`code` も同じ）・`windowsVirtualKeyCode`・打つ字・スマホのボタンに出す名前（並びはボタンの並び）。
const KEYS: [(Key, &str, u32, Option<&str>, &str); 8] = [
    (Key::Enter, "Enter", 13, Some("\r"), "⏎"),
    (Key::Backspace, "Backspace", 8, None, "⌫"),
    (Key::Tab, "Tab", 9, None, "Tab"),
    (Key::Escape, "Escape", 27, None, "Esc"),
    (Key::ArrowLeft, "ArrowLeft", 37, None, "←"),
    (Key::ArrowUp, "ArrowUp", 38, None, "↑"),
    (Key::ArrowRight, "ArrowRight", 39, None, "→"),
    (Key::ArrowDown, "ArrowDown", 40, None, "↓"),
];

impl Key {
    fn from_id(id: &str) -> Option<Self> {
        KEYS.iter()
            .find(|(_, name, ..)| *name == id)
            .map(|(key, ..)| *key)
    }

    fn spec(self) -> (&'static str, u32, Option<&'static str>) {
        KEYS.iter()
            .find(|(key, ..)| *key == self)
            .map(|(_, name, code, text, _)| (*name, *code, *text))
            .unwrap_or(("", 0, None))
    }
}

/// スマホの操作。`x`・`y` は絵の中の位置（0〜1）、スクロールの量は絵の幅・高さの何倍か。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Input {
    Tap { x: f64, y: f64 },
    Scroll { x: f64, y: f64, dx: f64, dy: f64 },
    Text(String),
    Key(Key),
}

/// スマホから届いた操作の形を確かめる（壊れた・知らない形は `None`。tanacode の `sanitizeMirrorInput` と同じ）。
pub(crate) fn input(value: &Value) -> Option<Input> {
    let unit = |key: &str| {
        value[key]
            .as_f64()
            .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
    };
    let delta = |key: &str| {
        value[key]
            .as_f64()
            .filter(|n| n.is_finite() && n.abs() <= MAX_DELTA)
    };
    match value["type"].as_str()? {
        "tap" => Some(Input::Tap {
            x: unit("x")?,
            y: unit("y")?,
        }),
        "scroll" => Some(Input::Scroll {
            x: unit("x")?,
            y: unit("y")?,
            dx: delta("deltaX")?,
            dy: delta("deltaY")?,
        }),
        "text" => value["text"]
            .as_str()
            .filter(|text| !text.is_empty() && text.chars().count() <= MAX_TEXT_CHARS)
            .map(|text| Input::Text(text.to_owned())),
        "key" => value["key"].as_str().and_then(Key::from_id).map(Input::Key),
        _ => None,
    }
}

/// 操作を、映しているタブに送ります（`page` は最後に送った絵の CSS の大きさ。まだ絵が無ければ、位置の要る操作はしない）。
pub(crate) async fn dispatch(cdp: &Cdp, session: &str, page: Option<(f64, f64)>, input: &Input) {
    let send = async |method: &str, params: Value| {
        let _ = cdp.call(method, params, Some(session)).await;
    };
    match input {
        Input::Tap { x, y } => {
            let Some((width, height)) = page else { return };
            let (x, y) = (x * width, y * height);
            send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y }),
            )
            .await;
            send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 }),
            )
            .await;
            send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1 }),
            )
            .await;
        }
        Input::Scroll { x, y, dx, dy } => {
            let Some((width, height)) = page else { return };
            send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseWheel", "x": x * width, "y": y * height, "deltaX": dx * width, "deltaY": dy * height }),
            )
            .await;
        }
        Input::Text(text) => send("Input.insertText", json!({ "text": text })).await,
        Input::Key(key) => {
            let (name, code, text) = key.spec();
            let mut down = json!({ "type": "keyDown", "key": name, "code": name, "windowsVirtualKeyCode": code });
            if let Some(text) = text {
                down["text"] = json!(text);
            }
            send("Input.dispatchKeyEvent", down).await;
            send(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": name, "code": name, "windowsVirtualKeyCode": code }),
            )
            .await;
        }
    }
}

/// 戻る・進む・読み込み直し・URL への移動。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Navigation {
    Back,
    Forward,
    Reload,
    /// http か https の URL（tanacode と同じ。ほかは開かない）。
    Open {
        url: String,
    },
}

/// 移動の頼みの形を確かめる（壊れた・開けない URL は `None`）。
pub(crate) fn navigation(value: &Value) -> Option<Navigation> {
    match value["navigation"].as_str()? {
        "back" => Some(Navigation::Back),
        "forward" => Some(Navigation::Forward),
        "reload" => Some(Navigation::Reload),
        "open" => {
            let url = crate::browser::user_url(value["url"].as_str()?)?;
            // http・https で、行き先の読める URL だけ（アドレス欄と同じ確かめ）
            crate::browser::origin_of(&url).ok()?;
            Some(Navigation::Open { url })
        }
        _ => None,
    }
}

/// 移動します（戻る・進む先が無ければ `false`）。
pub(crate) async fn navigate(cdp: &Cdp, session: &str, navigation: &Navigation) -> bool {
    let call = async |method: &str, params: Value| cdp.call(method, params, Some(session)).await;
    match navigation {
        Navigation::Back | Navigation::Forward => {
            let Ok(history) = call("Page.getNavigationHistory", json!({})).await else {
                return false;
            };
            let Some(current) = history["currentIndex"].as_i64() else {
                return false;
            };
            let step = if *navigation == Navigation::Back {
                -1
            } else {
                1
            };
            let Some(entry) = usize::try_from(current + step)
                .ok()
                .and_then(|index| history["entries"].get(index))
                .and_then(|entry| entry["id"].as_i64())
            else {
                return false;
            };
            call("Page.navigateToHistoryEntry", json!({ "entryId": entry }))
                .await
                .is_ok()
        }
        Navigation::Reload => call("Page.reload", json!({})).await.is_ok(),
        Navigation::Open { url } => call("Page.navigate", json!({ "url": url })).await.is_ok(),
    }
}

/// 頼み（`call`）の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BrowserKind {
    /// 映せるタブの一覧（持ち主ごと。URL と題も）。
    Tabs,
    /// 戻る・進む・読み込み直し・URL への移動。
    Navigate,
    /// 持ち主のタブで URL を開く（タブが無ければ作る。Mac のアドレス欄と同じ）。
    Open,
    /// ページの幅（全幅・スマホ・タブレット）。
    Width,
}

impl BrowserKind {
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "browser_tabs" => Some(Self::Tabs),
            "browser_navigate" => Some(Self::Navigate),
            "browser_open" => Some(Self::Open),
            "browser_width" => Some(Self::Width),
            _ => None,
        }
    }
}

/// 持ち主が、その会話のエージェントのブラウザのタブの持ち主の 1 つか（ほかのチャンネルのタブは映さない）。
pub(crate) fn owner_of<'a>(owners: Option<&'a [Owner]>, key: &str) -> Option<&'a Owner> {
    owners?.iter().find(|owner| owner.key == key)
}

/// 頼みに応えます（`owners` は、その会話のエージェントのブラウザのタブの持ち主）。
pub(crate) async fn answer(
    browsers: &crate::browser::Browsers,
    owners: Option<&[Owner]>,
    kind: BrowserKind,
    message: &Value,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::remote_contents::Failure;
    let owners = owners.ok_or(Failure::NoWorkspace)?;
    match kind {
        BrowserKind::Tabs => {
            let mut groups = Vec::new();
            for owner in owners {
                let mut tabs = Vec::new();
                // 題と URL は控えを使う（ページに尋ねると、固まったタブで一覧が待たされる）
                for tab in browsers.mirror_tabs(&owner.key).await {
                    tabs.push(json!({ "target": tab.target, "title": tab.title, "url": tab.url, "current": tab.current }));
                }
                let width = PageWidth::of(browsers.viewport(&owner.key)).map(PageWidth::id);
                groups.push(json!({ "owner": owner.key, "label": owner.label, "tabs": tabs, "width": width }));
            }
            // スマホのキーのボタン（ID と名前）
            let keys: Vec<Value> = KEYS
                .iter()
                .map(|(_, id, _, _, label)| json!({ "key": id, "label": label }))
                .collect();
            Ok(json!({ "owners": groups, "keys": keys }))
        }
        BrowserKind::Open => {
            let owner = message["owner"].as_str().ok_or(Failure::BadRequest)?;
            let owner = owner_of(Some(owners), owner).ok_or(Failure::NotFound)?;
            let url = message["url"]
                .as_str()
                .filter(|url| url.chars().count() <= MAX_TEXT_CHARS)
                .and_then(crate::browser::user_url)
                .ok_or(Failure::BadRequest)?;
            Ok(match browsers.open_address(&owner.key, &url).await {
                Ok(()) => json!({ "done": true }),
                Err(reason) => json!({ "done": false, "reason": reason }),
            })
        }
        BrowserKind::Width => {
            let owner = message["owner"].as_str().ok_or(Failure::BadRequest)?;
            let owner = owner_of(Some(owners), owner).ok_or(Failure::NotFound)?;
            let width = message["width"].as_str().and_then(PageWidth::from_id);
            let width = width.ok_or(Failure::BadRequest)?;
            Ok(match browsers.set_width(&owner.key, width).await {
                Ok(()) => json!({ "done": true }),
                Err(reason) => json!({ "done": false, "reason": reason }),
            })
        }
        BrowserKind::Navigate => {
            let owner = message["owner"].as_str().ok_or(Failure::BadRequest)?;
            let owner = owner_of(Some(owners), owner).ok_or(Failure::NotFound)?;
            let target = message["target"].as_str().ok_or(Failure::BadRequest)?;
            let navigation = navigation(message).ok_or(Failure::BadRequest)?;
            let tab = browsers
                .mirror_tab(&owner.key, target)
                .await
                .ok_or(Failure::NotFound)?;
            // 人がアドレス欄から開いた先は、机のアドレス欄と同じく、そのタブにオリジンを許す（そのタブでエージェントも
            // 続けて使える）。エージェントに許す先（設定の一覧）には足さない。
            if let Navigation::Open { url } = &navigation
                && let Ok(origin) = crate::browser::origin_of(url)
                && !browsers.allow_in_tab(&owner.key, target, &origin).await
            {
                return Err(Failure::NotFound);
            }
            Ok(json!({ "done": navigate(&tab.cdp, &tab.session, &navigation).await }))
        }
    }
}

/// スマホに映しているタブ（ターゲットの ID。Mac のブラウザのタブに「スマホに映しています」を出すのに使う）。
#[derive(Clone, Default)]
pub(crate) struct Mirrored(Arc<std::sync::Mutex<BTreeSet<String>>>);

impl PartialEq for Mirrored {
    /// 同じ物を指すか。
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Mirrored {
    /// このタブを、今スマホに映しているか。
    pub(crate) fn contains(&self, target: &str) -> bool {
        lock(&self.0).contains(target)
    }

    /// 映しているタブを入れ替える（持ち主の表から作り直す。スクショのテストでも使う）。
    pub(crate) fn set(&self, targets: BTreeSet<String>) {
        *lock(&self.0) = targets;
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// タブへの CDP の頼み。タブ（ターゲットの ID）ごとの 1 本の列で、積んだ順に 1 つずつ送る
/// （別々のタスクで送ると、古い接続の「止める」が新しい「始める」より後に届き、映しが止まったままになるため）。
/// 列の鍵がターゲットの ID なのは、スマホの頼みに書いてあり、待ち受けのループが待たずに積めるから
/// （session はブラウザの控えを読まないと分からない）。
enum Job {
    /// 映し始める（`find` でタブを探し、`claim` をそのタブの持ち主にしてから screencast を頼む。済んだら `reply` に、
    /// 始めたタブと、始める前に作った知らせの口を返す）。
    Start {
        claim: u64,
        find: Find,
        params: Value,
        reply: oneshot::Sender<Option<(MirrorTab, broadcast::Receiver<Event>)>>,
    },
    /// 絵を受け取った（今も `claim` が持ち主のときだけ送る。タブが無くなっていたら `gone` に知らせる）。
    Ack {
        claim: u64,
        tab: Tab,
        frame: i64,
        trouble: mpsc::UnboundedSender<Trouble>,
    },
    /// screencast を頼み直す（今も `claim` が持ち主のときだけ。まだ絵の番号を知らないうちに知らせを取りこぼしたとき）。
    Restart {
        claim: u64,
        tab: Tab,
        params: Value,
        trouble: mpsc::UnboundedSender<Trouble>,
    },
    /// 映すのをやめる（今も `claim` が持ち主のときだけ止める。あとから別の頼みが持ち主になっていれば、止めずに渡す）。
    Stop { claim: u64, tab: Tab },
}

/// 映すタブを探すもの（ブラウザの控えを読むので待つ。列の中で待つ）。
pub(crate) type Find =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<MirrorTab>> + Send>>;

/// 頼みを送る先（CDP と、タブの session）。
#[derive(Clone)]
struct Tab {
    cdp: Cdp,
    session: String,
}

#[derive(Default)]
struct Lanes {
    /// タブ（ターゲットの ID）→ 持ち主（映し始めた頼みの番号）。1 つのタブの screencast は 1 本なので、持ち主も 1 つ。
    owners: HashMap<String, u64>,
    /// タブ（ターゲットの ID）→ そのタブの頼みの列（積んだ物を送り終えて、持ち主もいなくなると閉じる）。
    lanes: HashMap<String, mpsc::UnboundedSender<Job>>,
}

/// どの頼みがどのタブを映しているか（待ち受けで 1 つ）。タブへの頼みは、ここでタブごとの列に積む。
pub(crate) struct Registry {
    state: Arc<std::sync::Mutex<Lanes>>,
    mirrored: Mirrored,
    /// 映し始める頼みの番号（待ち受けの中で一意。接続をまたいでも重ならない）。
    next_claim: AtomicU64,
}

impl Registry {
    pub(crate) fn new(mirrored: Mirrored) -> Self {
        Self {
            state: Arc::default(),
            mirrored,
            next_claim: AtomicU64::new(0),
        }
    }

    /// 映し始める頼みを、タブの列に積む。待ち受けのループから呼ぶ（番号を取るのと積むのを同じ所で、待たずに
    /// するので、続けて来た頼みは来た順に積まれ、後の頼みが持ち主になる）。済むのは [`Starting::finish`] で待つ。
    pub(crate) fn start(
        self: &Arc<Self>,
        target: String,
        options: Options,
        find: Find,
    ) -> Starting {
        let mode = if options.saver { SAVER } else { NORMAL };
        let size = |value: f64| value.round().clamp(1.0, MAX_FRAME_SIZE);
        let params = json!({
            "format": "jpeg",
            "quality": mode.quality,
            "maxWidth": size(options.width),
            "maxHeight": size(options.height),
            "everyNthFrame": 1,
        });
        let claim = self.next_claim.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, started) = oneshot::channel();
        self.push(
            &target,
            Job::Start {
                claim,
                find,
                params: params.clone(),
                reply,
            },
        );
        Starting {
            registry: self.clone(),
            claim,
            target,
            mode,
            params,
            started,
        }
    }

    /// そのタブを今も `claim` が持っているか（別の頼みが映し始めたら `false`）。
    fn owned(&self, target: &str, claim: u64) -> bool {
        owner_is(&self.state, target, claim)
    }

    /// タブの列に積む（列が無ければ作る）。積んだ順がそのまま送る順になる。
    fn push(&self, target: &str, job: Job) {
        let mut state = lock(&self.state);
        let job = match state.lanes.get(target) {
            Some(lane) => match lane.send(job) {
                Ok(()) => return,
                Err(error) => error.0,
            },
            None => job,
        };
        let (lane, jobs) = mpsc::unbounded_channel();
        let _ = lane.send(job);
        state.lanes.insert(target.to_owned(), lane);
        // 待ち受けが終わったあと（ランタイムが無い）なら送らない（ブラウザも一緒に終わる）
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(run_lane(
                self.state.clone(),
                self.mirrored.clone(),
                target.to_owned(),
                jobs,
            ));
        }
    }
}

fn owner_is(state: &std::sync::Mutex<Lanes>, target: &str, claim: u64) -> bool {
    lock(state).owners.get(target) == Some(&claim)
}

/// 持ち主を替え、Mac に出す「映しているタブ」を作り直す。
fn set_owner(
    state: &std::sync::Mutex<Lanes>,
    mirrored: &Mirrored,
    target: &str,
    owner: Option<u64>,
) {
    let mut state = lock(state);
    match owner {
        Some(owner) => state.owners.insert(target.to_owned(), owner),
        None => state.owners.remove(target),
    };
    mirrored.set(state.owners.keys().cloned().collect());
}

/// 1 つのタブの列を、積んだ順に送る。積まれた物が無く、持ち主もいなければ、列を外して終わる
/// （外すのと積むのは同じ鍵の中なので、積んだ物を取りこぼさない）。
async fn run_lane(
    state: Arc<std::sync::Mutex<Lanes>>,
    mirrored: Mirrored,
    target: String,
    mut jobs: mpsc::UnboundedReceiver<Job>,
) {
    loop {
        let next = {
            let mut lanes = lock(&state);
            match jobs.try_recv() {
                Ok(job) => Some(job),
                Err(_) if !lanes.owners.contains_key(&target) => {
                    lanes.lanes.remove(&target);
                    return;
                }
                Err(_) => None,
            }
        };
        let job = match next {
            Some(job) => job,
            None => match jobs.recv().await {
                Some(job) => job,
                None => return,
            },
        };
        run(&state, &mirrored, &target, job).await;
    }
}

/// ack・頼み直しが通らなかったわけ（映している接続に知らせ、止める）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// タブが無くなっていた（ブラウザのターゲットの一覧に無い）。
    Gone,
    /// タブはあるが、やり直しても断られた。
    Refused,
}

impl Trouble {
    /// スマホに送る `mirror_stopped` の `reason` の ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Gone => "gone",
            Self::Refused => "refused",
        }
    }
}

/// タブの頼み（ack・頼み直し）を送る。断られたら、タブが本当に無いかをターゲットの一覧（ID）で確かめ、無ければ
/// `Gone`、あれば一時的な断りとして `RETRY_WAIT` おいて `MAX_RETRIES` 回までやり直し、それでも断られたら `Refused` を
/// 知らせる。ブラウザが終わった（`Closed`）ときは、知らせの口が閉じて止まるので何もしない。持ち主が替わったらやめる。
async fn send_kept(
    state: &std::sync::Mutex<Lanes>,
    target: &str,
    claim: u64,
    tab: &Tab,
    method: &str,
    params: Value,
    trouble: &mpsc::UnboundedSender<Trouble>,
) {
    for attempt in 0..=MAX_RETRIES {
        if !owner_is(state, target, claim) {
            return;
        }
        match tab
            .cdp
            .call(method, params.clone(), Some(&tab.session))
            .await
        {
            Ok(_) | Err(crate::cdp::CdpError::Closed) => return,
            Err(_) => {}
        }
        if !target_exists(&tab.cdp, target).await {
            let _ = trouble.send(Trouble::Gone);
            return;
        }
        if attempt < MAX_RETRIES {
            tokio::time::sleep(RETRY_WAIT).await;
        }
    }
    let _ = trouble.send(Trouble::Refused);
}

/// ブラウザのターゲットの一覧に、そのタブ（ID）があるか（一覧が読めなければ、あるとみなしてやり直す）。
async fn target_exists(cdp: &Cdp, target: &str) -> bool {
    match cdp.call("Target.getTargets", json!({}), None).await {
        Ok(list) => list["targetInfos"]
            .as_array()
            .is_some_and(|infos| infos.iter().any(|info| info["targetId"] == target)),
        Err(_) => true,
    }
}

async fn run(state: &std::sync::Mutex<Lanes>, mirrored: &Mirrored, target: &str, job: Job) {
    match job {
        Job::Start {
            claim,
            find,
            params,
            reply,
        } => {
            // 探すのを待つのは `FIND_TIMEOUT` まで（同じタブの列の「止める」や ack を長く待たせない）
            let Ok(Some(tab)) = tokio::time::timeout(FIND_TIMEOUT, find).await else {
                let _ = reply.send(None);
                return;
            };
            // 知らせを受ける口を先に作ってから頼む（最初の絵を取りこぼさない）
            let events = tab.cdp.events();
            set_owner(state, mirrored, target, Some(claim));
            let started = tab
                .cdp
                .call("Page.startScreencast", params, Some(&tab.session))
                .await
                .is_ok();
            let cdp = Tab {
                cdp: tab.cdp.clone(),
                session: tab.session.clone(),
            };
            if !started {
                // 始められなかった。前の持ち主の screencast も残さず止め、フォーカスの扱いも戻す
                if owner_is(state, target, claim) {
                    set_owner(state, mirrored, target, None);
                }
                stop_screencast(&cdp).await;
                let _ = reply.send(None);
                return;
            }
            keep_drawing(&cdp, true).await;
            // 頼んだ接続がもういない（受け取れない）なら、すぐ止める
            if reply.send(Some((tab, events))).is_err() && owner_is(state, target, claim) {
                set_owner(state, mirrored, target, None);
                stop_screencast(&cdp).await;
            }
        }
        Job::Ack {
            claim,
            tab,
            frame,
            trouble,
        } => {
            let params = json!({ "sessionId": frame });
            send_kept(
                state,
                target,
                claim,
                &tab,
                "Page.screencastFrameAck",
                params,
                &trouble,
            )
            .await;
        }
        Job::Restart {
            claim,
            tab,
            params,
            trouble,
        } => {
            send_kept(
                state,
                target,
                claim,
                &tab,
                "Page.startScreencast",
                params,
                &trouble,
            )
            .await;
        }
        Job::Stop { claim, tab } => {
            if owner_is(state, target, claim) {
                set_owner(state, mirrored, target, None);
                stop_screencast(&tab).await;
            }
        }
    }
}

/// screencast を止め、描かせ続けるのもやめる。
async fn stop_screencast(tab: &Tab) {
    let _ = tab
        .cdp
        .call("Page.stopScreencast", json!({}), Some(&tab.session))
        .await;
    keep_drawing(tab, false).await;
}

/// 映している間、Mac で見ていないタブ・窓が前に無いときも、ページを描かせ続ける（tanacode の keepDrawing）。
/// 見ていないタブのビューは隠さずに窓の外へ置いているので描かれる（`cef_host::parked_child`）。窓が隠れた・
/// 画面のロック中に止めないのは、CEF の起動時の設定（`cef_host` の `disable-backgrounding-occluded-windows` など）。
/// ここでは、ページが「前に出ていない」と思って止まらないよう、フォーカスがある扱いにし、凍っていれば起こす
/// （映している間は、そのページに blur が届かず `document.hasFocus()` は真のまま）。
async fn keep_drawing(tab: &Tab, on: bool) {
    let _ = tab
        .cdp
        .call(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": on }),
            Some(&tab.session),
        )
        .await;
    if on {
        let _ = tab
            .cdp
            .call(
                "Page.setWebLifecycleState",
                json!({ "state": "active" }),
                Some(&tab.session),
            )
            .await;
    }
}

/// 積んだ「始める」が済むのを待つもの（待ち受けのループの外のタスクで待つ）。
pub(crate) struct Starting {
    registry: Arc<Registry>,
    claim: u64,
    target: String,
    mode: Mode,
    params: Value,
    started: oneshot::Receiver<Option<(MirrorTab, broadcast::Receiver<Event>)>>,
}

impl Starting {
    /// 始められたら、映しを返します（始められなかったときは、列の中で持ち主から外してある）。
    pub(crate) async fn finish(self) -> Option<Mirror> {
        let (tab, events) = self.started.await.ok().flatten()?;
        let (trouble_tx, trouble) = mpsc::unbounded_channel();
        Some(Mirror {
            registry: self.registry,
            claim: self.claim,
            target: self.target,
            tab: Tab {
                cdp: tab.cdp,
                session: tab.session,
            },
            mode: self.mode,
            params: self.params,
            events,
            trouble_tx,
            trouble,
            waiting: None,
            last_frame: None,
            ack_at: None,
            page: None,
        })
    }
}

/// 1 つの接続の映し（映しているタブは 0 か 1 つ）。手放すと（接続が終わると）映すのをやめる。
pub(crate) struct Mirroring {
    mirror: Option<Mirror>,
}

impl Mirroring {
    pub(crate) fn new() -> Self {
        Self { mirror: None }
    }

    /// 映し始めたタブに替える（前のものはやめる）。
    pub(crate) fn install(&mut self, mirror: Mirror) {
        self.mirror = Some(mirror);
    }

    /// 映すのをやめる（同じタブを別の接続が映し始めていたら、screencast は止めずに渡す）。
    pub(crate) fn clear(&mut self) {
        self.mirror = None;
    }

    /// 映しているタブが、今もこの接続のものか（別の接続に取られていたら `false`）。
    pub(crate) fn owned(&self) -> bool {
        self.mirror.as_ref().is_some_and(Mirror::owned)
    }

    pub(crate) fn get_mut(&mut self) -> Option<&mut Mirror> {
        self.mirror.as_mut()
    }

    /// 次に起きることを待つ（映していなければ、ずっと待つ）。
    pub(crate) async fn next(&mut self) -> Wake {
        match self.mirror.as_mut() {
            Some(mirror) => mirror.next().await,
            None => std::future::pending().await,
        }
    }
}

/// 1 つの接続が映しているタブ。手放すと、タブの列に「止める」を積む（今も持ち主のときだけ止まる）。
pub(crate) struct Mirror {
    registry: Arc<Registry>,
    claim: u64,
    target: String,
    tab: Tab,
    mode: Mode,
    /// 頼んだ screencast の形（頼み直すときに使う）。
    params: Value,
    events: broadcast::Receiver<Event>,
    /// ack や頼み直しが通らなかったときの知らせ（タブが無い・断られ続けた）。
    trouble_tx: mpsc::UnboundedSender<Trouble>,
    trouble: mpsc::UnboundedReceiver<Trouble>,
    /// 受け取って、まだ ack していない絵（screencast の番号）と、スマホに送った時刻。
    waiting: Option<(i64, Instant)>,
    /// 最後に受け取った絵の screencast の番号（知らせを取りこぼしたときに、これで ack する）。
    last_frame: Option<i64>,
    /// 次に ack する時刻（スマホが描き終えた・待ちきれなくなった）。
    ack_at: Option<Instant>,
    /// 最後に送った絵の CSS の大きさ（押した位置をページの位置に直すのに使う）。
    page: Option<(f64, f64)>,
}

/// 映している間に起きたこと。
pub(crate) enum Wake {
    /// ブラウザの知らせ。
    Event(Event),
    /// 知らせを取りこぼした（多すぎた）。
    Lagged,
    /// ブラウザが終わった。
    Closed,
    /// ack や頼み直しが通らなかった（タブが無くなっていた・やり直しても断られた）。
    Trouble(Trouble),
    /// ack する時刻になった。
    AckDue,
}

impl Mirror {
    /// 映しているタブが、今もこの映しのものか。
    fn owned(&self) -> bool {
        self.registry.owned(&self.target, self.claim)
    }

    /// 操作を送るのに要るもの（CDP・session・絵の大きさ）。
    pub(crate) fn input_target(&self) -> (Cdp, String, Option<(f64, f64)>) {
        (self.tab.cdp.clone(), self.tab.session.clone(), self.page)
    }

    /// 次に起きることを待ちます。
    pub(crate) async fn next(&mut self) -> Wake {
        let ack_at = self.ack_at;
        let ack = async move {
            match ack_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            event = self.events.recv() => match event {
                Ok(event) => Wake::Event(event),
                Err(broadcast::error::RecvError::Lagged(_)) => Wake::Lagged,
                Err(broadcast::error::RecvError::Closed) => Wake::Closed,
            },
            Some(trouble) = self.trouble.recv() => Wake::Trouble(trouble),
            () = ack => Wake::AckDue,
        }
    }

    /// 知らせが、このタブの新しい絵なら、スマホに送る伝文を返します（待ちきれなくなったら ack する時計も合わせる）。
    pub(crate) fn frame(&mut self, event: &Event, now: Instant) -> Option<String> {
        if event.method != "Page.screencastFrame"
            || event.session.as_deref() != Some(&self.tab.session)
        {
            return None;
        }
        let ack = event.params["sessionId"].as_i64()?;
        let data = event.params["data"].as_str()?;
        let width = event.params["metadata"]["deviceWidth"]
            .as_f64()
            .unwrap_or(0.0);
        let height = event.params["metadata"]["deviceHeight"]
            .as_f64()
            .unwrap_or(0.0);
        if width > 0.0 && height > 0.0 {
            self.page = Some((width, height));
        }
        self.waiting = Some((ack, now));
        self.last_frame = Some(ack);
        // スマホが知らせてこなくても、止まらないように
        self.ack_at = Some(now + DONE_TIMEOUT);
        Some(
            json!({ "type": "mirror_frame", "data": data, "width": width, "height": height })
                .to_string(),
        )
    }

    /// 知らせが、このタブが閉じた（ブラウザから外れた）ことか。
    pub(crate) fn detached(&self, event: &Event) -> bool {
        event.method == "Target.detachedFromTarget"
            && event.params["sessionId"].as_str() == Some(&self.tab.session)
    }

    /// スマホが絵を描き終えた。送ってから決めた間隔がたったら、次を受け取る。
    pub(crate) fn done(&mut self, now: Instant) {
        if let Some((_, sent)) = self.waiting {
            self.ack_at = Some((sent + self.mode.interval).max(now));
        }
    }

    /// 次の絵を受け取ると ack します（タブの列に積む。返事は待たない）。
    pub(crate) fn ack(&mut self) {
        self.ack_at = None;
        let Some((frame, _)) = self.waiting.take() else {
            return;
        };
        self.push_ack(frame);
    }

    fn push_ack(&self, frame: i64) {
        self.registry.push(
            &self.target,
            Job::Ack {
                claim: self.claim,
                tab: self.tab.clone(),
                frame,
                trouble: self.trouble_tx.clone(),
            },
        );
    }

    /// 知らせを取りこぼした。止めずに、すぐ ack して次の絵を受け取る（取りこぼした絵は捨てる。tanacode と同じく
    /// 映し続ける）。まだ絵の番号を知らなければ、screencast を頼み直す。どちらも、タブが無くなっていれば
    /// ブラウザが断り、ターゲットの一覧にも無いので、`Trouble::Gone` で止まる（閉じた知らせを取りこぼしたときの備え）。
    pub(crate) fn recover(&mut self) {
        self.ack_at = None;
        self.waiting = None;
        match self.last_frame {
            Some(frame) => self.push_ack(frame),
            None => self.registry.push(
                &self.target,
                Job::Restart {
                    claim: self.claim,
                    tab: self.tab.clone(),
                    params: self.params.clone(),
                    trouble: self.trouble_tx.clone(),
                },
            ),
        }
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        self.registry.push(
            &self.target,
            Job::Stop {
                claim: self.claim,
                tab: self.tab.clone(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::{Arc, Mutex};

    /// 頼みを控え、`Page.startScreencast` のあとに絵の知らせを 1 枚送る、偽のブラウザ（本物のブラウザに触らない）。
    fn fake() -> (Cdp, Arc<Mutex<Vec<Value>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (from_app, to_fake) = std::io::pipe().unwrap();
        let (from_fake, mut to_app) = std::io::pipe().unwrap();
        let seen = log.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(from_app);
            // 絵の番号 99 の ack を受けたら、タブは無くなる（ターゲットの一覧から消える）
            let mut closed = false;
            // 絵の番号 98 の ack は、1 度だけ断る（一時的な断り）
            let mut hiccup = true;
            loop {
                let mut buffer = Vec::new();
                if reader.read_until(0, &mut buffer).unwrap_or(0) == 0 {
                    return;
                }
                buffer.pop();
                let request: Value = serde_json::from_slice(&buffer).unwrap();
                seen.lock().unwrap().push(request.clone());
                let mut out = vec![];
                let result = match request["method"].as_str().unwrap() {
                    "Page.getNavigationHistory" => {
                        json!({ "currentIndex": 1, "entries": [{ "id": 10 }, { "id": 11 }] })
                    }
                    "Target.getTargets" if closed => json!({ "targetInfos": [] }),
                    "Target.getTargets" => json!({ "targetInfos": [{ "targetId": "T1" }] }),
                    _ => json!({}),
                };
                // 始められないタブ（大きさ 13）・無くなったタブ（絵の番号 99）・一時的な断り（98 の 1 度目）は、ブラウザが断る
                let ack = (request["method"] == "Page.screencastFrameAck")
                    .then(|| request["params"]["sessionId"].as_i64())
                    .flatten();
                closed |= ack == Some(99);
                let refused = (request["method"] == "Page.startScreencast"
                    && request["params"]["maxWidth"] == 13.0)
                    || ack == Some(99)
                    || (ack == Some(98) && std::mem::take(&mut hiccup));
                if refused {
                    out.push(json!({ "id": request["id"], "error": { "message": "No target" } }));
                } else {
                    out.push(json!({ "id": request["id"], "result": result }));
                }
                if request["method"] == "Page.startScreencast" && !refused {
                    out.push(json!({ "method": "Page.screencastFrame", "sessionId": request["sessionId"],
                        "params": { "data": "AAAA", "sessionId": 7, "metadata": { "deviceWidth": 400.0, "deviceHeight": 800.0 } } }));
                }
                for message in out {
                    let _ = to_app.write_all(message.to_string().as_bytes());
                    let _ = to_app.write_all(&[0]);
                }
                let _ = to_app.flush();
            }
        });
        (Cdp::over(from_fake, to_fake), log)
    }

    fn calls(log: &Arc<Mutex<Vec<Value>>>, method: &str) -> Vec<Value> {
        log.lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == method)
            .map(|request| request["params"].clone())
            .collect()
    }

    fn registry() -> Arc<Registry> {
        Arc::new(Registry::new(Mirrored::default()))
    }

    /// 待ち受けのループと同じく、列に「始める」を積み、済むのを待つ。
    async fn start(registry: &Arc<Registry>, cdp: &Cdp, options: Options) -> Option<Mirror> {
        let tab = tab(cdp);
        registry
            .start("T1".into(), options, Box::pin(async move { Some(tab) }))
            .finish()
            .await
    }

    fn tab(cdp: &Cdp) -> MirrorTab {
        MirrorTab {
            cdp: cdp.clone(),
            target: "T1".into(),
            session: "S1".into(),
            title: String::new(),
            url: String::new(),
            current: true,
        }
    }

    #[test]
    fn 映し方と操作の形を確かめ_壊れたものは受けない() {
        assert_eq!(
            options(&json!({ "width": 390, "height": 844 })),
            Some(Options {
                width: 390.0,
                height: 844.0,
                saver: false
            })
        );
        assert_eq!(options(&json!({ "width": 0, "height": 844 })), None);
        assert_eq!(options(&json!({ "width": 5000, "height": 844 })), None);
        assert_eq!(
            input(&json!({ "type": "tap", "x": 0.5, "y": 1 })),
            Some(Input::Tap { x: 0.5, y: 1.0 })
        );
        assert_eq!(input(&json!({ "type": "tap", "x": 1.5, "y": 0 })), None);
        assert_eq!(
            input(&json!({ "type": "scroll", "x": 0, "y": 0, "deltaX": 0, "deltaY": 11 })),
            None
        );
        assert_eq!(input(&json!({ "type": "text", "text": "" })), None);
        assert_eq!(
            input(&json!({ "type": "text", "text": "あ".repeat(MAX_TEXT_CHARS + 1) })),
            None
        );
        assert_eq!(
            input(&json!({ "type": "key", "key": "Enter" })),
            Some(Input::Key(Key::Enter))
        );
        assert_eq!(input(&json!({ "type": "key", "key": "F13" })), None);
        assert_eq!(
            navigation(&json!({ "navigation": "open", "url": "localhost:3000" })),
            Some(Navigation::Open {
                url: "http://localhost:3000".into(),
            })
        );
        assert_eq!(
            navigation(&json!({ "navigation": "open", "url": "file:///etc/hosts" })),
            None
        );
        assert_eq!(navigation(&json!({ "navigation": "jump" })), None);
    }

    #[tokio::test]
    async fn 映し始めると絵を送り_描き終えたら間隔のあとで_知らせが無ければ待ちきれずに_ack_する() {
        let (cdp, log) = fake();
        let mut mirror = start(
            &registry(),
            &cdp,
            Options {
                width: 5000.0,
                height: 800.0,
                saver: false,
            },
        )
        .await
        .unwrap();
        // 大きすぎる絵は作らない
        assert_eq!(
            calls(&log, "Page.startScreencast")[0]["maxWidth"],
            MAX_FRAME_SIZE
        );
        assert_eq!(
            calls(&log, "Page.startScreencast")[0]["quality"],
            NORMAL.quality
        );
        let Wake::Event(event) = mirror.next().await else {
            panic!("絵が来ない")
        };
        let now = Instant::now();
        let message: Value = serde_json::from_str(&mirror.frame(&event, now).unwrap()).unwrap();
        assert_eq!(
            message,
            json!({ "type": "mirror_frame", "data": "AAAA", "width": 400.0, "height": 800.0 })
        );
        // 描き終えた知らせが来なくても、待ちきれなくなったら ack する
        assert_eq!(mirror.ack_at, Some(now + DONE_TIMEOUT));
        // 描き終えたら、送ってから間隔がたった時刻に ack する。間隔より遅く描き終えたら、すぐ
        mirror.done(now);
        assert_eq!(mirror.ack_at, Some(now + NORMAL.interval));
        mirror.done(now + Duration::from_secs(1));
        assert_eq!(mirror.ack_at, Some(now + Duration::from_secs(1)));
        mirror.ack();
        assert_eq!(mirror.ack_at, None);
        for _ in crate::test_wait::tries() {
            if !calls(&log, "Page.screencastFrameAck").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            calls(&log, "Page.screencastFrameAck"),
            vec![json!({ "sessionId": 7 })]
        );
        // ほかのタブの絵と、絵でない知らせは送らない
        let other = Event {
            method: "Page.screencastFrame".into(),
            params: event.params.clone(),
            session: Some("S2".into()),
        };
        assert_eq!(mirror.frame(&other, now), None);
        drop(mirror);
        for _ in crate::test_wait::tries() {
            if !calls(&log, "Page.stopScreencast").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(calls(&log, "Page.stopScreencast").len(), 1);
    }

    #[tokio::test]
    async fn 節約は間隔をあけて画質を下げる() {
        let (cdp, log) = fake();
        let mut mirror = start(
            &registry(),
            &cdp,
            Options {
                width: 300.0,
                height: 600.0,
                saver: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            calls(&log, "Page.startScreencast")[0]["quality"],
            SAVER.quality
        );
        let Wake::Event(event) = mirror.next().await else {
            panic!()
        };
        let now = Instant::now();
        mirror.frame(&event, now);
        mirror.done(now);
        assert_eq!(mirror.ack_at, Some(now + SAVER.interval));
    }

    #[tokio::test]
    async fn 操作を絵の位置からページの位置に直して送り_移動は履歴を見て送る() {
        let (cdp, log) = fake();
        dispatch(
            &cdp,
            "S1",
            Some((400.0, 800.0)),
            &Input::Tap { x: 0.5, y: 0.25 },
        )
        .await;
        let pressed = calls(&log, "Input.dispatchMouseEvent");
        assert_eq!(pressed.len(), 3);
        assert_eq!(
            (pressed[1]["x"].as_f64(), pressed[1]["y"].as_f64()),
            (Some(200.0), Some(200.0))
        );
        // 絵がまだ無ければ、位置の要る操作はしない
        dispatch(&cdp, "S1", None, &Input::Tap { x: 0.5, y: 0.5 }).await;
        assert_eq!(calls(&log, "Input.dispatchMouseEvent").len(), 3);
        dispatch(
            &cdp,
            "S1",
            Some((400.0, 800.0)),
            &Input::Scroll {
                x: 0.0,
                y: 0.0,
                dx: 0.0,
                dy: 0.5,
            },
        )
        .await;
        assert_eq!(
            calls(&log, "Input.dispatchMouseEvent")[3]["deltaY"].as_f64(),
            Some(400.0)
        );
        dispatch(&cdp, "S1", None, &Input::Text("こんにちは".into())).await;
        assert_eq!(
            calls(&log, "Input.insertText"),
            vec![json!({ "text": "こんにちは" })]
        );
        dispatch(&cdp, "S1", None, &Input::Key(Key::Enter)).await;
        let keys = calls(&log, "Input.dispatchKeyEvent");
        assert_eq!(keys[0]["text"], "\r");
        assert_eq!(keys[0]["windowsVirtualKeyCode"], 13);
        assert_eq!(keys[1]["type"], "keyUp");
        // 戻る・進む（偽のブラウザは 2 つ目の項目にいる）
        assert!(navigate(&cdp, "S1", &Navigation::Back).await);
        assert_eq!(
            calls(&log, "Page.navigateToHistoryEntry"),
            vec![json!({ "entryId": 10 })]
        );
        assert!(!navigate(&cdp, "S1", &Navigation::Forward).await);
        assert!(navigate(&cdp, "S1", &Navigation::Reload).await);
        let open =
            navigation(&json!({ "navigation": "open", "url": "https://example.com/a" })).unwrap();
        assert!(navigate(&cdp, "S1", &open).await);
        assert_eq!(
            calls(&log, "Page.navigate"),
            vec![json!({ "url": "https://example.com/a" })]
        );
    }

    async fn wait_for(log: &Arc<Mutex<Vec<Value>>>, method: &str, count: usize) {
        for _ in crate::test_wait::tries() {
            if calls(log, method).len() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    const OPTIONS: Options = Options {
        width: 300.0,
        height: 600.0,
        saver: false,
    };

    /// screencast を始める・止める頼みの並び（最後が始めるなら、映し続けている）。
    fn screencast(log: &Arc<Mutex<Vec<Value>>>) -> Vec<&'static str> {
        log.lock()
            .unwrap()
            .iter()
            .filter_map(|request| match request["method"].as_str() {
                Some("Page.startScreencast") => Some("start"),
                Some("Page.stopScreencast") => Some("stop"),
                _ => None,
            })
            .collect()
    }

    /// 積んだ頼みを送り終えるまで待つ。列は積んだ順に 1 つずつ送るので、何もしない頼み（タブが見つからない）を最後に積み、
    /// その返事を待つ。持ち主がいなければ、列が閉じるのも待つ。
    async fn settle(registry: &Arc<Registry>) {
        let last = registry.start("T1".into(), OPTIONS, Box::pin(std::future::ready(None)));
        assert!(last.finish().await.is_none());
        for _ in crate::test_wait::tries() {
            {
                let state = lock(&registry.state);
                if !state.owners.is_empty() || state.lanes.is_empty() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("持ち主がいないのに、タブの列が閉じない");
    }

    #[tokio::test]
    async fn 同じタブを別の接続が映し始めたら前の接続は自分のものでなくなり_止めても_screencast_は止めない()
     {
        let (cdp, log) = fake();
        let mirrored = Mirrored::default();
        let registry = Arc::new(Registry::new(mirrored.clone()));
        let mut first = Mirroring::new();
        first.install(start(&registry, &cdp, OPTIONS).await.unwrap());
        assert!(first.owned());
        assert!(mirrored.contains("T1"));
        // 映している間は、見ていないタブも描かせ続ける
        assert_eq!(
            calls(&log, "Emulation.setFocusEmulationEnabled"),
            vec![json!({ "enabled": true })]
        );
        let mut second = Mirroring::new();
        second.install(start(&registry, &cdp, OPTIONS).await.unwrap());
        // 前の接続は、もう自分のものではない（次の絵で止まる）。止めても、引き継いだ接続の screencast は止めない
        assert!(!first.owned() && second.owned());
        first.clear();
        settle(&registry).await;
        assert_eq!(screencast(&log), vec!["start", "start"]);
        assert!(mirrored.contains("T1"));
        // 映している接続が終わる（手放す）と、screencast を止め、描かせ続けるのもやめ、Mac の帯も消える
        drop(second);
        wait_for(&log, "Page.stopScreencast", 1).await;
        assert_eq!(screencast(&log), vec!["start", "start", "stop"]);
        wait_for(&log, "Emulation.setFocusEmulationEnabled", 3).await;
        assert_eq!(
            calls(&log, "Emulation.setFocusEmulationEnabled")[2],
            json!({ "enabled": false })
        );
        assert!(!mirrored.contains("T1"));
        // 送り終えて持ち主もいなければ、タブの列は閉じる
        settle(&registry).await;
        assert!(lock(&registry.state).lanes.is_empty());
    }

    #[tokio::test]
    async fn 連打しても_来た順に積むので_タブを探すのが遅れた古い頼みが持ち主にならず_映し続ける() {
        let (cdp, log) = fake();
        let registry = registry();
        // 待ち受けのループが続けて 2 つの「始める」を受けた（スマホが連打した）。番号を取って積むのはループの中で、
        // 済むのを待つのは別々のタスク。先の頼みはタブを探すのに手間取る（入れ替わりが起きうる形）
        let (slow, fast) = (tab(&cdp), tab(&cdp));
        let older = registry.start(
            "T1".into(),
            OPTIONS,
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some(slow)
            }),
        );
        let newer = registry.start("T1".into(), OPTIONS, Box::pin(async move { Some(fast) }));
        let newer = tokio::spawn(newer.finish());
        let older = tokio::spawn(older.finish());
        let (newer, older) = (newer.await.unwrap().unwrap(), older.await.unwrap().unwrap());
        // 後に来た頼みが持ち主
        assert!(newer.owned() && !older.owned());
        // 古い方を手放しても止めない
        drop(older);
        settle(&registry).await;
        assert_eq!(screencast(&log), vec!["start", "start"]);
        assert!(newer.owned());
        drop(newer);
        wait_for(&log, "Page.stopScreencast", 1).await;
        assert_eq!(screencast(&log), vec!["start", "start", "stop"]);
    }

    #[tokio::test]
    async fn 始めるのに失敗したら_前の持ち主の映しも止め_フォーカスの扱いを戻す() {
        let (cdp, log) = fake();
        let registry = registry();
        let before = start(&registry, &cdp, OPTIONS).await.unwrap();
        // 始められない大きさ（偽のブラウザが断る）で、別の接続が同じタブを頼む
        let refused = Options {
            width: 13.0,
            ..OPTIONS
        };
        assert!(start(&registry, &cdp, refused).await.is_none());
        settle(&registry).await;
        assert_eq!(screencast(&log), vec!["start", "start", "stop"]);
        let focus = calls(&log, "Emulation.setFocusEmulationEnabled");
        assert_eq!(focus.last(), Some(&json!({ "enabled": false })));
        // 前の接続は、もう持ち主でない（次の知らせで止まる）。Mac の帯も消える
        assert!(!before.owned());
        assert!(!registry.mirrored.contains("T1"));
    }

    #[tokio::test]
    async fn 知らせを取りこぼしても止めず_すぐ_ack_し_タブが無くなっていれば止まる() {
        let (cdp, log) = fake();
        let registry = registry();
        let mut mirror = start(&registry, &cdp, OPTIONS).await.unwrap();
        // まだ絵の番号を知らなければ、screencast を頼み直す
        mirror.recover();
        wait_for(&log, "Page.startScreencast", 2).await;
        assert_eq!(screencast(&log), vec!["start", "start"]);
        // 絵の番号を知っていれば、それで ack する（待っていた絵と、時計は捨てる）
        let Wake::Event(event) = mirror.next().await else {
            panic!("絵が来ない")
        };
        mirror.frame(&event, Instant::now());
        mirror.recover();
        assert_eq!((mirror.waiting, mirror.ack_at), (None, None));
        wait_for(&log, "Page.screencastFrameAck", 1).await;
        assert_eq!(
            calls(&log, "Page.screencastFrameAck"),
            vec![json!({ "sessionId": 7 })]
        );
        // 一時的な断りは、タブがまだあるのでやり直し、止めない
        mirror.last_frame = Some(98);
        mirror.recover();
        wait_for(&log, "Page.screencastFrameAck", 3).await;
        assert_eq!(
            calls(&log, "Page.screencastFrameAck")[1..],
            [json!({ "sessionId": 98 }), json!({ "sessionId": 98 })]
        );
        assert_eq!(
            next_trouble(&mut mirror, Duration::from_millis(300)).await,
            None
        );
        // タブが無くなっていれば（ブラウザが断り、ターゲットの一覧にも無い）止まる（閉じた知らせを取りこぼしたときの備え）
        mirror.last_frame = Some(99);
        mirror.recover();
        assert_eq!(
            next_trouble(&mut mirror, crate::test_wait::LIMIT).await,
            Some(Trouble::Gone)
        );
    }

    /// 次に届く、ack や頼み直しが通らなかった知らせ（`wait` のうちに無ければ `None`）。
    async fn next_trouble(mirror: &mut Mirror, wait: Duration) -> Option<Trouble> {
        let until = Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(until, mirror.next()).await {
                Ok(Wake::Trouble(trouble)) => return Some(trouble),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }

    #[tokio::test]
    async fn タブを探すのが長引いたら始めず_同じタブの列を待たせない() {
        let (cdp, log) = fake();
        let registry = registry();
        let before = start(&registry, &cdp, OPTIONS).await.unwrap();
        // ブラウザの控えの鍵が空かない（エージェントのツールが使っている）まま、別の頼みが同じタブを映そうとする
        let stuck = registry.start("T1".into(), OPTIONS, Box::pin(std::future::pending()));
        let begun = Instant::now();
        assert!(stuck.finish().await.is_none());
        // 諦めずに待ち続けるのとは、上限で見分ける（混んでいると、諦めたあと動くまでに時間がかかる）。
        assert!(begun.elapsed() < crate::test_wait::LIMIT);
        // 前の映しは続き、手放すと止まる（列は待たされたままにならない）
        assert!(before.owned());
        drop(before);
        wait_for(&log, "Page.stopScreencast", 1).await;
        assert_eq!(screencast(&log), vec!["start", "stop"]);
    }

    #[tokio::test]
    async fn つなぎ直しと裏から戻るが重なっても_前の接続の止めるは新しい始めるより先に送り_映し続ける()
     {
        let (cdp, log) = fake();
        let registry = registry();
        // 前の接続が映している
        let mut before = Mirroring::new();
        before.install(start(&registry, &cdp, OPTIONS).await.unwrap());
        // 裏に回って前の接続が止める（列に積む）のと同時に、つなぎ直した接続が映し始める
        let mut after = Mirroring::new();
        before.clear();
        let started = start(&registry, &cdp, OPTIONS).await.unwrap();
        after.install(started);
        settle(&registry).await;
        // 積んだ順に送るので、止めるが先、始めるが後。最後は映している
        assert_eq!(screencast(&log), vec!["start", "stop", "start"]);
        assert!(after.owned());
        // 前の接続が遅れてもう一度手放しても（古い番号）、今の映しは止めない
        drop(before);
        settle(&registry).await;
        assert_eq!(screencast(&log), vec!["start", "stop", "start"]);
        // 次の絵の ack も、同じ列で送る
        let Wake::Event(event) = after.next().await else {
            panic!("絵が来ない")
        };
        let mirror = after.get_mut().unwrap();
        mirror.frame(&event, Instant::now());
        mirror.ack();
        wait_for(&log, "Page.screencastFrameAck", 1).await;
        assert_eq!(calls(&log, "Page.screencastFrameAck").len(), 1);
    }

    #[tokio::test]
    async fn 始められなかったら持ち主にしない() {
        let registry = registry();
        // 閉じたブラウザ（頼みが届かない）
        let (from_fake, to_app) = std::io::pipe().unwrap();
        let (from_app, to_fake) = std::io::pipe().unwrap();
        drop((to_app, from_app));
        let cdp = Cdp::over(from_fake, to_fake);
        for _ in crate::test_wait::tries() {
            if cdp.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(start(&registry, &cdp, OPTIONS).await.is_none());
        settle(&registry).await;
        assert!(lock(&registry.state).owners.is_empty());
        assert!(!registry.mirrored.contains("T1"));
    }

    #[tokio::test]
    async fn タブが閉じた知らせを見分ける() {
        let (cdp, _log) = fake();
        let mirror = start(
            &registry(),
            &cdp,
            Options {
                width: 300.0,
                height: 600.0,
                saver: false,
            },
        )
        .await
        .unwrap();
        let detached = |session: &str| Event {
            method: "Target.detachedFromTarget".into(),
            params: json!({ "sessionId": session }),
            session: None,
        };
        assert!(mirror.detached(&detached("S1")));
        assert!(!mirror.detached(&detached("S2")));
    }

    #[tokio::test]
    async fn 映せるのはその会話のエージェントのチャンネルの持ち主のタブだけ() {
        let owners = vec![Owner {
            key: "a1".into(),
            label: "@coder".into(),
        }];
        assert!(owner_of(Some(&owners), "a1").is_some());
        assert!(owner_of(Some(&owners), "other").is_none());
        assert!(owner_of(None, "a1").is_none());
        // 持ち主の無い会話・知らない持ち主の移動は断る（ブラウザは起こさない）
        let browsers = crate::browser::Browsers::with_launcher(
            Arc::new(|| Err("no browser".to_owned())),
            std::env::temp_dir(),
        );
        assert_eq!(
            answer(&browsers, None, BrowserKind::Tabs, &json!({})).await,
            Err(crate::remote_contents::Failure::NoWorkspace)
        );
        let tabs = answer(&browsers, Some(&owners), BrowserKind::Tabs, &json!({}))
            .await
            .unwrap();
        assert_eq!(
            tabs["owners"],
            json!([{ "owner": "a1", "label": "@coder", "tabs": [], "width": "full" }])
        );
        assert_eq!(tabs["keys"][0], json!({ "key": "Enter", "label": "⏎" }));
        assert_eq!(tabs["keys"].as_array().unwrap().len(), KEYS.len());
        let navigate = json!({ "owner": "other", "target": "T1", "navigation": "reload" });
        assert_eq!(
            answer(&browsers, Some(&owners), BrowserKind::Navigate, &navigate).await,
            Err(crate::remote_contents::Failure::NotFound)
        );
    }

    #[tokio::test]
    async fn スマホのアドレス欄から人が開いた先は_机と同じくそのタブに許す() {
        let owners = [Owner {
            key: "a1".into(),
            label: "@coder".into(),
        }];
        let browsers = crate::browser::Browsers::with_launcher(
            crate::browser::tests::fake_launcher(),
            std::env::temp_dir().join("tanacode-ex-test-shots"),
        );
        browsers
            .call(
                "a1",
                "browser_navigate",
                &json!({ "url": "http://localhost:3000/" }),
            )
            .await;
        assert_eq!(
            browsers.gate("a1", "https://shop.example/x", false).await,
            Ok(crate::browser::Gate::Ask("https://shop.example".to_owned()))
        );
        let open = json!({ "owner": "a1", "target": "T1", "navigation": "open", "url": "https://shop.example/" });
        assert_eq!(
            answer(&browsers, Some(&owners), BrowserKind::Navigate, &open).await,
            Ok(json!({ "done": true }))
        );
        // そのタブでエージェントも続けて使える（設定の許す先には足さない）
        assert_eq!(
            browsers.gate("a1", "https://shop.example/x", false).await,
            Ok(crate::browser::Gate::Open)
        );
        assert!(!browsers.trusted("https://shop.example/x"));
    }
}
