//! ファイルやフォルダの選択（`picker`）のテスト。シートは開かず、結果が届いた所から確かめます。

use super::composer::ComposerKey;
use super::picker::{Form, Purpose};
use super::thread_work_tests::app;
use super::*;
use egui_kittest::{Harness, kittest::Queryable};

/// 進行中の選択に結果を届ける。空ならキャンセル。
fn answer(app: &mut TanacodeApp, paths: &[PathBuf]) {
    app.picker.open_for_test().send(paths.to_vec()).unwrap();
    app.update_public();
    app.settle_picker();
    assert!(!app.picker.active());
}

fn key(app: &TanacodeApp, index: usize) -> String {
    app.core.agents[index].key.clone()
}

/// ウィンドウが隠れているときと同じく、描かずに 1 回進める。
fn advance(app: &mut TanacodeApp) {
    let ctx = app.ctx.clone();
    let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| app.advance(ctx));
}

fn write_png(dir: &Path) -> PathBuf {
    let path = dir.join("icon.png");
    image::RgbaImage::from_pixel(30, 20, image::Rgba([9, 8, 7, 255]))
        .save(&path)
        .unwrap();
    path
}

#[test]
fn 画面のスレッドを止める選択ダイアログを使わない() {
    fn scan(dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, found);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "picker_tests.rs" {
                continue;
            }
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                let code = line.split("//").next().unwrap();
                if code.contains("FileDialog") || code.contains("rfd::") {
                    found.push(format!("{name}: {}", code.trim()));
                }
            }
        }
    }
    let mut found = Vec::new();
    scan(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(!found.is_empty());
    for line in found {
        assert!(line.starts_with("picker.rs: "), "{line}");
        assert!(
            !line.replace("AsyncFileDialog", "").contains("FileDialog"),
            "{line}"
        );
    }
}

#[test]
fn 選択中もスマホの一覧とエージェントの出来事と投稿が進む() {
    let (mut app, _, dir) = app();
    let agent = key(&app, 1);
    app.select_agent(1);
    app.select_workspace();
    let result = app.picker.open_for_test();
    let link = app.core.remote_app.link();
    link.clients
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    link.viewing.update(1, |seen| {
        seen.agent = Some("view:threads".to_owned());
        seen.visible = true;
    });
    app.core.agents[2]
        .tx
        .send(UiEvent::Delta("途中まで".to_owned()))
        .unwrap();
    let (post, _) = app.publish(0, Member::User, "選択中の投稿".to_owned(), None, 0.0);
    app.core.agents[2].name = "renamed".to_owned();
    app.core.phone.published = f64::NEG_INFINITY;
    advance(&mut app);
    assert!(app.picker.active());
    let snapshot = (**link.snapshot.borrow()).clone();
    assert!(snapshot.list.contains("renamed"));
    assert!(!snapshot.waits_for("view:threads"));
    assert!(app.core.channels[0].find(&post).is_some());
    assert!(
        app.core.agents[2].items.iter().any(
            |item| matches!(item, ChatItem::Assistant { text, .. } if text.contains("途中まで"))
        )
    );
    // 結果は `advance` が受け取る。
    let folder = dir.path().join("picked");
    result.send(vec![folder.clone()]).unwrap();
    advance(&mut app);
    assert!(!app.picker.active());
    let index = app.core.agent_index(&agent).unwrap();
    assert_eq!(app.core.agents[index].workspace, Some(folder));
}

#[test]
fn 同時に選べるのは1つだけで_選択中はメニューのショートカットを受けない() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    app.select_workspace();
    app.add_folder();
    app.menu_queue
        .push(crate::shortcuts::Shortcut::NewChannel, false);
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(|ui, app: &mut TanacodeApp| app.draw_published(ui), app);
    harness.run_steps(2);
    let app = harness.state_mut();
    assert!(app.channel_draft.is_none());
    assert!(app.menu_queue.take().is_empty());
    let before = app.core.agents[1].added_folders.clone();
    let folder = tempfile::tempdir().unwrap();
    answer(app, &[folder.path().to_path_buf()]);
    // 先に始めた作業フォルダの選択だけが反映される。
    assert_eq!(app.core.agents[1].workspace.as_deref(), Some(folder.path()));
    assert_eq!(app.core.agents[1].added_folders, before);
}

