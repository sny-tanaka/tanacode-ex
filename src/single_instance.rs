//! アプリを 1 つだけ起動する仕組み。
//!
//! 同じデータ領域で 2 つ動くと、同じデータベースと会話の続き（provider の resume）を両方が触ってぶつかるため、
//! データ領域ごとに 1 つだけにします。2 つ目は、すでに動いている方に「窓を前に出して」と頼んで、自分は何も作らずに終わります。
//!
//! 鍵は 2 つです。
//! - ロックファイル（`instance.lock`）: OS のファイルロック（flock）を持っている間だけ 1 つ目です。ロックは
//!   プロセスが落ちると OS が外すので、ファイルが残っても次の起動は止まりません。
//! - ソケット（`instance.sock`）: 2 つ目が頼みを送る先。落ちたあとに残ったファイルは、ロックを取れた 1 つ目が
//!   消してから作り直します（ロックを持つ者だけが触るので、同時に起動しても取り合いになりません）。
//!
//! データ領域を `TANACODE_EX_DATA_DIR` で変えたとき（`make try`）は鍵も別になり、いつものアプリと並べて動かせます。
//! 開発中の `cargo run` とビルドしたアプリは、同じデータ領域を使うので、わざとぶつけて 2 つ目を止めます。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// ロックファイルの名前（データ領域の中）。
const LOCK_FILE: &str = "instance.lock";
/// 頼みを受けるソケットの名前（データ領域の中）。
#[cfg_attr(not(unix), allow(dead_code))]
const SOCKET_FILE: &str = "instance.sock";
/// 2 つ目が 1 つ目のソケットにつなぐのを試す回数。1 つ目がロックを取ってからソケットを作るまでの短い間に備えます。
#[cfg_attr(not(unix), allow(dead_code))]
const CONNECT_ATTEMPTS: u32 = 20;
/// つなぐのを試す間隔（ミリ秒）。回数とかけて、最大で約 1 秒待ちます。
#[cfg_attr(not(unix), allow(dead_code))]
const CONNECT_INTERVAL_MS: u64 = 50;
/// 頼みの 1 行を読むのを待つ長さ（ミリ秒）。黙ったままの相手で受け口が止まらないようにします。
#[cfg_attr(not(unix), allow(dead_code))]
const READ_TIMEOUT_MS: u64 = 1000;
/// 頼みの 1 行として読む量の上限（バイト）。どの頼みもこれより短く、長く送り続ける相手で読み続けないようにします。
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_REQUEST_BYTES: u64 = 64;

/// 2 つ目から 1 つ目への頼み。ソケットには `wire()` の 1 行で送ります。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    /// 窓を前に出す。
    Activate,
}

impl Request {
    /// すべての頼み。`parse` はこれを `wire()` と比べて読むので、字の正本は `wire()` だけです。
    #[cfg_attr(not(unix), allow(dead_code))]
    const ALL: [Request; 1] = [Request::Activate];

    #[cfg_attr(not(unix), allow(dead_code))]
    fn wire(self) -> &'static str {
        match self {
            Request::Activate => "activate",
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        Self::ALL.into_iter().find(|request| request.wire() == line)
    }
}

/// 起動のときに鍵を取った結果。
pub(crate) enum Startup {
    /// このプロセスが 1 つ目。持っている間だけ鍵が有効です。
    Primary(Instance),
    /// すでに別のプロセスが動いている。頼みは送ったので、このプロセスは終わります。
    Secondary,
}

/// 1 つ目が持つ鍵。落とすとロックが外れます。
pub(crate) struct Instance {
    lock: std::fs::File,
    #[cfg(unix)]
    listener: Option<std::os::unix::net::UnixListener>,
}

/// 2 つ目からの「前に出して」を、画面の側に渡す印。
#[derive(Clone, Default)]
pub(crate) struct Activation(Arc<AtomicBool>);

impl Activation {
    /// 頼みが来ていれば true を返し、印を下ろします。
    pub(crate) fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }

    fn request(&self) {
        self.0.store(true, Ordering::Release);
    }
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join(LOCK_FILE)
}

