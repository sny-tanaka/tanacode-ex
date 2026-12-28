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

#[test]
fn 会話は出している物だけを公開し_行が変わらず印と時刻と進み具合だけが変わっても出る() {
    let published = |app: &TanacodeApp, agent: usize| {
        let public = app.snapshot();
        public.conversation(&app.core.agents[agent].key).cloned()
    };
    let (mut app, _, _dir) = app();
    for index in [1, 2] {
        for text in ["1", "2"] {
            app.core.agents[index]
                .items
                .push(ChatItem::User(text.to_owned()));
        }
    }
    app.select_agent(1);
    // 開くと、次に公開したときに出る。
    app.update_public();
    assert_eq!(published(&app, 1).unwrap().rows.len(), 2);
    assert!(published(&app, 2).is_none());
    let mut harness = frames(app);
    harness.run_steps(2);
    let app = harness.state_mut();
    // 加えた行には、時刻も付いている。
    let first = published(app, 1).unwrap();
    assert_eq!(first.times.len(), 2);
    assert!(first.times.iter().all(|at| *at > 0));

    // 出していない会話が変わっても、公開した物はそのまま。
    let before = Arc::clone(&app.public);
    app.core.agents[2]
        .items
        .push(ChatItem::User("3".to_owned()));
    app.update_public();
    assert!(Arc::ptr_eq(&before, &app.public));

    let same_rows = |app: &TanacodeApp| {
        let now = published(app, 1).unwrap();
        assert_eq!(now.rev, first.rev);
        assert!(Arc::ptr_eq(&now.rows, &first.rows));
        now
    };
    let id = app.core.agents[1].item_id(0);
    app.update_public();
    assert_eq!(same_rows(app).marks[&0].id.as_ref(), Some(&id));
    app.core.agents[1].item_marks.entry(1).or_default().quote = Some(id.clone());
    app.update_public();
    assert_eq!(same_rows(app).marks[&1].quote.as_ref(), Some(&id));
    app.core.agents[1].item_times[1] = 5;
    app.update_public();
    assert_eq!(same_rows(app).times[1], 5);
    app.core.agents[1].workflows.insert(
        "wf".to_owned(),
        Arc::new(crate::core::WorkflowView {
            name: "review".to_owned(),
            status: "running".to_owned(),
            progress: Default::default(),
        }),
    );
    app.update_public();
    assert_eq!(same_rows(app).workflows["wf"].status, "running");

    // 既に振った ID を聞くだけでは、公開し直さない。
    let before = Arc::clone(&app.public);
    assert_eq!(app.core.agents[1].item_id(0), id);
    app.update_public();
    assert!(Arc::ptr_eq(&before, &app.public));

    // 行が変わると、その 1 行だけが替わる。
    app.core.agents[1].items[1] = ChatItem::User("変更".to_owned());
    app.update_public();
    let now = published(app, 1).unwrap();
    assert!(Arc::ptr_eq(&now.rows[0], &first.rows[0]));
    assert!(!Arc::ptr_eq(&now.rows[1], &first.rows[1]));

    // 進み具合が届いたワークフローだけを替える。
    let progress = |tool: &str| UiEvent::Workflow {
        tool_id: tool.to_owned(),
        name: tool.to_owned(),
        status: "completed",
        progress: Default::default(),
    };
    let l = app.core.l.clone();
    app.core.agents[1].apply(progress("wf2"), 1.0, &l);
    app.update_public();
    let after = published(app, 1).unwrap();
    assert!(Arc::ptr_eq(&after.workflows["wf"], &now.workflows["wf"]));
    assert_eq!(after.workflows["wf2"].status, "completed");

    // ほかの会話へ移ると、前の会話は公開から外れる。
    app.select_agent(2);
    harness.run_steps(2);
    let app = harness.state_mut();
    assert!(published(app, 1).is_none() && published(app, 2).is_some());
    // チャンネルへ移っても、残るのは選んでいるマスターの会話だけ。
    app.select_channel(0);
    harness.run_steps(2);
    let app = harness.state();
    let keys: Vec<&str> = (app.public.talk.conversations.iter())
        .map(|shown| shown.agent.as_str())
        .collect();
    assert_eq!(keys, [app.core.agents[0].key.as_str()]);
}

