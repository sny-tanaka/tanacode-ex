//! チャンネルとスレッドの画面のテスト。

use super::super::thread_work_tests::{app, harness};
use super::composer::ComposerKey;
use super::*;
use crate::attachment::Image;
use crate::notice::NotificationKind;
use crate::post_window::{BasePrefix, BuildJob, Built};
use egui_kittest::{Harness, kittest::Queryable};
use std::time::Duration;

/// 操作を頼み、画面への依頼もその場で反映する。
fn ask(app: &mut TanacodeApp, command: ChannelsCommand) {
    app.update_public();
    app.request(Command::Channels(command));
    app.show_effects();
}

#[test]
fn 投稿した後に古い一覧から予約を取り消しても_文は入力欄に戻さない() {
    let (mut app, _, _dir) = app();
    let secs = store::now_secs();
    app.channel_input = "あとで送る文".to_owned();
    app.schedule_post(false, secs + 600);
    let scheduled = app.core.scheduled.posts(None)[0].clone();
    app.scheduled_posts_tick(secs + 601, 0.0);
    let posted = |app: &TanacodeApp| {
        let posts = &app.core.channels[0].posts;
        posts
            .iter()
            .filter(|post| post.text == "あとで送る文")
            .count()
    };
    assert_eq!(posted(&app), 1);
    app.channel_input = "書きかけ".to_owned();
    app.cancel_scheduled_post(0, &scheduled);
    assert_eq!(app.channel_input, "書きかけ");
    assert_eq!(posted(&app), 1);
}

#[test]
fn 予約の取り消しを続けて頼んでも_文は一度だけ戻す() {
    let (mut app, _, _dir) = app();
    app.channel_input = "あとで送る文".to_owned();
    app.schedule_post(false, store::now_secs() + 600);
    let scheduled = app.core.scheduled.posts(None)[0].clone();
    app.cancel_scheduled_post(0, &scheduled);
    app.cancel_scheduled_post(0, &scheduled);
    assert_eq!(app.channel_input, "あとで送る文");
}

#[test]
fn 編集を保存できなければ_編集を続けられるよう欄を残す() {
    let (mut app, [first, second], _dir) = app();
    let save = |app: &mut TanacodeApp, post: &str, text: &str| {
        app.editing_post = Some(post.to_owned());
        let action = PostAction::SaveEdit {
            post: post.to_owned(),
            text: text.to_owned(),
        };
        app.post_action(0, action, 0.0);
    };
    let told = |app: &TanacodeApp, text: &str| app.toasts.texts().contains(&text);
    let empty = app.public.l.t("edit_empty");
    assert!(!told(&app, &empty));
    save(&mut app, &first, "  ");
    assert!(told(&app, &empty), "{:?}", app.toasts.texts());
    assert_eq!(app.editing_post.as_ref(), Some(&first));
    assert_eq!(app.core.channels[0].find(&first).unwrap().text, "1 つ目");
    // 編集している間に、ほかの所で投稿が削除された
    app.core.channels[0].delete(&second, &Member::User).unwrap();
    save(&mut app, &second, "編集した文");
    assert_eq!(app.editing_post.as_ref(), Some(&second));
    assert!(app.core.channels[0].find(&second).unwrap().deleted());
    let gone = app.public.l.t("post_gone");
    assert!(told(&app, &gone), "{:?}", app.toasts.texts());
}

#[test]
fn 右下の知らせを閉じると_その_1_件だけが消える() {
    let (mut app, _, _dir) = app();
    for text in ["古い知らせ", "新しい知らせ"] {
        let place = (None, "#general".to_owned());
        let notice = app
            .core
            .new_notice(0, place, &Member::User, text, NotificationKind::Reminder);
        app.core.push_notice(notice);
    }
    let dismiss = app.public.l.t("dismiss_notice");
    let mut harness = harness(app);
    // 新しい知らせは下に出る
    let buttons = harness.get_all_by_label(&dismiss);
    let newest = buttons
        .max_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
        .unwrap();
    newest.click();
    harness.run_steps(3);
    let notices = &harness.state().core.notices;
    let left: Vec<&str> = notices.iter().map(|notice| notice.text.as_str()).collect();
    assert_eq!(left, ["古い知らせ"]);
}

