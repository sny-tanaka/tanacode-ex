//! コアを専用のスレッドで動かします。
//!
//! スレッドが [`Core`] の値を持ち、「届いた物を順に行う → [`Core::step`] → 公開 → 画面を起こす → 次の期限まで待つ」を
//! 繰り返します。
//!
//! - 画面からコアへは 1 本のキューで送ります。操作は送った順に 1 回ずつ行います。
//! - コアから画面へは [`Update`] を 1 つだけ置きます。公開した状態は最新の物に差し替え、[`Effect`] は後ろに足します。
//! - コアは画面を待ちません。画面が待つのは [`CoreThread::stop`] だけで、上限があります。

use super::{Command, Core, Effect, QuitAnswer, SYNC_TICK, Screen, Shown, Unsaved, public::Public};
use crate::wake::{Installed, Repaint, Sleeper, install_for};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

/// 閉じる要求の答えを待つ上限。過ぎたら、待たずに終了するかをユーザーが選べるようにします。保存でデータベースの順番を
/// 待つ時間（5 秒）と、言語サーバーが止まるのを待つ時間（2 秒）の合計より長くします。
pub(crate) const CLOSE_WAIT: Duration = Duration::from_secs(10);

/// 停止を待つ上限。worktree の片付け（30 秒）、CLI の終了（3 秒）、コマンドの終了（1 秒）を待てる長さにします。
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(45);

const _: () = {
    use super::quit::{CLEANUP_EXIT_WAIT, LSP_QUIT_WAIT};
    use crate::{provider::LIVE_CLOSE_WAIT, tools::TERM_GRACE};
    assert!(CLOSE_WAIT.as_secs() > 5 + LSP_QUIT_WAIT.as_secs());
    let stop = CLEANUP_EXIT_WAIT.as_secs() + LIVE_CLOSE_WAIT.as_secs() + TERM_GRACE.as_secs();
    assert!(STOP_WAIT.as_secs() > stop);
};

/// 続けて行う操作の上限。超えた分は次の回にし、操作が届き続けても `step` と公開を止めません。
const MESSAGES_PER_STEP: usize = 64;

/// 終了してよいと決めたときに、コアの保存に続けて行う処理（下書きと、見ていた場所の保存）。
pub(crate) type LastSave = Box<dyn FnOnce(&mut Core) + Send>;

pub(super) enum Message {
    /// 画面の今の様子。
    Look(Screen),
    Command(Command, Shown),
    Close(Unsaved, LastSave),
    /// 届いた物があるので進める。
    Wake,
    /// この時間の後に進める。
    WakeAfter(Duration),
    Stop,
}

/// コアから画面に渡す物。公開した状態、`Effect` の順に反映します。
#[derive(Default)]
pub(crate) struct Update {
    /// 前に受け取った後に変わっていれば最新の状態。
    pub public: Option<Arc<Public>>,
    /// 頼まれた順。
    pub effects: Vec<Effect>,
    /// 作業フォルダのファイルが変わったかもしれない。
    pub files_changed: bool,
    /// 閉じる要求への答え。
    pub quit: Option<QuitAnswer>,
    /// この時間の後にもう一度進める。スレッドではコアが自分で待つので、いつも `None`。
    pub wait: Option<Duration>,
}

/// コアのスレッドの終わり方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stopped {
    Done,
    /// 上限までに終わらなかった。
    Late,
    /// 前に panic で止まっていた。
    Crashed,
}

/// スレッドと画面が分け合う物。
#[derive(Default)]
pub(super) struct Common {
    update: Mutex<Update>,
    /// 起こすよう頼まれ、まだ進めていない（同じ知らせをキューにためない）。
    woken: AtomicBool,
    crashed: AtomicBool,
    /// `Core::step` を行った回数。
    #[cfg(test)]
    pub steps: std::sync::atomic::AtomicUsize,
}

