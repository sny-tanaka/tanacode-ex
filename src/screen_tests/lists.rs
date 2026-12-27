//! 一覧と受信箱、エディタ、ターミナル、ブラウザ（段階 5 の A）のテスト。

use super::*;
use crate::walkthrough::{Mover, Step, Walkthrough};
use egui_kittest::kittest::Queryable;

#[test]
fn 後で見るの操作は_次のフレームで公開した状態に出る() {
    let (mut app, [post, _], _dir) = app();
    let id = app.core.channels[0].id.clone();
    app.core.saved.save(&post, &id, 1);
    app.update_public();
    app.select_inbox();
    app.inbox_filter = Filter::Saved;
    let set = |done: bool| {
        Command::Lists(ListsCommand::SetSavedDone {
            post: post.clone(),
            done,
        })
    };
    app.request(set(true));
    // 頼んだその場では、公開した状態は変わらない。
    assert!(app.core.saved.get(&post).unwrap().done_at.is_some());
    let shown = |app: &TanacodeApp| app.public.lists.saved.get(&post).map(|item| item.done_at);
    assert_eq!(shown(&app), Some(None));
    let mut harness = frames(app);
    harness.run_steps(1);
    assert!(shown(harness.state()).unwrap().is_some());
    harness
        .state_mut()
        .request(Command::Lists(ListsCommand::RemoveSaved {
            post: post.clone(),
        }));
    harness.run_steps(1);
    assert_eq!(shown(harness.state()), None);
    // もう外した投稿への操作は、印を付け直さない。
    harness.state_mut().request(set(false));
    harness.run_steps(1);
    assert_eq!(shown(harness.state()), None);
}

/// ファイルが 2 つある作業フォルダに、マスター（0）、`@a`（1）、`@b`（2）がいる画面。
fn workbench() -> (TanacodeApp, tempfile::TempDir) {
    let (app, _, dir) = app();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("README.md"), "# example\n").unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    (app, dir)
}

/// データベースに保存する画面。
fn stored(dir: &Path, data: &Path) -> TanacodeApp {
    let (app, _, _dir) = app();
    let settings = Settings {
        workspace: Some(dir.to_path_buf()),
        ..Settings::clone(&app.core.settings)
    };
    TanacodeApp::with_store(
        &egui::Context::default(),
        settings,
        true,
        Some(data.to_path_buf()),
    )
}

/// `paths` を順に示すウォークスルー。最後のステップを示している。
fn walkthrough(paths: &[&str], open: bool, moved_by: Mover) -> Walkthrough {
    let step = |path: &&str| Step {
        path: (*path).to_owned(),
        start: 1,
        end: 1,
        title: (*path).to_owned(),
        body: String::new(),
        view: crate::walkthrough::View::File,
    };
    Walkthrough {
        title: "案内".to_owned(),
        steps: paths.iter().map(step).collect(),
        open,
        current: paths.len() - 1,
        aside: None,
        visited: (0..paths.len()).collect(),
        moved_by,
        seq: 1,
        shown: None,
    }
}

#[test]
fn レビューのコメントは_押すとその行を開き_削除しても元の位置に戻せる() {
    let (mut app, dir) = workbench();
    let key = app.agent().key.clone();
    let comment = |path: &str, text: &str| crate::review::ReviewComment {
        path: path.to_owned(),
        start: 1,
        end: 1,
        quote: String::new(),
        text: text.to_owned(),
    };
    let comments = vec![
        comment("README.md", "短くする"),
        comment("src/main.rs", "テストを加える"),
    ];
    app.core.review_comments.insert(key.clone(), comments);
    app.select_agent(0);
    let texts = |app: &TanacodeApp| -> Vec<String> {
        let list = app.core.review_comments[&key].iter();
        list.map(|comment| comment.text.clone()).collect()
    };
    let mut harness = frames(app);
    harness.run_steps(2);
    harness.get_by_label_contains("テストを加える").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().editor.active_path(),
        Some(dir.path().join("src/main.rs").as_path())
    );
    // 1 件目を削除し、トーストから戻す。
    let title = harness.state().core.l.t("review_list_title");
    let delete = harness.state().core.l.t("review_delete");
    harness
        .get_by_label(&title)
        .get_all_by_label(&delete)
        .next()
        .unwrap()
        .click();
    harness.run_steps(2);
    assert_eq!(texts(harness.state()), ["テストを加える"]);
    // トーストが動き終わってから押す。
    harness.run_steps(4);
    let undo = harness.state().core.l.t("undo");
    harness.get_by_label(&undo).click();
    harness.run_steps(2);
    assert_eq!(texts(harness.state()), ["短くする", "テストを加える"]);
}