/// 下書きをデータベースに書く画面。
fn saving_app() -> (TanacodeApp, [String; 2], [tempfile::TempDir; 2]) {
    let (mut app, posts, dir) = app();
    let data = tempfile::tempdir().unwrap();
    app.core.db = Some(Db::open(&data.path().join("tanacode.db")).unwrap());
    app.save_channel(0);
    app.update_public();
    (app, posts, [dir, data])
}

/// データベースに書いた下書きの文。
fn drafts(app: &TanacodeApp) -> Vec<String> {
    let drafts = app.core.db.as_ref().unwrap().load_drafts().unwrap();
    drafts.into_iter().map(|draft| draft.text).collect()
}

/// 画面から取り出した投稿が届く前に、チャンネルがアーカイブか削除された様子にする。
fn close_first_channel(app: &mut TanacodeApp, deleted: bool) -> String {
    let channel = app.core.channels.remove(0);
    if deleted {
        app.core.deleted_channels.insert(channel.id.clone());
    }
    channel.id
}

/// チャンネル直下の欄に、文、貼り付けのチップ、画像、引用を入れる。画像の保存先は `store`。
fn fill_input(app: &mut TanacodeApp, store: &Path, quoted: &str) -> ComposerKey {
    app.core.post_images_dir = Some(store.to_path_buf());
    app.update_public();
    let key = ComposerKey::Channel(app.core.channels[0].id.clone());
    app.channel_input = "送る文".to_owned();
    app.add_pastes(&key, vec!["チップ".to_owned()]);
    let image = Image {
        name: "絵.png".to_owned(),
        media_type: "image/png",
        data: b"\x89PNG\r\n\x1a\nxx".to_vec(),
    };
    app.attachments.insert(key.clone(), vec![image.into()]);
    let quote = PostQuote::whole(quoted.to_owned());
    app.quotes.insert(key.clone(), quote);
    key
}

/// 欄（`key`）にある、文のほかの物: 貼り付けのチップ、画像の名前、引用した投稿。
fn beside_text(app: &TanacodeApp, key: &ComposerKey) -> (Vec<String>, Vec<String>, Vec<String>) {
    let images = app.attachments.get(key).into_iter().flatten();
    let quote = app.quotes.get(key).into_iter();
    (
        app.pastes.get(key).cloned().unwrap_or_default(),
        images
            .map(|item| item.image().unwrap().name.clone())
            .collect(),
        quote.map(|quote| quote.post.clone()).collect(),
    )
}

#[test]
fn 届く前にチャンネルをアーカイブしたら_投稿も予約も断って下書きに戻し_削除したら戻さない() {
    for deleted in [false, true] {
        for scheduled in [false, true] {
            let (mut app, [first, _], _dirs) = saving_app();
            let store = tempfile::tempdir().unwrap();
            let key = fill_input(&mut app, store.path(), &first);
            let before = beside_text(&app, &key);
            let (_, place, written) = app.take_written(false).unwrap();
            assert_eq!(beside_text(&app, &key), Default::default());
            let id = close_first_channel(&mut app, deleted);
            let written = Box::new(written);
            let command = if scheduled {
                let at = store::now_secs() + 600;
                ChannelsCommand::SchedulePost { place, written, at }
            } else {
                ChannelsCommand::Publish { place, written }
            };
            ask(&mut app, command);
            // 断られても控えは外れ、同じ欄から続けて投稿できる。
            assert!(app.in_flight.is_empty());
            let case = format!("削除 {deleted}、予約 {scheduled}");
            assert!(app.core.scheduled.posts(None).is_empty(), "{case}");
            assert_eq!(app.last_error, app.public.l.t("channel_gone"), "{case}");
            let expected: &[&str] = if deleted { &[] } else { &["送る文"] };
            assert_eq!(drafts(&app), expected, "{case} {id}");
            let expected = if deleted { Default::default() } else { before };
            assert_eq!(beside_text(&app, &key), expected, "{case}");
        }
    }
}

