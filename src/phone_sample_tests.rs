//! スマホに公開する内容の見本（`tests/phone_samples/`）。
//!
//! 公開の処理をコアへ移しても内容が変わらないことを、移す前のコードで作った見本と比べて確かめます。内容を変えるときだけ、
//! `PHONE_SAMPLES=write cargo test 公開する内容は` で作り直し、差分を PR に書きます。
//! 中身はすべて架空のものです。起動や実行のたびに変わる値（ID、確認の印、今の時刻、作業フォルダ）は、決まった文字に置き換えます。

use super::*;
use crate::remote_app::{Command, Conversation, Snapshot};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

/// 投稿の時刻の基準（2020 年）。今の時刻と見分けられるよう、古い時刻にします。
const BASE: u64 = 1_600_000_000;
/// スマホで開く検索。
const SEARCH: &str = "search:直し";
/// スマホに出してはいけない値の目印。
const SECRET: &str = "himitsu";

/// 見本の画面と、値を置き換える前後の組。
struct Sample {
    app: TanacodeApp,
    names: Vec<(String, String)>,
    dir: tempfile::TempDir,
}

fn permission_card(agent: &str, answered: Option<crate::card::CardAnswer>) -> crate::card::Card {
    crate::card::Card {
        to_master: false,
        agent: agent.to_owned(),
        label: "Claude Code · example-model".to_owned(),
        origin: None,
        kind: crate::card::CardKind::Permission {
            description: Some("サンプルをビルドします".to_owned()),
            detail: PermissionDetail::Command {
                command: "make sample".to_owned(),
                timeout_secs: 60,
                background: false,
            },
            skill_call: None,
        },
        answered,
    }
}

fn questions() -> Vec<question::Question> {
    question::parse(&json!({ "questions": [{
        "question": "どちらで進めますか？",
        "header": "進め方",
        "options": [
            { "label": "速さ", "description": "すぐに作る" },
            { "label": "丁寧さ", "description": "確認を増やす" },
        ],
    }] }))
    .unwrap()
}

/// 会話、確認、投稿、一覧に出る物を一通り持つ画面。
fn sample() -> Sample {
    let (mut app, [first, second], dir) = thread_work_tests::app();
    app.core.settings.connections[0].base_url = format!("https://{SECRET}.invalid/v1");
    app.core.settings.connections[0].claude_dir = format!("/{SECRET}/claude");
    let outside = dir.path().join("other");
    std::fs::create_dir(&outside).unwrap();
    let other = app
        .create_channel_with(&ChannelDraft {
            name: "別の話題".to_owned(),
            workspace: Some(outside.clone()),
            ..ChannelDraft::default()
        })
        .unwrap();
    let elsewhere = (0..app.core.agents.len())
        .find(|&at| app.core.agents[at].channel == app.core.channels[other].id)
        .unwrap();
    app.invite_new_agent(0, None, Some("old".to_owned()));
    let old = app.core.agents.len() - 1;
    app.archive_agent(old);
    // 作業フォルダがチャンネルと違うメンバーと、毎回同じアイコン。
    let own = dir.path().join("own");
    std::fs::create_dir(&own).unwrap();
    app.core.agents[2].workspace = Some(own);
    app.update_public();
    for at in 0..app.core.agents.len() {
        let member = Member::Agent(app.core.agents[at].key.clone());
        app.set_avatar(&member, Some(Avatar::Template(at)));
    }
    app.set_avatar(&Member::User, Some(Avatar::Template(9)));
    talk(&mut app, 1);
    talk_extras(&mut app, 1, dir.path());
    waits(&mut app);
    let mut names = posts(&mut app, other, elsewhere, [&first, &second]);
    // 検索は DB を読む。
    app.core.db = Some(Db::open(&dir.path().join("sample.db")).unwrap());
    for index in 0..app.core.channels.len() {
        app.save_channel(index);
    }
    for (at, channel) in app.core.channels.iter().enumerate() {
        names.push((channel.id.clone(), format!("channel-{at}")));
    }
    for (at, agent) in app.core.agents.iter().enumerate() {
        names.push((agent.key.clone(), format!("agent-{at}")));
    }
    let root = std::fs::canonicalize(dir.path()).unwrap();
    names.push((root.display().to_string(), "/work".to_owned()));
    names.push((dir.path().display().to_string(), "/work".to_owned()));
    Sample { app, names, dir }
}

