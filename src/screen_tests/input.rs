//! 入力欄から送る側（段階 5 の C2）のテスト。

use super::composer::ComposerKey;
use super::tests::{
    attach_now, connect_review_prompt, ollama_app, shrink_app, store_with_mixed, workspace,
};
use super::*;
use crate::attachment::Image;
use crate::judge::Task;

const RETURNED: &str = "取り消した返信";

/// 下書きをデータベースに書く画面。
fn saving_app() -> (TanacodeApp, [String; 2], [tempfile::TempDir; 2]) {
    let (mut app, posts, dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    app.save_channel(0);
    (app, posts, [dir, data])
}

/// スレッド `root` への返信を予約し、チャンネルの見出しの一覧から取り消したのと同じ操作をする。
fn cancel_reply(app: &mut TanacodeApp, root: &str) {
    let now = store::now_secs();
    let channel = app.core.channels[0].id.clone();
    let post = app
        .core
        .scheduled
        .add_post(&channel, Some(root), RETURNED, &[], now + 600, now)
        .unwrap();
    app.cancel_scheduled_post(0, &post);
    assert!(app.core.scheduled.get_post(&post.id).is_none());
}

/// データベースに書いた、スレッド `root` の下書きの文。
fn saved(app: &TanacodeApp, root: &str) -> Option<String> {
    let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
    drafts
        .into_iter()
        .find(|draft| draft.kind == draft::KIND_THREAD && draft.id == root)
        .inspect(|draft| assert_eq!(draft.channel, app.core.channels[0].id))
        .map(|draft| draft.text)
}

#[test]
fn 別のスレッドを開いていても_取り消した文は予約先の下書きに入り_今の欄は変わらない() {
    let (mut app, [target, other], _dirs) = saving_app();
    app.open_thread(other.clone());
    app.thread_input = "別の返信の書きかけ".to_owned();
    cancel_reply(&mut app, &target);
    assert_eq!(app.thread_input, "別の返信の書きかけ");
    assert_eq!(saved(&app, &target).as_deref(), Some(RETURNED));
    assert_eq!(saved(&app, &other).as_deref(), Some("別の返信の書きかけ"));
    app.open_thread(target);
    assert_eq!(app.thread_input, RETURNED);
}

#[test]
fn スレッドを開いていないときに予約を取り消しても_文を予約先の下書きに保存する() {
    let (mut app, [target, other], _dirs) = saving_app();
    cancel_reply(&mut app, &target);
    assert_eq!(saved(&app, &target).as_deref(), Some(RETURNED));
    // ほかのスレッドを先に開いても、その欄には出さない
    app.open_thread(other);
    assert_eq!(app.thread_input, "");
    app.open_thread(target);
    assert_eq!(app.thread_input, RETURNED);
}

#[test]
fn 予約先に書きかけの下書きがあれば_取り消した文は後ろに足す() {
    let (mut app, [target, other], _dirs) = saving_app();
    app.open_thread(target.clone());
    app.thread_input = "書きかけ".to_owned();
    app.open_thread(other);
    cancel_reply(&mut app, &target);
    let expected = format!("書きかけ\n{RETURNED}");
    assert_eq!(app.thread_input, "");
    assert_eq!(saved(&app, &target).as_ref(), Some(&expected));
    app.open_thread(target);
    assert_eq!(app.thread_input, expected);
}

#[test]
fn 表示中の入力欄へ入れる文は_これまでどおりその欄の後ろに足す() {
    let (mut app, [root, _], _dirs) = saving_app();
    app.channel_input = "チャンネルの書きかけ".to_owned();
    app.insert_into_input("ページの文", Vec::new());
    assert_eq!(app.channel_input, "チャンネルの書きかけ\nページの文");
    app.open_thread(root.clone());
    app.thread_input = "返信の書きかけ".to_owned();
    app.insert_into_input("ページの文", Vec::new());
    assert_eq!(app.thread_input, "返信の書きかけ\nページの文");
    // 開いているスレッドへの予約を取り消したときも、その欄に足す
    cancel_reply(&mut app, &root);
    let expected = format!("返信の書きかけ\nページの文\n{RETURNED}");
    assert_eq!(app.thread_input, expected);
    assert_eq!(app.channel_input, "チャンネルの書きかけ\nページの文");
}

fn returned(place: InputPlace, at: Returned, files: ReturnedFiles) -> InputEffect {
    InputEffect::Return(Box::new(ReturnedInput {
        place,
        at,
        text: "戻す文".to_owned(),
        inserted: Some(vec![TextPart::quote("戻す文")]),
        pastes: vec!["戻すチップ".to_owned()],
        files,
        quote: Some(PostQuote::whole("戻す引用".to_owned())),
    }))
}

fn png(name: &str) -> Image {
    Image {
        name: name.to_owned(),
        media_type: "image/png",
        data: b"\x89PNG\r\n\x1a\nxx".to_vec(),
    }
}

/// 保存先 `dir` に画像を 1 つ置き、名前を返す。
fn stored_image(app: &mut TanacodeApp, dir: &Path) -> String {
    app.core.post_images_dir = Some(dir.to_path_buf());
    app.update_public();
    crate::post_image::save(dir, "queued-1", &[png("x.png")])
        .unwrap()
        .remove(0)
}

fn names(app: &TanacodeApp, key: &ComposerKey) -> Vec<String> {
    let images = app.attachments[key].iter();
    images
        .map(|item| item.image().unwrap().name.clone())
        .collect()
}

#[test]
fn 断った返信は_開いていないスレッドの書きかけの前に戻し_すぐ下書きに保存する() {
    for (at, text, pastes, images) in [
        (
            Returned::Front,
            "戻す文\n書きかけ",
            ["戻すチップ", "欄のチップ"],
            ["戻す.png", "欄.png"],
        ),
        (
            Returned::Back,
            "書きかけ\n戻す文",
            ["欄のチップ", "戻すチップ"],
            ["欄.png", "戻す.png"],
        ),
    ] {
        let (mut app, [target, other], _dirs) = saving_app();
        let key = ComposerKey::Thread(target.clone());
        app.open_thread(target.clone());
        app.thread_input = "書きかけ".to_owned();
        app.add_pastes(&key, vec!["欄のチップ".to_owned()]);
        app.attachments
            .insert(key.clone(), vec![png("欄.png").into()]);
        let kept = PostQuote::whole("欄の引用".to_owned());
        app.quotes.insert(key.clone(), kept.clone());
        app.open_thread(other);
        app.thread_input = "別の返信".to_owned();
        let place = InputPlace::Thread {
            channel: app.core.channels[0].id.clone(),
            root: target.clone(),
        };
        let files = ReturnedFiles::Held(vec![png("戻す.png").into()]);
        app.show_input_effect(returned(place, at, files));
        assert_eq!(app.thread_input, "別の返信");
        assert_eq!(saved(&app, &target).as_deref(), Some(text));
        assert_eq!(app.pastes[&key], pastes);
        assert_eq!(names(&app, &key), images);
        // 欄に別の引用があれば、そちらを残す。
        assert_eq!(app.quotes[&key], kept);
        assert_eq!(
            app.inserted_text[&key],
            Some(vec![TextPart::quote("戻す文")])
        );
        app.open_thread(target);
        assert_eq!(app.thread_input, text);
    }
}

#[test]
fn 一対一の会話に戻す文は_ほかの場所を開いていても欄に入り_下書きには保存しない() {
    let (mut app, _, _dirs) = saving_app();
    let store = tempfile::tempdir().unwrap();
    let stored = stored_image(&mut app, store.path());
    app.select_channel(0);
    let agent = app.core.agents[1].key.clone();
    app.agent_view_mut(1).input = "書きかけ".to_owned();
    let files = ReturnedFiles::Stored {
        names: vec![stored.clone(), "queued-none.png".to_owned()],
        image_names: vec!["元の名前.png".to_owned(), "消えた.png".to_owned()],
    };
    let place = InputPlace::Agent(agent.clone());
    app.show_input_effect(returned(place, Returned::Back, files));
    let key = ComposerKey::Agent(agent);
    assert_eq!(app.agent_view_mut(1).input, "書きかけ\n戻す文");
    assert_eq!(names(&app, &key), ["元の名前.png"]);
    assert_eq!(app.quotes[&key].post, "戻す引用");
    assert!(app.channel_input.is_empty());
    assert!(!store.path().join(&stored).exists());
    let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
    assert!(drafts.is_empty());
    // 開けなかった添付は、名前を知らせる。
    app.show_effects();
    let told = app.toasts.texts();
    assert!(
        told.iter().any(|text| text.contains("消えた.png")),
        "{told:?}"
    );
}

#[test]
fn 画像の写しは_下書きに保存できてから消す() {
    for fails in [false, true] {
        let (mut app, _, dirs) = saving_app();
        let store = tempfile::tempdir().unwrap();
        let stored = stored_image(&mut app, store.path());
        app.select_channel(0);
        if fails {
            let db = rusqlite::Connection::open(dirs[1].path().join("tanacode.db")).unwrap();
            db.execute_batch("DROP TABLE drafts").unwrap();
        }
        let id = app.core.channels[0].id.clone();
        let files = ReturnedFiles::Stored {
            names: vec![stored.clone()],
            image_names: Vec::new(),
        };
        let place = InputPlace::Channel(id.clone());
        app.show_input_effect(returned(place, Returned::Back, files));
        assert_eq!(app.channel_input, "戻す文");
        assert_eq!(app.attachments[&ComposerKey::Channel(id)].len(), 1);
        assert_eq!(store.path().join(&stored).exists(), fails);
        if !fails {
            let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
            assert_eq!((drafts.len(), drafts[0].images.len()), (1, 1));
            assert!(store.path().join(&drafts[0].images[0]).exists());
        }
    }
}

#[test]
fn 添付だけの予約を取り消しても_開いていないスレッドに空の下書きを作らない() {
    let mut drafts = draft::Drafts::default();
    let key = ComposerKey::Thread("root".to_owned());
    assert!(drafts.put(&key, Some("c".to_owned()), "", Returned::Front));
    assert!(!drafts.has_text(&key, "", ""));
    assert_eq!(drafts.channel_of(&key), Some("c"));
}

#[test]
fn 下書きに画像だけ書けなければ_写しを残し_次に書けたときに消す() {
    for by_effect in [true, false] {
        let (mut app, _, _dirs) = saving_app();
        let store = tempfile::tempdir().unwrap();
        let stored = stored_image(&mut app, store.path());
        app.select_channel(0);
        let id = app.core.channels[0].id.clone();
        let key = ComposerKey::Channel(id.clone());
        // 下書きの画像の名前に、書けない場所を指すリンクを置く。
        let elsewhere = tempfile::tempdir().unwrap();
        let (drafts, _) = draft_image_names(elsewhere.path(), &[png("x.png").into()]);
        let blocked = store.path().join(&drafts[0]);
        let nowhere = elsewhere.path().join("none/x.png");
        std::os::unix::fs::symlink(&nowhere, &blocked).unwrap();
        if by_effect {
            let files = ReturnedFiles::Stored {
                names: vec![stored.clone()],
                image_names: Vec::new(),
            };
            app.show_input_effect(returned(InputPlace::Channel(id), Returned::Back, files));
        } else {
            app.restore_attachments(key.clone(), std::slice::from_ref(&stored), &[]);
            app.save_drafts();
        }
        let images = |app: &TanacodeApp| {
            let saved = app.core.db.as_ref().unwrap().load_drafts().unwrap();
            saved[0].images.clone()
        };
        assert!(images(&app).is_empty());
        assert!(store.path().join(&stored).exists());
        assert_eq!(app.attachments[&key].len(), 1);
        // 書けなかったことは、書けるようになるまで 1 回だけ知らせる。
        let told = |app: &TanacodeApp| {
            let text = app.public.l.t("draft_images_failed");
            let toasts = app.toasts.texts();
            toasts.iter().filter(|toast| toast.contains(&text)).count()
        };
        assert_eq!(told(&app), 1);
        app.last_error.clear();
        std::os::unix::fs::symlink(&nowhere, &blocked).unwrap();
        app.save_drafts();
        assert_eq!(app.last_error, "");
        assert!(store.path().join(&stored).exists());
        // 書けなかった物は残していないので、次の保存で書ける。
        app.save_drafts();
        assert_eq!(images(&app), drafts);
        assert!(blocked.exists());
        assert!(!store.path().join(&stored).exists());
        // 一度書けた後にまた書けなければ、もう一度知らせる。
        assert_eq!(app.last_error, "");
        let mut other = png("y.png");
        other.data.push(0);
        let (drafts, _) = draft_image_names(elsewhere.path(), &[other.clone().into()]);
        std::os::unix::fs::symlink(&nowhere, store.path().join(&drafts[0])).unwrap();
        app.attachments.get_mut(&key).unwrap().push(other.into());
        app.save_drafts();
        let text = app.public.l.t("draft_images_failed");
        assert!(app.last_error.contains(&text), "{}", app.last_error);
    }
}

#[test]
fn 読み込んだ範囲より前のスレッドへの予約を取り消しても_下書きの一覧に出る() {
    let dir = workspace();
    let data = tempfile::tempdir().unwrap();
    let mut app = store_with_mixed(dir.path(), data.path(), 900);
    shrink_app(&mut app, 800);
    app.update_public();
    assert!(app.core.channels[0].find("p-7").is_none());
    cancel_reply(&mut app, "p-7");
    assert_eq!(saved(&app, "p-7").as_deref(), Some(RETURNED));
    let key = ComposerKey::Thread("p-7".to_owned());
    let channel = app.core.channels[0].id.clone();
    assert!(app.draft_places().contains(&(channel, key)));
}

#[test]
fn 画像でないファイルは_送る前の名前に戻し_表示中の欄の書きかけの前に文を戻す() {
    let (mut app, _, _dirs) = saving_app();
    let store = tempfile::tempdir().unwrap();
    app.core.post_images_dir = Some(store.path().to_path_buf());
    app.update_public();
    std::fs::write(store.path().join("scheduled-1~資料.pdf"), "x").unwrap();
    app.select_channel(0);
    app.channel_input = "書きかけ".to_owned();
    let id = app.core.channels[0].id.clone();
    let key = ComposerKey::Channel(id.clone());
    app.show_input_effect(InputEffect::Return(Box::new(ReturnedInput {
        place: InputPlace::Channel(id),
        at: Returned::Front,
        text: "戻す文".to_owned(),
        // 人が打った部分を分けられない文。
        inserted: None,
        pastes: Vec::new(),
        files: ReturnedFiles::Stored {
            names: vec!["scheduled-1~資料.pdf".to_owned()],
            image_names: Vec::new(),
        },
        quote: None,
    })));
    assert_eq!(app.channel_input, "戻す文\n書きかけ");
    assert_eq!(app.inserted_text[&key], None);
    let file = app.attachments[&key][0].file().unwrap();
    assert_eq!(file.name(), "資料.pdf");
    assert!(file.stored_name().starts_with("draft-"));
    assert!(store.path().join(file.stored_name()).exists());
    assert!(!store.path().join("scheduled-1~資料.pdf").exists());
    let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
    assert_eq!(drafts[0].images, [file.stored_name()]);
    assert_eq!(drafts[0].inserted, None);
}

/// つながるのを待つ間に加えた物は、押したときには無くても一緒に送る。送り直しをコアに移しても、押したときの物だけを
/// 送って、後から加えた物を欄から消さないようにする。
#[test]
fn 接続を待つ間に添えたファイルと引用は_送り直すときに一緒に送る() {
    let dir = workspace();
    let store = tempfile::tempdir().unwrap();
    let mut app = ollama_app(dir.path());
    app.core.post_images_dir = Some(store.path().to_path_buf());
    app.select_agent(0);
    let key = ComposerKey::Agent(app.agent().key.clone());
    app.wait_for_mcp("/mcp__github__pr_review 456");
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "メモ").unwrap();
    attach_now(&mut app, key.clone(), &[file]);
    let quote = PostQuote::whole("row".to_owned());
    app.quotes.insert(key.clone(), quote.clone());
    connect_review_prompt(&mut app);
    // 受け箱に入った物を見られるよう、別の作業中にする。
    app.agent_mut().busy = true;
    app.agent().tx.send(UiEvent::McpConnected).unwrap();
    app.handle_events(1.0);
    let waiting = &app.agent().inbox;
    assert_eq!(waiting.len(), 1, "{}", app.last_error);
    assert_eq!(waiting[0].images.len(), 1);
    assert_eq!(crate::core::of_delivery(&waiting[0]), Some(quote));
    assert!(app.shown_view().input.is_empty());
    assert!(!app.attachments.contains_key(&key) && !app.quotes.contains_key(&key));
}

