//! 終了の間の入力と、コアが動いていないときの画面のテスト。

use super::*;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, ViewportCommand};
use egui_kittest::kittest::Queryable;

fn key(key: Key, pressed: bool) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn button(pressed: bool) -> Event {
    Event::PointerButton {
        pos: Pos2::new(10.0, 10.0),
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// 編集できる入力を一通り。
fn typed() -> RawInput {
    RawInput {
        events: vec![
            Event::PointerMoved(Pos2::new(10.0, 10.0)),
            button(true),
            button(false),
            key(Key::A, true),
            Event::Text("a".to_owned()),
            Event::Paste("貼り付け".to_owned()),
            Event::Cut,
            Event::Ime(egui::ImeEvent::Commit("変換".to_owned())),
            key(Key::A, false),
        ],
        ..RawInput::default()
    }
}

/// 終了してよいと決まった後、実際に閉じるまでに編集すると、保存した後の内容が失われる。
#[test]
fn 終了が決まったら_閉じるまで入力を受けず_離したことだけを伝える() {
    let (mut app, _, _dir) = app();
    let mut input = typed();
    app.hold_events(&mut input);
    assert_eq!(input.events, typed().events);
    assert_eq!(
        app.core.request_quit(0.0, &Default::default()),
        QuitAnswer::Ready
    );
    app.update_public();
    app.hold_events(&mut input);
    let [moved, released, key_up] = &input.events[..] else {
        panic!("{:?}", input.events);
    };
    assert_eq!(*moved, Event::PointerMoved(Pos2::new(10.0, 10.0)));
    assert_eq!(*key_up, key(Key::A, false));
    // 押していたボタンの上で離したことにしない。
    let Event::PointerButton { pos, pressed, .. } = released else {
        panic!("{released:?}");
    };
    assert!(!pressed && pos.x < 0.0 && pos.y < 0.0);
}

#[test]
fn 終了が決まった後の操作は_下書きの保存のほかは行わない() {
    let (mut app, _, _dir) = app();
    let agent = app.core.agents[1].key.clone();
    let rename = |name: &str| {
        Command::Talk(TalkCommand::Rename {
            agent: agent.clone(),
            name: name.to_owned(),
        })
    };
    app.request(rename("before"));
    assert_eq!(app.core.agents[1].name, "before");
    assert_eq!(
        app.core.request_quit(0.0, &Default::default()),
        QuitAnswer::Ready
    );
    app.request(rename("after"));
    assert_eq!(app.core.agents[1].name, "before");
}

/// コアを専用のスレッドで動かし、本物と同じ順（入力の受け取り、描かずに進める処理、描画）で進める画面。
struct Window {
    harness: Harness<'static, TanacodeApp>,
    data: tempfile::TempDir,
    _dir: tempfile::TempDir,
}

impl Window {
    /// `prepare` は、スレッドに渡す前に行うこと。
    fn open(prepare: impl FnOnce(&mut TanacodeApp)) -> Self {
        let (small, _, dir) = app();
        let data = tempfile::tempdir().unwrap();
        let settings = Settings::clone(&small.core.settings);
        let place = Some(data.path().to_path_buf());
        let mut app = TanacodeApp::with_store(&egui::Context::default(), settings, true, place);
        app.invite_new_agent(0, None, Some("a".to_owned()));
        app.select_channel(0);
        app.update_public();
        let mut harness = frames(app);
        harness.run_steps(2);
        let ctx = harness.ctx.clone();
        let app = harness.state_mut();
        app.ctx = ctx;
        prepare(app);
        app.run_core_on_thread(|| {}).unwrap();
        Self {
            harness,
            data,
            _dir: dir,
        }
    }

    fn app(&mut self) -> &mut TanacodeApp {
        self.harness.state_mut()
    }

    /// 1 フレーム進め、ウィンドウへの指示を返す。
    fn frame(&mut self, close: bool, events: Vec<Event>) -> Vec<ViewportCommand> {
        let mut input = RawInput {
            events,
            ..RawInput::default()
        };
        self.app().hold_events(&mut input);
        let next = self.harness.input_mut();
        next.events = input.events;
        if close {
            let root = next.viewports.entry(egui::ViewportId::ROOT).or_default();
            root.events.push(egui::ViewportEvent::Close);
        }
        self.harness.step();
        let output = &self.harness.output().viewport_output;
        let root = output.get(&egui::ViewportId::ROOT);
        root.map(|root| root.commands.clone()).unwrap_or_default()
    }

    /// `done` が真になるまで進め、その間の指示を返す。
    fn until(
        &mut self,
        what: &str,
        mut done: impl FnMut(&TanacodeApp, &[ViewportCommand]) -> bool,
    ) -> Vec<ViewportCommand> {
        let mut commands = Vec::new();
        crate::test_wait::until(what, || {
            commands.extend(self.frame(false, Vec::new()));
            done(self.harness.state(), &commands)
        });
        commands
    }

    fn until_close(&mut self) {
        self.until("閉じる指示", |_, commands| {
            commands.contains(&ViewportCommand::Close)
        });
    }

    /// 閉じる要求を送り、いったん止まることを確かめる。
    fn close(&mut self) {
        let commands = self.frame(true, Vec::new());
        assert!(commands.contains(&ViewportCommand::CancelClose));
        assert!(!commands.contains(&ViewportCommand::Close));
    }

    /// `label` のボタンを押し、押した間の指示を返す。
    fn press(&mut self, label: &str) -> Vec<ViewportCommand> {
        self.frame(false, Vec::new());
        let at = self.harness.get_by_label(label).rect().center();
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let events = [Event::PointerMoved(at), button(true), button(false)];
        let mut commands = Vec::new();
        for event in events {
            commands.extend(self.frame(false, vec![event]));
        }
        commands
    }

    fn write(&mut self, text: &str) {
        text.clone_into(&mut self.app().channel_input);
    }

    /// 閉じる前に保存した下書き。
    fn drafts(&self) -> Vec<String> {
        let db = Db::open(&db::path_in(self.data.path())).unwrap();
        let drafts = db.load_drafts().unwrap();
        drafts.into_iter().map(|draft| draft.text).collect()
    }

    /// ファイルを開き、保存していない編集をする。
    fn edit_file(&mut self) -> PathBuf {
        let root = self.data.path().to_path_buf();
        let path = root.join("draft.txt");
        std::fs::write(&path, "one\n").unwrap();
        let app = self.app();
        app.editor.open(&root, &path);
        app.editor.replace_text_for_test(0, "two\n");
        path
    }

    /// 次に閉じる要求を受けたときに、コアを panic させる。
    fn crash(&mut self) {
        let app = self.app();
        app.core
            .close(Default::default(), Box::new(|_| panic!("テストの panic")));
        crate::test_wait::until("panic", || self.app().core.crashed());
    }
}

/// 閉じる要求を続けて送っても、閉じる指示は 1 度だけで、間に打った文は受けない。
#[test]
fn スレッドで動くコアが答えてから閉じ_間の入力を受けず_下書きを残す() {
    let mut window = Window::open(|_| {});
    window.write("書きかけ");
    window.close();
    window.frame(true, typed().events);
    window.until_close();
    assert!(window.app().public.leaving);
    // 答えの後から実際に閉じるまで。
    let mut input = typed();
    window.app().hold_events(&mut input);
    assert!(!input.events.iter().any(|event| matches!(
        event,
        Event::Text(_) | Event::Paste(_) | Event::Ime(_) | Event::Key { pressed: true, .. }
    )));
    let commands = window.frame(true, Vec::new());
    assert!(!commands.contains(&ViewportCommand::CancelClose));
    assert_eq!(window.app().channel_input, "書きかけ");
    assert_eq!(window.drafts(), ["書きかけ"]);
}

#[test]
fn 作業中なら入力を戻して確認を出し_止めて閉じると保存してから閉じる() {
    let mut window = Window::open(|app| app.core.agents[1].busy = true);
    window.write("書きかけ");
    window.close();
    window.until("作業中の確認", |app, _| app.quit_busy_dialog);
    let mut input = typed();
    window.app().hold_events(&mut input);
    assert_eq!(input.events, typed().events);
    let label = window.app().public.l.t("quit_busy_confirm");
    assert!(window.press(&label).contains(&ViewportCommand::Close));
    window.close();
    window.until_close();
    assert_eq!(window.drafts(), ["書きかけ"]);
}

#[test]
fn 片付けを待つ間は入力でき_終わるとコアが閉じるよう頼む() {
    let mut finish = None;
    let mut window = Window::open(|app| {
        app.core.cleaning_worktrees.insert("gone".to_owned());
        finish = Some(app.core.worktree_cleanups.0.clone());
    });
    window.close();
    let waiting = window.app().public.l.t("worktree_cleaning_quit");
    let commands = window.until("片付けの知らせ", |app, _| {
        app.toasts.texts().iter().any(|text| **text == waiting)
    });
    assert!(!commands.contains(&ViewportCommand::Close));
    assert!(!window.app().core.closing());
    window.write("待つ間に書いた文");
    finish
        .unwrap()
        .send(("gone".to_owned(), crate::core::CleanupOutcome::InUse))
        .unwrap();
    crate::wake::wake_core();
    window.until_close();
    // 頼まれた閉じる要求が届く。
    window.close();
    window.until_close();
    assert_eq!(window.drafts(), ["待つ間に書いた文"]);
}

#[test]
fn アップデートの区切りを待った後に_コアの頼みで閉じ_起動し直しは_1_度だけ() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static RELAUNCHED: AtomicUsize = AtomicUsize::new(0);
    let mut events = None;
    let mut window = Window::open(|app| {
        app.core.relauncher = || {
            RELAUNCHED.fetch_add(1, Ordering::SeqCst);
            true
        };
        app.core.agents[1].busy = true;
        events = Some(app.core.agents[1].tx.clone());
    });
    window.write("書きかけ");
    window
        .app()
        .begin_update_wait(0.0, crate::update_wait::AfterWait::Restart);
    window.until("待ち合わせ", |app, _| app.public.update_wait.is_some());
    events.unwrap().send(UiEvent::Finished).unwrap();
    window.until_close();
    window.close();
    window.until_close();
    window.frame(true, Vec::new());
    assert_eq!(RELAUNCHED.load(Ordering::SeqCst), 1);
    assert_eq!(window.drafts(), ["書きかけ"]);
}

/// コアが答えない様子にし、答えを待つ上限を過ぎさせる。
fn stuck() -> Window {
    let mut window = Window::open(|app| {
        app.core.relauncher = || {
            loop {
                std::thread::park();
            }
        };
        app.core.update_relaunch = true;
    });
    window.write("書きかけ");
    window.close();
    window.frame(false, Vec::new());
    window.app().core.pretend_waited(crate::core::CLOSE_WAIT);
    window.frame(false, Vec::new());
    window
}

#[test]
fn コアが答えなければ_待つか終了するかを選べ_下書きを残して閉じる() {
    let mut window = stuck();
    let l = window.app().public.l.clone();
    window.harness.get_by_label(&l.t("core_late_title"));
    // 待つと、また上限まで入力を受けない。
    window.press(&l.t("core_wait"));
    window.frame(false, Vec::new());
    let title = l.t("core_late_title");
    assert!(window.harness.query_by_label(&title).is_none());
    assert!(window.app().core.closing());
    window.app().core.pretend_waited(crate::core::CLOSE_WAIT);
    let commands = window.press(&l.t("core_quit"));
    assert!(commands.contains(&ViewportCommand::Close));
    // 閉じる要求は、もう止めない。
    let commands = window.frame(true, Vec::new());
    assert!(!commands.contains(&ViewportCommand::CancelClose));
    assert_eq!(window.drafts(), ["書きかけ"]);
}

#[test]
fn コアが_panic_したら_届いていた文も下書きに残し_保存していないファイルを確かめてから閉じる() {
    let mut window = Window::open(|app| {
        let channel = app.core.channels[0].id.clone();
        let returned = ReturnedInput {
            place: InputPlace::Channel(channel),
            at: Returned::Back,
            text: "戻った文".to_owned(),
            inserted: Some(Vec::new()),
            pastes: Vec::new(),
            files: ReturnedFiles::Held(Vec::new()),
            quote: None,
        };
        let effect = InputEffect::Return(Box::new(returned));
        app.core.ask_screen(Effect::Input(effect));
    });
    window.write("書きかけ");
    let file = window.edit_file();
    window.crash();
    let commands = window.frame(true, Vec::new());
    assert!(commands.contains(&ViewportCommand::CancelClose));
    let drafts = window.drafts();
    assert_eq!(drafts.len(), 1);
    assert!(
        drafts[0].contains("書きかけ") && drafts[0].contains("戻った文"),
        "{drafts:?}"
    );
    let l = window.app().public.l.clone();
    window.harness.get_by_label(&l.t("core_crashed_title"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
    let commands = window.press(&l.t("quit_save_all"));
    assert!(commands.contains(&ViewportCommand::Close));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
    let commands = window.frame(true, Vec::new());
    assert!(!commands.contains(&ViewportCommand::CancelClose));
}

#[test]
fn コアが_panic_した後は_編集したファイルが無ければすぐ閉じられる() {
    let mut window = Window::open(|_| {});
    window.crash();
    let commands = window.frame(false, Vec::new());
    assert!(!commands.contains(&ViewportCommand::Close));
    let quit = window.app().public.l.t("core_quit");
    assert!(window.press(&quit).contains(&ViewportCommand::Close));
}
