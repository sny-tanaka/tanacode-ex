//! 設定とダイアログ（段階 5 の D）のテスト。
//!
//! 画面がコアに頼む形に変えても同じ結果になるよう、画面の操作の後はフレームを進めてから結果を見ます。

use super::*;
use crate::core::agent_settings;
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use serde_json::{Value, json};

mod unsaved;

impl TanacodeApp {
    /// エージェントを 1 人追加し、その位置をその場で返します。
    pub(crate) fn add_member(
        &mut self,
        channel: usize,
        template: Option<&str>,
        name: Option<String>,
    ) -> Option<usize> {
        self.on_core(|core| core.add_member(channel, template, name))
    }
}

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
    app.update_public();
    app
}

fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    let mut harness = frames(app);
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
fn 変更中の接続が削除されたら_入力を残して知らせ_もう一度保存すると新しく追加する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    app.connection_form = Some(edit_form(Some("compatible"), "Renamed"));
    let mut harness = harness(app);
    // エージェントのツールなどで削除された。
    harness.state_mut().remove_connection("compatible");
    harness.run_steps(3);
    assert!(saved(data.path()).connections.is_empty());
    let form = harness.state().connection_form.as_ref().unwrap();
    assert_eq!((form.name.as_str(), &form.editing), ("Renamed", &None));
    harness.get_by_label("This connection was removed. Saving adds it as a new connection.");
    click(&mut harness, "Save");
    assert!(harness.state().connection_form.is_none());
    let connections = saved(data.path()).connections;
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0].name, "Renamed");
    assert_ne!(connections[0].id, "compatible");
}

#[test]
fn 設定の画面で接続を削除したら_その接続を変更する欄も閉じる() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    let confirm = app.public.l.t("connection_remove_submit");
    app.connection_form = Some(edit_form(Some("compatible"), "Renamed"));
    app.removing_connection = Some("compatible".to_owned());
    let mut harness = harness(app);
    harness.get_by_label(&confirm).click();
    harness.run_steps(3);
    assert!(saved(data.path()).connections.is_empty());
    assert!(harness.state().connection_form.is_none());
}

#[test]
fn 取り込み中にほかの候補を選んでも_その後の失敗の理由を出す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.settings_page = None;
    app.core.settings.connections[0].kind = ProviderKind::Claude;
    let found = |id: &str| provider::FoundConversation {
        id: id.to_owned(),
        cwd: dir.path().to_path_buf(),
        title: format!("Talk {id}"),
        updated_at: 0,
        path: dir.path().join(id),
    };
    let channel = app.core.channels[0].id.clone();
    *app.core.imports.mac = Some(crate::import::ImportDialog {
        connection: "compatible".to_owned(),
        channel: channel.clone(),
        query: String::new(),
        found: Some(vec![found("one"), found("two")]),
        selected: Some("one".to_owned()),
        reading: true,
        generation: 1,
        error: None,
    });
    app.update_public();
    let mut harness = harness(app);
    let failed = harness.state().public.l.t("import_no_folder");
    let choose = |harness: &mut Harness<'_, TanacodeApp>, title: &str| {
        let row = |node: &egui_kittest::kittest::AccessKitNode<'_>| {
            node.role() == Role::RadioButton
                && node.label().is_some_and(|label| label.contains(title))
        };
        harness.get_by(row).click();
        harness.run_steps(3);
    };
    choose(&mut harness, "Talk two");
    let event = crate::import::ImportEvent::Read {
        generation: 1,
        connection: "compatible".to_owned(),
        channel,
        found: found("one"),
        from: None,
        result: Box::new(Err(provider::ImportError::NoFolder)),
    };
    let events = &harness.state().core.imports.events;
    events.0.send(event).unwrap();
    harness.run_steps(3);
    harness.get_by_label(&failed);
    // 出ている理由は、選び直すと消える。
    choose(&mut harness, "Talk one");
    assert!(harness.query_by_label(&failed).is_none());
}

#[test]
fn 自分の名前も_保存の結果を待ってダイアログを閉じる() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.settings_page = None;
    app.open_profile(Member::User);
    app.profile.as_mut().unwrap().1 = "hanako".to_owned();
    // 前のフレームで保存を頼み、まだ結果が届いていない。
    app.saves.begin(SaveForm::Profile);
    let mut harness = harness(app);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert!(harness.state().profile.is_some());
    // 断られたら、入力を残す。
    let name = |app: &TanacodeApp| app.core.user_name().to_owned();
    let before = name(harness.state());
    harness.state_mut().saves.forget(SaveForm::Profile);
    harness.state_mut().profile.as_mut().unwrap().1 = "bad name".to_owned();
    harness.run_steps(3);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert_eq!(name(harness.state()), before);
    let typed = harness.state().profile.as_ref().map(|open| open.1.as_str());
    assert_eq!(typed, Some("bad name"));
    harness.state_mut().profile.as_mut().unwrap().1 = "hanako".to_owned();
    harness.run_steps(3);
    let ticket = harness.state_mut().saves.begin(SaveForm::Profile);
    harness.state_mut().saves.forget(SaveForm::Profile);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert_eq!(name(harness.state()), "hanako");
    assert!(harness.state().profile.is_none());
    // 頼んだ直後ではなく、番号を付けて頼んだ保存の結果で閉じた。
    let next = harness.state_mut().saves.begin(SaveForm::Profile);
    assert_eq!(next, ticket + 2);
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

