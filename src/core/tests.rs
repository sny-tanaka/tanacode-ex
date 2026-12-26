//! 画面（egui の `Context`）を作らずに、コアだけを動かすテスト。

use super::*;
use crate::channel::{self, Member};
use crate::scheduled::{By, State};

fn core(db: Option<Db>) -> Core {
    Core::new(Stored {
        db,
        data_dir: None,
        settings: Settings::default(),
        templates: Vec::new(),
        memo: MemoStore::memory(),
        workflows: WorkflowStore::memory(),
        scheduled: Scheduled::memory(),
        channels: Vec::new(),
        saved: Saved::default(),
        thread_names: ThreadNames::default(),
        post_archive: PostArchive::default(),
        rt: tokio::runtime::Runtime::new().unwrap(),
        l: L10n::load(true),
        agents: Vec::new(),
        archived_agents: HashMap::new(),
        terminals: Default::default(),
        browsers: crate::browser::Browsers::new(None),
        background: Default::default(),
    })
}

fn template(id: &str, name: &str) -> StoredTemplate {
    StoredTemplate {
        id: id.to_owned(),
        name: name.to_owned(),
        persona: None,
        persona_prompt: String::new(),
        icon: None,
        connection_id: None,
        model: None,
        builtins_off: Vec::new(),
        context_size: None,
        effort: None,
        created_at: 0,
        updated_at: 0,
    }
}

/// 待っている再開の、エージェントごとの時刻。
fn resumes(core: &mut Core) -> HashMap<String, u64> {
    core.refresh_schedule_cache();
    core.usage_resume_times()
}