#[test]
fn 過ぎた時刻の予約は断り_文と引用を入力欄に残す() {
    let dir = workspace();
    let mut app = ollama_app(dir.path());
    app.select_agent(0);
    let key = ComposerKey::Agent(app.agent().key.clone());
    let quote = PostQuote::whole("row".to_owned());
    app.quotes.insert(key.clone(), quote.clone());
    app.append_input(&key, "引いた文", Some(vec![TextPart::quote("引いた文")]));
    app.schedule_input(store::now_secs() - 1);
    assert_eq!(app.last_error, app.public.l.t("schedule_past"));
    assert!(app.core.scheduled.list(None).is_empty());
    assert_eq!(app.shown_view().input, "引いた文");
    assert_eq!(app.quotes.get(&key), Some(&quote));
    // 人が打っていない文だという記録も残し、送り直すときに人の文として扱わない。
    assert!(app.inserted_text.contains_key(&key));
}

/// 画面の操作と同じ道で頼み、結果まで反映します（コアを直接変えた後のテスト用）。
impl TanacodeApp {
    fn ask(&mut self, command: InputCommand) {
        self.update_public();
        self.request(Command::Input(command));
        self.show_effects();
    }

    pub(crate) fn cancel_queued(&mut self, index: usize, id: &str) {
        let agent = self.core.agents[index].key.clone();
        let key = ComposerKey::Agent(agent.clone());
        let attached = self.attachments.get(&key).map_or(0, Vec::len);
        self.ask(InputCommand::CancelQueued {
            agent,
            id: id.to_owned(),
            attached,
        });
    }

