//! 裏の糸から画面へ物を送る道（`std::sync::mpsc` の送り口に、画面を起こすことを足した物）。
//!
//! 画面は、届いた物があったときだけ描き直します（何もしていないときは、ステータスバーの CPU とメモリの 2 秒ごと
//! （`system_stats`）と、5 分に 1 回の見直し（`app` の `SYNC_TICK`）だけ）。そのため、画面が受け取る道に送ったら、
//! 送った側が画面を起こします。
//! 道ではなく共有の表（`Mutex` の中の物）に書いて画面に見せる所は、書いたあとと取り下げたあとに [`wake`] を呼びます。
//! 起こし方（egui の `request_repaint`）は画面が起動したときに [`install`] で渡すので、共通 Runtime や Provider の
//! アダプターは egui を知りません。

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc,
};

/// 引数は、待つ時間（`None` ならすぐ）。
type Wake = Arc<dyn Fn(Option<std::time::Duration>) + Send + Sync>;

/// 起こす相手。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sleeper {
    /// コアも同じスレッドで進める画面。
    Both,
    /// 描くだけの画面。
    Screen,
    /// 専用のスレッドで動くコア。
    Core,
}

struct Entry {
    id: u64,
    sleeper: Sleeper,
    wake: Wake,
}

/// 決まった画面の描き直しを頼む口。画面が作って渡すので、受け取る側は egui を知りません。引数は、待つ時間
/// （`None` ならすぐ）です。
#[derive(Clone)]
pub(crate) struct Repaint(Arc<dyn Fn(Option<std::time::Duration>) + Send + Sync>);

impl Default for Repaint {
    /// 何もしない（画面が無いとき）。
    fn default() -> Self {
        Self::new(|_| {})
    }
}

impl Repaint {
    pub(crate) fn new(
        repaint: impl Fn(Option<std::time::Duration>) + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(repaint))
    }

    pub(crate) fn request_repaint(&self) {
        (self.0)(None);
    }

    pub(crate) fn request_repaint_after(&self, wait: std::time::Duration) {
        (self.0)(Some(wait));
    }
}

/// 画面の起こし方（足した番号と組で）。本物では窓が 1 つなので 1 つだけです。テストでは画面が同時にいくつも
/// あるので、画面ごとに足し、画面を捨てたら外します（[`Installed`]。外さないと、捨てた画面の分まで起こし続ける）。
static WAKE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);

fn wakes() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    WAKE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 足した起こし方の札。捨てると、その起こし方を外します（画面が持ち、画面と一緒に捨てる）。捨てたあとは、その起こし方は
/// 呼ばれません（ほかの糸の [`wake`] が外す前に写した分は、呼び終わるまで、捨てる側が待つ）。
#[must_use = "捨てるとすぐ外れます。画面が持ってください"]
pub(crate) struct Installed(u64);

impl Drop for Installed {
    fn drop(&mut self) {
        let removed = {
            let mut wakes = wakes();
            wakes
                .iter()
                .position(|entry| entry.id == self.0)
                .map(|index| wakes.remove(index).wake)
        };
        // 外したあとに写す `wake` は、もうこの起こし方を持たない。外す前に写した `wake` が呼び終えて写しを捨てるまで待つ
        // （写しの数は減るだけなので終わる。起こし方は画面を起こすだけの短い物）。待たないと、テストで画面の起こし方を
        // 替えたあとに、ほかのテストの糸から前の起こし方が呼ばれ、測るフレームに描き直しが入った。
        // 起こし方の中（`wake` が呼んでいる糸）で札を捨てると、自分の持つ写しを待って止まる。そうしないことを、debug の
        // ときに確かめる（リリースの動きは変えない）
        if let Some(wake) = removed {
            debug_assert_eq!(
                IN_WAKE.with(std::cell::Cell::get),
                0,
                "起こし方の中で札を捨てた（自分の持つ写しを待って止まる）"
            );
            #[cfg(test)]
            wait_hook::waiting(self.0);
            while Arc::strong_count(&wake) > 1 {
                std::thread::yield_now();
            }
        }
    }
}

