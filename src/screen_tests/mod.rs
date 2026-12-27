//! 公開した状態を読み、操作を頼む形に置き換えた画面のテスト（`docs/core-separation.md` の「段階 5 の進め方」）。
//!
//! 担当ごとにファイルを分けています。どの画面にも当てはまるテストと、共通の用意はここに置きます。

mod channels;
mod closing;
mod input;
mod lists;
mod settings;
mod talk;
mod whole;

use super::thread_work_tests::app;
use super::*;
use crate::inbox::Filter;
use egui_kittest::Harness;

/// 本物のウィンドウと同じ順（描かずに進める処理、描画）で進める画面。
fn frames(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(|ui, app: &mut TanacodeApp| app.frame(ui), app)
}

/// 描くだけで公開した状態が変わると、描き直しを頼み続ける。設定などは、同じ値を書くだけでも変わったことになる。
#[test]
fn どの画面と設定のページでも_描くだけでは公開した状態が変わらない() {
    let (mut app, posts, _dir) = app();
    let id = app.core.channels[0].id.clone();
    let core = &mut *app.core;
    core.channels[0].post(
        Member::Agent(core.agents[1].key.clone()),
        "返信".to_owned(),
        Some(posts[0].clone()),
        vec![Member::User],
    );
    app.core.saved.save(&posts[1], &id, 1);
    let mut harness = frames(app);
    let mut unchanged = |name: String, open: &dyn Fn(&mut TanacodeApp)| {
        open(harness.state_mut());
        harness.run_steps(4);
        let before = Arc::clone(&harness.state().public);
        harness.run_steps(3);
        assert!(
            Arc::ptr_eq(&before, &harness.state().public),
            "{name} を描くだけで、公開した状態が変わりました"
        );
    };
    for filter in [Filter::Unread, Filter::All, Filter::Saved] {
        unchanged(format!("受信箱 {filter:?}"), &|app| {
            app.select_inbox();
            app.inbox_filter = filter;
        });
    }
    unchanged("スレッドの一覧".to_owned(), &TanacodeApp::select_threads);
    unchanged("下書き".to_owned(), &TanacodeApp::select_drafts);
    unchanged("会話".to_owned(), &|app| app.select_agent(1));
    unchanged("チャンネル".to_owned(), &|app| app.select_channel(0));
    unchanged("スレッド".to_owned(), &|app| {
        app.open_thread(posts[0].clone());
    });
    for page in SettingsPage::ALL {
        unchanged(format!("設定 {}", page.label_key()), &|app| {
            app.settings_page = Some(page);
        });
    }
}

#[test]
fn 作ったチャンネルとアーカイブの後に移る先は_移るときに公開してある() {
    let (mut app, _, dir) = app();
    let first = app.core.channels[0].id.clone();
    let draft = ChannelDraft {
        name: "次".to_owned(),
        workspace: Some(dir.path().to_path_buf()),
        ..ChannelDraft::default()
    };
    let index = app.create_channel_with(&draft).unwrap();
    let second = app.core.channels[index].id.clone();
    app.select_channel(index);
    assert!(app.snapshot().channel(&second).is_some());
    assert_eq!(app.open_channel(), Some(second.as_str()));
    app.archive_channel_with_undo(index);
    assert_eq!(app.open_channel(), Some(first.as_str()));
    let public = app.snapshot();
    assert!(public.channel(&first).is_some());
    assert!(public.channel(&second).is_none());
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "公開する前に読みました")]
fn コアを直接変えて公開せずに読むと_テストが失敗する() {
    let (mut app, _, _dir) = app();
    app.update_public();
    app.core.channels[0].name = "別の名前".to_owned();
    app.snapshot();
}