/// 公開した状態で決めた接続、エフォート、アイコンが、コアで決めた物と同じか。
fn chooses_like_core(app: &mut TanacodeApp) {
    app.update_public();
    let public = app.snapshot();
    let core = &app.core;
    let id = |profile: &ConnectionProfile| profile.id.clone();
    assert_eq!(
        public.default_connection().map(id),
        core.default_connection().map(id)
    );
    for kind in [ProviderKind::Claude, ProviderKind::Gemini] {
        assert_eq!(public.default_effort(kind), core.default_effort(kind));
    }
    for (index, agent) in public.agents.iter().enumerate() {
        let shown = public
            .agent_connection(agent)
            .map(|(profile, model)| (profile.id.clone(), model.to_owned()));
        let used = core
            .agent_connection(index)
            .map(|(profile, model)| (profile.id, model));
        assert_eq!(shown, used);
        let member = Member::Agent(agent.key.clone());
        assert_eq!(public.avatar_of(&member), core.avatar_of(&member));
    }
    for member in [Member::User, Member::Agent("居ない".to_owned())] {
        assert_eq!(public.avatar_of(&member), core.avatar_of(&member));
    }
}

#[test]
fn 公開した状態でも_使う接続とエフォートとアイコンはコアと同じに決まる() {
    let (mut app, _, _dir) = app();
    chooses_like_core(&mut app);
    let first = app.core.settings.connections[0].clone();
    app.core.settings.connections.push(ConnectionProfile {
        id: "claude".to_owned(),
        kind: ProviderKind::Claude,
        ..first
    });
    app.core.model = " example-model ".to_owned();
    app.core.settings.effort = Some("xhigh".to_owned());
    app.core.settings.user_icon = Some("template:2".to_owned());
    app.core.agents[1].connection = Some(("claude".to_owned(), "opus".to_owned()));
    // 選んでいないときの既定（同梱のアイコン）とは一致しない、画像のアイコン。
    let face = Avatar::Image("face.png".to_owned());
    app.core.agents[1].icon = Some(face.clone());
    chooses_like_core(&mut app);
    let public = app.snapshot();
    let (profile, model) = public.agent_connection(&public.agents[1]).unwrap();
    assert_eq!((profile.id.as_str(), model), ("claude", "opus"));
    // 選んでいないエージェントは既定。モデルの前後の空白は除く。
    let (profile, model) = public.agent_connection(&public.agents[0]).unwrap();
    assert_eq!(
        (profile.id.as_str(), model),
        ("compatible", "example-model")
    );
    // 既定のエフォートは、その種類の接続で選べるときだけ使う。
    let effort = public.default_effort(ProviderKind::Claude);
    assert_eq!(effort.as_deref(), Some("xhigh"));
    assert_eq!(public.default_effort(ProviderKind::Gemini), None);
    assert_eq!(public.avatar_of(&Member::User).0, Avatar::Template(2));
    let member = Member::Agent(public.agents[1].key.clone());
    assert_eq!(public.avatar_of(&member).0, face);

    // 選んだ接続と既定の接続が消えたら、残った最初の接続。
    app.core.settings.connections.pop();
    app.core.settings.provider = Some("gone".to_owned());
    chooses_like_core(&mut app);
    let public = app.snapshot();
    let (profile, model) = public.agent_connection(&public.agents[1]).unwrap();
    assert_eq!(
        (profile.id.as_str(), model),
        ("compatible", "example-model")
    );
    app.core.settings.connections.clear();
    chooses_like_core(&mut app);
    let public = app.snapshot();
    assert!(public.agent_connection(&public.agents[1]).is_none());

    // アーカイブして読み込んでいないエージェントのアイコンも、選んだ物のまま。
    let gone = app.core.agents[1].key.clone();
    app.archive_agent_with_undo(1, ArchiveCause::Archive);
    // アーカイブしただけではメモリに残るので、起動し直した形にする。
    app.core.agents.remove(1);
    chooses_like_core(&mut app);
    let public = app.snapshot();
    assert!(public.agent(&gone).is_none());
    let member = Member::Agent(gone);
    assert_eq!(public.avatar_of(&member), app.core.avatar_of(&member));
    assert_eq!(public.avatar_of(&member).0, face);
}

/// 定義「before」の指示を直している途中のプロフィール。
fn editing_definition(app: &mut TanacodeApp) {
    app.store_template(definition("before"));
    app.open_agent_profile("definition");
    app.agent_profile.as_mut().unwrap().editing = Some(StoredTemplate {
        persona_prompt: "Review the code".to_owned(),
        ..definition("before")
    });
}

#[test]
fn エージェント定義を書けなければ_保存したとは知らせない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    editing_definition(&mut app);
    let saved = app.public.l.t("saved");
    let mut harness = harness(app);
    read_only(&harness, true);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    let profile = harness.state().agent_profile.as_ref().unwrap();
    assert!(profile.error.is_some());
    assert!(!harness.state().toasts.texts().contains(&saved.as_str()));
    // 書けたときは知らせる。
    read_only(&harness, false);
    editing_definition(harness.state_mut());
    harness.run_steps(6);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert!(harness.state().toasts.texts().contains(&saved.as_str()));
}

