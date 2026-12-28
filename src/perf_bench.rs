//! 重さの測り。ふだんのテストを重くしないよう `#[ignore]` に
//! してあります。描き直しの間隔は `perf_bench_idle`（確認待ちは `PERF_WAITING` でエージェントの番号を選ぶ）と
//! `perf_bench_idle_usage`（左下に利用枠の行があるとき）で測ります。
//!
//! 画面を出さずに（kittest）、大きなデータを置いて、1 フレームの時間と、何もしていないときに描く回数を測ります。
//! `cargo test --release perf_bench -- --ignored --nocapture --test-threads=1` で流します。
//! 本物のキーチェーン・利用者のシェル・ネットワーク・CLI・LLM には触れません
//! （OpenAI 互換の、つながらない接続で作り、依頼は送りません）。

use super::*;
use egui_kittest::Harness;
use std::time::Instant;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "# bench\n").unwrap();
    dir
}

fn bench_app(dir: &std::path::Path) -> TanacodeApp {
    let settings = Settings {
        provider: Some("compatible".to_owned()),
        connections: vec![ConnectionProfile {
            id: "compatible".to_owned(),
            name: "Example".to_owned(),
            kind: ProviderKind::Compatible,
            base_url: "https://example.invalid/v1".to_owned(),
            claude_dir: String::new(),
            color: crate::settings::ProfileColor::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        }],
        model: Some("example-model".to_owned()),
        workspace: Some(dir.to_path_buf()),
        ..Settings::default()
    };
    TanacodeApp::with_settings(&egui::Context::default(), settings, true)
}

const BODY: &str = "README の誤字を直しました。**変更点**は次のとおりです。\n\n\
- `src/main.rs` の起動の順番を入れ替えた\n- 設定の読み込みを裏の糸に移した\n\n\
```rust\nfn main() { println!(\"hello\"); }\n```\n\n確認をお願いします。";

/// `channels` 個のチャンネル（それぞれマスター + 1 人 = エージェント 2 人）に、合わせて `posts` 件の投稿を置きます。
/// 3 件に 1 件はスレッドの返信、10 件に 1 件は人へのメンションにします。どれも未読です。
fn filled(dir: &std::path::Path, channels: usize, posts: usize) -> TanacodeApp {
    let mut app = bench_app(dir);
    for c in 0..channels {
        let draft = ChannelDraft {
            name: format!("ch-{c}"),
            workspace: Some(dir.to_path_buf()),
            ..ChannelDraft::default()
        };
        let index = app.create_channel_with(&draft).unwrap();
        app.add_member(index, None, None);
    }
    let per = posts / channels.max(1);
    for channel in app.core.channels.iter_mut() {
        let master = channel.master.clone();
        let mut root = String::new();
        for n in 0..per {
            let id = format!("{}-{n}", channel.id);
            let parent = (n % 3 == 2 && !root.is_empty()).then(|| root.clone());
            if parent.is_none() {
                root = id.clone();
            }
            channel.posts.push(crate::channel::Post {
                id,
                author: if n % 2 == 0 {
                    Member::User
                } else {
                    Member::Agent(master.clone())
                },
                text: format!("{n}: {BODY}"),
                created_at: 1_700_000_000 + n as u64,
                parent,
                mentions: if n % 10 == 1 {
                    vec![Member::User]
                } else {
                    Vec::new()
                },
                quiet: Vec::new(),
                reactions: Vec::new(),
                edited_at: None,
                deleted_at: None,
                images: Vec::new(),
                files: Vec::new(),
                card: None,
                quote: None,
            });
        }
    }
    app
}

fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        // 本物の窓と同じ 1 フレーム（届いた物の受け取り・描く・次に描く時刻の頼み）。
        .build_ui_state(|ui, app: &mut TanacodeApp| app.frame(ui), app)
}