    pub(crate) fn release_typed(&mut self, index: usize) {
        self.on_core(|core| core.release_typed(index));
    }

    pub(crate) fn resume_interrupted(&mut self, index: usize) {
        self.on_core(|core| core.resume_interrupted(index));
    }
}

/// エージェント 1 に、時刻が先の予約を入れる。
fn planned(app: &mut TanacodeApp, by: By) -> String {
    let key = app.core.agents[1].key.clone();
    let now = store::now_secs();
    let message = app
        .core
        .scheduled
        .add(&key, "予約した文", now + 600, by, now);
    app.core.refresh_schedule_cache();
    message.unwrap().id
}

#[test]
fn 送った予約を古い一覧から取り消しても_文を入力欄に戻さない() {
    let (mut app, _, _dirs) = saving_app();
    let id = planned(&mut app, By::User);
    app.update_public();
    assert_eq!(app.snapshot().input.schedule.len(), 1);
    // 一覧に出した後に、時刻が来て送った。
    app.core.scheduled.remove(&id);
    app.ask(InputCommand::CancelScheduled { id });
    assert_eq!(app.agent_view_mut(1).input, "");
    assert!(app.snapshot().input.schedule.is_empty());
}

#[test]
fn 予約の取り消しを続けて頼んでも_人の文だけを_1_度だけ後ろに戻す() {
    let (mut app, _, _dirs) = saving_app();
    app.agent_view_mut(1).input = "書きかけ".to_owned();
    let id = planned(&mut app, By::User);
    for _ in 0..2 {
        app.ask(InputCommand::CancelScheduled { id: id.clone() });
    }
    assert_eq!(app.agent_view_mut(1).input, "書きかけ\n予約した文");
    // アプリやエージェントが入れた予約は、消すだけ。再開の予約なら、止めていた受け箱を動かす。
    for (by, resumes) in [(By::Agent, false), (By::Resume, true)] {
        let id = planned(&mut app, by);
        app.core.resume_inbox = false;
        app.ask(InputCommand::CancelScheduled { id });
        assert_eq!(app.core.resume_inbox, resumes);
    }
    assert_eq!(app.agent_view_mut(1).input, "書きかけ\n予約した文");
    assert!(app.core.scheduled.list(None).is_empty());
}

