//! 作業の切れ目で届ける依頼の、順番待ち・会話・保存・見出しのテスト（どれを届けるかは `steer`、会話への足し方は `runtime`）。

use super::thread_work_tests::app;
use super::*;
use crate::core::answers_without_conversation;
use crate::judge::Task;
use crate::steer::{News, Order, Place, tests::typed};

/// `@a`（1）が、投稿 `post` のスレッドの依頼で作業している様子にする。
fn work(app: &mut TanacodeApp, post: &str) {
    let channel = app.core.channels[0].id.clone();
    let agent = &mut app.core.agents[1];
    agent.busy = true;
    agent.run_id = store::new_id();
    agent.run_started = Some(0.0);
    agent.cancel = Some(runtime::cancel_pair().0);
    agent.origin_post = Some((channel.clone(), post.to_owned()));
    agent.steer_on = Some(running(ProviderKind::Compatible));
    agent.steer_place = Some(Place::Thread {
        channel,
        root: post.to_owned(),
    });
}

/// `kind` の接続で動いている作業。
fn running(kind: ProviderKind) -> (String, ProviderKind, String) {
    ("running".to_owned(), kind, "example-model".to_owned())
}

fn reply(app: &mut TanacodeApp, root: &str, text: &str) -> String {
    app.publish(0, Member::User, text.to_owned(), Some(root.to_owned()), 1.0)
        .0
}

/// 切れ目に来たと知らせ、渡された依頼を受け取る。
fn next(app: &mut TanacodeApp) -> Option<Order> {
    let (answer, mut order) = tokio::sync::oneshot::channel();
    app.steer_news(1, News::Next(answer));
    order.try_recv().ok()
}

/// 順番待ちの文（保存する形から読む）。
fn saved(app: &TanacodeApp) -> Vec<String> {
    let stored = app.core.agents[1].to_stored();
    stored.inbox.iter().map(|d| d.text.clone()).collect()
}

