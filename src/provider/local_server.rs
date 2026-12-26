//! 接続のサーバーを、使うときだけ動かす仕組み（OpenAI 互換 API の接続の「起動コマンド」）。
//!
//! - 動かすコマンドは、利用者がこの Mac の接続の設定に入れた物だけ（`settings::ServerSettings`）。作業フォルダのファイル・
//!   MCP・エージェントのツール・スマホの画面からは渡せない。
//! - 依頼の前に [`serve`] を呼ぶ。つながらなければコマンドを動かし、受け付けが始まるのを待つ。返した札（[`Lease`]）を
//!   持っている間は止めない。もう動いていれば（人が起動した物も）、そのまま使う。
//! - 同じ接続先（ホストとポート）で動かすのは 1 つだけ。あとから来た依頼は、同じ起動を待つ。
//! - 札が無くなってから決めた時間がたったら止める。見回りはせず、最後の札を手放したときに 1 回だけ予約する。
//! - 止めるのは、このアプリが起動したプロセスグループだけ。アプリを閉じたとき（`tools::stop_all_groups`）と、落ちたあとの
//!   次の起動（`leftover`）でも、見張りに入れたこのグループを止める。
//!
//! コマンドは、利用者のログインシェルを `/bin/sh` の下に置いて動かします。シェルは最後のコマンドに自分を置き換える
//! （exec）ことがあり、そうなるとグループの頭のコマンドが変わって、次の起動で照らし合わせられないためです。

use super::refused;
use crate::{
    aside::{Aside, AsideKind},
    handover::Cause,
    runtime::{UiEvent, UiSender},
    settings::ConnectionProfile,
};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    path::Path,
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::watch, task::JoinHandle};

/// 受け付けが始まるのを待つ上限（大きなモデルを外付けのディスクから読むときでも足りる長さ）。
const START_LIMIT: Duration = Duration::from_secs(10 * 60);
/// 受け付けを待つ間に、確かめる間隔。
const READY_POLL: Duration = Duration::from_millis(250);
/// 受け付けを確かめる 1 回の頼みの上限。
const READY_TIMEOUT: Duration = Duration::from_secs(5);
/// もう動いているかを見るときの、つなぐ上限。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// 止める合図のあと、自分で終わるのを待つ長さ。過ぎたら強く止める。
const STOP_GRACE: Duration = Duration::from_secs(10);
/// 依頼のつながりが切れたあと、サーバーのプロセスが終わったかを待って見る上限。
const EXIT_NOTICE: Duration = Duration::from_secs(3);
/// プロセスが終わったあと、残りの出力を待つ上限（孫が出力の口を持ったままのことがある）。
const LOG_WAIT: Duration = Duration::from_millis(500);
/// 残す出力の終わりの行の数と、1 行の字の数。
const TAIL_LINES: usize = 8;
const TAIL_LINE_CHARS: usize = 300;
/// グループの頭に置くシェル（`leftover` が照らすプログラム）。
const HEAD_SHELL: &str = "/bin/sh";

/// 起動のしかた。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Launch {
    command: String,
    /// 使わずにこの長さがたったら止める（`None` は止めない）。
    idle: Option<Duration>,
    limits: Limits,
}

/// 待つ長さの上限（テストで変える）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Limits {
    /// 受け付けが始まるまで。
    start: Duration,
    /// 止める合図のあと、自分で終わるまで。
    stop: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            start: START_LIMIT,
            stop: STOP_GRACE,
        }
    }
}

