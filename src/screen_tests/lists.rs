//! 一覧と受信箱、エディタ、ターミナル、ブラウザ（段階 5 の A）のテスト。

use super::*;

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
