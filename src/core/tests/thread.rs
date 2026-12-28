//! 専用のスレッドでコアを動かすテスト。画面の代わりにテストのスレッドが操作を送り、[`Update`] を受け取ります。

use super::*;
use crate::{
    app_update::Updater,
    core::thread::{Common, CoreThread, Message, NotSaved, Runner, SaveOrder, Stopped, Update},
    remote_app::{self as ra, Answer, Link, PhonePlace},
    runtime::UiEvent,
    test_wait::{LIMIT, until},
    wake::Repaint,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// 画面の代わり。届いた物を受け取るまではコアだけが進む。
struct Mac {
    core: CoreThread,
    public: Arc<Public>,
    effects: Vec<Effect>,
    quit: Vec<QuitAnswer>,
    /// コアが画面を起こした回数。
    woken: Arc<AtomicUsize>,
}

impl Mac {
    fn start(core: Core) -> Self {
        Self::with_groups(core, || {})
    }

    fn with_groups(core: Core, stop_groups: fn()) -> Self {
        let public = Arc::new(Public::of(&core));
        let woken = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&woken);
        let repaint = Repaint::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let first = screen(Shown::default());
        let core = CoreThread::start(core, Arc::clone(&public), first, repaint, stop_groups);
        Self {
            core: core.unwrap(),
            public,
            effects: Vec::new(),
            quit: Vec::new(),
            woken,
        }
    }

    /// 1 フレーム分の受け取り。
    fn frame(&mut self) {
        let Update {
            public,
            effects,
            quit,
            ..
        } = self.core.take();
        if let Some(public) = public {
            self.public = public;
        }
        self.effects.extend(effects);
        self.quit.extend(quit);
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        until(what, || {
            self.frame();
            done(self)
        });
    }

    fn request(&self, command: SettingsCommand) -> bool {
        self.core
            .request(Command::Settings(command), Shown::default())
    }

    fn rename(&self, agent: &str, name: &str) -> bool {
        self.request(SettingsCommand::RenameAgent {
            ticket: 1,
            agent: agent.to_owned(),
            name: name.to_owned(),
        })
    }

    fn close(&mut self) {
        self.core.close(Unsaved::new(), Box::new(|_| {}));
    }

    /// 閉じる要求を送り、答えを待つ。
    fn answer(&mut self) -> QuitAnswer {
        self.close();
        self.until("閉じる要求の答え", |mac| !mac.quit.is_empty());
        assert_eq!(self.quit.len(), 1);
        self.quit.remove(0)
    }

    fn closes(&self) -> usize {
        let asked = |effect: &&Effect| **effect == Effect::CloseWindow;
        self.effects.iter().filter(asked).count()
    }
}

/// スマホをつなぎ、`place` を開く。
fn phone(core: &Core, place: &PhonePlace) -> Link {
    let link = core.remote_app.link();
    link.clients.fetch_add(1, Ordering::Relaxed);
    link.viewing
        .update(1, |seen| seen.agent = Some(place.key()));
    link
}

/// スマホが受け取った、開いている場所の内容。
fn shown_on_phone(link: &Link, place: &PhonePlace) -> String {
    let snapshot = link.snapshot.borrow();
    let shown = snapshot.conversations.get(&place.key());
    shown.map_or_else(String::new, |shown| shown.full().to_string())
}

/// スマホから投稿を操作し、返事を待つ。
fn on_post(link: &Link, message: &serde_json::Value) -> serde_json::Value {
    let (sender, mut answer) = tokio::sync::oneshot::channel();
    let mut request = ra::parse_post_request(message).unwrap();
    request.answer = Answer::to(sender);
    link.commands.send(ra::Command::Post(request)).unwrap();
    crate::wake::wake_core();
    let mut told = None;
    until("スマホへの返事", || {
        told = answer.try_recv().ok();
        told.is_some()
    });
    told.unwrap()
}

/// スマホに出した内容の中の、実行の確認の ID。
fn permission_id(shown: &serde_json::Value) -> Option<String> {
    match shown {
        serde_json::Value::Object(fields) => fields
            .get("card")
            .and_then(|card| card["id"].as_str())
            .map(str::to_owned)
            .or_else(|| fields.values().find_map(permission_id)),
        serde_json::Value::Array(items) => items.iter().find_map(permission_id),
        _ => None,
    }
}