#[test]
fn 予約を過ぎた時刻へは移さず_理由を知らせる() {
    let (mut app, _, _dirs) = saving_app();
    let id = planned(&mut app, By::User);
    let before = app.core.scheduled.get(&id).unwrap().at;
    app.ask(InputCommand::MoveScheduled {
        id: id.clone(),
        at: store::now_secs() - 1,
    });
    assert_eq!(app.last_error, app.public.l.t("schedule_past"));
    assert_eq!(app.core.scheduled.get(&id).unwrap().at, before);
    app.ask(InputCommand::MoveScheduled {
        id,
        at: before + 60,
    });
    assert_eq!(app.snapshot().input.schedule[0].at, before + 60);
}

/// 公開した状態は古いことがある。押した後に次の作業が始まっていたら、その作業は止めない。
#[test]
fn 中断は_押したときに見えていた作業にだけ効く() {
    let (mut app, _, _dirs) = saving_app();
    let (handle, _token) = runtime::cancel_pair();
    let agent = &mut app.core.agents[1];
    agent.busy = true;
    agent.run_id = "次の作業".to_owned();
    agent.cancel = Some(handle);
    let key = agent.key.clone();
    let stop = |app: &mut TanacodeApp, run: &str| {
        app.ask(InputCommand::Stop {
            agent: key.clone(),
            run: run.to_owned(),
            held: false,
            at: 1.0,
        });
        app.core.agents[1].stopping()
    };
    assert!(!stop(&mut app, "前の作業"));
    assert!(!app.core.agents[1].stop_pressed);
    assert!(stop(&mut app, "次の作業"));
}