thread_local! {
    /// この糸が `wake` で起こし方を呼んでいる深さ（debug のときに、起こし方の中で札を捨てていないかを確かめる）。
    static IN_WAKE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 札を捨てる糸が、外す前の写しを待ち始めたことを知らせる口（テストだけ。待ちを回数や時間で測らず、待ち始めたことで
/// 確かめる）。
#[cfg(test)]
mod wait_hook {
    use std::sync::{Mutex, mpsc};

    /// 見張る札の番号と、待ち始めたら知らせる先。
    static HOOK: Mutex<Option<(u64, mpsc::Sender<()>)>> = Mutex::new(None);

    pub(super) fn watch(id: u64, tell: mpsc::Sender<()>) {
        *HOOK.lock().unwrap() = Some((id, tell));
    }

    pub(super) fn waiting(id: u64) {
        let hook = HOOK.lock().unwrap();
        if let Some((watched, tell)) = hook.as_ref()
            && *watched == id
        {
            let _ = tell.send(());
        }
    }
}

impl std::fmt::Debug for Installed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Installed").field(&self.0).finish()
    }
}

/// 画面の起こし方を足します（画面が起動したときに呼び、返った札を画面が持つ）。
#[cfg(test)]
pub(crate) fn install(wake: impl Fn() + Send + Sync + 'static) -> Installed {
    install_for(Sleeper::Both, move |wait| {
        if wait.is_none() {
            wake();
        }
    })
}

/// `sleeper` の起こし方を足します。`wake` は、時間を渡されたらその後に起こします。
pub(crate) fn install_for(
    sleeper: Sleeper,
    wake: impl Fn(Option<std::time::Duration>) + Send + Sync + 'static,
) -> Installed {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    wakes().push(Entry {
        id,
        sleeper,
        wake: Arc::new(wake),
    });
    Installed(id)
}

/// 画面を起こします。共有の表に、画面に出す物を書いたあと・取り下げたあとに呼びます。
/// 起こし方がまだ無ければ（画面を作る前・画面の無いテスト）、何もしません。
///
/// コアが別のスレッドで動いていれば、コアも起こします。
pub(crate) fn wake() {
    wake_those(None, |_| true);
}

/// コアだけを起こします。コアが受け取るまで画面に出ない物を届けたときに使います（画面は、コアが公開してから起こす）。
pub(crate) fn wake_core() {
    wake_core_after(None);
}

/// `wait` の後に（`None` ならすぐ）、コアを起こします。
pub(crate) fn wake_core_after(wait: Option<std::time::Duration>) {
    wake_those(wait, |sleeper| sleeper != Sleeper::Screen);
}

fn wake_those(wait: Option<std::time::Duration>, chosen: impl Fn(Sleeper) -> bool) {
    // 起こす間はロックを持たない（起こし方の中で、また `wake` を呼んでも止まらないように）。
    let wakes: Vec<Wake> = wakes()
        .iter()
        .filter(|entry| chosen(entry.sleeper))
        .map(|entry| entry.wake.clone())
        .collect();
    #[cfg(debug_assertions)]
    IN_WAKE.with(|depth| depth.set(depth.get() + 1));
    for wake in wakes {
        wake(wait);
    }
    #[cfg(debug_assertions)]
    IN_WAKE.with(|depth| depth.set(depth.get() - 1));
}

#[cfg(test)]
impl Installed {
    /// 札の番号（テストで、捨てたあとに外れたかを確かめる）。
    pub(crate) fn id(&self) -> u64 {
        self.0
    }
}

/// この番号の起こし方が、いま足してあるか（テスト用）。
#[cfg(test)]
pub(crate) fn is_installed(id: u64) -> bool {
    wakes().iter().any(|entry| entry.id == id)
}

/// 捨てたら画面を起こす包み。画面が「閉じたか」を毎フレーム見ている物（MCP の質問の答えの受け口など）を包み、
/// 閉じる側（受け口を持つ側）が持ちます。中身を先に捨ててから起こすので、起きた画面には閉じたことが見えます。
pub(crate) struct WakeOnDrop<T>(Option<T>);

impl<T> WakeOnDrop<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self(Some(inner))
    }
}

impl<T> std::ops::Deref for WakeOnDrop<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("捨てる前は中身がある")
    }
}

