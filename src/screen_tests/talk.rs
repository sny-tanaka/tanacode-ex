//! 会話を読む側（段階 5 の C1）のテスト。

use super::*;
use crate::permission::Remembered;
use egui_kittest::kittest::Queryable;

#[test]
fn 確認しないとした物を_1_つ取り消すと_ほかの物は残る() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    app.tab = WorkbenchTab::AgentSettings;
    let permissions = app.core.agents[1].permissions.clone();
    for command in ["make a", "make b"] {
        permissions
            .lock()
            .unwrap()
            .remember(&PermissionDetail::Command {
                command: command.to_owned(),
                timeout_secs: 60,
                background: false,
            });
    }
    let before = permissions.lock().unwrap().remembered();
    assert_eq!(before.len(), 2);
    let mut harness = frames(app);
    harness.run_steps(3);
    let label = harness.state().public.l.t("session_allowed_remove");
    // 一覧は設定の下の方にあるので、見える所まで送ってから押す。
    harness
        .get_all_by_label(&label)
        .next()
        .unwrap()
        .scroll_to_me();
    harness.run_steps(30);
    let button = harness.get_all_by_label(&label).next().unwrap();
    button.click();
    harness.run_steps(2);
    let after: Vec<Remembered> = permissions.lock().unwrap().remembered();
    assert_eq!(after, before[1..]);
    assert_eq!(harness.get_all_by_label(&label).count(), 1);
}

#[test]
fn ほかのエージェントを選ぶと_最初のフレームからその会話だけを出す() {
    let (mut app, _, _dir) = app();
    for (index, text) in [(1, "a への発言"), (2, "b への発言")] {
        app.core.agents[index]
            .items
            .push(ChatItem::User(text.to_owned()));
    }
    app.select_agent(1);
    let mut harness = frames(app);
    harness.run_steps(3);
    assert!(harness.query_by_label_contains("a への発言").is_some());
    harness.state_mut().select_agent(2);
    harness.run_steps(1);
    assert!(harness.query_by_label_contains("b への発言").is_some());
    assert!(harness.query_by_label_contains("a への発言").is_none());
}