/// 送信と予約の結果まで反映する形（ほかのテストが使う）。
impl TanacodeApp {
    pub(crate) fn send(&mut self, now: f64) {
        self.update_public();
        self.send_input(now);
        self.show_effects();
    }

    pub(crate) fn schedule_input(&mut self, at: u64) {
        self.update_public();
        self.schedule_written(at);
        self.show_effects();
    }

    /// 入力欄の文 `text` が、MCP の接続を待っている形にします。
    pub(crate) fn wait_for_mcp(&mut self, text: &str) {
        let key = ComposerKey::Agent(self.agent().key.clone());
        self.shown_view_mut().input = text.to_owned();
        let written = self.written(&key);
        self.agent_mut().connect_wait = Some(Box::new(written));
        self.agent_mut().mcp_connecting = true;
        let rest = self.rest_of_input(&key);
        let body = text.to_owned();
        self.shown_view_mut().waiting_prompt = Some(WaitingPrompt { body, rest });
        self.update_public();
    }
}

/// コアの関数と画面の状態を、テストから位置で直接使う形。画面は使わない。
impl TanacodeApp {
    pub(in crate::app) fn agent_view(&self, index: usize) -> &AgentView {
        self.agent_views.of(&self.core.agents[index].key)
    }

    pub(in crate::app) fn shown_view(&self) -> &AgentView {
        self.agent_view(self.current())
    }

