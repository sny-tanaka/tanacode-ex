//! 画面（egui の `Context`）を作らずに、コアだけを動かすテスト。

mod thread;

use super::public::Public;
use super::*;
use crate::background::JobState;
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
    usage_resume_times(&core.schedule_cache.1)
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

use crate::core::members::RestoreRefusal;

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
fn 公開した状態は_変わった物だけを作り直す() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    core.agents.push(Agent::new(2, "coder".to_owned(), None));
    core.channels
        .push(Channel::new("別".to_owned(), "m".to_owned()));
    let mut public = Arc::new(Public::of(&core));
    let before = Arc::clone(&public);
    core.update_public(&mut public);
    assert!(Arc::ptr_eq(&before, &public));

    // 作業を始めたエージェントと、投稿が増えたチャンネルだけを作り直す。
    core.agents[1].busy = true;
    core.channels[0].post(Member::User, "依頼".to_owned(), None, Vec::new());
    core.update_public(&mut public);
    assert!(Arc::ptr_eq(&before.agents[0], &public.agents[0]));
    assert!(public.agents[1].busy && !before.agents[1].busy);
    assert_eq!(
        (
            before.channels[0].posts.len(),
            public.channels[0].posts.len()
        ),
        (0, 1)
    );
    assert!(Arc::ptr_eq(&before.channels[1], &public.channels[1]));
    assert!(Arc::ptr_eq(&before.settings, &public.settings));

    // 次の投稿では、前の投稿を複製しない。数えた物も、画面で数え直さない。
    let before = Arc::clone(&public);
    core.channels[0].post(Member::User, "続き".to_owned(), None, Vec::new());
    core.update_public(&mut public);
    let posts = |public: &Public| public.channels[0].posts.items()[0].clone();
    assert!(Arc::ptr_eq(&posts(&before), &posts(&public)));
    let scans = crate::channel_counts::SCANS.get();
    public.channels[0].counts();
    assert_eq!(crate::channel_counts::SCANS.get(), scans);

    // 設定を変えたら設定だけを差し替え、前に渡した分は変わらない。
    let before = Arc::clone(&public);
    core.settings.user_name = "新しい名前".to_owned();
    core.update_public(&mut public);
    assert_eq!(public.member_name(&Member::User), "@新しい名前");
    assert_ne!(before.settings.user_name, public.settings.user_name);
    assert!(Arc::ptr_eq(&before.channels, &public.channels));
}

/// 何も起きていない見回りで書き換えると、公開のたびに全員を比べ直すことになる。
#[test]
fn 何も無い見回りでは_エージェントとチャンネルを書き換えず_公開した状態も変わらない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_agent(dir.path());
    for name in ["作業中", "会話なし", "アーカイブ済み"] {
        let mut agent = Agent::new(core.agents.len() as u64 + 1, name.to_owned(), None);
        agent.channel.clone_from(&channel);
        agent.busy = name == "作業中";
        agent.archived = name == "アーカイブ済み";
        agent.held = if name == "会話なし" {
            crate::store::Held::Header
        } else {
            crate::store::Held::Full
        };
        if agent.archived {
            agent.login_cards.push("github".to_owned());
        }
        core.agents.push(agent);
    }
    let root = core.channels[0].post(Member::User, "依頼".to_owned(), None, Vec::new());
    core.channels[0].post(
        Member::User,
        "返信".to_owned(),
        Some(root.clone()),
        Vec::new(),
    );
    core.saved.save(&root, &channel, 1);
    // チャンネルとスレッドを、一番下まで見ている。
    let screen = || Screen {
        bottom: ReadBottom {
            top: Some((channel.clone(), true)),
            thread: Some((root.clone(), true)),
        },
        ..screen(Shown {
            screen: Some(ViewedPlace {
                channel: channel.clone(),
                thread: Some(root.clone()),
            }),
            conversation: Some(core_key(&core)),
            ..Shown::default()
        })
    };
    let screens = [screen(), screen(), screen(), screen()];
    let mut public = Arc::new(Public::of(&core));
    for (at, screen) in screens.into_iter().enumerate() {
        core.step(screen, 100 + at as u64);
        let touched = (core.agents.take_touched(), core.channels.take_touched());
        // 最初の 2 回は、既読や会話の様子が落ち着くまで。
        if at < 2 {
            public = Arc::new(Public::of(&core));
            continue;
        }
        assert!(touched.0.is_none(), "エージェント {:?}", touched.0);
        assert!(touched.1.is_none(), "チャンネル {:?}", touched.1);
        let before = Arc::clone(&public);
        core.update_public(&mut public);
        assert!(Arc::ptr_eq(&before, &public));
    }
}

fn core_key(core: &Core) -> String {
    core.agents[0].key.clone()
}

/// 停止の合図は共有の値なので、エージェントを書き換えなくても公開した状態に出る。
#[test]
fn 書き換えなくても変わる項目は_毎回比べて公開する() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let (cancel, _signal) = crate::runtime::cancel_pair();
    core.agents[0].busy = true;
    core.agents[0].cancel = Some(cancel);
    let mut public = Arc::new(Public::of(&core));
    core.update_public(&mut public);
    assert!(!public.agents[0].stopping);
    core.agents[0].cancel.as_ref().unwrap().cancel();
    assert!(core.agents.take_touched().is_none());
    core.update_public(&mut public);
    assert!(public.agents[0].stopping);
}

#[test]
fn 書けなかった操作は_返事と画面への依頼の両方で失敗を伝える() {
    let dir = tempfile::tempdir().unwrap();
    let mut core = core(Some(Db::open(&crate::db::path_in(dir.path())).unwrap()));
    let save = |name: &str| {
        let save = SettingsCommand::SaveTemplate {
            ticket: 1,
            template: Box::new(template("t", name)),
            new: true,
        };
        Command::Settings(save)
    };
    let mut shown = Shown::default();
    let saved = || {
        let result = Ok(());
        Effect::Settings(SettingsEffect::Saved { ticket: 1, result })
    };
    core.run(save("前"), &mut shown).unwrap();
    assert_eq!(core.take_effects(), [saved()]);
    core.db.as_ref().unwrap().set_read_only_for_test(true);
    // ダイアログで保存する物は、理由を返事に入れて返し、一覧を変えない。
    core.run(save("後"), &mut shown).unwrap();
    let effects = core.take_effects();
    assert!(matches!(
        effects.as_slice(),
        [Effect::Settings(SettingsEffect::Saved {
            ticket: 1,
            result: Err(_)
        })]
    ));
    assert_eq!(core.templates.len(), 1);
    assert_eq!(core.template("t").unwrap().name, "前");
    let delete = SettingsCommand::DeleteTemplate { id: "t".to_owned() };
    let failure = core.run(Command::Settings(delete), &mut shown).unwrap_err();
    assert_eq!(core.take_effects(), [Effect::Failure(failure)]);
    // 削除できなかった物は、一覧に残す。
    assert_eq!(core.templates.len(), 1);
}

#[test]
fn 予約はすぐ送れて_次の見回りを待たない() {
    let mut core = core(None);
    let message = core.scheduled.add("a", "文", 200, By::User, 100).unwrap();
    core.schedule_checked = 100;
    let send = InputCommand::SendScheduled {
        id: message.id.clone(),
    };
    core.run(Command::Input(send), &mut Shown::default())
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

/// 偽の接続先が返す応答を、受けた依頼の本文から作る関数。
type Reply = fn(&serde_json::Value) -> serde_json::Value;

/// OpenAI 互換の接続先のふりをするサーバー。依頼のたびに `replies` を順に返し、受けた依頼を残します。
fn fake_endpoint(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        for socket in listener.incoming() {
            let mut reader = std::io::BufReader::new(socket.unwrap());
            let mut head = Vec::new();
            for line in reader.by_ref().lines() {
                let line = line.unwrap().to_lowercase();
                if line.is_empty() {
                    break;
                }
                head.push(line);
            }
            let length = head
                .iter()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().unwrap());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut socket = reader.into_inner();
            // モデルの大きさを聞く `GET /models` には、無いと答える。
            let response = if head.first().is_none_or(|line| line.starts_with("get ")) {
                "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_owned()
            } else {
                let request = serde_json::from_slice(&body).unwrap();
                let reply = replies.next().expect("想定より多く依頼が届きました");
                let event = serde_json::json!({ "choices": [{ "delta": reply(&request) }] });
                seen.lock().unwrap().push(request);
                let payload = format!("data: {event}\n\ndata: [DONE]\n\n");
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                    payload.len()
                )
            };
            let _ = socket.write_all(response.as_bytes());
        }
    });
    (url, requests)
}

fn text_reply(text: &str) -> serde_json::Value {
    serde_json::json!({ "content": text })
}

fn tool_call(name: &str, arguments: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "tool_calls": [{
        "index": 0,
        "id": format!("call_{name}"),
        "type": "function",
        "function": { "name": name, "arguments": arguments.to_string() },
    }] })
}

/// 依頼の案内が示したスレッドに返信する、ツールの呼び出し。
fn post_reply(request: &serde_json::Value, text: &str) -> serde_json::Value {
    let messages = request["messages"].as_array().unwrap();
    let thread = messages.iter().rev().find_map(|message| {
        let (_, rest) = message["content"].as_str()?.split_once("thread \"")?;
        Some(rest.split_once('"')?.0.to_owned())
    });
    let arguments = serde_json::json!({
        "channel": "general",
        "thread": thread.expect("スレッドの案内がありません"),
        "text": text,
    });
    tool_call("post_message", arguments)
}

/// 最後のツールの結果の文。
fn tool_result(request: &serde_json::Value) -> String {
    let messages = request["messages"].as_array().unwrap().iter().rev();
    let mut results = messages.filter(|message| message["role"] == "tool");
    results.next().unwrap()["content"].to_string()
}

/// `replies` を返す接続先につないだ、マスターが 1 人いるコア。
fn working_core(
    dir: &std::path::Path,
    replies: Vec<Reply>,
) -> (Core, Arc<Mutex<Vec<serde_json::Value>>>) {
    let (mut core, _) = core_with_agent(dir);
    let (base_url, requests) = fake_endpoint(replies);
    core.settings.connections = vec![crate::settings::ConnectionProfile {
        id: "fake".to_owned(),
        name: "fake".to_owned(),
        kind: crate::ProviderKind::Compatible,
        base_url,
        claude_dir: String::new(),
        color: Default::default(),
        remote_control: false,
        cli_mcp: false,
        server: Default::default(),
    }];
    core.settings.provider = Some("fake".to_owned());
    core.model = "model".to_owned();
    core.agents[0].workspace = Some(dir.to_owned());
    core.reaping = || false;
    (core, requests)
}

/// 何も出していない画面の、`now` 秒の様子。
fn at(now: f64) -> Shown {
    Shown {
        now,
        ..Shown::default()
    }
}

/// 前面にあるウィンドウが渡す物。
fn screen(shown: Shown) -> Screen {
    Screen {
        shown,
        focused: true,
        bottom: ReadBottom::default(),
        open: OpenConversations::default(),
        ranges: Default::default(),
        close: None,
    }
}

/// 画面を作らずに、描かずに進める処理を 1 回進めます。
fn step(core: &mut Core) {
    core.step(screen(Shown::default()), crate::store::now_secs());
    let failures = core.take_effects();
    assert!(
        !failures
            .iter()
            .any(|effect| matches!(effect, Effect::Failure(_) | Effect::Error(_))),
        "{failures:?}"
    );
}