#[test]
fn 届くまでに時刻が過ぎた予約は断り_書いた物を一度だけ戻して_置いた画像を残さない() {
    let (mut app, [first, _], _dirs) = saving_app();
    let store = tempfile::tempdir().unwrap();
    let key = fill_input(&mut app, store.path(), &first);
    let before = beside_text(&app, &key);
    let (_, place, written) = app.take_written(false).unwrap();
    let command = ChannelsCommand::SchedulePost {
        place,
        written: Box::new(written),
        at: store::now_secs() - 1,
    };
    ask(&mut app, command);
    assert_eq!(app.last_error, app.public.l.t("schedule_past"));
    assert!(app.core.scheduled.posts(None).is_empty());
    assert_eq!(app.channel_input, "送る文");
    assert_eq!(beside_text(&app, &key), before);
    assert_eq!(drafts(&app), ["送る文"]);
    let files = std::fs::read_dir(store.path()).unwrap();
    let names: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
    let is_draft = |name: &std::ffi::OsString| name.to_string_lossy().starts_with("draft-");
    assert!(names.len() == 1 && is_draft(&names[0]), "{names:?}");
}

#[test]
fn チャンネルが開いていなければ_予約の取り消しは断り_予約を残す() {
    for deleted in [false, true] {
        let (mut app, _, _dirs) = saving_app();
        app.channel_input = "あとで送る文".to_owned();
        app.schedule_post(false, store::now_secs() + 600);
        let id = app.core.scheduled.posts(None)[0].id.clone();
        close_first_channel(&mut app, deleted);
        let command = ChannelsCommand::CancelScheduledPost {
            id: id.clone(),
            root: None,
            attached: 0,
        };
        ask(&mut app, command);
        assert!(app.core.scheduled.get_post(&id).is_some());
        assert_eq!(app.last_error, app.public.l.t("channel_gone"));
        assert!(drafts(&app).is_empty());
    }
}

#[test]
fn 投稿すると_次のフレームで画面に出て_下書きも消える() {
    let (mut app, _, _dirs) = saving_app();
    app.channel_input = "送る文".to_owned();
    app.save_drafts();
    assert_eq!(drafts(&app), ["送る文"]);
    let mut harness = frames(app);
    harness.run_steps(2);
    let app = harness.state_mut();
    app.publish_input(false);
    // 欄はすぐに空くが、投稿できたと分かるまで、下書きは残す（途中で落ちても文を失わない）。
    assert_eq!(app.channel_input, "");
    assert_eq!(drafts(app), ["送る文"]);
    let posted = |app: &TanacodeApp| {
        let posts = &app.public.channels[0].posts;
        posts.iter().filter(|post| post.text == "送る文").count()
    };
    assert_eq!(posted(app), 0);
    harness.run_steps(1);
    assert_eq!(posted(harness.state()), 1);
    assert!(drafts(harness.state()).is_empty());
}

#[test]
fn 断って戻すまでに引用の元が削除されたら_引用した所を落として戻す() {
    for deleted in [false, true] {
        let (mut app, [first, _], _dirs) = saving_app();
        let store = tempfile::tempdir().unwrap();
        let key = fill_input(&mut app, store.path(), &first);
        let part = crate::part::Part::find(&crate::part::shown("1 つ目", false), "目");
        assert!(part.is_some());
        app.quotes.get_mut(&key).unwrap().part = part;
        let (_, place, written) = app.take_written(false).unwrap();
        if deleted {
            app.core.channels[0].delete(&first, &Member::User).unwrap();
        }
        let command = ChannelsCommand::SchedulePost {
            place,
            written: Box::new(written),
            at: store::now_secs() - 1,
        };
        ask(&mut app, command);
        // 引用そのものは、「削除された投稿」として残す。
        let quote = &app.quotes[&key];
        assert_eq!(quote.post, first);
        assert_eq!(quote.part, if deleted { None } else { part });
    }
}