impl<T> std::ops::DerefMut for WakeOnDrop<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("捨てる前は中身がある")
    }
}

impl<T> Drop for WakeOnDrop<T> {
    fn drop(&mut self) {
        drop(self.0.take());
        wake();
    }
}

/// 送ったら画面を起こす送り口。
pub(crate) struct WakeSender<T> {
    tx: mpsc::Sender<T>,
    /// この送り口だけの起こし方（テスト用）。無ければ [`install`] で決めた物を使う。
    wake: Option<Wake>,
    /// コアだけが受け取るので、画面は起こさない。
    core_only: bool,
}

// `T` が `Clone` でなくても複製できるよう、自分で書く（`mpsc::Sender` と同じ）。
impl<T> Clone for WakeSender<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            wake: self.wake.clone(),
            core_only: self.core_only,
        }
    }
}

impl<T> std::fmt::Debug for WakeSender<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeSender").finish_non_exhaustive()
    }
}

impl<T> WakeSender<T> {
    /// 送って、画面を起こします。受け手がもういなければ、起こさずに送れなかった物を返します。
    pub(crate) fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        self.tx.send(value)?;
        match &self.wake {
            Some(own) => own(None),
            None if self.core_only => wake_core(),
            None => wake(),
        }
        Ok(())
    }

    /// 起こし方をこの送り口だけに決めて作ります（テストで、起こした回数を数える）。
    #[cfg(test)]
    pub(crate) fn with_wake(tx: mpsc::Sender<T>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            tx,
            wake: Some(Arc::new(move |_| wake())),
            core_only: false,
        }
    }
}

impl<T> From<mpsc::Sender<T>> for WakeSender<T> {
    fn from(tx: mpsc::Sender<T>) -> Self {
        Self {
            tx,
            wake: None,
            core_only: false,
        }
    }
}

/// 送ったら画面を起こす道を作ります。
pub(crate) fn channel<T>() -> (WakeSender<T>, mpsc::Receiver<T>) {
    let (tx, rx) = mpsc::channel();
    (tx.into(), rx)
}