/// 作業が終わるまで進めます。
fn finish_work(core: &mut Core) {
    crate::test_wait::until("作業の終了", || {
        step(core);
        !core.agents[0].busy
    });
}

#[test]
fn 投稿から配達_作業_返信までが_画面なしで通る() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, requests) = working_core(
        dir.path(),
        vec![|request| post_reply(request, "調べました"), |_| {
            text_reply("返信しました")
        }],
    );
    let ask = new_post("@claude 調べて", None);
    let (root, _) = core.publish_with_images(0, Member::User, ask, &Shown::default());
    assert!(core.agents[0].busy);
    finish_work(&mut core);
    // 返信は、頼んだ投稿のスレッドに残る。
    let saved = stored(dir.path());
    let posts: Vec<_> = saved
        .posts
        .iter()
        .map(|post| (&post.author, post.text.as_str(), post.parent.as_deref()))
        .collect();
    let agent = Member::Agent(core.agents[0].key.clone());
    assert_eq!(
        posts,
        [
            (&Member::User, "@claude 調べて", None),
            (&agent, "調べました", Some(root.as_str())),
        ]
    );
    // 返信したので「投稿せずに終えました」は付かず、渡した投稿には既読が付く。
    assert!(saved.posts[0].quiet.is_empty());
    assert!(
        saved.posts[0].reactions.iter().any(|reaction| {
            reaction.stamp == crate::stamp::SEEN && reaction.by.contains(&agent)
        })
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(tool_result(&requests[1]).contains("に投稿しました"));
    assert!(matches!(
        core.agents[0].items.last(),
        Some(ChatItem::Assistant { text, .. }) if text == "返信しました"
    ));
}

#[test]
fn 確認を求めた作業は_マスターが自分で確かめて答えると_画面も人の答えもなしで続きが動く() {
    use std::os::unix::fs::PermissionsExt as _;
    // 公開を表す引数なので、判定役に任せずマスターが確かめる。スクリプトは `ran` に 1 行書くだけで、どの環境でも何も送らない。
    fn publish(_: &serde_json::Value) -> serde_json::Value {
        let command = serde_json::json!({ "command": "./run.sh publish" });
        tool_call("run_command", command)
    }
    /// 届いた確認に、マスターのツールで答える。
    fn allow(request: &serde_json::Value) -> serde_json::Value {
        let messages = request["messages"].as_array().unwrap();
        let id = messages.iter().rev().find_map(|message| {
            let (_, rest) = message["content"]
                .as_str()?
                .split_once("Permission request ")?;
            Some(rest.split_once(' ')?.0.to_owned())
        });
        let arguments = serde_json::json!({
            "id": id.expect("確認の依頼がありません"),
            "decision": "allow",
            "reason": "頼まれた公開",
        });
        tool_call("answer_member_permission", arguments)
    }
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("run.sh");
    std::fs::write(&script, "#!/bin/sh\necho \"$1\" >> ran\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ran = dir.path().join("ran");
    let (mut core, requests) = working_core(
        dir.path(),
        vec![
            publish,
            |_| text_reply("確認を待ちます"),
            allow,
            |_| text_reply("許可しました"),
            publish,
            |request| post_reply(request, "終わりました"),
            |_| text_reply("以上です"),
        ],
    );
    let ask = new_post("@claude 公開して", None);
    let (root, _) = core.publish_with_images(0, Member::User, ask, &Shown::default());
    crate::test_wait::until("返信", || {
        step(&mut core);
        requests.lock().unwrap().len() == 7 && !core.agents[0].busy
    });
    // 確認は、頼んだ投稿のスレッドに記録として残り、人は呼ばない。
    let post = core.channels[0]
        .posts
        .iter()
        .find(|post| post.card.is_some())
        .expect("確認の記録がありません");
    assert_eq!(post.parent.as_deref(), Some(root.as_str()));
    assert!(post.mentions.is_empty());
    let answered = post.card.as_ref().unwrap().answered.as_ref().unwrap();
    assert!(answered.by_master && !answered.declined);
    assert_eq!(answered.reason.as_deref(), Some("頼まれた公開"));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 7);
    // 許した後の呼び出しは、確認を求めずに 1 回だけ動く。
    let result = tool_result(&requests[5]);
    let ran = std::fs::read_to_string(&ran).unwrap_or_else(|error| panic!("{error}: {result}"));
    assert_eq!(ran, "publish\n");
    let last = stored(dir.path()).posts.last().unwrap().clone();
    assert_eq!(last.text, "終わりました");
    assert_eq!(last.parent, Some(root));
    let cards = core.channels[0].posts.iter();
    assert_eq!(cards.filter(|post| post.card.is_some()).count(), 1);
}

#[test]
fn 投稿を消したら_ツールに返事をして_画面の後始末を頼む() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let me = Member::Agent(core.agents[0].key.clone());
    let (id, _) = core.publish_with_images(0, me, new_post("古い報告", None), &Shown::default());
    core.take_effects();
    // 開いている訳も忘れる。
    {
        let mut translations = core.translations.lock();
        translations.preload([("古い報告".to_owned(), "訳".to_owned())]);
        translations.toggle("古い報告");
        assert!(translations.state("古い報告").is_some());
    }
    let (answer, mut reply) = tokio::sync::oneshot::channel();
    let request = crate::runtime::ChangeRequest {
        channel: "general".to_owned(),
        post: id.clone(),
        text: None,
        answer,
    };
    let event = crate::runtime::UiEvent::Change(request);
    core.agents[0].tx.send(event).unwrap();
    core.apply_agent_events(0, &mut Shown::default(), false);
    assert_eq!(
        core.take_effects(),
        [Effect::Channels(ChannelsEffect::PostDeleted(id))]
    );
    assert!(core.translations.lock().state("古い報告").is_none());
    assert!(!reply.try_recv().unwrap().is_error);
}

/// エージェントの `name_thread` の呼び出しを、届いた出来事として反映し、返事を返します。
fn agent_names(core: &mut Core, agent: usize, thread: &str, name: &str) -> (String, bool) {
    let (answer, mut reply) = tokio::sync::oneshot::channel();
    let request = crate::runtime::NameThreadRequest {
        channel: "general".to_owned(),
        thread: thread.to_owned(),
        name: name.to_owned(),
        answer,
    };
    let event = crate::runtime::UiEvent::NameThread(request);
    core.agents[agent].tx.send(event).unwrap();
    core.apply_agent_events(agent, &mut Shown::default(), false);
    let reply = reply.try_recv().unwrap();
    (reply.content, reply.is_error)
}

#[test]
fn エージェントは参加しているチャンネルのスレッドに名前を付け_付けた名前は変更も削除もできる() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let me = Member::Agent(core.agents[0].key.clone());
    let shown = Shown::default();
    let (root, _) = core.publish_with_images(0, Member::User, new_post("依頼", None), &shown);
    let (reply, _) = core.publish_with_images(0, me, new_post("返信", Some(&root)), &shown);
    // 返信の ID でも、根のスレッドに付く。人が付けるときと同じく 1 行に整える。
    let (text, error) = agent_names(&mut core, 0, &reply, " 税率の\n設定 ");
    assert!(!error && text.contains("「税率の 設定」"), "{text}");
    assert_eq!(core.thread_names.get(&root), Some("税率の 設定"));
    assert!(!core.thread_names.named_by_user(&root));
    let saved = |dir: &std::path::Path| -> Vec<(String, bool)> {
        let names = Db::open(&db::path_in(dir)).unwrap().load_thread_names();
        let names = names.unwrap().into_iter();
        names.map(|item| (item.name, item.by_agent)).collect()
    };
    assert_eq!(saved(dir.path()), [("税率の 設定".to_owned(), true)]);
    let (text, error) = agent_names(&mut core, 0, &root, "税率の 設定");
    assert!(!error && text.contains("変更はありません"), "{text}");
    // 同じチャンネルのほかのエージェントも、エージェントが付けた名前は変更できる。
    let mut other = Agent::new(2, "other".to_owned(), None);
    other.channel.clone_from(&core.channels[0].id);
    core.agents.push(other);
    let (text, error) = agent_names(&mut core, 1, &root, "横から");
    assert!(error && text.contains("参加していません"), "{text}");
    let key = core.agents[1].key.clone();
    core.channels[0].members.push(key);
    assert!(!agent_names(&mut core, 1, &root, "税率").1);
    assert_eq!(core.thread_names.get(&root), Some("税率"));
    // 読むツールの結果に、今の名前が入る。
    let read = |core: &Core, kind| {
        let sources = core.post_sources(HashSet::new());
        core.agent_read_from(0, &kind, &sources).content
    };
    let thread = crate::runtime::ReadKind::Thread {
        channel: "general".to_owned(),
        thread: root.clone(),
    };
    let top = crate::runtime::ReadKind::Channel {
        channel: "general".to_owned(),
        limit: 5,
        before: None,
    };
    for kind in [thread, top] {
        let text = read(&core, kind);
        assert!(text.contains("（スレッドの名前: 「税率」）"), "{text}");
    }
    // 空の名前で削除する。無い名前を削除しても、誤りにはしない。
    assert!(!agent_names(&mut core, 0, &root, "").1);
    assert_eq!(core.thread_names.get(&root), None);
    assert!(saved(dir.path()).is_empty());
    let (text, error) = agent_names(&mut core, 0, &root, " ");
    assert!(!error && text.contains("変更はありません"), "{text}");
}

#[test]
fn 人が付けたスレッドの名前は_エージェントには変更も削除もできない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let shown = Shown::default();
    let (root, _) = core.publish_with_images(0, Member::User, new_post("依頼", None), &shown);
    assert!(core.name_thread(0, &root, "税率"));
    for name in ["別の名前", ""] {
        let (text, error) = agent_names(&mut core, 0, &root, name);
        assert!(error && text.contains("ユーザーが付けた"), "{text}");
        assert_eq!(core.thread_names.get(&root), Some("税率"));
    }
    // 人が名前を削除すれば、また付けられる。
    assert!(core.name_thread(0, &root, ""));
    assert!(!agent_names(&mut core, 0, &root, "設定").1);
    // エージェントが付けた名前を、人が同じ名前のまま決めたら、人の名前になる。
    assert!(core.name_thread(0, &root, "設定"));
    assert!(core.thread_names.named_by_user(&root));
    assert!(agent_names(&mut core, 0, &root, "別の名前").1);
    let db = Db::open(&db::path_in(dir.path())).unwrap();
    assert!(!db.load_thread_names().unwrap()[0].by_agent);
}

#[test]
fn 無いスレッドと消えたスレッドには名前を付けず_書けなければエージェントにも伝える() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let me = Member::Agent(core.agents[0].key.clone());
    let shown = Shown::default();
    let (gone, _) = core.publish_with_images(0, me.clone(), new_post("消す", None), &shown);
    core.delete_post(0, &gone, &me).unwrap().unwrap();
    for thread in ["none", gone.as_str()] {
        let (text, error) = agent_names(&mut core, 0, thread, "名前");
        assert!(error && text.contains("見つかりません"), "{text}");
    }
    let (root, _) = core.publish_with_images(0, me, new_post("報告", None), &shown);
    core.db.as_ref().unwrap().set_read_only_for_test(true);
    let (text, error) = agent_names(&mut core, 0, &root, "名前");
    assert!(error && text.contains("保存できませんでした"), "{text}");
    assert_eq!(core.thread_names.get(&root), None);
}