    pub(crate) fn start_run(
        &mut self,
        index: usize,
        item: ChatItem,
        prompt: Request,
        title_from: &str,
        task: Task,
        now: f64,
    ) -> Result<(), &'static str> {
        let shown = self.shown_at(now);
        self.on_core(|core| core.start_run(index, item, prompt, title_from, task, &shown))
    }

    pub(crate) fn typed_resource_mentions(
        &mut self,
        index: usize,
        body: &str,
    ) -> Vec<crate::mcp::ResourceMention> {
        self.on_core(|core| core.typed_resource_mentions(index, body))
    }

    pub(crate) fn mark_run_quote(&mut self, index: usize, quote: Option<PostQuote>) {
        self.on_core(|core| core.mark_run_quote(index, quote));
    }

    pub(crate) fn open_request(
        &mut self,
        index: usize,
        request: &mut Request,
        quotes: Vec<crate::handover::Quoted>,
    ) {
        self.on_core(|core| core.open_request(index, request, quotes));
    }

    pub(crate) fn connect_mcp_on_open(&mut self, index: usize) {
        self.on_core(|core| core.connect_mcp_on_open(index));
    }

    /// 選んでいるエージェントの作業を中断します。
    pub(crate) fn cancel(&mut self) {
        self.cancel_agent(self.current());
    }
}

#[test]
fn アーカイブしたエージェントへの送信と予約は断り_書いた物を入力欄に戻す() {
    for schedules in [false, true] {
        let dir = workspace();
        let mut app = ollama_app(dir.path());
        app.select_agent(0);
        let key = ComposerKey::Agent(app.agent().key.clone());
        app.append_input(&key, "引いた文", Some(vec![TextPart::quote("引いた文")]));
        app.add_pastes(&key, vec!["チップ".to_owned()]);
        app.attachments
            .insert(key.clone(), vec![png("絵.png").into()]);
        let quote = PostQuote::whole("row".to_owned());
        app.quotes.insert(key.clone(), quote.clone());
        app.agent_mut().archived = true;
        if schedules {
            app.schedule_input(store::now_secs() + 600);
        } else {
            app.send(1.0);
        }
        assert_eq!(app.last_error, app.public.l.t("send_archived"));
        assert!(!app.agent().busy && app.agent().inbox.is_empty());
        assert!(app.core.scheduled.list(None).is_empty());
        assert_eq!(app.shown_view().input, "引いた文");
        assert_eq!(app.pastes[&key], ["チップ"]);
        assert_eq!(names(&app, &key), ["絵.png"]);
        assert_eq!(app.quotes[&key], quote);
        // 人が打っていない文だという記録も残る。
        let inserted = Some(vec![TextPart::quote("引いた文")]);
        assert_eq!(app.inserted_text[&key], inserted);
        // 断られた後は、続けて送れる。
        assert!(app.in_flight.is_empty());
    }
}

/// コアの返事は次のフレームで届く。待つ間に書いた文は混ぜず、同じ文を 2 度送らない。
#[test]
fn 送信の結果を待つ間は次を送らず_その間に書いた文は残す() {
    for refused in [false, true] {
        let dir = workspace();
        let mut app = ollama_app(dir.path());
        app.select_agent(0);
        app.agent_mut().busy = true;
        app.agent_mut().archived = refused;
        app.update_public();
        app.shown_view_mut().input = "1 つ目".to_owned();
        app.send_input(1.0);
        assert_eq!(app.shown_view().input, "", "すぐ次を書ける");
        // 結果が届く前に続けて押しても、何も送らない。
        app.send_input(1.0);
        app.shown_view_mut().input = "次の文".to_owned();
        app.send_input(1.0);
        app.schedule_written(store::now_secs() + 600);
        assert_eq!(app.shown_view().input, "次の文");
        assert!(app.core.scheduled.list(None).is_empty());
        app.show_effects();
        let sent: Vec<&str> = app.agent().inbox.iter().map(|d| d.text.as_str()).collect();
        if refused {
            assert!(sent.is_empty());
            assert_eq!(app.shown_view().input, "1 つ目\n次の文");
        } else {
            assert_eq!(sent, ["1 つ目"]);
            assert_eq!(app.shown_view().input, "次の文");
            app.send(2.0);
            assert_eq!(app.agent().inbox.len(), 2);
        }
    }
}

#[test]
fn つなげない間は_mcp_の接続を頼み続けず_描き直しも続けない() {
    let (mut app, _, _dir) = super::app();
    // 接続が無いので、つなぎ始められない。
    app.core.settings.connections.clear();
    app.core.agents[1].connection = None;
    app.select_agent(1);
    app.show_view(View::Agent(1));
    let mut harness = frames(app);
    harness.run_steps(4);
    let asked = harness.state().mcp_asked;
    let before = Arc::clone(&harness.state().public);
    harness.run_steps(3);
    assert!(Arc::ptr_eq(&before, &harness.state().public));
    assert_eq!(harness.state().mcp_asked, asked);
    assert!(!harness.state().core.agents[1].mcp_connecting);
}