#[test]
fn 変更中のエージェント定義が削除されても_直した内容を残し_新しい定義として保存できる() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    editing_definition(&mut app);
    let mut harness = harness(app);
    // スマホからの削除と同じ。
    harness.state_mut().delete_template("definition");
    harness.run_steps(6);
    // もう一度保存すると新しい定義になることを、押す前に出す。
    harness.get_by_label("This definition was deleted. Saving adds it as a new definition.");
    assert!(harness.state().core.templates.is_empty());
    harness.get_by_label("Create").click();
    harness.run_steps(3);
    assert!(harness.state().agent_profile.is_none());
    let templates = &harness.state().core.templates;
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0].persona_prompt, "Review the code");
    assert_ne!(templates[0].id, "definition");
    // 直していなければ、残す物が無いので閉じる。
    let id = templates[0].id.clone();
    harness.state_mut().open_agent_profile(&id);
    harness.run_steps(3);
    harness.state_mut().delete_template(&id);
    harness.run_steps(3);
    assert!(harness.state().agent_profile.is_none());
}

fn save_definition(ticket: u64, template: StoredTemplate, new: bool) -> Command {
    Command::Settings(SettingsCommand::SaveTemplate {
        ticket,
        template: Box::new(template),
        new,
    })
}

#[test]
fn 削除済みの接続を保存すると_作り直さず入力を残し_もう一度保存すると新しく追加する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    // 保存を頼む直前に、エージェントのツールなどで削除された。
    let form = edit_form(Some("compatible"), "Renamed");
    let ticket = app.saves.begin(SaveForm::Connection);
    app.on_core(|core| core.drop_connection("compatible", &Shown::default()).ok());
    app.request(Command::Settings(SettingsCommand::SaveConnection {
        ticket,
        draft: Box::new(form.draft()),
    }));
    app.connection_form = Some(form);
    let mut harness = harness(app);
    assert!(harness.state().core.settings.connections.is_empty());
    let form = harness.state().connection_form.as_ref().unwrap();
    assert_eq!((form.name.as_str(), &form.editing), ("Renamed", &None));
    harness.get_by_label("This connection was removed. Saving adds it as a new connection.");
    click(&mut harness, "Save");
    assert!(harness.state().connection_form.is_none());
    let connections = saved(data.path()).connections;
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0].name, "Renamed");
    assert_ne!(connections[0].id, "compatible");
}

#[test]
fn 削除済みの接続を保存しても_入力したキーをキーチェーンに書かない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    let form = ConnectionForm {
        kind: ProviderKind::OpenAI,
        key: "sk-test".to_owned(),
        ..edit_form(Some("removed-connection"), "Gone")
    };
    assert!(app.save_connection(&form).is_err());
    assert_eq!(provider::saved_key("removed-connection"), None);
}

#[test]
fn 削除済みの定義の変更は保存せず_新しい定義は保存する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    app.request(save_definition(1, definition("gone"), false));
    assert!(app.core.templates.is_empty());
    app.request(save_definition(2, definition("made"), true));
    assert_eq!(app.core.templates.len(), 1);
}

#[test]
fn 保存の結果を待つ間は_続けて押しても_1_つだけ追加する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    app.connection_form = Some(edit_form(None, "Local"));
    // 前のフレームで保存を頼み、まだ結果が届いていない。
    app.saves.begin(SaveForm::Connection);
    let mut harness = harness(app);
    click(&mut harness, "Save");
    assert_eq!(harness.state().core.settings.connections.len(), 1);
    assert!(harness.state().connection_form.is_some());
}

#[test]
fn 接続の保存の結果を待つ間も_キャンセルで閉じられ_失敗したら入力が残って直せる() {
    for cancel in [true, false] {
        let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
        app.connection_form = Some(edit_form(None, "Local"));
        let ticket = app.saves.begin(SaveForm::Connection);
        let mut harness = harness(app);
        if cancel {
            click(&mut harness, "Cancel");
            assert!(harness.state().connection_form.is_none());
            continue;
        }
        let write = |harness: &mut Harness<'_, TanacodeApp>, text: &str| {
            let role = egui::accesskit::Role::TextInput;
            let mut fields = harness.get_all_by_role(role);
            let field = fields.find(|field| field.value().as_deref() == Some("Local"));
            let field = field.unwrap();
            // 保存できなかった理由まで送られた後は、名前の欄が見えていないことがある。
            field.scroll_to_me();
            drop(fields);
            harness.run_steps(6);
            let mut fields = harness.get_all_by_role(role);
            let field = fields.find(|field| field.value().as_deref() == Some("Local"));
            field.unwrap().click();
            drop(fields);
            harness.run_steps(2);
            harness.event(egui::Event::Text(text.to_owned()));
            harness.run_steps(2);
        };
        let name = |harness: &Harness<'_, TanacodeApp>| {
            let form = harness.state().connection_form.as_ref();
            form.unwrap().name.clone()
        };
        write(&mut harness, "2");
        assert_eq!(name(&harness), "Local");
        harness
            .state_mut()
            .show_settings_effect(SettingsEffect::Saved {
                ticket,
                result: Err(SaveRefusal {
                    gone: false,
                    reason: "断られた".to_owned(),
                }),
            });
        harness.run_steps(2);
        assert_eq!(name(&harness), "Local");
        write(&mut harness, "2");
        assert_eq!(name(&harness).chars().count(), 6);
    }
}