/// 期限の無いコマンドの、monitor とバックグラウンドのコマンドを 1 つずつ動かし、CLI と MCP のサーバーがつながった形にします。
#[cfg(unix)]
fn keep_running(core: &mut Core, index: usize, dir: &std::path::Path) -> (String, String) {
    let key = core.agents[index].key.clone();
    let live = &core.agents[index].live;
    let (_, epoch) = live.take();
    live.put(crate::provider::LiveProcess::Test, epoch);
    let server =
        r#"{"mcpServers": {"s": {"type": "http", "url": "https://mcp.example.test/mcp"}}}"#;
    std::fs::write(dir.join(".mcp.json"), server).unwrap();
    let server = crate::mcp::load(dir).servers[0].clone();
    core.agents[index]
        .mcp
        .connected_for_test(server, Vec::new());
    core.background.use_test_shell();
    let _entered = core.rt.enter();
    let start = "while :; do sleep 0.1; done";
    (
        core.background
            .start_monitor(&key, start, None, dir, None)
            .unwrap(),
        core.background.start(&key, start, None, dir).unwrap(),
    )
}

#[cfg(unix)]
#[test]
fn アーカイブすると_cli_と_mcp_と_monitor_は止まり_裏のコマンドは動き続ける() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_agent(dir.path());
    let index = core.add_agent(Some(dir.path().to_owned()), &channel);
    core.invite(0, index);
    let key = core.agents[index].key.clone();
    let (monitor, command) = keep_running(&mut core, index, dir.path());
    let running = |core: &Core, id: &str| core.background.is_running(id);
    assert!(running(&core, &monitor) && running(&core, &command));
    // 作業中と、マスターは閉じない。
    core.agents[index].busy = true;
    assert!(!core.archive_agent(index, &mut Shown::default()));
    core.agents[index].busy = false;
    assert!(!core.archive_agent(0, &mut Shown::default()));
    assert!(core.agents[index].live.is_open() && running(&core, &monitor));
    core.take_effects();
    let dropped = asks_plugin_command(&mut core, index);

    assert!(core.archive_agent(index, &mut Shown::default()));
    assert!(!core.agents[index].live.is_open());
    assert_eq!(core.agents[index].mcp.running_count(), 0);
    crate::test_wait::until("monitor の終了", || !running(&core, &monitor));
    assert!(running(&core, &command));
    // プラグインのコマンドの確認は、捨てて知らせる。
    assert!(core.agents[index].plugin_commands.is_empty());
    assert_eq!(core.take_effects(), [dropped]);
    // 開き直しても閉じたままで、チャンネルからは抜けている。
    assert!(!stored(dir.path()).members.contains(&key));
    core.background.stop_agent(&key);
}

/// エージェントに、プラグインのコマンドの確認を付ける。捨てたときの知らせを返す。
fn asks_plugin_command(core: &mut Core, index: usize) -> Effect {
    let target = core.plugin_target(index).unwrap();
    core.agents[index].plugin_commands.push(PendingCommand {
        target,
        action: crate::plugin_cli::Action {
            plugin: "sample@example".to_owned(),
            accept: None,
        },
        shown: crate::plugin_cli::ShownCommand {
            sha256: "sample".to_owned(),
            details: Vec::new(),
        },
    });
    let text = core.l.t("plugin_command_dropped");
    Effect::Warning(text.replace("{plugin}", "sample@example"))
}

#[test]
fn 言語サーバーの無いファイルの知らせは_同じ回の中で反映し_次の作業の開始に使う() {
    use crate::runtime::UiEvent;
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    assert!(core.agents[0].lsp_unserved.load(Ordering::Relaxed));
    core.settings.lsp_recommendation_off = true;
    let path = dir.path().join("sample.py");
    core.agents[0]
        .tx
        .send(UiEvent::UnservedFile { path })
        .unwrap();
    core.receive(&mut Shown::default());
    assert!(!core.agents[0].lsp_unserved.load(Ordering::Relaxed));
}

#[cfg(unix)]
#[test]
fn チャンネルのアーカイブでも_全員の_cli_と_monitor_を止め_古い予約を外して_戻しても残さない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_agent(dir.path());
    let member = core.add_agent(Some(dir.path().to_owned()), &channel);
    core.invite(0, member);
    let keys: Vec<String> = core.agents.iter().map(|agent| agent.key.clone()).collect();
    let now = crate::store::now_secs();
    let mut jobs = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        jobs.push(keep_running(&mut core, index, dir.path()));
        for by in [By::UsageLimit, By::Update, By::Resume, By::Agent] {
            core.scheduled
                .add(key, "続けて", now + 600, by, now)
                .unwrap();
        }
        core.agents[index].resume_offer = true;
        let session = Some("session".to_owned());
        core.agents[index].live.restore_remote_session(session);
        core.try_save_remote_session(index, Some("session"))
            .unwrap();
    }
    core.take_effects();
    // 1 人でも作業中なら、だれの物も止めない。
    core.agents[member].busy = true;
    assert!(!core.archive_channel(0, &mut Shown::default()));
    core.agents[member].busy = false;
    for (index, (monitor, _)) in jobs.iter().enumerate() {
        assert!(!core.agents[index].archived && core.agents[index].live.is_open());
        assert!(core.background.is_running(monitor));
    }
    core.take_effects();
    core.agents[0].workspace = Some(dir.path().to_owned());
    let dropped = [0, member].map(|index| asks_plugin_command(&mut core, index));

    assert!(core.archive_channel(0, &mut Shown::default()));
    for (index, (monitor, command)) in jobs.iter().enumerate() {
        let agent = &core.agents[index];
        assert!(agent.archived && !agent.resume_offer && !agent.live.is_open());
        assert_eq!(agent.mcp.running_count(), 0);
        assert_eq!(agent.live.remote_session_id(), None);
        crate::test_wait::until("monitor の終了", || !core.background.is_running(monitor));
        assert!(core.background.is_running(command));
    }
    let saved = core.db.as_ref().unwrap().remote_sessions().unwrap();
    assert!(saved.is_empty(), "{saved:?}");
    let [first, second] = dropped;
    assert_eq!(core.take_effects(), [first, second, Effect::ChannelsGone]);
    // 戻すと、並びはそのままで、エージェントが自分で入れた予約だけが残る。
    assert!(core.channels.is_empty());
    assert!(core.restore_channel(&channel).is_ok());
    assert_eq!(core.channels[0].members, keys);
    for (index, key) in keys.iter().enumerate() {
        assert!(!core.agents[index].archived);
        let left = core.scheduled.list(Some(key)).into_iter();
        // 止まった monitor は知らせを残すことがあるので、除いて見る。
        let left = left.filter(|message| message.by != By::Background);
        assert_eq!(
            left.map(|message| message.by).collect::<Vec<_>>(),
            [By::Agent]
        );
        core.background.stop_agent(key);
    }
}

/// 専用の worktree を持つメンバーと、その worktree。
fn invite_with_worktree(core: &mut Core, repo: &std::path::Path) -> (usize, PathBuf) {
    crate::worktree::tests::init_repo(repo);
    core.channels[0].workspace = Some(repo.to_owned());
    let invited = core.try_invite_new_agent(0, None, Some("coder".to_owned()));
    let index = invited.unwrap_or_else(|reason| panic!("{reason}")).index;
    // 用意している間は片付けられないので、終わるのを待つ。
    crate::test_wait::until("worktree の用意", || {
        core.finish_worktree_prepares();
        core.preparing_worktrees.is_empty()
    });
    core.take_effects();
    let path = core.agents[index].workspace.clone().unwrap();
    (index, path)
}

fn finish_cleanup(core: &mut Core) {
    crate::test_wait::until("worktree の片付け", || {
        core.finish_worktree_cleanups();
        core.cleaning_worktrees.is_empty()
    });
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn 失われる作業のある_worktree_は残し_片付けたら控えができて_片付けの間は戻せない() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    let key = core.agents[index].key.clone();
    std::fs::write(path.join("README.md"), "# 書きかけ\n").unwrap();
    // アーカイブした直後は消さない。
    assert!(core.archive_agent(index, &mut Shown::default()));
    assert_eq!(core.archived_worktree(&key), Some(path.clone()));
    // 片付けられない worktree は、書きかけごと残して、わけを知らせる。
    let at = path.to_str().unwrap();
    git(repo.path(), &["worktree", "lock", "--reason", "使用中", at]);
    core.take_effects();
    assert!(core.cleanup_worktree(&key, None));
    finish_cleanup(&mut core);
    let written = || std::fs::read_to_string(path.join("README.md"));
    assert_eq!(written().unwrap(), "# 書きかけ\n");
    let effects = core.take_effects();
    assert!(
        matches!(&effects[..], [Effect::Warning(text), Effect::ArchiveListChanged] if text.contains("使用中")),
        "{effects:?}"
    );
    assert!(core.cleanup_failures.contains_key(&key));
    // 片付けを始めたら、終わるまで戻せず、2 度目も始めない。
    git(repo.path(), &["worktree", "unlock", at]);
    assert!(core.cleanup_worktree(&key, None));
    assert!(!core.cleanup_worktree(&key, None));
    assert!(!core.restore_agent(&key));
    assert!(core.agents[index].archived);
    core.take_effects();
    finish_cleanup(&mut core);
    // 書きかけは控えに残る。
    assert!(!path.exists());
    let refs = crate::worktree::BACKUP_REFS;
    let backup = git(repo.path(), &["for-each-ref", "--format=%(refname)", refs]);
    assert_eq!(
        git(repo.path(), &["show", &format!("{backup}:README.md")]),
        "# 書きかけ"
    );
    let effects = core.take_effects();
    assert!(
        matches!(&effects[..], [Effect::Success(text), Effect::ArchiveListChanged] if text.contains(&backup)),
        "{effects:?}"
    );
    // 終われば戻せる。片付けたフォルダは指さない。
    assert!(core.restore_agent(&key));
    assert!(!core.agents[index].archived && core.agents[index].workspace.is_none());
    assert!(core.cleanup_failures.is_empty());
    assert!(stored(dir.path()).members.contains(&key));
}

/// 用意が終わるのを待つ。
fn finish_prepares(core: &mut Core) {
    crate::test_wait::until("worktree の用意", || {
        core.finish_worktree_prepares();
        core.preparing_worktrees.is_empty()
    });
}