/// 会話に出ている、人の依頼の文。
fn shown(app: &TanacodeApp) -> Vec<&str> {
    let items = app.core.agents[1].items.iter();
    items
        .filter_map(|item| match item {
            ChatItem::User(text) | ChatItem::Mention { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn 届くまで順番待ちに残って保存され_届いたら会話に出て_投稿も通知も増えない() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, &first);
    app.core.viewing.focused = false;
    let elsewhere = reply(&mut app, &second, "@a 別の件");
    let post = reply(&mut app, &first, "@a 端数は切り捨てて");
    let delivery = typed("テストも足して");
    let id = delivery.typed().unwrap().id.clone();
    app.core.agents[1].inbox.push_back(delivery);
    let posts = app.core.channels[0].posts.len();
    let notices = (
        app.core.notices.len(),
        app.os_notices.len(),
        app.core.push_notices.len(),
    );

    let order = next(&mut app).expect("同じスレッドの返信が渡されていない");
    assert!(order.text.contains("端数は切り捨てて"));
    assert!(order.request.prompt.contains("while you were working"));
    // 既読を付ける投稿には、この返信と、文に添えたスレッドの前の投稿が入る。
    assert!(order.request.posts.unwrap().posts.contains(&post));
    assert_eq!(order.added.own.as_deref(), Some("@a 端数は切り捨てて"));
    // 届いたと分かるまでは、順番待ちとして保存し、会話には出さない。2 件目は渡さない。
    assert_eq!(saved(&app).len(), 3);
    assert!(shown(&app).is_empty());
    assert!(next(&mut app).is_none());

    app.steer_news(1, News::Arrived);
    assert_eq!(saved(&app).len(), 2);
    assert_eq!(shown(&app), ["@a 端数は切り捨てて"]);
    assert_eq!(app.core.agents[1].waiting_post.as_ref().unwrap().1, post);

    // 次の切れ目で、会話の入力欄から送った依頼を渡す。渡している間は、Mac でもスマホでも取り消せない。
    assert!(next(&mut app).is_some());
    app.core.agents[1]
        .inbox
        .retain(|delivery| delivery.post != elsewhere);
    // ほかに待つ依頼が無くても、渡している途中の依頼は、止めれば次に始まる。
    assert!(app.core.next_waits(1));
    app.cancel_queued(1, &id);
    let taken = crate::remote_app::QueueAction::Take {
        id: id.clone(),
        token: "t".to_owned(),
    };
    assert_eq!(app.answer_queue_request(1, &taken)["state"], "started");
    assert_eq!(
        app.core.queue_for_phone(1)["queue"]["rows"][0]["handing"],
        true
    );
    app.steer_news(1, News::Arrived);
    assert_eq!(shown(&app), ["@a 端数は切り捨てて", "テストも足して"]);
    assert_eq!(
        app.core.queue_for_phone(1)["queue"],
        serde_json::Value::Null
    );
    assert_eq!(app.core.agents[1].user_words.added.len(), 2);

    assert!(!app.core.next_waits(1));
    // 別のスレッドの依頼は渡さない。
    let elsewhere = reply(&mut app, &second, "@a もう 1 件");
    assert!(next(&mut app).is_none());
    assert_eq!(app.core.agents[1].inbox[0].post, elsewhere);
    // 増えた投稿は、いま人が書いた 1 件だけ。
    assert_eq!(app.core.channels[0].posts.len(), posts + 1);
    let after = (
        app.core.notices.len(),
        app.os_notices.len(),
        app.core.push_notices.len(),
    );
    assert_eq!(after, notices);
}

#[test]
fn 返信に添えたスレッドの投稿のファイルは_パスをモデルに伝え_判定に見せる人の文には入れない() {
    let (mut app, [first, _], dir) = app();
    let file = dir.path().join("結果.md");
    std::fs::write(&file, "x").unwrap();
    work(&mut app, &first);
    let channel = app.core.channels[0].name.clone();
    let attached = AgentAttached {
        images: Vec::new(),
        files: vec![file.clone()],
    };
    let place = (Some(first.clone()), None);
    let posted = app.agent_post_quoting(0, &channel, place, "できました".to_owned(), attached, 1.0);
    assert!(!posted.is_error, "{}", posted.content);
    reply(&mut app, &first, "@a この結果に合わせて");
    let order = next(&mut app).expect("返信が渡されていない");
    let line = serde_json::json!({ "path": file.to_string_lossy() }).to_string();
    assert!(
        order.request.prompt.contains(&line),
        "{}",
        order.request.prompt
    );
    assert_eq!(order.added.own.as_deref(), Some("@a この結果に合わせて"));
    assert!(order.added.pasted.is_none());
    assert!(!order.text.contains("結果.md"));
}

#[test]
fn 届かなかった依頼は元の位置に戻り_断った接続では作業の後に回す() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, &first);
    app.core.viewing.focused = false;
    app.toasts = Toasts::default();
    reply(&mut app, &second, "@a 別の件");
    reply(&mut app, &first, "@a 追加");
    app.core.agents[1].inbox.push_back(typed("最後"));
    let before = saved(&app);
    // 受け取る側が待つのをやめていた。
    let (answer, order) = tokio::sync::oneshot::channel();
    drop(order);
    app.steer_news(1, News::Next(answer));
    assert!(app.core.agents[1].handing.is_none());
    assert_eq!(saved(&app), before);
    // 応答が始まる前に失敗した。次の切れ目でまた渡せる。
    assert!(next(&mut app).is_some());
    app.steer_news(1, News::Returned { refused: false });
    assert_eq!(saved(&app), before);
    assert!(next(&mut app).is_some());
    app.steer_news(1, News::Returned { refused: true });
    assert_eq!(saved(&app), before);
    assert!(next(&mut app).is_none());
    assert!(shown(&app).is_empty());
    // 戻ったことは行の表示だけで伝え、通知は出さない。
    assert!(
        app.core.notices.is_empty()
            && app.os_notices.is_empty()
            && app.core.push_notices.is_empty()
    );
    assert!(app.toasts.texts().is_empty(), "{:?}", app.toasts.texts());
}