#[cfg(unix)]
fn socket_path(dir: &Path) -> PathBuf {
    dir.join(SOCKET_FILE)
}

/// データ領域 `dir` の鍵を取ります。すでに動いているプロセスがあれば、`request` を送って `Secondary` を返します。
pub(crate) fn acquire(dir: &Path, request: Request) -> std::io::Result<Startup> {
    std::fs::create_dir_all(dir)?;
    // std の File は O_CLOEXEC で開くので、子プロセス（CLI・端末）にロックが引き継がれず、アプリが落ちれば外れます。
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(dir))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            send(dir, request);
            return Ok(Startup::Secondary);
        }
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    #[cfg(unix)]
    {
        let path = socket_path(dir);
        // 前に落ちたプロセスが残したソケットのファイル。ロックを取れた今は、使っている者はいません。
        let _ = std::fs::remove_file(&path);
        // 作れなくても（パスが長すぎるなど）起動は止めません。2 つ目は前に出せずに終わるだけです。
        let listener = std::os::unix::net::UnixListener::bind(&path)
            .inspect_err(|error| eprintln!("単一起動のソケットを作成できませんでした: {error}"))
            .ok();
        Ok(Startup::Primary(Instance { lock, listener }))
    }
    #[cfg(not(unix))]
    {
        Ok(Startup::Primary(Instance { lock }))
    }
}

/// 1 つ目のソケットに頼みを送ります。つながらなければ少し待って試し直し、だめなら諦めます。
#[cfg(unix)]
fn send(dir: &Path, request: Request) {
    use std::io::Write;
    let path = socket_path(dir);
    for attempt in 0..CONNECT_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(CONNECT_INTERVAL_MS));
        }
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&path) {
            let _ = writeln!(stream, "{}", request.wire());
            return;
        }
    }
    eprintln!(
        "起動中の tanacode-ex に接続できず、ウインドウを前面に表示する依頼を送信できませんでした（{}）",
        path.display()
    );
}

#[cfg(not(unix))]
fn send(_dir: &Path, _request: Request) {}

impl Drop for Instance {
    /// 閉じる前にロックを外します。ファイルを閉じるだけでは、同じ開き口の写しがどこかに残っている間
    /// （ほかのスレッドが子プロセスを作る fork から exec までの間など）ロックが外れず、次の 1 つ目が鍵を取れません。
    /// 外せば、写しが残っていても鍵はすぐ空きます。落ちたときは OS が外します。
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl Instance {
    /// 2 つ目からの頼みを裏で受け始めます。頼みが来たら印を立て、`wake` で画面を起こします。
    pub(crate) fn listen(&mut self, wake: impl Fn() + Send + 'static) -> Activation {
        let activation = Activation::default();
        #[cfg(unix)]
        if let Some(listener) = self.listener.take() {
            let flag = activation.clone();
            std::thread::Builder::new()
                .name("single-instance".to_owned())
                .spawn(move || serve(listener, flag, wake))
                .inspect_err(|error| eprintln!("単一起動の受付を開始できませんでした: {error}"))
                .ok();
        }
        #[cfg(not(unix))]
        let _ = wake;
        activation
    }
}

#[cfg(unix)]
fn serve(listener: std::os::unix::net::UnixListener, activation: Activation, wake: impl Fn()) {
    use std::io::{BufRead, Read};
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(READ_TIMEOUT_MS)));
        let mut line = String::new();
        if std::io::BufReader::new(stream.take(MAX_REQUEST_BYTES))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        match Request::parse(&line) {
            Some(Request::Activate) => {
                activation.request();
                wake();
            }
            None => {}
        }
    }
}