#[test]
fn 足した作業フォルダは_マスターはそのまま_メンバーは専用の_worktree_で使う() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, back) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (front, docs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (front, docs) = (front.path().to_owned(), docs.path().to_owned());
    std::fs::create_dir_all(&front).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    crate::worktree::tests::init_repo(&front);
    let (mut core, _) = core_with_agent(dir.path());
    let master = core.agent_index(&core.channels[0].master.clone()).unwrap();
    core.agents[master].workspace = Some(back.path().to_owned());
    let (member, main) = invite_with_worktree(&mut core, back.path());
    let name = core.channels[0].name.clone();
    let shown = Shown::default();
    let save = |core: &mut Core, folders: &[&PathBuf]| {
        let folders = folders.iter().map(|path| (*path).clone()).collect();
        core.apply_channel_edit(0, &name, None, folders, &shown)
    };
    // 参加中のエージェントにも、保存したらすぐ用意する。
    save(&mut core, &[&front, &docs]).unwrap();
    finish_prepares(&mut core);
    assert!(
        core.take_effects()
            .iter()
            .all(|effect| !matches!(effect, Effect::Warning(_)))
    );
    assert_eq!(
        core.agents[master].other_folders(),
        [front.clone(), docs.clone()]
    );
    let work = core.agents[member].work_folders.clone();
    let place = work[0].path.clone();
    assert!(!place.to_string_lossy().ends_with('/'), "{work:?}");
    // git が答える最上位は、リンクを解いたパス（一時フォルダは macOS ではリンクの下）。
    let real = front.canonicalize().unwrap();
    assert!(
        place.starts_with(real.join(crate::worktree::WORKTREES_DIR)),
        "{work:?}"
    );
    assert!(place.join("README.md").is_file());
    assert_eq!(
        work[0].branch.as_deref(),
        core.agents[member].branch.as_deref(),
        "別のリポジトリなので、同じ名前のブランチを使える"
    );
    assert_eq!(work[1], crate::work_folder::WorkFolder::in_place(&docs));
    // 保存して読み戻せる。
    let key = core.agents[member].key.clone();
    let stored = |core: &Core| core.db.as_ref().unwrap().agent(&key).unwrap().unwrap();
    assert_eq!(stored(&core).work_folders, work);
    let channels = core.db.as_ref().unwrap().open_channels().unwrap();
    assert_eq!(channels[0].folders, [front.clone(), docs.clone()]);
    // ターミナルを開ける場所にも並ぶ。
    let (_, places) = core.terminal_places_for(Some(0), member);
    let places: Vec<PathBuf> = places.into_iter().map(|place| place.cwd).collect();
    let expected = [
        back.path().to_owned(),
        front.clone(),
        docs.clone(),
        main,
        place.clone(),
    ];
    assert_eq!(places, expected);
    // 外したフォルダは渡さないが、作業は残る。設定し直すと同じ worktree を使う。
    std::fs::write(place.join("draft.txt"), "書きかけ").unwrap();
    save(&mut core, &[]).unwrap();
    assert!(core.agents[member].other_folders().is_empty());
    assert!(core.agents[master].work_folders.is_empty());
    assert!(place.join("draft.txt").is_file());
    save(&mut core, &[&front]).unwrap();
    assert_eq!(
        core.agents[member].other_folders(),
        std::slice::from_ref(&place)
    );
    // 新しいメンバーにも、作ったときに用意する。
    let added = core.try_invite_new_agent(0, None, None).unwrap();
    assert!(added.problems.is_empty(), "{:?}", added.problems);
    let own = &core.agents[added.index].work_folders[0];
    assert!(own.branch.is_some() && own.path != place);
    finish_prepares(&mut core);
}

#[test]
fn 使えない作業フォルダがあれば_何も変えずに断る() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let main = dir.path().join("main");
    std::fs::create_dir_all(main.join("src")).unwrap();
    core.channels[0].workspace = Some(main.clone());
    let shown = Shown::default();
    let before = core.channels[0].clone();
    for (folder, reason) in [
        (main.clone(), "channel_folder_duplicate"),
        (main.join("src"), "channel_folder_inside"),
        (dir.path().to_owned(), "channel_folder_contains"),
        (dir.path().join("gone"), "channel_folder_gone"),
    ] {
        let saved = core.apply_channel_edit(0, "renamed", None, vec![folder], &shown);
        assert_eq!(saved, Err(reason));
        assert!(core.channels[0].same_as(&before));
    }
    // もう設定してあるフォルダが無くなっていても、名前は変えられる。
    let gone = other.path().join("disk");
    std::fs::create_dir(&gone).unwrap();
    let folders = vec![gone.clone()];
    core.apply_channel_edit(0, "one", None, folders.clone(), &shown)
        .unwrap();
    std::fs::remove_dir(&gone).unwrap();
    core.apply_channel_edit(0, "two", None, folders.clone(), &shown)
        .unwrap();
    assert_eq!(core.channels[0].name, "two");
    assert_eq!(core.channels[0].folders, folders);
    // 1 つ目を、2 つ目以降と同じフォルダに替えたら、重なる方を外す。
    std::fs::create_dir(&gone).unwrap();
    core.set_channel_folder(0, gone, &shown).unwrap();
    assert!(core.channels[0].folders.is_empty());
}

#[test]
fn 同じリポジトリの別のフォルダは_1_つの_worktree_の中を使う() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, mono) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let repo = mono.path();
    for name in ["back", "front"] {
        std::fs::create_dir(repo.join(name)).unwrap();
        std::fs::write(repo.join(name).join("a.txt"), "a").unwrap();
    }
    crate::worktree::tests::init_repo(repo);
    std::fs::create_dir(repo.join("data")).unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    core.channels[0].workspace = Some(repo.join("back"));
    core.channels[0].folders = vec![repo.join("front"), repo.join("data")];
    let invited = core.try_invite_new_agent(0, None, Some("coder".to_owned()));
    let index = invited.unwrap_or_else(|reason| panic!("{reason}")).index;
    finish_prepares(&mut core);
    let main = core.agents[index].workspace.clone().unwrap();
    let work = &core.agents[index].work_folders;
    assert_eq!(work[0].path, main.join("front"));
    assert_eq!(work[0].branch, None);
    // git に入っていないフォルダは、そのまま使う。
    assert_eq!(work[1].path, repo.join("data"));
}

#[test]
fn アーカイブしたら_2_つ目以降の_worktree_も片付け_戻したらそろえ直す() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, back) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let front = tempfile::tempdir().unwrap();
    let front = front.path();
    crate::worktree::tests::init_repo(front);
    let (mut core, _) = core_with_agent(dir.path());
    let (index, main) = invite_with_worktree(&mut core, back.path());
    core.channels[0].folders = vec![front.to_owned()];
    core.channel_folders_changed(0);
    finish_prepares(&mut core);
    let key = core.agents[index].key.clone();
    let place = core.agents[index].work_folders[0].path.clone();
    std::fs::write(place.join("README.md"), "# 書きかけ\n").unwrap();
    assert!(core.archive_agent(index, &mut Shown::default()));
    assert_eq!(core.archived_worktrees(&key), [place.clone(), main.clone()]);
    // 1 つがロックされていても、ほかは片付ける。
    let at = place.to_str().unwrap();
    git(front, &["worktree", "lock", "--reason", "使用中", at]);
    assert!(core.cleanup_worktree(&key, None));
    finish_cleanup(&mut core);
    assert!(!main.exists() && place.exists());
    assert!(core.cleanup_failures.contains_key(&key));
    assert!(core.agents[index].workspace.is_none());
    assert_eq!(core.archived_worktrees(&key), std::slice::from_ref(&place));
    git(front, &["worktree", "unlock", at]);
    assert!(core.cleanup_worktree(&key, None));
    finish_cleanup(&mut core);
    assert!(!place.exists());
    assert!(core.agents[index].work_folders.is_empty());
    // 書きかけは、そのリポジトリの控えに残る。
    let refs = crate::worktree::BACKUP_REFS;
    let backup = git(front, &["for-each-ref", "--format=%(refname)", refs]);
    assert_eq!(
        git(front, &["show", &format!("{backup}:README.md")]),
        "# 書きかけ"
    );
    // 1 つ目の worktree が無いので、チャンネルのフォルダをそのまま使う（1 つ目と同じ扱い）。
    assert!(core.restore_agent(&key));
    assert_eq!(core.agents[index].other_folders(), [front.to_owned()]);
}

/// `now` の時点で、自動で消す予定を進める。
fn tick_at(core: &mut Core, now: f64) {
    let shown = Shown {
        now,
        ..Shown::default()
    };
    core.tick(&shown, 0);
}

#[test]
fn アーカイブした_worktree_は_時間が過ぎて裏のコマンドが終わってから消す() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    let key = core.agents[index].key.clone();
    std::fs::write(path.join("README.md"), "# 書きかけ\n").unwrap();
    let (job, _stop) = core.background.insert_for_test(
        &key,
        "sleep 100",
        None,
        JobState::Running,
        "",
        std::time::Duration::ZERO,
    );
    // 元に戻すと、予定も取り消す。
    assert!(core.archive_agent(index, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    assert!(core.restore_agent(&key));
    tick_at(&mut core, 100.0);
    assert!(path.exists() && core.cleaning_worktrees.is_empty());
    // もう一度アーカイブすると、時間は数え直す。
    assert!(core.archive_agent(index, &mut Shown::default()));
    tick_at(&mut core, 100.0);
    tick_at(&mut core, 129.0);
    assert!(core.cleaning_worktrees.is_empty());
    // 時間が過ぎても、裏のコマンドが動いている間は消さない。
    tick_at(&mut core, 131.0);
    assert!(core.cleaning_worktrees.is_empty());
    core.background
        .finish_for_test(&job, JobState::Exited(Some(0)));
    core.take_effects();
    tick_at(&mut core, 133.0);
    assert!(core.take_effects().contains(&Effect::ArchiveUndoExpired {
        agent: key.clone(),
        channel: None,
    }));
    finish_cleanup(&mut core);
    assert!(!path.exists());
    let refs = crate::worktree::BACKUP_REFS;
    let backup = git(repo.path(), &["for-each-ref", "--format=%(refname)", refs]);
    assert_eq!(
        git(repo.path(), &["show", &format!("{backup}:README.md")]),
        "# 書きかけ"
    );
}

#[test]
fn チャンネルごとアーカイブしても_worktree_を消し_戻せば消さない() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    let key = core.agents[index].key.clone();
    let channel = core.channels[0].id.clone();
    assert!(core.archive_channel(0, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    assert!(core.restore_channel(&channel).is_ok());
    tick_at(&mut core, 31.0);
    assert!(core.cleaning_worktrees.is_empty() && path.exists());
    // 最後のチャンネルをアーカイブして、開いているチャンネルが無くても消す。
    assert!(core.archive_channel(0, &mut Shown::default()));
    tick_at(&mut core, 40.0);
    core.take_effects();
    tick_at(&mut core, 71.0);
    assert!(core.take_effects().contains(&Effect::ArchiveUndoExpired {
        agent: key,
        channel: Some(channel),
    }));
    finish_cleanup(&mut core);
    assert!(!path.exists());
}

#[test]
fn ターミナルのタブが使っている_worktree_はタブを閉じてから消す() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    let channel = core.channels[0].id.clone();
    let tab = core.terminals.open(&channel, &path, 24, 80).unwrap();
    assert!(core.archive_agent(index, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    tick_at(&mut core, 31.0);
    assert!(core.cleaning_worktrees.is_empty() && path.exists());
    core.terminals.close(&tab);
    tick_at(&mut core, 33.0);
    finish_cleanup(&mut core);
    assert!(!path.exists());
}

#[test]
fn チャンネルのアーカイブでは_1_つずつ消し_閉じたチャンネルのタブが使う物は残して知らせる() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (first, first_path) = invite_with_worktree(&mut core, repo.path());
    let invited = core.try_invite_new_agent(0, None, Some("second".to_owned()));
    let second = invited.unwrap_or_else(|reason| panic!("{reason}")).index;
    let invited = core.try_invite_new_agent(0, None, Some("used".to_owned()));
    let used = invited.unwrap_or_else(|reason| panic!("{reason}")).index;
    crate::test_wait::until("worktree の用意", || {
        core.finish_worktree_prepares();
        core.preparing_worktrees.is_empty()
    });
    let second_path = core.agents[second].workspace.clone().unwrap();
    let used_path = core.agents[used].workspace.clone().unwrap();
    assert_ne!(first_path, second_path);
    let name = core.agents[used].name.clone();
    assert_ne!(core.agents[first].name, name);
    let channel = core.channels[0].id.clone();
    let tab = core.terminals.open(&channel, &used_path, 24, 80).unwrap();
    assert!(core.archive_channel(0, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    core.take_effects();
    tick_at(&mut core, 31.0);
    // 残す知らせは、ほかの 2 つが終わるまで出さない。
    assert_eq!(core.cleaning_worktrees.len(), 1);
    let kept = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Info(text) if text.contains(&name)))
            .count()
    };
    assert_eq!(kept(&core.take_effects()), 0);
    finish_cleanup(&mut core);
    tick_at(&mut core, 33.0);
    assert_eq!(core.cleaning_worktrees.len(), 1);
    finish_cleanup(&mut core);
    assert!(!first_path.exists() && !second_path.exists() && used_path.exists());
    assert_eq!(kept(&core.take_effects()), 1);
    core.terminals.close(&tab);
}

#[test]
fn マスターの_worktree_を消している間は_チャンネルを戻さない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    let channel = core.channels[0].id.clone();
    let master = core.channels[0].master.clone();
    assert!(core.archive_channel(0, &mut Shown::default()));
    core.cleaning_worktrees.insert(master.clone());
    let refused = core.restore_channel(&channel);
    assert!(matches!(refused, Err(RestoreRefusal::MasterCleaning(_))));
    assert!(core.channels.is_empty());
    core.cleaning_worktrees.clear();
    assert!(core.restore_channel(&channel).is_ok());
    assert_eq!(core.channels[0].master, master);
}