/// 最後のフレームが頼んだ、次に描くまでの時間（ミリ秒）。
fn repaint_delay_ms(harness: &Harness<'static, TanacodeApp>) -> f64 {
    harness.output().viewport_output[&egui::ViewportId::ROOT]
        .repaint_delay
        .as_secs_f64()
        * 1000.0
}

/// 何フレームか回して、1 フレームの時間（ミリ秒）の中央値と最大を返します（最初の 3 フレームは慣らしとして除く）。
fn frame_ms(harness: &mut Harness<'static, TanacodeApp>, frames: usize) -> (f64, f64) {
    for _ in 0..3 {
        harness.step();
    }
    let mut times: Vec<f64> = (0..frames)
        .map(|_| {
            let start = Instant::now();
            harness.step();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (times[times.len() / 2], *times.last().unwrap())
}

#[derive(Clone, Copy, Debug)]
enum Screen {
    Channel,
    Inbox,
    Agent,
}

/// スレッドの一覧（`threads_view`）。1 つのチャンネルに投稿 `PERF_POSTS` 件（既定 100000。3 件に 1 件は返信なので、
/// スレッドはその 3 分の 1）を置き、開く最初のフレーム・何も変わらないフレーム・新しい返信が届いたフレーム・
/// 遠くへ送ったフレームを測ります。全部を手元に持つ形と、窓を末尾の 400 件まで縮めた形（DB から引く）の両方です。
#[test]
#[ignore = "測り（cargo test --release perf_bench_threads -- --ignored --nocapture）"]
fn perf_bench_threads() {
    let posts: usize = std::env::var("PERF_POSTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    for windowed in [false, true] {
        let dir = workspace();
        let data = tempfile::tempdir().unwrap();
        let mut app = filled(dir.path(), 1, posts);
        // `filled` は始めからあるチャンネルにも同じ数を置くので、1 つ目だけに残す。
        for channel in app.core.channels.iter_mut().skip(1) {
            channel.posts.clear();
        }
        if windowed {
            let path = data.path().join("tanacode.db");
            app.core.db = Some(Db::open(&path).unwrap());
            app.save_channel(0);
            app.core.channels[0].archive =
                channel::PostArchive::new(Db::open_reader(&path).unwrap());
            let chunk = crate::channel_summary::SUMMARY_CHUNK;
            let first = (posts - 400) / chunk * chunk;
            let chunks = app.core.channels[0].posts.items()[..first]
                .chunks(chunk)
                .enumerate()
                .map(|(index, posts)| {
                    crate::channel_summary::ChunkCounts::scan(index * chunk, posts)
                })
                .collect();
            app.core.channels[0].shrink(first, chunks);
        }
        let step = |harness: &mut Harness<'static, TanacodeApp>| {
            let start = Instant::now();
            harness.step();
            start.elapsed().as_secs_f64() * 1000.0
        };
        app.select_channel(0);
        let mut harness = harness(app);
        let (channel, _) = frame_ms(&mut harness, 10);
        harness.state_mut().select_threads();
        let open = step(&mut harness);
        let (median, max) = frame_ms(&mut harness, 20);
        let threads = harness.state().thread_list.rows().len();
        let reply = {
            let app = harness.state_mut();
            let root = app.core.channels[0]
                .posts
                .iter()
                .rev()
                .find(|post| post.parent.is_none());
            let root = root.unwrap().id.clone();
            app.core.channels[0].post(
                Member::User,
                "新しい返信".to_owned(),
                Some(root),
                Vec::new(),
            );
            step(&mut harness)
        };
        // 窓の中の返信を 1 つ消したフレーム（数え直しも入る）と、そのうち並びの差し替えだけの時間。
        let delete = |app: &mut TanacodeApp| {
            let posts = &mut app.core.channels[0].posts;
            let id = posts
                .iter()
                .rev()
                .find(|post| post.parent.is_some() && !post.deleted())
                .map(|post| post.id.clone());
            posts.update(
                |post| Some(&post.id) == id.as_ref(),
                |post| {
                    post.deleted_at = Some(1_800_000_000);
                    true
                },
            );
        };
        delete(harness.state_mut());
        let removed = step(&mut harness);
        delete(harness.state_mut());
        harness.state().core.channels[0].counts();
        let start = Instant::now();
        let app = harness.state_mut();
        app.thread_list.refresh(&app.core.channels);
        let splice = start.elapsed().as_secs_f64() * 1000.0;
        // 既読のスタンプが 20 回続けて付いたフレーム（アプリの付け方と同じ道。窓の中と、窓より前）。並びは変わらない。
        let agent = harness
            .state()
            .core
            .agent_index(&harness.state().core.channels[0].master);
        let stamp = |harness: &mut Harness<'static, TanacodeApp>, from: usize| {
            let mut frames = Vec::new();
            for n in 0..20 {
                let app = harness.state_mut();
                let id = format!("{}-{}", app.core.channels[0].id, from + n * 6);
                let read = runtime::PostsRead {
                    channel: app.core.channels[0].id.clone(),
                    posts: [id].into_iter().collect(),
                };
                app.mark_posts_read(agent.unwrap(), &read);
                app.core.channels[0].counts();
                let start = Instant::now();
                app.thread_list.refresh(&app.core.channels);
                frames.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            frames.iter().copied().fold(0.0, f64::max)
        };
        let seen_near = stamp(&mut harness, (posts - 200) / 6 * 6);
        let seen_far = stamp(&mut harness, 600);
        // 一覧の上で大きく送る（送った先の行の投稿を、まとめて引く）。
        harness.hover_at(egui::pos2(500.0, 500.0));
        harness.step();
        let mut jumps = Vec::new();
        for _ in 0..10 {
            harness.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -20_000.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
                source: egui::MouseWheelSource::Wheel,
            });
            jumps.push(step(&mut harness));
        }
        let jump = jumps.iter().copied().fold(0.0, f64::max);
        println!(
            "PERFTHREADS posts={posts} windowed={windowed} threads={threads} channel_frame={channel:.2}ms open={open:.2}ms frame_median={median:.2}ms frame_max={max:.2}ms new_reply={reply:.2}ms delete={removed:.2}ms splice={splice:.3}ms seen_near={seen_near:.3}ms seen_far={seen_far:.3}ms scroll_max={jump:.2}ms reads={}",
            harness.state().core.channels[0].archive.reads()
        );
    }
}

