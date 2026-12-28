//! 削除、アプリの設定、アイコン、名前、チャンネルの設定を書けなかったとき、何も変えずに理由を知らせるかのテスト。

use super::*;
use crate::{
    config_tools::{AppChange, Change},
    core::SettingList,
    onepassword::CredentialLink,
    settings::JudgeModel,
    tool_groups::ToolGroup,
};

/// 1Password のアイテムのリンク（読める形の、実在しない物）。
const ITEM: &str = "https://start.1password.com/open/i?a=AAAAAAAAAAAAAAAAAAAAAAAAAA&v=bbbbbbbbbbbbbbbbbbbbbbbbbb&i=cccccccccccccccccccccccccc&h=my.1password.com";

fn shown_texts(app: &TanacodeApp) -> Vec<String> {
    let texts = app.toasts.texts();
    texts.into_iter().map(str::to_owned).collect()
}

/// 前のお知らせを消して頼み、画面に反映してから、出たお知らせを返す。
fn ask(harness: &mut Harness<'_, TanacodeApp>, command: SettingsCommand) -> Vec<String> {
    harness.state_mut().toasts = Default::default();
    harness.state_mut().request(Command::Settings(command));
    harness.run_steps(3);
    shown_texts(harness.state())
}

/// どの項目も、今の値と違う値に変える操作。
fn all_changes() -> Vec<SettingChange> {
    let link = |site: &str| CredentialLink {
        site: site.to_owned(),
        link: ITEM.to_owned(),
    };
    vec![
        SettingChange::Notifications(!Settings::default().notifications),
        SettingChange::UsageResume(!Settings::default().usage_resume),
        SettingChange::AutoTranslate(!Settings::default().auto_translate),
        SettingChange::AutoCompact(crate::compact::AUTO_PERCENTS[0]),
        SettingChange::ContextWindow(Some(123_456)),
        SettingChange::LiveIdleMinutes(7),
        SettingChange::ArchiveRetention(crate::archive_retention::Retention::Days30),
        SettingChange::UpdateOnQuit(!Settings::default().update_on_quit),
        SettingChange::ToolGroup {
            group: ToolGroup::ALL[0],
            on: false,
        },
        SettingChange::AlwaysAllow {
            tool: permission::BUILTIN_TOOLS[0].0.to_owned(),
            on: true,
        },
        SettingChange::McpToolOffered {
            tool: "server__tool".to_owned(),
            offered: false,
        },
        SettingChange::JudgeModel(Some(JudgeModel {
            connection: "other".to_owned(),
            model: "m".to_owned(),
        })),
        SettingChange::DefaultModel("changed".to_owned()),
        SettingChange::DefaultEffort(Some("high".to_owned())),
        SettingChange::DefaultConnection("other".to_owned()),
        SettingChange::ClaudePath("/opt/claude".to_owned()),
        SettingChange::AllowBrowserHost("added.example".to_owned()),
        SettingChange::ForbidBrowserHost("kept.example".to_owned()),
        SettingChange::AddOutputFolder(".claude/added".to_owned()),
        SettingChange::RemoveOutputFolder(".claude/kept".to_owned()),
        SettingChange::AddCredentialLink(link("added.example")),
        SettingChange::RemoveCredentialLink {
            site: "kept.example".to_owned(),
        },
        SettingChange::RemoteAddress {
            url: "https://remote.example".to_owned(),
            port: 45_678,
        },
        SettingChange::Language("ja".to_owned()),
    ]
}

/// 一覧に 1 つずつ入った設定を保存してある画面。
fn app_with_lists(dir: &Path, data: &Path) -> TanacodeApp {
    let mut app = app_with_talking_agent(dir, data);
    let settings = &mut app.core.settings;
    settings.browser_hosts = vec!["kept.example".to_owned()];
    settings.output_folders = vec![".claude/kept".to_owned()];
    settings.credential_links = vec![CredentialLink {
        site: "kept.example".to_owned(),
        link: ITEM.to_owned(),
    }];
    app.core.save_settings().unwrap();
    app.update_public();
    app
}

