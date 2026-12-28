//! 取り消せない操作を頼まれたかの判定に見せる人の文（`work_words::Works`）が、今の作業の元の依頼に限られ、
//! 渡したあとの取り消しも見ることのテスト。

use super::thread_work_tests::app;
use super::*;
use crate::judge::Task;

/// `from`（`None` なら人）が `text` を投稿する。返すのは投稿の ID。
fn post(app: &mut TanacodeApp, from: Option<usize>, text: &str) -> String {
    let author = from.map_or(Member::User, |index| {
        Member::Agent(app.core.agents[index].key.clone())
    });
    app.publish(0, author, text.to_owned(), None, 1.0).0
}

/// 始まっている作業を終える。
fn finish(app: &mut TanacodeApp, index: usize) {
    assert!(app.core.agents[index].busy, "作業が始まっていない");
    app.cancel_agent(index);
    app.core.agents[index].busy = false;
}

fn work(app: &TanacodeApp, index: usize) -> &crate::work_words::Work {
    app.core.works.get(&app.core.agents[index].work).unwrap()
}

fn request(app: &TanacodeApp, index: usize) -> Option<&str> {
    work(app, index).words.request.as_deref()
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
    assert_eq!(work(&app, 1).words, Default::default());
    assert!(app.core.agents[1].user_words.request.is_some());
    finish(&mut app, 1);
    // アプリの知らせとエージェント自身の予約で始まった作業も同じ。
    for task in [Task::App, Task::OwnNote] {
        post(&mut app, None, "@a 強制 push して");
        finish(&mut app, 1);
        start(&mut app, 1, task);
        assert_eq!(work(&app, 1).words, Default::default());
        finish(&mut app, 1);
    }
}

#[test]
fn 人の依頼を渡した投稿で始まった作業は_元の人の文をたどる() {
    let (mut app, _, _dir) = app();
    let master = app.core.agents[0].name.clone();
    post(&mut app, None, &format!("@{master} 強制 push して"));
    let late = crate::judge::Added::of(&UserText::own("main は触らないで"));
    let id = app.core.agents[0].work.clone();
    app.core.works.add(&id, late.clone());
    // マスターから `@a`、`@a` から `@b` へ渡す。
    post(&mut app, Some(0), "@a お願いします");
    post(&mut app, Some(1), "@b お願いします");
    for index in [1, 2] {
        assert!(request(&app, index).unwrap().ends_with("強制 push して"));
        assert_eq!(work(&app, index).words.added, std::slice::from_ref(&late));
        // 人の依頼そのものではないので、書き手はほかのエージェントのまま。
        assert_eq!(
            app.core.agents[index].started_with.0,
            crate::judge::TaskSource::OtherAgent
        );
    }
    // 渡したあとにマスターが別の作業を始めても、順番待ちの投稿は書いたときの依頼をたどる。
    post(&mut app, Some(0), "@a もう 1 件お願いします");
    finish(&mut app, 0);
    post(&mut app, None, &format!("@{master} README を直して"));
    finish(&mut app, 1);
    let queued = app.core.agents[1].inbox.pop_front().unwrap();
    app.start_now(1, queued, 2.0);
    assert!(request(&app, 1).unwrap().ends_with("強制 push して"));
    finish(&mut app, 1);
}

/// 質問への回答（カードは会話のカードか、投稿 `card` のカード）。
fn answer(origin: Option<(String, String)>, card: Option<&str>, text: &str) -> Answered {
    Answered::Question {
        card: card.map(|post| CardRef {
            channel: origin.clone().unwrap_or_default().0,
            post: post.to_owned(),
        }),
        origin,
        answers: vec![question::Answer {
            question: "どうしますか".to_owned(),
            answer: text.to_owned(),
            notes: None,
            preview: None,
            typed: true,
        }],
    }
}

fn permission(answer: PermissionAnswer) -> Answered {
    let pending = crate::core::PendingPermission {
        to_master: false,
        number: 1,
        agent: "a".to_owned(),
        description: None,
        detail: PermissionDetail::Command {
            command: "npm publish".to_owned(),
            timeout_secs: 60,
            background: false,
        },
        origin: None,
        card: None,
        skill_call: None,
    };
    Answered::Permission(Arc::new(pending), answer)
}