#[test]
fn チャンネルの_worktree_を消せなければ_名前を付けて_1_回だけ知らせる() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (first, first_path) = invite_with_worktree(&mut core, repo.path());
    let invited = core.try_invite_new_agent(0, None, Some("second".to_owned()));
    let second = invited.unwrap_or_else(|reason| panic!("{reason}")).index;
    crate::test_wait::until("worktree の用意", || {
        core.finish_worktree_prepares();
        core.preparing_worktrees.is_empty()
    });
    let second_path = core.agents[second].workspace.clone().unwrap();
    for path in [first_path, second_path] {
        git(repo.path(), &["worktree", "lock", path.to_str().unwrap()]);
    }
    let names = [first, second].map(|index| format!("@{}", core.agents[index].name));
    assert!(core.archive_channel(0, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    core.take_effects();
    tick_at(&mut core, 31.0);
    finish_cleanup(&mut core);
    tick_at(&mut core, 33.0);
    finish_cleanup(&mut core);
    let warnings: Vec<String> = core
        .take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Warning(text) => Some(text),
            _ => None,
        })
        .collect();
    let locked = core.l.t("worktree_cleanup_locked");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(&locked), "{warnings:?}");
    assert!(names.iter().all(|name| warnings[0].contains(name)));
}

#[test]
fn 自動の削除が失敗したら_名前と詳細を知らせる() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    std::fs::write(path.join(".git"), "壊れた内容\n").unwrap();
    let name = format!("@{}: ", core.agents[index].name);
    assert!(core.archive_agent(index, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    core.take_effects();
    tick_at(&mut core, 31.0);
    finish_cleanup(&mut core);
    let effects = core.take_effects();
    assert!(path.exists());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Failure(failure) if failure.key == "worktree_cleanup_failed"
                && failure.detail.starts_with(&name)
                && failure.detail.len() > name.len()
        )),
        "{effects:?}"
    );
}

#[test]
fn 自動で消せなかった_worktree_はやり直さない() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    let at = path.to_str().unwrap().to_owned();
    git(repo.path(), &["worktree", "lock", &at]);
    assert!(core.archive_agent(index, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    tick_at(&mut core, 31.0);
    finish_cleanup(&mut core);
    assert!(path.exists());
    git(repo.path(), &["worktree", "unlock", &at]);
    tick_at(&mut core, 100.0);
    assert!(core.cleaning_worktrees.is_empty() && path.exists());
}

#[test]
fn ほかのチャンネルが使っている_worktree_は自動で消さない() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (index, path) = invite_with_worktree(&mut core, repo.path());
    core.channels[0].workspace = Some(path.clone());
    core.save_channel(0);
    assert!(core.archive_agent(index, &mut Shown::default()));
    tick_at(&mut core, 0.0);
    core.take_effects();
    tick_at(&mut core, 31.0);
    finish_cleanup(&mut core);
    assert!(path.exists());
    let effects = core.take_effects();
    let kept = core.l.t("worktree_kept_in_use");
    let kept = kept.replace("{names}", &format!("@{}", core.agents[index].name));
    assert!(effects.contains(&Effect::Info(kept)), "{effects:?}");
}

#[test]
fn 古いアーカイブは_片付けを待つ間に残す設定へ変えたら_片付いても消さない() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    use crate::archive_retention::{Kind, Retention};
    for keep in [false, true] {
        let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (mut core, _) = core_with_agent(dir.path());
        let (index, path) = invite_with_worktree(&mut core, repo.path());
        let key = core.agents[index].key.clone();
        assert!(core.archive_agent(index, &mut Shown::default()));
        // 画面に読み込んでいるエージェントは消さないので、起動し直した形にする。
        core.agents.remove(index);
        core.settings.archive_retention = Some(Retention::Days30);
        core.prune_archives(crate::store::now_secs() + 31 * 24 * 60 * 60);
        assert!(core.cleaning_worktrees.contains(&key));
        assert!(core.pruning.contains_key(&(Kind::Agent, key.clone())));
        if keep {
            core.settings.archive_retention = Some(Retention::Never);
        }
        finish_cleanup(&mut core);
        crate::test_wait::until("アーカイブの削除", || {
            core.finish_archive_deletes();
            core.deleting.is_empty()
        });
        assert!(!path.exists());
        assert_eq!(core.archived_agents[&key].departed, !keep);
        let left = core.db.as_ref().unwrap().agent(&key).unwrap();
        assert_eq!(left.is_some_and(|agent| agent.archived), keep);
    }
}

/// 予約をファイルの DB に持つ、マスターが 1 人いるコア。
fn core_with_schedule(
    dir: &std::path::Path,
    replies: Vec<Reply>,
) -> (Core, Arc<Mutex<Vec<serde_json::Value>>>) {
    let (mut core, requests) = working_core(dir, replies);
    core.save_agent(0);
    core.scheduled = Scheduled::open(&db::path_in(dir)).unwrap();
    (core, requests)
}

/// アプリを開き直した形にします。
fn reopen_schedule(core: &mut Core, dir: &std::path::Path) {
    core.scheduled = Scheduled::open(&db::path_in(dir)).unwrap();
    core.schedule_cache = (u64::MAX, Default::default());
    core.schedule_checked = 0;
}

#[test]
fn 予約は_同じ秒に_2_回進めても_送った後に開き直しても_1_回だけ送る() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, requests) = core_with_schedule(dir.path(), vec![|_| text_reply("見ました")]);
    let key = core.agents[0].key.clone();
    let now = crate::store::now_secs();
    let shown = Shown::default();
    core.scheduled
        .add(&key, "見に行く", now + 10, By::Agent, now)
        .unwrap();
    core.tick(&shown, now + 9);
    assert!(!core.agents[0].busy);
    core.tick(&shown, now + 10);
    core.tick(&shown, now + 10);
    assert!(core.agents[0].busy);
    finish_work(&mut core);
    core.tick(&shown, now + 10);
    reopen_schedule(&mut core, dir.path());
    for secs in [now + 10, now + 11] {
        core.receive(&mut Shown::default());
        core.tick(&shown, secs);
        assert!(!core.agents[0].busy);
    }
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(core.scheduled.list(Some(&key)).is_empty());
}

#[test]
fn スリープや開き直しで過ぎた予約は_少しの遅れなら送り_大きく遅れたら_1_度だけ知らせる() {
    let late = crate::scheduled::LATE_SECS;
    for (reopened, delay, sent) in [
        (false, late, true),
        (true, late, true),
        (false, late + 1, false),
        (true, late + 1, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, _requests) =
            core_with_schedule(dir.path(), vec![|_| text_reply("見ました")]);
        let key = core.agents[0].key.clone();
        let now = crate::store::now_secs();
        let shown = Shown::default();
        core.scheduled
            .add(&key, "見に行く", now + 10, By::Agent, now)
            .unwrap();
        core.tick(&shown, now);
        if reopened {
            reopen_schedule(&mut core, dir.path());
        }
        // 間の秒を飛ばして進む。
        core.tick(&shown, now + 10 + delay);
        core.tick(&shown, now + 11 + delay);
        assert_eq!(core.agents[0].busy, sent, "{reopened} {delay}");
        let missed = core.agents[0].items.iter().filter(|item| {
            let kind = crate::store::NoticeKind::ScheduleMissed;
            matches!(item, ChatItem::Notice { kind: found, .. } if *found == kind)
        });
        assert_eq!(missed.count(), usize::from(!sent), "{reopened} {delay}");
    }
}

#[test]
fn 始められない予約は残り_始められるようになったら送る() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _requests) = core_with_schedule(dir.path(), vec![|_| text_reply("見ました")]);
    let key = core.agents[0].key.clone();
    let now = crate::store::now_secs();
    let shown = Shown::default();
    core.scheduled
        .add(&key, "見に行く", now + 10, By::Agent, now)
        .unwrap();
    let folder = core.agents[0].workspace.take();
    for secs in [now + 10, now + 11] {
        core.tick(&shown, secs);
        assert!(!core.agents[0].busy);
        assert_eq!(core.scheduled.list(Some(&key)).len(), 1);
    }
    core.agents[0].workspace = folder;
    core.tick(&shown, now + 12);
    assert!(core.agents[0].busy);
    assert!(core.scheduled.list(Some(&key)).is_empty());
}

#[test]
fn チャンネルが無い間は_予約を進めない() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _requests) = core_with_schedule(dir.path(), vec![|_| text_reply("見ました")]);
    let key = core.agents[0].key.clone();
    let now = crate::store::now_secs();
    core.scheduled
        .add(&key, "見に行く", now + 10, By::Agent, now)
        .unwrap();
    let channel = core.channels.remove(0);
    core.tick(&Shown::default(), now + 10);
    assert!(!core.agents[0].busy);
    core.channels.push(channel);
    core.tick(&Shown::default(), now + 10);
    assert!(core.agents[0].busy);
}