#[test]
fn 閉じたウォークスルーは_ソース管理から同じステップで開き直せる() {
    let (mut app, dir) = workbench();
    app.select_agent(0);
    app.tab = WorkbenchTab::Scm;
    let key = app.core.agents[0].key.clone();
    let walk = walkthrough(&["README.md", "src/main.rs"], false, Mover::Human);
    app.core.walkthroughs.set(&key, walk);
    let open = app.core.l.t("walkthrough_open");
    let mut harness = frames(app);
    harness.run_steps(2);
    assert!(harness.state().editor.active_path().is_none());
    harness.get_by_role_and_label(Role::Button, &open).click();
    harness.run_steps(2);
    let app = harness.state();
    let walk = app.core.walkthroughs.get(&key).unwrap();
    assert!(walk.open);
    assert_eq!(walk.current, 1);
    assert_eq!(
        app.editor.active_path(),
        Some(dir.path().join("src/main.rs").as_path())
    );
}

#[test]
fn ほかのエージェントのウォークスルーは_そのエージェントを選んだときに開く() {
    let (mut app, dir) = workbench();
    app.core.agents[1].workspace = Some(dir.path().to_path_buf());
    app.select_agent(0);
    let key = app.core.agents[1].key.clone();
    let walk = walkthrough(&["README.md"], true, Mover::Agent);
    app.core.walkthroughs.set(&key, walk);
    let mut harness = frames(app);
    harness.run_steps(2);
    // 見ていないエージェントの物は開かず、見ていないと答える。
    assert!(harness.state().editor.active_path().is_none());
    let shown = |app: &TanacodeApp| app.core.walkthroughs.get(&key).unwrap().shown;
    assert_eq!(
        shown(harness.state()),
        Some((1, crate::walkthrough::Shown::Unseen))
    );
    harness.state_mut().select_agent(1);
    harness.run_steps(2);
    assert_eq!(
        harness.state().editor.active_path(),
        Some(dir.path().join("README.md").as_path())
    );
}

#[test]
fn ソース管理の見せ方を選ぶと_設定に保存する() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut app = stored(dir.path(), data.path());
    app.tab = WorkbenchTab::Scm;
    let tree = app.core.l.t("scm_view_tree");
    let mut harness = frames(app);
    harness.run_steps(2);
    harness.get_by_label(&tree).click();
    harness.run_steps(2);
    let app = harness.state();
    let wanted = Some(crate::scm_tree::ScmLayout::Tree);
    assert_eq!(app.core.settings.scm_layout, wanted);
    let stored = app.core.db.as_ref().unwrap().load_settings().unwrap();
    assert_eq!(stored.unwrap().scm_layout, wanted);
}

#[test]
fn アーカイブの一覧から戻すと_その行だけが一覧から消える() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut app = stored(dir.path(), data.path());
    app.invite_new_agent(0, None, Some("first".to_owned()));
    app.invite_new_agent(0, None, Some("second".to_owned()));
    app.archive_agent_with_undo(1, ArchiveCause::Archive);
    app.archive_agent_with_undo(2, ArchiveCause::Archive);
    app.toasts = Toasts::default();
    let kind = ArchiveKind::Agents(app.core.channels[0].id.clone());
    app.apply_list_action(Some(ListAction::Archived(kind)));
    let restore = app.core.l.t("restore");
    let mut harness = frames(app);
    harness.run_steps(2);
    assert_eq!(harness.get_all_by_label_contains(&restore).count(), 2);
    harness
        .get_all_by_label_contains(&restore)
        .next()
        .unwrap()
        .click();
    harness.run_steps(3);
    assert_eq!(harness.get_all_by_label_contains(&restore).count(), 1);
    let agents = &harness.state().core.agents;
    assert_eq!(agents.iter().filter(|agent| agent.archived).count(), 1);
}