/// コアが別のスレッドで動くと、頼んでから変わった名前が見えるまでに何フレームも描くことがある。
#[test]
fn 設定の自分の名前は_保存の結果を待つ間は重ねて頼まない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Profile);
    app.settings_profile = Some("hanako".to_owned());
    let waiting = app.saves.begin(SaveForm::ProfilePage);
    let mut harness = harness(app);
    harness.run_steps(3);
    let app = harness.state_mut();
    assert_eq!(app.core.user_name(), app.public.user_name());
    assert_ne!(app.core.user_name(), "hanako");
    assert_eq!(app.settings_profile.as_deref(), Some("hanako"));
    // 結果が届いたら保存できる。
    assert_eq!(app.saves.finish(waiting), Some(SaveForm::ProfilePage));
    harness.run_steps(3);
    let app = harness.state_mut();
    assert_eq!(app.core.user_name(), "hanako");
    assert!(!app.saves.waits(SaveForm::ProfilePage));
    assert_eq!(app.saves.begin(SaveForm::Profile), waiting + 2);
}

/// 待つ間に打てると、保存できて欄を閉じたときに失われる。
#[test]
fn 保存の結果を待つ間は_欄に入力できず_断られたら続けて直せる() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.settings_page = None;
    app.open_profile(Member::User);
    app.profile.as_mut().unwrap().1 = "hanako".to_owned();
    let mut harness = harness(app);
    let typed = |harness: &Harness<'_, TanacodeApp>| {
        let open = harness.state().profile.as_ref();
        open.map(|open| open.1.clone()).unwrap()
    };
    let write = |harness: &mut Harness<'_, TanacodeApp>, text: &str| {
        let field = harness.get_by_role(egui::accesskit::Role::TextInput);
        field.click();
        harness.run_steps(2);
        harness.event(egui::Event::Text(text.to_owned()));
        harness.run_steps(2);
    };
    write(&mut harness, "1");
    assert_eq!(typed(&harness).chars().count(), 7);
    let before = typed(&harness);
    // 頼んだ保存の結果が、まだ届いていない。
    let ticket = harness.state_mut().saves.begin(SaveForm::Profile);
    harness.event(egui::Event::Text("2".to_owned()));
    harness.run_steps(2);
    write(&mut harness, "3");
    assert_eq!(typed(&harness), before);
    harness
        .state_mut()
        .show_settings_effect(SettingsEffect::Saved {
            ticket,
            result: Err(SaveRefusal {
                gone: false,
                reason: "断られた".to_owned(),
            }),
        });
    write(&mut harness, "4");
    assert_eq!(typed(&harness).chars().count(), 8);
}

#[test]
fn 開き直したダイアログは_前の保存の結果で閉じない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    app.store_template(definition("first"));
    let ticket = app.saves.begin(SaveForm::Definition);
    app.request(save_definition(ticket, definition("second"), false));
    // 結果が届く前に閉じて、開き直した。
    app.update_public();
    app.open_agent_profile("definition");
    let harness = harness(app);
    assert_eq!(harness.state().core.templates[0].name, "second");
    assert!(harness.state().agent_profile.is_some());
}

#[test]
fn 接続のキーは_操作の_debug_にも公開した状態にも出ない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    let form = ConnectionForm {
        kind: ProviderKind::OpenAI,
        key: "sk-himitsu".to_owned(),
        ..edit_form(None, "Work")
    };
    let command = Command::Settings(SettingsCommand::SaveConnection {
        ticket: 1,
        draft: Box::new(form.draft()),
    });
    assert!(!format!("{command:?}").contains("himitsu"));
    app.save_connection(&form).unwrap();
    let id = app.core.settings.connections[1].id.clone();
    let public = app.snapshot();
    assert!(!format!("{:?}", public.settings).contains("himitsu"));
    provider::remove_key(&id).unwrap();
}

#[test]
fn チャンネルとエージェントの編集は_使えない名前なら入力を残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.settings_page = None;
    let channel = app.core.channels[0].id.clone();
    app.open_channel_edit(0);
    app.channel_edit.as_mut().unwrap().name = "bad name".to_owned();
    let mut harness = harness(app);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    let editing = harness.state().channel_edit.as_ref().unwrap();
    assert_eq!(
        (editing.name.as_str(), editing.problem),
        ("bad name", Some("channel_name_invalid"))
    );
    harness.state_mut().channel_edit.as_mut().unwrap().name = "renamed".to_owned();
    harness.run_steps(3);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert!(harness.state().channel_edit.is_none());
    let renamed = harness.state().core.channel_index(&channel).unwrap();
    assert_eq!(harness.state().core.channels[renamed].name, "renamed");

    let agent = Member::Agent(harness.state().core.agents[0].key.clone());
    let name = harness.state().core.agents[0].name.clone();
    harness.state_mut().open_profile(agent);
    harness.state_mut().profile.as_mut().unwrap().1 = "bad name".to_owned();
    harness.run_steps(6);
    harness.get_by_label("Save").click();
    harness.run_steps(3);
    assert_eq!(harness.state().core.agents[0].name, name);
    let typed = harness.state().profile.as_ref().map(|open| open.1.as_str());
    assert_eq!(typed, Some("bad name"));
}