/// 段階 6 の終わりの条件。
#[cfg(unix)]
#[test]
fn 画面が止まっていても_スマホで読み_投稿し_確認に答えられる() {
    use std::os::unix::fs::PermissionsExt as _;
    fn publish(_: &serde_json::Value) -> serde_json::Value {
        let command = serde_json::json!({ "command": "./run.sh publish" });
        tool_call("run_command", command)
    }
    /// スマホからの回答が届いたか。
    static ANSWERED: AtomicBool = AtomicBool::new(false);
    // 作業が終わると、手の空いたマスター（このエージェント自身）にも同じ確認を聞く。その前に人が回答する場面なので、
    // 回答が届くまで作業を終えない。
    fn wait_for_answer(_: &serde_json::Value) -> serde_json::Value {
        until("スマホからの回答", || {
            ANSWERED.load(Ordering::SeqCst)
        });
        text_reply("確認を待ちます")
    }
    let dir = tempfile::tempdir().unwrap();
    // `ran` に 1 行書くだけで、どの環境でも何も送らない。
    let script = dir.path().join("run.sh");
    std::fs::write(&script, "#!/bin/sh\necho \"$1\" >> ran\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (core, _requests) = working_core(
        dir.path(),
        vec![
            publish,
            wait_for_answer,
            publish,
            |request| post_reply(request, "終わりました"),
            |_| text_reply("以上です"),
        ],
    );
    let channel = core.channels[0].id.clone();
    let place = PhonePlace::Channel(channel.clone());
    let link = phone(&core, &place);
    let mut mac = Mac::start(core);
    let before = Arc::clone(&mac.public);
    // 読む。
    crate::wake::wake_core();
    until("スマホの一覧", || {
        link.snapshot.borrow().list.contains("general")
    });
    // 投稿する。
    // 人が打った部分を付けず、公開してよいかを判定役ではなく人に聞かせる。
    let message =
        serde_json::json!({ "agent": place.key(), "text": "@claude 公開して", "token": "a" });
    let (sender, mut sent) = tokio::sync::oneshot::channel();
    let request = ra::parse_request(&message).unwrap().answered_to(sender);
    link.commands.send(ra::Command::Send(request)).unwrap();
    crate::wake::wake_core();
    until("スマホからの投稿", || {
        shown_on_phone(&link, &place).contains("公開して")
    });
    assert_eq!(sent.try_recv().unwrap(), ra::SendOutcome::Started);
    // 確認に答える。
    let card = || {
        let posts = stored(dir.path()).posts;
        posts.iter().find(|post| post.card.is_some()).cloned()
    };
    until("確認のカード", || card().is_some());
    let card = card().unwrap();
    let thread = PhonePlace::Thread {
        channel,
        root: card.parent.clone().unwrap(),
    };
    link.viewing
        .update(1, |seen| seen.agent = Some(thread.key()));
    crate::wake::wake_core();
    let mut id = None;
    until("スマホに出た確認", || {
        let shown = serde_json::from_str(&shown_on_phone(&link, &thread));
        id = shown.ok().as_ref().and_then(permission_id);
        id.is_some()
    });
    let reply = serde_json::json!({ "kind": "post_permission", "agent": thread.key(),
        "post": card.id, "card": id.unwrap(), "reply": "allow" });
    assert_eq!(on_post(&link, &reply)["state"], "done");
    ANSWERED.store(true, Ordering::SeqCst);
    until("許した後の作業", || {
        shown_on_phone(&link, &thread).contains("終わりました")
    });
    let ran = std::fs::read_to_string(dir.path().join("ran")).unwrap();
    assert_eq!(ran, "publish\n");
    // 画面はここまで 1 度も受け取っていない。次に受け取ると最新の状態になる。
    assert!(Arc::ptr_eq(&before, &mac.public));
    assert!(mac.woken.load(Ordering::SeqCst) > 0);
    mac.until("画面の受け取り", |mac| {
        let mut posts = mac.public.channels[0].posts.iter();
        posts.any(|post| post.text == "終わりました")
    });
}

