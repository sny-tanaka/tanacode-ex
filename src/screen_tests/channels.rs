//! チャンネルとスレッドの画面のテスト。

use super::super::thread_work_tests::{app, harness};
use super::*;
use crate::notice::NotificationKind;
use egui_kittest::kittest::Queryable;

#[test]
fn 投稿した後に古い一覧から予約を取り消しても_文は入力欄に戻さない() {
    let (mut app, _, _dir) = app();
    let secs = store::now_secs();
    app.channel_input = "あとで送る文".to_owned();
    app.schedule_post(false, secs + 600);
    let scheduled = app.core.scheduled.posts(None)[0].clone();
    app.scheduled_posts_tick(secs + 601, 0.0);
    let posted = |app: &TanacodeApp| {
        let posts = &app.core.channels[0].posts;
        posts
            .iter()
            .filter(|post| post.text == "あとで送る文")
            .count()
    };
    assert_eq!(posted(&app), 1);
    app.channel_input = "書きかけ".to_owned();
    app.cancel_scheduled_post(0, &scheduled);
    assert_eq!(app.channel_input, "書きかけ");
    assert_eq!(posted(&app), 1);
}

#[test]
fn 予約の取り消しを続けて頼んでも_文は一度だけ戻す() {
    let (mut app, _, _dir) = app();
    app.channel_input = "あとで送る文".to_owned();
    app.schedule_post(false, store::now_secs() + 600);
    let scheduled = app.core.scheduled.posts(None)[0].clone();
    app.cancel_scheduled_post(0, &scheduled);
    app.cancel_scheduled_post(0, &scheduled);
    assert_eq!(app.channel_input, "あとで送る文");
}

#[test]
fn 編集を保存できなければ_編集を続けられるよう欄を残す() {
    let (mut app, [first, second], _dir) = app();
    let save = |app: &mut TanacodeApp, post: &str, text: &str| {
        app.editing_post = Some(post.to_owned());
        let action = PostAction::SaveEdit {
            post: post.to_owned(),
            text: text.to_owned(),
        };
        app.post_action(0, action, 0.0);
    };
    let told = |app: &TanacodeApp, text: &str| app.toasts.texts().contains(&text);
    let empty = app.public.l.t("edit_empty");
    assert!(!told(&app, &empty));
    save(&mut app, &first, "  ");
    assert!(told(&app, &empty), "{:?}", app.toasts.texts());
    assert_eq!(app.editing_post.as_ref(), Some(&first));
    assert_eq!(app.core.channels[0].find(&first).unwrap().text, "1 つ目");
    // 編集している間に、ほかの所で投稿が削除された
    app.core.channels[0].delete(&second, &Member::User).unwrap();
    save(&mut app, &second, "編集した文");
    assert_eq!(app.editing_post.as_ref(), Some(&second));
    assert!(app.core.channels[0].find(&second).unwrap().deleted());
    let gone = format!("投稿 {second} が見つかりません。");
    assert!(told(&app, &gone), "{:?}", app.toasts.texts());
}

#[test]
fn 右下の知らせを閉じると_その_1_件だけが消える() {
    let (mut app, _, _dir) = app();
    for text in ["古い知らせ", "新しい知らせ"] {
        let place = (None, "#general".to_owned());
        let notice = app
            .core
            .new_notice(0, place, &Member::User, text, NotificationKind::Reminder);
        app.core.push_notice(notice);
    }
    let dismiss = app.public.l.t("dismiss_notice");
    let mut harness = harness(app);
    // 新しい知らせは下に出る
    let buttons = harness.get_all_by_label(&dismiss);
    let newest = buttons
        .max_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
        .unwrap();
    newest.click();
    harness.run_steps(3);
    let notices = &harness.state().core.notices;
    let left: Vec<&str> = notices.iter().map(|notice| notice.text.as_str()).collect();
    assert_eq!(left, ["古い知らせ"]);
}