/// `src/` からのパス `path`（ファイルかフォルダ）の、コメントを除いたソース。
fn sources(path: &str) -> Vec<(std::path::PathBuf, String)> {
    let mut left = vec![
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(path),
    ];
    let mut found = Vec::new();
    while let Some(path) = left.pop() {
        if path.is_dir() {
            left.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.is_file() && path.extension().is_some_and(|extension| extension == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text
                .lines()
                .map(|line| line.split("//").next().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n");
            found.push((path, code));
        }
    }
    found
}

/// ソースが `crate::` から直接使うモジュール（`use crate::{a, b::C}` の形も読む）。
fn used_modules(code: &str) -> HashSet<String> {
    let name = |text: &str| -> String {
        text.trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect()
    };
    let mut modules = HashSet::new();
    for (at, marker) in code.match_indices("crate::") {
        let rest = &code[at + marker.len()..];
        let Some(list) = rest.strip_prefix('{') else {
            modules.insert(name(rest));
            continue;
        };
        let mut depth = 0;
        let mut start = 0;
        for (at, c) in list.char_indices() {
            match c {
                '{' => depth += 1,
                ',' | '}' if depth == 0 => {
                    modules.insert(name(&list[start..at]));
                    start = at + 1;
                    if c == '}' {
                        break;
                    }
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
    }
    modules.remove("");
    modules
}

fn uses_screen_library(code: &str) -> bool {
    [concat!("eg", "ui"), concat!("efr", "ame")]
        .iter()
        .any(|name| code.contains(name))
}

#[test]
fn コアと_コアが直接使うモジュールは_画面のライブラリを使わない() {
    let core = sources("core");
    assert!(core.len() >= 5, "{}", core.len());
    let mut modules = HashSet::new();
    for (path, code) in &core {
        assert!(!uses_screen_library(code), "{}", path.display());
        // テストは、依存の一覧に入れない（下の文字列の中の `crate::` も拾うため）。
        if !path.ends_with("tests.rs") {
            modules.extend(used_modules(code));
        }
    }
    modules.remove("core");
    // 接続の種類（`main.rs` の型）は、モジュールではない。
    modules.remove("ProviderKind");
    assert!(modules.contains("db") && modules.contains("image_dirs"));
    for module in modules {
        let mut files = sources(&module);
        files.extend(sources(&format!("{module}.rs")));
        assert!(!files.is_empty(), "{module} のファイルが見つかりません");
        for (path, code) in files {
            assert!(
                !uses_screen_library(&code),
                "コアが使う {module} が画面のライブラリを使っています: {}",
                path.display()
            );
        }
    }
}

#[test]
fn 使うモジュールは_まとめた書き方からも読み取る() {
    let mut found: Vec<String> = used_modules("use crate::{a::{B, C}, d,\n e::F,}; crate::g::h();")
        .into_iter()
        .collect();
    found.sort();
    assert_eq!(found, ["a", "d", "e", "g"]);
}

#[test]
fn 書けなかった操作は_返事と画面への依頼の両方で失敗を伝える() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = core(Some(Db::open(&crate::db::path_in(dir.path())).unwrap()));
    core.run(Command::SaveTemplate(Box::new(template("t", "前"))))
        .unwrap();
    assert_eq!(core.take_effects(), []);
    core.db.as_ref().unwrap().set_read_only_for_test(true);
    let failure = core
        .run(Command::SaveTemplate(Box::new(template("t", "後"))))
        .unwrap_err();
    assert_eq!(failure.key, "save_failed");
    assert_eq!(core.take_effects(), [Effect::Failure(failure)]);
    assert_eq!(core.take_effects(), []);
    // 書けなくても、開いている間は新しい内容を使う。
    assert_eq!(core.templates.len(), 1);
    assert_eq!(core.template("t").unwrap().name, "後");
    let failure = core
        .run(Command::DeleteTemplate { id: "t".to_owned() })
        .unwrap_err();
    assert_eq!(core.take_effects(), [Effect::Failure(failure)]);
    assert!(core.templates.is_empty());
}

#[test]
fn 予約はすぐ送れて_次の見回りを待たない() {
    let mut core = core(None);
    let message = core.scheduled.add("a", "文", 200, By::User, 100).unwrap();
    core.schedule_checked = 100;
    core.run(Command::SendScheduled {
        id: message.id.clone(),
    })
    .unwrap();
    assert_eq!(core.schedule_checked, 0);
    assert_eq!(
        core.scheduled.get(&message.id).unwrap().state,
        State::Sending
    );
}

#[test]
fn 利用枠からの再開は親を先に並べ_取り消した物があるときだけ真を返す() {
    let mut core = core(None);
    let mut channel = Channel::new("general".to_owned(), "master".to_owned());
    channel.members = vec!["master".to_owned(), "member".to_owned()];
    core.channels.push(channel);
    for agent in ["member", "master"] {
        core.add_usage_resume(agent, "続き", 1_000, Origin::default(), 100)
            .unwrap();
    }
    let times = resumes(&mut core);
    assert_eq!(times["master"], 1_000);
    assert_eq!(
        times["member"],
        1_000 + crate::usage_resume::RESUME_STAGGER_SECS
    );
    assert!(core.scheduled_ahead("member", &[By::UsageLimit]));
    assert!(core.cancel_usage_resumes(Some("member")));
    assert!(!core.cancel_usage_resumes(Some("member")));
    assert_eq!(resumes(&mut core).len(), 1);
    assert!(core.cancel_usage_resumes(None));
    assert!(resumes(&mut core).is_empty());
}

#[test]
fn 取り込み中の終わりを過ぎたら_ステータスの変化を_1_度だけ返す() {
    let mut core = core(None);
    core.presence.set(UserStatus::Busy, Some(100));
    assert_eq!(core.status_changed(50), Some(UserStatus::Busy));
    assert_eq!(core.status_changed(60), None);
    assert_eq!(core.status_changed(100), Some(UserStatus::Active));
    assert_eq!(core.status_changed(101), None);
}

/// ファイルの DB を持ち、チャンネルが 1 つあるコア。
fn core_with_channel(dir: &std::path::Path) -> (Core, String) {
    let mut core = core(Some(Db::open(&db::path_in(dir)).unwrap()));
    let channel = Channel::new("general".to_owned(), "master".to_owned());
    let id = channel.id.clone();
    core.channels.push(channel);
    core.save_channel(0);
    assert_eq!(core.take_effects(), []);
    (core, id)
}

fn post(author: Member, text: &str, parent: Option<&str>) -> AddedPost {
    AddedPost {
        author,
        text: text.to_owned(),
        parent: parent.map(str::to_owned),
        mentions: vec![Member::User],
        images: PostImages::New(Vec::new()),
        files: Vec::new(),
        quote: None,
    }
}

/// 別の接続で読んだ、保存済みのチャンネル。
fn stored(dir: &std::path::Path) -> Channel {
    let db = Db::open(&db::path_in(dir)).unwrap();
    db.open_channels().unwrap().remove(0)
}

#[test]
fn 投稿は_加えて保存すると_db_に残り_書けなければ画面に知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_channel(dir.path());
    let agent = Member::Agent("a".to_owned());
    let (root, _) = core.add_post(0, post(agent.clone(), "できました", None));
    // 加えただけでは書かない（配達する文を作ってから、呼ぶ側が書く）。
    assert!(stored(dir.path()).posts.is_empty());
    core.save_channel(0);
    let saved = stored(dir.path());
    assert_eq!(saved.posts.len(), 1);
    assert_eq!(saved.posts[0].id, root);
    assert_eq!(saved.posts[0].text, "できました");
    assert_eq!(saved.posts[0].mentions, [Member::User]);
    assert_eq!(core.take_effects(), []);
    // 書けなければ知らせ、書けるようになったら次の保存でまとめて残る。
    core.db.as_ref().unwrap().set_read_only_for_test(true);
    core.add_post(0, post(agent, "続き", Some(&root)));
    core.save_channel(0);
    assert!(matches!(
        core.take_effects().as_slice(),
        [Effect::Failure(Failure {
            key: "save_failed",
            ..
        })]
    ));
    assert_eq!(stored(dir.path()).posts.len(), 1);
    core.db.as_ref().unwrap().set_read_only_for_test(false);
    core.save_channel(0);
    assert_eq!(stored(dir.path()).posts[1].parent, Some(root));
}

#[test]
fn 既読は_見ている場所を一番下まで出しているときだけ進み_db_に残る() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, id) = core_with_channel(dir.path());
    let agent = Member::Agent("a".to_owned());
    let (root, _) = core.add_post(0, post(agent.clone(), "報告", None));
    let (reply, _) = core.add_post(0, post(agent, "詳細", Some(&root)));
    core.save_channel(0);
    let top = channel::ReadPlace::Top;
    let thread = channel::ReadPlace::Thread(&root);
    let marks =
        |channel: &Channel| [top, thread].map(|place| channel.read.get(place).map(str::to_owned));
    let before = marks(&core.channels[0]);
    let viewed = |thread: Option<&str>| ViewedPlace {
        channel: id.clone(),
        thread: thread.map(str::to_owned),
    };
    // 一番下まで出していても、見ている場所が無ければ進めない。
    core.viewing.bottom.top = Some((id.clone(), true));
    core.viewing.bottom.thread = Some((root.clone(), true));
    core.sync_read_marks(None);
    assert_eq!(marks(&core.channels[0]), before);
    // 途中までしか出していない場所と、ほかの場所の値では進めない。
    core.viewing.bottom.top = Some((id.clone(), false));
    core.viewing.bottom.thread = Some(("other".to_owned(), true));
    core.sync_read_marks(Some(&viewed(Some(&root))));
    assert_eq!(marks(&core.channels[0]), before);
    // チャンネル直下だけを見ていれば、直下だけを進める。
    core.viewing.bottom.top = Some((id.clone(), true));
    core.viewing.bottom.thread = Some((root.clone(), true));
    core.sync_read_marks(Some(&viewed(None)));
    assert_eq!(
        marks(&core.channels[0]),
        [Some(root.clone()), before[1].clone()]
    );
    // スレッドも開いていれば、返信まで進める。
    core.sync_read_marks(Some(&viewed(Some(&root))));
    let read = [Some(root.clone()), Some(reply)];
    assert_eq!(marks(&core.channels[0]), read);
    assert_eq!(marks(&stored(dir.path())), read);
    assert_eq!(core.take_effects(), []);
}

#[test]
fn 見ている場所は_開いているスレッドだけを見ているとみなす() {
    let mut viewed = ViewedPlace {
        channel: "c".to_owned(),
        thread: None,
    };
    assert!(viewed.shows("c", None));
    assert!(!viewed.shows("c", Some("r")));
    viewed.thread = Some("r".to_owned());
    // スレッドを開いていても、チャンネル直下は見えている。
    assert!(viewed.shows("c", None) && viewed.shows("c", Some("r")));
    assert!(!viewed.shows("c", Some("other")) && !viewed.shows("d", Some("r")));
}

/// マスターが 1 人いるチャンネルを持つコア。
fn core_with_agent(dir: &std::path::Path) -> (Core, String) {
    let (mut core, channel) = core_with_channel(dir);
    let mut agent = Agent::new(1, "claude".to_owned(), None);
    agent.channel.clone_from(&channel);
    core.channels[0].master.clone_from(&agent.key);
    core.channels[0].members = vec![agent.key.clone()];
    core.agents.push(agent);
    (core, channel)
}

fn new_post(text: &str, parent: Option<&str>) -> NewPost {
    NewPost {
        text: text.to_owned(),
        parts: Default::default(),
        parent: parent.map(str::to_owned),
        images: PostImages::New(Vec::new()),
        files: Vec::new(),
        quote: None,
    }
}

#[test]
fn メンションは作業中なら受け箱に届いた順に残り_始められなければ_1_度だけ知らせる() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let shown = Shown::default();
    core.agents[0].busy = true;
    for text in ["@claude 1 つ目", "@claude 2 つ目"] {
        let (_, mentions) = core.publish_with_images(0, Member::User, new_post(text, None), &shown);
        assert_eq!(mentions, [Member::Agent(core.agents[0].key.clone())]);
    }
    let texts = |core: &Core| -> Vec<String> {
        let inbox = core.agents[0].inbox.iter();
        inbox.map(|delivery| delivery.text.clone()).collect()
    };
    assert_eq!(texts(&core), ["@claude 1 つ目", "@claude 2 つ目"]);
    assert_eq!(stored(dir.path()).posts.len(), 2);
    assert!(
        !core
            .take_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Warning(_) | Effect::Failure(_)))
    );
    // 手が空いても、作業フォルダが無いので始められない。依頼は順番のまま残り、知らせは重ねない。
    core.agents[0].busy = false;
    core.start_idle_inboxes(&shown);
    core.start_idle_inboxes(&shown);
    assert_eq!(texts(&core), ["@claude 1 つ目", "@claude 2 つ目"]);
    assert!(!core.agents[0].busy);
    let warnings = core.take_effects().into_iter();
    let warnings = warnings.filter(|effect| matches!(effect, Effect::Warning(_)));
    assert_eq!(warnings.count(), 1);
}