/// `Kept` は、書き換えられる形で借りるだけで変わったことになる。描くだけ、何もしない操作だけでは借りないことを確かめる。
#[test]
fn エディタを描くだけや_何も起きない操作では_レビューのコメントなどを変わったことにしない() {
    let (mut app, dir) = workbench();
    let key = app.core.agents[0].key.clone();
    let comment = crate::review::ReviewComment {
        path: "README.md".to_owned(),
        start: 1,
        end: 1,
        quote: String::new(),
        text: "短くする".to_owned(),
    };
    app.core
        .review_comments
        .insert(key.clone(), vec![comment.clone()]);
    app.core.preparing_worktrees.insert(key.clone());
    app.core.cleaning_worktrees.insert(key.clone());
    app.select_agent(0);
    app.editor.open(dir.path(), &dir.path().join("README.md"));
    app.tab = WorkbenchTab::Editor;
    let mut harness = frames(app);
    harness.run_steps(2);
    let core = &harness.state().core;
    let comments = core.review_comments.share();
    let preparing = core.preparing_worktrees.share();
    let notes = core.preparing_notes.share();
    let cleaning = core.cleaning_worktrees.share();
    let deleted = core.deleted_far.share();
    harness.run_steps(3);
    let core = &mut harness.state_mut().core;
    core.drop_sent_comments(&key, 0);
    // もう用意している worktree は、用意し直さない。
    core.start_prepare(&key, dir.path().to_path_buf(), dir.path().to_path_buf());
    assert!(core.review_comments.is(&comments));
    assert!(core.preparing_worktrees.is(&preparing));
    assert!(core.preparing_notes.is(&notes));
    assert!(core.cleaning_worktrees.is(&cleaning));
    assert!(core.deleted_far.is(&deleted));
    // 送った分を外したときは、変わったことになる。
    core.drop_sent_comments(&key, 1);
    assert!(!core.review_comments.is(&comments));
    assert_eq!(comments[&key], [comment]);
}

fn lists(app: &mut TanacodeApp, command: ListsCommand) {
    app.request(Command::Lists(command));
    app.show_effects();
}

fn review_comment(text: &str) -> crate::review::ReviewComment {
    crate::review::ReviewComment {
        path: "README.md".to_owned(),
        start: 1,
        end: 1,
        quote: String::new(),
        text: text.to_owned(),
    }
}

/// 覚えが DB の今の内容と違えば、`Core::closed_channels` の中の確認でも失敗する（ほかのテストでも確かめている）。
#[test]
fn アーカイブしたチャンネルの覚えは_操作のたびに合い_読めなければ前の物を残す() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut app = stored(dir.path(), data.path());
    app.create_channel();
    let closed = |app: &TanacodeApp| -> Vec<String> {
        let list = app.snapshot().lists.closed_channels.clone();
        list.iter().map(|(_, id, _)| id.clone()).collect()
    };
    assert_eq!(closed(&app), Vec::<String>::new());
    let channel = app.core.channels[1].id.clone();
    let archive = || ListsCommand::ArchiveChannel {
        channel: channel.clone(),
    };
    lists(&mut app, archive());
    assert_eq!(closed(&app), std::slice::from_ref(&channel));
    let restore = ListsCommand::RestoreChannel {
        channel: channel.clone(),
    };
    lists(&mut app, restore);
    assert_eq!(closed(&app), Vec::<String>::new());
    lists(&mut app, archive());
    // DB を読めなければ、0 件とせず前の一覧を残す。
    let db = rusqlite::Connection::open(db::path_in(data.path())).unwrap();
    db.execute_batch("ALTER TABLE channels RENAME TO hidden")
        .unwrap();
    app.core.closed_channels.forget();
    app.update_public();
    assert_eq!(closed(&app), std::slice::from_ref(&channel));
    db.execute_batch("ALTER TABLE hidden RENAME TO channels")
        .unwrap();
    app.core.closed_channels.forget();
    app.update_public();
    assert_eq!(closed(&app), [channel]);
}

