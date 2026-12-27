//! 画面の操作で起きた不具合の再現テスト（Esc の行き先・会話の読み位置・通知とブラウザの重なり・画面の言語・
//! エージェントが 0 件の画面）。

use super::*;
use egui_kittest::{
    Harness,
    kittest::{NodeT, Queryable},
};

fn connection(kind: ProviderKind) -> ConnectionProfile {
    ConnectionProfile {
        id: kind.id().to_owned(),
        name: kind.label().to_owned(),
        kind,
        base_url: "https://example.invalid/v1".to_owned(),
        claude_dir: String::new(),
        color: crate::settings::ProfileColor::default(),
        remote_control: false,
        cli_mcp: false,
        server: Default::default(),
    }
}

/// チャンネルが 1 つあり、エージェントの会話を開いた画面。
fn app(is_ja: bool) -> (TanacodeApp, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        provider: Some(ProviderKind::Compatible.id().to_owned()),
        connections: vec![connection(ProviderKind::Compatible)],
        model: Some("example-model".to_owned()),
        workspace: Some(dir.path().to_path_buf()),
        ..Settings::default()
    };
    let mut app = TanacodeApp::with_settings(&egui::Context::default(), settings, is_ja);
    app.select_agent(0);
    (app, dir)
}

/// 作業中の会話を開いた画面。
fn busy_app() -> (TanacodeApp, tempfile::TempDir) {
    let (mut app, dir) = app(true);
    let agent = app.agent_mut();
    agent.items.push(ChatItem::User("調べて".to_owned()));
    agent.busy = true;
    agent.run_started = Some(0.0);
    agent.cancel = Some(runtime::cancel_pair().0);
    app.update_public();
    (app, dir)
}

fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(
            |ui, app: &mut TanacodeApp| {
                app.update_public();
                app.tick(ui.input(|input| input.time));
                app.draw_published(ui);
                app.toasts_area(ui.ctx());
            },
            app,
        );
    harness.run_steps(3);
    harness
}

fn press_escape(harness: &mut Harness<'static, TanacodeApp>) {
    harness.key_press(egui::Key::Escape);
    harness.run_steps(2);
}

fn stopping(harness: &Harness<'static, TanacodeApp>) -> bool {
    harness.state().agent().stopping()
}

#[test]
fn ダイアログを閉じる_esc_では作業を止めず_次の_esc_で止める() {
    let (mut app, _dir) = busy_app();
    app.open_settings(SettingsPage::Connections);
    let mut harness = harness(app);
    press_escape(&mut harness);
    assert!(harness.state().settings_page.is_none());
    assert!(!stopping(&harness));
    press_escape(&mut harness);
    assert!(stopping(&harness));
}

#[test]
fn メニューを閉じる_esc_では作業を止めない() {
    let (app, _dir) = busy_app();
    let label = app.core.l.t("added_folders_tip");
    let mut harness = harness(app);
    harness.get_by_label(&label).click();
    harness.run_steps(3);
    assert!(egui::Popup::is_any_open(&harness.ctx));
    press_escape(&mut harness);
    assert!(!egui::Popup::is_any_open(&harness.ctx));
    assert!(!stopping(&harness));
}

#[test]
fn 名前を変更する欄はフォーカスを受け取り_esc_は欄だけを閉じる() {
    let (app, _dir) = busy_app();
    let rename = app.core.l.t("rename");
    let mut harness = harness(app);
    harness.get_by_label(&rename).click();
    harness.run_steps(3);
    assert!(harness.state().renaming.is_some());
    assert!(harness.ctx.memory(|memory| memory.focused()).is_some());
    press_escape(&mut harness);
    assert!(harness.state().renaming.is_none());
    assert!(!stopping(&harness));
}

