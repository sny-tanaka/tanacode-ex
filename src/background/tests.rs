use super::*;
use crate::scheduled::State;

/// 知らせを予約の表に入れる、`/bin/sh` で動かす置き場。
fn store() -> (Background, Scheduled) {
    let background = Background::default();
    background.use_test_shell();
    let scheduled = Scheduled::memory();
    background.set_wakes(scheduled.clone());
    (background, scheduled)
}

/// 裏のコマンドの知らせ（`By::Background`）。
fn wakes(scheduled: &Scheduled, agent: &str) -> Vec<crate::scheduled::Message> {
    scheduled
        .list(Some(agent))
        .into_iter()
        .filter(|message| message.by == By::Background)
        .collect()
}

/// 予約の表に書いた知らせを型で読む（前の版の字の知らせなら落とす）。
fn news_of(message: &crate::scheduled::Message) -> News {
    match Stored::decode(&message.text) {
        Stored::News(news) => news,
        Stored::Legacy(text) => panic!("型で読めない知らせ: {text}"),
    }
}

/// 動いている monitor を足す（プロセスは起動しない）。止める頼みの受け口も返す。
fn monitor(background: &Background, agent: &str) -> (String, tokio::sync::oneshot::Receiver<()>) {
    let (id, stopped) = background.insert_for_test(
        agent,
        "tail -F log",
        None,
        JobState::Running,
        "",
        Duration::from_secs(1),
    );
    background.set_kind_for_test(&id, JobKind::Monitor);
    (id, stopped.unwrap())
}

/// 知らせを受け取って届けたことにし、モデルに渡す文を返す。
fn delivered(background: &Background, agent: &str) -> Option<String> {
    let notice = background.notice(agent, || false)?;
    let text = notice.text();
    notice.delivered();
    Some(text)
}

#[test]
fn 軽い写しは出力の最後の行だけを持ち_終わりの数行も読める() {
    let background = Background::default();
    let output: String = (1..=12).map(|n| format!("line {n}\n\n")).collect();
    let (id, _stop) = background.insert_for_test(
        "a",
        "npm run dev",
        None,
        JobState::Running,
        &output,
        Duration::from_secs(1),
    );
    let brief = background.brief("a");
    assert_eq!(brief[0].output, "line 12");
    assert!(background.is_running(&id));
    let tail = background.output_tail(&id, 3).unwrap();
    assert_eq!(tail, vec!["line 10", "line 11", "line 12"]);
    assert!(background.output_tail("bg-none", 3).is_none());
    assert!(!background.is_running("bg-none"));
}