#[test]
fn アーカイブの一覧で押した行は_一覧が新しくなるまで押せず_断られたらまた押せる() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut app = stored(dir.path(), data.path());
    app.invite_new_agent(0, None, Some("first".to_owned()));
    app.archive_agent_with_undo(1, ArchiveCause::Archive);
    app.toasts = Toasts::default();
    let key = app.core.agents[1].key.clone();
    let kind = ArchiveKind::Agents(app.core.channels[0].id.clone());
    app.apply_list_action(Some(ListAction::Archived(kind)));
    app.update_public();
    // 押した直後（一覧がまだ前のまま）の形にする。
    app.archive_pressed = Some((key.clone(), Arc::clone(&app.public.lists.archive_list)));
    let restore = app.core.l.t("restore");
    let mut harness = frames(app);
    harness.run_steps(2);
    harness
        .get_by_role_and_label(egui::accesskit::Role::Button, &restore)
        .click();
    harness.run_steps(2);
    assert!(harness.state().core.agents[1].archived);
    // 片付けている最中なので断られても、一覧は新しくなる。
    let app = harness.state_mut();
    app.core.cleaning_worktrees.insert(key.clone());
    app.update_public();
    lists(app, ListsCommand::RestoreAgent { agent: key.clone() });
    app.core.cleaning_worktrees.remove(&key);
    harness.run_steps(2);
    harness
        .get_by_role_and_label(egui::accesskit::Role::Button, &restore)
        .click();
    harness.run_steps(2);
    assert!(!harness.state().core.agents[1].archived);
}

#[test]
fn コメントの削除は_一覧が変わっていても頼んだ物だけを外し_もう無ければ何もしない() {
    let (mut app, _dir) = workbench();
    let key = app.core.agents[0].key.clone();
    let [first, second] = ["1 つ目", "2 つ目"].map(review_comment);
    app.core
        .review_comments
        .insert(key.clone(), vec![first.clone(), second.clone()]);
    let remove = |position: usize, comment: &crate::review::ReviewComment| {
        ListsCommand::RemoveReviewComment {
            agent: key.clone(),
            position,
            comment: comment.clone(),
        }
    };
    // 頼むまでに 1 つ目がスマホで外れて、位置がずれた形。
    app.core.review_comments.get_mut(&key).unwrap().remove(0);
    app.update_public();
    lists(&mut app, remove(0, &first));
    assert_eq!(
        app.core.review_comments[&key],
        std::slice::from_ref(&second)
    );
    assert!(app.toasts.pending().next().is_none());
    lists(&mut app, remove(1, &second));
    assert!(app.core.review_comments[&key].is_empty());
    assert_eq!(app.toasts.pending().count(), 1);
}

#[test]
fn ブラウザのタブは_頼んだエージェントを見ているときだけ出す() {
    let (mut app, _dir) = workbench();
    app.tab = WorkbenchTab::Editor;
    app.select_agent(1);
    let asked = |app: &TanacodeApp, index: usize| ListsEffect::BrowserAsked {
        agent: app.core.agents[index].key.clone(),
    };
    // 届くまでに、別のエージェントへ移っていた。
    let effect = asked(&app, 2);
    app.show_lists_effect(effect);
    assert_eq!(app.tab, WorkbenchTab::Editor);
    let effect = asked(&app, 1);
    app.show_lists_effect(effect);
    assert_eq!(app.tab, WorkbenchTab::Browser);
}