/// 会話の行を種類ごとに 1 つずつ置く。
fn talk(app: &mut TanacodeApp, index: usize) {
    let agent = &mut app.core.agents[index];
    agent.title = Some("サンプルを直して".to_owned());
    agent.items.extend([
        ChatItem::User("サンプルを直して".to_owned()),
        ChatItem::Thinking("どこを直すか考えます".to_owned()),
        ChatItem::Mention {
            header: "#general で @hana から".to_owned(),
            text: "急ぎです".to_owned(),
            post: None,
        },
        ChatItem::Assistant {
            label: "Claude Code · example-model".to_owned(),
            text: "**直します。**\n\n- `src/sample.rs`".to_owned(),
        },
        ChatItem::Notice {
            text: "接続が切れました".to_owned(),
            kind: NoticeKind::Error,
        },
        ChatItem::AttachedFiles(vec!["1234-表.csv".to_owned()]),
    ]);
    let events = [
        UiEvent::ToolStarted {
            id: "tool-1".to_owned(),
            name: "read_workspace_file".to_owned(),
            kind: ToolKind::Read,
            summary: "README.md".to_owned(),
            file: Some("README.md".to_owned()),
            arguments: Default::default(),
        },
        UiEvent::ToolFinished {
            id: "tool-1".to_owned(),
            output: "# サンプル\n".to_owned(),
            is_error: false,
            patch: None,
        },
        UiEvent::ToolStarted {
            id: "tool-2".to_owned(),
            name: "run_command".to_owned(),
            kind: ToolKind::Execute,
            summary: "make sample".to_owned(),
            file: None,
            arguments: Default::default(),
        },
        UiEvent::ToolFinished {
            id: "tool-2".to_owned(),
            output: "失敗しました".to_owned(),
            is_error: true,
            patch: None,
        },
        UiEvent::Delta("続けます。".to_owned()),
    ];
    for event in events {
        agent.tx.send(event).unwrap();
    }
    agent.busy = true;
    app.handle_events(0.0);
}

/// 会話の頭に足す物（レビューのコメント、プラグインの勧めと確認、やること、ウォークスルー、予約）。
fn talk_extras(app: &mut TanacodeApp, index: usize, dir: &std::path::Path) {
    let key = app.core.agents[index].key.clone();
    app.core.review_comments.insert(
        key.clone(),
        vec![crate::review::ReviewComment {
            path: "src/sample.rs".to_owned(),
            start: 2,
            end: 3,
            quote: "let a = 1;".to_owned(),
            text: "名前を変えて".to_owned(),
        }],
    );
    let target = app.core.plugin_target(index).unwrap();
    let view = &mut app.core.agents[index];
    view.lsp_recommendation.offer = Some((
        crate::plugin_cli::LspOffer {
            id: "sample-lsp@example".to_owned(),
            marketplace: "example".to_owned(),
            description: Some("サンプルの言語サーバー".to_owned()),
            extensions: vec![".py".to_owned()],
            commands: vec!["sample-langserver".to_owned()],
        },
        dir.join("src/sample.py"),
    ));
    view.plugin_commands.push(crate::core::PendingCommand {
        target,
        action: crate::plugin_cli::Action {
            plugin: "sample-tools@example".to_owned(),
            accept: None,
        },
        shown: crate::plugin_cli::ShownCommand {
            sha256: "sample-sha".to_owned(),
            details: vec![("command".to_owned(), "./install.sh".to_owned())],
        },
    });
    let cards = json!({ "list": "やること", "kind": "todo", "description": "",
        "cards": [{ "title": "読む" }, { "title": "直す" }] });
    let added = crate::memo::call(&app.core.memo, &key, "memo_add", &cards);
    assert!(!added.is_error, "{}", added.content);
    let step = crate::walkthrough::Step {
        path: "src/sample.rs".to_owned(),
        start: 1,
        end: 2,
        title: "入口".to_owned(),
        body: "ここから読みます".to_owned(),
        view: crate::walkthrough::View::File,
    };
    let walk = crate::walkthrough::Walkthrough {
        title: "サンプルの案内".to_owned(),
        steps: vec![step],
        open: true,
        current: 0,
        aside: None,
        visited: vec![0],
        moved_by: crate::walkthrough::Mover::Agent,
        seq: 1,
        shown: None,
    };
    app.core.walkthroughs.set(&key, walk);
    app.core
        .scheduled
        .add(
            &key,
            "あとで見る",
            4_000_000_000,
            crate::scheduled::By::Agent,
            BASE,
        )
        .unwrap();
}

/// 実行の許可（@b）、質問（マスター）、MCP サーバーの質問（別のチャンネル）を待たせる。
fn waits(app: &mut TanacodeApp) {
    let (answer, waiting) = oneshot::channel();
    // 受け手が無くなると確認が消えるので、残しておく。
    std::mem::forget(waiting);
    let request = crate::permission::PermissionRequest {
        route: crate::delegation::Route::AskMaster(crate::delegation::Risk::OutsideWorktree),
        agent: "Claude Code".to_owned(),
        description: Some("サンプルを消します".to_owned()),
        detail: PermissionDetail::Command {
            command: "rm sample.txt".to_owned(),
            timeout_secs: 60,
            background: false,
        },
        answer,
        master_note: None,
        late: None,
        skill_call: None,
    };
    app.core.agents[2].busy = true;
    app.core.agents[2]
        .tx
        .send(UiEvent::Permission(request))
        .unwrap();
    let (answer, waiting) = oneshot::channel();
    // 受け手が無くなると確認が消えるので、残しておく。
    std::mem::forget(waiting);
    app.core.agents[0].busy = true;
    app.core.agents[0]
        .tx
        .send(UiEvent::Question(question::QuestionRequest {
            master_note: None,
            agent: "Claude Code".to_owned(),
            questions: questions(),
            answer,
        }))
        .unwrap();
    let (message, mode) = elicitation::parse(&json!({
        "message": "地域を選んでください",
        "requestedSchema": { "type": "object", "required": ["region"], "properties": {
            "region": { "type": "string", "enum": ["東", "西"] },
        } },
    }));
    let (answer, waiting) = oneshot::channel();
    std::mem::forget(waiting);
    app.core.agents[3]
        .tx
        .send(UiEvent::Elicitation(elicitation::ElicitationRequest {
            server: "sample".to_owned(),
            message,
            mode,
            answer,
        }))
        .unwrap();
    app.handle_events(0.0);
}