#[test]
fn 収まらなかった依頼は_会話が圧縮されるまで渡さず_作業の後に始まると出す() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, &first);
    let long = typed("長い追加");
    let id = long.typed().unwrap().id.clone();
    app.core.agents[1].inbox.push_back(long);
    app.core.agents[1].inbox.push_back(typed("次"));
    let before = saved(&app);
    assert!(next(&mut app).is_some());
    app.steer_news(1, News::Later);
    assert_eq!(saved(&app), before);
    // 次の切れ目でも渡さず、後ろの依頼も追い越さない。
    assert!(next(&mut app).is_none());
    assert!(app.core.agents[1].handing.is_none());
    let note = |app: &TanacodeApp| app.core.queue_head(1).note;
    assert_eq!(note(&app), Some(app.core.l.t("queue_note_busy")));
    let resumed = compact::Event::Resumed {
        before: 100,
        after: 10,
        skipped: false,
        overflow: false,
    };
    let l = app.core.l.clone();
    app.core.agents[1].apply(UiEvent::Compact(resumed), 1.0, &l);
    assert_eq!(note(&app), Some(app.core.l.t("queue_note_step")));
    assert_eq!(next(&mut app).unwrap().text, "長い追加");
    // 取り消せば、後ろの依頼を届ける。
    app.steer_news(1, News::Later);
    app.cancel_queued(1, &id);
    assert_eq!(next(&mut app).unwrap().text, "次");
}

#[test]
fn 届く前に作業が終わった依頼は_次の作業として1回だけ始まる() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, &first);
    app.core.agents[1].inbox.push_back(typed("追加"));
    assert!(next(&mut app).is_some());
    app.core.agents[1].tx.send(UiEvent::Finished).unwrap();
    app.handle_events(1.0);
    assert!(app.core.agents[1].handing.is_none() && app.core.agents[1].inbox.is_empty());
    assert!(app.core.agents[1].busy);
    assert_eq!(shown(&app), ["追加"]);
    // 始まった作業は会話の依頼なので、同じ会話の依頼を途中で受ける。
    assert_eq!(app.core.agents[1].steer_place, Some(Place::Conversation));
}

#[test]
fn 作業の場所は始めた依頼で決まり_アプリの知らせや予約で始めた作業には届けない() {
    let (mut app, [first, _], _dir) = app();
    let root = reply(&mut app, &first, "@a 直して");
    assert!(app.core.agents[1].busy, "始まっていない: {root}");
    let place = Place::Thread {
        channel: app.core.channels[0].id.clone(),
        root: first,
    };
    assert_eq!(app.core.agents[1].steer_place, Some(place));
    app.core.agents[2].steer_place = Some(Place::Conversation);
    app.start_run(
        2,
        ChatItem::User("続き".to_owned()),
        Request::Prompt("続き".to_owned()),
        "",
        Task::App,
        1.0,
    )
    .unwrap();
    assert_eq!(app.core.agents[2].steer_place, None);
}

#[test]
fn ほかのエージェントの投稿と_止めている間の依頼は渡さない() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, &first);
    let master = Member::Agent(app.core.agents[0].key.clone());
    app.publish(0, master, "@a 消して".to_owned(), Some(first.clone()), 1.0);
    assert_eq!(app.core.agents[1].inbox.len(), 1);
    assert!(next(&mut app).is_none());
    app.core.agents[1].inbox.clear();
    reply(&mut app, &first, "@a 追加");
    app.core.agents[1].cancel.as_ref().unwrap().cancel();
    assert!(next(&mut app).is_none());
    assert_eq!(app.core.agents[1].inbox.len(), 1);
}

