//! 画面（egui の `Context`）を作らずに、コアだけを動かすテスト。

use super::*;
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

#[test]
fn コアのソースは画面のライブラリを使わない() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/core");
    let mut folders = vec![dir];
    let mut files = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            files += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            for (number, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                for name in [concat!("eg", "ui"), concat!("efr", "ame")] {
                    assert!(
                        !code.contains(name),
                        "{}:{}: {line}",
                        path.display(),
                        number + 1
                    );
                }
            }
        }
    }
    assert!(files >= 5, "{files}");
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
    let depth = |agent: &str| u32::from(agent != "master");
    for agent in ["member", "master"] {
        core.add_usage_resume(agent, "続き", 1_000, Origin::default(), 100, depth)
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