/// 投稿とスレッド、カード、スタンプ、後で見る投稿を置く。返すのは投稿の ID と見本での名前。
fn posts(
    app: &mut TanacodeApp,
    other: usize,
    elsewhere: usize,
    [first, second]: [&String; 2],
) -> Vec<(String, String)> {
    let me = app.core.user_name().to_owned();
    let member = |app: &TanacodeApp, at: usize| Member::Agent(app.core.agents[at].key.clone());
    let (a, b, far) = (member(app, 1), member(app, 2), member(app, elsewhere));
    let key = app.core.agents[1].key.clone();
    let channel = &mut app.core.channels[0];
    let mut ids = vec![first.clone(), second.clone()];
    let user = vec![Member::User];
    ids.push(channel.post(
        a.clone(),
        format!("@{me} 直しました。`src/sample.rs` です"),
        Some(first.clone()),
        user.clone(),
    ));
    ids.push(channel.post(
        b.clone(),
        "確認します".to_owned(),
        Some(first.clone()),
        vec![],
    ));
    ids.push(channel.post_card(
        a.clone(),
        "許可してください".to_owned(),
        Some(first.clone()),
        user.clone(),
        permission_card(&key, None),
    ));
    let mut question = permission_card(&key, None);
    question.kind = crate::card::CardKind::Question {
        questions: questions(),
    };
    ids.push(channel.post_card(
        a.clone(),
        "選んでください".to_owned(),
        None,
        user.clone(),
        question,
    ));
    let quoting = channel.post(b.clone(), "これのことです".to_owned(), None, vec![]);
    let gone = channel.post(b.clone(), "消した投稿".to_owned(), None, vec![]);
    ids.extend([quoting.clone(), gone.clone()]);
    app.core.channels[other].post(far, format!("@{me} 別の話題です"), None, user);
    let theirs = app.core.channels[other].posts.last().unwrap().id.clone();
    ids.push(theirs.clone());
    for channel in &mut app.core.channels {
        let mut at = BASE;
        channel.posts.update_each(
            |_| true,
            |post| {
                at += 60;
                post.created_at = at;
                if post.id == quoting {
                    post.quote = Some(channel::PostQuote {
                        post: first.clone(),
                        part: None,
                    });
                    post.edited_at = Some(BASE + 5000);
                }
                if post.id == *second {
                    post.quiet = vec![channel::EndMark {
                        agent: key.clone(),
                        end: channel::WorkEnd::Quiet,
                    }];
                }
                if post.id == gone {
                    post.deleted_at = Some(BASE + 6000);
                }
                true
            },
        );
    }
    app.core.channels[0].react(first, "OK", &Member::User, true);
    app.core.channels[0].react(first, "OK", &a, true);
    let id = app.core.channels[0].id.clone();
    app.core.saved.save(first, &id, BASE + 100);
    app.core
        .saved
        .remind(second, &id, 4_000_000_000, BASE + 200);
    let at = ids.into_iter().enumerate();
    at.map(|(at, id)| (id, format!("post-{at}"))).collect()
}

impl Sample {
    /// スマホを、場所ごとに 1 台ずつつなぐ。
    fn open(&self, places: &[String]) {
        let link = self.app.core.remote_app.link();
        for (at, place) in places.iter().enumerate() {
            link.clients
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            link.viewing.update(at as u64 + 1, |seen| {
                seen.agent = Some(place.clone());
                seen.visible = true;
            });
        }
    }

    /// チャンネル、スレッド、一覧、検索と、全員の会話。
    fn places(&self) -> Vec<String> {
        let core = &self.app.core;
        let first = &self.names[0].0;
        let mut places = vec![
            "view:threads".to_owned(),
            "view:inbox".to_owned(),
            "view:later".to_owned(),
            SEARCH.to_owned(),
            format!("thread:{}:{first}", core.channels[0].id),
        ];
        places.extend(core.channels.iter().map(|at| format!("channel:{}", at.id)));
        places.extend(core.agents.iter().map(|agent| agent.key.clone()));
        places
    }

    fn published(&self) -> Snapshot {
        (**self.app.core.remote_app.link().snapshot.borrow()).clone()
    }

