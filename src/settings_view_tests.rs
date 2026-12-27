//! 設定の画面から変えた内容が、保存先に残り、入力が失われないことのテスト。
//!
//! 画面がコアに頼む形に変えても同じ結果になるよう、画面の操作の後はフレームを進めてから結果を見ます。

use super::*;
use egui::accesskit::Role;
use egui_kittest::{Harness, kittest::Queryable};

/// 接続とチャンネルが 1 つずつあり、`data` に保存する英語の画面。接続先には通信しない。
fn settings_app(dir: &Path, data: &Path, page: SettingsPage) -> TanacodeApp {
    let settings = Settings {
        language: "en".to_owned(),
        provider: Some("compatible".to_owned()),
        connections: vec![ConnectionProfile {
            id: "compatible".to_owned(),
            name: "Example".to_owned(),
            kind: ProviderKind::Compatible,
            base_url: "http://127.0.0.1:1/v1".to_owned(),
            claude_dir: String::new(),
            color: Default::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        }],
        model: Some("example-model".to_owned()),
        workspace: Some(dir.to_path_buf()),
        ..Settings::default()
    };
    let ctx = egui::Context::default();
    let mut app = TanacodeApp::with_store(&ctx, settings, false, Some(data.to_path_buf()));
    // 待つ相手のいない実行環境にして、モデルの一覧を読みに行かせない。
    app.core.rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    app.settings_page = Some(page);
    app
}

fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(|ui, app: &mut TanacodeApp| app.frame(ui), app);
    harness.run_steps(6);
    harness
}

fn saved(data: &Path) -> Settings {
    let db = Db::open(&db::path_in(data)).unwrap();
    db.load_settings().unwrap().unwrap()
}

/// スクロールして見える所に出してから、チェックを押す。
fn toggle(harness: &mut Harness<'_, TanacodeApp>, label: &str) {
    harness
        .get_by_role_and_label(Role::CheckBox, label)
        .scroll_to_me();
    harness.run_steps(6);
    harness.get_by_role_and_label(Role::CheckBox, label).click();
    harness.run_steps(3);
}

fn click(harness: &mut Harness<'_, TanacodeApp>, label: &str) {
    harness.get_by_label(label).scroll_to_me();
    harness.run_steps(6);
    harness.get_by_label(label).click();
    harness.run_steps(3);
}

fn read_only(harness: &Harness<'_, TanacodeApp>, on: bool) {
    let db = harness.state().core.db.as_ref().unwrap();
    db.set_read_only_for_test(on);
}

fn has_save_error(harness: &Harness<'_, TanacodeApp>) -> bool {
    let app = harness.state();
    let failed = app.public.l.t("save_failed");
    app.toasts.texts().iter().any(|text| *text == failed)
}

fn edit_form(id: Option<&str>, name: &str) -> ConnectionForm {
    ConnectionForm {
        editing: id.map(str::to_owned),
        name: name.to_owned(),
        kind: ProviderKind::Compatible,
        base_url: "http://127.0.0.1:2/v1".to_owned(),
        key: String::new(),
        claude_dir: String::new(),
        color: Default::default(),
        remote_control: false,
        cli_mcp: false,
        server: Default::default(),
        error: None,
    }
}

fn definition(name: &str) -> StoredTemplate {
    StoredTemplate {
        id: "definition".to_owned(),
        name: name.to_owned(),
        persona: None,
        persona_prompt: String::new(),
        icon: None,
        connection_id: None,
        model: None,
        builtins_off: Vec::new(),
        context_size: None,
        effort: None,
        created_at: 1,
        updated_at: 1,
    }
}

#[test]
fn 一般と権限の画面のチェックは_押すたびに保存先まで変わる() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut harness = harness(settings_app(dir.path(), data.path(), SettingsPage::General));
    let l = L10n::load(false);
    let before = harness.state().core.settings.notifications;
    toggle(&mut harness, &l.t("notifications_on"));
    assert_eq!(saved(data.path()).notifications, !before);
    toggle(&mut harness, &l.t("notifications_on"));
    assert_eq!(saved(data.path()).notifications, before);
    let before = harness.state().core.settings.usage_resume;
    toggle(&mut harness, &l.t("usage_resume_on"));
    assert_eq!(saved(data.path()).usage_resume, !before);

    harness.state_mut().settings_page = Some(SettingsPage::Permissions);
    harness.run_steps(6);
    let (tool, key, group) = permission::BUILTIN_TOOLS[0];
    toggle(&mut harness, &l.t(key));
    assert!(saved(data.path()).always_allow.contains(tool));
    toggle(&mut harness, &l.t(group.label_key()));
    assert!(!group.is_on(&saved(data.path()).tool_groups_off));
    // ツールの種類をオフにしても、確認なしで通す設定は残る。
    assert!(saved(data.path()).always_allow.contains(tool));
}

