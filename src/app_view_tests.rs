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
                app.draw(ui);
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
    let label = app.l.t("added_folders_tip");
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
    let rename = app.l.t("rename");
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
fn 全部の行を測り直しても_読んでいた会話の行が動かない() {
    let (mut harness, _dir) = scrolled(1_500, 60_000.0);
    let before = top_row(&harness).unwrap();
    assert!(before.0 < 1_400, "{before:?}");
    harness.state_mut().settings.user_name = "hanako".to_owned();
    for step in 0..12 {
        harness.run_steps(1);
        let now = top_row(&harness).unwrap();
        assert_eq!(now.0, before.0, "{step}");
        assert!(
            (now.1 - before.1).abs() < 2.0,
            "{step}: {before:?} → {now:?}"
        );
    }
    let latest = harness.state().l.t("jump_to_latest");
    harness.get_by_label(&latest);
}

#[test]
fn 会話の列の幅を変えても_読んでいた行が見えたまま() {
    let (mut harness, _dir) = scrolled(1_500, 60_000.0);
    let before = top_row(&harness).unwrap();
    let send = harness.state().l.t("send_tip");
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
            judge_allowed: None,
        }]);
        let start = std::time::Instant::now();
        let (key, _) = chat_item_key(
            0,
            (&item, false),
            false,
            (&HashSet::new(), &HashSet::new()),
            &app.translations,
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

#[test]
fn 右下の通知は内蔵ブラウザのビューに重ならず_閉じると元の大きさに戻る() {
    let views = |ctx: &egui::Context, notice: Option<Rect>, area: Rect| {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = overlay::clear_of_lasting(ui.ctx(), area);
            ui.put(
                rect,
                egui::EmbeddedView::new(ui.scope_id().with("page")).above(),
            );
            if let Some(notice) = notice {
                let shown = egui::Area::new(egui::Id::unique("notice"))
                    .fixed_pos(notice.min)
                    .order(egui::Order::Foreground)
                    .show(ui.ctx(), |ui| {
                        ui.allocate_space(notice.size());
                    });
                overlay::report_lasting(ui.ctx(), shown.response.rect);
            }
            overlay::settle_lasting(ui.ctx());
        });
        output.textures_delta.clear();
        output.platform_output.embedded_views.remove(0)
    };
    let ctx = egui::Context::default();
    let area = Rect::from_min_max(egui::pos2(1100.0, 128.0), egui::pos2(1432.0, 864.0));
    let notice = Rect::from_min_max(egui::pos2(1104.0, 772.0), egui::pos2(1424.0, 856.0));
    assert_eq!(views(&ctx, None, area).visible, area);
    for _ in 0..3 {
        views(&ctx, Some(notice), area);
    }
    let covered = views(&ctx, Some(notice), area);
    assert!(covered.egui_paint_areas.is_empty(), "{covered:?}");
    assert!(covered.visible.height() > 600.0, "{covered:?}");
    assert_eq!(covered.visible.width(), area.width());
    views(&ctx, None, area);
    assert_eq!(views(&ctx, None, area).visible, area);
}

#[test]
fn 右下の通知とトーストは_場所を知らせる() {
    let (mut app, _dir) = app(true);
    let notice = app.new_notice(
        0,
        (None, "#general".to_owned()),
        &Member::User,
        "確認してください",
        status_ui::NotificationKind::Mention,
    );
    app.push_notice(notice);
    app.notify_error("失敗しました");
    let harness = harness(app);
    let screen = harness.ctx.content_rect();
    // 右下の角と、下の真ん中が空けてある。
    let corner = Rect::from_min_max(screen.max - egui::vec2(300.0, 300.0), screen.max);
    assert_ne!(overlay::clear_of_lasting(&harness.ctx, corner), corner);
    let bottom = Rect::from_center_size(
        screen.center_bottom() - egui::vec2(0.0, 100.0),
        egui::vec2(100.0, 200.0),
    );
    assert_ne!(overlay::clear_of_lasting(&harness.ctx, bottom), bottom);
}

fn has_japanese(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'))
}

#[test]
fn 英語の画面では_スタンプとメモの履歴を英語で出す() {
    let (mut app, _dir) = app(false);
    for name in ["", "LGTM", "a:b", "12345678901234567"] {
        let added = app.add_stamp(&StampDraft {
            image: Some("x.png".to_owned()),
            name: name.to_owned(),
            meaning: String::new(),
        });
        assert!(!added);
        assert!(!has_japanese(&app.last_error), "{}", app.last_error);
    }
    let l = app.l.clone();
    for stamp in app.stamps() {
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
    let app = TanacodeApp::build(&egui::Context::default(), settings, true, None);
    assert!(app.agents.is_empty());
    let mut harness = harness(app);
    for page in SettingsPage::ALL {
        harness.state_mut().open_settings(page);
        harness.run_steps(3);
    }
    assert!(harness.state().overview_channel().is_none());
    assert!(harness.state().terminal_channel().is_none());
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