    /// 見本 `name` と比べる。
    fn check(&self, name: &str, value: &Value) {
        self.check_with(name, value, |value| value);
    }

    /// 長い並びの途中を縮めてから、見本 `name` と比べる。
    fn check_short(&self, name: &str, value: &Value) {
        self.check_with(name, value, shorten);
    }

    fn check_with(&self, name: &str, value: &Value, adjust: fn(Value) -> Value) {
        let mut text = value.to_string();
        for (from, to) in &self.names {
            text = text.replace(from, to);
        }
        for (pattern, to) in [
            (r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", "<id>"),
            (r#""version":"[0-9a-f]+""#, r#""version":"<version>""#),
            (r"\b[0-9a-f]{16}\b", "<mark>"),
            (r"\b1[789]\d{8}\b", "\"<now>\""),
            (r"\d{4}/\d{1,2}/\d{1,2} \d{1,2}:\d{2}", "<clock>"),
            (r" · (\d{1,2}/\d{1,2} )?\d{1,2}:\d{2}", " · <clock>"),
        ] {
            text = Regex::new(pattern)
                .unwrap()
                .replace_all(&text, to)
                .into_owned();
        }
        // 絵は、中身が同じかだけを比べる。
        let text = Regex::new(r#"data:image/([a-z+]+);base64,([A-Za-z0-9+/=]+)"#)
            .unwrap()
            .replace_all(&text, |found: &regex::Captures| {
                let sum = Sha256::digest(&found[2]);
                format!(
                    "<{} {:02x}{:02x}{:02x}{:02x}>",
                    &found[1], sum[0], sum[1], sum[2], sum[3]
                )
            })
            .into_owned();
        assert!(!text.contains(SECRET), "{name}");
        // 名前を置き換えた後で並べ直す（ID の並びは毎回変わる）。
        let value = adjust(serde_json::from_str(&text).unwrap());
        let text = serde_json::to_string_pretty(&value).unwrap() + "\n";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/phone_samples")
            .join(format!("{name}.json"));
        if std::env::var("PHONE_SAMPLES").is_ok_and(|mode| mode == "write") {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
            return;
        }
        let kept = std::fs::read_to_string(&path).unwrap();
        for (at, (made, kept)) in text.lines().zip(kept.lines()).enumerate() {
            assert_eq!(made, kept, "{name}.json の {} 行目", at + 1);
        }
        assert_eq!(text, kept, "{name}.json");
    }
}

/// 公開する物のすべて。スマホへ直接は出さない物（作業フォルダなど）も、頼まれたときに読める範囲を決めるので含めます。
fn shown(snapshot: &Snapshot) -> Value {
    let Snapshot {
        list,
        user_icon,
        faces,
        conversations,
        places,
        list_depths,
        resync,
        pending,
        workspaces,
        terminals,
        browsers,
        tools,
        attached_files,
    } = snapshot;
    let read = |text: &str| serde_json::from_str(text).unwrap_or(Value::Null);
    let full = |made: &Conversation| read(&made.full());
    let sorted = |keys: &std::collections::HashSet<String>| {
        let all: serde_json::Map<String, Value> =
            keys.iter().map(|key| (key.clone(), json!(true))).collect();
        Value::Object(all)
    };
    let debug = |(key, value): (&String, String)| (key.clone(), json!(value));
    json!({
        "list": read(list),
        "user_icon": &**user_icon,
        "faces": read(faces),
        "conversations": conversations
            .iter()
            .map(|(key, made)| (key.clone(), full(made)))
            .collect::<serde_json::Map<_, _>>(),
        "places": sorted(places),
        "list_depths": list_depths
            .iter()
            .map(|(key, depth)| (key.clone(), json!(depth)))
            .collect::<serde_json::Map<_, _>>(),
        "resync": resync,
        "pending": sorted(pending),
        "workspaces": workspaces
            .iter()
            .map(|(key, place)| debug((key, format!("{place:?}"))))
            .collect::<serde_json::Map<_, _>>(),
        "terminals": terminals
            .iter()
            .map(|(key, place)| debug((key, format!("{place:?}"))))
            .collect::<serde_json::Map<_, _>>(),
        "browsers": browsers
            .iter()
            .map(|(key, owners)| debug((key, format!("{owners:?}"))))
            .collect::<serde_json::Map<_, _>>(),
        "tools": tools
            .iter()
            .map(|(key, rows)| {
                let rows = rows.iter().map(|(row, tool)| debug((row, format!("{tool:?}"))));
                (key.clone(), Value::Object(rows.collect()))
            })
            .collect::<serde_json::Map<_, _>>(),
        "attached_files": attached_files,
    })
}

#[test]
fn 公開する内容は_mac_で選んでいるエージェントが違っても見本と同じ() {
    for (name, selected) in [("all", 1), ("other_agent", 3)] {
        let mut sample = sample();
        sample.app.select_agent(selected);
        sample.open(&sample.places());
        // 検索は別のスレッドで行うので、届くまで待つ。
        let mut now = 1000.0;
        sample.app.handle_events(now);
        crate::test_wait::until("検索の結果", || {
            now += 1.0;
            sample.app.handle_events(now);
            !sample.published().waits_for(SEARCH)
        });
        sample.check(name, &shown(&sample.published()));
    }
}

#[test]
fn 公開する内容は_スマホが何も開いていなければ一覧だけで_つないでいなければ無い() {
    let mut sample = sample();
    sample.app.handle_events(1000.0);
    assert_eq!(sample.published(), Snapshot::default());
    let link = sample.app.core.remote_app.link();
    link.clients
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    sample.app.handle_events(1010.0);
    let before = sample.published();
    sample.check("nothing_open", &shown(&before));
    // つながりが切れたら、先に作った一覧を外し、その後は出し直さない。
    link.clients.store(0, std::sync::atomic::Ordering::Relaxed);
    sample.app.core.channels[0].name = "変えた名前".to_owned();
    sample.app.handle_events(1020.0);
    sample.check("disconnected", &shown(&sample.published()));
}

#[test]
fn 公開する内容は_設定の画面も見本と同じ() {
    let mut sample = sample();
    settle_plugins(&mut sample.app);
    let folder = std::fs::canonicalize(sample.dir.path()).unwrap();
    let mut check = crate::core::FolderCheck::default();
    check.listing = Some(Ok(crate::plugin_cli::parse_listing(
        &json!([{ "id": "sample@example", "version": "1.0.0", "scope": "user", "enabled": true,
            "errors": ["見つかりません: sample"] }])
        .to_string(),
    )
    .unwrap()));
    sample.app.core.plugins.folders.insert(folder, check);
    let mut all = serde_json::Map::new();
    for kind in ["settings_open", "me_open"] {
        all.insert(
            kind.to_owned(),
            ask(&mut sample.app, json!({ "kind": kind })),
        );
    }
    sample.check("settings", &Value::Object(all));
}

/// スマホの画面からの依頼を行い、返事を返す。
fn ask(app: &mut TanacodeApp, message: Value) -> Value {
    let (sender, mut answer) = oneshot::channel();
    let answer_to = crate::remote_app::Answer::to(sender);
    let command: Command = crate::remote_app::parse_screen_command(&message, answer_to).unwrap();
    app.apply_remote_command(command, 1000.0);
    answer.try_recv().unwrap()
}

/// プラグインの一覧とインストールが終わるまで待つ。
fn settle_plugins(app: &mut TanacodeApp) {
    let mut now = 900.0;
    crate::test_wait::until("プラグインの処理の終わり", || {
        now += 0.01;
        app.handle_events(now);
        !app.core.plugins.busy()
    });
}

/// 別のスレッドの結果が届いて `ready` になるまで、返事を聞き直す。最後の返事を返す。
fn wait_for(app: &mut TanacodeApp, message: &Value, ready: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    let mut now = 1000.0;
    crate::test_wait::until("スマホへの返事", || {
        now += 0.01;
        app.handle_events(now);
        last = ask(app, message.clone());
        ready(&last)
    });
    last
}

#[cfg(unix)]
#[test]
fn 公開する内容は_共有の状態が変わった後も見本と同じ() {
    use std::os::unix::fs::PermissionsExt;
    let mut sample = sample();
    let app = &mut sample.app;
    let key = app.core.agents[1].key.clone();
    let mut answers = serde_json::Map::new();
    // レビューのコメントを加え、前からある物を消す。
    std::fs::write(sample.dir.path().join("README.md"), "# サンプル\n").unwrap();
    let comment = json!({ "kind": "code_comment", "agent": key, "path": "README.md", "start": 1,
        "end": 1, "text": "見出しを短く" });
    answers.insert("comment".to_owned(), ask(app, comment));
    let remove = json!({ "kind": "code_uncomment", "agent": key, "row": 0,
        "place": "src/sample.rs:2-3", "text": "名前を変えて" });
    answers.insert("uncomment".to_owned(), ask(app, remove));
    // 翻訳を頼み、届くまで待つ。
    let runner = std::sync::Arc::new(|texts: &[String]| crate::translate::Outcome::Done {
        texts: texts.iter().map(|_| "訳した文".to_owned()).collect(),
    });
    app.core.translations =
        crate::shared::Shared::new(crate::translate::Translations::with_runner(Some(runner)));
    app.core.agents[1].items.push(ChatItem::Assistant {
        label: String::new(),
        text: "This sample reply is written in English.".to_owned(),
    });
    let link = app.core.remote_app.link();
    link.clients
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    link.viewing
        .update(1, |seen| seen.agent = Some(key.clone()));
    app.handle_events(1000.0);
    let made = link.snapshot.borrow().conversations[&key].full();
    let made: Value = serde_json::from_str(&made).unwrap();
    let row = made["items"].as_array().unwrap().last().unwrap()["row"].clone();
    let translate = json!({ "kind": "talk_translate", "agent": key, "row": row, "retry": false });
    answers.insert("translating".to_owned(), ask(app, translate.clone()));
    let done = wait_for(app, &translate, |answer| answer["state"] != "loading");
    answers.insert("translated".to_owned(), done);
    // プラグインの確認を断り、勧められた物を入れて失敗する。
    let command = json!({ "kind": "talk_plugin_command", "agent": key, "command": "sample-sha", "plugin": "sample-tools@example", "run": false });
    answers.insert("plugin_command".to_owned(), ask(app, command));
    let cli = sample.dir.path().join("claude");
    std::fs::write(&cli, "#!/bin/sh\necho 入れられません >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    app.core.plugins.fixed_cli = Some(cli);
    let install = json!({ "kind": "talk_offer", "agent": key, "offer": "sample-lsp@example", "reply": "install" });
    answers.insert("install".to_owned(), ask(app, install));
    settle_plugins(app);
    // 会話を取り込む。
    let config = sample.dir.path().join(SECRET);
    let first = app.core.settings.connections[0].clone();
    app.core.settings.connections.push(ConnectionProfile {
        id: "claude".to_owned(),
        name: "Claude".to_owned(),
        kind: ProviderKind::Claude,
        base_url: String::new(),
        claude_dir: config.to_string_lossy().into_owned(),
        ..first
    });
    let logs = config.join("projects/-w");
    std::fs::create_dir_all(&logs).unwrap();
    let work = std::fs::canonicalize(sample.dir.path()).unwrap();
    let log = json!({ "type": "user", "cwd": work,
        "message": { "role": "user", "content": "前の会話の依頼" } });
    std::fs::write(logs.join("abc.jsonl"), log.to_string()).unwrap();
    let open = json!({ "kind": "import_open", "connection": "claude" });
    answers.insert("import_open".to_owned(), ask(app, open));
    let list = json!({ "kind": "import_list", "query": "" });
    let found = wait_for(app, &list, |answer| answer["state"] != "loading");
    answers.insert("import_list".to_owned(), found);
    let channel = app.core.channels[0].id.clone();
    let take = json!({ "kind": "import_take", "conversation": "abc", "channel": channel });
    answers.insert("import_take".to_owned(), ask(app, take));
    let wait = json!({ "kind": "import_wait" });
    let done = wait_for(app, &wait, |answer| answer["state"] != "loading");
    answers.insert("import_wait".to_owned(), done);
    let made = app.core.agents.last().unwrap().key.clone();
    app.set_avatar(&Member::Agent(made.clone()), Some(Avatar::Template(5)));
    sample
        .names
        .push((made.clone(), "agent-imported".to_owned()));
    sample
        .app
        .core
        .remote_app
        .link()
        .viewing
        .update(2, |seen| seen.agent = Some(made));
    sample.app.handle_events(1100.0);
    sample.check(
        "changed",
        &json!({ "answers": answers, "shown": shown(&sample.published()) }),
    );
}

/// 長い並びは両端の 2 つずつ、長い文は始めだけにし、残りは数と中身のハッシュにする（見本を読める長さにするため）。
fn shorten(value: Value) -> Value {
    let left_out = |count: usize, content: &str| {
        let sum = Sha256::digest(content);
        format!(
            "<ほか {count} {:02x}{:02x}{:02x}{:02x}>",
            sum[0], sum[1], sum[2], sum[3]
        )
    };
    match value {
        Value::Array(items) if items.len() > 12 => {
            let middle = &items[2..items.len() - 2];
            let note = left_out(middle.len(), &Value::Array(middle.to_vec()).to_string());
            let mut short: Vec<Value> = items[..2].iter().cloned().map(shorten).collect();
            short.push(json!(note));
            short.extend(items[items.len() - 2..].iter().cloned().map(shorten));
            Value::Array(short)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(shorten).collect()),
        Value::Object(fields) => {
            let fields = fields.into_iter();
            Value::Object(fields.map(|(key, value)| (key, shorten(value))).collect())
        }
        Value::String(text) if text.chars().count() > 1_000 => {
            let head: String = text.chars().take(20).collect();
            json!(head + &left_out(text.chars().count() - 20, &text))
        }
        value => value,
    }
}

/// 会話を読めない、件数が上限を超える、添付があるなど、`sample` に無い場面を加える。
fn sample_more() -> Sample {
    let mut sample = sample();
    let app = &mut sample.app;
    let stored = sample.dir.path().join("stored");
    std::fs::create_dir(&stored).unwrap();
    app.core.post_images_dir = Some(stored.clone());
    let files = [
        ("shot.png", &b"\x89PNG\r\n\x1a\nxx"[..]),
        ("data.csv", b"a,b\n"),
        ("gone.csv", b"-"),
    ]
    .map(|(name, data)| crate::post_file::store_bytes(&stored, name, data).unwrap());
    std::fs::remove_file(stored.join(&files[2])).unwrap();
    for (at, file) in files.iter().enumerate() {
        sample.names.push((file.clone(), format!("stored-{at}")));
    }
    talk_more(app, &files);
    posts_more(app, sample.dir.path(), &files);
    asks_more(app);
    // どのチャンネルにも入っていないエージェントと、アーカイブしたチャンネル（中身は出さない）。
    let alone = app
        .core
        .add_agent(Some(sample.dir.path().to_owned()), "no-channel");
    app.core.agents[alone].key = store::new_id();
    app.update_public();
    let member = Member::Agent(app.core.agents[alone].key.clone());
    app.set_avatar(&member, Some(Avatar::Template(6)));
    sample
        .names
        .push((app.core.agents[alone].key.clone(), "agent-alone".to_owned()));
    let closed = app
        .create_channel_with(&ChannelDraft {
            name: "閉じた話題".to_owned(),
            workspace: Some(sample.dir.path().join("other")),
            ..ChannelDraft::default()
        })
        .unwrap();
    app.core.channels[closed].post(Member::User, format!("{SECRET} の話"), None, vec![]);
    let id = app.core.channels[closed].id.clone();
    let master = app.core.channels[closed].master.clone();
    app.archive_channel(closed);
    sample.names.push((id, "channel-closed".to_owned()));
    sample.names.push((master, "agent-closed".to_owned()));
    // 読めなかった会話。ほかの準備で読み直さないよう、最後に置く。
    let key = app.core.agents[0].key.clone();
    app.core.agents[0].held = store::Held::Header;
    app.core
        .failed_reads
        .insert(key, "データベースを読めません".to_owned());
    sample
}

/// @a の会話に、上限を超える行、引用、渡したファイル、補足、動いているタスク、順番待ちの依頼を置く。
fn talk_more(app: &mut TanacodeApp, files: &[String]) {
    let agent = &mut app.core.agents[1];
    let old = (0..60).map(|at| ChatItem::User(format!("前の依頼 {at}")));
    agent.items.prepend(old);
    let aside = |name: &str| {
        ChatItem::Aside(crate::aside::Aside::new(
            crate::aside::AsideKind::Warning,
            name,
            "くわしい内容",
        ))
    };
    let quoted = agent.items.len();
    agent.items.extend([
        ChatItem::User("引用される発言".to_owned()),
        ChatItem::User("引用した発言".to_owned()),
        ChatItem::Assistant {
            label: String::new(),
            text: "長い返事。".repeat(1_000),
        },
        aside("警告 1"),
        aside("警告 2"),
        ChatItem::SentFiles(store::SentFiles {
            paths: vec![PathBuf::from("/sample/report.html")],
            caption: Some("結果です".to_owned()),
            refusal: None,
        }),
        ChatItem::SentFiles(store::SentFiles {
            paths: vec![PathBuf::from("/sample/missing.html")],
            caption: None,
            refusal: Some(store::SendRefusal::Missing),
        }),
        ChatItem::User(String::new()),
        ChatItem::AttachedFiles(files.to_vec()),
    ]);
    let id = store::new_id();
    agent.item_marks.entry(quoted).or_default().id = Some(id.clone());
    agent.item_marks.entry(quoted + 1).or_default().quote = Some(id);
    // 引用には発言の時刻が出るので、決まった時刻にする。
    *agent.item_times = vec![BASE; agent.items.len()];
    agent
        .tx
        .send(UiEvent::ToolStarted {
            id: "task-1".to_owned(),
            name: "delegate_task".to_owned(),
            kind: ToolKind::Delegate,
            summary: "下調べ".to_owned(),
            file: None,
            arguments: Default::default(),
        })
        .unwrap();
    app.handle_events(0.0);
    let agent = &mut app.core.agents[1];
    let mut waiting = crate::steer::tests::typed("次の依頼");
    waiting.images = files[..2].to_vec();
    agent.inbox.push_back(waiting);
    agent
        .unsure
        .push(crate::steer::tests::typed("届いたか分からない依頼"));
}

/// 上限を超える投稿とスレッド、添付、答えたカードと以前の記録、後で見る投稿、投稿の予約を置く。
fn posts_more(app: &mut TanacodeApp, dir: &std::path::Path, files: &[String]) {
    use crate::card::{Card, CardAnswer, CardKind, LogEntry, LogKind, LogOutcome};
    let (a, far) = (
        app.core.agents[1].key.clone(),
        app.core.agents[3].key.clone(),
    );
    let answered = |delivered: bool| CardAnswer {
        at: BASE + 7000,
        text: "許可しました".to_owned(),
        answers: Vec::new(),
        declined: false,
        closed: false,
        delivered: Some(delivered),
        reason: None,
        by_master: false,
    };
    let card = |kind: CardKind, answered: Option<CardAnswer>| Card {
        kind,
        ..permission_card(&a, answered)
    };
    let cards = [
        permission_card(&a, Some(answered(true))),
        permission_card(&a, Some(answered(false))),
        card(
            CardKind::MasterLog {
                member: a.clone(),
                entries: vec![LogEntry {
                    at: BASE,
                    kind: LogKind::Command,
                    target: "make sample".to_owned(),
                    outcome: LogOutcome::Allowed,
                    reason: Some("安全です".to_owned()),
                }],
            },
            None,
        ),
        card(
            CardKind::PastPlan {
                plan: "1. 調べる\n2. 直す".to_owned(),
                raw: Value::Null,
            },
            Some(answered(true)),
        ),
    ];
    let author = Member::Agent(a.clone());
    let channel = &mut app.core.channels[0];
    for card in cards {
        channel.post_card(author.clone(), "カードです".to_owned(), None, vec![], card);
    }
    let attached = channel.post(author.clone(), "添付です".to_owned(), None, vec![]);
    let long = channel.post(author, "長い投稿。".repeat(1_000), None, vec![]);
    let far = Member::Agent(far);
    let other = &mut app.core.channels[1];
    let mut roots = Vec::new();
    for at in 0..60 {
        let root = other.post(far.clone(), format!("話題 {at}"), None, vec![]);
        other.post(
            Member::User,
            format!("返信 {at}"),
            Some(root.clone()),
            vec![],
        );
        roots.push(root);
    }
    for at in 0..60 {
        other.post(
            far.clone(),
            format!("続き {at}"),
            Some(roots[0].clone()),
            vec![],
        );
    }
    let linked = dir.join("linked.txt");
    std::fs::write(&linked, "リンク").unwrap();
    for channel in &mut app.core.channels {
        let mut at = BASE + 10_000;
        channel.posts.update_each(
            |_| true,
            |post| {
                if post.created_at > BASE + 10_000 {
                    at += 60;
                    post.created_at = at;
                }
                if post.id == attached {
                    post.images = files.to_vec();
                    post.files = vec![linked.clone(), dir.join("not-found.txt")];
                }
                if post.id == long {
                    post.quiet = vec![channel::EndMark {
                        agent: a.clone(),
                        end: channel::WorkEnd::Failed { at: BASE + 8000 },
                    }];
                }
                true
            },
        );
    }
    let id = app.core.channels[1].id.clone();
    for (at, root) in roots.iter().enumerate() {
        app.core.saved.save(root, &id, BASE + 20_000 + at as u64);
    }
    app.core.saved.done(&roots[1], BASE + 30_000);
    app.core
        .thread_names
        .set(&id, &roots[0], Some("名前を付けた話題".to_owned()), false);
    let soon = 4_000_000_000;
    let scheduled = &app.core.scheduled;
    scheduled
        .add_post(&id, None, "直下の予約", &[], soon, BASE)
        .unwrap();
    scheduled
        .add_post(&id, Some(&roots[0]), "返信の予約", &files[..1], soon, BASE)
        .unwrap();
    app.save_channel(0);
    app.save_channel(1);
}

/// MCP のログインとキー、内蔵ブラウザの操作を、@b に頼ませる。
fn asks_more(app: &mut TanacodeApp) {
    let agent = &mut app.core.agents[2];
    agent.login_cards.push("sample".to_owned());
    agent.secret_cards.push(SecretCard {
        number: 1,
        server: "sample".to_owned(),
        names: vec!["SAMPLE_KEY".to_owned()],
    });
    let key = agent.key.clone();
    let browsers = &app.core.browsers;
    std::mem::forget(browsers.insert_ask_for_test(&key, 7, "確認の番号を入れてください"));
}

#[test]
fn 公開する内容は_読めない会話と上限を超える件数と添付も見本と同じ() {
    let mut sample = sample_more();
    let app = &sample.app;
    let (one, two) = (&app.core.channels[0].id, &app.core.channels[1].id);
    let root = app.core.channels[1].posts[1].parent.clone();
    let root = root.or_else(|| Some(app.core.channels[1].posts[1].id.clone()));
    let mut places: Vec<String> = ["threads", "inbox", "later"]
        .map(|list| format!("view:{list}"))
        .to_vec();
    places.extend([
        format!("channel:{one}"),
        format!("channel:{two}"),
        format!("thread:{two}:{}", root.unwrap()),
        // アーカイブしたチャンネルは、開いていても中身を出さない。
        format!(
            "channel:{}",
            sample
                .names
                .iter()
                .find(|(_, name)| name == "channel-closed")
                .unwrap()
                .0
        ),
    ]);
    places.extend(
        app.core.agents.as_slice()[..3]
            .iter()
            .map(|agent| agent.key.clone()),
    );
    sample.open(&places);
    let mut now = 1000.0;
    crate::test_wait::until("添付の確認", || {
        now += 1.0;
        sample.app.handle_events(now);
        // ファイルの確認の結果は、時刻で進む処理が受け取る。
        sample.app.tick(now);
        !shown(&sample.published())
            .to_string()
            .contains(r#""checking":true"#)
    });
    sample.check_short("more", &shown(&sample.published()));
}

#[path = "phone_reply_tests.rs"]
mod replies;