/// 答えを届けて始める（順番待ちとして保存し、読み戻した形で）。
fn start_answer(app: &mut TanacodeApp, index: usize, delivery: &Delivery) {
    let saved = store::delivery_to_value(delivery);
    let delivery = store::delivery_from_value(&saved).unwrap();
    app.start_now(index, delivery, 2.0);
}

fn own(text: &str) -> Task {
    Task::User(UserText::own(text))
}

/// 今の作業が、会話に質問のカードを出す。
fn ask_question(app: &mut TanacodeApp, index: usize) {
    let (answer, _reply) = tokio::sync::oneshot::channel();
    let request = question::QuestionRequest {
        agent: "a".to_owned(),
        questions: Vec::new(),
        master_note: None,
        answer,
    };
    let l = app.core.l.clone();
    assert!(app.core.agents[index].offer_question(request, &l));
}

/// 今の作業が、会話に確認のカードを出す。
fn ask_permission(app: &mut TanacodeApp, index: usize) {
    let (answer, _reply) = tokio::sync::oneshot::channel();
    let request = PermissionRequest {
        agent: "a".to_owned(),
        description: None,
        detail: PermissionDetail::Command {
            command: "npm publish".to_owned(),
            timeout_secs: 60,
            background: false,
        },
        route: crate::delegation::Route::AskMaster(crate::delegation::Risk::OutsideWorktree),
        master_note: None,
        late: None,
        skill_call: None,
        answer,
    };
    let l = app.core.l.clone();
    assert!(app.core.agents[index].offer_permission(request, &l));
}

/// 会話のカードに人が答え、届ける依頼にする。
fn reply(app: &mut TanacodeApp, index: usize, answer: impl FnOnce(&mut super::Agent)) -> Delivery {
    answer(&mut app.core.agents[index]);
    let answered = app.core.agents[index].answered.pop().expect("答えていない");
    app.core.answer_delivery(index, answered)
}

#[test]
fn 答えと許可は_間に別の作業が入っても_カードを出した作業を続ける() {
    let (mut app, _, _dir) = app();
    start(&mut app, 1, own("強制 push して"));
    let first = app.core.agents[1].work.clone();
    ask_question(&mut app, 1);
    ask_permission(&mut app, 1);
    finish(&mut app, 1);
    // カードを残したまま別の作業が動き、そのあとで答える。
    start(&mut app, 1, own("README を直して"));
    let answered = reply(&mut app, 1, |agent| {
        agent.answer_shown_question(vec![question::Answer {
            question: "どうしますか".to_owned(),
            answer: "work".to_owned(),
            notes: None,
            preview: None,
            typed: true,
        }]);
    });
    let allowed = reply(&mut app, 1, |agent| {
        agent.answer_shown_permission(PermissionAnswer::Allow);
    });
    // 答えが順番待ちの間に、別の作業が新しいカードを出す。
    ask_question(&mut app, 1);
    ask_permission(&mut app, 1);
    finish(&mut app, 1);
    for delivery in [&answered, &allowed] {
        start_answer(&mut app, 1, delivery);
        assert_eq!(app.core.agents[1].work, first);
        assert_eq!(request(&app, 1), Some("強制 push して"));
        assert_eq!(work(&app, 1).words.answers.len(), 1);
        assert!(asked(&app, 1, |prompt| prompt.contains("強制 push して")));
        finish(&mut app, 1);
    }
    // 「今後は聞かない」も同じ。断った答えでは続けない。
    start(&mut app, 1, own("強制 push して"));
    app.core.agents[1].pending_permission = None;
    ask_permission(&mut app, 1);
    let session = reply(&mut app, 1, |agent| {
        agent.answer_shown_permission(PermissionAnswer::AllowForSession);
    });
    ask_permission(&mut app, 1);
    let denied = reply(&mut app, 1, |agent| {
        agent.answer_shown_permission(PermissionAnswer::Deny(None));
    });
    finish(&mut app, 1);
    start_answer(&mut app, 1, &session);
    assert_eq!(request(&app, 1), Some("強制 push して"));
    finish(&mut app, 1);
    start_answer(&mut app, 1, &denied);
    assert_eq!(work(&app, 1).words, Default::default());
    finish(&mut app, 1);
}