#[test]
fn エージェントの作業フォルダは_選び始めたエージェントに入り_作業が始まっていたら変えない() {
    let (mut app, _, dir) = app();
    let before = app.core.agents[1].workspace.clone();
    let folder = dir.path().join("picked");
    app.select_agent(1);
    app.select_workspace();
    answer(&mut app, &[]);
    assert_eq!(app.core.agents[1].workspace, before);
    // 選択中に、作業が始まった。終わっていても変えない。
    for busy in [true, false] {
        app.core.agents[1].busy = false;
        app.update_public();
        app.select_workspace();
        app.core.agents[1].busy = busy;
        app.core.agents[1].run_id = store::new_id();
        answer(&mut app, std::slice::from_ref(&folder));
        assert_eq!(app.core.agents[1].workspace, before);
        assert_eq!(app.last_error, app.core.l.t("picker_agent_started"));
    }
    // 別のエージェントを表示し、並びが変わっても、選び始めたエージェントに入る。
    let agent = key(&app, 1);
    app.select_workspace();
    app.select_agent(2);
    app.core.agents.swap(1, 2);
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(app.core.agents[2].key, agent);
    assert_eq!(app.core.agents[2].workspace, Some(folder.clone()));
    assert_eq!(app.core.agents[1].workspace, before);
    // アーカイブ済みなら変えない。
    app.select_agent(1);
    app.select_workspace();
    app.core.agents[1].archived = true;
    answer(&mut app, &[folder]);
    assert_eq!(app.core.agents[1].workspace, before);
    assert_eq!(app.last_error, app.core.l.t("picker_agent_gone"));
}

#[test]
fn 追加フォルダは作業中でも入り_エージェントがいなければ知らせる() {
    let (mut app, _, _dir) = app();
    let outside = tempfile::tempdir().unwrap();
    app.select_agent(1);
    app.add_folder();
    answer(&mut app, &[]);
    assert!(app.core.agents[1].added_folders.is_empty());
    app.add_folder();
    app.select_agent(2);
    app.core.agents[1].busy = true;
    answer(&mut app, &[outside.path().to_path_buf()]);
    assert_eq!(app.core.agents[1].added_folders.len(), 1);
    assert!(app.core.agents[2].added_folders.is_empty());
    app.add_folder();
    app.core.agents[2].archived = true;
    answer(&mut app, &[outside.path().to_path_buf()]);
    assert!(app.core.agents[2].added_folders.is_empty());
    assert_eq!(app.last_error, app.core.l.t("picker_agent_gone"));
}

#[test]
fn チャンネルの作業フォルダは_選び始めたチャンネルに入り_追加のダイアログの定義も読み直す() {
    let (mut app, _, dir) = app();
    let before = app.core.channels[0].workspace.clone();
    let folder = dir.path().join("picked");
    std::fs::create_dir_all(folder.join(".claude/agents")).unwrap();
    std::fs::write(
        folder.join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: test\n---\nReview.\n",
    )
    .unwrap();
    let channel = app.core.channels[0].id.clone();
    let purpose = Purpose::ChannelFolder {
        channel: channel.clone(),
    };
    app.pick(purpose.clone());
    answer(&mut app, &[]);
    assert_eq!(app.core.channels[0].workspace, before);
    app.update_public();
    app.open_add_agents(0);
    app.pick(purpose.clone());
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(app.core.channels[0].workspace, Some(folder.clone()));
    let adding = app.add_agents.as_ref().unwrap();
    assert!(adding.personas.iter().any(|one| one.name == "reviewer"));
    // アーカイブ済みなら変えない。
    app.pick(purpose);
    app.core.channels[0].archived = true;
    answer(&mut app, &[dir.path().to_path_buf()]);
    assert_eq!(app.core.channels[0].workspace, Some(folder));
    assert_eq!(app.last_error, app.core.l.t("picker_channel_gone"));
}