/// 公開した順番待ちの様子が、コアが答える物と同じか。
#[track_caller]
fn same_queues(app: &mut TanacodeApp, roots: &[&str]) {
    app.core.refresh_schedule_cache();
    app.update_public();
    let public = app.snapshot();
    for (at, agent) in app.core.agents.iter().enumerate() {
        let Some(queue) = public.queue(&agent.key) else {
            assert!(!agent.busy && agent.queue_rows().next().is_none());
            continue;
        };
        for root in roots {
            assert_eq!(queue.note(root), app.core.queue_note(at, root), "{root}");
        }
        assert_eq!(queue.next_waits, app.core.next_waits(at));
        assert_eq!(queue.stops_now, app.core.supports_live(at));
        let typed = agent.queue_rows().any(|(row, _)| row.typed().is_some());
        assert_eq!(queue.head, typed.then(|| app.core.queue_head(at)));
    }
}

#[test]
fn 順番待ちの様子は_動いているか待っているエージェントだけを公開し_スレッドごとの理由も同じになる()
{
    let (mut app, [first, second], _dir) = app();
    let roots = [first.as_str(), second.as_str()];
    let channel = app.core.channels[0].id.clone();
    same_queues(&mut app, &roots);
    assert!(app.public.talk.queues.is_empty());

    let agent = &mut app.core.agents[1];
    agent.busy = true;
    agent.run_id = store::new_id();
    agent.cancel = Some(runtime::cancel_pair().0);
    agent.origin_post = Some((channel.clone(), first.clone()));
    agent.steer_on = Some((
        "running".to_owned(),
        ProviderKind::Compatible,
        "example-model".to_owned(),
    ));
    agent.steer_place = Some(crate::steer::Place::Thread {
        channel,
        root: first.clone(),
    });
    same_queues(&mut app, &roots);
    let key = app.core.agents[1].key.clone();
    assert_eq!(app.public.talk.queues.len(), 1);
    assert!(app.public.queue(&key).unwrap().head.is_none());

    // 作業と同じスレッドの返信は次の切れ目で届き、別のスレッドの物は作業の後になる。
    for root in [&second, &first] {
        let text = "@a 追加".to_owned();
        app.publish(0, Member::User, text, Some(root.clone()), 1.0);
    }
    same_queues(&mut app, &roots);
    let queue = app.public.queue(&key).unwrap();
    assert_eq!(queue.note(&first), Some("queue_note_step"));
    assert_eq!(queue.note(&second), Some("queue_note_busy"));
    assert!(queue.next_waits);

    // 変わっていなければ、公開した物を替えない。
    let before = Arc::clone(&app.public);
    app.core.agents[1].updated_at += 0;
    app.update_public();
    assert!(Arc::ptr_eq(&before, &app.public));

    // 1 対 1 の依頼が待つと、見出しも出る。
    app.core.agents[1]
        .inbox
        .push_back(crate::steer::tests::typed("会話から"));
    same_queues(&mut app, &roots);
    assert!(app.public.queue(&key).unwrap().head.is_some());

    // 渡している途中の依頼は、待っている物として数える。
    let (answer, order) = tokio::sync::oneshot::channel();
    app.steer_news(1, crate::steer::News::Next(answer));
    assert!(app.core.agents[1].handing.is_some());
    same_queues(&mut app, &roots);
    let queue = app.public.queue(&key).unwrap();
    assert_eq!(queue.note(&first), Some("queue_note_step"));
    drop(order);
    app.steer_news(1, crate::steer::News::Returned { refused: false });
    same_queues(&mut app, &roots);

    // 届いたか分からない依頼だけでも、見出しを出す。
    let lost = crate::steer::tests::typed("届いたか分からない");
    app.core.agents[2].unsure.push(lost);
    same_queues(&mut app, &roots);
    let other = app.core.agents[2].key.clone();
    let queue = app.public.queue(&other).unwrap();
    assert!(queue.head.as_ref().unwrap().note.is_none());

    // 更新を待つ間は、見出しが替わり、スレッドの理由は出さない。
    let resumes = std::mem::replace(&mut app.core.update_resumes, vec![key.clone()]);
    assert!(app.core.update_holds());
    same_queues(&mut app, &roots);
    assert_eq!(app.public.queue(&key).unwrap().note(&first), None);
    app.core.update_resumes = resumes;

    // エージェントを書き換えなくても、worktree の用意や予約で理由が変わる。
    app.core.preparing_worktrees.insert(key.clone());
    same_queues(&mut app, &roots);
    let queue = app.public.queue(&key).unwrap();
    assert_eq!(queue.note(&first), Some("queue_note_worktree"));
    app.core.preparing_worktrees.clear();
    let now = store::now_secs();
    app.core
        .scheduled
        .add(&key, "再開", now + 600, By::UsageLimit, now)
        .unwrap();
    same_queues(&mut app, &roots);
    let queue = app.public.queue(&key).unwrap();
    assert_eq!(queue.note(&second), Some("queue_note_usage"));
}