/// 送ったらコアだけを起こす道を作ります。
pub(crate) fn core_channel<T>() -> (WakeSender<T>, mpsc::Receiver<T>) {
    let (mut tx, rx) = channel();
    tx.core_only = true;
    (tx, rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn 札を捨てたあとは_ほかの糸が捨てる前に写した分でも_その起こし方を呼ばない() {
        // 起こし方 A は、決めた糸から呼ばれたときだけ、放されるまで止まる（ほかのテストの糸の `wake` は止めない）。その糸の
        // `wake` が A で止まっている間は、一覧の写し（A のあとに足した B を含む）を持ったまま
        const HOLDER: &str = "wake-test-holder";
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let (entered_tx, entered) = mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let a = install(move || {
            if std::thread::current().name() == Some(HOLDER) {
                entered_tx.lock().unwrap().send(()).unwrap();
                held.lock().unwrap().recv().unwrap();
            }
        });
        // B は、決めた糸から呼ばれた回数を数える
        let held_calls = Arc::new(AtomicUsize::new(0));
        let b = {
            let held_calls = held_calls.clone();
            install(move || {
                if std::thread::current().name() == Some(HOLDER) {
                    held_calls.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let holder = std::thread::Builder::new()
            .name(HOLDER.to_owned())
            .spawn(wake)
            .unwrap();
        entered.recv().unwrap();
        // 写しを持った糸が止まっている間に、B の札を別の糸で捨てる。捨てる側は、外す前の写しを待ち始めたら知らせ
        // （`wait_hook`）、捨て終えたら、その写しからの B の呼び出しが終わっていたかを知らせる。先に届いた方で決める
        // （回数や時間では決めない）: 待ち始めたなら、止めていた糸を放して、捨て終えるのを待つ。待たずに捨て終えたなら、
        // 写しの B はまだ呼ばれていない（捨てたあとに呼ばれる）
        enum Told {
            Waiting,
            Dropped(bool),
        }
        let (tell, told) = mpsc::channel::<Told>();
        let (hook_tx, hook_rx) = mpsc::channel::<()>();
        wait_hook::watch(b.id(), hook_tx);
        let relay = {
            let tell = tell.clone();
            std::thread::spawn(move || {
                if hook_rx.recv().is_ok() {
                    let _ = tell.send(Told::Waiting);
                }
            })
        };
        let dropper = {
            let held_calls = held_calls.clone();
            std::thread::spawn(move || {
                drop(b);
                let _ = tell.send(Told::Dropped(held_calls.load(Ordering::SeqCst) == 1));
            })
        };
        let first = told.recv().unwrap();
        // 止めている間は、ほかのテストの画面の札を捨てる糸も、その写しを待つので、決まったらすぐ放す
        release.send(()).unwrap();
        holder.join().unwrap();
        dropper.join().unwrap();
        drop(a);
        let done = match first {
            Told::Waiting => match told.recv().unwrap() {
                Told::Dropped(done) => done,
                Told::Waiting => unreachable!("待ち始めの知らせは 1 度だけ"),
            },
            Told::Dropped(done) => done,
        };
        // 見張りを外す（知らせる先を捨て、知らせを受ける糸を終える）
        wait_hook::watch(0, mpsc::channel().0);
        relay.join().unwrap();
        assert!(
            done,
            "札を捨て終えた時点で、捨てる前の写しからの呼び出しが残っていた（捨てたあとに呼ばれる）"
        );
    }

    #[test]
    fn 送るたびに画面を起こし_受け手がいなければ起こさない() {
        let woken = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let sender = {
            let woken = woken.clone();
            WakeSender::with_wake(tx, move || {
                woken.fetch_add(1, Ordering::SeqCst);
            })
        };
        // 複製した送り口も、同じく起こす（別の糸から送っても）
        let copy = sender.clone();
        std::thread::spawn(move || copy.send(1).unwrap())
            .join()
            .unwrap();
        sender.send(2).unwrap();
        assert_eq!(woken.load(Ordering::SeqCst), 2);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![1, 2]);
        drop(rx);
        assert!(sender.send(3).is_err());
        assert_eq!(woken.load(Ordering::SeqCst), 2);
    }

    thread_local! {
        /// この糸が起こした回数（ほかのテストが同じ時に起こした分を数えないよう、糸ごとに数える）。
        static WOKEN_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn 足した起こし方は_道に送っても_共有の表から呼んでも使われる() {
        // 本物の道（`install` → `channel` で作った送り口 → 送る）と、共有の表から呼ぶ `wake`。
        // 起こし方は送った糸の上で呼ばれるので、この糸で呼ばれた回数だけを数える。
        let installed = install(|| WOKEN_HERE.with(|count| count.set(count.get() + 1)));
        let (tx, rx) = channel::<u32>();
        tx.send(1).unwrap();
        tx.clone().send(2).unwrap();
        assert_eq!(WOKEN_HERE.with(std::cell::Cell::get), 2);
        wake();
        assert_eq!(WOKEN_HERE.with(std::cell::Cell::get), 3);
        // 受け手がいなければ送れず、起こさない
        drop(rx);
        assert!(tx.send(3).is_err());
        assert_eq!(WOKEN_HERE.with(std::cell::Cell::get), 3);
        // 札を捨てたら外れ、もう起こさない
        let id = installed.id();
        assert!(is_installed(id));
        drop(installed);
        assert!(!is_installed(id));
        wake();
        assert_eq!(WOKEN_HERE.with(std::cell::Cell::get), 3);
    }

    #[test]
    fn コアへの道は_描くだけの画面を起こさず_ほかの道は両方を起こす() {
        thread_local! {
            static CALLED: std::cell::RefCell<Vec<Sleeper>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let all = [Sleeper::Both, Sleeper::Screen, Sleeper::Core];
        let _installed = all.map(|sleeper| {
            install_for(sleeper, move |_| {
                CALLED.with(|called| called.borrow_mut().push(sleeper));
            })
        });
        let (tx, _rx) = core_channel();
        tx.clone().send(1).unwrap();
        assert_eq!(CALLED.take(), [Sleeper::Both, Sleeper::Core]);
        let (tx, _rx) = channel();
        tx.send(1).unwrap();
        assert_eq!(CALLED.take(), all);
    }
}