#[test]
fn 見ていたエージェントが閉じたら_続く出来事は移った先のチャンネルを見ているとみなす() {
    use crate::{provider::RemoteEnd, runtime::UiEvent};
    // 見ていた会話か、ほかの場所（チャンネルを見ていない）か。
    for viewed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, channel) = core_with_agent(dir.path());
        for _ in 0..2 {
            let index = core.add_agent(Some(dir.path().to_owned()), &channel);
            core.invite(0, index);
        }
        let member = core.agents[1].key.clone();
        core.agents[1]
            .tx
            .send(UiEvent::RemoteEnded(RemoteEnd::Archived))
            .unwrap();
        let (answer, mut reply) = tokio::sync::oneshot::channel();
        let request = crate::runtime::PostRequest {
            channel: "general".to_owned(),
            thread: None,
            quote: None,
            text: format!("@{} できました", core.user_name()),
            images: Vec::new(),
            files: Vec::new(),
            answer,
        };
        core.agents[2].tx.send(UiEvent::Post(request)).unwrap();
        let mut shown = Shown {
            conversation: viewed.then(|| member.clone()),
            ..Shown::default()
        };
        core.receive(&mut shown);
        assert!(core.agents[1].archived);
        assert!(!reply.try_recv().unwrap().is_error);
        // 移った先に届いた投稿は、見ているので知らせない。
        assert_eq!(core.notices.len(), usize::from(!viewed));
        let effects = core.take_effects();
        assert_eq!(
            effects.contains(&Effect::ChannelShown {
                channel: channel.clone(),
                unread: None,
            }),
            viewed
        );
        assert_eq!(shown.conversation, None);
        assert_eq!(
            shown.place.map(|place| place.channel),
            viewed.then_some(channel)
        );
        // 「元に戻す」には、アーカイブの前の位置を渡す。
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::AgentArchived { agent, position: Some(1), .. } if *agent == member
        )));
    }
}

thread_local! {
    /// 入れ替えの準備を頼まれた回数と、最後の「入れ替えた後に起動し直すか」。
    static UPGRADED: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((0, false)) };
    /// 起動し直しの準備を頼まれた回数。
    static RELAUNCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 入れ替えと起動し直しを、回数を数えるだけの関数に替えたコア。`busy` なら、マスターが作業中。
fn core_to_quit(dir: &std::path::Path, busy: bool) -> (Core, String) {
    UPGRADED.set((0, false));
    RELAUNCHED.set(0);
    let (mut core, _requests) = core_with_schedule(dir, Vec::new());
    core.upgrader = |_, relaunch| {
        UPGRADED.set((UPGRADED.get().0 + 1, relaunch));
        true
    };
    core.relauncher = || {
        RELAUNCHED.set(RELAUNCHED.get() + 1);
        true
    };
    let agent = &mut core.agents[0];
    agent.items.push(ChatItem::User("調べて".to_owned()));
    agent.busy = busy;
    agent.cancel = busy.then(|| crate::runtime::cancel_pair().0);
    let key = agent.key.clone();
    core.take_effects();
    (core, key)
}

/// コアが閉じるよう頼んだ回数。
fn closes(core: &mut Core) -> usize {
    let effects = core.take_effects().into_iter();
    effects
        .filter(|effect| *effect == Effect::CloseWindow)
        .count()
}

/// エディタに残っている、保存していない内容。
fn unsaved() -> Unsaved {
    [(PathBuf::from("draft.txt"), 1)].into()
}

/// 画面の代わりに、閉じる要求が通った後の処理を行います。
fn leave(core: &mut Core) {
    assert_eq!(core.request_quit(10.0, &Unsaved::new()), QuitAnswer::Ready);
    core.prepare_quit(&mut Shown::default());
    core.finish_quit();
    // 閉じる要求が重ねて届いても、もう一度は行わない。
    assert_eq!(
        core.request_quit(11.0, &Unsaved::new()),
        QuitAnswer::Leaving
    );
    core.finish_quit();
    assert_eq!(closes(core), 0);
}

fn update_resumes(core: &Core, key: &str) -> usize {
    let messages = core.scheduled.list(Some(key)).into_iter();
    messages.filter(|message| message.by == By::Update).count()
}

#[test]
fn 終了してよいと決めたら保存し_時刻の来た予約も届いた投稿も始めずに残す() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), false);
    let now = crate::store::now_secs();
    core.scheduled
        .add(&key, "見に行く", now + 10, By::Agent, now)
        .unwrap();
    // 削除を待っているスタンプは、閉じるときに本当に消す。
    core.settings.stamps.push(crate::stamp::Stamp {
        look: crate::stamp::Look::Image("a.png".to_owned()),
        name: "急ぎ".to_owned(),
        meaning: String::new(),
    });
    core.removing_stamps.push("急ぎ".to_owned());
    leave(&mut core);
    assert!(core.settings.stamps.is_empty());
    core.publish_with_images(
        0,
        Member::User,
        new_post("@claude お願い", None),
        &Shown::default(),
    );
    core.receive(&mut Shown::default());
    core.tick(&Shown::default(), now + 10);
    assert!(!core.agents[0].busy);
    assert_eq!(core.agents[0].inbox.len(), 1);
    assert_eq!(core.scheduled.list(Some(&key)).len(), 1);
    assert_eq!((UPGRADED.get().0, RELAUNCHED.get()), (0, 0));
    let saved = core.db.as_ref().unwrap().agent(&key).unwrap().unwrap();
    assert!(!saved.interrupted);
    let read = core.db.as_ref().unwrap().agent_conversation(&key).unwrap();
    assert_eq!(read.entries.len(), 1);
}

#[test]
fn 作業中に閉じるときは確認し_やめれば続け_止めて閉じれば途中で止まったと残す() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), true);
    // 何度聞いても、選ぶまでは閉じない。
    for _ in 0..2 {
        assert_eq!(core.request_quit(1.0, &Unsaved::new()), QuitAnswer::AskBusy);
    }
    core.abandon_quit();
    core.tick(&Shown::default(), crate::store::now_secs());
    assert!(core.agents[0].busy && !core.quit.leaving);
    assert_eq!(closes(&mut core), 0);
    // 「止めて閉じる」を選んだ。
    core.quit.busy_ok = true;
    leave(&mut core);
    let saved = core.db.as_ref().unwrap().agent(&key).unwrap().unwrap();
    assert!(saved.interrupted);
    assert_eq!(update_resumes(&core, &key), 0);
    assert_eq!((UPGRADED.get().0, RELAUNCHED.get()), (0, 0));
}

#[test]
fn 片付け中に閉じるときは_終わるか上限を過ぎるまで待ち_1_度だけ閉じるよう頼む() {
    let limit = CLEANUP_EXIT_WAIT.as_secs_f64();
    for finished in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, _) = core_to_quit(dir.path(), false);
        core.cleaning_worktrees.insert("coder".to_owned());
        assert_eq!(
            core.request_quit(1.0, &Unsaved::new()),
            QuitAnswer::WaitCleanup
        );
        let told = core.l.t("worktree_cleaning_quit");
        assert_eq!(core.take_effects(), [Effect::Info(told)]);
        let at = |now: f64| Shown {
            now,
            ..Shown::default()
        };
        let secs = crate::store::now_secs();
        core.tick(&at(limit), secs);
        assert_eq!(closes(&mut core), 0);
        assert!(core.take_wait().is_some());
        let end = if finished {
            core.cleaning_worktrees.clear();
            limit
        } else {
            1.0 + limit
        };
        core.tick(&at(end), secs + 1);
        core.tick(&at(end + 1.0), secs + 2);
        assert_eq!(closes(&mut core), 1, "{finished}");
        leave(&mut core);
    }
}

#[test]
fn 片付けを待つ間に重ねて閉じても_最初の上限まで待ち続け_1_度だけ閉じるよう頼む() {
    let limit = CLEANUP_EXIT_WAIT.as_secs_f64();
    for finished in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, _) = core_to_quit(dir.path(), false);
        core.cleaning_worktrees.insert("coder".to_owned());
        for now in [1.0, 2.0, limit] {
            assert_eq!(
                core.request_quit(now, &Unsaved::new()),
                QuitAnswer::WaitCleanup
            );
            // 最初の知らせはもう消えているかもしれないので、押すたびに知らせる。
            let told = core.l.t("worktree_cleaning_quit");
            assert_eq!(core.take_effects(), [Effect::Info(told)]);
        }
        // 上限は最初の要求から数え、押しても延びない。
        let shown = Shown {
            now: if finished { limit } else { 1.0 + limit },
            ..Shown::default()
        };
        if finished {
            core.cleaning_worktrees.clear();
        }
        let secs = crate::store::now_secs();
        core.tick(&shown, secs);
        core.tick(&shown, secs + 1);
        assert_eq!(closes(&mut core), 1, "{finished}");
        // 上限を過ぎた後は、片付けが残っていても閉じる。
        assert_eq!(!core.cleaning_worktrees.is_empty(), !finished);
        assert_eq!(
            core.request_quit(1.0 + limit, &Unsaved::new()),
            QuitAnswer::Ready
        );
    }
}

#[test]
fn 更新して閉じるときは_区切りで止めて続きを予約し_未保存で止まっても入れ替えは_1_度だけ() {
    use crate::{app_update::Updater, runtime::UiEvent};
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), true);
    core.settings.update_on_quit = true;
    core.updater = Some(Arc::new(Updater::ready_for_test("9.9.9")));
    let secs = crate::store::now_secs();
    let shown = Shown::default();
    assert_eq!(
        core.request_quit(1.0, &Unsaved::new()),
        QuitAnswer::WaitPause
    );
    core.tick(&shown, secs);
    assert_eq!(closes(&mut core), 0);
    // 区切りで止まったら、閉じるよう 1 度だけ頼む。
    core.agents[0].tx.send(UiEvent::Paused).unwrap();
    for n in 0..3 {
        core.receive(&mut Shown::default());
        core.tick(&shown, secs + n);
    }
    assert_eq!(closes(&mut core), 1);
    assert_eq!(update_resumes(&core, &key), 1);
    // 未保存のファイルで画面が止めた。待つ間も、続きを始めない。
    assert_eq!(core.request_quit(1.0, &unsaved()), QuitAnswer::AskUnsaved);
    core.receive(&mut Shown::default());
    core.tick(&shown, secs + 60);
    assert!(!core.agents[0].busy);
    // 保存した後に、もう一度閉じた。
    leave(&mut core);
    assert_eq!(UPGRADED.get(), (1, false));
    assert_eq!(RELAUNCHED.get(), 0);
    assert_eq!(update_resumes(&core, &key), 1);
}

#[test]
fn 起動し直しは_重ねて頼まれても_1_度だけで_やめれば行わず続きを送る() {
    use crate::{runtime::UiEvent, update_wait::AfterWait};
    let secs = crate::store::now_secs();
    // 作業中のエージェントがいなければ、すぐ閉じる。未保存で止まれば、もう一度頼める。
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_to_quit(dir.path(), false);
    core.begin_update_wait(0.0, AfterWait::Relaunch);
    core.begin_update_wait(0.0, AfterWait::Relaunch);
    assert_eq!(closes(&mut core), 1);
    assert_eq!(core.request_quit(1.0, &unsaved()), QuitAnswer::AskUnsaved);
    core.begin_update_wait(1.0, AfterWait::Relaunch);
    assert_eq!(closes(&mut core), 1);
    leave(&mut core);
    // 入れ替えるバージョンが無いので、同じアプリを開き直す。
    assert_eq!((UPGRADED.get().0, RELAUNCHED.get()), (0, 1));
    // 区切りを待つ間にやめた。止まっていたエージェントの続きは、このアプリで送る。
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), true);
    core.begin_update_wait(0.0, AfterWait::Relaunch);
    core.agents[0].tx.send(UiEvent::Paused).unwrap();
    core.receive(&mut Shown::default());
    core.cancel_update_wait();
    assert!(core.update_wait.is_none() && !core.update_relaunch);
    assert_eq!(update_resumes(&core, &key), 1);
    core.tick(&Shown::default(), secs + 60);
    assert!(core.agents[0].busy);
    assert_eq!(closes(&mut core), 0);
    assert_eq!((UPGRADED.get().0, RELAUNCHED.get()), (0, 0));
}