impl Launch {
    /// 接続の設定から作ります（コマンドが空なら `None`。今までどおり、何も起動しない）。
    pub(super) fn of(profile: &ConnectionProfile) -> Option<Self> {
        let command = profile.server.command.trim();
        (profile.kind == crate::ProviderKind::Compatible && !command.is_empty()).then(|| Self {
            command: command.to_owned(),
            idle: (profile.server.idle_minutes > 0)
                .then(|| Duration::from_secs(u64::from(profile.server.idle_minutes) * 60)),
            limits: Limits::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn test(command: &str, idle: Option<Duration>) -> Self {
        Self {
            command: command.to_owned(),
            idle,
            limits: Limits::default(),
        }
    }
}

/// 起動できなかったわけ。
#[derive(Clone, Debug)]
enum Failure {
    /// プロセスを作れなかった（OS の理由）。
    Spawn(String),
    /// 受け付けを始める前に終わった（終わりのコードと、出力の終わり）。
    Exited(Option<i32>, String),
    /// 上限まで待っても受け付けが始まらなかった（上限と、出力の終わり）。
    TimedOut(Duration, String),
    /// 受け付けを始めたあとに終わった（終わりのコードと、出力の終わり）。
    Crashed(Option<i32>, String),
}

impl Failure {
    fn tail(&self) -> &str {
        match self {
            Self::Spawn(reason) => reason,
            Self::Exited(_, tail) | Self::TimedOut(_, tail) | Self::Crashed(_, tail) => tail,
        }
    }

    /// 会話に出す文。
    fn text(&self) -> String {
        use crate::locale::text;
        let head = match self {
            Self::Spawn(_) => text("server_failed_spawn"),
            Self::Exited(Some(code), _) => {
                text("server_failed_exit").replace("{code}", &code.to_string())
            }
            Self::Exited(None, _) => text("server_failed_killed"),
            Self::TimedOut(limit, _) => text("server_failed_timeout")
                .replace("{minutes}", &(limit.as_secs() / 60).to_string()),
            Self::Crashed(Some(code), _) => {
                text("server_crashed").replace("{code}", &code.to_string())
            }
            Self::Crashed(None, _) => text("server_crashed_killed"),
        };
        match self.tail() {
            "" => head,
            tail => format!("{head}\n{tail}"),
        }
    }
}

#[derive(Clone, Debug)]
enum Phase {
    Starting,
    Ready,
    /// 受け付けを始めたあとに終わり、残りを片付けている。
    Exiting,
    Failed(Failure),
    /// 止めた。
    Ended,
}

/// このアプリが起動したサーバー。
struct Running {
    id: u64,
    command: String,
    phase: watch::Receiver<Phase>,
    /// 真にすると止まる。
    stop: watch::Sender<bool>,
    runtime: tokio::runtime::Handle,
}

/// 接続先を使う今の接続の、起動のしかた（`settings_changed` が書く。無ければ、まだ設定を受けていない）。止めるまでの
/// 時間はここから決める。依頼が持つ接続は始めたときの写しなので、作業中に変えた設定を写しの値で戻さないため。
type Plans = Option<Vec<Launch>>;

#[derive(Default)]
struct Entry {
    plans: Plans,
    /// 持たれている札の数。
    users: usize,
    /// 設定を受けていない接続先で使う、止めるまでの時間（依頼の接続の値）。
    fallback: Option<Duration>,
    running: Option<Running>,
    /// 止める予約（使っていない間だけ、1 つ）。
    timer: Option<JoinHandle<()>>,
}

impl Entry {
    fn cancel_timer(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }

    /// `command` で動かした物を、使わずに止めるまでの時間（内側の `None` は止めない。同じコマンドの接続がいくつもあれば、
    /// 長い方）。もうどの接続もこのコマンドを使わなければ `None`。
    fn idle(&self, command: &str) -> Option<Option<Duration>> {
        match &self.plans {
            None => Some(self.fallback),
            Some(plans) => plans
                .iter()
                .filter(|launch| launch.command == command)
                .map(|launch| launch.idle)
                .reduce(longest),
        }
    }

    /// 覚えておく物が無いか（今の設定は、止まっている間も覚えておく）。
    fn is_empty(&self) -> bool {
        self.users == 0 && self.running.is_none() && self.plans.is_none()
    }

    /// 使っている物が無ければ、止めるか、止める予約をします。
    fn rest(&mut self, address: &str) {
        self.cancel_timer();
        let Some(running) = self.running.as_ref().filter(|_| self.users == 0) else {
            return;
        };
        // 起動の途中で待つ人がいなくなった（止めた・アーカイブした）ときは、起動もやめる。
        let starting = matches!(*running.phase.borrow(), Phase::Starting);
        let idle = match self.idle(&running.command) {
            Some(idle) if !starting => idle,
            _ => {
                running.stop.send_replace(true);
                return;
            }
        };
        let Some(idle) = idle else {
            return;
        };
        let (address, id) = (address.to_owned(), running.id);
        self.timer = Some(running.runtime.spawn(async move {
            tokio::time::sleep(idle).await;
            let servers = servers();
            if let Some(entry) = servers.get(&address)
                && entry.users == 0
                && let Some(running) = entry.running.as_ref().filter(|running| running.id == id)
            {
                running.stop.send_replace(true);
            }
        }));
    }
}

/// 接続先（ホストとポート）ごとの、動かしているサーバー。
static SERVERS: Mutex<BTreeMap<String, Entry>> = Mutex::new(BTreeMap::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn servers() -> MutexGuard<'static, BTreeMap<String, Entry>> {
    SERVERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 接続先のホストとポート。同じ Mac を指す書き方はそろえます。
fn address_of(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(base_url).ok()?;
    let host = match url.host_str()? {
        "localhost" | "[::1]" => "127.0.0.1",
        host => host,
    };
    Some(format!("{host}:{}", url.port_or_known_default()?))
}

/// 接続先につながるか（つなぐだけで、何も送らない）。
pub(super) async fn reachable(base_url: &str) -> bool {
    let Some((host, port)) = reqwest::Url::parse(base_url).ok().and_then(|url| {
        let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
        Some((host, url.port_or_known_default()?))
    }) else {
        return false;
    };
    let connect = tokio::net::TcpStream::connect((host.as_str(), port));
    matches!(
        tokio::time::timeout(CONNECT_TIMEOUT, connect).await,
        Ok(Ok(_))
    )
}

/// サーバーを使っている札。持っている間は止めません。
pub(crate) struct Lease {
    address: String,
    /// このアプリが起動した物なら、その段階（無ければ、人が起動した物かほかのプログラム）。
    ours: Option<watch::Receiver<Phase>>,
    /// 起動を待ったか。
    pub(crate) waited: bool,
}

impl Lease {
    fn take(address: String, launch: &Launch) -> Self {
        let mut servers = servers();
        let entry = servers.entry(address.clone()).or_default();
        entry.cancel_timer();
        entry.fallback = if entry.running.is_some() {
            longest(entry.fallback, launch.idle)
        } else {
            launch.idle
        };
        entry.users += 1;
        Self {
            address,
            ours: None,
            waited: false,
        }
    }

    /// 依頼の失敗に、サーバーのわけを添えます。
    /// - このアプリが起動した物が落ちていれば、落ちたことと出力の終わり。
    /// - 人が起動した物なら、ポートをほかのプログラムが使っているかもしれないという一言（わけの分からない失敗だけ）。
    pub(super) async fn explain(mut self, error: anyhow::Error) -> anyhow::Error {
        let cause = super::cause_of(&error);
        // サーバーが番号を付けて断ったのなら、サーバーは動いている。
        let answered = error.downcast_ref::<super::Refused>().is_some();
        let note = match &mut self.ours {
            Some(_) if answered => return error,
            Some(phase) => {
                // つながりが切れたことの方が、プロセスが終わったことより先に届くことがある。
                let exited = tokio::time::timeout(
                    EXIT_NOTICE,
                    phase.wait_for(|phase| !matches!(phase, Phase::Ready)),
                )
                .await
                .is_ok();
                if !exited {
                    return error;
                }
                let end = phase
                    .wait_for(|phase| matches!(phase, Phase::Failed(_) | Phase::Ended))
                    .await;
                match end.as_deref() {
                    Ok(Phase::Failed(failure)) => failure.text(),
                    _ => return error,
                }
            }
            None if answered && !matches!(cause, Cause::Unknown | Cause::LikelyElsewhere) => {
                return error;
            }
            None => crate::locale::text("server_not_ours"),
        };
        refused(cause, format!("{error}\n{note}"))
    }
}

/// 起動コマンドの無い接続の依頼が、このアプリの起動したサーバーに向かうときの札（向かわなければ `None`）。どの接続から
/// でも、使っている間は止めないために数える。
pub(super) fn join(base_url: &str) -> Option<Lease> {
    let address = address_of(base_url)?;
    let mut servers = servers();
    let entry = servers.get_mut(&address)?;
    let running = entry.running.as_ref()?;
    if *running.stop.borrow() || !matches!(*running.phase.borrow(), Phase::Ready) {
        return None;
    }
    let ours = Some(running.phase.clone());
    entry.cancel_timer();
    entry.users += 1;
    Some(Lease {
        address,
        ours,
        waited: false,
    })
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut servers = servers();
        let Some(entry) = servers.get_mut(&self.address) else {
            return;
        };
        entry.users = entry.users.saturating_sub(1);
        entry.rest(&self.address);
        if entry.is_empty() {
            servers.remove(&self.address);
        }
    }
}

/// 長い方（`None` は止めないので、いちばん長い）。
fn longest(a: Option<Duration>, b: Option<Duration>) -> Option<Duration> {
    Some(a?.max(b?))
}

/// 起動を待っていることを会話に出す行。途中で手放したら（止めた・区切りで止まった）、待つのをやめたと出します。
struct Notice<'a> {
    tx: &'a UiSender,
    open: bool,
}

impl<'a> Notice<'a> {
    fn new(tx: &'a UiSender) -> Self {
        Self { tx, open: false }
    }

    fn send(&self, key: &'static str, detail: &str) {
        let _ = self
            .tx
            .send(UiEvent::Aside(Aside::keyed(AsideKind::Server, key, detail)));
    }

    fn waiting(&mut self) {
        if !self.open {
            self.open = true;
            self.send(crate::aside::SERVER_STARTING, "");
        }
    }

    fn finish(&mut self, key: &'static str, detail: &str) {
        if std::mem::take(&mut self.open) {
            self.send(key, detail);
        }
    }
}

impl Drop for Notice<'_> {
    fn drop(&mut self) {
        self.finish("server_wait_stopped", "");
    }
}

/// 接続先のサーバーを使えるようにします。つながらなければ `launch` で起動し、受け付けが始まるまで待ちます。
/// 途中で手放すと待つのをやめ、ほかに待つ人がいなければ起動もやめます。
pub(super) async fn serve(
    launch: &Launch,
    base_url: &str,
    key: Option<&str>,
    tx: &UiSender,
) -> Result<Option<Lease>> {
    let Some(address) = address_of(base_url) else {
        return Ok(None);
    };
    let mut notice = Notice::new(tx);
    let mut lease = Lease::take(address, launch);
    // 前のアプリが残したサーバーを止めている途中なら、終わるのを待つ（止まる寸前の物につながない）。
    while crate::leftover::reaping() {
        notice.waiting();
        tokio::time::sleep(READY_POLL).await;
    }
    loop {
        let (mut phase, stopping) = match watch_running(&lease.address) {
            Some(current) => current,
            None => {
                if reachable(base_url).await {
                    // つなぐ間にほかの依頼が起動を始めていれば、その受け付けを待つ。
                    if watch_running(&lease.address).is_some() {
                        continue;
                    }
                    notice.finish("server_ready", "");
                    return Ok(Some(lease));
                }
                // 依頼が持つ写しのコマンドがもう設定に無ければ、動かさない。
                let Some(phase) = start(&lease.address, launch, base_url, key) else {
                    return Err(settings_gone());
                };
                notice.waiting();
                lease.waited = true;
                (phase, false)
            }
        };
        if stopping {
            notice.waiting();
            let _ = phase
                .wait_for(|phase| matches!(phase, Phase::Failed(_) | Phase::Ended))
                .await;
            continue;
        }
        if matches!(*phase.borrow(), Phase::Starting) {
            notice.waiting();
            lease.waited = true;
        }
        let reached = match phase
            .wait_for(|phase| !matches!(phase, Phase::Starting))
            .await
        {
            Ok(phase) => phase.clone(),
            Err(_) => Phase::Ended,
        };
        match reached {
            Phase::Starting | Phase::Ready => {
                lease.ours = Some(phase);
                notice.finish("server_ready", "");
                return Ok(Some(lease));
            }
            Phase::Failed(failure) if lease.waited => {
                notice.finish("server_failed", failure.tail());
                return Err(refused(Cause::Elsewhere, failure.text()));
            }
            // 待つ間に止まるのは、接続の設定が変わったか消えたとき（使う人がいる間は、ほかのわけでは止めない）。
            Phase::Ended if lease.waited => {
                notice.finish("server_failed", "");
                return Err(settings_gone());
            }
            // 使い始める前に終わっていた。もう一度見る。
            Phase::Exiting | Phase::Failed(_) | Phase::Ended => {}
        }
    }
}

/// 待つ間に、接続の設定が変わったか消えた。
fn settings_gone() -> anyhow::Error {
    refused(
        Cause::Elsewhere,
        crate::locale::text("server_failed_changed"),
    )
}

/// 動かしているサーバーの段階と、止めている（終わりかけている）途中か。
fn watch_running(address: &str) -> Option<(watch::Receiver<Phase>, bool)> {
    let servers = servers();
    let running = servers.get(address)?.running.as_ref()?;
    let exiting = matches!(*running.phase.borrow(), Phase::Exiting);
    Some((running.phase.clone(), exiting || *running.stop.borrow()))
}

/// サーバーを起動し、その段階を返します（もう動かしていれば、その段階）。今の設定に無いコマンドなら `None`。
fn start(
    address: &str,
    launch: &Launch,
    base_url: &str,
    key: Option<&str>,
) -> Option<watch::Receiver<Phase>> {
    let mut servers = servers();
    let entry = servers.entry(address.to_owned()).or_default();
    if let Some(running) = &entry.running {
        return Some(running.phase.clone());
    }
    entry.idle(&launch.command)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (phase_tx, phase) = watch::channel(Phase::Starting);
    let started = phase.clone();
    let (stop, stopped) = watch::channel(false);
    entry.running = Some(Running {
        id,
        command: launch.command.clone(),
        phase,
        stop,
        runtime: tokio::runtime::Handle::current(),
    });
    let address = address.to_owned();
    let launch = launch.clone();
    let url = format!("{base_url}/models");
    let key = key.map(str::to_owned);
    tokio::spawn(async move {
        let end = supervise(&launch, (url, key), &phase_tx, stopped).await;
        // 先に一覧から外す（終わりを見た依頼が、止まった物をまた見つけないように）。
        {
            let mut servers = self::servers();
            if let Some(entry) = servers.get_mut(&address)
                && entry.running.as_ref().is_some_and(|now| now.id == id)
            {
                entry.running = None;
                entry.cancel_timer();
                if entry.is_empty() {
                    servers.remove(&address);
                }
            }
        }
        phase_tx.send_replace(end);
    });
    Some(started)
}

/// 利用者が入れたコマンドを、シェルに渡す字にします。全体が 1 つのファイルのパス（空白を含んでもよい）ならそのファイルを
/// 動かし、引用符の中の `~/` もホームにします（シェルは引用符の中の `~` を開かない）。
fn command_line(command: &str, home: Option<&Path>) -> String {
    let command = command.trim();
    let Some(home) = home else {
        return command.to_owned();
    };
    let path = match command.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => Path::new(command).to_path_buf(),
    };
    if path.is_absolute() && path.is_file() {
        return super::cli::shell_quote(&path.to_string_lossy());
    }
    for quote in ['"', '\''] {
        if let Some(rest) = command.strip_prefix(&format!("{quote}~/")) {
            return format!("{quote}{}/{rest}", home.display());
        }
    }
    command.to_owned()
}