#[test]
fn 設定を書けなければ_どの項目も変えずに失敗を知らせ_もう一度変えると残る() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut harness = harness(app_with_lists(dir.path(), data.path()));
    let state = |harness: &Harness<'_, TanacodeApp>| {
        let core = &harness.state().core;
        (Settings::clone(&core.settings), core.model.clone())
    };
    let before = state(&harness);
    let stored = saved(data.path());
    set_read_only(harness.state(), true);
    for change in all_changes() {
        let name = format!("{change:?}");
        let texts = ask(&mut harness, SettingsCommand::Change(change));
        assert_eq!(texts.len(), 1, "{name}: {texts:?}");
        assert!(
            texts[0].starts_with("Couldn't save the settings"),
            "{name}: {texts:?}"
        );
        assert_eq!(state(&harness), before, "{name}");
    }
    assert_eq!(saved(data.path()), stored);
    // 動いている物にも反映していない。
    let engine = harness.state().core.agents[1].permissions.clone();
    let added = ".claude/added".to_owned();
    assert!(!engine.lock().unwrap().output_folders().contains(&added));
    assert!(!crate::locale::is_japanese());

    set_read_only(harness.state(), false);
    for change in all_changes() {
        let name = format!("{change:?}");
        let before = state(&harness);
        let texts = ask(&mut harness, SettingsCommand::Change(change));
        assert!(!texts.iter().any(|text| text.contains("save")), "{texts:?}");
        assert_ne!(state(&harness), before, "{name}");
        assert_eq!(saved(data.path()), state(&harness).0, "{name}");
    }
}

#[test]
fn 一覧への追加と削除を書けなければ_入力を残し_元に戻すお知らせを出さない() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut harness = harness(app_with_lists(dir.path(), data.path()));
    let typed = |app: &TanacodeApp| {
        [
            app.browser_host_input.clone(),
            app.output_folder_input.clone(),
            app.credential_site_input.clone(),
            app.credential_link_input.clone(),
        ]
    };
    let fill = |app: &mut TanacodeApp| {
        app.browser_host_input = "added.example".to_owned();
        app.output_folder_input = ".claude/added".to_owned();
        app.credential_site_input = "added.example".to_owned();
        app.credential_link_input = "link".to_owned();
    };
    fill(harness.state_mut());
    let filled = typed(harness.state());
    let lists = |harness: &mut Harness<'_, TanacodeApp>| {
        let changes = all_changes().into_iter().filter(|change| {
            matches!(
                change,
                SettingChange::AllowBrowserHost(_)
                    | SettingChange::ForbidBrowserHost(_)
                    | SettingChange::AddOutputFolder(_)
                    | SettingChange::RemoveOutputFolder(_)
                    | SettingChange::AddCredentialLink(_)
                    | SettingChange::RemoveCredentialLink { .. }
            )
        });
        let ask = |change| ask(harness, SettingsCommand::Change(change));
        changes.flat_map(ask).collect::<Vec<_>>()
    };
    set_read_only(harness.state(), true);
    let texts = lists(&mut harness);
    assert_eq!(texts.len(), 6);
    let failed = |text: &String| text.starts_with("Couldn't save the settings");
    assert!(texts.iter().all(failed), "{texts:?}");
    assert_eq!(typed(harness.state()), filled);

    set_read_only(harness.state(), false);
    let texts = lists(&mut harness);
    // 追加では何も出さず、外したときだけ「元に戻す」付きで知らせる。
    assert_eq!(texts.len(), 3, "{texts:?}");
    let named = |text: &String| text.contains("kept");
    assert!(texts.iter().all(named), "{texts:?}");
    assert!(typed(harness.state()).iter().all(String::is_empty));
    // ほかの一覧の入力は消さない。
    fill(harness.state_mut());
    let added = SettingsEffect::Added(SettingList::OutputFolders);
    harness.state_mut().show_settings_effect(added);
    let left = typed(harness.state());
    assert_eq!((left[0].as_str(), left[1].as_str()), ("added.example", ""));
}

#[test]
fn 途中まで変えたコンテキストの大きさを書けなければ_欄を今の設定に戻す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.context_window_input = "50000".to_owned();
    let mut harness = harness(app);
    assert_eq!(harness.state().core.settings.context_window, None);
    set_read_only(harness.state(), true);
    let change = SettingChange::ContextWindow(Some(50_000));
    ask(&mut harness, SettingsCommand::Change(change));
    assert_eq!(harness.state().core.settings.context_window, None);
    assert_eq!(harness.state().context_window_input, "");
}