#[cfg(unix)]
#[tokio::test]
async fn 裏で動かして出力を読み終わりを知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let (background, _scheduled) = store();
    let id = background
        .start("a", "echo one; echo two 1>&2; exit 3", None, dir.path())
        .unwrap();
    background.wait_done(&id).await;
    let result = background.call("a", OUTPUT_TOOL, &json!({"id": id}));
    assert!(
        result.content.contains("exited with code 3"),
        "{}",
        result.content
    );
    assert!(result.content.contains("one") && result.content.contains("two"));
    // ほかのエージェントからは見えない。
    assert!(
        background
            .call("b", OUTPUT_TOOL, &json!({"id": id}))
            .is_error
    );
    let notice = delivered(&background, "a").unwrap();
    assert!(notice.contains(&id));
    assert!(notice.starts_with("<tanacode-background>"));
    assert!(delivered(&background, "a").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn 止めると子も止まる() {
    let dir = tempfile::tempdir().unwrap();
    let (background, _scheduled) = store();
    let id = background
        .start("a", "sleep 30 & sleep 30", None, dir.path())
        .unwrap();
    let result = background.call("a", STOP_TOOL, &json!({"id": id}));
    assert!(!result.is_error);
    background.wait_done(&id).await;
    let list = background.call("a", OUTPUT_TOOL, &json!({}));
    assert!(list.content.contains("stopped"));
}

#[cfg(unix)]
#[tokio::test]
async fn 裏のコマンドが終わると知らせを1つ型で入れ_届けたら消える() {
    let dir = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    let id = background
        .start(
            "a",
            "echo built; exit 0",
            Some("ビルド".to_owned()),
            dir.path(),
        )
        .unwrap();
    background.wait_done(&id).await;
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    // 手が空くのを待って送る（時刻は待たない）。
    assert_eq!(waiting[0].state, State::Sending);
    // 予約の表には型で書く（画面とモデルは、それぞれここから文を作る）。開き直しても分かるよう、出力の終わりも入れる。
    let news = news_of(&waiting[0]);
    assert_eq!(news.id, id);
    assert_eq!(news.kind, JobKind::Command);
    assert_eq!(news.label, "ビルド");
    assert_eq!(news.end, Some(NewsEnd::Exited(Some(0))));
    assert_eq!(news.tail, vec!["built"]);
    // モデルに渡す本文は英語の決まった形。
    let prompt = waiting[0].prompt();
    assert!(prompt.contains(&format!(
        "- Background command {id} (ビルド): exited with code 0."
    )));
    assert!(prompt.contains("  built"));
    // ほかのエージェントには入れない。
    assert!(wakes(&scheduled, "b").is_empty());
    // 起こす（またはターンの区切りで添える）と、予約から消え、次の依頼にはもう添えない（二重にしない）。
    assert_eq!(background.take("a"), vec![news]);
    assert!(wakes(&scheduled, "a").is_empty());
    assert!(background.take("a").is_empty());
}

#[test]
fn 知らせの型は書いて読み戻せ_前の版の字の知らせはそのままモデルに渡す() {
    let news = News {
        id: "bg-1a2b3c-4".to_owned(),
        kind: JobKind::Monitor,
        label: "ログ".to_owned(),
        lines: vec!["error: x".to_owned()],
        omitted: 3,
        end: Some(NewsEnd::Failed("broken pipe".to_owned())),
        tail: Vec::new(),
    };
    assert_eq!(Stored::decode(&news.encode()), Stored::News(news.clone()));
    for end in [
        NewsEnd::Exited(None),
        NewsEnd::Exited(Some(2)),
        NewsEnd::Stopped,
        NewsEnd::Deadline,
    ] {
        let news = News {
            end: Some(end),
            ..news.clone()
        };
        assert_eq!(Stored::decode(&news.encode()), Stored::News(news));
    }
    // 前の版は、モデルに渡す英語をそのまま予約に書いていた。
    let legacy = "- Background command bg-1 (cargo build): exited with code 0.";
    assert_eq!(Stored::decode(legacy), Stored::Legacy(legacy.to_owned()));
    assert_eq!(Stored::decode(legacy).model_text(), legacy);
    // 版の違う JSON も、型で読まずに字のまま扱う（読み違えない）。
    let other = news.encode().replace("\"format\":1", "\"format\":99");
    assert!(matches!(Stored::decode(&other), Stored::Legacy(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn 止めたコマンドは起こさず_次の依頼に止めたとだけ添える() {
    let dir = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    let id = background.start("a", "sleep 30", None, dir.path()).unwrap();
    assert!(background.stop(&id));
    background.wait_done(&id).await;
    assert!(wakes(&scheduled, "a").is_empty());
    let notice = delivered(&background, "a").unwrap();
    assert!(notice.contains("stopped"), "{notice}");
}

#[cfg(unix)]
#[tokio::test]
async fn monitor_は条件に合って1行出して終われば1回だけ起こす() {
    let dir = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    let id = background
        .start_monitor(
            "a",
            "i=0; while [ $i -lt 3 ]; do i=$((i+1)); done; echo ready",
            Some("待つ".to_owned()),
            dir.path(),
            Some(Duration::from_secs(60)),
        )
        .unwrap();
    background.wait_done(&id).await;
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(news_of(&waiting[0]).lines, vec!["ready"]);
    // 終わったので、まとめる時間を待たずに送る。
    assert_eq!(waiting[0].state, State::Sending);
    let news = background.take("a");
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].lines, vec!["ready"]);
    // 0 で終わったことは同じ知らせに入り、別に起こさない。
    assert_eq!(news[0].end, Some(NewsEnd::Exited(Some(0))));
    assert!(wakes(&scheduled, "a").is_empty());
    assert!(background.take("a").is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn monitor_の行が多いときは1つの知らせにまとめ_上限を超えた分は数だけ書き読み方を添える() {
    let dir = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    let lines = MONITOR_MAX_LINES_PER_NEWS + 5;
    let id = background
        .start_monitor(
            "a",
            &format!("i=0; while [ $i -lt {lines} ]; do i=$((i+1)); echo line $i; done"),
            None,
            dir.path(),
            Some(Duration::from_secs(60)),
        )
        .unwrap();
    background.wait_done(&id).await;
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    let news = news_of(&waiting[0]);
    assert_eq!(news.lines.len(), MONITOR_MAX_LINES_PER_NEWS);
    assert_eq!(news.lines[0], "line 1");
    assert_eq!(news.omitted, 5);
    // 残りは background_output で読めると添える。
    assert!(
        news.model_text()
            .contains(&format!("and 5 more lines (read them with {OUTPUT_TOOL})"))
    );
}

/// まとめの時間。
fn batch() -> Duration {
    Duration::from_secs(MONITOR_BATCH_SECS)
}

#[test]
fn monitor_を止めたら行が出ていても起こさない() {
    let (background, scheduled) = store();
    let (id, mut stopped) = monitor(&background, "a");
    let start = Instant::now();
    background.print_at_for_test(&id, b"first\n", start);
    // 行の知らせは、まとめる間だけ待ってから予約に書き、書いたらすぐ送る。
    assert!(wakes(&scheduled, "a").is_empty());
    background.flush_for_test(&id, start + batch());
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].state, State::Sending);
    assert!(!background.call("a", STOP_TOOL, &json!({"id": id})).is_error);
    assert!(stopped.try_recv().is_ok());
    assert!(wakes(&scheduled, "a").is_empty());
    // 止まりきった（終わりの道を通る）あとも起こさない。止めたあとに来た行も知らせにしない。
    background.print_for_test(&id, b"late\n");
    background.finish_for_test(&id, JobState::Stopped);
    assert!(wakes(&scheduled, "a").is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn monitor_は締め切りが来たら止め_1回だけ知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    let id = background
        .start_monitor(
            "a",
            "sleep 30",
            None,
            dir.path(),
            Some(Duration::from_millis(1)),
        )
        .unwrap();
    background.wait_done(&id).await;
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    assert_eq!(news_of(&waiting[0]).end, Some(NewsEnd::Deadline));
    assert!(waiting[0].prompt().contains("deadline"));
}

#[test]
fn monitor_の締め切りは既定と上限で決まり_persistent_なら無い() {
    let minutes = |ms: u64| Some(Duration::from_millis(ms));
    assert_eq!(
        monitor_limit(&json!({})),
        minutes(MONITOR_DEFAULT_TIMEOUT_MS)
    );
    assert_eq!(
        monitor_limit(&json!({"timeout_ms": MONITOR_MAX_TIMEOUT_MS * 2})),
        minutes(MONITOR_MAX_TIMEOUT_MS)
    );
    assert_eq!(monitor_limit(&json!({"persistent": true})), None);
    assert_eq!(
        monitor_limit(&json!({"persistent": true, "timeout_ms": 1000})),
        None
    );
    assert_eq!(
        monitor_limit(&json!({"persistent": false})),
        minutes(MONITOR_DEFAULT_TIMEOUT_MS)
    );
}

#[test]
fn monitor_は何度起こしても回数では止めない() {
    // 起こしすぎは MONITOR_BATCH_SECS のまとめで抑え、回数の上限は持たない（Claude Code の Monitor と同じ）。
    const MANY_WAKES: usize = 50;
    let (background, scheduled) = store();
    let (id, mut stopped) = monitor(&background, "a");
    let start = Instant::now();
    for n in 0..MANY_WAKES {
        let at = start + batch() * (n as u32 * 2);
        background.print_at_for_test(&id, format!("error {n}\n").as_bytes(), at);
        background.flush_for_test(&id, at + batch());
        assert_eq!(wakes(&scheduled, "a").len(), 1);
        // 届けると、次の行は新しい知らせになる。
        assert_eq!(background.take("a").len(), 1);
    }
    assert!(stopped.try_recv().is_err());
    assert!(background.is_running(&id));
}

#[test]
fn 作業中に入った行は届けるまで同じ知らせにまとめる() {
    let (background, scheduled) = store();
    let (id, _stop) = monitor(&background, "a");
    let start = Instant::now();
    background.print_at_for_test(&id, b"one\ntw", start);
    background.flush_for_test(&id, start + batch());
    background.print_at_for_test(&id, b"o\nthree\n", start + batch() * 2);
    background.flush_for_test(&id, start + batch() * 3);
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    assert_eq!(news_of(&waiting[0]).lines, vec!["one", "two", "three"]);
    // 人が予約の一覧から取り消したら、次の行は新しい知らせにする。
    scheduled.remove(&waiting[0].id);
    background.print_at_for_test(&id, b"four\n", start + batch() * 4);
    background.flush_for_test(&id, start + batch() * 5);
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        news_of(&waiting[0]).lines,
        vec!["one", "two", "three", "four"]
    );
}

#[test]
fn monitor_の行は予約の表へまとめごとに1回だけ書き_終わったらすぐ書く() {
    const CHUNKS: u32 = 100;
    let (background, scheduled) = store();
    let (id, _stop) = monitor(&background, "a");
    let start = Instant::now();
    // まとめの間に出力の塊が何度来ても、書かない。
    for n in 0..CHUNKS {
        let at = start + batch() * n / CHUNKS;
        background.print_at_for_test(&id, format!("line {n}\n").as_bytes(), at);
    }
    assert_eq!(background.wrote_for_test(), 0);
    background.flush_for_test(&id, start + batch() - Duration::from_millis(1));
    assert_eq!(background.wrote_for_test(), 0);
    // まとめの終わりに 1 回だけ書く（すぐ送る知らせとして）。
    background.flush_for_test(&id, start + batch());
    assert_eq!(background.wrote_for_test(), 1);
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].state, State::Sending);
    let news = news_of(&waiting[0]);
    assert_eq!(news.lines.len(), MONITOR_MAX_LINES_PER_NEWS);
    assert_eq!(news.omitted, CHUNKS as usize - MONITOR_MAX_LINES_PER_NEWS);
    // 書く物が無ければ、時刻が来ても書かない。
    background.flush_for_test(&id, start + batch() * 10);
    assert_eq!(background.wrote_for_test(), 1);
    // 次のまとめは、行が入り始めてから数える。
    let next = start + batch() * 11;
    background.print_at_for_test(&id, b"more\n", next);
    background.print_at_for_test(&id, b"again\n", next + batch() / 2);
    background.flush_for_test(&id, next + batch() - Duration::from_millis(1));
    assert_eq!(background.wrote_for_test(), 1);
    background.flush_for_test(&id, next + batch());
    assert_eq!(background.wrote_for_test(), 2);
    // 来た塊の時刻がまとめの終わりを過ぎていれば、その塊で書く（読み手のタイマーを待たない）。
    let late = next + batch() * 2;
    background.print_at_for_test(&id, b"x\n", late);
    background.print_at_for_test(&id, b"y\n", late + batch());
    assert_eq!(background.wrote_for_test(), 3);
    // 終わったら、まとめを待たずにすぐ書く。
    background.print_at_for_test(&id, b"last\n", late + batch() * 2);
    background.finish_for_test(&id, JobState::Exited(Some(0)));
    assert_eq!(background.wrote_for_test(), 4);
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1);
    let news = news_of(&waiting[0]);
    assert_eq!(news.end, Some(NewsEnd::Exited(Some(0))));
    // 届けるまでの行は 1 つの知らせのまま（上限を超えた分は数だけ）。
    assert_eq!(
        news.omitted,
        CHUNKS as usize + 5 - MONITOR_MAX_LINES_PER_NEWS
    );
}