/// 結果を待つ間に別の文を下書きに保存しても、送っている物を失わず、添付の写しも片付けない。
#[test]
fn 投稿の結果を待つ間の下書きには_送っている物も含め_断られたら_1_つずつ戻る() {
    for refused in [false, true] {
        let (mut app, [root, _], _dirs) = saving_app();
        let store = tempfile::tempdir().unwrap();
        app.core.post_images_dir = Some(store.path().to_path_buf());
        app.update_public();
        let channel = app.core.channels[0].id.clone();
        app.open_thread(root.clone());
        let key = ComposerKey::Thread(root.clone());
        let place = InputPlace::Thread {
            channel,
            root: root.clone(),
        };
        // 欄に添えたファイル。下書きが、保存先の写しを指している。
        std::fs::write(store.path().join("draft-1~資料.pdf"), "x").unwrap();
        let file = crate::post_file::Copying::stored(store.path(), "draft-1~資料.pdf").unwrap();
        app.attachments
            .insert(key.clone(), vec![attach::Attachment::File(file)]);
        app.thread_input = "送る文".to_owned();
        app.save_drafts();
        let items = app.attachments.remove(&key).unwrap();
        let written = app.take_input(&key, items);
        assert!(app.thread_input.is_empty());
        // 結果が届く前に、次の文を書いて保存した。
        app.thread_input = "次の文".to_owned();
        app.save_drafts();
        assert_eq!(saved(&app, &root).as_deref(), Some("送る文\n次の文"));
        assert!(store.path().join("draft-1~資料.pdf").exists());
        if refused {
            app.show_input_effect(InputEffect::Return(Box::new(ReturnedInput {
                place: place.clone(),
                at: Returned::Front,
                text: written.body,
                inserted: written.inserted,
                pastes: written.pastes,
                files: ReturnedFiles::Held(written.items),
                quote: written.quote,
            })));
        }
        app.show_input_effect(InputEffect::Sent(place));
        assert!(app.in_flight.is_empty());
        let expected = if refused {
            "送る文\n次の文"
        } else {
            "次の文"
        };
        assert_eq!(app.thread_input, expected);
        assert_eq!(saved(&app, &root).as_deref(), Some(expected));
        assert_eq!(
            app.attachments.get(&key).map_or(0, Vec::len),
            usize::from(refused)
        );
        assert_eq!(store.path().join("draft-1~資料.pdf").exists(), refused);
    }
}

const REVIEW: &str = "/mcp__github__pr_review 456";

/// 接続を待つ文 [`REVIEW`] がある画面。
fn waiting_app(dir: &Path) -> (TanacodeApp, ComposerKey) {
    let mut app = ollama_app(dir);
    app.select_agent(0);
    connect_review_prompt(&mut app);
    app.wait_for_mcp(REVIEW);
    let key = ComposerKey::Agent(app.agent().key.clone());
    (app, key)
}

/// 画面が欄の変更を伝える前に、接続の終わりと送り直しがコアで進んだ形。
fn resend_first(app: &mut TanacodeApp) {
    let mut shown = app.shown_at(2.0);
    app.on_core(|core| {
        core.apply_event(0, UiEvent::McpConnected, &mut shown);
        core.resend_connected(&shown);
    });
}

#[test]
fn 接続を待つ文を予約したら_つながっても予約とは別に送らない() {
    let dir = workspace();
    let (mut app, _) = waiting_app(dir.path());
    app.schedule_input(store::now_secs() + 600);
    assert_eq!(app.core.scheduled.list(None).len(), 1);
    app.finish_mcp_connect(0, 2.0);
    assert!(!app.agent().busy && app.agent().inbox.is_empty());
}

#[test]
fn 接続を待つ文を作業中にもう一度送ったら_つながっても受け箱に_2_件目を積まない() {
    let dir = workspace();
    let (mut app, _) = waiting_app(dir.path());
    app.agent_mut().busy = true;
    app.send(1.0);
    assert_eq!(app.agent().inbox.len(), 1);
    app.finish_mcp_connect(0, 2.0);
    assert_eq!(app.agent().inbox.len(), 1);
}

#[test]
fn 送信の結果を待つ間に次の文を書いたら_接続を待つのをやめて両方の文を残す() {
    let (mut app, _dir) = {
        let dir = workspace();
        (ollama_app(dir.path()), dir)
    };
    app.select_agent(0);
    app.agent_mut().mcp_connecting = true;
    app.update_public();
    app.shown_view_mut().input = REVIEW.to_owned();
    app.send_input(1.0);
    app.shown_view_mut().input = "次の文".to_owned();
    app.show_effects();
    assert!(app.agent().connect_wait.is_some());
    connect_review_prompt(&mut app);
    app.update_public();
    app.finish_mcp_connect(0, 2.0);
    assert!(!app.agent().busy && app.agent().inbox.is_empty());
    assert_eq!(app.shown_view().input, format!("{REVIEW}\n次の文"));
}