#[test]
fn コンテキストの大きさは_途中の数を保存せず_空にすると既定に戻る() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut harness = harness(settings_app(dir.path(), data.path(), SettingsPage::General));
    let hint = context_window::choose(ProviderKind::Compatible, None, None).to_string();
    let field =
        |node: &egui_kittest::kittest::AccessKitNode<'_>| node.placeholder() == Some(&*hint);
    harness.get_by(field).scroll_to_me();
    harness.run_steps(6);
    harness.get_by(field).focus();
    harness.run_steps(1);
    harness.get_by(field).type_text("200");
    harness.run_steps(3);
    assert_eq!(harness.state().context_window_input, "200");
    assert_eq!(harness.state().core.settings.context_window, None);
    harness.event(egui::Event::Text("000".to_owned()));
    harness.run_steps(3);
    assert_eq!(harness.state().context_window_input, "200000");
    assert_eq!(saved(data.path()).context_window, Some(200_000));
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness.key_press(egui::Key::Backspace);
    harness.run_steps(3);
    assert_eq!(harness.state().context_window_input, "");
    assert_eq!(saved(data.path()).context_window, None);
}

#[test]
fn 使えない接続の入力は_理由を出して欄に残し_直すと保存する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    app.connection_form = Some(ConnectionForm {
        base_url: "localhost:1234".to_owned(),
        ..edit_form(None, "Local")
    });
    let mut harness = harness(app);
    click(&mut harness, "Save");
    let form = harness.state().connection_form.as_ref().unwrap();
    assert!(form.error.is_some());
    assert_eq!(
        (form.name.as_str(), form.base_url.as_str()),
        ("Local", "localhost:1234")
    );
    assert_eq!(harness.state().core.settings.connections.len(), 1);
    let form = harness.state_mut().connection_form.as_mut().unwrap();
    form.base_url = "http://127.0.0.1:2/v1".to_owned();
    harness.run_steps(6);
    click(&mut harness, "Save");
    assert!(harness.state().connection_form.is_none());
    let stored = saved(data.path());
    assert_eq!(stored.connections.len(), 2);
    assert_eq!(stored.connections[1].name, "Local");
    // 既定の接続は変わらない。
    assert_eq!(stored.provider.as_deref(), Some("compatible"));
}

#[test]
fn 接続を書けなくても_変えた内容は開いている間残り_次の保存で書く() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    app.save_settings();
    app.connection_form = Some(edit_form(Some("compatible"), "Renamed"));
    let mut harness = harness(app);
    read_only(&harness, true);
    click(&mut harness, "Save");
    assert!(has_save_error(&harness));
    assert_eq!(harness.state().core.settings.connections[0].name, "Renamed");
    assert_eq!(saved(data.path()).connections[0].name, "Example");
    read_only(&harness, false);
    harness.state_mut().save_settings();
    let stored = saved(data.path());
    assert_eq!(stored.connections.len(), 1);
    assert_eq!(stored.connections[0].name, "Renamed");
}

#[test]
fn 変更中の接続が削除されたら_欄を閉じて_作り直さない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    app.connection_form = Some(edit_form(Some("compatible"), "Renamed"));
    let mut harness = harness(app);
    harness.state_mut().remove_connection("compatible");
    harness.run_steps(3);
    assert!(harness.state().connection_form.is_none());
    assert!(harness.state().core.settings.connections.is_empty());
    assert!(saved(data.path()).connections.is_empty());
}

#[test]
fn エージェント定義を書けなくても_変えた内容は開いている間残る() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    app.store_template(definition("before"));
    app.open_agent_profile("definition");
    app.agent_profile.as_mut().unwrap().editing = Some(StoredTemplate {
        persona_prompt: "Review the code".to_owned(),
        ..definition("before")
    });
    let mut harness = harness(app);
    read_only(&harness, true);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert!(has_save_error(&harness));
    let kept = &harness.state().core.templates[0];
    assert_eq!(kept.persona_prompt, "Review the code");
    let db = Db::open(&db::path_in(data.path())).unwrap();
    assert_eq!(db.load_templates().unwrap()[0].persona_prompt, "");
}

#[test]
fn リモート操作の使えない_url_とポートは保存せず_入力を欄に残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Remote);
    app.save_settings();
    let port = app.core.settings.remote_port;
    let l = L10n::load(false);
    app.remote_form.url = "http://mac.example".to_owned();
    app.remote_form.port = "8443".to_owned();
    let mut harness = harness(app);
    click(&mut harness, &l.t("remote_save"));
    let form = &harness.state().remote_form;
    assert_eq!(form.error, Some(l.t("remote_bad_url")));
    assert_eq!(form.url, "http://mac.example");
    let form = &mut harness.state_mut().remote_form;
    form.url = "https://mac.example.ts.net/".to_owned();
    form.port = "80".to_owned();
    click(&mut harness, &l.t("remote_save"));
    let form = &harness.state().remote_form;
    assert_eq!(form.error, Some(l.t("remote_bad_port")));
    assert_eq!(form.port, "80");
    let stored = saved(data.path());
    assert_eq!((stored.remote_url.as_str(), stored.remote_port), ("", port));
    harness.state_mut().remote_form.port = "8443".to_owned();
    click(&mut harness, &l.t("remote_save"));
    assert_eq!(harness.state().remote_form.error, None);
    let stored = saved(data.path());
    assert_eq!(
        (stored.remote_url.as_str(), stored.remote_port),
        ("https://mac.example.ts.net", 8443)
    );
}