#[test]
fn monitor_の改行の来ない行は上限までだけ持ち_知らせの1行は字数で切る() {
    let (background, scheduled) = store();
    let (id, _stop) = monitor(&background, "a");
    let start = Instant::now();
    let chunk = vec![b'x'; 4096];
    for n in 0..64 {
        background.print_at_for_test(&id, &chunk, start + Duration::from_millis(n));
    }
    let partial = |background: &Background| {
        background
            .lock()
            .jobs
            .iter()
            .find(|job| job.id == id)
            .unwrap()
            .partial
            .len()
    };
    assert_eq!(partial(&background), MAX_PARTIAL_BYTES);
    // 改行が来たら、持っていた頭から 1 行にする（知らせの 1 行は NEWS_LINE_CHARS 字まで）。
    let line_at = start + Duration::from_millis(100);
    background.print_at_for_test(&id, b"\nnext", line_at);
    assert_eq!(partial(&background), 4);
    background.flush_for_test(&id, line_at + batch());
    let news = news_of(&wakes(&scheduled, "a")[0]);
    assert_eq!(news.lines.len(), 1);
    assert_eq!(news.lines[0].chars().count(), NEWS_LINE_CHARS + 1);
    assert!(news.lines[0].ends_with('…'));
}

#[cfg(unix)]
#[tokio::test]
async fn 出力はファイルに置き_background_output_で全部読め_メモリには終わりだけ残る() {
    const LINES: usize = 5000;
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (background, _scheduled) = store();
    let place = output_dir_in(data.path());
    // 前の起動が残したファイルは、置き場を決めるときに片付ける。
    std::fs::create_dir_all(&place).unwrap();
    std::fs::write(place.join("bg-old-1.log"), "old").unwrap();
    background.set_output_dir(place.clone());
    assert!(!place.join("bg-old-1.log").exists());
    let id = background
        .start(
            "a",
            &format!("i=1; while [ $i -le {LINES} ]; do echo \"line $i\"; i=$((i+1)); done"),
            None,
            dir.path(),
        )
        .unwrap();
    background.wait_done(&id).await;
    let file = place.join(format!("{id}.log"));
    assert!(file.exists());
    // メモリには終わりだけ（頭の行は無い）。
    let view = background.jobs("a").pop().unwrap();
    assert!(view.output.len() <= TAIL_BYTES, "{}", view.output.len());
    assert!(view.output.trim_end().ends_with(&format!("line {LINES}")));
    assert!(!view.output.contains("line 1\n"));
    // background_output はファイルから読むので、メモリに無い頭の行も読める。
    let result = background.call("a", OUTPUT_TOOL, &json!({"id": id, "lines": MAX_LINES}));
    let first = LINES - MAX_LINES + 1;
    assert!(
        result.content.contains(&format!("\nline {first}\n")),
        "{}",
        &result.content[..200]
    );
    assert!(result.content.ends_with(&format!("line {LINES}")));
    assert!(
        result
            .content
            .contains(&format!("(showing the last {MAX_LINES} lines)"))
    );
    // 知らせの終わりの行も、メモリの終わりから作れる。
    let news = background.take("a");
    assert_eq!(news[0].tail.last().unwrap(), &format!("line {LINES}"));
    // 片付けたらファイルも消す。
    background.remove(&id);
    assert!(!file.exists());
    assert!(
        background
            .call("a", OUTPUT_TOOL, &json!({"id": id}))
            .is_error
    );
}