#[test]
fn 始められなかったメンションは会話に残り_その会話を出していなければ未読になる() {
    for open in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, _) = core_with_agent(dir.path());
        let shown = Shown {
            conversation: open.then(|| core.agents[0].key.clone()),
            ..Shown::default()
        };
        core.publish_with_images(0, Member::User, new_post("@claude お願い", None), &shown);
        assert!(matches!(
            core.agents[0].items.last(),
            Some(ChatItem::Notice {
                kind: crate::store::NoticeKind::Error,
                ..
            })
        ));
        assert_eq!(core.agents[0].unread, !open);
    }
}

#[test]
fn 人へのメンションは_見ている場所なら知らせず_ほかのアプリを使っていれば_os_にも通知する() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_agent(dir.path());
    core.settings.notifications = true;
    let author = Member::Agent(core.agents[0].key.clone());
    let text = format!("@{} できました", core.user_name());
    let mut send = |place: Option<ViewedPlace>, focused: bool| {
        core.viewing.focused = focused;
        let shown = Shown {
            place,
            ..Shown::default()
        };
        core.publish_with_images(0, author.clone(), new_post(&text, None), &shown);
        let effects = core.take_effects();
        let os = effects.iter().filter(|effect| {
            matches!(effect, Effect::OsNotice { target, .. }
                if *target == NoticeTarget::Place(channel.clone(), None))
        });
        (core.notices.len(), os.count())
    };
    let viewed = ViewedPlace {
        channel: channel.clone(),
        thread: None,
    };
    assert_eq!(send(Some(viewed), true), (0, 0));
    assert_eq!(send(None, true), (1, 0));
    assert_eq!(send(None, false), (2, 1));
}

#[test]
fn 使っていない会話だけを_時間が経ってからメモリから外す() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    core.agents[0].items.push(ChatItem::User("依頼".to_owned()));
    let key = core.agents[0].key.clone();
    let shown = OpenConversations {
        shown: vec![key.clone()],
        ..Default::default()
    };
    let used = OpenConversations {
        used: [key].into(),
        ..Default::default()
    };
    let closed = OpenConversations::default();
    let late = RELEASE_CONVERSATION_AFTER * 2.0;
    assert_eq!(core.release_conversations(0.0, &shown), None);
    assert_eq!(core.release_conversations(late, &used), None);
    let wait = core.release_conversations(late, &closed).unwrap();
    assert_eq!(wait.as_secs_f64(), RELEASE_CONVERSATION_AFTER);
    assert_eq!(core.agents[0].items.len(), 1);
    core.release_conversations(late + RELEASE_CONVERSATION_AFTER, &closed);
    assert!(core.agents[0].items.is_empty());
    // 出したら読み戻す。
    core.release_conversations(late * 2.0, &shown);
    assert_eq!(core.agents[0].items.len(), 1);
}