#[test]
fn 投稿の結果を待つ間は次を受けず_その間に書いた文は残す() {
    for refused in [false, true] {
        let (mut app, _, _dirs) = saving_app();
        app.channel_input = "1 つ目".to_owned();
        let (_, place, written) = app.take_written(false).unwrap();
        if refused {
            close_first_channel(&mut app, false);
        }
        // 結果が届く前に次の文を書いて、投稿も予約も頼んだ。
        app.channel_input = "次の文".to_owned();
        app.update_public();
        app.publish_input(false);
        app.schedule_post_input(false, store::now_secs() + 600);
        assert_eq!(app.channel_input, "次の文");
        assert!(app.core.scheduled.posts(None).is_empty());
        let written = Box::new(written);
        ask(&mut app, ChannelsCommand::Publish { place, written });
        assert!(app.in_flight.is_empty());
        let left = if refused {
            "1 つ目\n次の文"
        } else {
            "次の文"
        };
        assert_eq!(app.channel_input, left);
        assert_eq!(drafts(&app), [left]);
        if !refused {
            app.post(false, 1.0);
            let posts = app.core.channels[0].posts.iter().rev().take(2);
            let texts: Vec<&str> = posts.map(|post| post.text.as_str()).collect();
            assert_eq!(texts, ["次の文", "1 つ目"]);
        }
    }
}

#[test]
fn 削除した投稿には_後で見るもリマインダーもリアクションも付けない() {
    let (mut app, [first, _], _dir) = app();
    app.core.channels[0].delete(&first, &Member::User).unwrap();
    let channel = app.core.channels[0].id.clone();
    let stamp = app.public.stamps()[0].name.clone();
    let commands = [
        ChannelsCommand::SavePost {
            channel: channel.clone(),
            post: first.clone(),
        },
        ChannelsCommand::RemindPost {
            channel: channel.clone(),
            post: first.clone(),
            at: Some(store::now_secs() + 600),
        },
        ChannelsCommand::React {
            channel,
            post: first.clone(),
            stamp,
            on: true,
        },
    ];
    for command in commands {
        app.last_error.clear();
        ask(&mut app, command);
        assert_eq!(app.last_error, app.public.l.t("post_gone"));
    }
    assert!(app.core.saved.get(&first).is_none());
    assert!(app.core.channels[0].posts[0].reactions.is_empty());
}

#[test]
fn 開いてすぐ別のチャンネルへ移っても_既読は一番下を描いた場所だけ進む() {
    let (mut app, _, dir) = app();
    let draft = ChannelDraft {
        name: "other".to_owned(),
        workspace: Some(dir.path().to_path_buf()),
        ..ChannelDraft::default()
    };
    app.make_channel(&draft).unwrap();
    let author = Member::Agent(app.core.agents[1].key.clone());
    let ids = [0, 1].map(|index| {
        app.core.channels[index].post(author.clone(), "新着".to_owned(), None, vec![])
    });
    app.update_public();
    app.select_channel(1);
    app.select_channel(0);
    let marks = |app: &TanacodeApp| {
        [0, 1].map(|index| {
            let mark = app.core.channels[index].read.get(channel::ReadPlace::Top);
            mark.map(str::to_owned)
        })
    };
    let before = marks(&app);
    assert_ne!(before[0].as_ref(), Some(&ids[0]));
    let mut harness = frames(app);
    harness.run_steps(6);
    // 描いた 0 番だけが最後まで進み、開いただけの 1 番は動かない。
    assert_eq!(
        marks(harness.state()),
        [Some(ids[0].clone()), before[1].clone()]
    );
}

#[test]
fn 範囲を広げた答えは_同じ回の既読より先に反映し_画面への依頼も先頭に並ぶ() {
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = crate::app::tests::store_with_mixed(dir.path(), data.path(), 900);
    app.open_thread("p-504".to_owned());
    let unread = app.thread_line.as_ref().map(|line| line.post.clone());
    assert!(unread.is_some());
    app.close_thread();
    crate::app::tests::shrink_app(&mut app, 800);
    app.update_public();
    app.open_thread("p-504".to_owned());
    let channel = app.core.channels[0].id.clone();
    // 読み込みの答えが届いているのと同じ回に、スレッドを一番下まで見ていて、エージェントの出来事も届いている。
    app.core.agents[0]
        .tx
        .send(UiEvent::Failed("失敗".to_owned()))
        .unwrap();
    let screen = Screen {
        shown: app.shown_now(),
        focused: true,
        bottom: ReadBottom {
            top: None,
            thread: Some(("p-504".to_owned(), true)),
        },
        open: app.open_conversations(),
        ranges: app.shown_ranges(),
        close: None,
    };
    app.core.take_effects();
    app.core.step(screen, store::now_secs());
    let mark = |app: &TanacodeApp| {
        let place = channel::ReadPlace::Thread("p-504");
        app.core.channels[0].read.get(place).map(str::to_owned)
    };
    assert!(mark(&app).is_some(), "同じ回に既読も進む");
    // 未読の線は、既読が進む前の、最初の未読の投稿。
    assert_eq!(
        app.core.take_effects().first(),
        Some(&Effect::Channels(ChannelsEffect::RangeChanged {
            channel,
            widened: true,
            thread: Some(("p-504".to_owned(), unread)),
        }))
    );
}

