//! 取り消せない操作を頼まれたかの判定に見せる人の文（`Agent::work_words`）が、今の作業の元の依頼に限られることのテスト。

use super::thread_work_tests::app;
use super::*;

/// `from`（`None` なら人）が `text` を投稿する。返すのは投稿の ID。
fn post(app: &mut TanacodeApp, from: Option<usize>, text: &str) -> String {
    let author = from.map_or(Member::User, |index| {
        Member::Agent(app.agents[index].key.clone())
    });
    app.publish(0, author, text.to_owned(), None, 1.0).0
}

/// 始まっている作業を終える。
fn finish(app: &mut TanacodeApp, index: usize) {
    assert!(app.agents[index].busy, "作業が始まっていない");
    app.cancel_agent(index);
    app.agents[index].busy = false;
}

fn request(app: &TanacodeApp, index: usize) -> Option<&str> {
    app.agents[index].work_words.request.as_deref()
}

fn start(app: &mut TanacodeApp, index: usize, task: Task) {
    let item = ChatItem::User("続き".to_owned());
    let prompt = Request::Prompt("続き".to_owned());
    app.start_run(index, item, prompt, "続き", task, 1.0)
        .unwrap();
}

#[test]
fn 別のエージェントの投稿で始まった作業は_前の依頼の強制_push_を頼まれたとみなさない() {
    let (mut app, _, _dir) = app();
    post(&mut app, None, "@a 強制 push して");
    assert_eq!(request(&app, 1), Some("@a 強制 push して"));
    finish(&mut app, 1);
    // 元の人の依頼が無い投稿。ふつうの判定に見せる人の最後の依頼は、今までどおり残る。
    post(&mut app, Some(2), "@a ブランチを片付けて");
    assert_eq!(app.agents[1].work_words, Default::default());
    assert!(app.agents[1].user_words.request.is_some());
    finish(&mut app, 1);
    // アプリの知らせとエージェント自身の予約で始まった作業も同じ。
    for task in [Task::App, Task::OwnNote] {
        post(&mut app, None, "@a 強制 push して");
        finish(&mut app, 1);
        start(&mut app, 1, task);
        assert_eq!(app.agents[1].work_words, Default::default());
        finish(&mut app, 1);
    }
}

#[test]
fn 人の依頼を渡した投稿で始まった作業は_元の人の文をたどる() {
    let (mut app, _, _dir) = app();
    let master = app.agents[0].name.clone();
    post(&mut app, None, &format!("@{master} 強制 push して"));
    let late = crate::judge::Added::of(&UserText::own("main は触らないで"));
    app.agents[0].work_words.add(late.clone());
    // マスターから `@a`、`@a` から `@b` へ渡す。
    post(&mut app, Some(0), "@a お願いします");
    post(&mut app, Some(1), "@b お願いします");
    for index in [1, 2] {
        assert!(request(&app, index).unwrap().ends_with("強制 push して"));
        assert_eq!(app.agents[index].work_words.added, [late.clone()]);
        // 人の依頼そのものではないので、書き手はほかのエージェントのまま。
        assert_eq!(app.agents[index].started_with.0, TaskSource::OtherAgent);
    }
    // 渡したあとにマスターが別の作業を始めても、順番待ちの投稿は書いたときの依頼をたどる。
    post(&mut app, Some(0), "@a もう 1 件お願いします");
    finish(&mut app, 0);
    post(&mut app, None, &format!("@{master} README を直して"));
    finish(&mut app, 1);
    let queued = app.agents[1].inbox.pop_front().unwrap();
    app.start_now(1, queued, 2.0);
    assert!(request(&app, 1).unwrap().ends_with("強制 push して"));
    finish(&mut app, 1);
}

#[test]
fn 質問への回答と再開は_同じ作業の続きのときだけ元の依頼を引き継ぐ() {
    let (mut app, _, _dir) = app();
    let channel = app.channels[0].id.clone();
    let answered = |root: Option<&str>| Answered::Question {
        origin: root.map(|root| (channel.clone(), root.to_owned())),
        card: None,
        answers: vec![question::Answer {
            question: "どのブランチ".to_owned(),
            answer: "work".to_owned(),
            notes: None,
            preview: None,
            typed: true,
        }],
    };
    let root = post(&mut app, None, "@a 強制 push して");
    finish(&mut app, 1);
    for _ in 0..2 {
        let delivery = app.answer_delivery(1, answered(Some(&root)));
        app.start_now(1, delivery, 2.0);
        assert_eq!(request(&app, 1), Some("@a 強制 push して"));
        finish(&mut app, 1);
        start(&mut app, 1, Task::Resume);
        assert_eq!(request(&app, 1), Some("@a 強制 push して"));
        assert!(!app.agents[1].work_words.answers.is_empty());
        finish(&mut app, 1);
        app.agents[1].origin_post = Some((channel.clone(), root.clone()));
    }
    // 別の作業が間に入ったら、回答だけを見る。
    post(&mut app, None, "@a README を直して");
    finish(&mut app, 1);
    let delivery = app.answer_delivery(1, answered(Some(&root)));
    app.start_now(1, delivery, 3.0);
    assert_eq!(request(&app, 1), None);
    assert_eq!(app.agents[1].work_words.answers.len(), 1);
    finish(&mut app, 1);

    // 会話の質問は、質問を出した作業で見分ける。
    start(&mut app, 2, Task::User(UserText::own("強制 push して")));
    app.agents[2].asked_run = app.agents[2].run_id.clone();
    finish(&mut app, 2);
    let delivery = app.answer_delivery(2, answered(None));
    app.start_now(2, delivery, 4.0);
    assert_eq!(request(&app, 2), Some("強制 push して"));
    finish(&mut app, 2);
    let delivery = app.answer_delivery(2, answered(None));
    app.start_now(2, delivery, 5.0);
    assert_eq!(request(&app, 2), None);
    finish(&mut app, 2);
}
