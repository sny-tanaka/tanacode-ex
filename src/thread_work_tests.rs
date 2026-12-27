//! スレッドの入力欄の上に出す作業中・順番待ちの行と停止、エージェントの会話とスレッドの行き来、⇧⌘A の行き先のテスト。

use super::*;
use egui_kittest::{Harness, kittest::Queryable};

/// チャンネルにマスター（0）と `@a`（1）・`@b`（2）がいて、投稿が 2 つある画面。返すのは 2 つの投稿の ID。
pub(super) fn app() -> (TanacodeApp, [String; 2], tempfile::TempDir) {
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
        .map(|text| app.core.channels[0].post(Member::User, text.to_owned(), None, vec![]));
    (app, posts, dir)
}

/// `agent` が投稿 `post` の依頼で作業している様子にする。
fn work(app: &mut TanacodeApp, agent: usize, post: &str) {
    let channel = app.core.channels[0].id.clone();
    let agent = &mut app.core.agents[agent];
    agent.busy = true;
    agent.run_id = store::new_id();
    agent.run_started = Some(0.0);
    agent.cancel = Some(runtime::cancel_pair().0);
    agent.origin_post = Some((channel, post.to_owned()));
}

/// 答えを待つ許可のカードを、`parent` のスレッドに出す。
fn ask(app: &mut TanacodeApp, agent: usize, parent: Option<String>) -> String {
    let key = app.core.agents[agent].key.clone();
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
    app.core.channels[0].post_card(
        Member::Agent(key),
        "許可してください".to_owned(),
        parent,
        vec![],
        card,
    )
}