#[test]
fn 消えた相手への操作は_ほかのエージェントとチャンネルを変えない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.store_template(definition("reviewer"));
    let names = |app: &TanacodeApp| {
        let agents = app.core.agents.iter().map(|agent| agent.name.clone());
        let channels = app.core.channels.iter();
        let channels = channels.map(|channel| (channel.name.clone(), channel.master_hears_all));
        (agents.collect::<Vec<_>>(), channels.collect::<Vec<_>>())
    };
    let before = names(&app);
    let gone = || "gone".to_owned();
    for command in [
        SettingsCommand::RenameAgent {
            ticket: 1,
            agent: gone(),
            name: "other".to_owned(),
        },
        SettingsCommand::SaveChannel {
            ticket: 2,
            channel: gone(),
            name: "other".to_owned(),
            workspace: None,
            folders: Vec::new(),
        },
        SettingsCommand::SetMasterHearsAll {
            channel: gone(),
            on: true,
        },
        SettingsCommand::AddFromTemplate {
            channel: gone(),
            template: "definition".to_owned(),
        },
    ] {
        app.request(Command::Settings(command));
    }
    assert_eq!(names(&app), before);
}

#[test]
fn エージェントの作業フォルダとツールの変更は_頼んだエージェントだけに残る() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.store_template(definition("reviewer"));
    app.add_member(0, Some("definition"), None).unwrap();
    let [first, second] = [0, 1].map(|index: usize| app.core.agents[index].key.clone());
    let (extra, other) = (dir.path().join("extra"), dir.path().join("other"));
    app.core.agents[0].added_folders = vec![other.clone()];
    app.core.agents[1].added_folders = vec![extra.clone(), other.clone()];
    app.update_public();
    let folder = dir.path().join("moved");
    let builtins = provider::Builtins::from_off(&["web_search".to_owned()]);
    let before = app.core.agents[0].workspace.clone();
    for command in [
        SettingsCommand::RemoveAddedFolder {
            agent: second.clone(),
            folder: extra,
        },
        SettingsCommand::SetAgentFolder {
            agent: second.clone(),
            path: folder.clone(),
        },
        SettingsCommand::SetBuiltins {
            agent: second.clone(),
            builtins,
        },
        SettingsCommand::SetBuiltins {
            agent: "gone".to_owned(),
            builtins,
        },
    ] {
        app.request(Command::Settings(command));
    }
    let agents = &app.core.agents;
    assert_eq!(agents[1].added_folders, std::slice::from_ref(&other));
    assert_eq!(agents[1].workspace, Some(folder.clone()));
    assert!(!agents[1].builtins.web_search);
    assert_eq!(agents[0].added_folders, [other]);
    assert_eq!(agents[0].workspace, before);
    assert!(agents[0].builtins.web_search);
    let db = Db::open(&db::path_in(data.path())).unwrap();
    let stored = db.load_agents().unwrap();
    let stored = |id: &str| stored.iter().find(|agent| agent.id == id).unwrap();
    assert_eq!(stored(&second).workspace, Some(folder));
    assert_eq!(stored(&first).workspace, before);
}

#[test]
fn キーのカードは_あとでを押したカードだけを外し_値を操作に載せない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.settings_page = None;
    for server in ["alpha", "beta"] {
        let names = vec![format!("test-settings-{server}")];
        let server = server.to_owned();
        let event = UiEvent::McpSecret { server, names };
        app.core.agents[0].tx.send(event).unwrap();
    }
    app.handle_events(0.0);
    app.select_agent(0);
    let agent = app.core.agents[0].key.clone();
    let card = app.core.agents[0].secret_cards[0].number;
    app.agent_views
        .of_mut(&agent)
        .secret(&app.core.agents[0].secret_cards[1])
        .inputs[0] = "himitsu".to_owned();
    let dismiss = Command::Settings(SettingsCommand::DismissSecret { agent, card });
    app.request(dismiss);
    let cards = &app.core.agents[0].secret_cards;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].server, "beta");
    // 入力した値は画面だけが持ち、公開した状態には入らない。
    let mut harness = harness(app);
    harness.run_steps(3);
    let public = harness.state().snapshot();
    assert_eq!(public.agents[0].dialogs.secret_cards.len(), 1);
    assert!(!format!("{:?}", public.agents).contains("himitsu"));
}

fn set_read_only(app: &TanacodeApp, on: bool) {
    app.core.db.as_ref().unwrap().set_read_only_for_test(on);
}