#[test]
fn 受信箱の本文は_同じ内容なら続けて頼まず_読んでいる間に投稿が変わったら頼み直す() {
    let (mut app, [post, _], _dir) = app();
    let channel = app.core.channels[0].id.clone();
    app.core.channels[0].archive = crate::channel::PostArchive::new(Db::memory().unwrap());
    app.update_public();
    let ask = |app: &mut TanacodeApp| {
        let public = app.snapshot();
        let before = app.screen_now() - INBOX_ASK_AGAIN / 2.0;
        app.inbox_asked.at = before;
        app.ask_inbox_bodies(&public, vec![(channel.clone(), vec![post.clone()])]);
        app.inbox_asked.at != before
    };
    assert!(ask(&mut app));
    assert!(!ask(&mut app));
    app.core.channels[0].archive.forget(&channel, &post);
    assert!(ask(&mut app));
}

#[test]
fn アーカイブ済みや無くなった相手への操作は_何もしない() {
    let (mut app, _dir) = workbench();
    let channel = app.core.channels[0].id.clone();
    let agent = app.core.agents[1].key.clone();
    app.archive_agent_with_undo(1, ArchiveCause::Archive);
    app.toasts = Toasts::default();
    let master = app.core.channels[0].master.clone();
    let make = |channel: &str, agent: &str| ListsCommand::MakeMaster {
        channel: channel.to_owned(),
        agent: agent.to_owned(),
    };
    lists(&mut app, make(&channel, &agent));
    lists(&mut app, make("gone", &agent));
    lists(&mut app, ListsCommand::SaveAsTemplate { agent });
    let gone = "gone".to_owned();
    lists(&mut app, ListsCommand::ArchiveChannel { channel: gone });
    assert_eq!(app.core.channels[0].master, master);
    assert!(app.core.templates.is_empty());
    assert_eq!(app.core.channels.len(), 1);
    assert!(app.toasts.texts().is_empty());
}

#[test]
fn _1password_の提案に答えると_ほかの登録を残して_1_件だけ加える() {
    let (mut app, _dir) = workbench();
    let link = |site: &str| {
        crate::onepassword::CredentialLink {
        site: site.to_owned(),
        link: "https://start.1password.com/open/i?a=ABCDEFGHIJKLMNOPQRSTUVWXYZ&v=abcdefghijklmnopqrstuvwxyz&i=abcdefghijklmnopqrstuvwxyz".to_owned(),
    }
    };
    let agent = app.core.agents[0].key.clone();
    let offer = (app.core.browsers).insert_offer_for_test(&agent, link("example.com"));
    // 提案を出している間に、設定で別のサイトが登録された。
    app.core.settings.credential_links = vec![link("example.org")];
    app.update_public();
    let answer = || ListsCommand::AnswerCredentialOffer {
        agent: agent.clone(),
        offer,
        used: true,
    };
    lists(&mut app, answer());
    lists(&mut app, answer());
    let sites: Vec<&str> = (app.core.settings.credential_links.iter())
        .map(|link| link.site.as_str())
        .collect();
    assert_eq!(sites, ["example.com", "example.org"]);
}

#[test]
fn エクスプローラーの印は_見ているエージェントの会話から作る() {
    let (mut app, dir) = workbench();
    app.select_agent(0);
    app.tab = WorkbenchTab::Explorer;
    let read = crate::runtime::Message::Assistant {
        content: String::new(),
        calls: vec![crate::runtime::ToolCall {
            id: "c-1".to_owned(),
            name: "read_workspace_file".to_owned(),
            arguments: serde_json::json!({ "path": "README.md" }),
            metadata: None,
        }],
    };
    app.core.agents[0].set_history(vec![read]);
    let mut harness = frames(app);
    harness.run_steps(3);
    let marks = Arc::clone(&harness.state().public.lists.file_marks);
    assert_eq!(
        marks.files.get(&dir.path().join("README.md")),
        Some(&crate::context_view::Knowledge::Read)
    );
    // 会話が変わらなければ、作り直さない。
    harness.run_steps(2);
    assert!(Arc::ptr_eq(
        &marks,
        &harness.state().public.lists.file_marks
    ));
}

