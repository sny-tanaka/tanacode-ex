//! スマホからの操作への返事の見本（`tests/phone_samples/replies_*.json`）。
//!
//! 操作の処理をコアへ移しても変わらないことを、移す前のコードで作った見本と比べて確かめます。1 つの操作につき、頼んだ伝文、
//! 返事、Mac に出た知らせを並べ、最後に操作後の状態を置きます。作り直し方は `phone_sample_tests` と同じです。

use super::*;
use crate::{
    core::CliError,
    plugin_cli::{Action, Failure},
    remote_app as ra,
    store::NoticeKind,
};

/// 操作と返事の記録。
struct Replies {
    sample: Sample,
    made: Vec<Value>,
}

/// 伝文 `message` を、待ち受けと同じ読み方で依頼にして行い、返事を返す（返事を待たない伝文は `null`、後で返る物は `later`）。
fn deliver(app: &mut TanacodeApp, message: &Value) -> Value {
    if message["type"].is_string() {
        app.apply_remote_command(ra::parse_command(message).unwrap(), 1000.0);
        return Value::Null;
    }
    let kind = message["kind"].as_str().unwrap();
    if kind == ra::SEND_CALL {
        let (sender, mut outcome) = oneshot::channel();
        let request = ra::parse_request(message)
            .unwrap()
            .open_files(app.core.post_images_dir.as_deref())
            .answered_to(sender);
        app.apply_remote_command(Command::Send(request), 1000.0);
        return match outcome.try_recv().unwrap() {
            ra::SendOutcome::Started => json!("started"),
            ra::SendOutcome::Queued { id, seq } => json!({ "queued": id, "seq": seq }),
            ra::SendOutcome::Refused { reason, missing } => {
                json!({ "refused": reason, "missing": missing })
            }
            ra::SendOutcome::Unknown => json!("unknown"),
        };
    }
    let (sender, mut answer) = oneshot::channel();
    let to = ra::Answer::to(sender);
    let store = app.core.post_images_dir.clone();
    let command = if ra::is_screen_call(kind) {
        match ra::parse_screen_command(message, to).unwrap() {
            Command::Schedule(request) => Command::Schedule(request.open_files(store.as_deref())),
            command => command,
        }
    } else if kind.starts_with("post_") {
        let request = ra::parse_post_request(message).unwrap();
        Command::Post(ra::PostRequest {
            answer: to,
            ..request
        })
    } else if kind.starts_with("def_") {
        let request = ra::parse_definition_request(message).unwrap();
        Command::Definition(ra::DefinitionRequest {
            answer: to,
            ..request
        })
    } else {
        let request = ra::parse_queue_request(message).unwrap();
        Command::Queue(ra::QueueRequest {
            answer: to,
            ..request
        })
    };
    app.apply_remote_command(command, 1000.0);
    answer.try_recv().unwrap_or_else(|_| json!("later"))
}