#[test]
fn 接続を書けなければ入力を残して理由を出し_もう一度保存すると_1_つだけ追加する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    app.connection_form = Some(ConnectionForm {
        kind: ProviderKind::OpenAI,
        key: "sk-unwritten".to_owned(),
        ..edit_form(None, "Work")
    });
    set_read_only(&app, true);
    let mut harness = harness(app);
    click(&mut harness, "Save");
    let app = harness.state();
    let form = app.connection_form.as_ref().unwrap();
    assert_eq!((form.name.as_str(), &form.editing), ("Work", &None));
    let error = form.error.as_deref().unwrap();
    assert!(
        error.starts_with("Couldn't save the connection: "),
        "{error}"
    );
    assert!(!error.contains("sk-unwritten"), "{error}");
    assert_eq!(app.core.settings.connections.len(), 1);
    assert!(!provider::key_kept("sk-unwritten"));

    set_read_only(harness.state(), false);
    click(&mut harness, "Save");
    assert!(harness.state().connection_form.is_none());
    let connections = saved(data.path()).connections;
    assert_eq!(connections.len(), 2);
    assert_eq!(connections[1].name, "Work");
    assert_eq!(harness.state().core.settings.connections.len(), 2);
    provider::remove_key(&connections[1].id).unwrap();
}

#[test]
fn 接続の変更を書けなければ_接続もキーも前のままにする() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
    let id = "unwritten-edit";
    app.core.settings.connections[0].id = id.to_owned();
    provider::save_key(id, "sk-before").unwrap();
    app.update_public();
    set_read_only(&app, true);
    let form = ConnectionForm {
        key: "sk-after".to_owned(),
        ..edit_form(Some(id), "Renamed")
    };
    assert!(app.save_connection(&form).is_err());
    assert_eq!(app.core.settings.connections[0].name, "Example");
    assert_eq!(provider::saved_key(id).as_deref(), Some("sk-before"));
    provider::remove_key(id).unwrap();
}

#[test]
fn キーの無かった接続を書けなければ_入力したキーを残さない() {
    for (id, before, after) in [
        ("unwritten-no-key", None, None),
        // 前のキーを読み取れないときは、削除せずに新しいキーを残す。
        (
            "unwritten-unreadable",
            Some(provider::UNREADABLE_KEY),
            Some("sk-new"),
        ),
    ] {
        let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut app = settings_app(dir.path(), data.path(), SettingsPage::Connections);
        app.core.settings.connections[0].id = id.to_owned();
        if let Some(key) = before {
            provider::save_key(id, key).unwrap();
        }
        app.update_public();
        set_read_only(&app, true);
        let form = ConnectionForm {
            key: "sk-new".to_owned(),
            ..edit_form(Some(id), "Renamed")
        };
        assert!(app.save_connection(&form).is_err());
        assert_eq!(provider::saved_key(id).as_deref(), after);
        if after.is_some() {
            provider::remove_key(id).unwrap();
        }
    }
}

#[test]
fn 定義を書けなければダイアログと入力を残し_もう一度保存すると_1_つだけ追加する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    app.agent_profile = Some(AgentProfile {
        template: "definition".to_owned(),
        draft: Some(definition("reviewer")),
        ..AgentProfile::default()
    });
    set_read_only(&app, true);
    let mut harness = harness(app);
    click(&mut harness, "Create");
    let app = harness.state();
    assert!(app.core.templates.is_empty());
    let profile = app.agent_profile.as_ref().unwrap();
    assert_eq!(profile.draft.as_ref().unwrap().name, "reviewer");
    let error = profile.error.as_deref().unwrap();
    assert!(
        error.starts_with("Couldn't save the agent definition: "),
        "{error}"
    );

    set_read_only(harness.state(), false);
    click(&mut harness, "Create");
    assert!(harness.state().agent_profile.is_none());
    assert_eq!(harness.state().core.templates.len(), 1);
    let db = Db::open(&db::path_in(data.path())).unwrap();
    assert_eq!(db.load_templates().unwrap().len(), 1);
}

#[test]
fn 定義の変更を書けなければ一覧は前のままで_入力を残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    app.request(save_definition(1, definition("before"), true));
    app.update_public();
    app.open_agent_profile("definition");
    app.agent_profile.as_mut().unwrap().editing = Some(definition("after"));
    set_read_only(&app, true);
    let mut harness = harness(app);
    click(&mut harness, "Save");
    let app = harness.state();
    assert_eq!(app.core.templates[0].name, "before");
    let profile = app.agent_profile.as_ref().unwrap();
    assert_eq!(profile.editing.as_ref().unwrap().name, "after");
    assert!(profile.error.is_some());

    set_read_only(harness.state(), false);
    click(&mut harness, "Save");
    assert!(harness.state().agent_profile.is_none());
    assert_eq!(harness.state().core.templates[0].name, "after");
}