pub(super) fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_step_dt(1.0 / 60.0)
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(
            |ui, app: &mut TanacodeApp| {
                app.update_public();
                app.tick(ui.input(|input| input.time));
                app.draw_published(ui);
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
    app.update_public();
    app.open_thread(first.clone());
    assert_eq!(app.thread_work(0, &first).len(), 1);
    let mut harness = harness(app);
    settle(&mut harness);
    assert!(harness.query_by_label("@b を停止").is_none());
    harness.get_by_label("@a を停止").click();
    harness.run_steps(2);
    let app = harness.state();
    assert!(app.core.agents[1].stopping() && !app.core.agents[2].stopping());
    // 2 回目の停止が効かない接続（CLI を使わない）では、止まるのを待つ間のボタンを出さない。
    assert!(harness.query_by_label("すぐに停止").is_none());
    // CLI の接続では、すぐに止めるボタンだとわかる文字に替わる。
    let app = harness.state_mut();
    for profile in &mut app.core.settings.connections {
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
    app.update_public();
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
    app.update_public();
    app.open_thread(first.clone());
    let mut harness = harness(app);
    harness.get_by_label("@a を停止").click();
    harness.run_steps(2);
    assert!(!harness.state().core.agents[1].stopping());
    settle(&mut harness);
    // 別のエージェントが加わって行が動いた。
    work(harness.state_mut(), 2, &first);
    harness.run_steps(2);
    harness.get_by_label("@b を停止").click();
    harness.run_steps(2);
    assert!(
        !harness.state().core.agents[1].stopping() && !harness.state().core.agents[2].stopping()
    );
    settle(&mut harness);
    harness.get_by_label("@b を停止").click();
    harness.run_steps(2);
    assert!(
        !harness.state().core.agents[1].stopping() && harness.state().core.agents[2].stopping()
    );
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
    assert_eq!(app.core.agents[1].inbox.len(), 1);
    let key = app.core.agents[1].key.clone();
    let queued = [ThreadWork {
        agent: key,
        state: ThreadWorkState::Queued,
    }];
    assert_eq!(app.thread_work(0, &second), queued);
    // 質問への回答も、質問したスレッドで順番を待つ。
    app.core.agents[1].inbox[0].reason = DeliveryReason::Answered(Vec::new(), String::new());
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
    app.core.agents[0].turn = TurnKind::Answering;
    work(&mut app, 1, &first);
    app.core.agents[1].origin_post = None;
    assert!(app.thread_work(0, &first).is_empty());
}

#[test]
fn 左の一覧とショートカットと名前の検索のどれで戻っても_開いていたスレッドを開く() {
    let (mut app, [first, _], _dir) = app();
    let name = app.core.channels[0].name.clone();
    app.update_public();
    app.open_thread(first.clone());
    app.select_agent(0);
    let mut harness = harness(app);
    let ctrl = egui::Modifiers::CTRL;
    let back = |harness: &mut Harness<'static, TanacodeApp>, way: &str| {
        harness.run_steps(3);
        assert_eq!(harness.state().view(), View::Channel(0), "{way}");
        assert_eq!(
            harness.state().open_thread.as_deref(),
            Some(first.as_str()),
            "{way}"
        );
        harness.state_mut().select_agent(0);
        harness.run_steps(2);
        assert_eq!(harness.state().open_thread, None);
    };
    harness
        .get_all_by_label(&format!("# {name}"))
        .next()
        .unwrap()
        .click();
    back(&mut harness, "左の一覧");
    // Mac 以外では ⌃⌘↑ の代わりに Ctrl+Alt+↑。マスターはチャンネルの 1 つ下にいる。
    harness.key_press_modifiers(ctrl | egui::Modifiers::ALT, egui::Key::ArrowUp);
    back(&mut harness, "⌃⌘↑");
    harness.key_press_modifiers(ctrl, egui::Key::K);
    harness.run_steps(2);
    harness.state_mut().quick_switch.set_query_for_test(&name);
    harness.run_steps(2);
    harness.key_press(egui::Key::Enter);
    back(&mut harness, "⌘K");
}

#[test]
fn 見出しの_x_で閉じたスレッドは_チャンネルに戻っても開かない() {
    let (mut app, [first, _], _dir) = app();
    let name = app.core.channels[0].name.clone();
    app.update_public();
    app.open_thread(first);
    let mut harness = harness(app);
    harness.get_by_label("スレッドを閉じる").click();
    harness.run_steps(2);
    harness.state_mut().select_agent(1);
    harness.run_steps(2);
    harness
        .get_all_by_label(&format!("# {name}"))
        .next()
        .unwrap()
        .click();
    harness.run_steps(3);
    assert_eq!(harness.state().view(), View::Channel(0));
    assert_eq!(harness.state().open_thread, None);
}

#[test]
fn まとめた依頼の作業は_どのスレッドにも出し_ほかのスレッドも止まることを見せる() {
    let (mut app, [first, second], _dir) = app();
    // メンションの無い返信が 2 つのスレッドから届き、1 つの依頼にまとまって始まる。
    let channel = app.core.channels[0].id.clone();
    let posts: Vec<String> = [&first, &second]
        .map(|root| {
            app.core.channels[0].post(
                Member::User,
                "続きもお願いします".to_owned(),
                Some(root.clone()),
                vec![],
            )
        })
        .to_vec();
    let delivery = Delivery {
        header: "まとめ".to_owned(),
        text: "続きもお願いします".to_owned(),
        parts: crate::judge::UserText::own("続きもお願いします"),
        prompt: "続きもお願いします".to_owned(),
        channel,
        post: posts[1].clone(),
        images: Vec::new(),
        after_update: false,
        grant: None,
        skill: None,
        typed_shown: false,
        mcp_prompt: None,
        mcp_resources: Vec::new(),
        read_posts: Vec::new(),
        quotes: Vec::new(),
        reason: DeliveryReason::Unmentioned {
            posts,
            included: Vec::new(),
            thread: true,
        },
    };
    app.start_now(1, delivery, 0.0);
    assert!(app.core.agents[1].busy);
    for root in [&first, &second] {
        assert!(
            matches!(
                app.thread_work(0, root)[..],
                [ThreadWork {
                    state: ThreadWorkState::Working { shared: 1, .. },
                    ..
                }]
            ),
            "{:?}",
            app.thread_work(0, root)
        );
        // スマホのスレッドの「作業中」も同じ。
        let place = crate::remote_app::PhonePlace::of(&app.core.channels[0].id, Some(root));
        let shown = app.core.phone_place(&place).unwrap();
        let head: serde_json::Value = serde_json::from_str(&shown.head).unwrap();
        assert_eq!(head["working"], serde_json::json!(["a"]));
    }
    app.open_thread(first);
    let harness = harness(app);
    harness.get_by_label_contains("ほかのスレッド 1 件の依頼も停止します");
}

#[test]
fn 次に始まる依頼が無ければ_停止のあとに続けて始めるとは出さない() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, 1, &first);
    // 前の失敗で止めている 1 対 1 の依頼だけなら、停止しても次は始まらない。
    let mut typed = crate::store::Typed::new(Vec::new());
    typed.held = true;
    let held = Delivery {
        header: String::new(),
        text: "あとで".to_owned(),
        parts: crate::judge::UserText::own("あとで"),
        prompt: "あとで".to_owned(),
        channel: String::new(),
        post: String::new(),
        images: Vec::new(),
        after_update: false,
        grant: None,
        skill: None,
        typed_shown: false,
        mcp_prompt: None,
        mcp_resources: Vec::new(),
        read_posts: Vec::new(),
        quotes: Vec::new(),
        reason: DeliveryReason::Typed(typed),
    };
    app.core.agents[1].inbox.push_back(held);
    app.update_public();
    app.open_thread(first);
    let mut harness = harness(app);
    harness.get_by_label("@a を停止");
    // メンションは止めている依頼を待たずに始まるので、その理由は出さず、停止すれば続けて始まると出す。
    let app = harness.state_mut();
    app.publish(
        0,
        Member::User,
        "@a こちらも".to_owned(),
        Some(second.clone()),
        1.0,
    );
    assert_eq!(app.core.queue_note(1, &second), Some("queue_note_busy"));
    harness.run_steps(2);
    harness.get_by_label("@a を停止（続けて、順番待ちの次の依頼を開始します）");
}

