//! 終了、「元に戻す」、フレームの入口のテスト。

use super::*;
use crate::core::{InputEffect, InputPlace, Returned, ReturnedFiles, ReturnedInput, Unsaved};
use crate::onepassword::CredentialLink;
use egui_kittest::kittest::Queryable;

#[test]
fn 終了の保存中にコアが取り消した文も_下書きに保存してから閉じる() {
    let (mut app, _, _dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    app.save_channel(0);
    let channel = app.core.channels[0].id.clone();
    let returned = ReturnedInput {
        place: InputPlace::Channel(channel.clone()),
        at: Returned::Back,
        text: "取り消した文".to_owned(),
        inserted: None,
        pastes: Vec::new(),
        files: ReturnedFiles::Held(Vec::new()),
        quote: None,
    };
    app.core
        .ask_screen(Effect::Input(InputEffect::Return(Box::new(returned))));
    app.prepare_quit();
    let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
    let draft = drafts.iter().find(|draft| draft.id == channel).unwrap();
    assert_eq!(draft.text, "取り消した文");
}

#[test]
fn 終了してよいと決めたことは_同じフレームで公開し_次のフレームから処理を進めない() {
    let (app, _, _dir) = app();
    let mut harness = frames(app);
    harness.run_steps(2);
    let app = harness.state_mut();
    assert!(!app.public.leaving);
    let answer = app.on_core(|core| core.request_quit(1.0, &Unsaved::default()));
    assert_eq!(answer, QuitAnswer::Ready);
    assert!(app.public.leaving);
    app.core.agents[1].name = "変えた名前".to_owned();
    let ctx = app.ctx.clone();
    app.advance(&ctx);
    assert_ne!(app.public.agents[1].name, "変えた名前");
}

#[test]
fn 外した一_password_のアイテムは_戻せて_登録し直したサイトは上書きしない() {
    let (mut app, _, _dir) = app();
    let link = |site: &str, id: &str| CredentialLink {
        site: site.to_owned(),
        link: format!(
            "https://start.1password.com/open/i?a={0}&v={0}&i={0}",
            id.repeat(26)
        ),
    };
    let (first, second) = (link("a.example.com", "a"), link("b.example.com", "b"));
    app.core.settings.credential_links = vec![second.clone()];
    let action = UndoAction::RemovedCredentialLink {
        link: first.clone(),
        position: 0,
    };
    app.undo_now(action.clone());
    let sites = |app: &TanacodeApp| -> Vec<String> {
        let links = app.core.settings.credential_links.iter();
        links.map(|link| link.site.clone()).collect()
    };
    assert_eq!(sites(&app), ["a.example.com", "b.example.com"]);
    app.core.settings.credential_links = vec![link("a.example.com", "c"), second];
    let before = app.core.settings.credential_links.clone();
    app.undo_now(action);
    assert_eq!(app.core.settings.credential_links, before);
}

#[test]
fn メンションが届くと_ほかのアプリを使っているときだけ_注意を引くよう頼む() {
    for focused in [true, false] {
        let (mut app, _, _dir) = app();
        app.core.attention = true;
        let screen = Screen {
            shown: app.shown_at(1.0),
            focused,
            bottom: Default::default(),
            open: Default::default(),
            close: None,
            ranges: Default::default(),
        };
        app.core.step(screen, 1);
        assert!(!app.core.attention);
        let asked = app.core.take_effects().contains(&Effect::Attention);
        assert_eq!(asked, !focused);
    }
}

#[test]
fn 閉じる要求が通らなければ_下書きを保存済みとせず_通れば_同じ回に保存する() {
    let (mut app, _, _dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    app.save_channel(0);
    app.save_drafts();
    app.channel_input = "書きかけ".to_owned();
    app.core.agents[1].busy = true;
    let saved = |app: &TanacodeApp| {
        let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
        drafts.into_iter().any(|draft| draft.text == "書きかけ")
    };
    assert_eq!(app.step(1.0, true, true), Some(QuitAnswer::AskBusy));
    assert!(!saved(&app));
    assert_ne!(app.draft_signature(), app.draft_seen.0);
    // 前の要求で渡した保存は残らず、要求が無い回には何も答えない。
    app.core.agents[1].busy = false;
    assert_eq!(app.step(2.0, true, false), None);
    assert!(!saved(&app));
    assert_eq!(app.step(3.0, true, true), Some(QuitAnswer::Ready));
    assert!(saved(&app) && app.public.leaving);
}

#[test]
fn 出していた物が無くなって移る先は_届くまでにほかの場所へ移っていたら従わず_元に戻すと必ず移る() {
    let (mut app, _, dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    let first = app.core.channels[0].id.clone();
    let draft = ChannelDraft {
        name: "次".to_owned(),
        workspace: Some(dir.path().to_path_buf()),
        ..ChannelDraft::default()
    };
    let index = app.create_channel_with(&draft).unwrap();
    let second = app.core.channels[index].id.clone();
    let archive = Command::Lists(ListsCommand::ArchiveChannel {
        channel: second.clone(),
    });
    app.select_channel(index);
    app.request(archive);
    // 結果が届く前に、受信箱を開いた。
    app.select_inbox();
    app.show_effects();
    assert!(app.view == OpenView::Inbox);
    let undo = app.toasts.take_pending(|_| true);
    app.undo(undo[0].clone());
    app.show_effects();
    assert_eq!(app.open_channel(), Some(second.as_str()));
    assert!(app.view != OpenView::Channel(Some(first)));
}

#[test]
fn 書き出しのダイアログは_別の会話へ移っても出したままにする() {
    let (mut app, _, _dir) = app();
    for index in [1, 2] {
        let row = ChatItem::User("依頼".to_owned());
        app.core.agents[index].items.push(row);
    }
    app.select_agent(1);
    app.open_export(1);
    let title = app.core.l.t("export_to");
    let mut harness = frames(app);
    harness.run_steps(3);
    assert!(harness.query_all_by_label(&title).next().is_some());
    harness.state_mut().select_agent(2);
    harness.run_steps(3);
    assert!(harness.query_all_by_label(&title).next().is_some());
}

#[test]
fn 最後の1つのチャンネルを元に戻しても_最初の未読に線を引く() {
    let (mut app, _, _dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    app.save_channel(0);
    let id = app.core.channels[0].id.clone();
    let name = app.core.channels[0].name.clone();
    // 別の会話を見ている間に届いたので、未読のまま残る。
    app.select_agent(1);
    app.agent_post(0, &name, None, "報告".to_owned(), Vec::new(), 0.0);
    let first = app.core.channels[0].posts.last().unwrap().id.clone();
    app.update_public();
    app.request(Command::Lists(ListsCommand::ArchiveChannel {
        channel: id.clone(),
    }));
    app.show_effects();
    assert!(app.public.channels.is_empty());
    let undo = app.toasts.take_pending(|_| true);
    app.undo_now(undo[0].clone());
    assert_eq!(app.open_channel(), Some(id.as_str()));
    assert!(UnreadLine::before(&app.top_line, &id, &first));
}

#[test]
fn 取り込んだ会話は_押したときの場所にいれば開き_ほかへ移っていたら開かない() {
    // 読み終える前と、読み終えてから画面に届くまでの、どちらで移っても開かない。
    for moved in ["いいえ", "読む間", "届く前", "一覧どうし"] {
        let (mut app, _, dir) = app();
        app.core.settings.connections[0].kind = ProviderKind::Claude;
        app.core.settings.connections[0].claude_dir = dir.path().to_string_lossy().into_owned();
        let connection = app.core.settings.connections[0].id.clone();
        let log = dir.path().join("abc.jsonl");
        let line = serde_json::json!({
            "type": "user", "cwd": dir.path(), "message": { "role": "user", "content": "依頼" }
        });
        std::fs::write(&log, line.to_string()).unwrap();
        let mut dialog = crate::import::ImportDialog {
            connection,
            channel: app.core.channels[0].id.clone(),
            selected: Some("abc".to_owned()),
            found: Some(vec![provider::FoundConversation {
                id: "abc".to_owned(),
                cwd: dir.path().to_path_buf(),
                title: "依頼".to_owned(),
                updated_at: 0,
                path: log,
            }]),
            ..Default::default()
        };
        app.update_public();
        if moved == "一覧どうし" {
            app.select_inbox();
        } else {
            app.select_channel(0);
        }
        let mut shown = app.shown_now();
        app.core.begin_import(&mut dialog, Some(&mut shown));
        assert!(dialog.reading, "{:?}", dialog.error);
        match moved {
            "読む間" => app.select_agent(1),
            "一覧どうし" => app.set_view(View::Threads),
            _ => {}
        }
        let count = app.core.agents.len();
        crate::test_wait::until("取り込みが終わる", || {
            app.update_public();
            let mut shown = app.shown_now();
            app.core.finish_imports(&mut shown);
            app.core.agents.len() > count
        });
        app.update_public();
        if moved == "届く前" {
            app.set_view(View::Agent(1));
        }
        let before = app.view.clone();
        app.show_effects();
        let made = OpenView::Agent(app.core.agents[count].key.clone());
        if moved == "いいえ" {
            assert!(app.view == made);
        } else {
            assert!(app.view == before && app.view != made, "{moved}");
        }
    }
}