/// サーバーのプロセスを作ります（ホームフォルダで、利用者のログインシェルの環境で動かす）。
fn spawn(command: &str) -> std::io::Result<tokio::process::Child> {
    let home = crate::delegation_facts::home_dir();
    let shell = crate::tools::shell_command(&command_line(command, home.as_deref()));
    let shell = shell.as_std();
    let mut process = tokio::process::Command::new(HEAD_SHELL);
    // 2 つ目の文があるので、頭のシェルは自分を置き換えずに残る。
    process
        .args(["-c", "\"$@\"; exit $?", "sh"])
        .arg(shell.get_program())
        .args(shell.get_args())
        .envs(
            shell
                .get_envs()
                .filter_map(|(key, value)| Some((key, value?))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    process.process_group(0);
    if let Some(home) = home {
        process.current_dir(home);
    }
    process.spawn()
}

/// サーバーを動かし、終わるまで見ます。
async fn supervise(
    launch: &Launch,
    (url, key): (String, Option<String>),
    phase: &watch::Sender<Phase>,
    mut stop: watch::Receiver<bool>,
) -> Phase {
    let limits = launch.limits;
    let mut child = match spawn(&launch.command) {
        Ok(child) => child,
        Err(error) => return Phase::Failed(Failure::Spawn(error.to_string())),
    };
    let mut guard = crate::tools::ProcessGroupGuard::new(&child, HEAD_SHELL.as_ref());
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut drains = tokio::task::JoinSet::new();
    if let Some(pipe) = child.stdout.take() {
        drains.spawn(super::cli::keep_tail(pipe, log.clone()));
    }
    if let Some(pipe) = child.stderr.take() {
        drains.spawn(super::cli::keep_tail(pipe, log.clone()));
    }
    enum End {
        Stop,
        Exited(Option<i32>),
        TimedOut,
    }
    let mut ready = false;
    let end = {
        let answering = answering(&url, key.as_deref());
        tokio::pin!(answering);
        let limit = tokio::time::sleep(limits.start);
        tokio::pin!(limit);
        loop {
            tokio::select! {
                biased;
                _ = stop.wait_for(|stop| *stop) => break End::Stop,
                status = child.wait() => {
                    break End::Exited(status.ok().and_then(|status| status.code()));
                }
                () = &mut answering, if !ready => {
                    ready = true;
                    phase.send_replace(Phase::Ready);
                }
                () = &mut limit, if !ready => break End::TimedOut,
            }
        }
    };
    if ready && matches!(end, End::Exited(_)) {
        phase.send_replace(Phase::Exiting);
    }
    // グループごと止める。頭のプロセスを引き取りながら待つ（引き取らないと、グループが空にならない）。
    let stopping = tokio::task::spawn_blocking(move || guard.stop(limits.stop));
    let _ = tokio::join!(child.wait(), stopping);
    if matches!(end, End::Stop) {
        return Phase::Ended;
    }
    let _ = tokio::time::timeout(LOG_WAIT, async {
        while drains.join_next().await.is_some() {}
    })
    .await;
    let tail = tail(
        &log.lock().unwrap_or_else(PoisonError::into_inner),
        key.as_deref(),
    );
    Phase::Failed(match end {
        End::Exited(code) if ready => Failure::Crashed(code, tail),
        End::Exited(code) => Failure::Exited(code, tail),
        End::Stop | End::TimedOut => Failure::TimedOut(limits.start, tail),
    })
}

/// 受け付けが始まるまで待ちます。モデルを読み込む間に 503 を返すサーバーがあるので、それは「まだ」とします。
async fn answering(url: &str, key: Option<&str>) {
    let client = reqwest::Client::new();
    loop {
        tokio::time::sleep(READY_POLL).await;
        let mut request = client.get(url).timeout(READY_TIMEOUT);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        if let Ok(response) = request.send().await
            && response.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            return;
        }
    }
}

/// 出力の終わりの数行。色の指定を外し、接続のキーと秘密の形をした字を伏せます。
fn tail(log: &[u8], key: Option<&str>) -> String {
    let mut text = String::from_utf8_lossy(log).replace('\r', "\n");
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        text = text.replace(key, "[redacted]");
    }
    let text = crate::aside::redact_text(&without_escapes(&text));
    let lines: Vec<String> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(|line| crate::tools::truncate_chars(line, TAIL_LINE_CHARS))
        .collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
}