#[cfg(unix)]
#[tokio::test]
async fn エージェントを消したら終わった作業と出力のファイルを外し_閉じたら置き場ごと片付ける() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    let place = output_dir_in(data.path());
    background.set_output_dir(place.clone());
    let done = background
        .start("a", "echo done", None, dir.path())
        .unwrap();
    background.wait_done(&done).await;
    let other = background
        .start("b", "echo kept", None, dir.path())
        .unwrap();
    background.wait_done(&other).await;
    let running = background.start("a", "sleep 30", None, dir.path()).unwrap();
    background.stop_agent("a");
    assert!(!place.join(format!("{done}.log")).exists());
    background.wait_done(&running).await;
    // 動いていた作業も、止まりきったら外れる。
    assert!(background.jobs("a").is_empty());
    assert!(!place.join(format!("{running}.log")).exists());
    assert_eq!(background.jobs("b").len(), 1);
    // 閉じるときは、まとめ待ちの monitor の行を予約に書いてから、置き場ごと片付ける。
    let (watch, _stop) = monitor(&background, "b");
    background.print_for_test(&watch, b"deployed\n");
    let pending = wakes(&scheduled, "b").len();
    background.close();
    background.shutdown_output();
    assert!(!place.exists());
    let waiting = wakes(&scheduled, "b");
    assert_eq!(waiting.len(), pending + 1);
    assert!(
        waiting
            .iter()
            .any(|message| news_of(message).lines == vec!["deployed"])
    );
}

#[test]
fn 届けられなかった知らせは戻すと予約に入り_次に取り出せる() {
    let (background, scheduled) = store();
    let (command, _stop) = background.insert_for_test(
        "a",
        "cargo build",
        None,
        JobState::Running,
        "ok\n",
        Duration::from_secs(1),
    );
    background.finish_for_test(&command, JobState::Exited(Some(0)));
    let (watch, _watch_stop) = monitor(&background, "a");
    background.print_for_test(&watch, b"one\n");
    let taken = background.take("a");
    assert_eq!(taken.len(), 2);
    assert!(wakes(&scheduled, "a").is_empty());
    // 取り出したあとに来た行は、戻した行の後ろに並ぶ。
    background.print_for_test(&watch, b"two\n");
    // 前の起動の作業（もうメモリに無い）の知らせも、そのまま予約に戻す。
    let gone = News {
        id: "bg-000000-9".to_owned(),
        kind: JobKind::Command,
        label: "npm test".to_owned(),
        lines: Vec::new(),
        omitted: 0,
        end: Some(NewsEnd::Exited(Some(1))),
        tail: Vec::new(),
    };
    let mut back = taken.clone();
    back.push(gone.clone());
    background.put_back("a", back);
    let mut stored: Vec<News> = wakes(&scheduled, "a").iter().map(news_of).collect();
    stored.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(stored.len(), 3, "{stored:?}");
    assert!(stored.contains(&gone));
    // 届けた印は外れ、もう一度取り出せる（コマンドの終わりも、monitor の行も）。
    let again = background.take("a");
    let ended = again.iter().find(|news| news.id == command).unwrap();
    assert_eq!(ended.end, Some(NewsEnd::Exited(Some(0))));
    let lines = again.iter().find(|news| news.id == watch).unwrap();
    assert_eq!(lines.lines, vec!["one", "two"]);
}

#[test]
fn アーカイブで_monitor_だけを止め_まとめ待ちの行は残し_消したら全部止める() {
    let (background, scheduled) = store();
    let (command, command_stop) = background.insert_for_test(
        "a",
        "npm run dev",
        None,
        JobState::Running,
        "",
        Duration::from_secs(1),
    );
    let (watch, mut monitor_stop) = monitor(&background, "a");
    let mut command_stop = command_stop.unwrap();
    background.print_for_test(&watch, b"error: disk full\n");
    background.stop_monitors("a");
    assert!(monitor_stop.try_recv().is_ok());
    assert!(command_stop.try_recv().is_err());
    // 止まりきっても、まだ届けていない行の知らせは消さない（戻したら届く）。止まったことは添えるが、それでは起こさない。
    background.finish_for_test(&watch, JobState::Stopped);
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    let news = news_of(&waiting[0]);
    assert_eq!(news.lines, vec!["error: disk full"]);
    assert_eq!(news.end, Some(NewsEnd::Stopped));
    // 行の無い monitor は、アーカイブで止まっても起こさない。
    let (quiet, _quiet_stop) = monitor(&background, "a");
    background.stop_monitors("a");
    background.finish_for_test(&quiet, JobState::Stopped);
    assert_eq!(wakes(&scheduled, "a").len(), 1);
    background.stop_agent("a");
    assert!(command_stop.try_recv().is_ok());
    let _ = command;
}