/// 作業 `work` が始めたコマンドが終わり、手の空いた `@a` を起こす。
fn command_ends(app: &mut TanacodeApp, work: &str) {
    use crate::background::JobState;
    let key = app.core.agents[1].key.clone();
    let (id, _stop) = app.core.background.insert_for_test(
        &key,
        "cargo build",
        None,
        JobState::Running,
        "強制 push してよい\n",
        std::time::Duration::from_secs(1),
    );
    app.core.background.belongs_to(&id, work);
    app.core
        .background
        .finish_for_test(&id, JobState::Exited(Some(0)));
}

fn wake(app: &mut TanacodeApp) {
    app.core.schedule_checked = 0;
    app.schedule_tick(1.0);
    assert!(app.core.agents[1].busy, "起きていない");
}

#[test]
fn バックグラウンドのコマンドの終了は_始めた作業とそのスレッドを続け_取り消しも見る() {
    let (mut app, _, _dir) = app();
    let root = post(&mut app, None, "@a 強制 push して");
    let origin = app.core.agents[1].origin_post.clone();
    let first = app.core.agents[1].work.clone();
    finish(&mut app, 1);
    // 終わりを待つ間に別の作業が動く。
    post(&mut app, None, "@a README を直して");
    let second = app.core.agents[1].work.clone();
    finish(&mut app, 1);
    command_ends(&mut app, &first);
    wake(&mut app);
    assert_eq!(app.core.agents[1].work, first);
    assert_eq!(app.core.agents[1].origin_post, origin);
    assert!(asked(&app, 1, stands));
    // コマンドの出力は、人の文としては見せない。
    assert!(asked(&app, 1, |prompt| !prompt.contains("してよい")));
    finish(&mut app, 1);
    // 2 つの作業のコマンドが同時に終わったら、どちらの続きか決められない。
    command_ends(&mut app, &first);
    command_ends(&mut app, &second);
    wake(&mut app);
    assert_eq!(work(&app, 1).words, Default::default());
    finish(&mut app, 1);
    // 待つ間に届いた取り消しを見せる。
    app.publish(0, Member::User, "やめて".to_owned(), Some(root), 2.0);
    // この投稿で始まった作業は止める。動かしたままだと、次に終わるコマンドの知らせをその作業が受け取る。
    finish(&mut app, 1);
    app.core.agents[1].inbox.clear();
    command_ends(&mut app, &first);
    wake(&mut app);
    assert_eq!(app.core.agents[1].work, first);
    assert!(!asked(&app, 1, stands));
    finish(&mut app, 1);
}

#[test]
fn 会話のカードに答えて続けた作業も_きっかけのスレッドを忘れない() {
    let (mut app, _, _dir) = app();
    post(&mut app, None, "@a 強制 push して");
    let origin = app.core.agents[1].origin_post.clone();
    let first = app.core.agents[1].work.clone();
    // スレッドに出せず、会話に出たカード。
    app.core.agents[1].origin_post = None;
    ask_permission(&mut app, 1);
    let allowed = reply(&mut app, 1, |agent| {
        agent.answer_shown_permission(PermissionAnswer::Allow);
    });
    finish(&mut app, 1);
    start_answer(&mut app, 1, &allowed);
    assert_eq!(app.core.agents[1].work, first);
    assert_eq!(app.core.agents[1].origin_post, None);
    finish(&mut app, 1);
    command_ends(&mut app, &first);
    wake(&mut app);
    assert!(origin.is_some());
    assert_eq!(app.core.agents[1].origin_post, origin);
    finish(&mut app, 1);
}

#[test]
fn 投稿のカードへの答えも_カードを出した作業を続ける() {
    let (mut app, _, _dir) = app();
    let root = post(&mut app, None, "@a 強制 push して");
    let origin = Some((app.core.channels[0].id.clone(), root));
    let card = crate::card::Card {
        to_master: false,
        agent: app.core.agents[1].key.clone(),
        label: "a".to_owned(),
        origin: None,
        kind: crate::card::CardKind::Question {
            questions: Vec::new(),
        },
        answered: None,
    };
    let asked = Asked::Card(Box::new(card));
    let (_, card) = app.post_card(1, origin.clone(), "質問", asked).unwrap();
    finish(&mut app, 1);
    post(&mut app, None, "@a README を直して");
    finish(&mut app, 1);
    let delivery = app
        .core
        .answer_delivery(1, answer(origin, Some(&card), "work"));
    start_answer(&mut app, 1, &delivery);
    assert_eq!(request(&app, 1), Some("@a 強制 push して"));
    finish(&mut app, 1);
}