#[test]
fn 接続の削除を書けなければ_接続もキーもエージェントの選択もそのまま残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    let id = "undeleted-connection";
    app.core.settings.connections[1].id = id.to_owned();
    app.core.settings.connections[1].kind = ProviderKind::OpenAI;
    app.core.settings.provider = Some(id.to_owned());
    app.core.agents[1].connection = Some((id.to_owned(), "m".to_owned()));
    app.core.save_agent(1);
    app.core.save_settings().unwrap();
    provider::save_key(id, "sk-kept").unwrap();
    app.update_public();
    let mut harness = harness(app);
    let state = |app: &TanacodeApp| {
        let core = &app.core;
        let chosen = core.agents[1].connection.clone();
        (Settings::clone(&core.settings), core.model.clone(), chosen)
    };
    let before = state(harness.state());
    let remove = || SettingsCommand::RemoveConnection { id: id.to_owned() };
    set_read_only(harness.state(), true);
    let texts = ask(&mut harness, remove());
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("Couldn't delete the connection"));
    assert_eq!(state(harness.state()), before);
    assert_eq!(provider::saved_key(id).as_deref(), Some("sk-kept"));

    set_read_only(harness.state(), false);
    ask(&mut harness, remove());
    let stored = saved(data.path());
    assert_eq!(stored.connections.len(), 1);
    assert_eq!(stored.provider.as_deref(), Some("compatible"));
    assert_eq!(provider::saved_key(id), None);
    assert_eq!(harness.state().core.agents[1].connection, None);
}

#[test]
fn 定義の削除を書けなければ一覧に残し_もう一度削除すると消える() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::Templates);
    app.store_template(definition("kept"));
    app.update_public();
    let mut harness = harness(app);
    let delete = || SettingsCommand::DeleteTemplate {
        id: "definition".to_owned(),
    };
    set_read_only(harness.state(), true);
    let texts = ask(&mut harness, delete());
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("Couldn't delete the agent definition"));
    assert_eq!(*harness.state().core.templates, [definition("kept")]);
    set_read_only(harness.state(), false);
    ask(&mut harness, delete());
    assert!(harness.state().core.templates.is_empty());
    let db = Db::open(&db::path_in(data.path())).unwrap();
    assert!(db.load_templates().unwrap().is_empty());
}

#[test]
fn アイコンと名前とチャンネルとエージェントの設定を書けなければ_前のままにする() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let moved = dir.path().join("moved");
    let extra = dir.path().join("extra");
    for folder in [&moved, &extra] {
        std::fs::create_dir(folder).unwrap();
    }
    let mut app = app_with_talking_agent(dir.path(), data.path());
    app.core.agents[1].added_folders = vec![extra.clone()];
    app.core.save_agent(1);
    app.update_public();
    let agent = app.core.agents[1].key.clone();
    let channel = app.core.channels[0].id.clone();
    let mut harness = harness(app);
    let state = |app: &TanacodeApp| {
        let (core, agent) = (&app.core, &app.core.agents[1]);
        let channel = &core.channels[0];
        (
            Settings::clone(&core.settings),
            (
                channel.name.clone(),
                channel.workspace.clone(),
                channel.folders.clone(),
                (channel.master_hears_all, channel.updated_at),
            ),
            (
                agent.icon.clone(),
                agent.workspace.clone(),
                agent.added_folders.clone(),
                agent.builtins,
            ),
        )
    };
    let icon = Avatar::from_id("template:3");
    assert!(icon.is_some());
    let hears_all = harness.state().core.channels[0].master_hears_all;
    let commands = || {
        [
            SettingsCommand::SetAvatar {
                member: Member::User,
                avatar: icon.clone(),
            },
            SettingsCommand::RenameUser {
                ticket: None,
                name: "hanako".to_owned(),
            },
            SettingsCommand::SetAvatar {
                member: Member::Agent(agent.clone()),
                avatar: icon.clone(),
            },
            SettingsCommand::SetBuiltins {
                agent: agent.clone(),
                builtins: provider::Builtins::from_off(&["web_search".to_owned()]),
            },
            SettingsCommand::RemoveAddedFolder {
                agent: agent.clone(),
                folder: extra.clone(),
            },
            SettingsCommand::SetAgentFolder {
                agent: agent.clone(),
                path: moved.clone(),
            },
            SettingsCommand::SetMasterHearsAll {
                channel: channel.clone(),
                on: !hears_all,
            },
            SettingsCommand::SetChannelFolder {
                channel: channel.clone(),
                path: moved.clone(),
            },
        ]
    };
    let before = state(harness.state());
    set_read_only(harness.state(), true);
    for command in commands() {
        let name = format!("{command:?}");
        let texts = ask(&mut harness, command);
        assert_eq!(texts.len(), 1, "{name}: {texts:?}");
        assert!(texts[0].starts_with("Couldn't save "), "{name}: {texts:?}");
        assert_eq!(state(harness.state()), before, "{name}");
    }

    set_read_only(harness.state(), false);
    for command in commands() {
        let name = format!("{command:?}");
        let before = state(harness.state());
        let texts = ask(&mut harness, command);
        assert!(
            !texts.iter().any(|text| text.starts_with("Couldn't")),
            "{texts:?}"
        );
        assert_ne!(state(harness.state()), before, "{name}");
    }
    let stored = saved(data.path());
    assert_eq!(stored.user_name, "hanako");
    assert_eq!(stored.user_icon.as_deref(), Some("template:3"));
    let stored = stored_agent(data.path(), &agent);
    assert_eq!(stored.icon.as_deref(), Some("template:3"));
    assert_eq!(stored.workspace, Some(moved.clone()));
    let db = Db::open(&db::path_in(data.path())).unwrap();
    let channels = db.load_channels().unwrap();
    assert_eq!(channels[0].workspace, Some(moved));
    assert_eq!(channels[0].master_hears_all, !hears_all);
}

