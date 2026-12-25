//! スレッドの入力欄の上に出す作業中・順番待ちの行と停止、エージェントの会話とスレッドの行き来、⇧⌘A の行き先のテスト。

use super::*;
use egui_kittest::{Harness, kittest::Queryable};

/// チャンネルにマスター（0）と `@a`（1）・`@b`（2）がいて、投稿が 2 つある画面。返すのは 2 つの投稿の ID。
fn app() -> (TanacodeApp, [String; 2], tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        provider: Some(ProviderKind::Compatible.id().to_owned()),
        connections: vec![ConnectionProfile {
            id: "compatible".to_owned(),
            name: "example".to_owned(),
            kind: ProviderKind::Compatible,
            base_url: "https://example.invalid/v1".to_owned(),
            claude_dir: String::new(),
            color: crate::settings::ProfileColor::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        }],
        model: Some("example-model".to_owned()),
        workspace: Some(dir.path().to_path_buf()),
        ..Settings::default()
    };
    let mut app = TanacodeApp::with_settings(&egui::Context::default(), settings, true);
    app.invite_new_agent(0, None, Some("a".to_owned()));
    app.invite_new_agent(0, None, Some("b".to_owned()));
    app.select_channel(0);
    let posts = ["1 つ目", "2 つ目"]
        .map(|text| app.channels[0].post(Member::User, text.to_owned(), None, vec![]));
    (app, posts, dir)
}

/// `agent` が投稿 `post` の依頼で作業している様子にする。
fn work(app: &mut TanacodeApp, agent: usize, post: &str) {
    let channel = app.channels[0].id.clone();
    let agent = &mut app.agents[agent];
    agent.busy = true;
    agent.run_id = store::new_id();
    agent.run_started = Some(0.0);
    agent.cancel = Some(runtime::cancel_pair().0);
    agent.origin_post = Some((channel, post.to_owned()));
}

/// 答えを待つ許可のカードを、`parent` のスレッドに出す。
fn ask(app: &mut TanacodeApp, agent: usize, parent: Option<String>) -> String {
    let key = app.agents[agent].key.clone();
    let card = crate::card::Card {
        agent: key.clone(),
        label: "a".to_owned(),
        origin: None,
        kind: crate::card::CardKind::Permission {
            description: Some("公開する".to_owned()),
            detail: PermissionDetail::Command {
                command: "git push".to_owned(),
                timeout_secs: 60,
                background: false,
            },
            skill_call: None,
        },
        answered: None,
    };
    app.channels[0].post_card(
        Member::Agent(key),
        "許可してください".to_owned(),
        parent,
        vec![],
        card,
    )
}

fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_step_dt(1.0 / 60.0)
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(
            |ui, app: &mut TanacodeApp| {
                app.draw(ui);
                app.toasts_area(ui.ctx());
            },
            app,
        );
    harness.run_steps(3);
    harness
}

/// 行が出た直後のクリックを受けない時間が過ぎるまで進める。
fn settle(harness: &mut Harness<'static, TanacodeApp>) {
    let now = harness.ctx.input(|input| input.time);
    harness.input_mut().time = Some(now + CLICK_SHIELD_SECS + 0.1);
    harness.step();
}

fn next_await(harness: &mut Harness<'static, TanacodeApp>) {
    harness.key_press_modifiers(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, egui::Key::A);
    harness.run_steps(3);
}

#[test]
fn スレッドには_そのスレッドの依頼で作業中のエージェントだけを出し_押した行の作業だけを停止する() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, 1, &first);
    work(&mut app, 2, &second);
    app.open_thread(first.clone());
    assert_eq!(app.thread_work(0, &first).len(), 1);
    let mut harness = harness(app);
    settle(&mut harness);
    assert!(harness.query_by_label("@b を停止").is_none());
    harness.get_by_label("@a を停止").click();
    harness.run_steps(2);
    let app = harness.state();
    assert!(app.agents[1].stopping() && !app.agents[2].stopping());
    // 2 回目の停止が効かない接続（CLI を使わない）では、止まるのを待つ間のボタンを出さない。
    assert!(harness.query_by_label("すぐに停止").is_none());
    // CLI の接続では、すぐに止めるボタンだとわかる文字に替わる。
    let app = harness.state_mut();
    for profile in &mut app.settings.connections {
        profile.kind = ProviderKind::Claude;
    }
    harness.run_steps(2);
    harness.get_by_label("すぐに停止");
}

#[test]
fn 開いているスレッドの作業は_チャンネルの末尾に出さず_閉じると出す() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, 1, &first);
    work(&mut app, 2, &second);
    app.open_thread(first);
    let mut harness = harness(app);
    let started = |harness: &Harness<'static, TanacodeApp>, name: &str| {
        harness
            .query_by_label_contains(&format!("{name} が作業を開始しました"))
            .is_some()
    };
    assert!(!started(&harness, "@a") && started(&harness, "@b"));
    harness.state_mut().close_thread();
    harness.run_steps(2);
    assert!(started(&harness, "@a") && started(&harness, "@b"));
}

#[test]
fn 行が出た直後と_並びが変わった直後のクリックでは停止しない() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, 1, &first);
    app.open_thread(first.clone());
    let mut harness = harness(app);
    harness.get_by_label("@a を停止").click();
    harness.run_steps(2);
    assert!(!harness.state().agents[1].stopping());
    settle(&mut harness);
    // 別のエージェントが加わって行が動いた。
    work(harness.state_mut(), 2, &first);
    harness.run_steps(2);
    harness.get_by_label("@b を停止").click();
    harness.run_steps(2);
    assert!(!harness.state().agents[1].stopping() && !harness.state().agents[2].stopping());
    settle(&mut harness);
    harness.get_by_label("@b を停止").click();
    harness.run_steps(2);
    assert!(!harness.state().agents[1].stopping() && harness.state().agents[2].stopping());
}

