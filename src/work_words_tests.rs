//! 取り消せない操作を頼まれたかの判定に見せる人の文（`Agent::work_words`）が、今の作業の元の依頼に限られ、
//! 渡したあとの取り消しも見ることのテスト。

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
    app.agents[index].work_words.words.request.as_deref()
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
    assert_eq!(app.agents[1].work_words.words, Default::default());
    assert!(app.agents[1].user_words.request.is_some());
    finish(&mut app, 1);
    // アプリの知らせとエージェント自身の予約で始まった作業も同じ。
    for task in [Task::App, Task::OwnNote] {
        post(&mut app, None, "@a 強制 push して");
        finish(&mut app, 1);
        start(&mut app, 1, task);
        assert_eq!(app.agents[1].work_words.words, Default::default());
        finish(&mut app, 1);
    }
}

#[test]
fn 人の依頼を渡した投稿で始まった作業は_元の人の文をたどる() {
    let (mut app, _, _dir) = app();
    let master = app.agents[0].name.clone();
    post(&mut app, None, &format!("@{master} 強制 push して"));
    let late = crate::judge::Added::of(&UserText::own("main は触らないで"));
    app.agents[0].work_words.words.add(late.clone());
    // マスターから `@a`、`@a` から `@b` へ渡す。
    post(&mut app, Some(0), "@a お願いします");
    post(&mut app, Some(1), "@b お願いします");
    for index in [1, 2] {
        assert!(request(&app, index).unwrap().ends_with("強制 push して"));
        assert_eq!(app.agents[index].work_words.words.added, [late.clone()]);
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
        assert!(!app.agents[1].work_words.words.answers.is_empty());
        finish(&mut app, 1);
        app.agents[1].origin_post = Some((channel.clone(), root.clone()));
    }
    // 別の作業が間に入ったら、回答だけを見る。
    post(&mut app, None, "@a README を直して");
    finish(&mut app, 1);
    let delivery = app.answer_delivery(1, answered(Some(&root)));
    app.start_now(1, delivery, 3.0);
    assert_eq!(request(&app, 1), None);
    assert_eq!(app.agents[1].work_words.words.answers.len(), 1);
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

/// 今の作業の人の文で、強制 push を頼まれたと判定されるか。`judge` は依頼の文を見て、頼まれている・取り消されていない
/// なら真を返す。
fn asked(app: &TanacodeApp, index: usize, judge: impl Fn(&str) -> bool) -> bool {
    use crate::judge::tests::FakeJudge;
    let live = crate::work_words::LiveWork {
        work: app.agents[index].work_words.clone(),
        log: app.human_log.clone(),
    };
    let words = live.words(&Default::default());
    let detail = PermissionDetail::Command {
        command: "git push --force".to_owned(),
        timeout_secs: 60,
        background: false,
    };
    let kind = crate::irreversible::Irreversible::RewriteRemote;
    let (tx, _rx) = crate::wake::channel();
    let ask = |answer: &str| {
        let fake = FakeJudge::answering(answer);
        let reason = app.rt.block_on(crate::judge::asked_by_user(
            &fake.seat(),
            &detail,
            kind,
            &words,
            &tx,
        ));
        let prompts = fake.prompts.lock().unwrap().clone();
        (reason.is_some(), prompts)
    };
    // 許す判定で、見せる依頼の文を全部集める。どれか 1 つでも断れば、頼まれたとみなさない。
    let (allowed, prompts) = ask(r#"{"decision":"allow","reason":"x"}"#);
    assert!(!ask(r#"{"decision":"deny","reason":"x"}"#).0);
    allowed && prompts.iter().all(|prompt| judge(prompt))
}

/// 強制 push の依頼があり、取り消しの文が無い。
fn stands(prompt: &str) -> bool {
    prompt.contains("強制 push して") && !prompt.contains("やめて")
}

#[test]
fn 渡したあとの取り消しは_どの会話とスレッドに届いても_渡された側に効く() {
    let cancel = |place: usize| {
        let (mut app, _, _dir) = app();
        let master = app.agents[0].name.clone();
        let root = post(&mut app, None, &format!("@{master} 強制 push して"));
        // マスターから `@a`、`@a` から `@b` へ渡す。
        let handed = post(&mut app, Some(0), "@a お願いします");
        post(&mut app, Some(1), "@b お願いします");
        assert!(asked(&app, 2, stands));
        let text = "やっぱりやめて".to_owned();
        match place {
            // 元のスレッド・渡した投稿のスレッド（メンション無し）。
            0 => drop(app.publish(0, Member::User, text, Some(root), 2.0)),
            1 => drop(app.publish(0, Member::User, text, Some(handed), 2.0)),
            // 別のスレッドからのメンション（マスターは作業中で、順番待ちになる）。
            2 => drop(post(&mut app, None, &format!("@{master} {text}"))),
            // 途中の `@a` の会話の入力欄（手が空いていて、すぐ始まる）。
            _ => {
                finish(&mut app, 1);
                start(&mut app, 1, Task::User(UserText::own(&text)));
            }
        }
        assert!(!asked(&app, 2, stands), "{place}");
    };
    (0..4).for_each(cancel);
}

#[test]
fn 渡したあとの別の依頼は_許可の根拠にならず_全部を見せられなければ人に聞く() {
    let (mut app, _, _dir) = app();
    let master = app.agents[0].name.clone();
    post(&mut app, None, &format!("@{master} README を直して"));
    post(&mut app, Some(0), "@a お願いします");
    post(&mut app, None, &format!("@{master} 強制 push して公開して"));
    // 頼まれたかを聞く依頼には、あとの文を見せない。
    assert!(!asked(&app, 1, |prompt| prompt.contains("公開して")));
    assert!(asked(&app, 1, |prompt| prompt.contains("README を直して")));
    // 関係の無い場所に届いた文は見ない。
    post(&mut app, None, "@b やめて");
    assert!(asked(&app, 1, |prompt| !prompt.contains("やめて")));
    // 貼り付けた文は見せられない。
    let key = app.agents[0].conversation();
    let pasted = UserText::Parts(vec![TextPart::Pasted("ログ".to_owned())]);
    let said = crate::work_words::Said::text(&pasted);
    app.human_log.say(None, vec![key], said);
    assert!(!asked(&app, 1, |_| true));
}

#[test]
fn 許可への答えで続いた作業は元の依頼を引き継ぎ_断った答えでは引き継がない() {
    let (mut app, _, _dir) = app();
    let channel = app.channels[0].id.clone();
    let answered = |root: Option<&str>, answer: PermissionAnswer| {
        let pending = PendingPermission {
            agent: "a".to_owned(),
            description: None,
            detail: PermissionDetail::Command {
                command: "npm publish".to_owned(),
                timeout_secs: 60,
                background: false,
            },
            origin: root.map(|root| (channel.clone(), root.to_owned())),
            card: None,
            skill_call: None,
        };
        Answered::Permission(Box::new(pending), answer)
    };
    let root = post(&mut app, None, "@a 強制 push して");
    finish(&mut app, 1);
    for answer in [PermissionAnswer::Allow, PermissionAnswer::AllowForSession] {
        let delivery = app.answer_delivery(1, answered(Some(&root), answer));
        // 順番待ちで保存しても、許可の答えだと分かる。
        let saved = store::delivery_to_value(&delivery);
        let delivery = store::delivery_from_value(&saved).unwrap();
        app.start_now(1, delivery, 2.0);
        assert!(asked(&app, 1, stands));
        assert_eq!(app.agents[1].started_with.0, TaskSource::App);
        finish(&mut app, 1);
    }
    let denied = answered(Some(&root), PermissionAnswer::Deny(None));
    let delivery = app.answer_delivery(1, denied);
    app.start_now(1, delivery, 3.0);
    assert_eq!(request(&app, 1), None);
    finish(&mut app, 1);

    // 会話のカードは、カードを出した作業で見分ける。
    start(&mut app, 2, Task::User(UserText::own("強制 push して")));
    app.agents[2].permission_run = app.agents[2].run_id.clone();
    finish(&mut app, 2);
    for expected in [Some("強制 push して"), None] {
        let delivery = app.answer_delivery(2, answered(None, PermissionAnswer::Allow));
        app.start_now(2, delivery, 4.0);
        assert_eq!(request(&app, 2), expected);
        finish(&mut app, 2);
    }
}

#[test]
fn 渡した側で断った確認と質問への回答も_渡された側に見せる() {
    let (mut app, _, _dir) = app();
    let master = app.agents[0].name.clone();
    post(&mut app, None, &format!("@{master} 強制 push して"));
    post(&mut app, Some(0), "@a お願いします");
    let answer = Answered::Question {
        origin: None,
        card: None,
        answers: vec![question::Answer {
            question: "続けますか".to_owned(),
            answer: "やめて".to_owned(),
            notes: None,
            preview: None,
            typed: false,
        }],
    };
    assert!(asked(&app, 1, stands));
    app.log_answer(0, &answer);
    assert!(!asked(&app, 1, stands));
}