#[test]
fn 画面が残す物を伝えていないチャンネルは_遠い所を捨てずに次の回に延ばす() {
    let (mut app, _, _dir) = app();
    let id = app.core.channels[0].id.clone();
    app.core.trim_wanted.insert(id.clone());
    app.core.request_trims(&ShownRanges::default());
    assert!(app.core.trim_wanted.contains(&id));
    assert_eq!(app.core.trim_wait, Some(std::time::Duration::ZERO));
    // 次に公開すると、画面はこのチャンネルの分を伝える。
    app.update_public();
    let ranges = app.shown_ranges();
    assert!(ranges.0.contains_key(&id));
    app.core.request_trims(&ranges);
    assert!(!app.core.trim_wanted.contains(&id));
}

/// 本番と同じく、公開した `resizing` の分だけの残す物を渡して、コアを 1 回進める。
fn step_core(app: &mut TanacodeApp) {
    app.update_public();
    let screen = Screen {
        shown: app.shown_now(),
        focused: true,
        bottom: app.read_bottom.clone(),
        open: app.open_conversations(),
        ranges: app.shown_ranges(),
        close: None,
    };
    app.core.step(screen, store::now_secs());
}

#[test]
fn 読み足したチャンネルをアーカイブしても_描き直しを頼み続けない() {
    let (mut app, _, dir) = app();
    let draft = ChannelDraft {
        name: "other".to_owned(),
        workspace: Some(dir.path().to_path_buf()),
        ..ChannelDraft::default()
    };
    app.make_channel(&draft).unwrap();
    let id = app.core.channels[0].id.clone();
    app.core.widened.insert(id.clone());
    app.archive_channel(0);
    assert!(app.core.channels.iter().all(|channel| channel.id != id));
    for _ in 0..3 {
        step_core(&mut app);
        assert_eq!(app.core.trim_wait, None);
    }
    assert!(!app.core.widened.contains(&id) && !app.core.trim_wanted.contains(&id));
}

#[test]
fn 縮める要約が届いたときに残す物が分からなければ_縮めずに次の回に作り直す() {
    for trim in [true, false] {
        let (mut app, _, _dir) = app();
        let id = app.core.channels[0].id.clone();
        app.core.channels[0].posts.track();
        let job = BuildJob {
            channel: id.clone(),
            from: 0,
            to: trim.then_some(1),
            total: 2,
            mark: None,
            base: BasePrefix::default(),
        };
        let built = Built {
            head: 1,
            chunks: Vec::new(),
            ready: Default::default(),
        };
        app.core.take_effects();
        app.core
            .range_built(&job, Ok(built), &ShownRanges::default());
        assert_eq!(app.core.channels[0].posts.first(), 0);
        assert_eq!(app.core.trim_wait, Some(Duration::ZERO));
        assert_eq!(app.core.trim_wanted.contains(&id), trim);
        assert_eq!(app.core.widened.contains(&id), trim);
        assert!(app.core.take_effects().is_empty());
        app.update_public();
        assert_eq!(app.shown_ranges().0.contains_key(&id), trim);
    }
}