#[test]
fn チャンネルの編集を書けなければ_名前もフォルダも前のまま_入力を残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let more = tempfile::tempdir().unwrap();
    let mut app = settings_app(dir.path(), data.path(), SettingsPage::General);
    app.settings_page = None;
    app.open_channel_edit(0);
    let edit = app.channel_edit.as_mut().unwrap();
    edit.name = "renamed".to_owned();
    edit.folders = vec![more.path().to_path_buf()];
    let mut harness = harness(app);
    let state = |app: &TanacodeApp| {
        let channel = &app.core.channels[0];
        (channel.name.clone(), channel.folders.clone())
    };
    let before = state(harness.state());
    set_read_only(harness.state(), true);
    click(&mut harness, "Save");
    assert_eq!(state(harness.state()), before);
    let edit = harness.state().channel_edit.as_ref().unwrap();
    assert_eq!(edit.name, "renamed");
    assert_eq!(edit.problem, Some("channel_save_failed"));
    harness.get_by_label("Couldn't save the channel settings");

    set_read_only(harness.state(), false);
    click(&mut harness, "Save");
    assert!(harness.state().channel_edit.is_none());
    let after = ("renamed".to_owned(), vec![more.path().to_path_buf()]);
    assert_eq!(state(harness.state()), after);
}

#[test]
fn 設定の自分の名前を書けなければ_1_度だけ知らせて入力を残す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let app = settings_app(dir.path(), data.path(), SettingsPage::Profile);
    let mut harness = harness(app);
    let before = harness.state().core.user_name().to_owned();
    set_read_only(harness.state(), true);
    harness.state_mut().toasts = Default::default();
    harness.state_mut().settings_profile = Some("hanako".to_owned());
    harness.run_steps(6);
    let texts = shown_texts(harness.state());
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("Couldn't save your profile"));
    assert_eq!(harness.state().core.user_name(), before);
    let typed = |app: &TanacodeApp| app.settings_profile.clone();
    assert_eq!(typed(harness.state()).as_deref(), Some("hanako"));
    // 同じ名前を頼み続けない。
    harness.state_mut().toasts = Default::default();
    harness.run_steps(6);
    assert!(shown_texts(harness.state()).is_empty());

    // 欄に入り直すと、もう一度保存する。
    set_read_only(harness.state(), false);
    harness.state_mut().unsaved_name = None;
    harness.run_steps(6);
    assert_eq!(harness.state().core.user_name(), "hanako");
    assert_eq!(saved(data.path()).user_name, "hanako");
}