/// 接続を選び、続いている会話があるエージェント（1 番）を 1 人追加した画面。
fn app_with_talking_agent(dir: &Path, data: &Path) -> TanacodeApp {
    let mut app = settings_app(dir, data, SettingsPage::General);
    app.settings_page = None;
    let mut other = app.core.settings.connections[0].clone();
    other.id = "other".to_owned();
    app.core.settings.connections.push(other);
    let models = Ok(vec!["m".to_owned()]);
    let listed = &mut app.core.models_by_connection;
    listed.insert("other".to_owned(), models);
    app.add_member(0, None, Some("reviewer".to_owned()))
        .unwrap();
    let agent = &mut app.core.agents[1];
    agent.persona = Some("file".to_owned());
    agent.persona_prompt = "before".to_owned();
    agent.connection = Some(("compatible".to_owned(), "example-model".to_owned()));
    agent.context_window = Some(1_000);
    agent.provider_session = Some(crate::runtime::ProviderSession {
        kind: ProviderKind::Compatible,
        id: "talk".to_owned(),
        workspace: dir.to_path_buf(),
        history_len: 0,
        wrap_up_left: false,
    });
    let live = &agent.live;
    live.restore_remote_session(Some("remote".to_owned()));
    app.core.save_agent(1);
    app.update_public();
    app
}

/// エージェント（1 番）の設定と、続いている会話。
fn agent_state(app: &TanacodeApp) -> impl PartialEq + std::fmt::Debug + use<> {
    let agent = &app.core.agents[1];
    (
        agent_settings(agent),
        agent.context_window,
        agent.provider_session.as_ref().map(|talk| talk.id.clone()),
        agent.live.remote_session_id(),
    )
}

fn stored_agent(data: &Path, key: &str) -> crate::store::StoredAgent {
    let db = Db::open(&db::path_in(data)).unwrap();
    let agents = db.load_agents().unwrap();
    agents.into_iter().find(|agent| agent.id == key).unwrap()
}

#[test]
fn エージェントの設定を書けなければダイアログと入力を残し_もう一度保存すると反映する() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    let key = app.core.agents[1].key.clone();
    let before = agent_state(&app);
    app.show_agent_edit(agent_settings(&app.core.agents[1]));
    let draft = &mut app.agent_edit.as_mut().unwrap().draft;
    draft.name = "renamed".to_owned();
    draft.persona_prompt = "after".to_owned();
    draft.connection_id = Some("other".to_owned());
    draft.model = Some("m".to_owned());
    draft.context_size = Some(200_000);
    let mut harness = harness(app);
    harness.state_mut().toasts = Default::default();
    set_read_only(harness.state(), true);
    click(&mut harness, "Save");
    let app = harness.state();
    assert_eq!(agent_state(app), before);
    let editing = app.agent_edit.as_ref().unwrap();
    assert_eq!(editing.draft.persona_prompt, "after");
    let error = editing.error.as_deref().unwrap();
    assert!(
        error.starts_with("Couldn't save the agent settings: "),
        "{error}"
    );
    assert!(app.toasts.texts().is_empty(), "{:?}", app.toasts.texts());

    set_read_only(harness.state(), false);
    click(&mut harness, "Save");
    let app = harness.state();
    assert!(app.agent_edit.is_none());
    let agent = &app.core.agents[1];
    assert_eq!(agent.name, "renamed");
    assert_eq!(agent.persona, None);
    assert_eq!(agent.context_window, None);
    // 別の接続に替えたので、前の接続の会話は続けない。
    assert!(agent.provider_session.is_none());
    assert_eq!(agent.live.remote_session_id(), None);
    let stored = stored_agent(data.path(), &key);
    assert_eq!(stored.name, "renamed");
    assert_eq!(stored.persona_prompt, "after");
    assert_eq!(stored.connection_id.as_deref(), Some("other"));
    assert_eq!(stored.context_size, Some(200_000));
    assert!(stored.provider_session.is_none());
}

#[test]
fn 編集のダイアログを開いた後に変えたアイコンは_設定を保存しても戻さない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    let key = app.core.agents[1].key.clone();
    app.show_agent_edit(agent_settings(&app.core.agents[1]));
    let icon = Avatar::Template(3);
    app.set_avatar(&Member::Agent(key.clone()), Some(icon.clone()));
    app.agent_edit.as_mut().unwrap().draft.persona_prompt = "after".to_owned();
    let mut harness = harness(app);
    click(&mut harness, "Save");
    let agent = &harness.state().core.agents[1];
    assert_eq!(agent.persona_prompt, "after");
    assert_eq!(agent.icon, Some(icon.clone()));
    assert_eq!(stored_agent(data.path(), &key).icon, Some(icon.id()));
}

#[test]
fn エージェントの名前を書けなければ_名前を変えずにダイアログと入力を残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    app.open_profile(Member::Agent(app.core.agents[1].key.clone()));
    app.profile.as_mut().unwrap().1 = "renamed".to_owned();
    let mut harness = harness(app);
    harness.state_mut().toasts = Default::default();
    set_read_only(harness.state(), true);
    click(&mut harness, "Save");
    let app = harness.state();
    assert_eq!(app.core.agents[1].name, "reviewer");
    assert_eq!(app.profile.as_ref().unwrap().1, "renamed");
    let texts = app.toasts.texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("Couldn't save the agent settings: "));
    set_read_only(harness.state(), false);
    click(&mut harness, "Save");
    assert!(harness.state().profile.is_none());
    assert_eq!(harness.state().core.agents[1].name, "renamed");
}