fn measure(channels: usize, posts: usize, screen: Screen) {
    let dir = workspace();
    let start = Instant::now();
    let mut app = filled(dir.path(), channels, posts);
    let fill = start.elapsed().as_secs_f64() * 1000.0;
    match screen {
        Screen::Channel => app.select_channel(0),
        Screen::Inbox => app.select_inbox(),
        Screen::Agent => app.select_agent(0),
    }
    let mut harness = harness(app);
    let (median, max) = frame_ms(&mut harness, 20);
    // 何もしていないときに 1 秒あたり描く回数と、それに使う時間（1 コアのうちの割合）。
    let delay = repaint_delay_ms(&harness);
    let per_sec = 1000.0 / delay.max(1000.0 / 60.0);
    println!(
        "PERF screen={screen:?} channels={channels} agents={} posts={posts} fill={fill:.0}ms frame_median={median:.2}ms frame_max={max:.2}ms idle_delay={delay:.0}ms idle_frames_per_sec={per_sec:.1} idle_cpu={:.2}%",
        harness.state().core.agents.len(),
        median * per_sec / 10.0
    );
}

#[test]
#[ignore = "測り（cargo test --release perf_bench -- --ignored --nocapture）"]
fn perf_bench_frames() {
    for (channels, posts) in [(1, 0), (5, 1_000), (50, 1_000), (50, 10_000), (50, 30_000)] {
        for screen in [Screen::Channel, Screen::Inbox, Screen::Agent] {
            measure(channels, posts, screen);
        }
    }
}