/// `value` に `more` の欄を足す。
fn with(mut value: Value, more: Value) -> Value {
    for (key, field) in more.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

impl Replies {
    fn new(sample: Sample) -> Self {
        Self {
            sample,
            made: Vec::new(),
        }
    }

    fn app(&mut self) -> &mut TanacodeApp {
        &mut self.sample.app
    }

    fn ask(&mut self, message: Value) -> Value {
        self.ask_with(message, |reply| reply)
    }

    /// 返事のうち、この Mac の環境で変わる所を `adjust` で除いて記録する。
    fn ask_with(&mut self, message: Value, adjust: fn(Value) -> Value) -> Value {
        self.app().toasts = Default::default();
        let reply = deliver(self.app(), &message);
        let mac = json!(self.sample.app.toasts.texts());
        let mut made = json!({ "ask": message, "reply": adjust(reply.clone()) });
        if mac != json!([]) {
            made["mac"] = mac;
        }
        self.made.push(made);
        reply
    }

    /// 同じ場所（エージェントの鍵か、チャンネルとスレッド）への操作をまとめて行う。
    fn each<const N: usize>(&mut self, agent: &str, messages: [Value; N]) -> [Value; N] {
        messages.map(|message| self.ask(with(message, json!({ "agent": agent }))))
    }

    /// 記録と、操作後の状態 `after` を、見本 `name` と比べる。
    fn check(&self, name: &str, after: &Value) {
        self.sample
            .check_short(name, &json!({ "asks": self.lines(), "after": after }));
    }

    /// 操作の数が多いので、並びを途中で縮めないよう、番号を鍵にする。
    fn lines(&self) -> Value {
        let lines = self.made.iter().enumerate();
        Value::Object(
            lines
                .map(|(at, made)| (format!("{at:03}"), made.clone()))
                .collect(),
        )
    }
}

/// 番号を鍵にした並び（途中で縮めない）。
fn numbered(rows: impl Iterator<Item = Value>) -> Value {
    Value::Object(
        rows.enumerate()
            .map(|(at, row)| (format!("{at:03}"), row))
            .collect(),
    )
}

/// 投稿、受け箱、予約、後で見る投稿の様子。
fn state(app: &TanacodeApp) -> Value {
    let core = &app.core;
    let posts = |channel: &Channel| {
        numbered(channel.posts.iter().map(|post| {
            json!({
                "author": format!("{:?}", post.author),
                "text": post.text,
                "parent": post.parent,
                "edited": post.edited_at.is_some(),
                "deleted": post.deleted(),
                "images": post.images,
                "quote": post.quote.as_ref().map(|quote| &quote.post),
                "reactions": post.reactions.iter().map(|reaction| (reaction.stamp.clone(),
                    json!(reaction.by.len()))).collect::<serde_json::Map<_, _>>(),
                "card": post.card.as_ref().map(|card| {
                    let answered = card.answered.as_ref();
                    answered.map(|answer| json!([answer.text, answer.delivered]))
                }),
            })
        }))
    };
    let agents = core.agents.iter().map(|agent| {
        json!({
            "name": agent.name,
            "busy": agent.busy,
            "stopping": agent.stopping(),
            "inbox": numbered(agent.inbox.iter().map(|delivery| json!({
                "text": delivery.text,
                "images": delivery.images,
                "leaving": delivery.typed().is_some_and(|typed| typed.leaving.is_some()),
                "quotes": delivery.quotes.len(),
            }))),
            "last": agent.items.last().map(|item| format!("{:?}", crate::core::entry(item))),
            "items": agent.items.len(),
            "asks": [agent.pending_permission.is_some(), agent.pending_question.is_some(),
                agent.pending_elicitation.is_some()],
            "folders": agent.added_folders,
        })
    });
    json!({
        "agents": numbered(agents),
        "posts": posts(&core.channels[0]),
        "scheduled_posts": numbered(core.scheduled.posts(Some(&core.channels[0].id)).iter().map(|post|
            json!({ "text": post.text, "at": post.at, "parent": post.parent, "images": post.images }))),
        "scheduled": numbered(core.scheduled.list(None).iter().map(|message|
            json!({ "text": message.text, "at": message.at, "by": format!("{:?}", message.by) }))),
        "saved": numbered(core.saved.all().iter().map(|saved| json!(format!("{saved:?}")))),
    })
}

/// 添付の保存先と、別のチャンネルにだけある文を加えた画面。
fn sample_for_replies() -> Sample {
    let mut sample = sample();
    let stored = sample.dir.path().join("stored");
    std::fs::create_dir(&stored).unwrap();
    sample.app.core.post_images_dir = Some(stored);
    let far = Member::Agent(sample.app.core.agents[3].key.clone());
    let secret = format!("{SECRET} の話");
    let post = sample.app.core.channels[1].post(far, secret.clone(), None, vec![]);
    sample.names.push((post, "post-secret".to_owned()));
    // 引用には発言の時刻が出るので、決まった時刻にする。
    for agent in &mut sample.app.core.agents {
        *agent.item_times = vec![BASE; agent.items.len()];
    }
    let channel = sample.app.core.channels[1].id.clone();
    let added = sample.app.core.scheduled.add_post_quoting(
        &channel,
        None,
        (&secret, &[], None),
        4_000_000_000,
        BASE,
    );
    sample
        .names
        .push((added.unwrap().id, "scheduled-secret".to_owned()));
    sample
}

/// 名前 `name` の付いた物の ID。
fn id(sample: &Sample, name: &str) -> String {
    let found = sample.names.iter().find(|(_, known)| known == name);
    found.unwrap().0.clone()
}

#[test]
fn スマホからの依頼と投稿への返事は見本と同じ() {
    let mut replies = Replies::new(sample_for_replies());
    let sample = &replies.sample;
    let keys: Vec<String> = (0..5)
        .map(|at| id(sample, &format!("agent-{at}")))
        .collect();
    let post = |at: usize| id(sample, &format!("post-{at}"));
    let [first, second, card, question, gone] = [0, 1, 4, 5, 7].map(post);
    let theirs = post(6);
    let secret = id(sample, "post-secret");
    let channel = sample.app.core.channels[0].id.clone();
    let place = format!("channel:{channel}");
    let thread = format!("thread:{channel}:{first}");
    let stored = sample.app.core.post_images_dir.clone().unwrap();
    let files = [
        ("shot.png", &b"\x89PNG\r\n\x1a\nxx"[..]),
        ("data.csv", b"a,b\n"),
        ("gone.csv", b"-"),
        ("queued.csv", b"c\n"),
    ]
    .map(|(name, data)| crate::post_file::store_bytes(&stored, name, data).unwrap());
    std::fs::remove_file(stored.join(&files[2])).unwrap();
    // 行の名前は、会話を公開したときに決まる。
    sample.open(&[keys[1].clone()]);
    replies.app().handle_events(1000.0);
    let shown = replies.sample.published().conversations[&keys[1]].full();
    let shown: Value = serde_json::from_str(&shown).unwrap();
    let rows = shown["items"].as_array().unwrap();
    let row = rows.iter().find_map(|item| item["row"].as_str()).unwrap();

    // 投稿
    let send = |text: &str, token: &str| json!({ "kind": "send", "text": text, "token": token, "inserted": [] });
    let to = |place: &str, message: Value| with(message, json!({ "agent": place }));
    let shot = json!({ "files": [files[0], files[1]], "quote": first });
    for message in [
        to(&place, with(send("画像です", "p1"), shot.clone())),
        // つながりが切れた後の送り直しと、受け取ったかの確かめ
        to(&place, with(send("画像です", "p1"), shot)),
        to(&place, with(send("画像です", "p1"), json!({ "ask": true }))),
        to(&place, with(send("後で届く", "p2"), json!({ "ask": true }))),
        to(&place, send("後で届く", "p2")),
        to(&thread, send("返信です", "p3")),
        to(&format!("thread:{channel}:none"), send("迷子", "p4")),
        to("channel:none", send("迷子", "p5")),
        to(
            &place,
            with(send("無い添付", "p6"), json!({ "files": [files[2]] })),
        ),
        // 断った依頼は、同じ印でも送り直せる
        to(&place, send("無い添付", "p6")),
    ] {
        replies.ask(message);
    }
    let on = |post: &str, message: Value| with(message, json!({ "agent": place, "post": post }));
    let react = |on: bool| json!({ "kind": "post_react", "stamp": "LGTM", "on": on });
    for message in [
        on(&first, react(true)),
        on(&first, react(true)),
        on(&first, react(false)),
        on(
            &first,
            json!({ "kind": "post_react", "stamp": "無い", "on": true }),
        ),
        on(
            &second,
            json!({ "kind": "post_edit", "text": "書き直した" }),
        ),
        on(
            &theirs,
            json!({ "kind": "post_edit", "text": "書き直した" }),
        ),
        on(&theirs, json!({ "kind": "post_delete" })),
        on(&theirs, json!({ "kind": "post_text" })),
        on(&gone, json!({ "kind": "post_text" })),
        on(&secret, json!({ "kind": "post_text" })),
        on(&secret, json!({ "kind": "post_quote" })),
        on(&first, json!({ "kind": "post_quote" })),
        on(&theirs, json!({ "kind": "post_read" })),
        on(&second, json!({ "kind": "post_save", "on": true })),
        on(&second, json!({ "kind": "post_remind", "at": 1 })),
        on(
            &second,
            json!({ "kind": "post_remind", "at": 4_000_000_000_u64 }),
        ),
        on(&second, json!({ "kind": "post_remind", "at": null })),
        on(&second, json!({ "kind": "post_done", "on": true })),
        on(&second, json!({ "kind": "post_done", "on": false })),
        on(&second, json!({ "kind": "post_save", "on": false })),
        on(&second, json!({ "kind": "post_done", "on": true })),
        on(
            &first,
            json!({ "kind": "post_thread_name", "name": "新しい名前" }),
        ),
        on(
            &card,
            json!({ "kind": "post_thread_name", "name": "返信には付けない" }),
        ),
        on(&second, json!({ "kind": "post_delete" })),
        on(&second, json!({ "kind": "post_delete" })),
    ] {
        replies.ask(message);
    }
    // カード。違う印と 2 度目の回答は受けない
    let mark = |app: &TanacodeApp, post: &str| {
        let post = app.core.channels[0].find(post).unwrap();
        crate::core::card_id(post, post.card.as_ref().unwrap())
    };
    let (permit, choose) = (
        mark(&replies.sample.app, &card),
        mark(&replies.sample.app, &question),
    );
    let allow = json!({ "kind": "post_permission", "reply": "allow" });
    let pick = |label: &str| json!({ "kind": "post_question", "answers": [{ "picked": [label], "text": "" }] });
    for (post, id, message) in [
        (&card, "old", allow.clone()),
        (&card, "old", json!({ "kind": "post_card_text" })),
        (&card, &permit, json!({ "kind": "post_card_text" })),
        (&question, &permit, allow.clone()),
        (&card, &permit, allow.clone()),
        (&card, &permit, allow),
        (&question, "old", pick("速さ")),
        (&question, &choose, pick("無い")),
        (
            &question,
            &choose,
            json!({ "kind": "post_question", "answers": [] }),
        ),
        (&question, &choose, pick("速さ")),
        (&question, &choose, pick("丁寧さ")),
    ] {
        replies.ask(on(post, with(message, json!({ "card": id }))));
    }

    // エージェントの確認と質問。古い印と 2 度目の回答は受けない
    let app = &replies.sample.app;
    let asked = [
        crate::core::remote_question_id(app.core.agents[0].pending_question.as_ref().unwrap()),
        crate::core::remote_permission_id(app.core.agents[2].pending_permission.as_ref().unwrap()),
        elicitation_id(app.core.agents[3].pending_elicitation.as_ref().unwrap()),
        "7".to_owned(),
    ];
    std::mem::forget(app.core.browsers.insert_ask_for_test(
        &keys[2],
        7,
        "確認の番号を入れてください",
    ));
    let answers = |label: &str| json!([{ "picked": [label], "text": "" }]);
    let values =
        |value: &str| json!({ "kind": "ask_elicitation", "reply": "send", "values": [[value]] });
    let allow = json!({ "kind": "ask_permission", "reply": "allow" });
    let browser = json!({ "kind": "ask_browser", "done": false, "reason": "番号が届きません" });
    let ask_question = |label: &str| json!({ "kind": "ask_question", "answers": answers(label) });
    for (agent, card, message) in [
        (0, "old", ask_question("速さ")),
        (0, asked[0].as_str(), ask_question("無い")),
        (0, &asked[0], ask_question("速さ")),
        (0, &asked[0], ask_question("速さ")),
        (2, "old", allow.clone()),
        (2, "old", json!({ "kind": "ask_text" })),
        (2, &asked[1], json!({ "kind": "ask_text" })),
        (1, &asked[1], allow.clone()),
        (2, &asked[1], allow.clone()),
        (2, &asked[1], allow),
        (3, "old", values("東")),
        (3, &asked[2], values("北")),
        (
            3,
            &asked[2],
            json!({ "kind": "ask_elicitation", "reply": "send", "values": [[]] }),
        ),
        (3, &asked[2], values("東")),
        (3, &asked[2], values("東")),
        (2, "8", browser.clone()),
        (2, &asked[3], browser.clone()),
        (2, &asked[3], browser),
    ] {
        replies.ask(with(message, json!({ "agent": keys[agent], "card": card })));
    }

    // エージェントへの依頼。作業中の @a と @b には積まれ、手の空いた相手はすぐ始める
    let queued = |reply: &Value| reply["queued"].as_str().unwrap().to_owned();
    let busy = with(
        send("次にこれを", "a1"),
        json!({ "files": [files[3]], "quote": row }),
    );
    let one = queued(&replies.ask(to(&keys[1], busy.clone())));
    replies.ask(to(&keys[1], busy));
    let two = queued(&replies.ask(to(&keys[1], send("その次", "a2"))));
    for message in [
        to(&keys[1], send("/compact", "a3")),
        to(&keys[1], with(send("確かめ", "a4"), json!({ "ask": true }))),
        to(&keys[3], send("始めて", "a5")),
        to(&keys[3], send("始めて", "a5")),
        to(&keys[4], send("アーカイブした相手", "a6")),
        // 返事を待たない以前の画面からの依頼
        json!({ "type": "send", "agent": keys[1], "text": "以前の画面から" }),
        json!({ "type": "send", "agent": "none", "text": "以前の画面から" }),
        json!({ "type": "permission", "agent": keys[2], "id": "old", "reply": "allow" }),
        json!({ "type": "question", "agent": keys[0], "id": "old", "answers": null }),
    ] {
        replies.ask(message);
    }

    // 順番待ち
    let act =
        |kind: &str, id: &str, token: &str| json!({ "kind": kind, "queued": id, "token": token });
    replies.each(
        &keys[1],
        [
            act("queue_take", &one, "b1"),
            act("queue_take", &one, "b2"),
            act("queue_taken", &one, "b1"),
            act("queue_taken", &one, "b2"),
            act("queue_taken", &one, "b2"),
            act("queue_take", &one, "b3"),
            act("queue_start", &two, "b4"),
            act("queue_resend", &two, "b4"),
            json!({ "kind": "resume_offer", "resume": true }),
            json!({ "kind": "stop_run", "run": "old" }),
            json!({ "kind": "quote_row", "row": row }),
            json!({ "kind": "quote_row", "row": "none" }),
            json!({ "kind": "row_text", "row": row }),
            json!({ "kind": "row_text", "row": "none" }),
        ],
    );
    replies.each(
        &keys[4],
        [
            act("queue_take", &two, "b5"),
            act("queue_taken", &two, "b5"),
        ],
    );
    let after = state(&replies.sample.app);
    replies.check("replies_requests", &after);
}

#[test]
fn スマホからの予約と会話の操作への返事は見本と同じ() {
    let mut sample = sample_for_replies();
    let keys: Vec<String> = (0..5)
        .map(|at| id(&sample, &format!("agent-{at}")))
        .collect();
    let (first, secret) = (id(&sample, "post-0"), id(&sample, "scheduled-secret"));
    let app = &mut sample.app;
    let channel = app.core.channels[0].id.clone();
    // MCP サーバー。接続先には、送ってはいけない値を入れる。
    let work = app.core.agents[1].workspace.clone().unwrap();
    let config = json!({ "mcpServers": {
        "sample": { "type": "http", "url": format!("https://{SECRET}.invalid/mcp") },
        "broken": { "type": "http" },
    } });
    std::fs::write(work.join(".mcp.json"), config.to_string()).unwrap();
    std::fs::write(work.join("invoice.md"), "x").unwrap();
    let hub = Arc::new(mcp::McpHub::default());
    let servers = mcp::load(&work).servers;
    let server = servers.iter().find(|server| server.name == "sample");
    hub.connected_for_test(
        server.unwrap().clone(),
        vec![json!({ "name": "create_issue", "annotations": { "readOnlyHint": true } })],
    );
    app.core.agents[1].mcp = hub;
    let (task, _stopped) = app.core.background.insert_for_test(
        &keys[1],
        "npm run dev",
        Some("開発サーバー"),
        crate::background::JobState::Running,
        "ready\n",
        std::time::Duration::from_secs(12),
    );
    sample.names.push((task.clone(), "task-running".to_owned()));
    let mut replies = Replies::new(sample);

    // 予約の投稿と、エージェントへの予約
    let soon = 4_000_000_000_u64;
    let (place, thread) = (
        format!("channel:{channel}"),
        format!("thread:{channel}:{first}"),
    );
    let at = |kind: &str, id: &str, at: u64| json!({ "kind": kind, "scheduled": id, "at": at });
    for (place, quote) in [(&place, Some(&first)), (&keys[3], None)] {
        let add = |text: &str, at: u64| json!({ "kind": "schedule_add", "text": text, "inserted": [], "quote": quote, "at": at });
        replies.each(place, [add("昔の予約", 1), add("明日の確認", soon)]);
        let core = &replies.sample.app.core;
        let added = match quote {
            Some(_) => core.scheduled.posts(Some(&channel))[0].id.clone(),
            None => core.scheduled.list(Some(&keys[3]))[0].id.clone(),
        };
        for other in [&thread, &keys[2]] {
            replies.ask(with(
                at("schedule_cancel", &added, 0),
                json!({ "agent": other }),
            ));
        }
        replies.each(
            place,
            [
                at("schedule_move", &added, 1),
                at("schedule_move", &added, soon + 60),
                at("schedule_take", &added, 0),
                at("schedule_take", &secret, 0),
                at("schedule_now", &secret, 0),
                at("schedule_cancel", &secret, 0),
                at("schedule_cancel", &added, 0),
                at("schedule_cancel", &added, 0),
                add("すぐ送る", soon),
            ],
        );
        let core = &replies.sample.app.core;
        let added = match quote {
            Some(_) => core.scheduled.posts(Some(&channel))[0].id.clone(),
            None => core.scheduled.list(Some(&keys[3]))[0].id.clone(),
        };
        // 2 度頼まれても、送るのは 1 度だけ
        replies.each(
            place,
            [at("schedule_now", &added, 0), at("schedule_now", &added, 0)],
        );
    }
    // エージェントが入れた予約は、取り消せるが、文は戻さない
    let theirs = replies.sample.app.core.scheduled.list(Some(&keys[1]))[0]
        .id
        .clone();
    replies.each(
        &keys[1],
        [
            at("schedule_take", &theirs, 0),
            at("schedule_cancel", &theirs, 0),
        ],
    );

    // 会話の操作
    let act = |act: &str, tool: &str, on: bool| json!({ "kind": "talk_server", "server": "sample", "act": act, "tool": tool, "on": on });
    let builtin = |name: &str| json!({ "kind": "talk_builtin", "name": name, "on": false });
    let offer = |id: &str| json!({ "kind": "talk_offer", "offer": id, "reply": "not_now" });
    replies.each(
        &keys[1],
        [
            json!({ "kind": "talk_tools" }),
            act("offer", "create_issue", false),
            act("allow", "create_issue", true),
            act("allow", "none", true),
            builtin("web_search"),
            builtin("none"),
            json!({ "kind": "talk_tools" }),
            act("stop", "", false),
            act("offer", "create_issue", true),
            act("retry", "", false),
            json!({ "kind": "talk_server", "server": "none", "act": "stop" }),
            offer("other@example"),
            offer("sample-lsp@example"),
            offer("sample-lsp@example"),
            json!({ "kind": "talk_plugin_command", "command": "old", "plugin": "sample-tools@example", "run": true }),
            json!({ "kind": "talk_plugin_command", "command": "sample-sha", "plugin": "sample-tools@example", "run": false }),
            json!({ "kind": "talk_plugin_command", "command": "sample-sha", "plugin": "sample-tools@example", "run": false }),
            json!({ "kind": "talk_compact" }),
            json!({ "kind": "talk_online", "on": true }),
            json!({ "kind": "talk_online", "on": false }),
        ],
    );
    // 走っている時間は毎回変わる。
    let detail = json!({ "kind": "talk_task", "agent": keys[1], "task": task });
    replies.ask(detail);
    let options =
        json!({ "kind": "talk_export", "tool_output": false, "diffs": true, "tilde": true });
    replies.ask_with(with(options, json!({ "agent": keys[1] })), |mut reply| {
        // 書き出した日時を除く。
        let html = reply["html"].as_str().unwrap();
        reply["html"] = json!([
            html.contains("サンプルを直して"),
            html.contains("省"),
            html.matches("<details").count(),
        ]);
        reply["name"] = json!(reply["name"].as_str().unwrap().ends_with(".html"));
        reply
    });
    let folder = std::fs::canonicalize(replies.sample.dir.path().join("own")).unwrap();
    replies.app().core.agents[1].added_folders = vec![folder.clone()];
    replies.each(
        &keys[1],
        [
            json!({ "kind": "talk_task", "task": "none" }),
            json!({ "kind": "talk_stop_task", "task": "none" }),
            json!({ "kind": "talk_stop_task", "task": task }),
            json!({ "kind": "talk_suggest", "text": "見て @invo" }),
            json!({ "kind": "talk_suggest", "text": "/compac" }),
            json!({ "kind": "talk_suggest", "text": "ふつうの文" }),
            json!({ "kind": "talk_add_folder", "folder": "/etc" }),
            json!({ "kind": "talk_remove_folder", "folder": "/none" }),
            json!({ "kind": "talk_remove_folder", "folder": folder }),
            json!({ "kind": "talk_translate", "row": "none", "retry": false }),
        ],
    );
    replies.each(
        &keys[3],
        [
            json!({ "kind": "talk_compact" }),
            json!({ "kind": "talk_online", "on": true }),
        ],
    );
    replies.each(&keys[4], [json!({ "kind": "talk_tools" })]);
    let app = &replies.sample.app;
    let settings = &app.core.settings;
    let after = json!({
        "state": state(app),
        "always_allow": settings.always_allow,
        "mcp_tools_off": settings.mcp_tools_off,
        "web_search": app.core.agents[1].builtins.web_search,
    });
    replies.check("replies_talk", &after);
}

#[test]
fn 終了を決めた後に届いたスマホの操作は_行わずに残す() {
    let mut sample = sample();
    let place = format!("channel:{}", sample.app.core.channels[0].id);
    let message = json!({ "kind": "send", "agent": place, "text": "終了の後", "token": "t1", "inserted": [] });
    let (sender, mut outcome) = oneshot::channel();
    let request = ra::parse_request(&message).unwrap().answered_to(sender);
    let before = sample.app.core.channels[0].posts.len();
    let link = sample.app.core.remote_app.link();
    sample.app.core.quit.leaving = true;
    sample.app.update_public();
    link.commands.send(Command::Send(request)).unwrap();
    let ctx = sample.app.ctx.clone();
    sample.app.advance(&ctx);
    assert_eq!(sample.app.core.channels[0].posts.len(), before);
    assert!(matches!(
        outcome.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    // 終了をやめたら、1 度だけ行う。
    sample.app.core.quit.leaving = false;
    sample.app.update_public();
    sample.app.advance(&ctx);
    sample.app.advance(&ctx);
    assert_eq!(sample.app.core.channels[0].posts.len(), before + 1);
    assert_eq!(outcome.try_recv(), Ok(ra::SendOutcome::Started));
}

/// ホームの定義は Mac ごとに違うので、テストで置いたファイルの定義だけを残す。
fn only_tester(mut reply: Value) -> Value {
    for list in ["rows", "personas"] {
        if let Some(rows) = reply[list].as_array_mut() {
            rows.retain(|row| {
                let label = row["label"].as_str().unwrap_or_default();
                row["name"] == "tester" || label.starts_with("tester (/")
            });
        }
    }
    reply
}

#[test]
fn スマホからの管理と設定の操作への返事は見本と同じ() {
    use base64::Engine;
    let mut sample = sample_for_replies();
    settle_plugins(&mut sample.app);
    let keys: Vec<String> = (0..5)
        .map(|at| id(&sample, &format!("agent-{at}")))
        .collect();
    let work = std::fs::canonicalize(sample.dir.path()).unwrap();
    std::fs::create_dir_all(work.join(".claude/agents")).unwrap();
    std::fs::write(
        work.join(".claude/agents/tester.md"),
        "---\nname: tester\ndescription: テストを書く\n---\nテストを書いてください。\n",
    )
    .unwrap();
    std::fs::write(work.join("README.md"), "# サンプル\n2 行目\n").unwrap();
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(work.join("src/sample.rs"), "let a = 1;\nlet b = 2;\n").unwrap();
    let app = &mut sample.app;
    app.core.avatars_dir = Some(work.join("avatars"));
    app.core.stamps_dir = Some(work.join("stamps"));
    let channel = app.core.channels[0].id.clone();
    let other = app.core.channels[1].id.clone();
    let connection = app.core.settings.connections[0].id.clone();
    app.core
        .models_by_connection
        .insert(connection.clone(), Ok(vec!["example-model".to_owned()]));
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(32, 32)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let picture = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let mut replies = Replies::new(sample);
    let place = format!("channel:{channel}");

    // エージェント定義
    replies.ask(json!({ "kind": "def_list" }));
    let personas = replies.ask_with(json!({ "kind": "def_personas" }), only_tester);
    let persona = personas["rows"].as_array().unwrap().iter();
    let persona = persona
        .filter(|row| row["label"].as_str().unwrap().starts_with("tester ("))
        .find(|row| {
            row.to_string()
                .contains(work.file_name().unwrap().to_str().unwrap())
        })
        .unwrap()["id"]
        .clone();
    replies.ask(json!({ "kind": "def_persona", "persona": "none" }));
    let form = replies.ask(json!({ "kind": "def_persona", "persona": persona }));
    let made = form["definition"]["id"].as_str().unwrap().to_owned();
    replies
        .sample
        .names
        .push((made.clone(), "definition-made".to_owned()));
    let taken = replies.ask(json!({ "kind": "def_picture", "data": picture }));
    replies.ask(json!({ "kind": "def_picture", "data": "!" }));
    let draft = |id: &str, name: &str, version: Value| {
        json!({ "kind": "def_save", "definition": id, "version": version, "name": name,
            "icon": "template:3", "prompt": "確かめる", "connection": connection,
            "model": "example-model", "effort": null, "context_size": 200_000 })
    };
    for message in [
        with(
            draft(&made, "tester", Value::Null),
            json!({ "icon": "image:other.png" }),
        ),
        with(
            draft(&made, "tester", Value::Null),
            json!({ "icon": taken["icon"] }),
        ),
        with(draft(&made, "", Value::Null), json!({})),
        with(
            draft(&made, "tester", Value::Null),
            json!({ "model": "none" }),
        ),
        with(
            draft(&made, "tester", Value::Null),
            json!({ "context_size": 1 }),
        ),
        draft(&made, "別の名前", json!("old")),
    ] {
        replies.ask(message);
    }
    let form = replies.ask(json!({ "kind": "def_open", "definition": made }));
    let version = form["definition"]["version"].clone();
    replies.ask(draft(&made, "確認係", version));
    replies.ask(json!({ "kind": "def_open", "definition": "none" }));
    replies.ask(json!({ "kind": "def_models", "connection": connection, "reload": false }));
    replies.ask(json!({ "kind": "def_models", "connection": "none", "reload": false }));
    let form = replies.ask(json!({ "kind": "def_open", "definition": keys[1], "of": "agent" }));
    let version = form["definition"]["version"].clone();
    let edit = with(draft(&keys[1], "a2", version), json!({ "of": "agent" }));
    replies.ask(edit.clone());
    replies.ask(edit);

    // メンバーとエージェント
    let member = |kind: &str, more: Value| with(json!({ "kind": kind, "agent": place }), more);
    replies.ask_with(member("member_choices", json!({})), only_tester);
    replies.ask(json!({ "kind": "member_choices", "agent": "channel:none" }));
    for more in [
        json!({ "definition": made }),
        json!({ "definition": "none" }),
        json!({ "persona": "tester" }),
        json!({ "persona": "none" }),
    ] {
        replies.ask(member("member_add", more));
    }
    let count = replies.sample.app.core.agents.len();
    for at in count - 2..count {
        let key = replies.sample.app.core.agents[at].key.clone();
        replies
            .app()
            .set_avatar(&Member::Agent(key.clone()), Some(Avatar::Template(at)));
        replies
            .sample
            .names
            .push((key, format!("agent-added-{at}")));
    }
    for (kind, agent) in [
        ("agent_info", 1),
        ("agent_info", 4),
        ("agent_definition", 1),
        ("agent_master", 1),
        ("agent_master", 0),
        ("agent_archive", 2),
        ("agent_archive", 2),
    ] {
        replies.ask(json!({ "kind": kind, "agent": keys[agent] }));
    }
    // 作業を終えると、交代とアーカイブができる
    for agent in &mut replies.app().core.agents {
        agent.busy = false;
        agent.pending_permission = None;
        agent.pending_question = None;
    }
    for (kind, agent) in [
        ("agent_master", 1),
        ("agent_archive", 1),
        ("agent_archive", 2),
        ("agent_archive", 2),
        ("agent_info", 0),
    ] {
        replies.ask(json!({ "kind": kind, "agent": keys[agent] }));
    }
    let archived = member("member_archived", json!({}));
    replies.ask(archived.clone());
    for (kind, at) in [
        ("member_restore", 2),
        ("member_restore", 2),
        ("member_restore", 3),
        ("member_worktree", 4),
        ("member_worktree", 1),
    ] {
        replies.ask(member(kind, json!({ "member": keys[at] })));
    }
    replies.ask(archived);
    replies.ask(json!({ "kind": "def_delete", "definition": made }));
    replies.ask(json!({ "kind": "def_delete", "definition": made }));

    // チャンネル
    let create = |name: &str, folder: &std::path::Path, definition: &str| {
        json!({ "kind": "channel_create", "name": name, "folder": folder,
            "master": definition, "members": [] })
    };
    let form = replies.ask(json!({ "kind": "channel_open", "channel": null }));
    let master = form["definitions"][0]["id"].clone();
    let master = master.as_str().unwrap_or("none").to_owned();
    for message in [
        json!({ "kind": "channel_open", "channel": channel }),
        json!({ "kind": "channel_open", "channel": "none" }),
        create("", &work, &master),
        create("新しい話題", std::path::Path::new("/etc"), &master),
        create("新しい話題", &work, "none"),
        create("新しい話題", &work, &master),
        json!({ "kind": "channel_save", "channel": other, "name": "", "folder": null }),
        json!({ "kind": "channel_save", "channel": other, "name": "変えた名前", "folder": null }),
        json!({ "kind": "channel_save", "channel": "none", "name": "x", "folder": null }),
        json!({ "kind": "channel_hears_all", "channel": other, "on": true }),
        json!({ "kind": "channel_archive", "channel": other }),
        json!({ "kind": "channel_archive", "channel": other }),
        json!({ "kind": "channel_archived" }),
        json!({ "kind": "channel_restore", "channel": other }),
        json!({ "kind": "channel_restore", "channel": other }),
    ] {
        replies.ask(message);
    }

    // チャンネルとエージェントのメモ
    let memo =
        |place: &str, kind: &str, more: Value| with(json!({ "kind": kind, "agent": place }), more);
    let open = |place: &str| memo(place, "memo_open", json!({ "closed": true }));
    for section in ["remaining", "progress", "none"] {
        let more = json!({ "section": section, "title": "請求書の確認" });
        replies.ask(memo(&place, "memo_add", more));
    }
    let card = channel_memo::cards(&replies.sample.app.core.memo, &channel, true).unwrap()[0].id;
    for (kind, more) in [
        (
            "memo_edit",
            json!({ "card": card, "title": "請求書を確認する", "body": "**税率**" }),
        ),
        (
            "memo_edit",
            json!({ "card": card, "title": "", "body": "" }),
        ),
        ("memo_check", json!({ "card": card, "on": true })),
        ("memo_card", json!({ "card": card })),
        ("memo_card", json!({ "card": 999 })),
        ("memo_remove", json!({ "card": card, "on": true })),
        ("memo_open", json!({ "closed": false })),
        ("memo_remove", json!({ "card": card, "on": false })),
        ("memo_context", json!({ "by_size": true })),
    ] {
        replies.ask(memo(&place, kind, more));
    }
    replies.ask(memo(
        &format!("channel:{other}"),
        "memo_card",
        json!({ "card": card }),
    ));
    let shown = replies.ask(open(&keys[1]));
    let list = shown["lists"][0]["id"].clone();
    let step = shown["lists"][0]["cards"][0]["id"].clone();
    replies.app().core.agents[1].history.set(vec![
        crate::runtime::Message::User("短い依頼".to_owned()),
        crate::runtime::Message::User("長い依頼".repeat(200)),
    ]);
    for (kind, more) in [
        ("memo_check", json!({ "card": step, "on": true })),
        ("memo_remove", json!({ "card": step, "on": true })),
        ("memo_remove_list", json!({ "list": list, "on": true })),
        ("memo_open", json!({ "closed": false })),
        ("memo_remove_list", json!({ "list": list, "on": false })),
        ("memo_context", json!({ "by_size": true })),
        ("memo_context", json!({ "by_size": false })),
    ] {
        replies.ask(memo(&keys[1], kind, more));
    }
    replies.ask(open("none"));

    // 自分と残高
    let stamp = |name: &str, data: &str| json!({ "kind": "me_add_stamp", "name": name, "meaning": "よい", "data": data });
    for message in [
        json!({ "kind": "me_rename", "name": "" }),
        json!({ "kind": "me_rename", "name": "a2" }),
        json!({ "kind": "me_rename", "name": "sora" }),
        json!({ "kind": "me_icon", "icon": "template:4" }),
        json!({ "kind": "me_icon", "icon": "image:other.png" }),
        json!({ "kind": "me_picture", "data": "!" }),
        json!({ "kind": "me_picture", "data": picture }),
        json!({ "kind": "me_status", "status": "busy", "until": 4_000_000_000_u64 }),
        json!({ "kind": "me_status", "status": "none", "until": null }),
        json!({ "kind": "me_status", "status": "active", "until": null }),
        stamp("", &picture),
        stamp("いいね", "!"),
        stamp("いいね", &picture),
        stamp("いいね", &picture),
        json!({ "kind": "me_open" }),
        json!({ "kind": "me_remove_stamp", "name": "いいね" }),
        json!({ "kind": "me_remove_stamp", "name": "いいね" }),
        json!({ "kind": "me_remove_stamp", "name": "LGTM" }),
        json!({ "kind": "me_usage" }),
    ] {
        replies.ask(message);
    }

    // 設定
    let set =
        |row: &str, value: Value| json!({ "kind": "settings_set", "row": row, "value": value });
    let host = |host: &str, on: bool| json!({ "kind": "settings_host", "host": host, "on": on });
    let model = |judge: bool, connection: Value, model: &str| {
        json!({ "kind": "settings_model", "judge": judge, "connection": connection,
            "model": model, "effort": null })
    };
    let (tool, _, _) = permission::BUILTIN_TOOLS[0];
    let settings = replies.ask(json!({ "kind": "settings_open" }));
    // 画面にあるスイッチと選択を、すべて 1 度ずつ変える
    let mut rows = Vec::new();
    collect_rows(&settings, &mut rows);
    for (row, value) in rows {
        replies.ask(set(&row, value));
    }
    for message in [
        set("context_window", json!(10)),
        set("context_window", json!(200_000)),
        set("context_window", Value::Null),
        set(&format!("always_allow:{tool}"), json!(true)),
        set("always_allow:rm", json!(true)),
        set("api_key", json!("x")),
        set("notifications", json!("x")),
        host("myapp.test", true),
        host("だめ な字", true),
        host("localhost", true),
        host("myapp.test", false),
        model(false, json!(connection), "none"),
        model(false, json!("none"), "example-model"),
        model(false, Value::Null, "example-model"),
        model(false, json!(connection), "example-model"),
        model(true, json!(connection), "example-model"),
        model(true, Value::Null, ""),
        json!({ "kind": "settings_open" }),
        json!({ "kind": "settings_plugins" }),
    ] {
        replies.ask(message);
    }

    // コードとファイル
    let code = |kind: &str, more: Value| with(json!({ "kind": kind, "agent": keys[1] }), more);
    let comment = |path: &str, end: usize| {
        code(
            "code_comment",
            json!({ "path": path, "start": 1, "end": end, "text": "短く" }),
        )
    };
    let uncomment = |row: usize, place: &str| {
        code(
            "code_uncomment",
            json!({ "row": row, "place": place, "text": "名前を変えて" }),
        )
    };
    for message in [
        comment("README.md", 2),
        comment("README.md", 99),
        comment("../other", 1),
        uncomment(0, "src/sample.rs:9"),
        uncomment(0, "src/sample.rs:2-3"),
        code("code_walk", json!({})),
        code("code_walk_go", json!({ "step": 0 })),
        code("code_walk_go", json!({ "step": 9 })),
        code("code_walk_ask", json!({ "text": "ここは何ですか" })),
        code("code_walk_close", json!({})),
        code("code_diagram", json!({ "source": "graph TD; a-->b" })),
        json!({ "kind": "import_list", "query": "" }),
        json!({ "kind": "import_take", "conversation": "none", "channel": channel }),
        json!({ "kind": "import_wait" }),
        json!({ "kind": "import_open", "connection": "none" }),
    ] {
        replies.ask(message);
    }
    let app = &replies.sample.app;
    let core = &app.core;
    let after = json!({
        "channels": numbered(core.channels.iter().map(|channel| json!({
            "name": channel.name, "archived": channel.archived, "workspace": channel.workspace,
            "members": channel.members.len(), "master": channel.master,
        }))),
        "agents": numbered(core.agents.iter().map(|agent| json!({
            "name": agent.name, "archived": agent.archived, "prompt": agent.persona_prompt,
            "connection": agent.connection, "icon": format!("{:?}", agent.icon),
        }))),
        "templates": numbered(core.templates.iter().map(|template| json!([template.name, template.persona_prompt, template.icon, template.connection_id,
            template.model, template.context_size]))),
        "comments": core.review_comments.values().flatten()
            .map(|comment| comment.text.clone()).collect::<Vec<_>>(),
        "user": core.user_name(),
        "inputs": [app.context_window_input, format!("{:?}", app.judge_connection_pending)],
    });
    replies.check("replies_manage", &after);
}

/// 設定の画面の行のうち、スイッチは逆に、選択は最後の物に変える値を集める。
fn collect_rows(value: &Value, rows: &mut Vec<(String, Value)>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect_rows(item, rows)),
        Value::Object(fields) => {
            let id = fields.get("id").and_then(Value::as_str);
            let options = fields.get("options").and_then(Value::as_array);
            let last = options.and_then(|options| options.last());
            if let Some(id) = id.filter(|_| fields.contains_key("type")) {
                if id == "language" {
                    // 既定の「システム」は Mac ごとに違う。
                    rows.extend([(id.to_owned(), json!("en")), (id.to_owned(), json!("ja"))]);
                } else if let Some(on) = fields.get("on").and_then(Value::as_bool) {
                    rows.push((id.to_owned(), json!(!on)));
                } else if let Some(last) = last {
                    rows.push((id.to_owned(), last["id"].clone()));
                }
            }
            fields.values().for_each(|field| collect_rows(field, rows));
        }
        _ => {}
    }
}

/// スマホからの伝文の種類（`remote_app.rs` の読み取りに並ぶ物）。
fn known_kinds() -> std::collections::BTreeSet<String> {
    let source = include_str!("remote_app.rs");
    let head_of = |name: &str| {
        let line = format!("const {name}: &str = \"");
        let (_, rest) = source.split_once(&line).unwrap();
        rest.split_once('"').unwrap().0.to_owned()
    };
    let start = Regex::new(r"strip_prefix\((\w+_CALL)\)").unwrap();
    let kind = Regex::new(r#"^( +)"([a-z_]+)"(?: if .*)? =>"#).unwrap();
    let mut kinds = std::collections::BTreeSet::new();
    // 今読んでいる並びの頭と、種類が並ぶ字下げ（より深い所は、ほかの欄の値）。
    let mut head: Option<(String, Option<usize>)> = None;
    for line in source.lines() {
        if line.starts_with("pub(crate) fn parse_queue_request") {
            head = Some((String::new(), None));
        } else if let Some(found) = start.captures(line) {
            head = Some((head_of(&found[1]), None));
        } else if line == "}" {
            head = None;
        } else if let (Some((head, depth)), Some(found)) = (&mut head, kind.captures(line))
            && *depth.get_or_insert(found[1].len()) == found[1].len()
        {
            kinds.insert(format!("{head}{}", &found[2]));
        }
    }
    kinds.insert(ra::SEND_CALL.to_owned());
    kinds
}

#[test]
fn 返事の見本には_スマホからの伝文がすべてある() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/phone_samples");
    let mut asked = std::collections::BTreeSet::new();
    for name in ["replies_requests", "replies_talk", "replies_manage"] {
        let text = std::fs::read_to_string(folder.join(format!("{name}.json"))).unwrap();
        let made: Value = serde_json::from_str(&text).unwrap();
        let asks = made["asks"].as_object().unwrap().values();
        asked.extend(asks.filter_map(|made| made["ask"]["kind"].as_str().map(str::to_owned)));
    }
    let known = known_kinds();
    assert!(known.len() > 90, "{known:?}");
    assert_eq!(known, asked);
}

/// コアが行う操作（過ぎた時刻の通知の予約）と、画面側が行う操作（設定）を交互に届け、返事の言葉で順番を確かめる。
#[test]
fn コアと画面側の操作が混ざっても_届いた順に_1_件ずつ終える() {
    let mut sample = sample();
    let channel = format!("channel:{}", sample.app.core.channels[0].id);
    let post = id(&sample, "post-0");
    let link = sample.app.core.remote_app.link();
    let mut answers = Vec::new();
    for language in ["en", "ja", "en"] {
        let set = json!({ "kind": "settings_set", "row": "language", "value": language });
        let (sender, answer) = oneshot::channel();
        let to = ra::Answer::to(sender);
        link.commands
            .send(ra::parse_screen_command(&set, to).unwrap())
            .unwrap();
        answers.push((language, "settings", answer));
        let remind = json!({ "kind": "post_remind", "agent": channel, "post": post, "at": 1 });
        let (sender, answer) = oneshot::channel();
        let mut request = ra::parse_post_request(&remind).unwrap();
        request.answer = ra::Answer::to(sender);
        link.commands.send(Command::Post(request)).unwrap();
        answers.push((language, "post", answer));
    }
    // 描かずに進める（ウィンドウが隠れている間と同じ）。
    let ctx = sample.app.ctx.clone();
    sample.app.advance(&ctx);
    for (language, kind, mut answer) in answers {
        let reply = answer.try_recv().unwrap();
        if kind == "settings" {
            assert_eq!(reply["state"], "done");
        } else {
            let reason = reply["reason"].as_str().unwrap();
            let japanese = reason.contains("過去");
            assert_eq!(japanese, language == "ja", "{reason}");
        }
    }
    assert_eq!(sample.app.core.settings.language, "en");
}

/// 設定と接続の操作に失敗したときの返事にも、鍵、接続先、設定フォルダのパスを出さない。
#[cfg(unix)]
#[test]
fn 設定と接続の操作に失敗しても_鍵と接続先と設定フォルダを返さない() {
    use std::os::unix::fs::PermissionsExt;
    let mut sample = sample_for_replies();
    settle_plugins(&mut sample.app);
    let work = std::fs::canonicalize(sample.dir.path()).unwrap();
    let hidden = work.join(SECRET);
    let logs = hidden.join("projects/-w");
    std::fs::create_dir_all(&logs).unwrap();
    // 読めない会話ログと、画像を置けないフォルダ。
    let log = json!({ "type": "user", "cwd": work,
        "message": { "role": "user", "content": "前の会話の依頼" } });
    let log_file = logs.join("abc.jsonl");
    std::fs::write(&log_file, log.to_string()).unwrap();
    let blocked = hidden.join("blocked");
    std::fs::write(&blocked, "").unwrap();
    let app = &mut sample.app;
    app.core.avatars_dir = Some(blocked.join("avatars"));
    app.core.stamps_dir = Some(blocked.join("stamps"));
    let first = app.core.settings.connections[0].clone();
    app.core.settings.connections.push(ConnectionProfile {
        id: "claude".to_owned(),
        name: "Claude".to_owned(),
        kind: ProviderKind::Claude,
        base_url: String::new(),
        claude_dir: hidden.to_string_lossy().into_owned(),
        ..first
    });
    let connection = app.core.settings.connections[0].id.clone();
    let failed = format!("https://{SECRET}.invalid/v1: 401 (sk-{SECRET})");
    for id in [&connection, "claude"] {
        app.core
            .models_by_connection
            .insert(id.to_owned(), Err(failed.clone()));
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(8, 8)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let picture = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    };
    let agent = app.core.agents[1].key.clone();
    let channel = app.core.channels[0].id.clone();
    let place = format!("channel:{channel}");
    let save = |id: &str, more: Value| {
        with(
            json!({ "kind": "def_save", "definition": id, "version": null, "name": "tester",
                "icon": null, "prompt": "", "connection": connection, "model": "none",
                "effort": null, "context_size": null }),
            more,
        )
    };
    let model = |judge: bool, connection: &str| {
        json!({ "kind": "settings_model", "judge": judge, "connection": connection,
            "model": null, "effort": null })
    };
    let mut asked = vec![
        json!({ "kind": "settings_open" }),
        model(false, &connection),
        model(true, "claude"),
        json!({ "kind": "settings_host", "host": "だめ な字", "on": true }),
        json!({ "kind": "def_open", "definition": null }),
        json!({ "kind": "def_open", "definition": agent, "of": "agent" }),
        json!({ "kind": "def_models", "connection": connection, "reload": false }),
        json!({ "kind": "def_models", "connection": "claude", "reload": false }),
        save("t-new", json!({})),
        save(&agent, json!({ "of": "agent" })),
        json!({ "kind": "def_picture", "data": picture }),
        json!({ "kind": "me_picture", "data": picture }),
        json!({ "kind": "me_add_stamp", "name": "急ぎ", "meaning": "", "data": picture }),
        json!({ "kind": "me_open" }),
        json!({ "kind": "me_usage" }),
        json!({ "kind": "agent_info", "agent": agent }),
        json!({ "kind": "member_choices", "agent": place }),
        json!({ "kind": "channel_open", "channel": null }),
        json!({ "kind": "import_open", "connection": "claude" }),
    ];
    let mut replies = String::new();
    let mut add = |app: &mut TanacodeApp, message: &Value| {
        let reply = deliver(app, message);
        assert!(!reply.to_string().contains(SECRET), "{message}: {reply}");
        replies += &format!("{reply}\n");
        reply
    };
    let states: Vec<Value> = asked
        .drain(..)
        .map(|message| add(app, &message)["state"].clone())
        .collect();
    // どれも、確かめたい所（失敗）まで進んでいる。
    let count = |state: &str| states.iter().filter(|found| *found == state).count();
    assert_eq!((count("refused"), count("failed")), (8, 2), "{states:?}");
    // 会話の取り込み。一覧を出した後に、会話ログを読めなくする。
    let mut now = 1000.0;
    let list = json!({ "kind": "import_list", "query": "" });
    crate::test_wait::until("会話の一覧", || {
        now += 0.01;
        app.handle_events(now);
        add(app, &list)["state"] == "ready"
    });
    std::fs::set_permissions(&log_file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let take = json!({ "kind": "import_take", "conversation": "abc", "channel": channel });
    assert_eq!(add(app, &take)["state"], "loading");
    let wait = json!({ "kind": "import_wait" });
    let mut last = Value::Null;
    crate::test_wait::until("取り込みの失敗", || {
        now += 0.01;
        app.handle_events(now);
        last = add(app, &wait);
        last["state"] != "loading"
    });
    assert_eq!(last["state"], "refused");
    assert!(!replies.contains("sk-"));

    // プラグインの失敗。CLI の出力とパスは返さない。
    let path = format!("/Users/{SECRET}/.claude/settings.json");
    let failures = [
        Failure::UnreadableList(Some(path.clone())),
        Failure::NotStarted(path.clone()),
        Failure::NoResult(Some(path.clone())),
        Failure::TimedOut(120),
    ];
    let listing = json!([{ "id": "sample@example", "scope": "user",
        "errors": [format!("見つかりません: {path}")], "notes": [path.clone()] }]);
    let listing = crate::plugin_cli::parse_listing(&listing.to_string()).unwrap();
    for failure in failures {
        let mut folders = app.core.plugins.folders.values_mut();
        folders.next().unwrap().listing = Some(Err(CliError::Failed(failure)));
        folders.next().unwrap().listing = Some(Ok(listing.clone()));
        let reply = deliver(app, &json!({ "kind": "settings_open" })).to_string();
        assert!(reply.contains("sample@example"), "{reply}");
        assert!(reply.contains("Mac の設定の「プラグイン」"), "{reply}");
        assert!(!reply.contains(SECRET), "{reply}");
    }
    // インストールの失敗は会話に残る。Mac の会話には理由を残し、スマホには送らない。
    let key = sample.app.core.agents[1].key.clone();
    let target = sample.app.core.plugin_target(1).unwrap();
    let action = Action {
        plugin: "sample@example".to_owned(),
        accept: None,
    };
    let failure = Err(CliError::Failed(Failure::NoResult(Some(path.clone()))));
    sample
        .app
        .on_core(|core| core.finish_plugin_action(target, action, failure, false));
    assert!(matches!(
        sample.app.core.agents[1].items.last(),
        Some(ChatItem::Notice { text, kind: NoticeKind::LocalDetail }) if text.contains(&path)
    ));
    sample.open(std::slice::from_ref(&key));
    sample.app.handle_events(now + 1.0);
    let shown = sample.published().conversations[&key].full();
    assert!(shown.contains("sample@example"), "{shown}");
    assert!(!shown.contains(&path), "{shown}");

    // 読み込めない言語サーバーの設定を置いて再読み込みする。Mac の会話にはパスが残る。
    let plugins = hidden.join("plugins");
    let broken = plugins.join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    // 起動するコマンドの無い言語サーバー。
    std::fs::write(broken.join(".lsp.json"), r#"{ "x": {} }"#).unwrap();
    let installed = json!({ "plugins": { "broken@example":
        [{ "scope": "user", "installPath": broken }] } });
    std::fs::write(
        plugins.join("installed_plugins.json"),
        installed.to_string(),
    )
    .unwrap();
    let workspace = sample.app.core.agents[1].workspace.clone().unwrap();
    std::fs::create_dir_all(workspace.join(".claude")).unwrap();
    let enabled = json!({ "enabledPlugins": { "broken@example": true } });
    std::fs::write(workspace.join(".claude/settings.json"), enabled.to_string()).unwrap();
    crate::skills::TEST_PLUGINS.set(Some(plugins.clone()));
    sample.app.on_core(|core| core.reload_plugins(1));
    crate::skills::TEST_PLUGINS.set(None);
    let skipped = broken.join(".lsp.json").display().to_string();
    assert!(matches!(
        sample.app.core.agents[1].items.last(),
        Some(ChatItem::Notice { text, kind: NoticeKind::ReloadSkipped }) if text.contains(&skipped)
    ));
    // 会話の表示と書き出しの、どちらにもパスを出さない。
    sample.app.handle_events(now + 2.0);
    let shown = sample.published().conversations[&key].full();
    let export = json!({ "kind": "talk_export", "agent": key, "tool_output": true,
        "diffs": true, "tilde": false });
    let html = deliver(&mut sample.app, &export).to_string();
    let heading = sample.app.core.l.t("plugins_reload_skipped");
    for text in [shown, html] {
        assert!(text.contains("sample@example"), "{text}");
        assert!(text.contains(&heading), "{text}");
        assert!(!text.contains(&path) && !text.contains(SECRET), "{text}");
    }
}