#[test]
fn 会話を見て同じスレッドに戻った直後のクリックでも停止しない() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, 1, &first);
    app.update_public();
    app.open_thread(first);
    let mut harness = harness(app);
    settle(&mut harness);
    harness.state_mut().select_agent(2);
    harness.run_steps(3);
    harness.state_mut().return_to_channel(0);
    harness.run_steps(2);
    harness.get_by_label("@a を停止").click();
    harness.run_steps(2);
    assert!(!harness.state().core.agents[1].stopping());
    settle(&mut harness);
    harness.get_by_label("@a を停止").click();
    harness.run_steps(2);
    assert!(harness.state().core.agents[1].stopping());
}

#[test]
fn 離れている間に消えたスレッドは_開き直さない() {
    let (mut app, [first, _], _dir) = app();
    app.update_public();
    app.open_thread(first);
    app.select_agent(1);
    app.last_threads
        .insert(app.core.channels[0].id.clone(), "無い投稿".to_owned());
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
    let channel = app.core.channels[0].id.clone();
    let reply = app.core.channels[0].posts.last().unwrap().id.clone();
    assert!(app.core.agents[1].items.iter().any(|item| matches!(
        item,
        ChatItem::Mention { post: Some(at), .. } if *at == (channel.clone(), reply.clone())
    )));
    app.select_agent(1);
    let mut harness = harness(app);
    harness.get_by_label_contains("元のスレッドを開く").click();
    harness.run_steps(3);
    let app = harness.state();
    assert_eq!(app.view(), View::Channel(0));
    assert_eq!(app.open_thread.as_deref(), Some(first.as_str()));
}

/// `@a` のスレッド 1 つ・`@b` のスレッド 1 つに 2 枚・マスターの会話に、答えを待つ物を置く。返すのは投稿の 3 枚を、
/// 受信箱と同じ新しい順に並べた物。
fn awaits(app: &mut TanacodeApp, [first, second]: &[String; 2]) -> [String; 3] {
    let old = ask(app, 1, Some(first.clone()));
    let middle = ask(app, 2, Some(second.clone()));
    let new = ask(app, 2, Some(second.clone()));
    let now = store::now_secs();
    for (id, ago) in [(&old, 30), (&middle, 20), (&new, 10)] {
        let post = app.core.channels[0]
            .posts
            .iter_mut()
            .find(|post| post.id == *id);
        post.unwrap().created_at = now - ago;
    }
    app.core.agents[0].pending_permission = Some(Arc::new(crate::core::PendingPermission {
        number: 1,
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
    }));
    app.select_agent(2);
    [new, middle, old]
}

/// ⇧⌘A で開いた物（エージェントの保存用 ID か、投稿の ID）。画面がその場所を出していることも確かめる。
fn opened(app: &TanacodeApp) -> String {
    let (place, _) = app.last_await.clone().unwrap();
    assert!(app.shows_place(&place));
    match place {
        crate::inbox::Place::Agent(key) => key,
        crate::inbox::Place::Post { post, .. } => post,
    }
}

#[test]
fn 確認待ちのショートカットは_許可の確認とスレッドのカードを受信箱と同じ順に開いて一巡する() {
    let (mut app, posts, _dir) = app();
    let [new, middle, old] = awaits(&mut app, &posts);
    let master = app.core.agents[0].key.clone();
    let mut harness = harness(app);
    for want in [&master, &new, &middle, &old, &master] {
        next_await(&mut harness);
        assert_eq!(&opened(harness.state()), want);
    }
}

#[test]
fn 確認待ちに答えたあとも_並びの続きへ進む() {
    let (mut app, posts, _dir) = app();
    let [new, middle, old] = awaits(&mut app, &posts);
    let mut harness = harness(app);
    let answered = |harness: &mut Harness<'static, TanacodeApp>, id: &str| {
        let posts = &mut harness.state_mut().core.channels[0].posts;
        let post = posts.iter_mut().find(|post| post.id == id).unwrap();
        post.card.as_mut().unwrap().answered = Some(crate::card::CardAnswer {
            at: store::now_secs(),
            text: "許可".to_owned(),
            answers: Vec::new(),
            declined: false,
            closed: false,
            delivered: None,
            reason: None,
        });
    };
    next_await(&mut harness);
    next_await(&mut harness);
    assert_eq!(opened(harness.state()), new);
    answered(&mut harness, &new);
    next_await(&mut harness);
    assert_eq!(opened(harness.state()), middle);
    answered(&mut harness, &middle);
    next_await(&mut harness);
    assert_eq!(opened(harness.state()), old);
    // 最後の物に答えたら、残っている先頭へ。
    answered(&mut harness, &old);
    next_await(&mut harness);
    let master = harness.state().core.agents[0].key.clone();
    assert_eq!(opened(harness.state()), master);
}

#[test]
fn 確認待ちが無ければ_場所を変えずにそう知らせる() {
    let (mut app, [first, _], _dir) = app();
    app.update_public();
    app.open_thread(first.clone());
    let mut harness = harness(app);
    next_await(&mut harness);
    let app = harness.state();
    assert_eq!(app.open_thread.as_deref(), Some(first.as_str()));
    assert!(app.toasts.texts().contains(&"確認待ちはありません"));
}