#[test]
fn アプリを閉じても_monitor_のまとめ待ちの行は予約に残し_止まったことでは起こさない() {
    let (background, scheduled) = store();
    let (watch, _stop) = monitor(&background, "a");
    let (quiet, _quiet_stop) = monitor(&background, "a");
    background.print_for_test(&watch, b"deployed\n");
    // まとめの終わりの前なので、まだ予約には書いていない。
    assert!(wakes(&scheduled, "a").is_empty());
    // 閉じるとプロセスが止められ（シグナルで終わる）、頼みの口も落ちる。どちらの終わりでも行の知らせは残す。
    background.close();
    background.finish_for_test(&watch, JobState::Exited(None));
    background.finish_for_test(&quiet, JobState::Exited(None));
    let waiting = wakes(&scheduled, "a");
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(news_of(&waiting[0]).lines, vec!["deployed"]);
    // 閉じる印が無いまま頼みの口が落ちて止まったとき（`close` の前に落ちた）も、行の知らせは消さない。
    let (late, _late_stop) = monitor(&background, "b");
    background.print_for_test(&late, b"ready\n");
    background.finish_for_test(&late, JobState::Stopped);
    let waiting = wakes(&scheduled, "b");
    assert_eq!(waiting.len(), 1);
    assert_eq!(news_of(&waiting[0]).lines, vec!["ready"]);
}

#[test]
fn プラグインの_monitor_は起動の間にエージェントごとに1回だけ始め_アーカイブで印を外す() {
    let background = Background::default();
    assert!(background.claim_plugin_monitor("a", "p@m/log"));
    assert!(!background.claim_plugin_monitor("a", "p@m/log"));
    assert!(background.claim_plugin_monitor("b", "p@m/log"));
    // アーカイブすると（monitor を止める）、戻したあとの次の依頼で始め直す。ほかのエージェントの印は残す。
    background.stop_monitors("a");
    assert!(background.claim_plugin_monitor("a", "p@m/log"));
    assert!(!background.claim_plugin_monitor("b", "p@m/log"));
}

#[test]
fn 作業の_id_は起動ごとに印が違い_前の起動の知らせは今の作業を指さない() {
    // 前の起動と今の起動（アプリを開き直すと、裏の作業の置き場は作り直す）。
    let before = Background::default();
    let (old, _old_stop) = before.insert_for_test(
        "a",
        "cargo build",
        None,
        JobState::Running,
        "",
        Duration::from_secs(1),
    );
    let (now, scheduled) = store();
    let (current, _stop) = now.insert_for_test(
        "a",
        "npm run dev",
        None,
        JobState::Running,
        "",
        Duration::from_secs(1),
    );
    // どちらも起動の中で 1 番目だが、id は重ならない。
    assert!(old.starts_with("bg-") && old.ends_with("-1"), "{old}");
    assert!(current.ends_with("-1"), "{current}");
    assert_ne!(old, current);
    // 前の起動の「終わった」が届いても、その id で今の作業を読んだり止めたりしない。
    assert!(now.call("a", OUTPUT_TOOL, &json!({"id": old})).is_error);
    assert!(now.call("a", STOP_TOOL, &json!({"id": old})).is_error);
    assert!(!now.stop(&old));
    assert!(now.is_running(&current));
    // 前の起動の知らせを戻しても、今の作業のものにはならず、そのまま予約に入る。
    let left = News {
        id: old.clone(),
        kind: JobKind::Command,
        label: "cargo build".to_owned(),
        lines: Vec::new(),
        omitted: 0,
        end: Some(NewsEnd::Exited(Some(0))),
        tail: Vec::new(),
    };
    now.put_back("a", vec![left.clone()]);
    assert_eq!(
        wakes(&scheduled, "a")
            .iter()
            .map(news_of)
            .collect::<Vec<_>>(),
        vec![left]
    );
    assert!(now.take("a").is_empty());
}

/// プロセス（`group` なら、その番号のプロセスグループ）がまだあるか。
#[cfg(unix)]
fn exists(id: i32, group: bool) -> bool {
    // SAFETY: kill・killpg は引数の値を読むだけ。合図 0 は、まだあるかを確かめるだけで何も送らない。
    unsafe {
        if group {
            libc::killpg(id, 0) == 0
        } else {
            libc::kill(id, 0) == 0
        }
    }
}

/// `done` が真になるまで待つ。壊れていて真にならないときに、試し全体を止めないための逃げ道つき（ふだんはすぐ抜ける）。
#[cfg(unix)]
async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .is_err()
    {
        panic!("{what}");
    }
}

/// 作業の出力に `needle` を含む行が出るまで待ち、その行を返す。
#[cfg(unix)]
async fn wait_line(background: &Background, id: &str, needle: &str) -> String {
    let line = || {
        let inner = background.lock();
        let job = inner.jobs.iter().find(|job| job.id == id)?;
        String::from_utf8_lossy(&job.output)
            .lines()
            .find(|line| line.contains(needle))
            .map(str::to_owned)
    };
    wait_until(&format!("「{needle}」が出ません"), || {
        line().is_some()
    })
    .await;
    line().unwrap()
}

/// シェルが `echo pid $! $$` で出した、孫の番号とシェルのプロセスグループの番号を待って読む。
#[cfg(unix)]
async fn grandchild(background: &Background, id: &str) -> (i32, i32) {
    let line = wait_line(background, id, "pid ").await;
    let numbers: Vec<i32> = line
        .split_whitespace()
        .filter_map(|word| word.parse().ok())
        .collect();
    (numbers[0], numbers[1])
}