#[test]
fn 頼んだ投稿がもう範囲に入っていれば_待つのをやめて_未読の線を決める() {
    let (mut app, [first, _], _dir) = app();
    let author = Member::Agent(app.core.agents[1].key.clone());
    app.core.channels[0].post(author, "返信".to_owned(), Some(first.clone()), vec![]);
    app.update_public();
    app.open_thread(first.clone());
    let line = |app: &TanacodeApp| app.thread_line.as_ref().map(|line| line.post.clone());
    let expected = line(&app);
    assert!(expected.is_some());
    // 範囲より前だと思って頼んだ様子にする。
    let channel = app.core.channels[0].id.clone();
    app.thread_line = None;
    app.range_asked = Some(channel.clone());
    app.pending_thread_line = Some(first.clone());
    let command = ChannelsCommand::WantPost {
        channel,
        post: first,
    };
    ask(&mut app, command);
    assert_eq!(app.range_asked, None);
    assert_eq!(app.pending_thread_line, None);
    assert_eq!(line(&app), expected);
}

#[test]
fn 予約が変わったら_順番待ちの理由を同じフレームで新しくする() {
    let (mut app, [first, second], _dir) = app();
    let core = &mut *app.core;
    let agent = &mut core.agents[1];
    agent.busy = true;
    agent.run_id = store::new_id();
    agent.cancel = Some(runtime::cancel_pair().0);
    let key = agent.key.clone();
    agent.origin_post = Some((core.channels[0].id.clone(), second));
    let text = "@a お願いします".to_owned();
    app.publish(0, Member::User, text, Some(first.clone()), 1.0);
    app.update_public();
    let [busy, usage] = ["queue_note_busy", "queue_note_usage"].map(|key| app.public.l.t(key));
    let mut harness = Harness::builder()
        .with_size(egui::vec2(900.0, 300.0))
        .allow_missing_glyphs()
        .with_accessibility_check(false)
        .with_context_setup(theme::apply)
        .build_ui_state(
            |ui, app: &mut TanacodeApp| {
                step_core(app);
                app.update_public();
                let channel = Arc::clone(&app.public.channels[0]);
                app.thread_work_rows(ui, &channel, &first, 1.0);
            },
            app,
        );
    harness.step();
    harness.get_by_label_contains(&busy);
    let now = store::now_secs();
    let scheduled = &harness.state().core.scheduled;
    let by = crate::scheduled::By::UsageLimit;
    scheduled.add(&key, "続けて", now + 3600, by, now).unwrap();
    harness.step();
    harness.get_by_label_contains(&usage);
}

/// 操作を頼んだ後の画面。操作の結果はまだ公開していない。
#[cfg(debug_assertions)]
fn asked_app() -> (TanacodeApp, tempfile::TempDir) {
    let (mut app, [first, _], dir) = app();
    app.update_public();
    let channel = app.core.channels[0].id.clone();
    let command = ChannelsCommand::SavePost {
        channel,
        post: first,
    };
    app.request(Command::Channels(command));
    assert!(app.public.differs(&app.core).is_some());
    // 操作の結果だけが違う間は、読んでも、続けて頼んでもよい。
    app.snapshot();
    app.request(Command::Channels(ChannelsCommand::DropNotice { id: 0 }));
    app.snapshot();
    (app, dir)
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "公開する前に読みました")]
fn 操作を頼んだ後でも_コアを直接変えて公開せずに読んだら失敗する() {
    let (mut app, _dir) = asked_app();
    app.core.channels[0].post(Member::User, "直接".to_owned(), None, vec![]);
    app.snapshot();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "公開する前に読みました")]
fn コアを直接変えて公開せずに操作を頼んだら失敗する() {
    let (mut app, _dir) = asked_app();
    app.core.channels[0].post(Member::User, "直接".to_owned(), None, vec![]);
    app.request(Command::Channels(ChannelsCommand::DropNotice { id: 0 }));
}

#[test]
fn スタンプを追加できなければ_打った内容を残し_追加できたら欄を空にする() {
    let (mut app, _, _dir) = app();
    let draft = StampDraft {
        image: None,
        name: "急ぎ".to_owned(),
        meaning: "先にこれをやって".to_owned(),
    };
    app.stamp_window = Some(draft.clone());
    ask(&mut app, ChannelsCommand::AddStamp(draft.clone()));
    assert_eq!(app.stamp_window.as_ref().unwrap().name, "急ぎ");
    let draft = StampDraft {
        image: Some("stamp.png".to_owned()),
        ..draft
    };
    app.stamp_window = Some(draft.clone());
    ask(&mut app, ChannelsCommand::AddStamp(draft));
    app.update_public();
    assert_eq!(app.stamp_window.as_ref().unwrap().name, "");
    assert!(app.public.stamps().iter().any(|stamp| stamp.name == "急ぎ"));
}