#[test]
fn 続けて頼んだ操作は_送った順に_1_回ずつ行う() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_channel(dir.path());
    core.channels[0].workspace = Some(dir.path().to_owned());
    // 1 回にまとめて行う数を超える。
    let names: Vec<String> = (0..150).map(|number| format!("member-{number}")).collect();
    let made = names.iter().map(|name| template(name, name));
    core.templates.extend(made);
    let mut mac = Mac::start(core);
    for (number, name) in names.iter().enumerate() {
        // 途中で起こされたり、画面の様子が届いたりしても順番は変わらない。
        if number % 7 == 0 {
            crate::wake::wake_core();
            mac.core.look(screen(at(number as f64)));
        }
        assert!(mac.request(SettingsCommand::AddFromTemplate {
            channel: channel.clone(),
            template: name.clone(),
        }));
    }
    mac.until("操作の反映", |mac| {
        let refused = |effect: &Effect| matches!(effect, Effect::Error(_) | Effect::Failure(_));
        assert!(!mac.effects.iter().any(refused), "{:?}", mac.effects);
        mac.public.agents.len() >= names.len()
    });
    let added = |mac: &Mac| -> Vec<String> {
        let agents = mac.public.agents.iter();
        agents.map(|agent| agent.name.clone()).collect()
    };
    assert_eq!(added(&mac), names);
    // 後から送った操作が済んでも、前の操作は 2 度行われていない。
    let first = mac.public.agents[0].key.clone();
    assert!(mac.rename(&first, "renamed"));
    mac.until("最後の操作", |mac| {
        mac.public.agents[0].name == "renamed"
    });
    assert_eq!(added(&mac)[1..], names[1..]);
}

/// スレッドを使わずに動かす物。`wake` で起こされないので、ほかのテストに左右されない。
fn runner(core: Core, repaint: Repaint) -> (Runner, Arc<Common>) {
    let common = Arc::new(Common::default());
    let public = Arc::new(Public::of(&core));
    let first = screen(Shown::default());
    let runner = Runner::new(core, public, first, Arc::clone(&common), repaint);
    (runner, common)
}

#[test]
fn 時間を決めて起こされたら_その時刻までは進めない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut runner, common) = runner(core_with_channel(dir.path()).0, Repaint::default());
    let steps = || common.steps.load(Ordering::SeqCst);
    // 続けて頼まれても、送り口が無くなって終わるまで 1 度も進めない。
    let (sender, messages) = std::sync::mpsc::channel();
    for _ in 0..3 {
        sender.send(Message::WakeAfter(LIMIT)).unwrap();
    }
    drop(sender);
    runner.run(&messages);
    assert_eq!(steps(), 0);
    // いちばん早い時刻が来たら進める。
    let wait = Duration::from_millis(100);
    let (sender, messages) = std::sync::mpsc::channel();
    sender.send(Message::WakeAfter(LIMIT)).unwrap();
    sender.send(Message::WakeAfter(wait)).unwrap();
    let asked = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(move || runner.run(&messages));
        until("時刻", || steps() > 0);
        assert!(asked.elapsed() >= wait);
        drop(sender);
    });
}

#[test]
fn 読めない会話の読み直しは期限に入れ_終了が決まった後は頼まない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    // 会話を読めないまま、まだ当てていない出来事が残っている。
    core.agents[0].unapplied.push_back(UiEvent::Finished);
    core.agents[0].read_retry = Some((1000.0, 1));
    let (mut runner, _) = runner(core, Repaint::default());
    runner.step(None);
    assert!(runner.wake_at.is_some());
    runner.wake_at = None;
    // もう過ぎた時刻が残っていても、終了が決まれば回り続けない。
    runner.core.agents[0].read_retry = Some((0.0, 1));
    runner.core.quit.leaving = true;
    runner.step(None);
    assert_eq!(runner.wake_at, None);
}

/// 画面からもエージェントからも何も届かなくても、消す時刻に起きる。
#[test]
fn アーカイブしたら_worktree_を消す時刻を期限に入れる() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, _path) = invite_with_worktree(&mut core, repo.path());
    assert!(core.archive_agent(index, &mut Shown::default()));
    let (mut runner, _) = runner(core, Repaint::default());
    let limit = Duration::from_secs_f64(crate::core::worktrees::AUTO_CLEANUP_DELAY_SECS);
    let latest = |now: Instant| now + limit + Duration::from_secs(1);
    // 次に進めても、時刻は残る。
    for _ in 0..2 {
        runner.wake_at = None;
        runner.step(None);
        let at = runner.wake_at.expect("消す時刻");
        assert!(at <= latest(Instant::now()));
    }
}

