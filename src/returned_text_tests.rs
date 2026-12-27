//! 取り消した予約の文が、予約した場所の入力欄か下書きに戻ることのテスト。

use super::thread_work_tests::app;
use super::*;

const RETURNED: &str = "取り消した返信";

/// 下書きをデータベースに書く画面。
fn saving_app() -> (TanacodeApp, [String; 2], [tempfile::TempDir; 2]) {
    let (mut app, posts, dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    app.save_channel(0);
    (app, posts, [dir, data])
}

/// スレッド `root` への返信を予約し、チャンネルの見出しの一覧から取り消したのと同じ操作をする。
fn cancel_reply(app: &mut TanacodeApp, root: &str) {
    let now = store::now_secs();
    let channel = app.core.channels[0].id.clone();
    let post = app
        .core
        .scheduled
        .add_post(&channel, Some(root), RETURNED, &[], now + 600, now)
        .unwrap();
    app.cancel_scheduled_post(0, &post);
    assert!(app.core.scheduled.get_post(&post.id).is_none());
}

/// データベースに書いた、スレッド `root` の下書きの文。
fn saved(app: &TanacodeApp, root: &str) -> Option<String> {
    let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
    drafts
        .into_iter()
        .find(|draft| draft.kind == draft::KIND_THREAD && draft.id == root)
        .inspect(|draft| assert_eq!(draft.channel, app.core.channels[0].id))
        .map(|draft| draft.text)
}

#[test]
fn 別のスレッドを開いていても_取り消した文は予約先の下書きに入り_今の欄は変わらない() {
    let (mut app, [target, other], _dirs) = saving_app();
    app.open_thread(other.clone());
    app.thread_input = "別の返信の書きかけ".to_owned();
    cancel_reply(&mut app, &target);
    assert_eq!(app.thread_input, "別の返信の書きかけ");
    assert_eq!(saved(&app, &target).as_deref(), Some(RETURNED));
    assert_eq!(saved(&app, &other).as_deref(), Some("別の返信の書きかけ"));
    app.open_thread(target);
    assert_eq!(app.thread_input, RETURNED);
}

#[test]
fn スレッドを開いていないときに予約を取り消しても_文を予約先の下書きに保存する() {
    let (mut app, [target, other], _dirs) = saving_app();
    cancel_reply(&mut app, &target);
    assert_eq!(saved(&app, &target).as_deref(), Some(RETURNED));
    // ほかのスレッドを先に開いても、その欄には出さない
    app.open_thread(other);
    assert_eq!(app.thread_input, "");
    app.open_thread(target);
    assert_eq!(app.thread_input, RETURNED);
}

#[test]
fn 予約先に書きかけの下書きがあれば_取り消した文は後ろに足す() {
    let (mut app, [target, other], _dirs) = saving_app();
    app.open_thread(target.clone());
    app.thread_input = "書きかけ".to_owned();
    app.open_thread(other);
    cancel_reply(&mut app, &target);
    let expected = format!("書きかけ\n{RETURNED}");
    assert_eq!(app.thread_input, "");
    assert_eq!(saved(&app, &target).as_ref(), Some(&expected));
    app.open_thread(target);
    assert_eq!(app.thread_input, expected);
}

#[test]
fn 表示中の入力欄へ入れる文は_これまでどおりその欄の後ろに足す() {
    let (mut app, [root, _], _dirs) = saving_app();
    app.channel_input = "チャンネルの書きかけ".to_owned();
    app.insert_into_input("ページの文", Vec::new());
    assert_eq!(app.channel_input, "チャンネルの書きかけ\nページの文");
    app.open_thread(root.clone());
    app.thread_input = "返信の書きかけ".to_owned();
    app.insert_into_input("ページの文", Vec::new());
    assert_eq!(app.thread_input, "返信の書きかけ\nページの文");
    // 開いているスレッドへの予約を取り消したときも、その欄に足す
    cancel_reply(&mut app, &root);
    let expected = format!("返信の書きかけ\nページの文\n{RETURNED}");
    assert_eq!(app.thread_input, expected);
    assert_eq!(app.channel_input, "チャンネルの書きかけ\nページの文");
}
