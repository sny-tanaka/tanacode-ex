//! 小さいウィンドウでの列の幅（`columns`）と、アイコンバーの高さのテスト。

use super::thread_work_tests::{app, harness};
use super::*;
use egui_kittest::{Harness, kittest::Queryable};

type Screen = Harness<'static, TanacodeApp>;

fn resize(harness: &mut Screen, width: f32, height: f32) {
    harness.set_size(egui::vec2(width, height));
    harness.run_steps(3);
}

/// ボタンの場所（アイコンバーの項目など）。
fn rect(harness: &Screen, label: &str) -> Rect {
    harness
        .get_by_role_and_label(egui::accesskit::Role::Tab, label)
        .rect()
}

/// 右のパネルと、いちばん右の広い所を出しているか。
fn shown(harness: &Screen) -> (bool, bool) {
    (harness.state().side_shown(), harness.state().center_shown())
}

#[test]
fn 全部が収まる幅では_覚えている幅をそのまま使う() {
    for room in [1440.0, 1440.0 / 1.1, 1280.0] {
        let (sessions, chat) = (SESSIONS_WIDTH.0, CHAT_WIDTH.0);
        assert!(columns::sessions_max(room, sessions, chat) >= sessions);
        assert!(columns::chat_max(room - sessions) >= chat);
        let rest = room - sessions - chat - ACTIVITY_WIDTH;
        assert!(columns::fits_both(rest, SIDE_WIDTH.0));
    }
}

#[test]
fn 最小のウィンドウを拡大しても_右に_1_つは出せる幅が残る() {
    // 覚えている幅が既定でも、いちばん広くても。
    for (sessions, chat) in [
        (SESSIONS_WIDTH.0, CHAT_WIDTH.0),
        (SESSIONS_WIDTH.2, CHAT_WIDTH.1),
    ] {
        let room: f32 = 1100.0 / 1.1;
        let left = sessions.min(columns::sessions_max(room, sessions, chat));
        let chat = chat.min(columns::chat_max(room - left));
        assert!(chat >= tokens::COL_CHAT_MIN);
        assert!(room - left - chat - ACTIVITY_WIDTH >= SIDE_WIDTH.1 - 0.01);
    }
}

#[test]
fn 並べられない幅では後から選んだ方だけを出し_広げると元の並びと幅に戻る() {
    let (mut app, [first, _], _dir) = app();
    app.update_public();
    app.open_thread(first);
    app.tab = WorkbenchTab::Explorer;
    let mut harness = harness(app);
    let wide = rect(&harness, "エクスプローラー");
    assert_eq!(shown(&harness), (true, true));
    resize(&mut harness, 1100.0, 600.0);
    assert_eq!(shown(&harness), (true, false));
    // スレッドはチャンネルの横に並んだまま。
    assert!(harness.state().shown_thread().is_some());
    assert_eq!(rect(&harness, "エクスプローラー").left(), wide.left());
    harness
        .get_by_role_and_label(egui::accesskit::Role::Tab, "ターミナル")
        .click();
    harness.run_steps(2);
    assert_eq!(shown(&harness), (false, true));
    harness
        .get_by_role_and_label(egui::accesskit::Role::Tab, "エクスプローラー")
        .click();
    harness.run_steps(2);
    assert_eq!(shown(&harness), (true, false));
    // 出しているパネルをもう一度押すと、広い所に戻る。
    harness
        .get_by_role_and_label(egui::accesskit::Role::Tab, "エクスプローラー")
        .click();
    harness.run_steps(2);
    assert_eq!(shown(&harness), (false, true));
    resize(&mut harness, 1440.0, 900.0);
    assert_eq!(shown(&harness), (true, true));
    assert_eq!(harness.state().center, WorkbenchTab::Terminal);
    assert_eq!(rect(&harness, "エクスプローラー"), wide);
}

#[test]
fn 画面に収めるために縮めた幅は覚えず_広げると人が動かした幅に戻る() {
    let (mut app, [first, _], _dir) = app();
    app.update_public();
    app.open_thread(first);
    let mut harness = harness(app);
    resize(&mut harness, 1700.0, 900.0);
    let bar = |harness: &Screen| rect(harness, "エクスプローラー").left();
    // 会話の列の右の境界をつまんで、190 広げる。
    let from = egui::pos2(bar(&harness), 450.0);
    harness.drag_at(from);
    harness.run_steps(2);
    harness.hover_at(from + egui::vec2(190.0, 0.0));
    harness.run_steps(2);
    harness.drop_at(from + egui::vec2(190.0, 0.0));
    harness.run_steps(3);
    let moved = bar(&harness);
    assert!(moved > from.x + 150.0, "{moved}");
    let close = harness.get_by_label("スレッドを閉じる").rect();
    resize(&mut harness, 1000.0, 545.0);
    assert!(bar(&harness) + ACTIVITY_WIDTH + SIDE_WIDTH.1 <= 1001.0);
    resize(&mut harness, 1700.0, 900.0);
    assert_eq!(bar(&harness), moved);
    assert_eq!(harness.get_by_label("スレッドを閉じる").rect(), close);
}

#[test]
fn 低いウィンドウではアイコンを詰めて_いちばん下まで出す() {
    let (app, _, _dir) = app();
    let mut harness = harness(app);
    let last = "エージェントの設定";
    assert_eq!(
        rect(&harness, last).height(),
        tokens::ACTIVITY_BUTTON_HEIGHT
    );
    resize(&mut harness, 1000.0, 545.0);
    assert!(rect(&harness, last).bottom() <= 545.0 - STATUSBAR_HEIGHT);
}

#[test]
fn エディタが隠れている狭い幅では_ウォークスルーを帯で知らせず_エディタを出して開く() {
    let (mut app, _, _dir) = app();
    app.tab = WorkbenchTab::Explorer;
    let mut harness = harness(app);
    resize(&mut harness, 1100.0, 600.0);
    let app = harness.state_mut();
    let key = app.agent().key.clone();
    let root = app.agent().workspace.clone().unwrap();
    for name in ["a.rs", "b.rs"] {
        std::fs::write(root.join(name), "fn main() {}\n").unwrap();
    }
    // 隠れたエディタには、別のファイルが開いてある。
    app.editor.open(&root, &root.join("a.rs"));
    assert_eq!(shown(&harness), (true, false));
    let step = crate::walkthrough::Step {
        path: "b.rs".to_owned(),
        start: 1,
        end: 1,
        title: "入口".to_owned(),
        body: "始まり".to_owned(),
        view: crate::walkthrough::View::File,
    };
    let walk = crate::walkthrough::Walkthrough {
        title: "案内".to_owned(),
        steps: vec![step],
        open: true,
        current: 0,
        aside: None,
        visited: vec![0],
        moved_by: crate::walkthrough::Mover::Agent,
        seq: 1,
        shown: None,
    };
    harness.state().core.walkthroughs.set(&key, walk);
    harness.run_steps(3);
    let answer = harness.state().core.walkthroughs.get(&key).unwrap().shown;
    assert_eq!(answer, Some((1, crate::walkthrough::Shown::Moved)));
    assert_eq!(shown(&harness), (false, true));
    let active = harness.state().editor.active_path().map(Path::to_path_buf);
    assert_eq!(active, Some(root.join("b.rs")));
    assert!(harness.state().walk_view.following);
    // パネルに切り替えてエディタが隠れたら、案内を見ている扱いにしない。
    harness.state_mut().tab = WorkbenchTab::Explorer;
    harness.run_steps(2);
    assert!(!harness.state().walk_view.following);
}