#[test]
fn mcp_の質問への答えは_出ているカードにだけ届き_同意したページを開く() {
    use crate::elicitation::{ElicitationRequest, Mode, Reply};
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    let ask = |app: &mut TanacodeApp, url: &str| {
        let (answer, answered) = tokio::sync::oneshot::channel();
        app.core.agents[1]
            .tx
            .send(UiEvent::Elicitation(ElicitationRequest {
                server: "github".to_owned(),
                message: "ログインしてください".to_owned(),
                mode: Mode::Url {
                    url: url.to_owned(),
                    openable: true,
                },
                answer,
            }))
            .unwrap();
        app.handle_events(1.0);
        answered
    };
    let card = |app: &TanacodeApp| {
        let public = app.snapshot();
        let head = public.agent(&key).unwrap();
        head.talk.elicitation.as_ref().map(|card| card.number)
    };
    let answer = |agent: &str, card: u64, reply: Reply| {
        Command::Talk(TalkCommand::AnswerElicitation {
            agent: agent.to_owned(),
            card,
            reply,
        })
    };
    let mut first = ask(&mut app, "https://example.com/1");
    let old = card(&app).unwrap();
    let mut second = ask(&mut app, "https://example.com/2");
    let now = card(&app).unwrap();
    assert_ne!(old, now);
    let accept = || Reply::Accept(serde_json::json!({}));
    // 前のカードと、いないエージェントへの答えは捨てる。
    app.request(answer(&key, old, accept()));
    app.request(answer("無い", now, accept()));
    assert!(first.try_recv().is_err() && second.try_recv().is_err());
    assert!(app.core.take_effects().is_empty());
    // 同意すると、答えが届いてからページを開く。2 度目は何も起きない。
    app.request(answer(&key, now, accept()));
    app.request(answer(&key, now, accept()));
    assert_eq!(second.try_recv(), Ok(accept()));
    assert_eq!(
        app.core.take_effects(),
        [Effect::OpenUrl("https://example.com/2".to_owned())]
    );
    app.update_public();
    assert_eq!(card(&app), None);
    // 断ったときは開かない。
    let mut third = ask(&mut app, "https://example.com/3");
    let number = card(&app).unwrap();
    app.request(answer(&key, number, Reply::Decline));
    assert_eq!(third.try_recv(), Ok(Reply::Decline));
    assert!(app.core.take_effects().is_empty());
}

#[test]
fn 許可と質問の答えは_出ているカードにだけ届く() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    let agent = &mut app.core.agents[1];
    agent.pending_permission = Some(Arc::new(crate::core::PendingPermission {
        to_master: false,
        number: 7,
        agent: "coder".to_owned(),
        description: None,
        detail: PermissionDetail::Command {
            command: "make a".to_owned(),
            timeout_secs: 60,
            background: false,
        },
        origin: None,
        card: None,
        skill_call: None,
    }));
    agent.pending_question = Some(Arc::new(crate::core::PendingQuestion {
        number: 8,
        request: question::Asked {
            agent: "coder".to_owned(),
            questions: Vec::new(),
        },
        note: None,
        origin: None,
        card: None,
    }));
    app.update_public();
    let shown = |app: &TanacodeApp| {
        let public = app.snapshot();
        let talk = &public.agent(&key).unwrap().talk;
        (
            talk.permission.as_ref().map(|card| card.number),
            talk.question.as_ref().map(|card| card.number),
        )
    };
    let allow = |agent: &str, card: u64| {
        Command::Talk(TalkCommand::AnswerPermission {
            agent: agent.to_owned(),
            card,
            answer: PermissionAnswer::Allow,
        })
    };
    let dismiss = |agent: &str, card: u64| {
        Command::Talk(TalkCommand::DismissQuestion {
            agent: agent.to_owned(),
            card,
        })
    };
    assert_eq!(shown(&app), (Some(7), Some(8)));
    // 前のカードと、いないエージェントへの答えは捨てる。
    app.request(allow(&key, 6));
    app.request(allow("無い", 7));
    app.request(dismiss(&key, 7));
    app.request(dismiss("無い", 8));
    app.update_public();
    assert_eq!(shown(&app), (Some(7), Some(8)));
    assert!(app.core.agents[1].answered.is_empty());

    app.request(allow(&key, 7));
    app.request(allow(&key, 7));
    app.request(dismiss(&key, 8));
    app.update_public();
    assert_eq!(shown(&app), (None, None));
    // 許可の答えは 1 度だけ届き、取り下げた質問は答えを届けず、会話に 1 行残す。
    assert!(matches!(
        &app.core.agents[1].answered[..],
        [Answered::Permission(card, PermissionAnswer::Allow)] if card.number == 7
    ));
    assert_eq!(app.core.agents[1].items.len(), 1);
}