#[test]
fn 削除とアプリの設定のツールを書けなければ_何も変えずに失敗を返す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = app_with_talking_agent(dir.path(), data.path());
    app.store_template(definition("kept"));
    let changes = || {
        [
            Change::DeleteTemplate {
                id: "definition".to_owned(),
            },
            Change::RemoveConnection {
                id: "compatible".to_owned(),
            },
            Change::AppSettings(AppChange {
                default: Some(("other".to_owned(), "m".to_owned())),
                effort: Some(Some("high".to_owned())),
                auto_compact: Some(crate::compact::AUTO_PERCENTS[0]),
                context_window: Some(Some(100_000)),
                notifications: Some(!Settings::default().notifications),
                language: Some("ja".to_owned()),
            }),
        ]
    };
    let state = |app: &TanacodeApp| {
        let core = &app.core;
        let chosen = core.agents[1].connection.clone();
        (Settings::clone(&core.settings), core.model.clone(), chosen)
    };
    let before = state(&app);
    set_read_only(&app, true);
    for change in changes() {
        let reply = app.apply_config_change(change);
        assert!(reply.contains("できませんでした。（Couldn't "), "{reply}");
        assert!(!reply.contains("しました"), "{reply}");
    }
    assert_eq!(state(&app), before);
    assert_eq!(*app.core.templates, [definition("kept")]);
    assert!(!crate::locale::is_japanese());

    set_read_only(&app, false);
    for change in changes() {
        let reply = app.apply_config_change(change);
        assert!(!reply.contains("できませんでした"), "{reply}");
    }
    assert!(app.core.templates.is_empty());
    assert_eq!(app.core.agents[1].connection, None);
    let stored = saved(data.path());
    assert_eq!(stored, *app.core.settings);
    assert_eq!(stored.connections.len(), 1);
    assert_eq!(stored.provider.as_deref(), Some("other"));
    assert_eq!(stored.model.as_deref(), Some("m"));
    assert_eq!(stored.context_window, Some(100_000));
    assert_eq!(stored.language, "ja");
}

#[test]
fn スマホからの設定と削除と名前の変更を書けなければ_何も変えずに理由を返す() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let extra = dir.path().join("extra");
    std::fs::create_dir(&extra).unwrap();
    let mut app = app_with_lists(dir.path(), data.path());
    app.store_template(definition("kept"));
    app.core.agents[1].added_folders = vec![extra.clone()];
    app.core.save_agent(1);
    app.update_public();
    let agent = app.core.agents[1].key.clone();
    let channel = app.core.channels[0].id.clone();
    let hears_all = app.core.channels[0].master_hears_all;
    let set =
        |row: &str, value: Value| json!({ "kind": "settings_set", "row": row, "value": value });
    let asks = [
        set("notifications", json!(!Settings::default().notifications)),
        set("context_window", json!(100_000)),
        set(
            &format!("tool_group:{}", ToolGroup::ALL[0].id()),
            json!(false),
        ),
        json!({ "kind": "settings_host", "host": "added.example", "on": true }),
        json!({ "kind": "settings_model", "judge": true, "connection": "other", "model": "m", "effort": null }),
        json!({ "kind": "settings_model", "judge": false, "connection": "other", "model": "m", "effort": null }),
        json!({ "kind": "me_rename", "name": "hanako" }),
        json!({ "kind": "me_icon", "icon": "template:3" }),
        json!({ "kind": "channel_hears_all", "channel": channel, "on": !hears_all }),
        json!({ "kind": "channel_save", "channel": channel, "name": "renamed", "folder": null, "folders": null }),
        json!({ "kind": "talk_builtin", "agent": agent, "name": "web_search", "on": false }),
        json!({ "kind": "talk_remove_folder", "agent": agent, "folder": extra }),
        json!({ "kind": "def_delete", "definition": "definition" }),
    ];
    let state = |app: &TanacodeApp| {
        let core = &app.core;
        let (channel, agent) = (&core.channels[0], &core.agents[1]);
        (
            Settings::clone(&core.settings),
            core.model.clone(),
            core.templates.clone(),
            (channel.name.clone(), channel.master_hears_all),
            (agent.builtins, agent.added_folders.clone()),
        )
    };
    let before = state(&app);
    let reason = app.core.l.t("remote_app_def_save_failed");
    set_read_only(&app, true);
    for ask in &asks {
        let reply = ask_from_phone(&mut app, ask.clone());
        assert_eq!(reply["state"], "refused", "{ask}: {reply}");
        // 書き込みのエラーの原文は、スマホに出さない。
        let kept = [&reason, &app.core.l.t("channel_save_failed")];
        let told = reply["reason"].as_str().unwrap().to_owned();
        assert!(kept.contains(&&told), "{ask}: {reply}");
        assert_eq!(state(&app), before, "{ask}");
    }
    set_read_only(&app, false);
    for ask in &asks {
        let before = state(&app);
        let reply = ask_from_phone(&mut app, ask.clone());
        assert_ne!(reply["state"], "refused", "{ask}: {reply}");
        assert_ne!(state(&app), before, "{ask}");
    }
    assert_eq!(saved(data.path()), *app.core.settings);
}