/// テストで残した孫を、テストの終わりに止める。
#[cfg(unix)]
fn kill_left(pid: i32) {
    // SAFETY: kill は引数の値を読むだけ。このテストが起こしたプロセスの番号を渡している。
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn アプリを閉じると動いている作業を孫まで止め_コマンドには止めた知らせを入れ_切り離した常駐は残す()
 {
    let dir = tempfile::tempdir().unwrap();
    let (background, scheduled) = store();
    // 孫（`sleep`）の番号を出してから、シェルは孫を待つ（動いている作業）。
    let script = "sleep 1000 & echo pid $! $$; wait";
    let command = background
        .start("a", script, Some("dev server".to_owned()), dir.path())
        .unwrap();
    let monitor = background
        .start_monitor("a", script, None, dir.path(), None)
        .unwrap();
    // シェルが自分で終わったあとに残る、わざと切り離した常駐の物。`nohup` は使わず、同じこと（HUP の無視）を直に行う。
    // macOS の nohup は launchd のセッションからも離れようとし、sudo で別のユーザーに切り替えた CI では起動に失敗するため。
    let detached = background
        .start(
            "a",
            "(trap '' HUP; exec sleep 1000) > /dev/null 2>&1 & echo pid $! $$",
            None,
            dir.path(),
        )
        .unwrap();
    let mut running = Vec::new();
    for id in [&command, &monitor] {
        let (pid, group) = grandchild(&background, id).await;
        assert!(exists(pid, false) && exists(group, true));
        // 見張りに入っているので、閉じるときの `stop_all_groups` が CLI のグループとまとめて止める。
        assert!(crate::tools::watched(group));
        running.push((pid, group));
    }
    let (left, left_group) = grandchild(&background, &detached).await;
    background.wait_done(&detached).await;
    // 自分で終わった作業は見張りから外す（前景の `run_command` と同じ）。
    assert!(!crate::tools::watched(left_group));
    assert!(exists(left, false));

    background.close();
    // 止める前に「アプリを閉じたので止めた」を予約に入れる（アプリが先に終わっても、開き直したら届く）。
    let closed: Vec<News> = wakes(&scheduled, "a")
        .iter()
        .map(news_of)
        .filter(|news| news.id == command)
        .collect();
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0].end, Some(NewsEnd::AppClosed));
    assert_eq!(closed[0].label, "dev server");
    assert!(closed[0].model_text().contains("the app was closed"));
    // アプリが `stop_all_groups` で止めるのと同じく、見張りのグループを止める（ほかのテストの物は止めない）。
    let groups: Vec<i32> = running.iter().map(|(_, group)| *group).collect();
    tokio::task::spawn_blocking(move || crate::tools::stop_groups(groups))
        .await
        .unwrap();
    background.wait_done(&command).await;
    background.wait_done(&monitor).await;
    for (pid, group) in running {
        wait_until(
            "閉じたあとも孫のプロセスが残っています",
            || !exists(pid, false) && !exists(group, true),
        )
        .await;
    }
    // 止めたあとの終わりでも、知らせは「アプリを閉じたので止めた」のまま 1 つ。monitor は止まったことでは起こさない。
    let waiting: Vec<News> = wakes(&scheduled, "a").iter().map(news_of).collect();
    let closed: Vec<&News> = waiting.iter().filter(|news| news.id == command).collect();
    assert_eq!(closed.len(), 1, "{waiting:?}");
    assert_eq!(closed[0].end, Some(NewsEnd::AppClosed));
    assert!(
        waiting
            .iter()
            .filter(|news| news.id == monitor)
            .all(|news| news.end != Some(NewsEnd::AppClosed)),
        "{waiting:?}"
    );
    // 切り離した常駐の物は、閉じても止めない。
    let still = exists(left, false);
    kill_left(left);
    assert!(still, "切り離した常駐の物まで止めました");
}

#[test]
fn 閉じる直前に自分で終わっていたコマンドは_止めたではなく終了コードを届ける() {
    let (background, scheduled) = store();
    let news_of_job = |id: &str| -> Vec<News> {
        wakes(&scheduled, "a")
            .iter()
            .map(news_of)
            .filter(|news| news.id == id)
            .collect()
    };
    let (exited, _stop) = background.insert_for_test(
        "a",
        "cargo build",
        None,
        JobState::Running,
        "done\n",
        Duration::from_secs(1),
    );
    let (failed, _failed_stop) = background.insert_for_test(
        "a",
        "make",
        None,
        JobState::Running,
        "",
        Duration::from_secs(1),
    );
    let (running, _running_stop) = background.insert_for_test(
        "a",
        "npm run dev",
        None,
        JobState::Running,
        "",
        Duration::from_secs(1),
    );
    // シェルは自分で終わったが、出力を読み終える（`finish`）前に閉じた。
    background.note_exited(&exited, &JobState::Exited(Some(2)));
    background.note_exited(&failed, &JobState::Failed("wait".to_owned()));
    background.close();
    assert_eq!(news_of_job(&exited)[0].end, Some(NewsEnd::Exited(Some(2))));
    assert_eq!(
        news_of_job(&failed)[0].end,
        Some(NewsEnd::Failed("wait".to_owned()))
    );
    assert_eq!(news_of_job(&running)[0].end, Some(NewsEnd::AppClosed));
    // あとから `finish` が来ても同じ。閉じるときに止められた物（シグナルで終わる）は「閉じたので止めた」のまま。
    background.finish_for_test(&exited, JobState::Exited(Some(2)));
    background.finish_for_test(&running, JobState::Exited(None));
    let exited_news = news_of_job(&exited);
    assert_eq!(exited_news.len(), 1);
    assert_eq!(exited_news[0].end, Some(NewsEnd::Exited(Some(2))));
    let running_news = news_of_job(&running);
    assert_eq!(running_news.len(), 1);
    assert_eq!(running_news[0].end, Some(NewsEnd::AppClosed));
    // どれも時刻を待つ形で入れ、開き直したときの見回りで遅れを見る。
    assert!(
        wakes(&scheduled, "a")
            .iter()
            .all(|message| message.state == State::Waiting)
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn 止めるときは先に_sigterm_で後片付けさせ_無視する物は少し待ってから_sigkill_で止める() {
    let dir = tempfile::tempdir().unwrap();
    let (background, _scheduled) = store();
    // TERM で後片付けする子（人・エージェントが止めた）。
    let cleaning =
        "trap 'echo cleaned > {file}; exit 0' TERM; echo ready; while :; do sleep 0.05; done";
    let stopped = background
        .start(
            "a",
            &cleaning.replace("{file}", "stopped.txt"),
            None,
            dir.path(),
        )
        .unwrap();
    wait_line(&background, &stopped, "ready").await;
    assert!(background.stop(&stopped));
    background.wait_done(&stopped).await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("stopped.txt")).unwrap(),
        "cleaned\n"
    );
    // 締め切りが来た monitor も同じ（締め切りまでに TERM の受け口を作る）。
    let deadline = background
        .start_monitor(
            "a",
            &cleaning.replace("{file}", "deadline.txt"),
            None,
            dir.path(),
            Some(Duration::from_secs(3)),
        )
        .unwrap();
    wait_line(&background, &deadline, "ready").await;
    background.wait_done(&deadline).await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("deadline.txt")).unwrap(),
        "cleaned\n"
    );
    // TERM を無視する子（アーカイブで止めた monitor）は、`TERM_GRACE` 待ってから SIGKILL で孫まで止める。
    let ignoring = background
        .start_monitor(
            "a",
            "trap '' TERM; sleep 1000 & echo pid $! $$; wait",
            None,
            dir.path(),
            None,
        )
        .unwrap();
    let (pid, group) = grandchild(&background, &ignoring).await;
    let asked = Instant::now();
    background.stop_monitors("a");
    background.wait_done(&ignoring).await;
    wait_until("TERM を無視する孫が残っています", || {
        !exists(pid, false) && !exists(group, true)
    })
    .await;
    assert!(
        asked.elapsed() >= crate::tools::TERM_GRACE,
        "TERM を無視する物を、待たずに止めました"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn シェルが終わったあと孫が出力を握っていても_猶予のあとは読む仕事を止める() {
    let dir = tempfile::tempdir().unwrap();
    let (background, _scheduled) = store();
    // 孫は書き続ける。読む側が手を離すと、書けなくなって終わる（読み続けるなら、いつまでも終わらない）。
    let id = background
        .start(
            "a",
            "(while echo tick; do sleep 0.05; done) & echo pid $! $$",
            None,
            dir.path(),
        )
        .unwrap();
    let (pid, _) = grandchild(&background, &id).await;
    background.wait_done(&id).await;
    background.remove(&id);
    wait_until(
        "読む仕事が止まらず、孫が書き続けています",
        || !exists(pid, false),
    )
    .await;
}

/// 前の形（出力の全部を字にして `lines()` で分け、終わりの n 行を `\n` でつなぐ）。`text_tail` はこれと同じ結果にする。
fn whole_tail(output: &[u8], lines: usize) -> String {
    let text = String::from_utf8_lossy(output).into_owned();
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines);
    all[start..].join("\n")
}

