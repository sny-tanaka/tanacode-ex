//! Chrome DevTools Protocol（CDP）でブラウザを動かす土台（内蔵ブラウザの移植の 1 つ目）。
//!
//! tanacode は Electron の Chromium を `webContents.debugger` で動かしていました。tanacode-ex は、アプリに組み込んだ
//! Chromium（CEF。`cef_host.rs`）を CDP で動かします。
//! - つなぎ方はパイプ（`--remote-debugging-pipe`。Chromium が fd 3 で頼みを読み、fd 4 に返事と知らせを書く）。
//!   デバッグのポートを開けないので、Mac の中のほかのプロセスが、ログインしたままのブラウザを操れません。
//! - 伝文は JSON を NUL（`\0`）で区切ったもの。返事は `id` で頼みに結び付け、`id` の無いものは知らせ（`method`）として配ります。

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{broadcast, oneshot};

/// 返事を待つ時間。
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// 1 つの伝文の大きさの上限（スクリーンショットが入る大きさ）。超えたものは捨てて、つなぎを切ります。
const MAX_MESSAGE_BYTES: usize = 256 * 1024 * 1024;

/// CDP の知らせ（`Page.loadEventFired` など）。`session` は、どのタブ（ターゲット）につないだものか。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Event {
    pub method: String,
    pub params: Value,
    pub session: Option<String>,
}

/// 頼みが通らなかったわけ。
#[derive(Debug, PartialEq)]
pub(crate) enum CdpError {
    /// ブラウザが断った（CDP の error の message）。
    Protocol(String),
    /// ブラウザが終わった・つなぎが切れた。
    Closed,
    /// 時間内に返事が無かった。
    Timeout,
}

impl std::fmt::Display for CdpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Protocol(message) => f.write_str(message),
            Self::Closed => f.write_str("the browser is not running"),
            Self::Timeout => f.write_str("the browser did not answer in time"),
        }
    }
}

type Pending = Mutex<HashMap<u64, oneshot::Sender<Result<Value, CdpError>>>>;

struct Inner {
    writer: Mutex<Box<dyn Write + Send>>,
    pending: Pending,
    next_id: AtomicU64,
    closed: AtomicBool,
    events: broadcast::Sender<Event>,
}

/// `Target.createTarget` を、ブラウザに送る代わりに受け持つもの（CEF でタブを窓の中に作るとき）。
pub(crate) type CreateTarget = Arc<
    dyn Fn(Value) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, CdpError>> + Send>>
        + Send
        + Sync,
>;

/// CDP のつなぎ。複製しても同じつなぎを指します。
#[derive(Clone)]
pub(crate) struct Cdp {
    inner: Arc<Inner>,
    create_target: Option<CreateTarget>,
}

impl Cdp {
    /// 読む口と書く口から、つなぎを作ります（読むのは別のスレッド）。
    pub(crate) fn over(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> Self {
        let (events, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            writer: Mutex::new(Box::new(writer)),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            events,
        });
        let reading = inner.clone();
        std::thread::spawn(move || read_loop(reader, &reading));
        Self {
            inner,
            create_target: None,
        }
    }