/// アプリの窓を前に出します。最小化・隠す（⌘H）も戻します。画面のスレッドから呼びます。
pub(crate) fn bring_to_front(ctx: &eframe::egui::Context) {
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        app.unhide(None);
        // 2 つ目を開いた人の操作に応える形なので、ほかのアプリより前に出します。
        #[allow(deprecated)] // 代わりの activate は前に出ないことがあるため、こちらを使います。
        app.activateIgnoringOtherApps(true);
    }
    ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Focus);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn primary(dir: &Path) -> Instance {
        match acquire(dir, Request::Activate).unwrap() {
            Startup::Primary(instance) => instance,
            Startup::Secondary => panic!("1 つ目になるはず"),
        }
    }

    #[test]
    fn 頼みの行は往復できる() {
        for request in Request::ALL {
            assert_eq!(Request::parse(request.wire()), Some(request));
        }
        assert_eq!(Request::parse("activate\n"), Some(Request::Activate));
        assert_eq!(Request::parse("unknown"), None);
    }

    #[test]
    fn 二つ目は前に出す頼みを送って終わる() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = primary(dir.path());
        let (tx, rx) = mpsc::channel();
        let activation = first.listen(move || {
            let _ = tx.send(());
        });
        assert!(matches!(
            acquire(dir.path(), Request::Activate).unwrap(),
            Startup::Secondary
        ));
        rx.recv_timeout(crate::test_wait::LIMIT).unwrap();
        assert!(activation.take());
        assert!(!activation.take(), "印は一度で下りる");
    }

    /// 子のテストに渡す、鍵を取るデータ領域。
    const HOLDER_DIR_ENV: &str = "TANACODE_EX_TEST_LOCK_HOLDER_DIR";
    /// 子のテストが作った孫プロセスの pid を書くファイルの名前（データ領域の中）。書き終えたら鍵も握っています。
    const GRANDCHILD_PID_FILE: &str = "holder-grandchild.pid";
    /// 親が、子が鍵を握るのを待つ長さ（秒）。
    const HOLD_WAIT_SECONDS: u64 = 30;
    /// 親が、子が鍵を握ったかを見に行く間隔（ミリ秒）。
    const HOLD_POLL_MS: u64 = 50;

    /// 親のテストが子プロセスとして動かす、鍵を握って待つだけのテスト。ふつうに流したときは何もしません。
    /// 鍵を握ったまま長く生きる孫（CLI や端末にあたるもの）を作り、その pid を書いてから、孫が終わるまで待ちます。
    /// 孫は親のテストが渡した標準入力（パイプ）を読み続ける `cat` で、親がパイプを閉じれば自分で終わります。
    #[test]
    #[ignore = "crash_holder の子プロセスとしてだけ動かす"]
    fn lock_holder() {
        let Some(dir) = std::env::var_os(HOLDER_DIR_ENV) else {
            return;
        };
        let dir = Path::new(&dir);
        let _instance = primary(dir);
        let mut grandchild = std::process::Command::new("cat")
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // 親が書きかけを読まないよう、別の名前で書いてから置き換えます。
        let pid_file = dir.join(GRANDCHILD_PID_FILE);
        let partial = pid_file.with_extension("partial");
        std::fs::write(&partial, grandchild.id().to_string()).unwrap();
        std::fs::rename(&partial, &pid_file).unwrap();
        // 孫が生きている間（親がパイプを閉じるまで）鍵を握って待ちます。
        let _ = grandchild.wait();
    }

    /// 鍵を握る子のテストプロセスと、その孫。落とすと子を止め、孫に渡したパイプを閉じます。
    /// 孫はパイプが閉じたのを見て自分で終わるので、pid に向けてシグナルを送ることはありません
    /// （終わったあとに使い回された番号の、関係ないプロセスを止めないため）。
    struct Holder {
        /// 子のテストプロセス。
        process: std::process::Child,
        /// 子と孫に渡した標準入力のパイプの書き口。`Child::wait` は標準入力を閉じてしまうので、子から取り出して持ちます。
        _stdin: std::process::ChildStdin,
        /// 孫の pid。子が書くまでは None。
        grandchild: Option<libc::pid_t>,
    }

    impl Holder {
        /// 孫が生きているか。パイプを持っている間は孫は終わらないので、この番号はまだ孫のものです。
        fn grandchild_is_alive(&self) -> bool {
            let Some(pid) = self.grandchild else {
                return false;
            };
            // SAFETY: シグナル 0 は送らずに、相手がいるかだけを確かめます。
            unsafe { libc::kill(pid, 0) == 0 }
        }
    }

    impl Drop for Holder {
        fn drop(&mut self) {
            // 子は自分で作って、まだ待ち終えていないプロセスなので、番号が使い回されることはありません。
            let _ = self.process.kill();
            let _ = self.process.wait();
            // このあとパイプの書き口が落ち、孫は読み終えて終わります。
        }
    }

    /// 別のプロセスに鍵を握らせ、孫を作らせてから、そのプロセスを強制終了（SIGKILL）します。
    /// アプリが落ちて、ロックファイルとソケットのファイルと、アプリが作った子だけが残った形になります。
    /// 返した Holder を落とすまで孫は生きています。
    fn crash_holder(dir: &Path) -> Holder {
        let mut process = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "single_instance::tests::lock_holder",
                "--ignored",
            ])
            .env(HOLDER_DIR_ENV, dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdin = process.stdin.take().expect("標準入力をパイプにした");
        let mut holder = Holder {
            process,
            _stdin: stdin,
            grandchild: None,
        };
        let pid_file = dir.join(GRANDCHILD_PID_FILE);
        let deadline = std::time::Instant::now() + Duration::from_secs(HOLD_WAIT_SECONDS);
        holder.grandchild = Some(loop {
            if let Ok(pid) = std::fs::read_to_string(&pid_file) {
                break pid.parse().unwrap();
            }
            assert!(std::time::Instant::now() < deadline, "子が鍵を握らない");
            std::thread::sleep(Duration::from_millis(HOLD_POLL_MS));
        });
        assert!(is_held(dir), "子が鍵を握っている");
        holder.process.kill().unwrap();
        holder.process.wait().unwrap();
        holder
    }

    /// ほかのだれかが鍵を握っているか。頼みは送らず、ロックファイルだけを試します。
    fn is_held(dir: &Path) -> bool {
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(lock_path(dir)) else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                // 取れてしまった鍵は、閉じる前に外します（Instance の Drop と同じ理由）。
                let _ = file.unlock();
                false
            }
            Err(error) => matches!(error, std::fs::TryLockError::WouldBlock),
        }
    }

    #[test]
    fn 落ちたあとに残った鍵では止まらない() {
        let dir = tempfile::tempdir().unwrap();
        let _holder = crash_holder(dir.path());
        assert!(lock_path(dir.path()).exists());
        assert!(socket_path(dir.path()).exists());

        let mut first = primary(dir.path());
        let (tx, rx) = mpsc::channel();
        let activation = first.listen(move || {
            let _ = tx.send(());
        });
        // 作り直したソケットで頼みを受けられる。
        assert!(matches!(
            acquire(dir.path(), Request::Activate).unwrap(),
            Startup::Secondary
        ));
        rx.recv_timeout(crate::test_wait::LIMIT).unwrap();
        assert!(activation.take());
    }

    /// アプリが落ちても、アプリが作った子（CLI や端末）が生きている間に鍵が残らない。
    /// Drop で外すのではなく OS が外す場面なので、子にロックが引き継がれていないこと（O_CLOEXEC）を確かめます。
    #[test]
    fn 長く生きる子プロセスに鍵は引き継がれない() {
        let dir = tempfile::tempdir().unwrap();
        let holder = crash_holder(dir.path());
        assert!(holder.grandchild_is_alive(), "孫は親が落ちても生きている");
        drop(primary(dir.path()));
    }

    /// ほかのスレッドが子プロセスを作ると、fork から exec までの間、子が同じ開き口の写しを持ちます。
    /// 写しが残っていても、1 つ目を落とせば次は 1 つ目になれる（閉じるだけでなくロックを外す）。
    #[test]
    fn 開き口の写しが残っていても手放せば次は一つ目になれる() {
        let dir = tempfile::tempdir().unwrap();
        let first = primary(dir.path());
        let copy = first.lock.try_clone().unwrap();
        drop(first);
        drop(primary(dir.path()));
        drop(copy);
    }

    #[test]
    fn 一つ目が終われば次は一つ目になれる() {
        let dir = tempfile::tempdir().unwrap();
        drop(primary(dir.path()));
        drop(primary(dir.path()));
    }

    #[test]
    fn データ領域が違えばぶつからない() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let _first = primary(a.path());
        let _second = primary(b.path());
    }
}