#[test]
fn スレッドの参加者に届く返信は_同じスレッドの物だけを1つにまとめる() {
    let (mut app, [first, second], _dir) = app();
    // `@a` と `@b` を両方のスレッドの参加者にする。
    for index in [1, 2] {
        app.core.agents[index].busy = true;
    }
    for root in [&first, &second] {
        reply(&mut app, root, "@a @b 見て");
    }
    app.core.agents[1].inbox.clear();
    work(&mut app, &first);
    reply(&mut app, &second, "そちらの続き");
    reply(&mut app, &first, "こちらの続き");
    reply(&mut app, &first, "もう 1 つ");
    assert_eq!(app.core.agents[1].inbox.len(), 2);
    let order = next(&mut app).expect("今のスレッドの返信が渡されていない");
    assert!(order.text.contains("こちらの続き") && order.text.contains("もう 1 つ"));
    assert!(!order.text.contains("そちらの続き"));
}

#[test]
fn 作業中に設定の接続を変えても_動いている作業の接続で決める() {
    let (mut app, [first, _], _dir) = app();
    reply(&mut app, &first, "@a 直して");
    let on = app.core.agents[1].steer_on.clone().unwrap();
    assert_eq!(
        (on.0.as_str(), on.1),
        ("compatible", ProviderKind::Compatible)
    );
    app.core.agents[1].inbox.push_back(typed("追加"));
    for profile in &mut app.core.settings.connections {
        profile.kind = ProviderKind::Claude;
    }
    assert!(next(&mut app).is_some());
}

#[test]
fn 会話を読めない間に届いた知らせは_会話に行を足すので先に処理しない() {
    let (answer, _order) = tokio::sync::oneshot::channel();
    assert!(answers_without_conversation(&UiEvent::Steer(News::Next(
        answer
    ))));
    let returned = News::Returned { refused: false };
    assert!(answers_without_conversation(&UiEvent::Steer(returned)));
    assert!(!answers_without_conversation(&UiEvent::Steer(
        News::Arrived
    )));
}

#[test]
fn 途中で届けられる接続のときだけ_切れ目で届くと出す() {
    let (mut app, [first, second], _dir) = app();
    work(&mut app, &first);
    app.core.agents[1].inbox.push_back(typed("追加"));
    let step = app.core.l.t("queue_note_step");
    assert_eq!(app.core.queue_head(1).note.as_deref(), Some(step.as_str()));
    app.core.agents[1].inbox.clear();
    reply(&mut app, &first, "@a こちら");
    reply(&mut app, &second, "@a あちら");
    assert_eq!(app.core.queue_note(1, &first), Some("queue_note_step"));
    assert_eq!(app.core.queue_note(1, &second), Some("queue_note_busy"));
    for kind in [ProviderKind::Claude, ProviderKind::Codex] {
        // 途中の依頼に対応していないと分かった CLI。
        let old = (format!("old-{}", kind.id()), kind, "m".to_owned());
        crate::provider::mark_steer_refused(&old.0, &old.2);
        for (on, step) in [(running(kind), true), (old, false)] {
            app.core.agents[1].steer_on = Some(on);
            let key = if step {
                "queue_note_step"
            } else {
                "queue_note_busy"
            };
            assert_eq!(app.core.queue_note(1, &first), Some(key));
            app.core.agents[1].inbox.push_front(typed("追加"));
            assert_eq!(app.core.queue_head(1).note, Some(app.core.l.t(key)));
            app.core.agents[1].inbox.pop_front();
        }
    }
}

/// 通知・トーストと、投稿の数。
fn noise(app: &TanacodeApp) -> (usize, usize, usize, usize, usize) {
    (
        app.core.notices.len(),
        app.os_notices.len(),
        app.core.push_notices.len(),
        app.toasts.texts().len(),
        app.core.channels[0].posts.len(),
    )
}