/// 選んでいるエージェントの会話に、`turns` 往復（依頼と、出力が `chars` 字のツール）を置きます。
fn fill_turns(app: &mut TanacodeApp, turns: usize, chars: usize) {
    for n in 0..turns {
        let agent = app.agent_mut();
        agent.items.push(ChatItem::User(format!("{n} を調べて")));
        agent.items.push(ChatItem::Tools(vec![ToolRow {
            id: format!("t{n}"),
            name: "read_workspace_file".to_owned(),
            kind: ToolKind::Read,
            summary: "README.md".to_owned(),
            state: ToolState::Done,
            output: Arc::from("x".repeat(chars)),
            patch: None,
            file: None,
            arguments: Default::default(),
            started_at: None,
            finished_at: None,
            judged: Vec::new(),
        }]));
    }
}

/// 長い 1 対 1 の会話（ツールを `turns` 回使い、出力は `chars` 文字ずつ）を開いたときの 1 フレーム。
#[test]
#[ignore = "測り（cargo test --release perf_bench_conversation -- --ignored --nocapture）"]
fn perf_bench_conversation() {
    for (turns, chars) in [(20, 6_000), (1_000, 6_000), (3_000, 6_000), (3_000, 60)] {
        let dir = workspace();
        let mut app = bench_app(dir.path());
        app.select_agent(0);
        fill_turns(&mut app, turns, chars);
        let mut harness = harness(app);
        // 行の高さを測り終えるまで回す。
        for _ in 0..turns / 100 {
            harness.step();
        }
        let (median, max) = frame_ms(&mut harness, 20);
        println!(
            "PERFCONV turns={turns} chars={chars} frame_median={median:.2}ms frame_max={max:.2}ms"
        );
    }
}