#[test]
fn 別の作業の後ろで待つ依頼は_頼んだスレッドにだけ順番待ちと出す() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, 1, &first);
    app.publish(
        0,
        Member::User,
        "@a こちらも".to_owned(),
        Some(second.clone()),
        1.0,
    );
    assert_eq!(app.agents[1].inbox.len(), 1);
    let key = app.agents[1].key.clone();
    let queued = [ThreadWork {
        agent: key,
        state: ThreadWorkState::Queued,
    }];
    assert_eq!(app.thread_work(0, &second), queued);
    assert!(matches!(
        app.thread_work(0, &first)[..],
        [ThreadWork {
            state: ThreadWorkState::Working { .. },
            ..
        }]
    ));
    // ほかのスレッドの作業は、待っている側のスレッドからは停止できない。
    app.open_thread(second);
    let mut harness = harness(app);
    settle(&mut harness);
    assert!(harness.query_by_label_contains("を停止").is_none());
}

#[test]
fn マスターが確認に答えるターンと_1_対_1_の作業は_スレッドに出さない() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, 0, &first);
    app.agents[0].turn = TurnKind::Answering;
    work(&mut app, 1, &first);
    app.agents[1].origin_post = None;
    assert!(app.thread_work(0, &first).is_empty());
}

#[test]
fn エージェントの会話から戻ると開いていたスレッドを開き_閉じたスレッドは開かない() {
    let (mut app, [first, _], _dir) = app();
    app.open_thread(first.clone());
    app.select_agent(1);
    assert_eq!(app.open_thread, None);
    app.return_to_channel(0);
    assert_eq!(app.open_thread.as_deref(), Some(first.as_str()));
    // 見出しの × で閉じたら、行き来しても閉じたまま。
    let mut harness = harness(app);
    harness.get_by_label("スレッドを閉じる").click();
    harness.run_steps(2);
    let app = harness.state_mut();
    app.select_agent(1);
    app.return_to_channel(0);
    assert_eq!(app.open_thread, None);
}

#[test]
fn 離れている間に消えたスレッドは_開き直さない() {
    let (mut app, [first, _], _dir) = app();
    app.open_thread(first);
    app.select_agent(1);
    app.last_threads
        .insert(app.channels[0].id.clone(), "無い投稿".to_owned());
    app.return_to_channel(0);
    assert_eq!(app.open_thread, None);
    assert!(app.last_threads.is_empty());
}

#[test]
fn 届いた依頼の見出しを押すと_依頼したスレッドを開く() {
    let (mut app, [first, _], _dir) = app();
    app.publish(
        0,
        Member::User,
        "@a 直して".to_owned(),
        Some(first.clone()),
        1.0,
    );
    let channel = app.channels[0].id.clone();
    let reply = app.channels[0].posts.last().unwrap().id.clone();
    assert!(app.agents[1].items.iter().any(|item| matches!(
        item,
        ChatItem::Mention { post: Some(at), .. } if *at == (channel.clone(), reply.clone())
    )));
    app.select_agent(1);
    let mut harness = harness(app);
    harness.get_by_label_contains("元のスレッドを開く").click();
    harness.run_steps(3);
    let app = harness.state();
    assert_eq!(app.view, View::Channel(0));
    assert_eq!(app.open_thread.as_deref(), Some(first.as_str()));
}

#[test]
fn 確認待ちのショートカットは_スレッドの許可のカードと会話の許可を順に開く() {
    let (mut app, [first, second], _dir) = app();
    let in_first = ask(&mut app, 1, Some(first.clone()));
    let in_second = ask(&mut app, 2, Some(second.clone()));
    // 同じスレッドにもう 1 枚あっても、その 2 枚の間で止まらない。
    let again = ask(&mut app, 2, Some(second.clone()));
    app.agents[0].pending_permission = Some(PendingPermission {
        agent: "master".to_owned(),
        description: None,
        detail: PermissionDetail::Command {
            command: "make".to_owned(),
            timeout_secs: 60,
            background: false,
        },
        origin: None,
        card: None,
        skill_call: None,
    });
    app.select_agent(2);
    let mut harness = harness(app);
    let mut seen = Vec::new();
    for _ in 0..4 {
        next_await(&mut harness);
        let app = harness.state();
        seen.push(match app.last_await.clone().unwrap() {
            crate::inbox::Place::Agent(key) => {
                assert_eq!(app.view, View::Agent(0));
                key
            }
            crate::inbox::Place::Post { root, post, .. } => {
                assert_eq!(app.view, View::Channel(0));
                assert_eq!(app.open_thread, root);
                post
            }
        });
    }
    let mut want = vec![
        harness.state().agents[0].key.clone(),
        in_first,
        in_second,
        again,
    ];
    seen.sort();
    want.sort();
    assert_eq!(seen, want);
}

#[test]
fn 確認待ちが無ければ_場所を変えずにそう知らせる() {
    let (mut app, [first, _], _dir) = app();
    app.open_thread(first.clone());
    let mut harness = harness(app);
    next_await(&mut harness);
    let app = harness.state();
    assert_eq!(app.open_thread.as_deref(), Some(first.as_str()));
    assert!(app.toasts.texts().contains(&"確認待ちはありません"));
}