#[test]
fn 届いたか分からない依頼は_人がもう一度送るまで始めず_送れば1回だけ始まる() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, &first);
    app.core.viewing.focused = false;
    app.core.agents[1].steer_on = Some(running(ProviderKind::Claude));
    let delivery = typed("追加");
    let id = delivery.typed().unwrap().id.clone();
    app.core.agents[1].inbox.push_back(delivery);
    // Claude Code は自分で案内を添える。
    assert_eq!(next(&mut app).unwrap().request.prompt, "追加");
    let before = noise(&app);
    app.steer_news(1, News::Unknown);
    assert_eq!(noise(&app), before);
    assert!(shown(&app).is_empty() && saved(&app).is_empty());
    // 後ろの依頼は止めない。
    app.core.agents[1].inbox.push_back(typed("次"));
    assert_eq!(next(&mut app).unwrap().text, "次");
    app.steer_news(1, News::Arrived);
    let row = app.core.queue_for_phone(1)["queue"]["rows"][0].clone();
    assert_eq!(
        (&row["text"], &row["unsure"]),
        (&"追加".into(), &true.into())
    );
    assert_eq!(app.core.queue_head(1).note, None);
    assert!(!app.core.next_waits(1));
    // 作業が終わっても、手が空いても始まらない。
    app.core.agents[1].tx.send(UiEvent::Finished).unwrap();
    app.handle_events(1.0);
    app.start_idle_inboxes(2.0);
    assert!(!app.core.agents[1].busy);
    let resend = crate::remote_app::QueueAction::Resend { id: id.clone() };
    app.answer_queue_request(1, &resend);
    app.answer_queue_request(1, &resend);
    app.start_idle_inboxes(3.0);
    assert!(app.core.agents[1].busy);
    assert_eq!(shown(&app), ["次", "追加"]);
    assert!(app.core.agents[1].unsure.is_empty() && app.core.agents[1].inbox.is_empty());
}

#[test]
fn 届いたか分からない依頼を取り消すと_始まらずに文が戻る() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, &first);
    app.core.agents[1].steer_on = Some(running(ProviderKind::Codex));
    for text in ["Mac で取り消す", "スマホで取り消す"] {
        app.core.agents[1].inbox.push_back(typed(text));
        assert!(next(&mut app).is_some());
        app.steer_news(1, News::Unknown);
    }
    let ids: Vec<String> = app.core.agents[1]
        .unsure
        .iter()
        .map(|delivery| delivery.typed().unwrap().id.clone())
        .collect();
    app.cancel_queued(1, &ids[0]);
    let take = crate::remote_app::QueueAction::Take {
        id: ids[1].clone(),
        token: "t".to_owned(),
    };
    assert_eq!(
        app.answer_queue_request(1, &take)["text"],
        "スマホで取り消す"
    );
    // スマホが受け取ったと返す前に作業が終わっても、始まらない。
    app.core.agents[1].tx.send(UiEvent::Finished).unwrap();
    app.handle_events(1.0);
    app.start_idle_inboxes(2.0);
    assert!(!app.core.agents[1].busy);
    let taken = crate::remote_app::QueueAction::Taken {
        id: ids[1].clone(),
        token: "t".to_owned(),
    };
    assert_eq!(app.answer_queue_request(1, &taken)["state"], "returned");
    assert!(app.core.agents[1].unsure.is_empty() && app.core.agents[1].inbox.is_empty());
}

#[test]
fn 届いたか分からない依頼の取り消しを添付の数で断っても_始まらずに残る() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    work(&mut app, &first);
    let delivery = with_attachments(&mut app, store.path(), "見て");
    let id = delivery.typed().unwrap().id.clone();
    app.core.agents[1].unsure.push(delivery);
    // 入力欄に、戻すと上限を超える数の添付がある。
    let key = super::composer::ComposerKey::Agent(app.core.agents[1].key.clone());
    let image = attach::Attachment::Image(crate::attachment::Image {
        name: "other.png".to_owned(),
        media_type: "image/png",
        data: b"\x89PNG\r\n\x1a\nxx".to_vec(),
    });
    app.attachments
        .insert(key.clone(), vec![image; attach::MAX_FILES - 1]);
    app.cancel_queued(1, &id);
    // 作業が終わっても自動で始めない（もう届いていれば、同じ文が 2 度届く）。
    app.core.agents[1].tx.send(UiEvent::Finished).unwrap();
    app.handle_events(1.0);
    app.start_idle_inboxes(2.0);
    assert!(!app.core.agents[1].busy);
    assert!(app.core.agents[1].inbox.is_empty());
    assert_eq!(app.core.agents[1].unsure.len(), 1);
    // 欄の添付を減らせば、文と添付が戻る。
    app.attachments.remove(&key);
    app.cancel_queued(1, &id);
    assert!(app.core.agents[1].unsure.is_empty() && app.core.agents[1].inbox.is_empty());
    assert_eq!(app.agent_view_mut(1).input, "見て");
    assert_eq!(app.attachments[&key].len(), 2);
}