#[test]
fn 投稿を読めなかった後は_読み直す時刻に_1_度だけ起こし_回り続けない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_channel(dir.path());
    core.post_archive = PostArchive::new(Db::memory().unwrap());
    let archive = core.post_archive.clone();
    let woken = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&woken);
    let repaint = Repaint::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let (mut runner, _) = runner(core, repaint);
    runner.step(None);
    // 頼んだ時刻が残っていれば、次に進めるまで待たずに回る。
    let asks_again = |runner: &mut Runner| {
        runner.wake_at = None;
        runner.step(None);
        runner.wake_at.is_some()
    };
    assert!(!asks_again(&mut runner));
    archive.fail();
    assert!(asks_again(&mut runner));
    let before = woken.load(Ordering::SeqCst);
    until("読み直す時刻", || {
        archive.retry_in() == Some(Duration::ZERO)
    });
    for _ in 0..3 {
        assert!(!asks_again(&mut runner));
    }
    assert_eq!(woken.load(Ordering::SeqCst), before + 1);
}

#[test]
fn 時間を決めて起こすと_その後に届いた物を進める() {
    let dir = tempfile::tempdir().unwrap();
    let (core, _) = core_with_channel(dir.path());
    let link = core.remote_app.link();
    let _mac = Mac::start(core);
    // 起こさずに送る。
    let message = serde_json::json!({ "kind": "settings_open" });
    let (sender, mut answer) = tokio::sync::oneshot::channel();
    let command = ra::parse_screen_command(&message, Answer::to(sender)).unwrap();
    link.commands.send(command).unwrap();
    crate::wake::wake_core_after(Some(Duration::from_millis(20)));
    until("返事", || {
        answer.try_recv().is_ok_and(|told| told["state"] == "ready")
    });
}

#[test]
fn 閉じてよくなければ_答えだけを返し_画面の保存をしない() {
    static SAVED: AtomicBool = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let (core, _) = core_to_quit(dir.path(), true);
    let mut mac = Mac::start(core);
    let save = || Box::new(|_: &mut Core| SAVED.store(true, Ordering::SeqCst));
    mac.core.close(unsaved(), save());
    // 答えを待つ間に重ねて届いても 1 度だけ聞く。
    mac.core.close(unsaved(), save());
    assert!(mac.core.closing());
    mac.until("未保存の答え", |mac| !mac.quit.is_empty());
    assert!(!mac.core.closing());
    assert_eq!(
        std::mem::take(&mut mac.quit),
        [QuitAnswer::AskUnsaved],
        "未保存の内容"
    );
    mac.core.close(Unsaved::new(), save());
    mac.until("作業中の答え", |mac| !mac.quit.is_empty());
    assert_eq!(mac.quit, [QuitAnswer::AskBusy]);
    assert!(!SAVED.load(Ordering::SeqCst));
}

#[test]
fn 閉じてよければ_コアの保存_画面の保存_起動し直しの準備の順に行ってから答える() {
    static STEPS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), false);
    core.update_relaunch = true;
    core.relauncher = || {
        STEPS.lock().unwrap().push("起動し直し");
        true
    };
    let mut mac = Mac::start(core);
    // 直前に頼んだ操作も保存に入る。
    mac.rename(&key, "renamed");
    mac.core.close(
        Unsaved::new(),
        Box::new(move |core| {
            let saved = core.db.as_ref().unwrap().agent(&key).unwrap().unwrap();
            assert_eq!(saved.name, "renamed");
            STEPS.lock().unwrap().push("画面の保存");
        }),
    );
    mac.until("閉じる要求の答え", |mac| !mac.quit.is_empty());
    assert_eq!(std::mem::take(&mut mac.quit), [QuitAnswer::Ready]);
    assert_eq!(*STEPS.lock().unwrap(), ["画面の保存", "起動し直し"]);
    // 重ねて閉じても、もう一度は行わない。
    assert_eq!(mac.answer(), QuitAnswer::Leaving);
    assert_eq!(STEPS.lock().unwrap().len(), 2);
}

#[test]
fn 片付けを待って閉じるときは_上限を過ぎたらコアから閉じるよう頼む() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_to_quit(dir.path(), false);
    core.cleaning_worktrees.insert("coder".to_owned());
    let mut mac = Mac::start(core);
    assert_eq!(mac.answer(), QuitAnswer::WaitCleanup);
    assert_eq!(mac.closes(), 0);
    // 画面の時刻が上限を過ぎる。
    let later = CLEANUP_EXIT_WAIT.as_secs_f64() + LIMIT.as_secs_f64();
    mac.core.look(screen(at(later)));
    mac.until("閉じる依頼", |mac| mac.closes() > 0);
    assert_eq!(mac.answer(), QuitAnswer::Ready);
    assert_eq!(mac.closes(), 1);
}