/// 描くだけで公開した状態が変わると、描き直しを頼み続ける（`super` の、画面と設定のテストの続き）。
#[test]
fn 作業台のどのタブとアーカイブの一覧でも_描くだけでは公開した状態が変わらない() {
    let (mut app, dir) = workbench();
    app.select_agent(0);
    app.editor.open(dir.path(), &dir.path().join("README.md"));
    let key = app.core.agents[0].key.clone();
    let comments = vec![review_comment("短くする")];
    app.core.review_comments.insert(key.clone(), comments);
    let walk = walkthrough(&["README.md", "src/main.rs"], true, Mover::Human);
    app.core.walkthroughs.set(&key, walk);
    let kind = ArchiveKind::Agents(app.core.channels[0].id.clone());
    let mut harness = frames(app);
    let unchanged = |harness: &mut Harness<'static, TanacodeApp>, name: &str| {
        harness.run_steps(6);
        let before = Arc::clone(&harness.state().public);
        harness.run_steps(3);
        assert!(
            Arc::ptr_eq(&before, &harness.state().public),
            "{name} を描くだけで、公開した状態が変わりました"
        );
    };
    for tab in [
        WorkbenchTab::Editor,
        WorkbenchTab::Explorer,
        WorkbenchTab::Search,
        WorkbenchTab::Scm,
        WorkbenchTab::Terminal,
        WorkbenchTab::Browser,
    ] {
        harness.state_mut().tab = tab;
        unchanged(&mut harness, &format!("{tab:?}"));
    }
    harness.state_mut().search_mode = crate::post_search::SearchMode::Posts;
    harness.state_mut().tab = WorkbenchTab::Search;
    unchanged(&mut harness, "投稿の検索");
    harness.state_mut().show_archive(Some(kind));
    unchanged(&mut harness, "アーカイブの一覧");
}

#[test]
fn アーカイブの一覧を読めなければ_前の中身を残して知らせ_初めてなら読めなかったと出す() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut app = stored(dir.path(), data.path());
    app.invite_new_agent(0, None, Some("first".to_owned()));
    app.archive_agent_with_undo(1, ArchiveCause::Archive);
    app.create_channel();
    let channel = app.core.channels[1].id.clone();
    lists(&mut app, ListsCommand::ArchiveChannel { channel });
    let agents = ArchiveKind::Agents(app.core.channels[0].id.clone());
    let failed = app.core.l.t("archive_read_failed");
    let db = rusqlite::Connection::open(db::path_in(data.path())).unwrap();
    for (kind, table) in [(ArchiveKind::Channels, "channels"), (agents, "agents")] {
        app.toasts = Toasts::default();
        lists(&mut app, ListsCommand::ShowArchive(Some(kind.clone())));
        let before = app.core.archive_list.share();
        let shown = |list: &Option<(ArchiveKind, Archived)>| {
            let (_, list) = list.clone().unwrap();
            (list.agents, list.channels)
        };
        assert_ne!(shown(&before), (Vec::new(), Vec::new()));
        db.execute_batch(&format!("ALTER TABLE {table} RENAME TO hidden"))
            .unwrap();
        lists(&mut app, ListsCommand::ReadArchive);
        assert_eq!(shown(&app.core.archive_list), shown(&before));
        assert!(app.toasts.texts().iter().any(|text| text.contains(&failed)));
        // 押した行をまた押せるよう、中身が同じでも新しい一覧にする。
        assert!(!app.core.archive_list.is(&before));
        // 前の中身が無ければ、0 件ではなく、読めなかったと出す。
        app.show_archive(None);
        app.show_archive(Some(kind));
        let none = app.core.l.t("archived_none");
        let mut harness = frames(app);
        harness.run_steps(2);
        assert!(harness.query_by_label(&none).is_none());
        assert!(harness.query_all_by_label_contains(&failed).count() > 0);
        app = std::mem::replace(harness.state_mut(), stored(dir.path(), dir.path()));
        db.execute_batch(&format!("ALTER TABLE hidden RENAME TO {table}"))
            .unwrap();
        app.show_archive(None);
    }
}