#[test]
fn 停止が届く前に作業が替わっていたら_次の作業は止めない() {
    let (mut app, _, _dir) = app();
    let agent = &mut app.core.agents[1];
    agent.busy = true;
    agent.run_id = "次の作業".to_owned();
    let handle = runtime::cancel_pair().0;
    agent.cancel = Some(handle);
    let key = agent.key.clone();
    let stop = |app: &mut TanacodeApp, run: &str| {
        let command = ChannelsCommand::StopWork {
            agent: key.clone(),
            run: run.to_owned(),
        };
        ask(app, command);
        let agent = &app.core.agents[1];
        (agent.stop_pressed, agent.stopping())
    };
    assert_eq!(stop(&mut app, "前の作業"), (false, false));
    assert_eq!(stop(&mut app, "次の作業"), (true, true));
}

/// 既存のテストが、チャンネルを位置で指して呼ぶための関数。操作はどれも [`ChannelsCommand`] を通し、頼んだ結果を、フレームを
/// 進めずにその場で反映します。
mod by_index {
    use crate::app::*;
    use crate::core::{KeptPosts, NewPost, PostChangeError, PostImages};
    use crate::post_window::{BuildJob, Built, ReadError, WidenJob, Widened};

    impl TanacodeApp {
        /// 操作を頼み、画面への依頼（`Effect`）もその場で反映します。`now` は画面の時刻。
        fn run_channels(&mut self, command: ChannelsCommand, now: f64) {
            let mut shown = self.shown_at(now);
            let _ = self.on_core(|core| core.run(Command::Channels(command), &mut shown));
        }

        fn channel_id(&self, index: usize) -> String {
            self.core.channels[index].id.clone()
        }

        pub(in crate::app) fn post(&mut self, thread: bool, now: f64) {
            self.update_public();
            if let Some((key, place, written)) = self.take_written(thread) {
                self.own_post = Some(key);
                let written = Box::new(written);
                self.run_channels(ChannelsCommand::Publish { place, written }, now);
            }
        }

        pub(in crate::app) fn schedule_post(&mut self, thread: bool, at: u64) {
            self.update_public();
            self.schedule_post_input(thread, at);
            self.show_effects();
        }

        pub(in crate::app) fn cancel_scheduled_post(
            &mut self,
            index: usize,
            post: &crate::scheduled::ScheduledPost,
        ) {
            self.update_public();
            let channel = Arc::clone(&self.public.channels[index]);
            self.take_back_scheduled(&channel, post);
            self.show_effects();
        }

        pub(in crate::app) fn post_action(&mut self, index: usize, action: PostAction, _now: f64) {
            self.update_public();
            self.act_on_post(&self.channel_id(index), action);
            self.show_effects();
        }

        pub(in crate::app) fn ask_again(
            &mut self,
            index: usize,
            post: &str,
            agent: &str,
            now: f64,
        ) {
            let command = ChannelsCommand::AskAgain {
                channel: self.channel_id(index),
                post: post.to_owned(),
                agent: agent.to_owned(),
            };
            self.run_channels(command, now);
        }

        pub(in crate::app) fn delete_own_post(&mut self, index: usize, post: &str) {
            let command = ChannelsCommand::DeletePost {
                channel: self.channel_id(index),
                post: post.to_owned(),
            };
            self.run_channels(command, 0.0);
        }

        pub(in crate::app) fn open_notice(&mut self, position: usize) {
            self.update_public();
            self.follow_notice(self.core.notices[position].clone());
            self.show_effects();
        }

        pub(in crate::app) fn widen_for_spacer(&mut self, index: usize) {
            let channel = self.channel_id(index);
            self.run_channels(ChannelsCommand::WidenAbove { channel }, 0.0);
        }

        // コアの同じ名前の関数を呼び、画面への依頼をその場で反映する。