#[test]
fn 更新して閉じるときは_区切りの後にコアが閉じるよう頼み_入れ替えは_1_度だけ() {
    static UPGRADED: AtomicUsize = AtomicUsize::new(0);
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), true);
    core.settings.update_on_quit = true;
    core.updater = Some(Arc::new(Updater::ready_for_test("9.9.9")));
    core.upgrader = |_, _| {
        UPGRADED.fetch_add(1, Ordering::SeqCst);
        true
    };
    let paused = core.agents[0].tx.clone();
    let scheduled = core.scheduled.clone();
    let mut mac = Mac::start(core);
    assert_eq!(mac.answer(), QuitAnswer::WaitPause);
    assert_eq!(mac.closes(), 0);
    paused.send(UiEvent::Paused).unwrap();
    mac.until("閉じる依頼", |mac| mac.closes() > 0);
    assert_eq!(mac.answer(), QuitAnswer::Ready);
    assert_eq!(mac.answer(), QuitAnswer::Leaving);
    assert_eq!((mac.closes(), UPGRADED.load(Ordering::SeqCst)), (1, 1));
    let resumes = scheduled.list(Some(&key)).into_iter();
    assert_eq!(resumes.filter(|left| left.by == By::Update).count(), 1);
}

#[test]
fn コアが答えなければ_上限の後に画面から終了でき_残ったプロセスを止める() {
    static STOPPED: AtomicUsize = AtomicUsize::new(0);
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_to_quit(dir.path(), false);
    core.update_relaunch = true;
    // 終わらない処理の代わり。
    core.relauncher = || {
        loop {
            std::thread::park();
        }
    };
    let mut mac = Mac::with_groups(core, || {
        STOPPED.fetch_add(1, Ordering::SeqCst);
    });
    let limit = Duration::from_millis(50);
    assert!(!mac.core.close_overdue(Duration::ZERO));
    mac.close();
    assert!(!mac.core.close_overdue(LIMIT));
    until("上限", || mac.core.close_overdue(limit));
    mac.core.wait_more();
    assert!(!mac.core.close_overdue(LIMIT));
    mac.frame();
    assert_eq!(mac.quit, []);
    assert!(mac.core.closing() && !mac.core.crashed());
    assert_eq!(mac.core.stop(limit), Stopped::Late);
    assert_eq!(STOPPED.load(Ordering::SeqCst), 1);
}

#[test]
fn コアが_panic_したら_操作を受けず_画面を起こして_残ったプロセスを止める() {
    static STOPPED: AtomicUsize = AtomicUsize::new(0);
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), false);
    core.update_relaunch = true;
    core.relauncher = || panic!("テストの panic");
    let mut mac = Mac::with_groups(core, || {
        STOPPED.fetch_add(1, Ordering::SeqCst);
    });
    mac.rename(&key, "renamed");
    mac.until("操作の反映", |mac| {
        mac.public.agents[0].name == "renamed"
    });
    let woken = mac.woken.load(Ordering::SeqCst);
    mac.close();
    until("panic", || {
        mac.core.crashed() && mac.woken.load(Ordering::SeqCst) > woken
    });
    // 答えはもう来ないので上限を待たない。
    assert!(mac.core.close_overdue(LIMIT));
    assert!(!mac.rename(&key, "late"));
    // 最後に公開した状態は読める。
    mac.frame();
    assert_eq!(mac.public.agents[0].name, "renamed");
    until("プロセスの停止", || {
        STOPPED.load(Ordering::SeqCst) > 0
    });
    assert_eq!(mac.core.stop(LIMIT), Stopped::Crashed);
}

fn draft(text: &str) -> crate::db::StoredDraft {
    crate::db::StoredDraft {
        kind: "channel".to_owned(),
        id: "general".to_owned(),
        channel: "general".to_owned(),
        text: text.to_owned(),
        images: Vec::new(),
        pastes: Vec::new(),
        quote: None,
        inserted: None,
    }
}