#[test]
fn 圧縮を始められないときは_わけを知らせる() {
    let (mut app, _, _dir) = app();
    let key = app.core.agents[1].key.clone();
    let commands = |agent: &str| {
        [TalkCommand::Compact, TalkCommand::Reset].map(|of| Command::Talk(of(agent.to_owned())))
    };
    app.update_public();
    // まだ会話が無ければ、何もしない。いないエージェントも同じ。
    for command in commands(&key).into_iter().chain(commands("無い")) {
        app.request(command);
    }
    assert!(app.core.take_effects().is_empty());
    app.core.agents[1].set_history(vec![runtime::Message::User("前の話".to_owned())]);
    app.core.agents[1].busy = true;
    app.update_public();
    let refusal = app.core.compact_refusal(1).unwrap();
    for command in commands(&key) {
        app.request(command);
        assert_eq!(
            app.core.take_effects(),
            [Effect::Error(app.core.l.t(refusal))]
        );
    }
}

#[test]
fn 行に付ける_id_は_画面に出した行だけに付き_先に付いた物は変えない() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    // 同じ文の行が 2 つあっても、頼んだ行だけに付ける。
    app.core.agents[1].items = vec![
        ChatItem::User("はい".to_owned()),
        ChatItem::User("はい".to_owned()),
    ]
    .into();
    app.update_public();
    let rows = app.snapshot().conversation(&key).unwrap().serials.clone();
    let name = |row: u64, id: &str| {
        Command::Talk(TalkCommand::NameItem {
            agent: key.clone(),
            row,
            id: id.to_owned(),
            quoted: true,
        })
    };
    let ids = |app: &TanacodeApp| {
        [0, 1].map(|at| {
            let mark = app.core.agents[1].item_marks.get(&at);
            mark.and_then(|mark| mark.id.clone())
        })
    };
    app.request(name(rows[1], "a"));
    assert_eq!(ids(&app), [None, Some("a".to_owned())]);
    app.request(name(rows[1], "b"));
    assert_eq!(ids(&app), [None, Some("a".to_owned())]);
    // 前に付いていた物を知らせる。
    let named = TalkEffect::ItemNamed {
        agent: key.clone(),
        id: "b".to_owned(),
        named: "a".to_owned(),
    };
    assert_eq!(app.core.take_effects(), [Effect::Talk(named)]);
    // 無くなった行の分は、同じ位置に来た別の行にも付けない。
    app.core.agents[1].remove_item(0);
    app.update_public();
    app.request(name(rows[0], "c"));
    assert_eq!(ids(&app), [Some("a".to_owned()), None]);
}

/// コアが別のスレッドで動くと、引用してから ID が付くまでに続きが届くことがある。
#[test]
fn 書いている途中の返事の引用は_続きが届いた後でも前に行が増えても_同じ行を指す() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    let reply = |text: &str| ChatItem::Assistant {
        text: text.to_owned(),
        label: String::new(),
    };
    app.core.agents[1].items = vec![reply("途中")].into();
    app.update_public();
    let public = app.snapshot();
    let old = public.conversation(&key).unwrap();
    // 頼む前に、コアの側だけで続きと前の行が届いた。
    if let Some(ChatItem::Assistant { text, .. }) = app.core.agents[1].items.last_mut() {
        text.push_str("の続き");
    }
    let head = [ChatItem::User("前の話".to_owned())];
    app.core.agents[1].items.prepend(head.into_iter());
    app.update_public();
    app.request(Command::Talk(TalkCommand::NameItem {
        agent: key.clone(),
        row: old.serials[0],
        id: "quoted".to_owned(),
        quoted: true,
    }));
    app.update_public();
    let public = app.snapshot();
    let now = public.conversation(&key).unwrap();
    assert_eq!(now.rows.len(), now.serials.len());
    assert_eq!(now.marks.get(&0), None);
    assert_eq!(now.marks[&1].id.as_deref(), Some("quoted"));
    assert!(matches!(&*now.rows[1], ChatItem::Assistant { text, .. } if text == "途中の続き"));
}