#[test]
fn 更新せずに止めて閉じたら_入れ替えず_続きの予約も残さない() {
    use crate::{app_update::Updater, runtime::UiEvent};
    let dir = tempfile::tempdir().unwrap();
    let (mut core, key) = core_to_quit(dir.path(), true);
    core.settings.update_on_quit = true;
    core.updater = Some(Arc::new(Updater::ready_for_test("9.9.9")));
    assert_eq!(
        core.request_quit(1.0, &Unsaved::new()),
        QuitAnswer::WaitPause
    );
    core.agents[0].tx.send(UiEvent::Paused).unwrap();
    core.receive(&mut Shown::default());
    core.quit_without_update();
    core.quit_without_update();
    assert_eq!(closes(&mut core), 1);
    leave(&mut core);
    assert_eq!((UPGRADED.get().0, RELAUNCHED.get()), (0, 0));
    assert_eq!(update_resumes(&core, &key), 0);
    let saved = core.db.as_ref().unwrap().agent(&key).unwrap().unwrap();
    assert!(saved.interrupted);
}

#[cfg(unix)]
#[test]
fn 終了したら_cli_と_monitor_とバックグラウンドのコマンドを残さない() {
    // 止めるのはこのプロセスが起動した物すべてなので、ほかのテストの分を止めないよう、別のプロセスで動かす。
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "core::tests::終了の停止の本体", "--ignored"])
        .env("TANACODE_QUIT_TEST_DIR", dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    for name in ["monitor", "command"] {
        let pid = std::fs::read_to_string(dir.path().join(name)).unwrap();
        let alive = std::process::Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap();
        assert!(!alive.status.success(), "{name} {pid}");
    }
}

#[cfg(unix)]
#[test]
#[ignore = "「終了したら_cli_と_monitor_とバックグラウンドのコマンドを残さない」が別のプロセスで動かす"]
fn 終了の停止の本体() {
    let dir = PathBuf::from(std::env::var_os("TANACODE_QUIT_TEST_DIR").unwrap());
    let (mut core, key) = core_to_quit(&dir, false);
    core.background.use_test_shell();
    core.background.set_wakes(core.scheduled.clone());
    let live = &core.agents[0].live;
    let (_, epoch) = live.take();
    live.put(crate::provider::LiveProcess::Test, epoch);
    {
        let _entered = core.rt.enter();
        let command = |name: &str| format!("echo $$ > {name}; while :; do sleep 0.1; done");
        core.background
            .start_monitor(&key, &command("monitor"), None, &dir, None)
            .unwrap();
        core.background
            .start(&key, &command("command"), None, &dir)
            .unwrap();
    }
    crate::test_wait::until("コマンドの開始", || {
        ["monitor", "command"].iter().all(|name| {
            std::fs::read_to_string(dir.join(name)).is_ok_and(|pid| !pid.trim().is_empty())
        })
    });
    leave(&mut core);
    core.shutdown();
    assert!(!core.agents[0].live.is_open());
    // コマンドを止めたことは、開き直したら届くよう予約に残す。
    let news = core.scheduled.list(Some(&key)).into_iter();
    assert_eq!(
        news.filter(|message| message.by == By::Background).count(),
        1
    );
}

#[test]
fn 作業中の確認が消えても_更新の待ち合わせから閉じに行っていれば_起動し直しをやめない() {
    use crate::{runtime::UiEvent, update_wait::AfterWait};
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_to_quit(dir.path(), true);
    assert_eq!(core.request_quit(1.0, &Unsaved::new()), QuitAnswer::AskBusy);
    core.begin_update_wait(2.0, AfterWait::Restart);
    core.agents[0].tx.send(UiEvent::Paused).unwrap();
    core.receive(&mut Shown::default());
    core.busy_ended();
    core.tick(&Shown::default(), crate::store::now_secs());
    core.busy_ended();
    assert_eq!(closes(&mut core), 1);
    leave(&mut core);
    assert_eq!(RELAUNCHED.get(), 1);
}

#[cfg(unix)]
#[test]
fn スマホの一覧は_バックグラウンドのコマンドの開始と終了で変わり_終了で画面を起こす() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let (mut core, _) = core_with_agent(dir.path());
    // ウィンドウが隠れていても進むのは、終了のときに画面を起こすから。
    let woken = Arc::new(AtomicUsize::new(0));
    let counted = woken.clone();
    core.background
        .set_repaint(crate::wake::Repaint::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
    core.background.use_test_shell();
    core.remote_app
        .link()
        .clients
        .fetch_add(1, Ordering::Relaxed);
    let key = core.agents[0].key.clone();
    let background = |core: &mut Core, now: f64| {
        core.publish_to_phone(&at(now));
        let list = core.remote_app.link().snapshot.borrow().list.clone();
        let list: serde_json::Value = serde_json::from_str(&list).unwrap();
        list["channels"][0]["agents"][0]["background"] == true
    };
    assert!(!background(&mut core, 10.0));
    let id = {
        let _entered = core.rt.enter();
        let command = "while :; do sleep 0.1; done";
        core.background
            .start(&key, command, None, dir.path())
            .unwrap()
    };
    assert!(background(&mut core, 20.0));
    let before = woken.load(Ordering::SeqCst);
    core.background.stop(&id);
    crate::test_wait::until("コマンドの終了", || {
        core.background.running_count(&key) == 0 && woken.load(Ordering::SeqCst) > before
    });
    assert!(!background(&mut core, 30.0));
}

#[test]
fn スマホへの公開は_画面が無くても進み_間を空け_つながっていなければ出さない() {
    use crate::remote_app::{PhonePlace, Snapshot};
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_agent(dir.path());
    let link = core.remote_app.link();
    let published = |core: &Core| (**core.remote_app.link().snapshot.borrow()).clone();
    core.publish_to_phone(&at(0.0));
    assert_eq!(published(&core), Snapshot::default());
    // つながったら、開いているチャンネルと一覧を出す。
    link.clients.fetch_add(1, Ordering::Relaxed);
    let place = PhonePlace::Channel(channel).key();
    link.viewing
        .update(1, |seen| seen.agent = Some(place.clone()));
    core.publish_to_phone(&at(10.0));
    let first = published(&core);
    assert!(first.conversations.contains_key(&place) && !first.list.is_empty());
    core.take_wait();
    // 間が短ければ作り直さず、残りの時間の後に進める。
    let post = new_post("新しい投稿", None);
    core.publish_with_images(0, Member::User, post, &Shown::default());
    let soon = 10.0 + REMOTE_PUBLISH_GAP / 2.0;
    core.publish_to_phone(&at(soon));
    assert_eq!(published(&core), first);
    let wait = core.take_wait().unwrap().as_secs_f64();
    assert!(wait <= REMOTE_PUBLISH_GAP / 2.0 + 0.001, "{wait}");
    core.publish_to_phone(&at(10.0 + REMOTE_PUBLISH_GAP));
    assert!(
        published(&core).conversations[&place]
            .full()
            .contains("新しい投稿")
    );
    // 切れたら、先に作った一覧を外し、その後は出さない。
    link.clients.store(0, Ordering::Relaxed);
    core.publish_to_phone(&at(20.0));
    let left = published(&core);
    assert!(left.list_depths.is_empty());
    core.channels[0].name = "変えた名前".to_owned();
    core.publish_to_phone(&at(30.0));
    assert_eq!(published(&core), left);
}

#[test]
fn スマホが開いた場所の前の投稿を読み足せなければ_待ちを外してから_1_度だけ伝える() {
    use crate::channel_summary::{ChunkCounts, SUMMARY_CHUNK};
    use crate::remote_app::PhonePlace;
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_agent(dir.path());
    for number in 0..SUMMARY_CHUNK + 5 {
        core.add_post(0, post(Member::User, &format!("投稿 {number}"), None));
    }
    core.save_channel(0);
    let held = &mut core.channels[0];
    let older = ChunkCounts::scan(0, &held.posts.items()[..SUMMARY_CHUNK]);
    held.shrink(SUMMARY_CHUNK, vec![older]);
    // データベースのファイルが無ければ、読む依頼は失敗する。
    core.window = Worker::new(None);
    let link = core.remote_app.link();
    link.clients.fetch_add(1, Ordering::Relaxed);
    let place = PhonePlace::Channel(channel.clone()).key();
    link.viewing.update(1, |seen| seen.agent = Some(place));
    let failures = |core: &mut Core| {
        core.take_effects()
            .into_iter()
            .filter(|effect| matches!(effect, Effect::Channels(ChannelsEffect::WidenFailed { channel: id, .. }) if *id == channel))
            .count()
    };
    core.take_effects();
    core.publish_to_phone(&at(10.0));
    assert_eq!(core.window_wants, []);
    assert_eq!(failures(&mut core), 1);
    // すぐには依頼し直さない。
    core.publish_to_phone(&at(10.0 + REMOTE_PUBLISH_GAP));
    assert_eq!(core.window_wants, []);
    assert_eq!(failures(&mut core), 0);
}

#[test]
fn スマホからの投稿と予約は_画面が無くても進み_送り直しても_1_回だけ() {
    use crate::remote_app as ra;
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_channel(dir.path());
    let place = format!("channel:{channel}");
    let send = |core: &mut Core, token: &str| {
        let message = serde_json::json!({ "agent": place, "text": "画面なし", "token": token, "inserted": [] });
        let (sender, mut outcome) = tokio::sync::oneshot::channel();
        let request = ra::parse_request(&message).unwrap().answered_to(sender);
        core.apply_remote_command(ra::Command::Send(request), &mut Shown::default());
        outcome.try_recv().unwrap()
    };
    for (token, posts) in [("a", 1), ("a", 1), ("b", 2)] {
        assert_eq!(send(&mut core, token), ra::SendOutcome::Started);
        assert_eq!(core.channels[0].posts.len(), posts);
    }
    assert_eq!(stored(dir.path()).posts.len(), 2);
    let ask = |core: &mut Core, message: serde_json::Value| {
        let (sender, mut answer) = tokio::sync::oneshot::channel();
        let command = ra::parse_screen_command(&message, ra::Answer::to(sender)).unwrap();
        core.apply_remote_command(command, &mut Shown::default());
        answer.try_recv().unwrap()
    };
    let add = serde_json::json!({ "kind": "schedule_add", "agent": place, "text": "予約",
        "inserted": [], "at": 4_000_000_000_u64 });
    let done = serde_json::json!({ "state": "done" });
    assert_eq!(ask(&mut core, add), done);
    assert_eq!(core.scheduled.posts(Some(&channel)).len(), 1);
    let open = serde_json::json!({ "kind": "settings_open" });
    assert_eq!(ask(&mut core, open)["state"], "ready");
}

/// スマホからの操作を 1 つ行い、返事の `state` を返す。
fn phone_state(core: &mut Core, message: serde_json::Value) -> serde_json::Value {
    use crate::remote_app as ra;
    let (sender, mut answer) = tokio::sync::oneshot::channel();
    let command = ra::parse_screen_command(&message, ra::Answer::to(sender)).unwrap();
    core.apply_remote_command(command, &mut Shown::default());
    answer.try_recv().unwrap()["state"].clone()
}