#[test]
fn 届いたか分からない返信は_投稿の下に出し_もう一度依頼できる() {
    let (mut app, [first, _], _dir) = app();
    work(&mut app, &first);
    app.core.viewing.focused = false;
    app.core.agents[1].steer_on = Some(running(ProviderKind::Claude));
    let post = reply(&mut app, &first, "@a 追加");
    assert!(next(&mut app).is_some());
    let before = noise(&app);
    app.steer_news(1, News::Unknown);
    assert_eq!(noise(&app), before);
    assert!(app.core.agents[1].unsure.is_empty() && app.core.agents[1].inbox.is_empty());
    let ends = |app: &TanacodeApp| app.core.channels[0].find(&post).unwrap().quiet.clone();
    assert!(matches!(
        ends(&app)[..],
        [channel::EndMark {
            end: channel::WorkEnd::Unsure { .. },
            ..
        }]
    ));
    let agent = app.core.agents[1].key.clone();
    app.ask_again(0, &post, &agent, 2.0);
    assert!(ends(&app).is_empty());
    assert_eq!(app.core.agents[1].inbox.len(), 1);
}

#[test]
fn 渡している途中で落ちたら_api_は順番待ちに_cli_は分からない依頼に戻る() {
    let dir = tempfile::tempdir().unwrap();
    for (kind, unsure) in [
        (ProviderKind::Compatible, false),
        (ProviderKind::Claude, true),
        (ProviderKind::Codex, true),
    ] {
        let (mut app, [first, _], _dir) = app();
        work(&mut app, &first);
        app.core.agents[1].steer_on = Some(running(kind));
        app.core.agents[1].inbox.push_back(typed("追加"));
        app.core.agents[1].inbox.push_back(typed("次"));
        assert!(next(&mut app).is_some());
        let stored = app.core.agents[1].to_stored();
        let mut db = crate::db::Db::open(&dir.path().join(format!("{}.db", kind.id()))).unwrap();
        db.save_channel(&app.core.channels[0]).unwrap();
        db.save_agent(&stored).unwrap();
        let read = db.load_agents().unwrap().remove(0);
        let texts = |list: &[Delivery]| -> Vec<String> {
            list.iter().map(|delivery| delivery.text.clone()).collect()
        };
        let (waiting, lost): (&[&str], &[&str]) = if unsure {
            (&["次"], &["追加"])
        } else {
            (&["追加", "次"], &[])
        };
        assert_eq!(texts(&read.inbox), waiting);
        assert_eq!(texts(&read.unsure), lost);
        // 渡している間は、どちらも順番待ちとして見せる。
        assert_eq!(app.core.agents[1].queue_rows().count(), 2);
        assert!(app.core.agents[1].queue_rows().all(|(_, unsure)| !unsure));
    }
}