/// 出力中の会話。1 フレームごとに応答の続きが届く形で、届いた物の反映と描画を合わせた時間を測ります。
/// `shown` は中央に出しているか（偽なら、チャンネルを見ていて会話は描かない）。
#[test]
#[ignore = "測り（cargo test --release perf_bench_streaming -- --ignored --nocapture）"]
fn perf_bench_streaming() {
    for turns in [20, 1_000, 3_000] {
        for shown in [true, false] {
            let dir = workspace();
            let mut app = bench_app(dir.path());
            app.select_agent(0);
            fill_turns(&mut app, turns, 60);
            if !shown {
                app.select_channel(0);
            }
            app.agent_mut().busy = true;
            let tx = app.agent().tx.clone();
            let mut harness = harness(app);
            for _ in 0..turns / 100 + 3 {
                harness.step();
            }
            let mut times: Vec<f64> = (0..200)
                .map(|n| {
                    let text = format!("{n} つ目の続きです。`src/main.rs` を直しました。\n\n");
                    tx.send(UiEvent::Delta(text)).unwrap();
                    let start = Instant::now();
                    harness.step();
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "PERFSTREAM turns={turns} shown={shown} frame_median={:.2}ms frame_p95={:.2}ms frame_max={:.2}ms",
                times[100], times[190], times[199]
            );
        }
    }
    for calls in [20, 500] {
        streaming_tool_group(calls);
    }
}

/// 呼び出しが `calls` 回続いたツールのまとまり（会話では 1 行）の、最後の 1 つに進み具合が続けて届くときの 1 フレーム。
fn streaming_tool_group(calls: usize) {
    let dir = workspace();
    let mut app = bench_app(dir.path());
    app.select_agent(0);
    app.agent_mut().busy = true;
    let tx = app.agent().tx.clone();
    let mut harness = harness(app);
    let started = |n: usize| UiEvent::ToolStarted {
        id: format!("t{n}"),
        name: "run_command".to_owned(),
        kind: ToolKind::Execute,
        summary: format!("cargo test --bin tanacode-ex -- {n}"),
        file: None,
        arguments: Default::default(),
    };
    for n in 0..calls {
        tx.send(started(n)).unwrap();
        if n + 1 < calls {
            tx.send(UiEvent::ToolFinished {
                id: format!("t{n}"),
                output: "ok".repeat(50),
                is_error: false,
                patch: None,
            })
            .unwrap();
        }
    }
    for _ in 0..10 {
        harness.step();
    }
    assert_eq!(harness.state().agent().items.len(), 1);
    let from = instructions();
    let mut times: Vec<f64> = (0..200)
        .map(|n| {
            let id = format!("t{}", calls - 1);
            let text = format!("{n} 行目\n");
            tx.send(UiEvent::ToolProgress { id, text }).unwrap();
            let start = Instant::now();
            harness.step();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    let count = (instructions() - from) / 200;
    times.sort_by(f64::total_cmp);
    println!(
        "PERFSTREAM case=tools{calls} frame_median={:.2}ms frame_p95={:.2}ms instructions={count}",
        times[100], times[190]
    );
}

/// 8 人が別々のスレッドの依頼で作業し、それぞれに途中で届けられる返信 3 件と 1 対 1 の依頼 2 件が待っている様子にします。
fn queue_requests(app: &mut TanacodeApp) {
    use crate::{steer, store::DeliveryReason};
    for at in 2..10 {
        let id = app.core.agents[at].channel.clone();
        let channel = app.core.channels.iter().find(|channel| channel.id == id);
        let posts: Vec<String> = (channel.unwrap().posts.iter())
            .filter(|post| post.parent.is_none())
            .take(1)
            .map(|post| post.id.clone())
            .collect();
        let root = posts[0].clone();
        let agent = &mut app.core.agents[at];
        agent.busy = true;
        agent.run_started = Some(0.0);
        agent.steer_on = Some((
            "compatible".to_owned(),
            ProviderKind::Compatible,
            "example-model".to_owned(),
        ));
        agent.steer_place = Some(steer::Place::Thread {
            channel: id.clone(),
            root: root.clone(),
        });
        for n in 0..5 {
            let mut delivery = steer::tests::typed(BODY);
            if n < 3 {
                delivery.channel.clone_from(&id);
                delivery.post.clone_from(&root);
                delivery.read_posts = vec![root.clone()];
                delivery.reason = DeliveryReason::Mention;
            }
            agent.inbox.push_back(delivery);
        }
        assert!(app.core.steer_pick(at).is_some());
    }
}

/// 描かずに進める処理（`TanacodeApp::advance`。届いた物の反映から、会話の解放、既読、予約まで）の 1 回の時間。
/// エージェント 101 人、投稿 1 万件で、何も無いとき、出力中、順番待ちがあるとき、スマホの接続中（毎回、一覧と開いた 2 か所を公開する）を測ります。
/// 最後の場合では、公開する内容を作る時間（`remote_snapshot`。用意は含まない）も測ります。
#[test]
#[ignore = "測り（cargo test --release perf_bench_step -- --ignored --nocapture）"]
fn perf_bench_step() {
    use crate::remote_app::PhonePlace;
    for case in ["idle", "streaming", "queued", "phone"] {
        let dir = workspace();
        let mut app = filled(dir.path(), 50, 10_000);
        app.select_agent(1);
        fill_turns(&mut app, 200, 60);
        if case == "phone" {
            let link = app.core.remote_app.link();
            link.clients
                .fetch_add(2, std::sync::atomic::Ordering::Relaxed);
            let channel = PhonePlace::Channel(app.core.channels[0].id.clone()).key();
            for (id, place) in [app.agent().key.clone(), channel].into_iter().enumerate() {
                link.viewing
                    .update(id as u64, |seen| seen.agent = Some(place));
            }
        }
        if case == "queued" {
            queue_requests(&mut app);
        }
        let tx = app.agent().tx.clone();
        app.agent_mut().busy = case == "streaming";
        let ctx = egui::Context::default();
        let mut from = 0;
        let mut times: Vec<f64> = (0..1_050)
            .map(|n| {
                if case == "streaming" {
                    let text = format!("{n} つ目の続きです。");
                    tx.send(UiEvent::Delta(text)).unwrap();
                }
                if case == "phone" {
                    app.core.phone.published = f64::NEG_INFINITY;
                }
                if n == 50 {
                    from = instructions();
                }
                let start = Instant::now();
                app.advance(&ctx);
                start.elapsed().as_secs_f64() * 1000.0
            })
            .skip(50)
            .collect();
        let count = (instructions() - from) / 1_000;
        println!("PERFCOUNT case={case} instructions={count}");
        times.sort_by(f64::total_cmp);
        println!(
            "PERFSTEP case={case} step_median={:.4}ms step_p95={:.4}ms step_max={:.3}ms",
            times[500], times[950], times[999]
        );
        if case == "phone" {
            let mut times: Vec<f64> = (0..1_000)
                .map(|_| {
                    let start = Instant::now();
                    std::hint::black_box(app.remote_snapshot());
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "PERFSTEP case=snapshot step_median={:.4}ms step_p95={:.4}ms step_max={:.3}ms",
                times[500], times[950], times[999]
            );
        }
    }
}

/// このプロセスがこれまでに実行した命令の数。時間より揺れないので、1 回の処理の小さな差を見るのに使います。
fn instructions() -> u64 {
    // SAFETY: 自分のプロセスの、`RUSAGE_INFO_V4` に合う大きさの領域に書かせる。
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let done =
            libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        assert_eq!(done, 0);
        info.ri_instructions
    }
}

/// この測りのプロセスの、いまの物理メモリ（MB。自分の pid を ps で読むだけ）。
fn rss_mb() -> f64 {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .unwrap_or(0.0)
        / 1024.0
}

/// 何もしていないとき・人の確認を待っているときの、次に描くまでの時間。
#[test]
#[ignore = "測り（cargo test --release perf_bench_idle -- --ignored --nocapture）"]
fn perf_bench_idle() {
    let dir = workspace();
    let mut app = filled(dir.path(), 5, 1_000);
    app.select_agent(0);
    let mut harness = harness(app);
    for _ in 0..5 {
        harness.step();
    }
    println!("PERFIDLE idle delay={:.0}ms", repaint_delay_ms(&harness));
    // 1 人が許可を待っている（左の一覧と会話に脈打つ点が出る）。既定は選んでいる 0 番（印が画面に見えている人）。
    // `PERF_WAITING` で別のエージェントにできる（一覧に出ていない人なら印が見えず、描き直しは増えない）。
    let waiting: usize = std::env::var("PERF_WAITING")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    println!(
        "PERFIDLE agents={} waiting_index={waiting} name={}",
        harness.state().core.agents.len(),
        harness.state().core.agents[waiting].name
    );
    harness.state_mut().core.agents[waiting].pending_permission =
        Some(std::sync::Arc::new(crate::core::PendingPermission {
            to_master: false,
            number: 1,
            agent: "x".to_owned(),
            description: None,
            detail: PermissionDetail::Command {
                command: "ls".to_owned(),
                timeout_secs: 60,
                background: false,
            },
            origin: None,
            card: None,
            skill_call: None,
        }));
    for _ in 0..5 {
        harness.step();
    }
    let (median, _) = frame_ms(&mut harness, 20);
    let delay = repaint_delay_ms(&harness);
    println!(
        "PERFIDLE waiting delay={delay:.0}ms frame_median={median:.2}ms frames_per_sec={:.0}",
        1000.0 / delay.max(1000.0 / 60.0)
    );
    // 窓に焦点が無いとき。
    harness
        .input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .focused = Some(false);
    for _ in 0..5 {
        harness.step();
    }
    let delay = repaint_delay_ms(&harness);
    println!(
        "PERFIDLE waiting_unfocused delay={delay:.0}ms frames_per_sec={:.0}",
        1000.0 / delay.max(1000.0 / 60.0)
    );
    // 作業中（ぐるぐる）で、焦点がある・無い。
    let root = harness
        .input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default();
    root.focused = Some(true);
    harness.state_mut().core.agents[waiting].pending_permission = None;
    harness.state_mut().core.agents[waiting].busy = true;
    for _ in 0..5 {
        harness.step();
    }
    let focused = repaint_delay_ms(&harness);
    harness
        .input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .focused = Some(false);
    for _ in 0..5 {
        harness.step();
    }
    println!(
        "PERFIDLE working focused_delay={focused:.0}ms unfocused_delay={:.0}ms",
        repaint_delay_ms(&harness)
    );
}

/// 左下に利用枠の行（サブスクの接続）があるときの、何もしていないときの次に描くまでの時間。
#[test]
#[ignore = "測り（cargo test --release perf_bench_idle_usage -- --ignored --nocapture）"]
fn perf_bench_idle_usage() {
    use crate::usage_limit::{Limit, Report, Window};
    let dir = workspace();
    let mut app = filled(dir.path(), 5, 1_000);
    let claude_dir = dir.path().join("claude-home");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let profile = ConnectionProfile {
        id: "subscription".to_owned(),
        name: "Subscription".to_owned(),
        kind: ProviderKind::Claude,
        base_url: String::new(),
        claude_dir: claude_dir.display().to_string(),
        color: crate::settings::ProfileColor::default(),
        remote_control: false,
        cli_mcp: false,
        server: Default::default(),
    };
    let key = crate::provider::usage_key(&profile).unwrap();
    app.core.settings.connections.push(profile);
    let now = store::now_secs();
    crate::usage_limit::update(
        &key,
        Report {
            limits: vec![
                Limit {
                    window: Window::FiveHour,
                    percent: 40.0,
                    resets_at: Some(now + 3 * 3600),
                },
                Limit {
                    window: Window::Week,
                    percent: 10.0,
                    resets_at: Some(now + 3 * 24 * 3600),
                },
            ],
            plan: None,
            ..Report::default()
        },
        now,
    );
    app.select_agent(0);
    let mut harness = harness(app);
    for _ in 0..5 {
        harness.step();
    }
    println!(
        "PERFIDLE usage_row idle delay={:.0}ms",
        repaint_delay_ms(&harness)
    );
}

/// 投稿の数ごとのメモリ。1 回のプロセスで 1 つの大きさだけ測る（`PERF_POSTS` で渡す。既定 10000）。
#[test]
#[ignore = "測り（PERF_POSTS=100000 cargo test --release perf_bench_memory -- --ignored --nocapture）"]
fn perf_bench_memory() {
    let posts: usize = std::env::var("PERF_POSTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let dir = workspace();
    let before = rss_mb();
    let mut app = filled(dir.path(), 50, posts);
    let after_fill = rss_mb();
    app.select_channel(0);
    let mut harness = harness(app);
    let (median, max) = frame_ms(&mut harness, 20);
    let after_frames = rss_mb();
    println!(
        "PERFMEM posts={posts} rss_before={before:.0}MB after_fill={after_fill:.0}MB after_frames={after_frames:.0}MB channel_frame_median={median:.2}ms max={max:.2}ms"
    );
}

/// スマホに出す一覧を 1 回作る費用。`ahead` は、開く前から作る物（`remote_app::LISTS_AHEAD`）の合計です。
/// 投稿 `PERF_POSTS` 件（既定 100000）を、1 つのチャンネルに置いた形と 50 のチャンネルに分けた形で、全部を手元に
/// 持つときと、読み込んだ範囲を末尾の 400 件まで縮めたときを測ります。1 回ごとに新しい返信とメンションを足し、
/// 前に作った物を使い回せない形にします。
#[test]
#[ignore = "測り（cargo test --release perf_bench_phone_lists -- --ignored --nocapture）"]
fn perf_bench_phone_lists() {
    use crate::remote_app::{LISTS, LISTS_AHEAD};
    let posts: usize = std::env::var("PERF_POSTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    for (channels, windowed) in [(1, false), (1, true), (50, false), (50, true)] {
        let dir = workspace();
        let data = tempfile::tempdir().unwrap();
        let mut app = filled(dir.path(), channels, posts);
        // `filled` は始めからあるチャンネルにも同じ数を置くので、頼んだ数だけに残す。
        for channel in app.core.channels.iter_mut().skip(channels) {
            channel.posts.clear();
        }
        for n in 0..crate::remote_app::FIRST_POSTS {
            let channel = &app.core.channels[n % channels];
            let post = channel.posts[n * 7].id.clone();
            let id = channel.id.clone();
            app.core.saved.save(&post, &id, n as u64);
        }
        if windowed {
            let path = data.path().join("tanacode.db");
            app.core.db = Some(Db::open(&path).unwrap());
            app.core.window = crate::post_window::Worker::new(Some(path.clone()));
            for index in 0..channels {
                app.save_channel(index);
                let channel = &mut app.core.channels[index];
                channel.archive = channel::PostArchive::new(Db::open_reader(&path).unwrap());
                let chunk = crate::channel_summary::SUMMARY_CHUNK;
                let first = channel.posts.len().saturating_sub(400) / chunk * chunk;
                let chunks = channel.posts.items()[..first]
                    .chunks(chunk)
                    .enumerate()
                    .map(|(index, posts)| {
                        crate::channel_summary::ChunkCounts::scan(index * chunk, posts)
                    })
                    .collect();
                channel.shrink(first, chunks);
            }
        }
        let build = |app: &mut TanacodeApp, round: usize| {
            // 数え直しは、一覧を先に作らなくても公開のたびにかかるので除く。
            app.core.phone_unread();
            let mut times = [0.0; 3];
            // 先に作る物を続けて作り、受信箱が読んだ投稿の覚えに助けられないようにする。
            let rest = LISTS
                .into_iter()
                .filter(|place| !LISTS_AHEAD.contains(place));
            for place in LISTS_AHEAD.into_iter().chain(rest) {
                let at = LISTS.iter().position(|list| *list == place).unwrap();
                let start = Instant::now();
                app.core.make_phone_list(place, round as f64);
                times[at] = start.elapsed().as_secs_f64() * 1000.0;
            }
            times
        };
        let first = build(&mut app, 0);
        // 裏の糸に頼んだ本文を受け取ったあとの形にする。
        app.finish_window_jobs();
        build(&mut app, 0);
        let mut rounds: Vec<[f64; 3]> = Vec::new();
        for round in 0..40 {
            let index = round % channels;
            let root = app.core.channels[index]
                .posts
                .iter()
                .rev()
                .find(|post| post.parent.is_none())
                .map(|post| post.id.clone());
            let from = Member::Agent(app.core.channels[index].master.clone());
            app.core.channels[index].post(from, BODY.to_owned(), root, vec![Member::User]);
            rounds.push(build(&mut app, round));
        }
        let stat = |mut times: Vec<f64>| {
            times.sort_by(f64::total_cmp);
            (times[times.len() / 2], times[times.len() - 1])
        };
        let of = |at: usize| stat(rounds.iter().map(|times| times[at]).collect());
        let ahead = |times: &[f64; 3]| -> f64 {
            LISTS
                .iter()
                .zip(times)
                .filter(|(place, _)| LISTS_AHEAD.contains(place))
                .map(|(_, time)| time)
                .sum()
        };
        let first_ahead = ahead(&first);
        let total = stat(rounds.iter().map(ahead).collect());
        println!(
            "PERFPHONELISTS posts={posts} channels={channels} windowed={windowed} ahead={total:.2?} first_ahead={first_ahead:.2} threads={:.2?} inbox={:.2?} later={:.2?} first={first:.2?} (中央値, 最大 ms)",
            of(0),
            of(1),
            of(2)
        );
    }
}