    /// タブを作る頼み（ブラウザ全体への `Target.createTarget`）を、`create` に任せます。
    #[cfg_attr(
        not(target_os = "macos"),
        allow(dead_code, reason = "CEF は macOS だけ")
    )]
    pub(crate) fn with_create_target(
        mut self,
        create: impl Fn(
            Value,
        )
            -> std::pin::Pin<Box<dyn Future<Output = Result<Value, CdpError>> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.create_target = Some(Arc::new(create));
        self
    }

    /// 知らせを受け取る口。受け取ったあとに届いたものだけが来ます。
    pub(crate) fn events(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// 頼みを送り、返事（result）を待ちます。`session` はタブにつないだときの sessionId。
    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, CdpError> {
        self.call_for(method, params, session, CALL_TIMEOUT).await
    }

    /// [`call`](Self::call) と同じですが、返事を待つ上限を `limit` にします（人がページで選ぶのを待つときなど、
    /// ふつうの 30 秒より長く待つもの）。
    pub(crate) async fn call_for(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        limit: Duration,
    ) -> Result<Value, CdpError> {
        if self.is_closed() {
            return Err(CdpError::Closed);
        }
        if method == "Target.createTarget"
            && session.is_none()
            && let Some(create) = &self.create_target
        {
            return create(params).await;
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let (answer, answered) = oneshot::channel();
        lock(&self.inner.pending).insert(id, answer);
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        let written = {
            let mut writer = lock(&self.inner.writer);
            writer.write_all(&bytes).and_then(|()| writer.flush())
        };
        if written.is_err() {
            lock(&self.inner.pending).remove(&id);
            return Err(CdpError::Closed);
        }
        match tokio::time::timeout(limit, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => {
                lock(&self.inner.pending).remove(&id);
                Err(CdpError::Timeout)
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// NUL で区切った伝文を読み、返事は待っている頼みに、知らせは配る口に渡します。切れたら、待っている頼みを全部終わらせます。
fn read_loop(reader: impl Read, inner: &Inner) {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader
            .by_ref()
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_until(0, &mut buffer)
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if buffer.last() == Some(&0) {
            buffer.pop();
        } else if buffer.len() > MAX_MESSAGE_BYTES {
            break;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&buffer) else {
            continue;
        };
        if let Some(id) = message["id"].as_u64() {
            let Some(answer) = lock(&inner.pending).remove(&id) else {
                continue;
            };
            let result = match message.get("error") {
                Some(error) => Err(CdpError::Protocol(
                    error["message"]
                        .as_str()
                        .unwrap_or("unknown error")
                        .to_owned(),
                )),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = answer.send(result);
        } else if let Some(method) = message["method"].as_str() {
            let _ = inner.events.send(Event {
                method: method.to_owned(),
                params: message.get("params").cloned().unwrap_or(Value::Null),
                session: message["sessionId"].as_str().map(str::to_owned),
            });
        }
    }
    inner.closed.store(true, Ordering::SeqCst);
    for (_, answer) in lock(&inner.pending).drain() {
        let _ = answer.send(Err(CdpError::Closed));
    }
}

/// テスト: ブラウザの代わりのプログラムを起動し、パイプでつなぎます。止めるのは返した `Child` を kill します。
#[cfg(all(test, unix))]
pub(crate) fn launch(
    exe: &std::path::Path,
    args: &[String],
) -> std::io::Result<(Cdp, std::process::Child)> {
    use std::os::{fd::FromRawFd, unix::process::CommandExt};
    // 頼み: 親が書き、子が fd 3 で読む / 返事: 子が fd 4 に書き、親が読む。
    let (to_child_read, to_child_write) = pipe()?;
    let (from_child_read, from_child_write) = pipe()?;
    let mut command = std::process::Command::new(exe);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: fork と exec の間で呼ぶのは、非同期シグナル安全な fcntl と dup2 だけ。
    unsafe {
        command.pre_exec(move || {
            // 3・4 にそのまま重ねると、先に置いたものを上書きすることがあるので、一度 10 以上に逃がしてから置く。
            let read = libc::fcntl(to_child_read, libc::F_DUPFD, 10);
            let write = libc::fcntl(from_child_write, libc::F_DUPFD, 10);
            if read < 0 || write < 0 || libc::dup2(read, 3) < 0 || libc::dup2(write, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn();
    // 子に渡した側は、親では閉じる（閉じないと、子が終わっても読み終わりが来ない）。
    unsafe {
        libc::close(to_child_read);
        libc::close(from_child_write);
    }
    let child = match child {
        Ok(child) => child,
        Err(error) => {
            unsafe {
                libc::close(to_child_write);
                libc::close(from_child_read);
            }
            return Err(error);
        }
    };
    // SAFETY: どちらも pipe で作り、ここだけが持つ fd。
    let writer = unsafe { std::fs::File::from_raw_fd(to_child_write) };
    let reader = unsafe { std::fs::File::from_raw_fd(from_child_read) };
    Ok((Cdp::over(reader, writer), child))
}

/// 閉じ忘れても子に渡らないよう、両端に FD_CLOEXEC を付けたパイプ。
#[cfg(all(test, unix))]
fn pipe() -> std::io::Result<(i32, i32)> {
    let mut fds = [0; 2];
    // SAFETY: fds は 2 つの int。
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for fd in fds {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((fds[0], fds[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// NUL で区切った JSON を返す、ブラウザの代わり（Python）。Target.getTargets に答え、知らせを 1 つ送り、
    /// わざと失敗する頼みには error を返す。
    const FAKE: &str = r#"
import json, os
inp = os.fdopen(3, 'rb'); out = os.fdopen(4, 'wb')
buf = b''
while True:
    chunk = inp.read1(65536)
    if not chunk:
        break
    buf += chunk
    while b'\0' in buf:
        raw, buf = buf.split(b'\0', 1)
        req = json.loads(raw)
        if req['method'] == 'Bad.method':
            res = {'id': req['id'], 'error': {'code': -32601, 'message': "'Bad.method' wasn't found"}}
        else:
            out.write(json.dumps({'method': 'Target.targetCreated', 'params': {'targetInfo': {'type': 'page'}}, 'sessionId': req.get('sessionId')}).encode() + b'\0')
            res = {'id': req['id'], 'result': {'echo': req['method'], 'params': req['params']}}
        out.write(json.dumps(res).encode() + b'\0')
        out.flush()
        if req['method'] == 'Browser.close':
            raise SystemExit(0)
"#;

    #[cfg(unix)]
    #[test]
    fn パイプで頼みを送り_返事と知らせとエラーを受け取り_終わったら切れたと分かる() {
        // python3 が無いときに黙って通ると、確かめないまま通ってしまうので、落とす。
        let python = which("python3").expect("このテストには python3 が要ります");
        let rt = runtime();
        let (cdp, mut child) =
            launch(&python, &["-c".to_owned(), FAKE.to_owned()]).expect("launch");
        let mut events = cdp.events();
        let result = rt
            .block_on(cdp.call("Target.getTargets", json!({"x": 1}), Some("S1")))
            .unwrap();
        assert_eq!(
            result,
            json!({"echo": "Target.getTargets", "params": {"x": 1}})
        );
        let event = rt.block_on(events.recv()).unwrap();
        assert_eq!(event.method, "Target.targetCreated");
        assert_eq!(event.session.as_deref(), Some("S1"));
        assert_eq!(
            rt.block_on(cdp.call("Bad.method", json!({}), None)),
            Err(CdpError::Protocol("'Bad.method' wasn't found".to_owned()))
        );
        rt.block_on(cdp.call("Browser.close", json!({}), None))
            .unwrap();
        child.wait().unwrap();
        // 読み終わりが来れば、閉じたと分かり、それからの頼みはすぐ失敗する。
        for _ in crate::test_wait::tries() {
            if cdp.is_closed() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            rt.block_on(cdp.call("Page.navigate", json!({}), None)),
            Err(CdpError::Closed)
        );
    }

    fn which(name: &str) -> Result<std::path::PathBuf, ()> {
        std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(name))
                    .find(|path| path.is_file())
            })
            .ok_or(())
    }
}