impl Common {
    fn update(&self) -> MutexGuard<'_, Update> {
        self.update.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 画面が持つ、コアのスレッドの窓口。`stop` を呼ばずに手放すと、停止の処理をせずにスレッドを終えます。
pub(crate) struct CoreThread {
    // 起こし方もキューの送り口を持つので先に外す。
    _wake: Installed,
    inbox: Sender<Message>,
    common: Arc<Common>,
    ended: Receiver<()>,
    /// 閉じる要求を送り、答えを待ち始めた時刻。
    closing: Option<Instant>,
    /// 動いているプロセスグループをすべて止める（ふだんは `tools::stop_all_groups`）。
    stop_groups: fn(),
}

impl CoreThread {
    /// `core` をスレッドに渡して動かします。`public` には `core` の今の状態を、`screen` には画面の今の様子を渡します。
    pub(crate) fn start(
        core: Core,
        public: Arc<Public>,
        screen: Screen,
        repaint: Repaint,
        stop_groups: fn(),
    ) -> std::io::Result<Self> {
        let (inbox, messages) = mpsc::channel();
        let (end, ended) = mpsc::channel();
        let common = Arc::new(Common::default());
        let mut runner = Runner::new(core, public, screen, Arc::clone(&common), repaint.clone());
        let shared = Arc::clone(&common);
        std::thread::Builder::new()
            .name("core".to_owned())
            .spawn(move || {
                let ran = catch_unwind(AssertUnwindSafe(|| runner.run(&messages)));
                if ran.is_err() {
                    // もう操作を受け取らない。
                    drop(messages);
                    shared.crashed.store(true, Ordering::SeqCst);
                    repaint.request_repaint();
                    // 指示する側がいなくなるので、CLI とコマンドを動かし続けない。
                    stop_groups();
                    let _ = end.send(());
                    return;
                }
                // 起動している途中の CLI も止まるよう、実行環境を手放してから終わりを知らせる。
                drop(runner);
                let _ = end.send(());
            })?;
        let waker = Waker {
            inbox: inbox.clone(),
            common: Arc::clone(&common),
        };
        Ok(Self {
            _wake: install_for(Sleeper::Core, move |wait| waker.wake(wait)),
            inbox,
            common,
            ended,
            closing: None,
            stop_groups,
        })
    }

    /// 操作を頼みます。`shown` には頼んだときの画面の様子を渡します。コアが止まっていて頼めなければ偽を返します。
    pub(crate) fn request(&self, command: Command, shown: Shown) -> bool {
        self.inbox.send(Message::Command(command, shown)).is_ok()
    }

    /// 画面の今の様子を伝えます。
    pub(crate) fn look(&self, screen: Screen) {
        let _ = self.inbox.send(Message::Look(screen));
    }

    /// 閉じてよいかを聞きます。答えは [`Update::quit`] で届きます。答えを待つ間に重ねて呼んでも 1 度だけ聞きます。
    pub(crate) fn close(&mut self, unsaved: Unsaved, last_save: LastSave) {
        if self.closing.is_none() {
            self.closing = Some(Instant::now());
            let _ = self.inbox.send(Message::Close(unsaved, last_save));
        }
    }

    /// 閉じる要求の答えを待っているか。待つ間は画面が入力を受けません。
    pub(crate) fn closing(&self) -> bool {
        self.closing.is_some()
    }

    /// 閉じる要求の答えが `limit` を過ぎても来ないか、もう来ないか。
    pub(crate) fn close_overdue(&self, limit: Duration) -> bool {
        self.closing
            .is_some_and(|since| self.crashed() || since.elapsed() >= limit)
    }