        pub(in crate::app) fn change_post<R>(
            &mut self,
            channel: usize,
            id: &str,
            change: impl FnOnce(&mut Post) -> (R, bool),
        ) -> Result<Option<R>, PostChangeError> {
            self.on_core(|core| core.change_post(channel, id, change))
        }

        pub(in crate::app) fn react(
            &mut self,
            index: usize,
            post: &str,
            name: &str,
            by: Member,
            on: bool,
            now: f64,
        ) -> Result<bool, String> {
            let shown = self.shown_at(now);
            self.on_core(|core| core.react(index, post, name, by, on, &shown))
        }

        pub(in crate::app) fn delete_post(
            &mut self,
            index: usize,
            post: &str,
            by: &Member,
        ) -> Result<Result<(), String>, PostChangeError> {
            self.on_core(|core| core.delete_post(index, post, by))
        }

        pub(in crate::app) fn publish_with_images(
            &mut self,
            index: usize,
            author: Member,
            post: NewPost,
            now: f64,
        ) -> (String, Vec<Member>) {
            let shown = self.shown_at(now);
            self.on_core(|core| core.publish_with_images(index, author, post, &shown))
        }

        /// 画像の無い投稿をします。投稿の ID とメンションした相手を返します。
        pub(in crate::app) fn publish(
            &mut self,
            index: usize,
            author: Member,
            text: String,
            parent: Option<String>,
            now: f64,
        ) -> (String, Vec<Member>) {
            self.publish_with_images(
                index,
                author,
                NewPost {
                    parts: UserText::own(&text),
                    text,
                    parent,
                    images: PostImages::New(Vec::new()),
                    files: Vec::new(),
                    quote: None,
                },
                now,
            )
        }

        /// スレッドの作業の行。今のコアから作った、公開する状態で確かめます。
        pub(in crate::app) fn thread_work(&self, index: usize, root: &str) -> Vec<ThreadWork> {
            ThreadWork::list(&Public::of(&self.core), &self.core.channels[index], root)
        }

        pub(in crate::app) fn save_saved(&mut self) {
            self.on_core(Core::save_saved);
        }

        pub(in crate::app) fn add_stamp(&mut self, draft: &StampDraft) -> Result<(), String> {
            self.on_core(|core| core.add_stamp(draft))
        }

        pub(in crate::app) fn remove_stamp(&mut self, name: &str) {
            self.on_core(|core| core.remove_stamp(name));
        }

        // 投稿の範囲の読み込み。残す物は、縮める物があるかによらず、全部のチャンネルの分を渡す。

        fn all_ranges(&self) -> ShownRanges {
            let channels = self.core.channels.iter();
            let ranges =
                channels.map(|channel| (channel.id.clone(), self.shown_range(&channel.id)));
            ShownRanges(ranges.collect())
        }

        pub(in crate::app) fn finish_window_jobs(&mut self) {
            self.forget_pending_line();
            let (ranges, bottom) = (self.all_ranges(), self.read_bottom.clone());
            let shown = self.shown_now();
            self.on_core(|core| core.sync_ranges(&ranges, &bottom, &shown));
        }

        pub(in crate::app) fn request_trims(&mut self) {
            let ranges = self.all_ranges();
            self.on_core(|core| core.request_trims(&ranges));
        }

        pub(in crate::app) fn refresh_heads(&mut self) {
            if let View::Channel(index) = self.view() {
                self.on_core(|core| core.refresh_head(index));
            }
        }

        pub(in crate::app) fn kept_posts(&self, index: usize, trim: bool) -> KeptPosts {
            self.shown_range(&self.core.channels[index].id).kept(trim)
        }

        pub(in crate::app) fn window_built(
            &mut self,
            job: &BuildJob,
            read: Result<Built, ReadError>,
        ) {
            let ranges = self.all_ranges();
            self.on_core(|core| core.range_built(job, read, &ranges));
        }

        pub(in crate::app) fn window_widened(
            &mut self,
            job: &WidenJob,
            read: Result<Widened, ReadError>,
        ) {
            let shown = self.shown_now();
            self.on_core(|core| core.range_widened(job, read, &shown));
        }
    }
}