#[test]
fn 送り直しと同時に加えた物は_欄に残す() {
    for rewritten in [false, true] {
        let dir = workspace();
        let (mut app, key) = waiting_app(dir.path());
        app.attachments
            .insert(key.clone(), vec![png("前.png").into()]);
        app.add_pastes(&key, vec!["前".to_owned()]);
        app.sync_waiting_prompt();
        // ここから後は、コアに伝わる前の変更。
        // 送った物と同じ画像とチップも、後から加えた分は残す。
        let added = ["前.png", "後.png"].map(|name| png(name).into());
        app.attachments.get_mut(&key).unwrap().extend(added);
        app.add_pastes(&key, vec!["前".to_owned(), "後".to_owned()]);
        let quote = PostQuote::whole("row".to_owned());
        app.quotes.insert(key.clone(), quote.clone());
        if rewritten {
            app.shown_view_mut().input.push('7');
        }
        resend_first(&mut app);
        assert!(app.agent().busy, "{}", app.last_error);
        let left = if rewritten {
            "/mcp__github__pr_review 4567"
        } else {
            ""
        };
        assert_eq!(app.shown_view().input, left);
        assert_eq!(names(&app, &key), ["前.png", "後.png"]);
        assert_eq!(app.pastes[&key], ["前", "後"]);
        assert_eq!(app.quotes[&key], quote);
    }
}

/// 小さな画像は保存先に写さないので、画像に変えずに送ると、ファイルが無くて断られる。
#[test]
fn 接続と同じ回に読み終えた画像も_画像として送り直す() {
    let dir = workspace();
    let (mut app, key) = waiting_app(dir.path());
    let source = crate::post_file::Source::Bytes(png("絵.png").data);
    let file = crate::post_file::Copying::start(None, "絵.png", source, || {}).unwrap();
    app.attachments
        .insert(key.clone(), vec![attach::Attachment::File(file.clone())]);
    let started = std::time::Instant::now();
    while file.state() != crate::post_file::State::Ready {
        assert!(started.elapsed().as_secs() < 30, "読み終わらない");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    app.finish_mcp_connect(0, 2.0);
    assert!(app.agent().busy, "{}", app.last_error);
    assert!(app.shown_view().input.is_empty());
    assert!(!app.attachments.contains_key(&key));
}

/// スマホへの公開は送り直しより前に済んでいるので、次の回をすぐ頼む。
#[test]
fn 送り直したら_すぐ次の回を頼む() {
    let dir = workspace();
    let (mut app, _) = waiting_app(dir.path());
    let mut shown = app.shown_at(2.0);
    app.core.take_wait();
    app.core.apply_event(0, UiEvent::McpConnected, &mut shown);
    app.core.resend_connected(&shown);
    assert_eq!(app.core.take_wait(), Some(std::time::Duration::ZERO));
}

#[test]
fn 投稿の結果を待つ間にチャンネルを削除したら_送っている物も下書きに残さない() {
    let (mut app, [root, _], _dirs) = saving_app();
    let channel = app.core.channels[0].id.clone();
    app.open_thread(root.clone());
    let key = ComposerKey::Thread(root.clone());
    app.thread_input = "送る文".to_owned();
    let written = app.take_input(&key, Vec::new());
    assert_eq!(written.body, "送る文");
    app.save_drafts();
    assert_eq!(saved(&app, &root).as_deref(), Some("送る文"));
    app.forget_channel_drafts(&channel);
    assert!(app.in_flight.is_empty());
    assert_eq!(saved(&app, &root), None);
}

/// 引用した行の中身は、公開した会話から作ってもコアと同じ。ほかの会話へ移った直後は、公開するまで出さない。
#[test]
fn 入力欄と順番待ちの引用は_公開した会話からコアと同じ中身を出す() {
    let dir = workspace();
    let mut app = ollama_app(dir.path());
    app.select_agent(0);
    let key = app.agent().key.clone();
    app.agent_mut()
        .items
        .push(ChatItem::User("元の文".to_owned()));
    let id = app.agent_mut().item_id(0);
    app.update_public();
    for quote in [PostQuote::whole(id), PostQuote::whole("無い行".to_owned())] {
        let shown = app.public.entry_quote_view(&key, &quote).unwrap();
        let core = app.core.entry_quote_view(0, &quote);
        let l = &app.public.l;
        assert_eq!(shown.boxed_label(l), core.boxed_label(l));
        assert_eq!(shown.author, core.author);
    }
    assert!(
        app.public
            .entry_quote_view("いない", &PostQuote::whole("x".to_owned()))
            .is_none()
    );
}