/// アーカイブしたチャンネルを、起動してから一度も読めていない形。
fn unread_archives(dir: &Path, data: &Path) -> (TanacodeApp, rusqlite::Connection) {
    let mut app = stored(dir, data);
    app.create_channel();
    let channel = app.core.channels[1].id.clone();
    lists(&mut app, ListsCommand::ArchiveChannel { channel });
    let db = rusqlite::Connection::open(db::path_in(data)).unwrap();
    db.execute_batch("ALTER TABLE channels RENAME TO hidden")
        .unwrap();
    app.core.closed_channels = Default::default();
    app.update_public();
    assert!(app.public.lists.closed_unread);
    (app, db)
}

#[test]
fn 投稿の検索でアーカイブを一度も読めていなければ知らせ_読めたら含めて探し直す() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut app, db) = unread_archives(dir.path(), data.path());
    app.tab = WorkbenchTab::Search;
    app.search_mode = crate::post_search::SearchMode::Posts;
    app.post_search.include_archived = true;
    app.post_search.set_query("税率");
    let failed = app.core.l.t("archive_read_failed");
    let mut harness = frames(app);
    harness.run_steps(4);
    assert!(harness.state().post_search.without_archived);
    assert!(harness.query_by_label(&failed).is_some());
    db.execute_batch("ALTER TABLE hidden RENAME TO channels")
        .unwrap();
    harness.state_mut().core.closed_channels.forget();
    harness.run_steps(6);
    assert!(!harness.state().post_search.without_archived);
    assert!(harness.query_by_label(&failed).is_none());
}

#[test]
fn スマホには_アーカイブを読めないことを_0_件や無い物と分けて返す() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut app, db) = unread_archives(dir.path(), data.path());
    let failed = app.core.l.t("archive_read_failed");
    let channels = app.core.archived_channels_for_phone();
    assert_eq!(channels["state"], "refused");
    assert_eq!(channels["reason"], failed);
    // 検索は、含めずに探した結果を出さず、読めるまで待たせる。
    let wanted = crate::remote_app::SearchFor {
        text: "税率".to_owned(),
        channel: None,
        author: None,
        archived: true,
    };
    let place = crate::remote_app::PhonePlace::Search(wanted);
    app.core.search_for_phone(std::slice::from_ref(&place));
    assert!(app.core.phone_preparing(&place));
    db.execute_batch("ALTER TABLE hidden RENAME TO channels")
        .unwrap();
    app.core.closed_channels.forget();
    assert_eq!(app.core.archived_channels_for_phone()["state"], "ready");
    db.execute_batch("ALTER TABLE agents RENAME TO hidden")
        .unwrap();
    let agents = app.core.archived_members(0);
    assert_eq!(
        (&agents["state"], &agents["reason"]),
        (&"refused".into(), &failed.into())
    );
    // 復元と worktree の削除も、無くなったとは答えない。
    assert_eq!(app.core.restore_member(0, "a")["state"], "refused");
    assert_eq!(app.core.clean_member_worktree(0, "a")["state"], "refused");
}

/// テストは自分でフレームを進めるので、描き直しを頼んだかは待ち時間で確かめる。
#[test]
fn アーカイブを読めない間だけ_読み直す時刻の描き直しを頼む() {
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut app, db) = unread_archives(dir.path(), data.path());
    app.toasts = Toasts::default();
    let retry = crate::channel::ARCHIVE_RETRY;
    let wait = |harness: &Harness<'static, TanacodeApp>| {
        harness.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay
    };
    let mut harness = frames(app);
    harness.run_steps(8);
    assert!(wait(&harness) <= retry);
    db.execute_batch("ALTER TABLE hidden RENAME TO channels")
        .unwrap();
    harness.state_mut().core.closed_channels.forget();
    // 起動した直後のほかの描き直しが収まるまで進める。
    crate::test_wait::until("描き直しが収まる", || {
        harness.step();
        wait(&harness) > retry
    });
    assert!(!harness.state().public.lists.closed_failed);
}