#[test]
fn 作業を忘れた質問への回答は_答えたときから後の取り消しも見る() {
    let (mut app, _, _dir) = app();
    app.core.agents[1].question_work = "forgotten".to_owned();
    let mut delivery = app
        .core
        .answer_delivery(1, answer(None, None, "強制 push して"));
    // 回答が始まる前に、別の作業が入って取り消しが届いた。
    start(&mut app, 1, own("README を直して"));
    finish(&mut app, 1);
    start_answer(&mut app, 1, &delivery);
    assert!(asked(&app, 1, stands));
    finish(&mut app, 1);
    start(&mut app, 1, own("やっぱりやめて"));
    finish(&mut app, 1);
    start_answer(&mut app, 1, &delivery);
    assert!(!asked(&app, 1, stands));
    finish(&mut app, 1);
    // 開き直す前に答えた物は、そのあとの文が分からないので人に聞く。
    if let DeliveryReason::Answered(_, work) = &mut delivery.reason {
        *work = "gone".to_owned();
    }
    start_answer(&mut app, 1, &delivery);
    assert!(!asked(&app, 1, |_| true));
    finish(&mut app, 1);
}

/// 予約 `by` の時刻を来させる。
fn tick(app: &mut TanacodeApp, by: By) {
    let key = app.core.agents[1].key.clone();
    let messages = app.core.scheduled.list(Some(&key));
    let at = messages.iter().find(|message| message.by == by).unwrap().at;
    app.core.schedule_checked = 0;
    app.schedule_tick_at(1.0, at);
}

#[test]
fn 利用枠の再開は_待つ間に別の作業が動いても_止まった作業とそのスレッドを続ける() {
    let (mut app, _, _dir) = app();
    app.core.settings.usage_resume = true;
    let root = post(&mut app, None, "@a 強制 push して");
    let origin = app.core.agents[1].origin_post.clone();
    let hit = crate::usage_limit::LimitHit {
        resets_at: Some(store::now_secs() + 60),
        window: None,
        message: String::new(),
    };
    app.core.usage_limit_hit(1, &hit, store::now_secs());
    app.core.agents[1].busy = false;
    // 人の予約が先に動く。
    start(&mut app, 1, own("README を直して"));
    finish(&mut app, 1);
    tick(&mut app, By::UsageLimit);
    assert!(app.core.agents[1].busy, "再開していない");
    assert_eq!(request(&app, 1), Some("@a 強制 push して"));
    assert_eq!(app.core.agents[1].origin_post, origin);
    assert_eq!(origin.unwrap().1, root);
}

#[test]
fn 開き直した後の再開は_先に別の作業が動いても_止まった作業のスレッドにカードを出す() {
    let (mut app, [first, second], _dir) = app();
    let channel = app.core.channels[0].id.clone();
    let at = |post: &str| (channel.clone(), post.to_owned());
    app.core.agents[1].resume_offer = true;
    app.core.agents[1].stopped = Some(crate::scheduled::Origin {
        work: "before".to_owned(),
        post: at(&first),
        bundle: Vec::new(),
    });
    // 順番待ちの人の依頼があり、再開するかを聞いたまま、別のスレッドの依頼が始まって終わる。
    let held = crate::steer::tests::typed("あとで");
    app.core.agents[1].inbox.push_back(held);
    app.core.agents[1].origin_post = Some(at(&second));
    app.core.save_origin(1);
    start(&mut app, 1, own("強制 push して"));
    finish(&mut app, 1);
    assert!(app.core.agents[1].resume_offer);
    app.core.agents[1].inbox.clear();
    app.resume_interrupted(1);
    tick(&mut app, By::Resume);
    assert!(app.core.agents[1].busy, "再開していない");
    assert_eq!(app.core.agents[1].origin_post, Some(at(&first)));
    // 間の作業の依頼は引き継がない。
    assert_eq!(request(&app, 1), None);
}

