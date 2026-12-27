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
    app.apply_list_action(Some(ListAction::Archived(kind)), 0.0);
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
    assert_eq!(agents[1..].iter().filter(|agent| agent.archived).count(), 1);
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