#[test]
fn エージェントのツールの変更を書けなければ_何も変えずに失敗を返す() {
    use crate::config_tools::Change;
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    app.store_template(definition("before"));
    let connections = app.core.settings.connections.clone();
    let agent = agent_state(&app);
    let added = ConnectionProfile {
        id: "added".to_owned(),
        name: "Added".to_owned(),
        ..connections[0].clone()
    };
    let renamed = ConnectionProfile {
        name: "Renamed".to_owned(),
        ..connections[0].clone()
    };
    let key = app.core.agents[1].key.clone();
    let changes = || {
        [
            Change::CreateTemplate(StoredTemplate {
                id: "new".to_owned(),
                ..definition("new")
            }),
            Change::UpdateTemplate(definition("after")),
            Change::AddConnection(added.clone()),
            Change::UpdateConnection(renamed.clone()),
            Change::ConfigureAgent {
                key: key.clone(),
                connection: Some(Some(("other".to_owned(), "m".to_owned()))),
                context_size: Some(Some(200_000)),
                builtins_off: Some(vec!["web_search".to_owned()]),
            },
        ]
    };
    set_read_only(&app, true);
    for change in changes() {
        let reply = app.apply_config_change(change);
        assert!(
            reply.contains("できませんでした。（Couldn't save "),
            "{reply}"
        );
    }
    assert_eq!(*app.core.templates, [definition("before")]);
    assert_eq!(app.core.settings.connections, connections);
    assert_eq!(agent_state(&app), agent);
    // 追加していない接続の、キーを入力する欄を開かない。
    assert!(app.connection_form.is_none());

    set_read_only(&app, false);
    for change in changes() {
        let reply = app.apply_config_change(change);
        assert!(!reply.contains("できませんでした"), "{reply}");
    }
    assert_eq!(app.core.templates.len(), 2);
    assert_eq!(app.core.template("definition").unwrap().name, "after");
    let stored = saved(data.path());
    let names = stored.connections.iter().map(|profile| &profile.name[..]);
    assert_eq!(names.collect::<Vec<_>>(), ["Renamed", "Example", "Added"]);
    assert_eq!(stored.connections, app.core.settings.connections);
    let agent = stored_agent(data.path(), &key);
    assert_eq!(agent.connection_id.as_deref(), Some("other"));
    assert_eq!(agent.builtins_off, ["web_search"]);
}

/// スマホからの頼み（JSON）を行い、返事を返す。
fn ask_from_phone(app: &mut TanacodeApp, message: Value) -> Value {
    use crate::remote_app as ra;
    let (sender, mut answer) = tokio::sync::oneshot::channel();
    let to = ra::Answer::to(sender);
    let command = match ra::parse_definition_request(&message) {
        Some(request) => ra::Command::Definition(ra::DefinitionRequest {
            answer: to,
            ..request
        }),
        None => ra::parse_screen_command(&message, to).unwrap(),
    };
    app.apply_remote_command(command, 0.0);
    answer.try_recv().unwrap()
}

#[test]
fn スマホからの保存を書けなければ_何も変えずに理由を返す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    app.store_template(definition("before"));
    let key = app.core.agents[1].key.clone();
    let agent = agent_state(&app);
    let open = |app: &mut TanacodeApp, id: &str, of: &str| {
        let open = json!({ "kind": "def_open", "definition": id, "of": of });
        ask_from_phone(app, open)["definition"]["version"].clone()
    };
    let save = |id: &str, of: &str, name: &str, version: &Value| {
        json!({ "kind": "def_save", "definition": id, "of": of, "version": version,
            "name": name, "icon": "template:3", "prompt": "after", "connection": "other",
            "model": "m", "effort": null, "context_size": 200_000 })
    };
    let asks = [
        save("new", "", "new", &Value::Null),
        save("definition", "", "after", &open(&mut app, "definition", "")),
        save(&key, "agent", "renamed", &open(&mut app, &key, "agent")),
        json!({ "kind": "agent_definition", "agent": key }),
    ];
    set_read_only(&app, true);
    let reason = app.core.l.t("remote_app_def_save_failed");
    for ask in &asks {
        app.toasts = Default::default();
        let reply = ask_from_phone(&mut app, ask.clone());
        assert_eq!(reply["state"], "refused", "{ask}");
        assert_eq!(reply["reason"], reason, "{ask}");
        // 保存したとは知らせない。
        let texts = app.toasts.texts();
        assert_eq!(texts.len(), 1, "{texts:?}");
        assert!(
            texts[0].starts_with("Couldn't save the agent "),
            "{texts:?}"
        );
    }
    assert_eq!(*app.core.templates, [definition("before")]);
    assert_eq!(agent_state(&app), agent);

    set_read_only(&app, false);
    for ask in &asks {
        let reply = ask_from_phone(&mut app, ask.clone());
        assert!(
            reply["state"] == "saved" || reply["state"] == "done",
            "{reply}"
        );
    }
    let names = app.core.templates.iter().map(|template| &template.name[..]);
    assert_eq!(names.collect::<Vec<_>>(), ["after", "new", "renamed"]);
    let agent = stored_agent(data.path(), &key);
    assert_eq!(agent.name, "renamed");
    assert_eq!(agent.icon.as_deref(), Some("template:3"));
    assert_eq!(agent.connection_id.as_deref(), Some("other"));
}