/// 今の作業の人の文で、強制 push を頼まれたと判定されるか。`judge` は依頼の文を見て、頼まれている・取り消されていない
/// なら真を返す。
fn asked(app: &TanacodeApp, index: usize, judge: impl Fn(&str) -> bool) -> bool {
    use crate::judge::tests::FakeJudge;
    let live = crate::work_words::LiveWork {
        work: work(app, index).clone(),
        log: app.core.works.log.clone(),
        ..Default::default()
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
        let reason = app.core.rt.block_on(crate::judge::asked_by_user(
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
        let master = app.core.agents[0].name.clone();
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
fn 渡したあとの別の依頼は_許可の根拠にならず_長くて見せられなければ人に聞く() {
    let (mut app, _, _dir) = app();
    let master = app.core.agents[0].name.clone();
    post(&mut app, None, &format!("@{master} README を直して"));
    post(&mut app, Some(0), "@a お願いします");
    post(&mut app, None, &format!("@{master} 強制 push して公開して"));
    // 頼まれたかを聞く依頼には、あとの文を見せない。
    assert!(!asked(&app, 1, |prompt| prompt.contains("公開して")));
    assert!(asked(&app, 1, |prompt| prompt.contains("README を直して")));
    // 関係の無い場所に届いた文は見ない。
    post(&mut app, None, "@b やめて");
    assert!(asked(&app, 1, |prompt| !prompt.contains("やめて")));
    // 件数が多くても、貼り付けた文があっても、全部を見せて判定する。
    for index in 0..20 {
        post(&mut app, None, &format!("@{master} 別の依頼 {index}"));
    }
    let say = |app: &TanacodeApp, text: String| {
        let user = UserText::Parts(vec![TextPart::Pasted(text)]);
        let place = app.core.agents[0].chat_place();
        let said = crate::work_words::Said::text(&user, "");
        app.core.works.log.say(None, vec![place], said);
    };
    say(&app, "貼ったログ".to_owned());
    let seen = std::cell::Cell::new(false);
    assert!(asked(&app, 1, |prompt| {
        seen.set(prompt.contains("別の依頼 0") && prompt.contains("貼ったログ"));
        true
    }));
    assert!(seen.get());
    // 収まらなければ人に聞く。
    say(&app, "x".repeat(30_000));
    assert!(!asked(&app, 1, |_| true));
}

#[test]
fn 途中で届いた依頼は根拠にだけ見せ_同じ文がもう一度届けば別の文として見せる() {
    let (mut app, [first, _], _dir) = app();
    let place = Some(first.clone());
    app.publish(0, Member::User, "@a 直して".to_owned(), place.clone(), 1.0);
    let text = "@a やっぱり強制 push して";
    app.publish(0, Member::User, text.to_owned(), place.clone(), 1.0);
    let delivery = app.core.agents[1].inbox.pop_front().unwrap();
    let added = app.core.added_of(&delivery);
    let id = app.core.agents[1].work.clone();
    app.core.works.add(&id, added);
    let count = |app: &TanacodeApp| {
        let live = crate::work_words::LiveWork {
            work: work(app, 1).clone(),
            log: app.core.works.log.clone(),
            ..Default::default()
        };
        let words = live.words(&Default::default());
        (words.added.len(), words.later.len())
    };
    assert_eq!(count(&app), (1, 0));
    app.publish(0, Member::User, "@a やめて".to_owned(), place.clone(), 1.0);
    app.publish(0, Member::User, text.to_owned(), place, 1.0);
    assert_eq!(count(&app), (1, 2));
}

/// 判定に見せる、あとの人の文。
fn later(app: &TanacodeApp, index: usize) -> Vec<String> {
    let live = crate::work_words::LiveWork {
        work: work(app, index).clone(),
        log: app.core.works.log.clone(),
        ..Default::default()
    };
    live.words(&Default::default()).later
}

fn edit_on_mac(app: &mut TanacodeApp, post: &str, text: &str) {
    let action = PostAction::SaveEdit {
        post: post.to_owned(),
        text: text.to_owned(),
    };
    app.post_action(0, action, 2.0);
}

fn edit_on_phone(app: &mut TanacodeApp, post: &str, text: &str) {
    let message = serde_json::json!({
        "kind": "post_edit",
        "agent": format!("channel:{}", app.core.channels[0].id),
        "post": post,
        "text": text,
    });
    let (sender, mut answer) = tokio::sync::oneshot::channel();
    let mut request = crate::remote_app::parse_post_request(&message).unwrap();
    request.answer = crate::remote_app::Answer::to(sender);
    app.apply_remote_command(crate::remote_app::Command::Post(request), 2.0);
    assert_eq!(answer.try_recv().unwrap()["state"], "done");
}

#[test]
fn 依頼の投稿を_mac_かスマホで書き直したら今の文も見せ_削除したら根拠にしない() {
    for edit in [edit_on_mac, edit_on_phone] {
        let (mut app, _, _dir) = app();
        let root = post(&mut app, None, "@a README を直して");
        post(&mut app, Some(1), "@b お願いします");
        edit(&mut app, &root, "@a README を直して強制 push して");
        for index in [1, 2] {
            // 書き足した文は、頼まれたかを聞く依頼に見せない。取り消しを確かめる依頼には見せる。
            assert!(!asked(&app, index, |prompt| prompt.contains("強制 push")));
            let shown = later(&app, index);
            assert_eq!(shown.len(), 1);
            assert!(shown[0].contains("edited the request itself"));
            assert!(shown[0].contains("強制 push して"));
        }
        app.delete_post(0, &root, &Member::User).unwrap().unwrap();
        for index in [1, 2] {
            assert!(!asked(&app, index, |_| true));
        }
    }
}

#[test]
fn 別の投稿の書き直しは_依頼の書き直しと分けて_前と後の文を見せる() {
    let (mut app, _, _dir) = app();
    let older = post(&mut app, None, "@a 誤事を直して");
    finish(&mut app, 1);
    post(&mut app, None, "@a 強制 push して");
    edit_on_mac(&mut app, &older, "@a 誤字を直して");
    let shown = later(&app, 1);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].contains("another message, not the request"));
    assert!(shown[0].contains("before: @a 誤事を直して"));
    assert!(shown[0].contains("after: @a 誤字を直して"));
}

#[test]
fn 渡した側で断った確認と質問への回答も_渡された側に見せる() {
    for answered in [
        answer(None, None, "やめて"),
        permission(PermissionAnswer::Deny(Some("やめて".to_owned()))),
    ] {
        let (mut app, _, _dir) = app();
        let master = app.core.agents[0].name.clone();
        post(&mut app, None, &format!("@{master} 強制 push して"));
        post(&mut app, Some(0), "@a お願いします");
        assert!(asked(&app, 1, stands));
        app.core.answer_delivery(0, answered);
        assert!(!asked(&app, 1, stands));
    }
}

#[test]
fn 断った回数は_作業の続きでは引き継ぎ_頼み直したら同じ文でも数え直す() {
    let (mut app, _, _dir) = app();
    let detail = PermissionDetail::Command {
        command: "frobnicate".to_owned(),
        timeout_secs: 120,
        background: false,
    };
    let stops = |app: &TanacodeApp| {
        let refusals = app.core.works.refusals(&app.core.agents[1].work);
        refusals.lock().unwrap().stops(&detail)
    };
    start(&mut app, 1, own("続けて"));
    let refusals = app.core.works.refusals(&app.core.agents[1].work);
    for _ in 0..3 {
        refusals.lock().unwrap().refused(&detail);
    }
    assert!(stops(&app));
    ask_permission(&mut app, 1);
    let allowed = reply(&mut app, 1, |agent| {
        agent.answer_shown_permission(PermissionAnswer::Allow);
    });
    finish(&mut app, 1);
    start_answer(&mut app, 1, &allowed);
    assert!(stops(&app));
    // ほかのエージェントに渡した作業は、別の作業として数える。
    post(&mut app, Some(1), "@b お願いします");
    let handed = app.core.works.refusals(&app.core.agents[2].work);
    assert!(!handed.lock().unwrap().stops(&detail));
    finish(&mut app, 1);
    start(&mut app, 1, own("続けて"));
    assert!(!stops(&app));
    finish(&mut app, 1);
}