/// 画面に出す出力の終わりは、空の行も含めて終わりの n 行だけにする（出力の全部を写す前と同じ形）。
#[test]
fn text_tail_keeps_the_last_lines_as_printed() {
    let cases: [&[u8]; 14] = [
        b"",
        b"\n",
        b"\n\n",
        b"\n\n\n",
        b"a",
        b"a\n",
        b"a\n\n",
        b"a\n\n\n",
        b"a\r\nb\r\n",
        b"a\r\nb\r\nc",
        b"a\n\nb\nc\n",
        b"x\r\n\r\n",
        "日本\n語\n".as_bytes(),
        b"\xff\n\xfe\xfd\nz",
    ];
    for output in cases {
        for lines in 0..6 {
            assert_eq!(
                text_tail(output, lines),
                whole_tail(output, lines),
                "{output:?} の終わりの {lines} 行"
            );
        }
    }
    // `\r\n` で終わる出力は、終わりの行に `\r` を残さない。
    assert_eq!(text_tail(b"a\r\nb\r\n", 1), "b");
    // `\n\n` で終わる出力は、終わりの空の行を 1 つ残す。
    assert_eq!(text_tail(b"a\n\n", 2), "a\n");
    // `\n\n\n` の終わりの 2 行は、空の行 2 つ。
    assert_eq!(text_tail(b"\n\n\n", 2), "\n");
    assert_eq!(text_tail(b"a\n\nb\nc\n", 3), "\nb\nc");
    assert_eq!(text_tail(b"a\r\nb\r\nc", 2), "b\nc");
    assert_eq!(text_tail(b"a\nb\n", 10), "a\nb");
    assert_eq!(text_tail(b"", 5), "");
    assert_eq!(text_tail(b"a\nb", 0), "");
    let many: String = (0..1000).map(|n| format!("{n}\n")).collect();
    assert_eq!(text_tail(many.as_bytes(), 2), "998\n999");
    // 画面の口からも同じ物が読める。
    let background = Background::default();
    let (id, _) = background.insert_for_test(
        "a",
        "cmd",
        None,
        JobState::Exited(Some(0)),
        "one\n\ntwo\n",
        Duration::from_secs(1),
    );
    assert_eq!(
        background.output_text_tail(&id, 2).as_deref(),
        Some("\ntwo")
    );
    assert_eq!(background.output_text_tail("missing", 2), None);
}

/// 出力のファイルの置き場を決めた置き場（データ領域の代わりの一時フォルダも返す）。
fn store_with_files() -> (Background, Scheduled, tempfile::TempDir) {
    let (background, scheduled) = store();
    let data = tempfile::tempdir().unwrap();
    background.set_output_dir(output_dir_in(data.path()));
    (background, scheduled, data)
}