#[test]
fn 下書きの保存は_どちらが先に動いても_新しい内容が残る() {
    let limit = Duration::from_secs(5);
    for screen_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = db::path_in(dir.path());
        // コアと画面は別の接続で保存する。
        let (mut core_db, mut screen_db) = (Db::open(&path).unwrap(), Db::open(&path).unwrap());
        let order = SaveOrder::default();
        // コアに頼んだ後に画面で書き足した。
        let (old, new) = (order.number(), order.number());
        let mut by_core = || order.save(old, limit, || core_db.save_drafts(&[draft("前")]));
        let mut by_screen = || order.save(new, limit, || screen_db.save_drafts(&[draft("後")]));
        if screen_first {
            by_screen().unwrap();
            assert_eq!(by_core(), Err(NotSaved::Older));
        } else {
            by_core().unwrap();
            by_screen().unwrap();
        }
        let left = Db::open(&path).unwrap().load_drafts().unwrap();
        let texts: Vec<&str> = left.iter().map(|draft| draft.text.as_str()).collect();
        assert_eq!(texts, ["後"]);
    }
}

#[test]
fn 書けなかった保存は順番に数えず_相手が保存している間は上限まで待つ() {
    let order = SaveOrder::default();
    let (old, new) = (order.number(), order.number());
    let failed: Result<(), _> = order.save(new, Duration::ZERO, || Err("書けない"));
    assert_eq!(failed, Err(NotSaved::Failed("書けない")));
    let other = order.clone();
    // 相手が保存している間に、別のスレッドから保存する。
    let inside = order.save(old, Duration::ZERO, || {
        let done = std::thread::spawn(move || other.save(new, Duration::ZERO, || Ok::<_, ()>(())));
        Ok::<_, ()>(done.join().unwrap())
    });
    assert_eq!(inside.unwrap(), Err(NotSaved::Busy));
    // 保存の途中で panic しても次の保存はできる。
    let (broken, number) = (order.clone(), order.number());
    let crashed = std::thread::spawn(move || {
        let _ = broken.save(number, Duration::ZERO, || -> Result<(), ()> {
            panic!("テストの panic")
        });
    });
    assert!(crashed.join().is_err());
    assert_eq!(order.save(number, Duration::ZERO, || Ok::<_, ()>(1)), Ok(1));
}

#[cfg(unix)]
#[test]
fn 停止すると_送った操作を済ませ_cli_とコマンドを残さず_スレッドを終える() {
    // 止めるのはこのプロセスが起動した物すべてなので、別のプロセスで動かす（ほかのテストの分を止めない）。
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "core::tests::thread::スレッドの停止の本体",
            "--ignored",
        ])
        .env("TANACODE_STOP_TEST_DIR", dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let pid = std::fs::read_to_string(dir.path().join("command")).unwrap();
    let alive = std::process::Command::new("/bin/kill")
        .args(["-0", pid.trim()])
        .output()
        .unwrap();
    assert!(!alive.status.success(), "{pid}");
}

#[cfg(unix)]
#[test]
#[ignore = "「停止すると_送った操作を済ませ_cli_とコマンドを残さず_スレッドを終える」が別のプロセスで動かす"]
fn スレッドの停止の本体() {
    let dir = PathBuf::from(std::env::var_os("TANACODE_STOP_TEST_DIR").unwrap());
    let (core, key) = core_to_quit(&dir, false);
    core.background.use_test_shell();
    core.background.set_wakes(core.scheduled.clone());
    let live = core.agents[0].live.clone();
    let (_, epoch) = live.take();
    live.put(crate::provider::LiveProcess::Test, epoch);
    {
        let _entered = core.rt.enter();
        let command = "echo $$ > command; while :; do sleep 0.1; done";
        core.background.start(&key, command, None, &dir).unwrap();
    }
    until("コマンドの開始", || {
        std::fs::read_to_string(dir.join("command")).is_ok_and(|pid| !pid.trim().is_empty())
    });
    let order = core.draft_order.clone();
    let mut mac = Mac::with_groups(core, crate::tools::stop_all_groups);
    assert_eq!(mac.answer(), QuitAnswer::Ready);
    // 終了が決まった後は、新しい操作は行わず、下書きの保存だけを止める前に済ませる。
    mac.rename(&key, "late");
    let save = InputCommand::SaveDrafts {
        number: order.number(),
        drafts: vec![draft("最後")],
        returned: Vec::new(),
        written: true,
    };
    mac.core.request(Command::Input(save), Shown::default());
    assert_eq!(mac.core.stop(LIMIT), Stopped::Done);
    assert!(!live.is_open());
    let db = Db::open(&db::path_in(&dir)).unwrap();
    assert_ne!(db.agent(&key).unwrap().unwrap().name, "late");
    assert_eq!(db.load_drafts().unwrap()[0].text, "最後");
}