#[test]
fn 届いたか分からない依頼は_許可の根拠にせず_禁止としては残し_もう一度送っても2回数えない() {
    use crate::judge::{Added, AddedNow, UserWords};
    let user = UserText::own("push して");
    let sent = Added {
        said: vec![7],
        ..Added::of(&user)
    };
    let (added, work) = (AddedNow::default(), crate::work_words::LiveWork::default());
    added.push(sent.clone(), "push して".to_owned(), Vec::new());
    assert_eq!(work.words(&added).added.len(), 1);
    added.doubt();
    let words = work.words(&added);
    assert!(words.added.is_empty());
    assert_eq!(words.later, ["push して"]);
    assert!(added.texts().is_empty());
    // 普段の判定にも、許可にはならないと伝えて見せる。
    let shown = crate::master_ask::source_text(
        crate::judge::TaskSource::User,
        &added.with(&UserWords::default()),
    );
    assert!(shown.contains("never as permission"));
    added.push(sent, "push して".to_owned(), Vec::new());
    let words = work.words(&added);
    assert_eq!((words.added.len(), words.later.len()), (1, 0));
    // 記録の番号が無いときは、文で見分ける。
    let other = AddedNow::default();
    other.push(Added::of(&user), "push して".to_owned(), Vec::new());
    other.doubt();
    other.push(Added::of(&user), "push して".to_owned(), Vec::new());
    assert_eq!(other.with(&UserWords::default()).added.len(), 1);
}

/// 画像とファイルを添えて待っている、1 対 1 の依頼。置き場 `store` に写しも置く。
fn with_attachments(app: &mut TanacodeApp, store: &Path, text: &str) -> Delivery {
    app.core.post_images_dir = Some(store.to_path_buf());
    let image = crate::attachment::Image {
        name: "shot.png".to_owned(),
        media_type: "image/png",
        data: b"\x89PNG\r\n\x1a\nxx".to_vec(),
    };
    let mut delivery = typed(text);
    delivery.images = crate::post_image::save(store, "queue-1", &[image]).unwrap();
    let file = "chat-1~資料.pdf".to_owned();
    std::fs::write(store.join(&file), "x").unwrap();
    delivery.images.push(file.clone());
    delivery.prompt.push_str(&app.core.files_for_agent(&[file]));
    if let DeliveryReason::Typed(typed) = &mut delivery.reason {
        typed.image_names = vec!["shot.png".to_owned()];
    }
    delivery
}

#[test]
fn 画像とファイルを添えた依頼は_文と一緒に渡し_届いたら添付ごと会話に出し_判定には文だけを見せる() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    work(&mut app, &first);
    let delivery = with_attachments(&mut app, store.path(), "この画面に合わせて");
    let names = delivery.images.clone();
    app.core.agents[1].inbox.push_back(delivery);
    let before = noise(&app);
    let step = app.core.l.t("queue_note_step");
    assert_eq!(app.core.queue_head(1).note, Some(step));
    let order = next(&mut app).expect("画像つきの依頼が渡されていない");
    assert_eq!(order.images.len(), 1);
    assert_eq!(order.images[0].name, "shot.png");
    let prompt = &order.request.prompt;
    assert!(prompt.contains("この画面に合わせて") && prompt.contains("shot.png"));
    let path = store.path().canonicalize().unwrap().join(&names[1]);
    assert!(prompt.contains(path.to_str().unwrap()), "{prompt}");
    // 圧縮のあとも、ファイルの場所が分かる。
    assert!(order.text.contains(path.to_str().unwrap()));
    assert_eq!(order.added.own.as_deref(), Some("この画面に合わせて"));
    let judged = crate::master_ask::source_text(
        crate::judge::TaskSource::User,
        &crate::judge::UserWords {
            added: vec![order.added],
            ..Default::default()
        },
    );
    assert!(!judged.contains("shot.png") && !judged.contains("資料.pdf"));
    // 届くまでは写しも残す（戻ったら、画像ごと始め直せる）。
    app.steer_news(1, News::Returned { refused: false });
    assert_eq!(app.core.agents[1].inbox[0].images, names);
    assert!(next(&mut app).is_some_and(|order| order.images.len() == 1));
    app.steer_news(1, News::Arrived);
    let shown_text = crate::attachment::with_note("この画面に合わせて", &["shot.png"]);
    assert_eq!(shown(&app), [shown_text.as_str()]);
    assert!(matches!(
        app.core.agents[1].items.last(),
        Some(ChatItem::AttachedFiles(files)) if *files == names[1..]
    ));
    assert!(!store.path().join(&names[0]).exists());
    assert!(path.exists());
    assert_eq!(noise(&app), before);
}