/// メンバーとチャンネルのどちらをアーカイブしても、Mac からの操作と同じ後始末をする。
#[cfg(unix)]
#[test]
fn スマホからのアーカイブでも_cli_と_monitor_を止め_再開の予約を取り消す() {
    for whole in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, channel) = core_with_agent(dir.path());
        let member = core.add_agent(Some(dir.path().to_owned()), &channel);
        core.invite(0, member);
        let key = core.agents[member].key.clone();
        let (monitor, command) = keep_running(&mut core, member, dir.path());
        let now = crate::store::now_secs();
        for by in [By::UsageLimit, By::Update, By::Resume] {
            let added = core.scheduled.add(&key, "続けて", now + 600, by, now);
            added.unwrap();
        }
        let archive = if whole {
            serde_json::json!({ "kind": "channel_archive", "channel": channel })
        } else {
            serde_json::json!({ "kind": "agent_archive", "agent": key })
        };
        // 作業中なら断り、何も止めない。
        core.agents[member].busy = true;
        assert_eq!(phone_state(&mut core, archive.clone()), "refused");
        core.agents[member].busy = false;
        assert!(core.agents[member].live.is_open() && core.background.is_running(&monitor));
        assert_eq!(core.scheduled.list(Some(&key)).len(), 3);

        assert_eq!(phone_state(&mut core, archive.clone()), "done");
        assert_eq!(phone_state(&mut core, archive), "gone");
        let agent = &core.agents[member];
        assert!(agent.archived && !agent.live.is_open());
        assert_eq!(agent.mcp.running_count(), 0);
        crate::test_wait::until("monitor の終了", || {
            !core.background.is_running(&monitor)
        });
        assert!(core.background.is_running(&command));
        let left = core.scheduled.list(Some(&key)).into_iter();
        assert_eq!(left.filter(|left| left.by != By::Background).count(), 0);
        assert_eq!(core.channels.is_empty(), whole);
        core.background.stop_agent(&key);
    }
}

/// 段階 4 の終わりの条件。画面を作らず、`Core::step` だけで、スマホの一覧、送信、予約、終了が進む。
#[test]
fn 画面が無くても_step_だけでスマホの一覧と送信と予約と終了が進む() {
    use crate::remote_app::{self as ra, PhonePlace};
    let dir = tempfile::tempdir().unwrap();
    let (mut core, channel) = core_with_channel(dir.path());
    let link = core.remote_app.link();
    link.clients
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let place = PhonePlace::Channel(channel.clone()).key();
    link.viewing
        .update(1, |seen| seen.agent = Some(place.clone()));
    let published = || link.snapshot.borrow().conversations[&place].full().clone();
    let secs = crate::store::now_secs();
    // 一覧と、開いているチャンネル。
    core.step(screen(at(10.0)), secs);
    assert!(link.snapshot.borrow().list.contains("general"));
    assert!(!published().contains("画面なし"));
    // 送信。同じ回のうちに、返事と公開まで済む（公開の間隔を待たない）。
    let send = |text: &str| {
        let message =
            serde_json::json!({ "agent": place, "text": text, "token": text, "inserted": [] });
        let (sender, outcome) = tokio::sync::oneshot::channel();
        let request = ra::parse_request(&message).unwrap().answered_to(sender);
        link.commands.send(ra::Command::Send(request)).unwrap();
        outcome
    };
    let mut sent = send("画面なし");
    core.step(screen(at(10.1)), secs);
    assert_eq!(sent.try_recv().unwrap(), ra::SendOutcome::Started);
    assert!(published().contains("画面なし"));
    // 予約は、時刻が来たら投稿になる。
    let due = secs + 60;
    let message = serde_json::json!({ "kind": "schedule_add", "agent": place, "text": "時刻の投稿",
        "inserted": [], "at": due });
    let (sender, mut added) = tokio::sync::oneshot::channel();
    let command = ra::parse_screen_command(&message, ra::Answer::to(sender)).unwrap();
    link.commands.send(command).unwrap();
    core.step(screen(at(11.0)), secs);
    assert_eq!(added.try_recv().unwrap()["state"], "done");
    assert_eq!(core.channels[0].posts.len(), 1);
    core.step(screen(at(12.0)), due);
    assert_eq!(core.channels[0].posts.len(), 2);
    core.step(screen(at(13.0)), due);
    assert!(published().contains("時刻の投稿"));
    // 終了してよいと決めたら、その後に届いた操作は行わない。
    let close = |now: f64| Screen {
        close: Some(Default::default()),
        ..screen(at(now))
    };
    assert_eq!(core.step(close(14.0), due).quit, Some(QuitAnswer::Ready));
    let mut late = send("終了の後");
    let stepped = core.step(close(15.0), due);
    assert_eq!(stepped.quit, Some(QuitAnswer::Leaving));
    assert!(late.try_recv().is_err());
    assert_eq!(core.channels[0].posts.len(), 2);
}

/// `Core::step` の途中でチャンネルをアーカイブしても、続く既読と公開が、移った先の場所で決まる。
#[test]
fn チャンネルをアーカイブしたら_見ている場所もコアが移す() {
    let place = |channel: &str| ViewedPlace {
        channel: channel.to_owned(),
        thread: None,
    };
    // 出している物、アーカイブするチャンネル、ウィンドウが前面にあるか、表示が移るか。
    for (viewing, closing, focused, moves) in [
        ("first", 0, true, true),
        ("first", 0, false, true),
        ("first", 1, true, false),
        ("agent", 0, true, true),
        ("inbox", 0, true, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, first) = core_with_agent(dir.path());
        let second = Channel::new("second".to_owned(), "other".to_owned());
        let ids = [first.clone(), second.id.clone()];
        core.channels.push(second);
        core.viewing.focused = focused;
        let agent = core.agents[0].key.clone();
        let screen = (viewing == "first").then(|| ViewedPlace {
            thread: Some("root".to_owned()),
            ..place(&first)
        });
        let mut shown = Shown {
            place: screen.clone().filter(|_| focused),
            screen,
            conversation: (viewing == "agent").then_some(agent),
            ..Shown::default()
        };
        let before = shown.screen.clone();
        core.take_effects();
        assert!(core.archive_channel(closing, &mut shown));
        let case = format!("{viewing} {closing} {focused}");
        let left = &ids[1 - closing];
        let moved = Effect::ChannelShown {
            channel: left.clone(),
            unread: None,
        };
        assert_eq!(core.take_effects().contains(&moved), moves, "{case}");
        let expected = if moves { Some(place(left)) } else { before };
        assert_eq!(shown.screen, expected, "{case}");
        assert_eq!(shown.place, expected.filter(|_| focused), "{case}");
        assert_eq!(shown.conversation, None, "{case}");
        // 最後の 1 つを閉じたら、最初の案内に戻る。
        assert!(core.archive_channel(0, &mut shown));
        assert!(core.take_effects().contains(&Effect::ChannelsGone));
        assert_eq!((shown.screen, shown.place), (None, None), "{case}");
    }
}

/// 専用の worktree を持つメンバー 2 人ごとアーカイブし、起動し直した形にしたチャンネル。ID と worktree を返します。
fn archived_with_two_worktrees(core: &mut Core, repo: &std::path::Path) -> (String, [PathBuf; 2]) {
    let (_, first) = invite_with_worktree(core, repo);
    let invited = core.try_invite_new_agent(0, None, Some("second".to_owned()));
    let second = invited.unwrap_or_else(|reason| panic!("{reason}")).index;
    crate::test_wait::until("worktree の用意", || {
        core.finish_worktree_prepares();
        core.preparing_worktrees.is_empty()
    });
    let second = core.agents[second].workspace.clone().unwrap();
    let channel = core.channels[0].id.clone();
    assert!(core.archive_channel(0, &mut Shown::default()));
    // 画面に読み込んでいるエージェントは消さない。
    core.agents.clear();
    core.settings.archive_retention = Some(crate::archive_retention::Retention::Days30);
    core.take_effects();
    (channel, [first, second])
}

/// 31 日後の時刻で古いアーカイブを消し、終わるまで待つ。
fn prune_to_end(core: &mut Core) -> Option<crate::archive_retention::Round> {
    core.prune_archives(crate::store::now_secs() + 31 * 24 * 60 * 60);
    finish_prune(core)
}

fn finish_prune(core: &mut Core) -> Option<crate::archive_retention::Round> {
    finish_cleanup(core);
    crate::test_wait::until("アーカイブの削除", || {
        core.finish_archive_deletes();
        core.deleting.is_empty()
    });
    core.last_prune_report.take()
}

#[test]
fn 古いアーカイブの_worktree_は_1_つずつ消し_失敗しても残りを消して次の回に試す() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    use crate::archive_retention::Round;
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (channel, [first, second]) = archived_with_two_worktrees(&mut core, repo.path());
    let at = first.to_str().unwrap();
    git(repo.path(), &["worktree", "lock", at]);
    // ほかの片付けが終わるまでは、どれも始めない。
    let turn = core.worktree_turn.clone();
    let busy = turn.try_lock().unwrap();
    core.prune_archives(crate::store::now_secs() + 31 * 24 * 60 * 60);
    assert_eq!(core.cleaning_worktrees.len(), 2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(core.worktree_cleanups.1.try_recv().is_err());
    assert!(first.exists() && second.exists());
    drop(busy);
    // 片方を消せなくても、もう片方は消す。チャンネルは残す。
    let round = finish_prune(&mut core);
    assert!(first.exists() && !second.exists());
    let kept = Round {
        worktree_failed: 1,
        ..Round::default()
    };
    assert_eq!(round, Some(kept));
    let archived = |core: &Core| {
        let channels = core.db.as_ref().unwrap().archived_channels().unwrap();
        channels.iter().any(|(_, id, _)| *id == channel)
    };
    assert!(archived(&core));
    // 次の回は、残った分だけを片付けて、チャンネルも消す。
    git(repo.path(), &["worktree", "unlock", at]);
    let deleted = Round {
        deleted: 1,
        ..Round::default()
    };
    assert_eq!(prune_to_end(&mut core), Some(deleted));
    assert!(!first.exists() && !archived(&core));
    // git の記録とブランチも残らない。
    let list = git(repo.path(), &["worktree", "list", "--porcelain"]);
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
    let branches = git(repo.path(), &["branch", "--list", "tanacode/*"]);
    assert!(branches.is_empty(), "{branches}");
}

#[test]
fn アプリを閉じるときは_順番を待つ古いアーカイブの_worktree_を残し_やめれば次の回に消す() {
    if !crate::worktree::tests::git_available() {
        return;
    }
    let (dir, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut core, _) = core_with_agent(dir.path());
    let (channel, paths) = archived_with_two_worktrees(&mut core, repo.path());
    let turn = core.worktree_turn.clone();
    let busy = turn.try_lock().unwrap();
    core.prune_archives(crate::store::now_secs() + 31 * 24 * 60 * 60);
    let answer = core.request_quit(0.0, &Unsaved::new());
    assert_eq!(answer, QuitAnswer::WaitCleanup);
    drop(busy);
    finish_prune(&mut core);
    assert!(paths.iter().all(|path| path.exists()));
    assert!(!core.background_cleaning());
    let channels = core.db.as_ref().unwrap().archived_channels().unwrap();
    assert!(channels.iter().any(|(_, id, _)| *id == channel));
    core.abandon_quit();
    let round = prune_to_end(&mut core).unwrap();
    assert_eq!((round.deleted, round.worktree_failed), (1, 0));
    assert!(paths.iter().all(|path| !path.exists()));
}