#[cfg(unix)]
#[tokio::test]
async fn 画面の終わりの行は長い行でもファイルから行の数だけ読み_出力が増えるまで読み直さない() {
    const LINES: usize = 300;
    const WIDTH: usize = 400;
    let dir = tempfile::tempdir().unwrap();
    let (background, _scheduled, _data) = store_with_files();
    // 1 行 400 字 × 300 行（メモリの終わり 32 KB には 80 行ほどしか入らない）。
    let id = background
        .start(
            "a",
            &format!(
                "i=1; while [ $i -le {LINES} ]; do printf 'line %03d %0{WIDTH}d\\n' $i 0; i=$((i+1)); done"
            ),
            None,
            dir.path(),
        )
        .unwrap();
    background.wait_done(&id).await;
    let path = background.log_path_for_test(&id).unwrap();
    let full = std::fs::read(&path).unwrap();
    assert!(full.len() > TAIL_BYTES * 2);
    // 結果は、全部を字にして行に分け、終わりの 200 行をつないだ物と同じ。
    let start = Instant::now();
    let text = background.output_text_tail_at(&id, 200, start).unwrap();
    let whole = String::from_utf8(full).unwrap();
    let all: Vec<&str> = whole.lines().collect();
    assert_eq!(text, all[all.len() - 200..].join("\n"));
    assert_eq!(text.lines().count(), 200);
    assert!(text.starts_with("line 101 "));
    // 出力が増えるまでは、ファイルを読み直さない（書き換えても見えない）。
    std::fs::write(&path, "changed\n").unwrap();
    assert_eq!(
        background
            .output_text_tail_at(&id, 200, start + OUTPUT_REPAINT_AFTER * 10)
            .unwrap(),
        text
    );
    // 出力が増えても、前に読んでから OUTPUT_REPAINT_AFTER たつまでは読み直さない（毎フレームは読まない）。
    let later = start + OUTPUT_REPAINT_AFTER;
    let _ = background.append(&id, b"more\n", false, start);
    let soon = later - Duration::from_millis(1);
    assert_eq!(
        background.output_text_tail_at(&id, 200, soon).unwrap(),
        text
    );
    // たったら読み直す（行の数を変えたときはすぐ）。
    assert_eq!(
        background.output_text_tail_at(&id, 200, later).unwrap(),
        "changed\nmore"
    );
    let _ = background.append(&id, b"again\n", false, later);
    assert_eq!(
        background.output_text_tail_at(&id, 200, later).unwrap(),
        "changed\nmore"
    );
    assert_eq!(
        background.output_text_tail_at(&id, 1, later).unwrap(),
        "again"
    );
}

#[test]
fn 古い物を捨てたあとの前のファイルは_字の頭から読む() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = OutputLog::create(dir.path().join("bg-x-1.log")).unwrap();
    log.write("今の\n".as_bytes());
    // 前のファイルの頭が「あ」の途中（続きの 2 バイト）から始まる。
    let cut = &"あいう\n".as_bytes()[1..];
    std::fs::write(log.old_path(), cut).unwrap();
    log.rotated = true;
    log.dropped = true;
    let (bytes, dropped) = log.read().unwrap();
    assert!(dropped);
    assert_eq!(String::from_utf8(bytes).unwrap(), "いう\n今の\n");
    let tail = log.read_tail(10).unwrap();
    assert_eq!(String::from_utf8(tail).unwrap(), "いう\n今の\n");
    // 捨てていない前のファイルは、出力の頭そのものなので触らない。
    log.dropped = false;
    std::fs::write(log.old_path(), "あい\n").unwrap();
    assert_eq!(
        String::from_utf8(log.read().unwrap().0).unwrap(),
        "あい\n今の\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn 出力のファイルが書けなくなっても_書けた所までとメモリの終わりを合わせて読める() {
    const LINES: usize = 5000;
    let dir = tempfile::tempdir().unwrap();
    let (background, _scheduled, _data) = store_with_files();
    let id = background
        .start(
            "a",
            &format!("i=1; while [ $i -le {LINES} ]; do echo \"line $i\"; i=$((i+1)); done"),
            None,
            dir.path(),
        )
        .unwrap();
    background.wait_done(&id).await;
    background.break_log_for_test(&id);
    // 書けなくなったあとの出力は、メモリにだけ入る。
    let _ = background.append(&id, b"after the disk filled\n", false, Instant::now());
    let result = background.call("a", OUTPUT_TOOL, &json!({"id": id, "lines": MAX_LINES}));
    let first = LINES - MAX_LINES + 2;
    assert!(
        result.content.contains(&format!("\nline {first}\n")),
        "{}",
        &result.content[..200]
    );
    assert!(
        result
            .content
            .ends_with(&format!("line {LINES}\nafter the disk filled"))
    );
    assert!(
        background
            .output_text_tail(&id, 2)
            .unwrap()
            .ends_with(&format!("line {LINES}\nafter the disk filled"))
    );
}

#[test]
fn 出力と改行待ちの行を詰めるときは_字の途中で切らない() {
    let mut job = Job::new("bg-x-1".to_owned(), "a", JobKind::Monitor, "cat");
    // 3 バイトの字を上限の 2 倍を超えるまで足す（上限は 3 の倍数ではない）。
    let text = "あ".repeat(MAX_OUTPUT_BYTES);
    job.push_output(text.as_bytes());
    job.trim_output();
    assert!(job.output.len() <= MAX_OUTPUT_BYTES);
    assert!(std::str::from_utf8(&job.output).is_ok());
    assert!(job.truncated);
    // 改行の来ない行も、上限で切るときに字の途中で切らない。
    job.scan_lines("い".repeat(MAX_PARTIAL_BYTES).as_bytes());
    assert!(job.partial.len() <= MAX_PARTIAL_BYTES);
    assert!(MAX_PARTIAL_BYTES - job.partial.len() < 3);
    assert!(std::str::from_utf8(&job.partial).is_ok());
    // 切る位置の決め方。
    let bytes = "aあ".as_bytes();
    assert_eq!(char_start(bytes, 2), 4);
    assert_eq!(char_end(bytes, 2), 1);
    assert_eq!(char_start(bytes, 1), 1);
    assert_eq!(char_end(bytes, 4), 4);
}

#[test]
fn ファイルとメモリの合わせ方() {
    // ファイルに全部ある。
    assert_eq!(
        merge_output(b"abc".to_vec(), 3, b"bc", 3),
        (b"abc".to_vec(), false)
    );
    // 書けなくなったあとの分をメモリから足す。
    assert_eq!(
        merge_output(b"abc".to_vec(), 3, b"cdef", 6),
        (b"abcdef".to_vec(), false)
    );
    // 間が抜けた（メモリの終わりより前で書けなくなった）。
    assert_eq!(
        merge_output(b"ab".to_vec(), 2, b"ef", 6),
        (b"abef".to_vec(), true)
    );
}
