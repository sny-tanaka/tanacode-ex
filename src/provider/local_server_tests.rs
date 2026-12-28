//! `local_server` のテスト。サーバーは、テストの中で作る小さい perl の偽物で、本物の LLM・ネットワーク・キーチェーンには
//! 触りません。時間では測らず、段階の知らせと、偽物が書くファイルで確かめます（上限は、壊れたときに止まるための物）。

use super::*;
use crate::{ProviderKind, settings::ServerSettings};
use std::{path::PathBuf, sync::Mutex};

/// 壊れたときに、テストを止めるまでの上限。
const LIMIT: Duration = Duration::from_secs(60);

/// 偽のサーバーの置き場。動いた数だけ `starts` に行（プロセスの番号）が増える。
struct Fake {
    dir: tempfile::TempDir,
    port: u16,
    /// 受け付けを始めさせるまで、ポートを押さえておくソケット。受け付けはしないので、つなぎに来ても断られる。
    held: Mutex<Option<tokio::net::TcpSocket>>,
}

impl Fake {
    fn new() -> Self {
        // 番号を決めてすぐ手放すと、並行して動くほかのテストが同じポートで受け付けを始めることがある。
        let held = tokio::net::TcpSocket::new_v4().unwrap();
        held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = held.local_addr().unwrap().port();
        let fake = Self {
            dir: tempfile::tempdir().unwrap(),
            port,
            held: Mutex::new(Some(held)),
        };
        // `gate` ができるまで受け付けを始めない。始めたあとは、一覧にも依頼にも答える。
        std::fs::write(
            fake.path("server.pl"),
            r#"use IO::Socket::INET;
use IO::Select;
my ($dir, $port, $owner) = @ARGV;
# テストが途中で終わったら（プロセスが無い・フォルダが無い）、残らずに終了する。
sub check { exit 0 unless -d $dir && kill(0, $owner); }
sub nap { check(); select(undef, undef, undef, 0.02); }
# `linger` があれば、止める合図のあとも `leave` ができるまで残る。
$SIG{TERM} = sub {
    if (-e "$dir/linger") { open(my $mark, '>', "$dir/stopping"); close($mark); nap() until -e "$dir/leave"; }
    exit 0;
};
open(my $log, '>>', "$dir/starts"); print $log "$$\n"; close($log);
nap() until -e "$dir/gate";
my $server = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $port, Listen => 16, ReuseAddr => 1) or die "bind: $!";
my $waiting = IO::Select->new($server);
while (1) {
    check() until $waiting->can_read(0.1);
    my $client = $server->accept or next;
    my ($line, $length) = (scalar(<$client>), 0);
    while (my $head = <$client>) { $length = $1 if $head =~ /^content-length: (\d+)/i; last if $head =~ /^\r?$/; }
    read($client, my $body, $length) if $length;
    if (($line // '') =~ /^POST/ && -e "$dir/crash") {
        print $client "HTTP/1.1 200 OK\r\ncontent-length: 999\r\n\r\n";
        print STDERR "worker ran out of memory\nAuthorization: Bearer abcdefghijkl\n";
        exit 9;
    }
    my $reply = ($line // '') =~ /^POST/
        ? "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n"
        : "{\"data\":[{\"id\":\"fake\",\"context_length\":4321}]}";
    print $client "HTTP/1.1 200 OK\r\ncontent-length: " . length($reply) . "\r\nconnection: close\r\n\r\n$reply";
    close($client);
}
"#,
        )
        .unwrap();
        fake
    }

    /// すぐに受け付けを始める物。
    fn open() -> Self {
        let fake = Self::new();
        fake.open_gate();
        fake
    }

    fn open_gate(&self) {
        self.held.lock().unwrap().take();
        self.mark("gate");
    }

    fn mark(&self, name: &str) {
        std::fs::write(self.path(name), "").unwrap();
    }

    /// 接続の設定を `profiles` に変える。
    fn set(&self, profiles: &[ConnectionProfile]) {
        settings_changed(Some(&self.profile(10)), profiles);
    }

    /// 今の設定での、使わずに止めるまでの時間。
    fn idle(&self) -> Option<Option<Duration>> {
        servers()[&self.address()].idle(&self.command())
    }

    /// 止める予約が入っているか。
    fn booked(&self) -> bool {
        servers()[&self.address()].timer.is_some()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self) -> String {
        format!(
            "/usr/bin/perl '{}' '{}' {} {}",
            self.path("server.pl").display(),
            self.dir.path().display(),
            self.port,
            std::process::id()
        )
    }

    /// アプリを通さずに起動する。`owner` のプロセスが終わると、偽のサーバーも終了する。
    fn run(&self, owner: u32) -> tokio::process::Child {
        tokio::process::Command::new("/usr/bin/perl")
            .arg(self.path("server.pl"))
            .arg(self.dir.path())
            .arg(self.port.to_string())
            .arg(owner.to_string())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    async fn accepting(&self) {
        tokio::time::timeout(LIMIT, async {
            while !reachable(&self.url()).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("受け付けが始まらない");
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    fn address(&self) -> String {
        address_of(&self.url()).unwrap()
    }

    fn starts(&self) -> Vec<i32> {
        std::fs::read_to_string(self.path("starts"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse().ok())
            .collect()
    }

    fn profile(&self, idle_minutes: u32) -> ConnectionProfile {
        ConnectionProfile {
            id: "local".to_owned(),
            name: "local".to_owned(),
            kind: ProviderKind::Compatible,
            base_url: self.url(),
            claude_dir: String::new(),
            color: Default::default(),
            remote_control: false,
            cli_mcp: false,
            server: ServerSettings {
                command: self.command(),
                idle_minutes,
            },
        }
    }

    async fn serve(&self, idle: Option<Duration>, tx: &UiSender) -> Result<Lease> {
        let launch = Launch::test(&self.command(), idle);
        tokio::time::timeout(LIMIT, serve(&launch, &self.url(), None, tx))
            .await
            .expect("起動が終わらない")
            .map(Option::unwrap)
    }

    async fn stopped(&self) {
        until(|| watch_running(&self.address()).is_none()).await;
    }
}

async fn until(done: impl Fn() -> bool) {
    tokio::time::timeout(LIMIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("待っていた形にならない");
}

/// まだ動いているか。止め終わった直後は回収を待つだけのプロセスが残り、`kill(pid, 0)` が成功することがあるので、
/// それは止まったものとします（`ps` の状態の `Z` と、終了の途中の `E`）。
fn running(pid: i32) -> bool {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    !state.is_empty() && !state.starts_with('Z') && !state.contains('E')
}

/// 会話に出た、サーバーの行の鍵。
fn rows(rx: &std::sync::mpsc::Receiver<UiEvent>) -> Vec<&'static str> {
    rx.try_iter()
        .filter_map(|event| match event {
            UiEvent::Aside(aside) if aside.kind == AsideKind::Server => aside.key,
            _ => None,
        })
        .collect()
}

#[test]
fn 起動コマンドが空か_ほかの種類の接続なら_何も起動しない() {
    let fake = Fake::new();
    let mut profile = fake.profile(10);
    assert_eq!(
        Launch::of(&profile),
        Some(Launch::test(
            &fake.command(),
            Some(Duration::from_secs(600))
        ))
    );
    profile.server.idle_minutes = 0;
    assert_eq!(Launch::of(&profile).unwrap().idle, None);
    profile.kind = ProviderKind::OpenAI;
    assert_eq!(Launch::of(&profile), None);
    profile.kind = ProviderKind::Compatible;
    profile.server.command = "  ".to_owned();
    assert_eq!(Launch::of(&profile), None);
}

#[test]
fn ホームの印と空白を含むパスを_そのまま入れても動く形にする() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("my llm");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("start.sh"), "").unwrap();
    let at = home.path().display();
    let line = |command: &str| command_line(command, Some(home.path()));
    assert_eq!(
        line(" ~/my llm/start.sh "),
        format!("'{at}/my llm/start.sh'")
    );
    assert_eq!(
        line(&format!("{at}/my llm/start.sh")),
        format!("'{at}/my llm/start.sh'")
    );
    assert_eq!(
        line("\"~/my llm/start.sh\" --port 1"),
        format!("\"{at}/my llm/start.sh\" --port 1")
    );
    // ファイルでない物は、利用者の書いたとおりシェルに渡す。
    assert_eq!(
        line("~/bin/serve --port 1 | cat"),
        "~/bin/serve --port 1 | cat"
    );
}

#[test]
fn 出力は終わりの数行だけを_色とキーを外して出す() {
    let mut log = String::new();
    for n in 0..30 {
        log.push_str(&format!("line {n}\n"));
    }
    log.push_str("\u{1b}[31mkey is my-own-key\u{1b}[0m\nAuthorization: Bearer abcdefghijkl\n");
    let tail = tail(log.as_bytes(), Some("my-own-key"));
    assert_eq!(tail.lines().count(), TAIL_LINES);
    assert!(tail.contains("line 29") && !tail.contains("line 20"));
    assert!(tail.contains("key is [redacted]"), "{tail}");
    assert!(!tail.contains("my-own-key") && !tail.contains("abcdefghijkl"));
    assert!(!tail.contains('\u{1b}'));
}

#[test]
fn 同じ_mac_を指す書き方は同じ接続先にする() {
    let same = address_of("http://127.0.0.1:8000/v1");
    assert_eq!(address_of("http://localhost:8000/v1"), same);
    assert_eq!(address_of("http://[::1]:8000"), same);
    assert_ne!(address_of("http://127.0.0.1:8001/v1"), same);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 同時に来た依頼でも起動は_1_つで_使い終わったら止まり_次の依頼でまた起動する() {
    let fake = Fake::new();
    let (tx, rx) = crate::wake::channel();
    let idle = Some(Duration::from_millis(50));
    let (first, second, ()) = tokio::join!(fake.serve(idle, &tx), fake.serve(idle, &tx), async {
        until(|| !fake.starts().is_empty()).await;
        fake.open_gate();
    });
    let (first, second) = (first.unwrap(), second.unwrap());
    assert!(first.ours.is_some() && second.ours.is_some() && first.waited);
    assert_eq!(fake.starts().len(), 1);
    assert_eq!(
        rows(&rx),
        [
            "server_starting",
            "server_starting",
            "server_ready",
            "server_ready"
        ]
    );
    // 動いていれば、行を出さずにそのまま使う。
    let third = fake.serve(idle, &tx).await.unwrap();
    assert!(third.ours.is_some() && !third.waited && rows(&rx).is_empty());
    // 1 つでも使っている間は、予約をしない。
    drop((first, second));
    assert!(servers()[&fake.address()].timer.is_none());
    let pid = fake.starts()[0];
    assert!(running(pid));
    drop(third);
    fake.stopped().await;
    assert!(!running(pid));
    assert!(!servers().contains_key(&fake.address()));
    // 次の依頼でまた起動する。
    let again = fake.serve(None, &tx).await.unwrap();
    assert_eq!(fake.starts().len(), 2);
    // 「止めない」なら予約をしない。アプリを閉じるときと、落ちたあとのために、見張りに入っている。
    drop(again);
    let entry_has_timer = servers()[&fake.address()].timer.is_some();
    assert!(!entry_has_timer);
    fake.set(&[]);
    fake.stopped().await;
    assert!(!running(fake.starts()[1]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 人が起動した物はそのまま使い_止めない() {
    let fake = Fake::open();
    let mut human = fake.run(std::process::id());
    fake.accepting().await;
    let (tx, rx) = crate::wake::channel();
    let lease = fake.serve(Some(Duration::ZERO), &tx).await.unwrap();
    assert!(lease.ours.is_none() && !lease.waited);
    drop(lease);
    fake.set(&[]);
    assert!(watch_running(&fake.address()).is_none());
    assert!(human.try_wait().unwrap().is_none());
    assert_eq!(fake.starts().len(), 1);
    assert!(rows(&rx).is_empty());
    human.kill().await.unwrap();
}

/// 途中で打ち切ったテストの偽のサーバーが、動いたまま残らないようにする。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 偽のサーバーは_テストのフォルダかプロセスが無くなれば自分で終わる() {
    async fn ended(mut server: tokio::process::Child) {
        let status = tokio::time::timeout(LIMIT, server.wait())
            .await
            .expect("偽のサーバーが残っている");
        assert!(status.unwrap().success());
    }
    // 受け付けの前に、フォルダが無くなる（テストが失敗したとき）。
    let fake = Fake::new();
    let server = fake.run(std::process::id());
    until(|| !fake.starts().is_empty()).await;
    drop(fake);
    ended(server).await;
    // 受け付けの後に、プロセスが無くなる（テストを打ち切ったとき）。
    let fake = Fake::open();
    // このテスト自身が打ち切られても、標準入力が閉じるので終わる。
    let mut owner = tokio::process::Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let server = fake.run(owner.id().unwrap());
    fake.accepting().await;
    owner.kill().await.unwrap();
    ended(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 途中で終わったら待たずに_わけと出力を返す() {
    let fake = Fake::new();
    let (tx, rx) = crate::wake::channel();
    let launch = Launch::test("echo loading; echo 'model not found' >&2; exit 7", None);
    let error = tokio::time::timeout(LIMIT, serve(&launch, &fake.url(), None, &tx))
        .await
        .expect("終わったことに気づかない")
        .err()
        .unwrap();
    let text = error.to_string();
    assert!(
        text.contains('7') && text.contains("model not found"),
        "{text}"
    );
    // 中身に関わらない失敗として返す（依頼は控えに残り、次の依頼で渡る）。
    assert_eq!(super::super::cause_of(&error), Cause::Elsewhere);
    assert_eq!(rows(&rx), ["server_starting", "server_failed"]);
    assert!(!servers().contains_key(&fake.address()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 待つのをやめたら起動もやめ_ほかに待つ人がいれば続ける() {
    let fake = Fake::new();
    let (tx, rx) = crate::wake::channel();
    {
        let waiting = fake.serve(None, &tx);
        tokio::pin!(waiting);
        tokio::select! {
            _ = &mut waiting => panic!("受け付けの前に終わった"),
            () = until(|| !fake.starts().is_empty()) => {}
        }
        {
            let other = fake.serve(None, &tx);
            tokio::pin!(other);
            tokio::select! {
                _ = &mut other => panic!("受け付けの前に終わった"),
                () = until(|| servers()[&fake.address()].users == 2) => {}
            }
        }
        assert!(watch_running(&fake.address()).is_some_and(|(_, stopping)| !stopping));
    }
    fake.stopped().await;
    assert!(!running(fake.starts()[0]));
    assert_eq!(
        rows(&rx),
        [
            "server_starting",
            "server_starting",
            "server_wait_stopped",
            "server_wait_stopped"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 待つ間に接続の設定が変わったら待つのをやめ_使っている間なら終わってから止める() {
    let fake = Fake::new();
    let (tx, _rx) = crate::wake::channel();
    let gone = crate::locale::text("server_failed_changed");
    let (result, ()) = tokio::join!(fake.serve(None, &tx), async {
        until(|| !fake.starts().is_empty()).await;
        fake.set(&[]);
    });
    assert_eq!(result.err().unwrap().to_string(), gone);
    // 設定に無くなったコマンドは、依頼が写しを持っていても、もう動かさない。
    let starts = fake.starts().len();
    let refused = fake.serve(None, &tx).await.err().unwrap();
    assert_eq!(refused.to_string(), gone);
    assert_eq!(fake.starts().len(), starts);
    fake.open_gate();
    fake.set(&[fake.profile(10)]);
    let lease = fake.serve(None, &tx).await.unwrap();
    // 使っている間に消えたら、使い終わったところで止める。
    fake.set(&[]);
    assert!(watch_running(&fake.address()).is_some_and(|(_, stopping)| !stopping));
    drop(lease);
    fake.stopped().await;
    assert!(!running(*fake.starts().last().unwrap()));
}

/// 作業中の依頼は、始めたときの接続の写し（ここでは「止めない」）を持ったまま、モデルに頼むたびに札を取り直す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 止めるまでの時間は_作業中に変えても_依頼の写しで戻らない() {
    let minutes = |minutes: u64| Some(Some(Duration::from_secs(minutes * 60)));
    let fake = Fake::open();
    let (tx, _rx) = crate::wake::channel();
    fake.set(&[fake.profile(0)]);
    let run = fake.serve(None, &tx).await.unwrap();
    assert_eq!(fake.idle(), Some(None));
    // 作業中に変える。写しで札を取り直しても、新しい値のまま。
    fake.set(&[fake.profile(10)]);
    let step = fake.serve(None, &tx).await.unwrap();
    assert_eq!(fake.idle(), minutes(10));
    drop(step);
    assert!(!fake.booked());
    drop(run);
    assert!(fake.booked());
    // 使っていない間に変える。「止めない」なら予約を外し、戻せばまた予約する。
    fake.set(&[fake.profile(0)]);
    assert!(!fake.booked());
    fake.set(&[fake.profile(120)]);
    assert!(fake.booked());
    fake.set(&[fake.profile(5)]);
    assert_eq!(fake.idle(), minutes(5));
    // 同じサーバーを使う接続がいくつもあれば、今の設定どうしの長い方。
    fake.set(&[fake.profile(5), fake.profile(30)]);
    assert_eq!(fake.idle(), minutes(30));
    // 接続を消す。使っていないので、すぐ止まる。
    fake.set(&[]);
    fake.stopped().await;
    assert_eq!(fake.starts().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 受け付けのあとに落ちたら_わけと出力を依頼の失敗に添え_次の依頼で起動し直す() {
    use super::super::{Connection, judge_once};
    let fake = Fake::open();
    fake.mark("crash");
    let connection = Connection::of(&fake.profile(10), None);
    let ask = || async {
        tokio::time::timeout(LIMIT, judge_once(&connection, "fake", "S", "U"))
            .await
            .unwrap()
    };
    let Err(crate::judge::OneShotError::Failed(error)) = ask().await else {
        panic!("落ちたのに失敗しない");
    };
    let text = error.to_string();
    assert!(
        text.contains("ran out of memory")
            && text.contains(&crate::locale::text("server_crashed").replace("{code}", "9")),
        "{text}"
    );
    assert!(!text.contains("abcdefghijkl"), "{text}");
    std::fs::remove_file(fake.path("crash")).unwrap();
    assert_eq!(ask().await.unwrap(), "hello");
    assert_eq!(fake.starts().len(), 2);
    fake.set(&[]);
    fake.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 上限まで受け付けが始まらなければ_止めて失敗にする() {
    let fake = Fake::new();
    let (tx, rx) = crate::wake::channel();
    let mut launch = Launch::test(&fake.command(), None);
    launch.limits.start = Duration::from_millis(50);
    // 偽のサーバーが起動を記録する前に停止すると、残ったプロセスが無いことを確かめられない。記録が残るまで、上限を
    // 延ばしてやり直す。
    while fake.starts().is_empty() {
        launch.limits.start *= 2;
        assert!(launch.limits.start < LIMIT, "偽のサーバーが起動しない");
        let error = tokio::time::timeout(LIMIT, serve(&launch, &fake.url(), None, &tx))
            .await
            .expect("上限で終わらない")
            .err()
            .unwrap();
        let text = crate::locale::text("server_failed_timeout").replace("{minutes}", "0");
        assert!(error.to_string().starts_with(&text), "{error}");
        assert_eq!(rows(&rx), ["server_starting", "server_failed"]);
        assert!(watch_running(&fake.address()).is_none());
    }
    for pid in fake.starts() {
        assert!(!running(pid));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 止めている最中に来た依頼は_止まるのを待ってから起動し直す() {
    let fake = Fake::open();
    fake.mark("linger");
    let (tx, _rx) = crate::wake::channel();
    let mut launch = Launch::test(&fake.command(), Some(Duration::ZERO));
    // 片付けを待つ間に強く止めない。
    launch.limits.stop = LIMIT;
    let url = fake.url();
    drop(serve(&launch, &url, None, &tx).await.unwrap());
    until(|| fake.path("stopping").exists()).await;
    // 前の物はまだつながるが、止まる寸前なので使わない。
    assert!(reachable(&fake.url()).await);
    let old = fake.starts()[0];
    let (next, ()) = tokio::join!(
        async {
            tokio::time::timeout(LIMIT, serve(&launch, &url, None, &tx))
                .await
                .unwrap()
        },
        async {
            until(|| servers()[&fake.address()].users == 1).await;
            assert_eq!(fake.starts().len(), 1);
            std::fs::remove_file(fake.path("linger")).unwrap();
            fake.mark("leave");
        }
    );
    let next = next.unwrap().unwrap();
    assert!(next.ours.is_some());
    assert!(!running(old));
    assert_eq!(fake.starts().len(), 2);
    drop(next);
    fake.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 起動コマンドの無い接続の依頼も_アプリが起動したサーバーに向かうなら数える() {
    use super::super::Connection;
    let fake = Fake::open();
    let (tx, _rx) = crate::wake::channel();
    let mut plain = fake.profile(10);
    plain.server = ServerSettings::default();
    let plain = Connection::of(&plain, None);
    // 動いていなければ、数えも起動もしない。
    assert!(super::super::serve(&plain, &tx).await.unwrap().is_none());
    assert!(fake.starts().is_empty());
    let first = fake.serve(Some(Duration::ZERO), &tx).await.unwrap();
    let other = super::super::serve(&plain, &tx).await.unwrap().unwrap();
    drop(first);
    // まだ使っているので、止める予約をしない。
    assert!(!fake.booked());
    assert!(watch_running(&fake.address()).is_some_and(|(_, stopping)| !stopping));
    drop(other);
    fake.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 頭のプロセスは_次の起動で照らせる形で残る() {
    let fake = Fake::open();
    // 自分を置き換える（exec）起動スクリプトでも、頭は変わらない。
    std::fs::write(fake.path("start.sh"), format!("exec {}\n", fake.command())).unwrap();
    let launch = Launch::test(
        &format!("exec /bin/sh '{}'", fake.path("start.sh").display()),
        None,
    );
    let (tx, _rx) = crate::wake::channel();
    let lease = tokio::time::timeout(LIMIT, serve(&launch, &fake.url(), None, &tx))
        .await
        .unwrap()
        .unwrap();
    let pid = fake.starts()[0];
    // SAFETY: getpgid は番号を読むだけ。
    let head = unsafe { libc::getpgid(pid) };
    assert_ne!(head, pid);
    assert!(crate::tools::watched(head));
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &head.to_string()])
        .output()
        .unwrap();
    let command = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(command.starts_with(&format!("{HEAD_SHELL} ")), "{command}");
    fake.set(&[]);
    drop(lease);
    fake.stopped().await;
    assert!(!running(pid));
    assert!(!crate::tools::watched(head));
}

/// 判定役の依頼（1 回きり）も、画面のモデルの一覧の読み直しも、同じ道で起動する。一覧を見るだけでは起動しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 裏の依頼と人が押した読み直しでは起動し_見るだけでは起動しない() {
    use super::super::{Connection, Listed, judge_once, list_models_for_screen};
    let fake = Fake::open();
    let connection = Connection::of(&fake.profile(10), None);
    assert_eq!(
        list_models_for_screen(&connection, false).await.unwrap(),
        Listed::Asleep
    );
    assert!(fake.starts().is_empty());
    let answer = tokio::time::timeout(LIMIT, judge_once(&connection, "fake", "S", "U"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer, "hello");
    assert_eq!(fake.starts().len(), 1);
    // 使い終わったので、止める予約が 1 つ入っている。
    assert!(servers()[&fake.address()].timer.is_some());
    fake.set(&[]);
    fake.stopped().await;
    fake.set(&[fake.profile(10)]);
    let listed = tokio::time::timeout(LIMIT, list_models_for_screen(&connection, true))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(listed, Listed::Models(vec!["fake".to_owned()]));
    assert_eq!(fake.starts().len(), 2);
    fake.set(&[]);
    fake.stopped().await;
}

/// 本物のサーバーで、起動 → 受け付け → 短い返事 → 止まる、を確かめる（手で流す。環境変数でコマンド・URL・モデルを渡す）。
/// もう動いている物があれば、触らずに終える。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn 本物のサーバーで起動から止まるまでを確かめる() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} が要ります"));
    let url = var("LOCAL_SERVER_URL");
    if reachable(&url).await {
        println!("もう動いているので、触らずに終えます");
        return;
    }
    let launch = Launch::test(&var("LOCAL_SERVER_COMMAND"), Some(Duration::from_secs(1)));
    let (tx, rx) = crate::wake::channel();
    let started = std::time::Instant::now();
    let lease = serve(&launch, &url, None, &tx).await.unwrap().unwrap();
    println!("受け付けまで {:?}: {:?}", started.elapsed(), rows(&rx));
    assert!(lease.ours.is_some());
    let answer = super::super::openai_compat::stream(
        (&url, None),
        (&var("LOCAL_SERVER_MODEL"), None),
        "Answer in one word.",
        &[crate::runtime::Message::User("Say hello.".to_owned())],
        &Default::default(),
        &[],
        (&tx, &Default::default()),
    )
    .await
    .unwrap();
    println!("返事: {:?} ({:?})", answer.text, started.elapsed());
    assert!(!answer.text.is_empty());
    drop(lease);
    let address = address_of(&url).unwrap();
    until(|| watch_running(&address).is_none()).await;
    println!("止まった: {:?}", started.elapsed());
    assert!(!reachable(&url).await);
}

/// 判定役のサーバーの起動を待つ間も、判定を待つエージェントの会話に、ほかの依頼と同じ行を出す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn 判定役が起動を待つ間も_待っているエージェントの会話に行を出す() {
    use super::super::Connection;
    use crate::{judge, permission::PermissionDetail};
    let fake = Fake::new();
    let (tx, rx) = crate::wake::channel();
    let connection = Connection::of(&fake.profile(10), None);
    let seat = judge::JudgeSeat::provider(connection, "fake".to_owned());
    let detail = PermissionDetail::Delegate {
        provider: ProviderKind::Compatible,
        model: "m".to_owned(),
        task: "t".to_owned(),
    };
    let material = judge::Material {
        task_from: judge::TaskSource::User,
        user_words: &Default::default(),
        task: "t",
        folder: "f",
        detail: &detail,
        risk: crate::delegation::Risk::OutsideWorktree,
        origin: &judge::Origin::Agent,
    };
    // 待つ間に止めたら、待つのをやめた行にする。
    tokio::select! {
        _ = judge::judge(&seat, &material, &tx) => panic!("受け付けの前に終わった"),
        () = until(|| !fake.starts().is_empty()) => {}
    }
    assert_eq!(rows(&rx), ["server_starting", "server_wait_stopped"]);
    fake.stopped().await;
    fake.open_gate();
    let answer = tokio::time::timeout(LIMIT, judge::judge(&seat, &material, &tx))
        .await
        .unwrap();
    // 偽物の答えは判定の形でないが、依頼は届いている。
    assert_eq!(
        answer,
        Err(judge::JudgeNote::Failed(judge::JudgeFailure::Malformed))
    );
    assert_eq!(rows(&rx), ["server_starting", "server_ready"]);
    fake.set(&[]);
    fake.stopped().await;
}