#[test]
fn 編集中の欄は_同じダイアログが開いている時だけ入る() {
    let (mut app, _, dir) = app();
    let folder = dir.path().join("picked");
    let before = app.core.channels[0].workspace.clone();
    let shown = |app: &TanacodeApp| app.channel_edit.as_ref().unwrap().workspace.clone();
    app.update_public();
    app.open_channel_edit(0);
    app.pick_field(Form::ChannelEdit);
    answer(&mut app, &[]);
    assert_eq!(shown(&app), before);
    app.pick_field(Form::ChannelEdit);
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(shown(&app), Some(folder.clone()));
    // 保存を押すまで、チャンネルは変わらない。
    assert_eq!(app.core.channels[0].workspace, before);
    // 閉じて開き直したダイアログには入れない。
    app.pick_field(Form::ChannelEdit);
    app.open_channel_edit(0);
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(shown(&app), before);
    app.pick_field(Form::ChannelEdit);
    app.channel_edit = None;
    answer(&mut app, std::slice::from_ref(&folder));
    assert!(app.channel_edit.is_none());
    // チャンネルを作成するダイアログは、Esc で閉じた書きかけを戻しても別に開いた物とみなす。
    app.new_channel();
    app.pick_field(Form::ChannelDraft);
    let mut kept = app.channel_draft.take().unwrap();
    kept.workspace = None;
    app.kept_drafts.channel = Some(kept);
    app.new_channel();
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(app.channel_draft.as_ref().unwrap().workspace, None);
    app.pick_field(Form::ChannelDraft);
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(app.channel_draft.as_ref().unwrap().workspace, Some(folder));
}

#[test]
fn アイコンとスタンプの画像は_開いているダイアログにだけ入る() {
    let (mut app, _, dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.avatars_dir = Some(crate::image_dirs::avatars(data.path()));
    app.core.stamps_dir = Some(crate::image_dirs::stamps(data.path()));
    let source = write_png(dir.path());
    // プロフィールのダイアログは、開いた相手のアイコンだけを変える。
    let member = Member::Agent(key(&app, 1));
    app.update_public();
    app.open_profile(member.clone());
    app.pick_field(Form::ProfileDialog);
    app.update_public();
    answer(&mut app, std::slice::from_ref(&source));
    assert!(matches!(app.core.avatar_of(&member).0, Avatar::Image(_)));
    assert!(!matches!(
        app.core.avatar_of(&Member::User).0,
        Avatar::Image(_)
    ));
    app.update_public();
    app.open_profile(Member::User);
    app.pick_field(Form::ProfileDialog);
    app.profile = None;
    answer(&mut app, std::slice::from_ref(&source));
    assert!(!matches!(
        app.core.avatar_of(&Member::User).0,
        Avatar::Image(_)
    ));
    // スタンプ。
    app.stamp_window = Some(StampDraft::default());
    app.pick_field(Form::Stamp);
    answer(&mut app, std::slice::from_ref(&source));
    assert!(app.stamp_window.as_ref().unwrap().image.is_some());
    // エージェント定義は、次に描くときに欄へ入れる。開き直したら入れない。
    app.new_template();
    app.pick_field(Form::Definition);
    app.update_public();
    answer(&mut app, std::slice::from_ref(&source));
    assert!(app.definition_icon.is_some());
    app.new_template();
    assert!(app.definition_icon.is_none());
}

#[test]
fn 添付は_別の場所を表示していても選び始めた入力欄に入る() {
    let (mut app, _, dir) = app();
    let store = tempfile::tempdir().unwrap();
    app.core.post_images_dir = Some(store.path().to_path_buf());
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "memo").unwrap();
    let folder = dir.path().join("docs");
    std::fs::create_dir(&folder).unwrap();
    app.sync_drafts();
    let channel = ComposerKey::Channel(app.core.channels[0].id.clone());
    app.pick_attachments(channel.clone());
    answer(&mut app, &[]);
    assert!(!app.attachments.contains_key(&channel));
    app.pick_attachments(channel.clone());
    app.select_agent(1);
    app.sync_drafts();
    answer(&mut app, &[file.clone(), folder.clone()]);
    assert_eq!(app.attachments[&channel].len(), 1);
    // フォルダのパスは下書きに入り、表示中の入力欄には入らない。
    assert!(app.agent_view_mut(1).input.is_empty());
    assert!(app.channel_input.is_empty());
    app.select_channel(0);
    app.sync_drafts();
    assert_eq!(app.channel_input, folder.display().to_string());
    // エージェントの入力欄が無くなっていたら捨てて知らせる。
    let agent = ComposerKey::Agent(key(&app, 1));
    app.pick_attachments(agent.clone());
    app.core.agents[1].archived = true;
    answer(&mut app, &[file]);
    assert!(!app.attachments.contains_key(&agent));
    assert_eq!(app.last_error, app.core.l.t("picker_place_gone"));
}