    /// 答えをもう少し待つことにします。
    pub(crate) fn wait_more(&mut self) {
        if let Some(since) = &mut self.closing {
            *since = Instant::now();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_effects(&self) -> bool {
        !self.common.update().effects.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn pretend_waited(&mut self, waited: Duration) {
        self.closing = self.closing.and_then(|since| since.checked_sub(waited));
    }

    /// コアが panic で止まったか。
    pub(crate) fn crashed(&self) -> bool {
        self.common.crashed.load(Ordering::SeqCst)
    }

    /// 前に受け取った後に届いた物をまとめて受け取ります。
    pub(crate) fn take(&mut self) -> Update {
        let update = std::mem::take(&mut *self.common.update());
        if update.quit.is_some() {
            self.closing = None;
        }
        update
    }

    /// 送った物をすべて行ってから動いている物を止め、スレッドの終わりを `limit` まで待ちます。終わらなければ、残った
    /// プロセスをここで止めます。
    pub(crate) fn stop(self, limit: Duration) -> Stopped {
        let _ = self.inbox.send(Message::Stop);
        let ended = self.ended.recv_timeout(limit);
        let stopped = if self.crashed() {
            Stopped::Crashed
        } else if ended.is_err() {
            Stopped::Late
        } else {
            return Stopped::Done;
        };
        (self.stop_groups)();
        stopped
    }
}

struct Waker {
    inbox: Sender<Message>,
    common: Arc<Common>,
}

impl Waker {
    fn wake(&self, wait: Option<Duration>) {
        if let Some(wait) = wait {
            let _ = self.inbox.send(Message::WakeAfter(wait));
        } else if !self.common.woken.swap(true, Ordering::SeqCst) {
            let _ = self.inbox.send(Message::Wake);
        }
    }
}

/// 画面の時刻（秒）。画面が止まっている間も進み、戻りません。
struct Timeline {
    base: f64,
    since: Instant,
}

impl Timeline {
    fn new(now: f64) -> Self {
        Self {
            base: now,
            since: Instant::now(),
        }
    }

    fn now(&self) -> f64 {
        self.base + self.since.elapsed().as_secs_f64()
    }

    /// 画面から届いた時刻に合わせます。
    fn hear(&mut self, screen: f64) {
        if screen > self.now() {
            *self = Self::new(screen);
        }
    }
}

/// スレッドで動く側。
pub(super) struct Runner {
    core: Core,
    public: Arc<Public>,
    clock: Timeline,
    /// 画面の最後の様子。
    screen: Screen,
    /// 頼まれた、次に進める時刻。
    pub wake_at: Option<Instant>,
    /// 投稿を読み直してよくなる時刻を待っている。
    retrying: bool,
    common: Arc<Common>,
    repaint: Repaint,
}

impl Runner {
    pub(super) fn new(
        core: Core,
        public: Arc<Public>,
        screen: Screen,
        common: Arc<Common>,
        repaint: Repaint,
    ) -> Self {
        Self {
            core,
            public,
            clock: Timeline::new(screen.shown.now),
            screen,
            wake_at: None,
            retrying: false,
            common,
            repaint,
        }
    }

    pub(super) fn run(&mut self, messages: &Receiver<Message>) {
        loop {
            let mut next = self.receive(messages);
            let mut close = None;
            // 待つ時間を頼まれただけなら、その時刻まで進めない（コマンドの出力のたびに 1 周しない）。
            // その時刻を過ぎていれば、頼まれ続けていても進める。
            let mut due = next.is_none() || self.wake_at.is_some_and(|at| at <= Instant::now());
            for _ in 0..MESSAGES_PER_STEP {
                let message = next.take().map_or_else(|| messages.try_recv(), Ok);
                due |= matches!(&message, Ok(message) if !matches!(message, Message::WakeAfter(_)));
                match message {
                    Ok(Message::Look(screen)) => {
                        self.clock.hear(screen.shown.now);
                        self.screen = screen;
                    }
                    Ok(Message::Command(command, shown)) => {
                        self.clock.hear(shown.now);
                        self.screen.shown = shown;
                        // 失敗は `Effect` で届く。
                        let _ = self.core.run(command, &mut self.screen.shown);
                    }
                    Ok(Message::Close(unsaved, last_save)) => {
                        // この後に送られた物は、答えを決めてから行う。
                        close = Some((unsaved, last_save));
                        break;
                    }
                    Ok(Message::Wake) => {}
                    Ok(Message::WakeAfter(wait)) => self.wake_after(wait),
                    Ok(Message::Stop) => {
                        self.core.shutdown();
                        return;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
            if !due {
                continue;
            }
            // `step` が読んだ後に届いた物で、もう一度起きられるよう、必ず `step` の前に戻す。起こした側が先に書いた物が
            // 見えるよう、`store` ではなく `swap` を使う。
            self.common.woken.swap(false, Ordering::SeqCst);
            self.step(close);
        }
    }

    /// 次に届いた物。期限が来たら `None`。
    fn receive(&mut self, messages: &Receiver<Message>) -> Option<Message> {
        let wait = self.wake_at.map_or(SYNC_TICK, |at| {
            at.saturating_duration_since(Instant::now()).min(SYNC_TICK)
        });
        match messages.recv_timeout(wait) {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => {
                self.wake_at = None;
                None
            }
            // 続けて読むと、画面がいなくなったことが分かる。
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// 投稿を読めなかったら、読み直してよくなる時刻に、コアと画面を 1 度だけ起こします。その時刻を過ぎても、次に読むまでは
    /// 待ち時間が 0 のままなので、0 では頼みません（休まず回り続けるため）。
    fn wait_for_retry(&mut self) {
        match self.core.post_archive.retry_in() {
            Some(Duration::ZERO) => {
                if std::mem::take(&mut self.retrying) {
                    self.repaint.request_repaint();
                }
            }
            Some(wait) => {
                self.retrying = true;
                self.wake_after(wait);
            }
            // 先に読み直せた。画面はまだ、読めなかったままの内容を出している。
            None => {
                if std::mem::take(&mut self.retrying) {
                    self.repaint.request_repaint();
                }
            }
        }
    }

    fn wake_after(&mut self, wait: Duration) {
        let at = Instant::now() + wait;
        self.wake_at = Some(self.wake_at.map_or(at, |sooner| sooner.min(at)));
    }

    pub(super) fn step(&mut self, close: Option<(Unsaved, LastSave)>) {
        #[cfg(test)]
        self.common.steps.fetch_add(1, Ordering::SeqCst);
        self.screen.shown.now = self.clock.now();
        let (unsaved, last_save) = close.unzip();
        let screen = Screen {
            close: unsaved,
            ..self.screen.clone()
        };
        let secs = crate::store::now_secs();
        let stepped = self.core.step_and_close(screen, last_save, secs);
        if let Some(wait) = self.core.take_wait() {
            self.wake_after(wait);
        }
        self.wait_for_retry();
        let now = self.screen.shown.now;
        // 読み直す時刻を過ぎた物は `step` が済ませているので、待ち時間が 0 なら頼まない。
        let conversation = self.core.read_retry_in(now);
        if let Some(wait) = conversation.filter(|wait| !wait.is_zero()) {
            self.wake_after(wait);
        }
        let shown = Arc::clone(&self.public);
        self.core.update_public(&mut self.public);
        let changed = !Arc::ptr_eq(&shown, &self.public);
        let effects = self.core.take_effects();
        if !changed && effects.is_empty() && !stepped.files_changed && stepped.quit.is_none() {
            return;
        }
        {
            let mut update = self.common.update();
            if changed {
                update.public = Some(Arc::clone(&self.public));
            }
            update.effects.extend(effects);
            update.files_changed |= stepped.files_changed;
            if stepped.quit.is_some() {
                update.quit = stepped.quit;
            }
        }
        self.repaint.request_repaint();
    }
}

/// 同じ物をコアと画面の両方が保存するときに、古い内容で新しい内容を上書きしないための順番。
///
/// コアが答えないときと panic したときは、画面が下書きを自分で保存します。先にコアへ頼んだ古い保存が、その後に動くことも
/// あります。内容を取り出した順に番号を付け、保存した物より古い番号の保存は行いません。
#[derive(Clone, Default)]
pub(crate) struct SaveOrder(Arc<Order>);

#[derive(Default)]
struct Order {
    last: AtomicU64,
    /// 保存できた物のうち、いちばん新しい番号。保存している間はロックを持つ。
    saved: Mutex<u64>,
}

/// 保存しなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotSaved<E> {
    /// もっと新しい内容を保存してある。
    Older,
    /// 相手の保存が、待つ上限までに終わらなかった。
    Busy,
    Failed(E),
}

impl SaveOrder {
    /// 保存する内容を取り出すときに付ける番号。
    pub(crate) fn number(&self) -> u64 {
        self.0.last.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 番号 `number` の内容を `save` で保存します。相手が保存していれば `limit` まで待ちます。
    pub(crate) fn save<T, E>(
        &self,
        number: u64,
        limit: Duration,
        save: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, NotSaved<E>> {
        let until = Instant::now() + limit;
        let mut saved = loop {
            match self.0.saved.try_lock() {
                Ok(saved) => break saved,
                // 相手が保存の途中で panic した。その保存は取り消されている。
                Err(TryLockError::Poisoned(saved)) => break saved.into_inner(),
                Err(TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => return Err(NotSaved::Busy),
            }
        };
        if number <= *saved {
            return Err(NotSaved::Older);
        }
        let done = save().map_err(NotSaved::Failed)?;
        *saved = number;
        Ok(done)
    }
}