/// 端末の色などの指定（`ESC [ … 英字`）を外します。
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.next_if_eq(&'[').is_some() {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

/// 今の接続のすべて（`profiles`）を受けます。アプリが起動したとき（`before` は無し）と、接続 `before` の設定が変わったか
/// 消えたあとに呼びます。止めるまでの時間は、作業中の依頼があっても、ここで受けた値で決まります。もうどの接続も使わない
/// サーバーは、使っていなければすぐ、使っていれば終わったあとに止めます。起動の途中なら、待つのもやめます。
pub(super) fn settings_changed(before: Option<&ConnectionProfile>, profiles: &[ConnectionProfile]) {
    let address = |profile: &ConnectionProfile| {
        super::normalize_base_url(&profile.base_url).and_then(|url| address_of(&url))
    };
    let mut plans: BTreeMap<String, Vec<Launch>> = BTreeMap::new();
    if let Some(address) = before.and_then(address) {
        plans.entry(address).or_default();
    }
    for profile in profiles {
        if let (Some(address), Some(launch)) = (address(profile), Launch::of(profile)) {
            plans.entry(address).or_default().push(launch);
        }
    }
    let mut servers = servers();
    for (address, plans) in plans {
        let entry = servers.entry(address.clone()).or_default();
        if entry.plans.as_ref() == Some(&plans) {
            continue;
        }
        entry.plans = Some(plans);
        if let Some(running) = &entry.running
            && entry.idle(&running.command).is_none()
            && matches!(*running.phase.borrow(), Phase::Starting)
        {
            running.stop.send_replace(true);
            continue;
        }
        entry.rest(&address);
    }
}

#[cfg(all(test, unix))]
#[path = "local_server_tests.rs"]
mod tests;