#[test]
fn 日本語入力の変換を取り消す_esc_では作業を止めない() {
    let (app, _dir) = busy_app();
    let mut harness = harness(app);
    let preedit = |text: &str| {
        egui::Event::Ime(egui::ImeEvent::Preedit {
            text: text.to_owned(),
            active_range_chars: None,
        })
    };
    harness.event(preedit("か"));
    harness.run_steps(1);
    // 変換中の Esc。
    press_escape(&mut harness);
    assert!(!stopping(&harness));
    // 変換の取り消しと Esc が同じフレームに届く。
    harness.input_mut().events.extend([
        preedit(""),
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    harness.run_steps(1);
    harness.key_up(egui::Key::Escape);
    harness.run_steps(1);
    assert!(!stopping(&harness));
    press_escape(&mut harness);
    assert!(stopping(&harness));
}

#[test]
fn ほかのアプリから戻って残っていた変換を取り消す_esc_では作業を止めない() {
    let (app, _dir) = busy_app();
    let mut harness = harness(app);
    let preedit = |text: &str| {
        egui::Event::Ime(egui::ImeEvent::Preedit {
            text: text.to_owned(),
            active_range_chars: None,
        })
    };
    harness.event(preedit("か"));
    harness.run_steps(1);
    assert!(harness.state().ime_composing);
    // 非アクティブになると、変換の終わりが届かないことがあるので解除する。
    harness.input_mut().focused = false;
    harness.run_steps(2);
    assert!(!harness.state().ime_composing);
    harness.input_mut().focused = true;
    harness.run_steps(1);
    // 残っていた変換の取り消しと Esc が同じフレームに届く。
    harness.input_mut().events.extend([
        preedit(""),
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    harness.run_steps(1);
    assert!(!stopping(&harness));
    harness.key_up(egui::Key::Escape);
    harness.run_steps(1);
    // 変換が無くなったあとの Esc では止まる。
    press_escape(&mut harness);
    assert!(stopping(&harness));
}

#[test]
fn 変換中にフォーカスが外れたら_次の_esc_で止められる() {
    let (app, _dir) = busy_app();
    let mut harness = harness(app);
    harness
        .ctx
        .data_mut(|data| data.insert_temp(focus_input_id(), true));
    harness.run_steps(2);
    let field = harness.ctx.memory(|memory| memory.focused());
    assert!(field.is_some());
    harness.event(egui::Event::Ime(egui::ImeEvent::Preedit {
        text: "か".to_owned(),
        active_range_chars: None,
    }));
    harness.run_steps(3);
    assert!(harness.state().ime_composing);
    // 別の場所を押すと、変換の終わりは届かずにフォーカスだけが外れる。
    harness
        .ctx
        .memory_mut(|memory| memory.surrender_focus(field.unwrap()));
    harness.run_steps(2);
    assert!(!harness.state().ime_composing);
    press_escape(&mut harness);
    assert!(stopping(&harness));
}

#[test]
fn ほかの部品にフォーカスがあるときの_esc_は中断に使わない() {
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let input = egui::Id::unique("input");
        let terminal = egui::Id::unique("terminal");
        let stops = |focused, composing| {
            composer::EscapeOwner::of(ui.ctx(), focused, composing).stops(input)
        };
        assert!(stops(None, false));
        assert!(stops(Some(input), false));
        assert!(!stops(Some(terminal), false));
        assert!(!stops(Some(input), true));
    });
    output.textures_delta.clear();
}

/// 「《番号》」の行のうち、会話の列に見えている一番上の番号と、その上端。
fn top_row(harness: &Harness<'static, TanacodeApp>) -> Option<(usize, f32)> {
    harness
        .query_all_by_label_contains("《")
        .filter_map(|node| {
            let rect = node.rect();
            let label = node.accesskit_node();
            let label = label.label().or_else(|| label.value())?;
            let start = label.find('《')? + '《'.len_utf8();
            let index = label[start..label.find('》')?].parse().ok()?;
            (rect.bottom() > 120.0 && rect.top() < 700.0).then_some((index, rect.top()))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

/// `count` 行の会話を、上へ `up` だけ戻した画面。
fn scrolled(count: usize, up: f32) -> (Harness<'static, TanacodeApp>, tempfile::TempDir) {
    let (mut app, dir) = app(true);
    for index in 0..count {
        app.agent_mut().items.push(ChatItem::User(format!(
            "《{index}》の依頼です。\n2 行目\n3 行目\n4 行目\n5 行目\n6 行目"
        )));
    }
    let mut harness = harness(app);
    harness.run_steps(6);
    harness.hover_at(egui::pos2(500.0, 400.0));
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, up),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    harness.run_steps(30);
    (harness, dir)
}

#[test]
fn 翻訳できるときも_応答の本文を毎フレーム全部は読まない() {
    let translations = crate::shared::Shared::new(crate::translate::Translations::with_runner(
        Some(Arc::new(|_: &[String]| unreachable!("訳さない"))),
    ));
    let text = "All of this is English. ".repeat(1_000_000);
    let key = |text: &str| {
        let item = ChatItem::Assistant {
            label: "Example".to_owned(),
            text: text.to_owned(),
        };
        let make = || {
            chat_item_key(
                0,
                (&item, false),
                false,
                (&HashSet::new(), &HashSet::new()),
                &translations,
            )
            .0
        };
        let first = make();
        let start = std::time::Instant::now();
        assert_eq!(make(), first);
        let took = start.elapsed();
        // 訳の様子が変われば鍵も変わる。
        translations.lock().set_auto(true);
        assert_ne!(make(), first);
        translations.lock().set_auto(false);
        took
    };
    let start = std::time::Instant::now();
    std::hint::black_box(virtual_rows::key(&text));
    let whole = start.elapsed();
    let took = key(&text);
    assert!(took * 20 < whole, "{took:?} / {whole:?}");
}

#[test]
fn 全部の行を測り直しても_読んでいた会話の行が動かない() {
    let (mut harness, _dir) = scrolled(1_500, 60_000.0);
    let before = top_row(&harness).unwrap();
    assert!(before.0 < 1_400, "{before:?}");
    harness.state_mut().core.settings.user_name = "hanako".to_owned();
    for step in 0..12 {
        harness.run_steps(1);
        let now = top_row(&harness).unwrap();
        assert_eq!(now.0, before.0, "{step}");
        assert!(
            (now.1 - before.1).abs() < 2.0,
            "{step}: {before:?} → {now:?}"
        );
    }
    let latest = harness.state().core.l.t("jump_to_latest");
    harness.get_by_label(&latest);
}

#[test]
fn 会話の列の幅を変えても_読んでいた行が見えたまま() {
    let (mut harness, _dir) = scrolled(1_500, 60_000.0);
    let before = top_row(&harness).unwrap();
    let send = harness.state().core.l.t("send_tip");
    let edge = egui::pos2(harness.get_by_label(&send).rect().right() + 24.0, 400.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    harness.event(egui::Event::PointerMoved(edge));
    harness.run_steps(1);
    harness.event(button(edge, true));
    harness.run_steps(1);
    let mut at = edge;
    for _ in 0..4 {
        at.x += 20.0;
        harness.event(egui::Event::PointerMoved(at));
        harness.run_steps(1);
    }
    harness.event(button(at, false));
    harness.run_steps(12);
    let moved = harness.get_by_label(&send).rect().right() + 24.0;
    assert!(moved > edge.x + 40.0, "幅が変わっていない: {moved}");
    let after = top_row(&harness).unwrap();
    assert_eq!(after.0, before.0);
    assert!((after.1 - before.1).abs() < 2.0, "{before:?} → {after:?}");
}

#[test]
fn 見えていない行の鍵を作るのに_ツールの出力を全部は読まない() {
    let (app, _dir) = app(true);
    let output: Arc<str> = Arc::from("x".repeat(32 * 1024 * 1024));
    let key = |output: &Arc<str>| {
        let item = ChatItem::Tools(vec![ToolRow {
            id: "t".to_owned(),
            name: "read_workspace_file".to_owned(),
            kind: ToolKind::Read,
            summary: String::new(),
            state: ToolState::Done,
            output: output.clone(),
            patch: None,
            file: None,
            arguments: Default::default(),
            started_at: None,
            finished_at: None,
            judged: Vec::new(),
        }]);
        let start = std::time::Instant::now();
        let (key, _) = chat_item_key(
            0,
            (&item, false),
            false,
            (&HashSet::new(), &HashSet::new()),
            &app.core.translations,
        );
        (key, start.elapsed())
    };
    let start = std::time::Instant::now();
    std::hint::black_box(virtual_rows::key(&*output));
    let whole = start.elapsed();
    let (before, took) = key(&output);
    assert!(took * 20 < whole, "{took:?} / {whole:?}");
    assert_eq!(key(&output).0, before);
    // 出力が変われば鍵も変わる。
    assert_ne!(key(&Arc::from("y")).0, before);
}

fn notify(app: &mut TanacodeApp) {
    let notice = app.core.new_notice(
        0,
        (None, "#general".to_owned()),
        &Member::User,
        "確認してください",
        crate::notice::NotificationKind::Mention,
    );
    app.core.push_notice(notice);
}

fn view_of(harness: &Harness<'static, TanacodeApp>) -> egui::EmbeddedViewOutput {
    let views = &harness.output().platform_output.embedded_views;
    assert_eq!(views.len(), 1, "{views:?}");
    views[0].clone()
}

/// ビューを出している画面で、右下の通知はビューを縮め、トーストはビューを動かさずに横へずれる。
fn view_avoids_overlays(app: TanacodeApp) {
    let mut harness = harness(app);
    harness.set_size(egui::vec2(2400.0, 900.0));
    harness.run_steps(5);
    let before = view_of(&harness);
    assert!(before.egui_paint_areas.is_empty(), "{before:?}");
    // ビューが無ければトーストが出る、ウィンドウの真ん中に掛かっている。
    assert!(before.visible.x_range().contains(1_200.0), "{before:?}");

    harness.state_mut().notify_ok("保存しました");
    // 出てから消え終わるまで（テストの 1 フレームは 0.25 秒で、トーストは 4 秒）。
    let mut seen = 0;
    for step in 0..24 {
        harness.run_steps(1);
        let now = view_of(&harness);
        assert_eq!(now.visible, before.visible, "{step}");
        assert!(now.egui_paint_areas.is_empty(), "{step}: {now:?}");
        for toast in harness.state().toasts.rects(&harness.ctx) {
            seen += 1;
            assert!(harness.ctx.content_rect().contains_rect(toast), "{toast:?}");
            assert!(!toast.intersects(before.visible), "{toast:?}");
        }
    }
    assert!(seen > 5, "{seen}");
    assert!(harness.state().toasts.texts().is_empty());

    notify(harness.state_mut());
    harness.run_steps(5);
    let covered = view_of(&harness);
    assert!(covered.egui_paint_areas.is_empty(), "{covered:?}");
    assert!(
        covered.visible.area() < before.visible.area()
            && covered.visible.area() > before.visible.area() * 0.5,
        "{before:?} → {covered:?}"
    );
    harness.state_mut().core.notices.clear();
    harness.run_steps(3);
    assert_eq!(view_of(&harness).visible, before.visible);
}

#[cfg(target_os = "macos")]
#[test]
fn 内蔵ブラウザのページは_通知では縮み_トーストでは動かない() {
    let (mut app, dir) = app(true);
    app.center = WorkbenchTab::Browser;
    app.tab = WorkbenchTab::Browser;
    app.core.browsers = crate::browser::Browsers::with_launcher(
        crate::browser::tests::fake_launcher(),
        dir.path().join(".shots"),
    );
    app.fake_page_view = true;
    let key = app.agent().key.clone();
    let handle = app.core.rt.handle().clone();
    handle.block_on(app.core.browsers.call(
        &key,
        "browser_navigate",
        &serde_json::json!({ "url": "http://localhost:3000/" }),
    ));
    // 「操作中」の帯は実際の時間で消えて、ビューの高さを変える。
    app.core.browsers.forget_activity_for_test();
    view_avoids_overlays(app);
}

/// PDF のページを出している画面。
fn pdf_app() -> (TanacodeApp, tempfile::TempDir) {
    use crate::pdf_view::tests as fake;
    fake::reset();
    let (mut app, dir) = app(true);
    let path = dir.path().join("a.pdf");
    std::fs::write(&path, b"%PDF-1.7 a").unwrap();
    app.editor = crate::editor::Editor::default().with_pdf_backend(fake::FAKE);
    // 作業フォルダが決まるとタブを閉じるので、先に合わせる。
    let folder = app.workbench_folder();
    app.explorer.set_root(folder.as_deref());
    app.center = WorkbenchTab::Editor;
    app.tab = WorkbenchTab::Editor;
    app.editor.open(dir.path(), &path);
    let mut waiting = harness(app);
    // 裏でファイルを読み終えるまで待つ。
    let start = std::time::Instant::now();
    while waiting.output().platform_output.embedded_views.is_empty() {
        assert!(start.elapsed().as_secs() < 30, "PDF を読み終わらない");
        std::thread::sleep(std::time::Duration::from_millis(10));
        waiting.run_steps(1);
    }
    (waiting.into_state(), dir)
}

#[test]
fn pdf_のページは_通知では縮み_トーストでは動かない() {
    let (app, _dir) = pdf_app();
    view_avoids_overlays(app);
}

#[test]
fn ビューの横へずらしたトーストは_左下の設定のボタンに重ならない() {
    let (mut app, _dir) = pdf_app();
    app.select_inbox();
    let settings = app.core.l.t("settings");
    let mut harness = harness(app);
    // 左の一覧を一番広くする。
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let from = egui::pos2(SESSIONS_WIDTH.0, 500.0);
    let to = egui::pos2(SESSIONS_WIDTH.2, 500.0);
    for event in [
        egui::Event::PointerMoved(from),
        button(from, true),
        egui::Event::PointerMoved(to),
        button(to, false),
    ] {
        harness.event(event);
        harness.run_steps(1);
    }
    harness
        .state_mut()
        .notify_error("保存できませんでした。".repeat(12));
    harness.run_steps(6);
    let settings = harness.get_by_label(&settings).rect();
    let view = view_of(&harness).visible;
    let toasts = harness.state().toasts.rects(&harness.ctx);
    assert_eq!(toasts.len(), 1);
    // 横は重なる位置にあり、縦によけている。
    assert!(
        toasts[0].x_range().intersects(settings.x_range()),
        "{toasts:?} {settings:?}"
    );
    assert!(!toasts[0].intersects(settings), "{toasts:?} {settings:?}");
    assert!(!toasts[0].intersects(view), "{toasts:?} {view:?}");
}

#[test]
fn 画面の言語を変えると_メニューバーの文言も差し替える() {
    use std::{cell::RefCell, rc::Rc};
    struct Fake(Rc<RefCell<Vec<Vec<String>>>>);
    fn view_items() -> impl Iterator<Item = &'static crate::shortcuts::Def> {
        crate::shortcuts::SHORTCUTS
            .iter()
            .filter(|def| def.place == crate::shortcuts::MenuPlace::View)
    }
    impl crate::app_menu::MenuBar for Fake {
        fn set_texts(&self, texts: &crate::app_menu::MenuTexts) {
            // 「ファイル」と「表示」、「表示」の中の項目。
            let mut shown = vec![texts.file.clone(), texts.view.clone()];
            for def in view_items() {
                let text = texts.shortcuts.iter().find(|(id, _)| *id == def.id);
                shown.push(text.unwrap().1.clone());
            }
            self.0.borrow_mut().push(shown);
        }
        fn set_scene(&mut self, _scene: crate::shortcuts::Scene) {}
    }
    let (mut app, _dir) = app(true);
    let seen = Rc::new(RefCell::new(Vec::new()));
    app.app_menu = Some(Box::new(Fake(seen.clone())));
    app.set_language("en".to_owned());
    app.set_language("ja".to_owned());
    let expected = |ja| -> Vec<String> {
        let l = L10n::load(ja);
        ["menu_file", "menu_view"]
            .into_iter()
            .chain(view_items().map(|def| def.text))
            .map(|key| l.t(key))
            .collect()
    };
    let (en, ja) = (expected(false), expected(true));
    assert_eq!(*seen.borrow(), [en.clone(), ja.clone()]);
    assert!(en.len() > 2);
    for (en, ja) in en.iter().zip(&ja) {
        assert_ne!(en, ja);
    }
}

fn has_japanese(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'))
}

#[test]
fn 英語の画面では_スタンプとメモの履歴を英語で出す() {
    let (mut app, _dir) = app(false);
    // 「Seen」は同梱のスタンプの英語の表示名。
    for name in ["", "LGTM", "a:b", "12345678901234567", "seen"] {
        let added = app.add_stamp(&StampDraft {
            image: Some("x.png".to_owned()),
            name: name.to_owned(),
            meaning: String::new(),
        });
        assert!(added.is_err());
        assert!(!has_japanese(&app.last_error), "{}", app.last_error);
    }
    let l = app.core.l.clone();
    for stamp in app.core.stamps() {
        let (label, meaning) = (stamp.label(&l), stamp.shown_meaning(&l));
        assert!(
            !has_japanese(&label) && !label.starts_with("stamp_"),
            "{label}"
        );
        assert!(
            !has_japanese(&meaning) && !meaning.starts_with("stamp_"),
            "{meaning}"
        );
        // 日本語の画面は、保存している名前と意味のまま。
        let ja = L10n::load(true);
        assert_eq!(stamp.label(&ja), stamp.name);
        assert_eq!(stamp.shown_meaning(&ja), stamp.meaning);
    }
    for note in memo::UserNote::ALL {
        let shown = memo::shown_note(channel_memo::USER, note.stored(), &l);
        assert!(
            !has_japanese(&shown) && !shown.starts_with("memo_"),
            "{shown}"
        );
        assert_eq!(
            memo::shown_note(channel_memo::USER, note.stored(), &L10n::load(true)),
            note.stored()
        );
        // バージョン 0.1 が保存した文も、今の文と同じに出す。
        assert_eq!(
            memo::shown_note(channel_memo::USER, note.stored_v01(), &l),
            shown
        );
        // エージェントが書いた文は、同じ文でも置き換えない。
        assert_eq!(memo::shown_note("agent", note.stored(), &l), note.stored());
    }
}

#[test]
fn エージェントが_0_件でも_ログインと設定の全部のページで落ちない() {
    let settings = Settings {
        connections: vec![
            connection(ProviderKind::Claude),
            connection(ProviderKind::Codex),
        ],
        ..Settings::default()
    };
    let app = TanacodeApp::build(&egui::Context::default(), settings, true, None, |_| {});
    assert!(app.core.agents.is_empty());
    let mut harness = harness(app);
    for page in SettingsPage::ALL {
        harness.state_mut().open_settings(page);
        harness.run_steps(3);
    }
    assert!(harness.state().overview_channel().is_none());
    assert!(
        harness
            .state()
            .terminal_channel(&harness.state().snapshot())
            .is_none()
    );
    assert!(harness.state().workbench_folder().is_none());
    for kind in [ProviderKind::Claude, ProviderKind::Codex] {
        harness.state_mut().open_settings(SettingsPage::Connections);
        let ctx = harness.ctx.clone();
        harness.state_mut().login_cli(&ctx, kind.id());
        // ターミナルを出せないので、コマンドをコピーして知らせる。
        let command = provider::login_command(kind, None).unwrap();
        assert!(
            harness
                .state()
                .toasts
                .texts()
                .iter()
                .any(|text| text.contains(&command))
        );
        assert!(harness.state().settings_page.is_some());
        harness.run_steps(3);
    }
}

#[test]
fn スマホにも_スタンプの名前と意味を画面の言語で渡す() {
    let (app, _dir) = app(false);
    let faces: serde_json::Value =
        serde_json::from_str(&app.core.phone_faces(&Default::default())).unwrap();
    let stamps = faces["stamps"].as_array().unwrap();
    assert_eq!(stamps.len(), stamp::BUILTIN.len());
    for (stamp, (name, _)) in stamps.iter().zip(stamp::BUILTIN) {
        // 付けるときに送り返す識別子は変えない。
        assert_eq!(stamp["name"], name);
        for key in ["label", "meaning"] {
            let text = stamp[key].as_str().unwrap();
            assert!(!text.is_empty() && !has_japanese(text), "{text}");
        }
    }
}