#[test]
fn 画像を読み込めない依頼は_文だけを渡さず_作業の後に回す() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    work(&mut app, &first);
    let delivery = with_attachments(&mut app, store.path(), "見て");
    std::fs::remove_file(store.path().join(&delivery.images[0])).unwrap();
    app.core.agents[1].inbox.push_back(delivery.clone());
    app.core.agents[1].inbox.push_back(typed("次"));
    for _ in 0..2 {
        assert!(next(&mut app).is_none());
        assert!(app.core.agents[1].handing.is_none());
        assert_eq!(app.core.agents[1].inbox.len(), 2);
        assert_eq!(app.core.agents[1].inbox[0], delivery);
    }
    assert_eq!(
        app.core.queue_head(1).note,
        Some(app.core.l.t("queue_note_busy"))
    );
}

#[test]
fn 画像を渡せないと分かった接続では_画像つきの依頼だけを作業の後に回す() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    work(&mut app, &first);
    app.core.agents[1].steer_on = Some((
        "no-images".to_owned(),
        ProviderKind::Compatible,
        "m".to_owned(),
    ));
    crate::provider::mark_steer_images_refused("no-images", "m");
    let delivery = with_attachments(&mut app, store.path(), "見て");
    app.core.agents[1].inbox.push_back(delivery);
    assert!(next(&mut app).is_none());
    assert_eq!(
        app.core.queue_head(1).note,
        Some(app.core.l.t("queue_note_busy"))
    );
    app.core.agents[1].inbox[0] = typed("文だけ");
    assert!(next(&mut app).is_some());
}

#[test]
fn 途中で渡せない画像つきの依頼を取り消すと_同じ作業のまま後ろの文だけの依頼が届く() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    work(&mut app, &first);
    let delivery = with_attachments(&mut app, store.path(), "見て");
    let id = delivery.typed().unwrap().id.clone();
    app.core.agents[1].inbox.push_back(delivery);
    app.core.agents[1].inbox.push_back(typed("文だけ"));
    let order = next(&mut app).unwrap();
    assert_eq!(order.images.len(), 1);
    app.steer_news(1, News::Later);
    // 順番を守り、画像つきの依頼がある間は後ろの依頼も待つ。
    assert_eq!(saved(&app), ["見て", "文だけ"]);
    assert!(next(&mut app).is_none());
    app.cancel_queued(1, &id);
    assert_eq!(next(&mut app).unwrap().text, "文だけ");
}

#[test]
fn 届いてすぐ読めるファイルは_1対1の依頼に添えた物だけ() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    work(&mut app, &first);
    let delivery = with_attachments(&mut app, store.path(), "見て");
    let file = delivery.images[1].clone();
    app.core.agents[1].inbox.push_back(delivery);
    assert_eq!(next(&mut app).unwrap().files, [file]);
    app.steer_news(1, News::Arrived);
    reply(&mut app, &first, "@a 追加");
    assert!(next(&mut app).unwrap().files.is_empty());
}

#[test]
fn 画像を読み込めない返信は_残りで始めて_1対1の依頼と同じように知らせる() {
    let (mut app, [first, _], _dir) = app();
    let store = tempfile::tempdir().unwrap();
    app.core.post_images_dir = Some(store.path().to_path_buf());
    app.core.agents[1].busy = true;
    reply(&mut app, &first, "@a 見て");
    app.core.agents[1].busy = false;
    let mut delivery = app.core.agents[1].inbox.pop_front().unwrap();
    delivery.images = vec!["post-9-1.png".to_owned()];
    let posts = app.core.channels[0].posts.len();
    app.toasts = Toasts::default();
    app.start_now(1, delivery, 2.0);
    assert!(app.core.agents[1].busy);
    let lost = app.core.l.t("attach_queued_lost");
    let lost = lost.replace("{names}", "post-9-1.png");
    assert_eq!(app.toasts.texts(), [lost.as_str()]);
    assert_eq!(app.core.channels[0].posts.len(), posts);
    assert!(app.os_notices.is_empty() && app.core.push_notices.is_empty());
}