#[test]
fn 先に別の_id_が付いていた行の引用とメニューは_付いている_id_に替わる() {
    let (mut app, _, _dir) = app();
    let key = app.core.agents[1].key.clone();
    let quote = |post: &str| PostQuote {
        post: post.to_owned(),
        part: None,
    };
    let place = composer::ComposerKey::Agent(key.clone());
    for (held, left) in [("asked", "named"), ("other", "other")] {
        app.quotes.insert(place.clone(), quote(held));
        app.agent_views.of_mut(&key).menu_item = Some((held.to_owned(), true));
        app.show_talk_effect(TalkEffect::ItemNamed {
            agent: key.clone(),
            id: "asked".to_owned(),
            named: "named".to_owned(),
        });
        assert_eq!(app.quotes[&place], quote(left));
        let menu = app.agent_views.of(&key).menu_item.clone();
        assert_eq!(menu, Some((left.to_owned(), true)));
    }
}

#[test]
fn タブの操作は_エージェントの_id_で届き_いない相手には何もしない() {
    let (mut app, _, dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    app.core.agents[1].workspace = None;
    app.update_public();
    let mut send = |command: TalkCommand| {
        app.request(Command::Talk(command));
        app.core.take_effects()
    };
    let folder = dir.path().to_path_buf();
    let add = |agent: &str| TalkCommand::AddFolder {
        agent: agent.to_owned(),
        path: folder.clone(),
    };
    let export = |agent: &str| TalkCommand::Export {
        agent: agent.to_owned(),
        from: 0,
        to: 0,
        options: Default::default(),
    };
    // 作業フォルダが無ければ、足さずに知らせる。
    assert!(matches!(&send(add(&key))[..], [Effect::Error(_)]));
    assert!(send(add("無い")).is_empty());
    assert!(matches!(
        &send(export(&key))[..],
        [Effect::Talk(TalkEffect::Exported { .. })]
    ));
    assert!(send(export("無い")).is_empty());
}

#[test]
fn コンテキストの量は_会話を出している間だけ公開し_履歴と接続の値が変わると作り直す() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    let used = |app: &TanacodeApp| {
        let public = app.snapshot();
        let context = public.context(&key)?;
        Some((context.tokens, context.items.len()))
    };
    app.update_public();
    assert_eq!(used(&app), Some((0, 0)));
    app.core.agents[1].set_history(vec![runtime::Message::User("前の話".to_owned())]);
    app.update_public();
    let (tokens, items) = used(&app).unwrap();
    assert!(tokens > 0 && items == 1);
    app.core.agents[1].context_tokens = Some(500);
    app.update_public();
    assert_eq!(used(&app), Some((500, 1)));
    let before = Arc::clone(&app.public);
    app.update_public();
    assert!(Arc::ptr_eq(&before, &app.public));
    app.select_agent(2);
    let mut harness = frames(app);
    harness.run_steps(2);
    assert_eq!(used(harness.state()), None);
}

#[test]
fn 見出しで変えた名前は_変えられたときだけ入力欄を閉じる() {
    let (mut app, _, _dir) = app();
    app.select_agent(1);
    let key = app.core.agents[1].key.clone();
    let other = app.core.agents[2].name.clone();
    app.renaming = Some((1, "書きかけ".to_owned()));
    let rename = |name: &str| {
        Command::Talk(TalkCommand::Rename {
            agent: key.clone(),
            name: name.to_owned(),
        })
    };
    // ほかのメンバーと同じ名前にはできないので、欄は開いたまま。
    app.request(rename(&other));
    app.show_effects();
    assert_ne!(app.core.agents[1].name, other);
    assert!(app.renaming.is_some());
    app.request(rename("front"));
    app.show_effects();
    assert_eq!(app.core.agents[1].name, "front");
    assert!(app.renaming.is_none());
}