#[test]
fn 書き出しは対象が消えていても保存し_開いているダイアログだけを閉じる() {
    let (mut app, _, dir) = app();
    let to = dir.path().join("work.html");
    app.open_export(1);
    app.pick_export("work.html".to_owned(), "<p>1</p>".to_owned());
    answer(&mut app, &[]);
    assert!(app.exporting.is_some());
    assert!(!to.exists());
    app.pick_export("work.html".to_owned(), "<p>2</p>".to_owned());
    app.core.agents[1].archived = true;
    answer(&mut app, std::slice::from_ref(&to));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "<p>2</p>");
    assert!(app.exporting.is_none());
    // 開き直したダイアログは閉じない。
    app.open_export(2);
    app.pick_export("work.html".to_owned(), "<p>3</p>".to_owned());
    app.open_export(2);
    answer(&mut app, std::slice::from_ref(&to));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "<p>3</p>");
    assert!(app.exporting.is_some());
}

#[test]
fn 添付ファイルは選んだ場所に保存し_元が無ければ知らせる() {
    let (mut app, _, dir) = app();
    let from = dir.path().join("note.txt");
    std::fs::write(&from, "memo").unwrap();
    let to = dir.path().join("copy.txt");
    let save = |app: &mut TanacodeApp, paths: &[PathBuf]| {
        app.pick(Purpose::SaveAttached { from: from.clone() });
        answer(app, paths);
    };
    save(&mut app, &[]);
    assert!(!to.exists());
    save(&mut app, std::slice::from_ref(&to));
    crate::test_wait::until("保存", || {
        std::fs::read_to_string(&to).is_ok_and(|text| text == "memo")
    });
    std::fs::remove_file(&from).unwrap();
    app.last_error.clear();
    save(&mut app, &[dir.path().join("lost.txt")]);
    crate::test_wait::until("失敗の知らせ", || {
        app.settle_attachments();
        !app.last_error.is_empty()
    });
    assert!(
        app.last_error
            .contains(&app.core.l.t("attached_save_failed"))
    );
}

#[test]
fn 案内の作業フォルダは_最初のチャンネルを作る前だけ入る() {
    let (mut app, _, dir) = app();
    let before = app.core.settings.workspace.clone();
    let folder = dir.path().join("picked");
    app.pick(Purpose::WelcomeFolder);
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(app.core.settings.workspace, before);
    app.core.channels.clear();
    app.pick(Purpose::WelcomeFolder);
    answer(&mut app, std::slice::from_ref(&folder));
    assert_eq!(app.core.settings.workspace, Some(folder));
}

#[test]
fn 添付のボタンは選択を始める() {
    let (app, _, _dir) = app();
    let label = app.core.l.t("attach_button");
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(|ui, app: &mut TanacodeApp| app.draw_published(ui), app);
    harness.run_steps(2);
    harness.get_by_label(&label).click();
    harness.run_steps(2);
    let app = harness.state();
    assert_eq!(
        app.picker.purpose_for_test(),
        Some(&Purpose::Attach {
            key: ComposerKey::Channel(app.core.channels[0].id.clone()),
            channel: Some(app.core.channels[0].id.clone()),
        })
    );
}

#[test]
fn チャンネルの編集で_作業フォルダを足し_外せる() {
    let (mut app, _, dir) = app();
    let folder = |name: &str| {
        let path = dir.path().join("more").join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let (front, docs) = (folder("front"), folder("docs"));
    let main = dir.path().join("back");
    std::fs::create_dir_all(&main).unwrap();
    app.core.channels[0].workspace = Some(main.clone());
    app.update_public();
    app.open_channel_edit(0);
    for path in [&front, &docs] {
        app.pick_field(Form::ChannelEditMore);
        answer(&mut app, std::slice::from_ref(path));
    }
    assert_eq!(app.channel_edit.as_ref().unwrap().workspace, Some(main));
    let remove = app.core.l.t("channel_folder_remove");
    let remove = remove.replace("{folder}", &docs.to_string_lossy());
    let (add, save) = (app.core.l.t("channel_folders_add"), app.core.l.t("save"));
    let mut harness = Harness::builder()
        .with_size(Vec2::new(1280.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(|ui, app: &mut TanacodeApp| app.channel_edit_dialog(ui), app);
    harness.run_steps(3);
    assert!(harness.query_by_label(&add).is_some());
    harness.get_by_label(&remove).click();
    // 行が減ってダイアログの高さが変わるので、落ち着いてから保存を押す。
    harness.run_steps(8);
    harness.get_by_label(&save).click();
    harness.run_steps(2);
    let app = harness.state_mut();
    advance(app);
    assert_eq!(app.core.channels[0].folders, [front]);
    assert!(app.channel_edit.is_none());
}
