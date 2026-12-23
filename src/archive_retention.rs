//! 古いアーカイブを消す（tanacode の `archive-retention.ts` と `pruneArchived` と同じ作り）。
//!
//! 設定（アプリ全体で 1 つ）で選んだ日数より前に最後に動いた（`updated_at`）アーカイブしたチャンネルを、
//! 会話・メンバーのエージェント・メモ・予約ごと丸ごと消します。日数は 7・30・90 日と「削除しない」（既定）。
//! 消したチャンネルだけが使っていた投稿の画像と、消したエージェントだけが使っていた取り込みのアバターのファイルも消します。
//!
//! 消さないもの（`Hold`）:
//! - メンバーが作業中・確認待ちのチャンネル、メンバーかチャンネルに予約があるチャンネル、
//!   メンバーの worktree を片付けているか node_modules を用意しているチャンネル。
//! - アプリを開いている間にアーカイブして、メンバーを画面に読み込んだままのチャンネル（次に起動したあとに消す）。
//! - 最後に動いた時刻が読めない（0）チャンネル。
//!
//! worktree の扱い（tanacode と違う所）: 消すチャンネルのメンバーに worktree が残っていれば、先に今の
//! 「worktree を片付ける」（`worktree::remove`。未コミットは控えに残し、手元にしか無いコミットのあるブランチは残す）を
//! 流し、片付いたら、その時の設定と様子で決め直してから消します。片付けられなかったものがあれば、そのチャンネルは
//! 消さずに残し、次の回にまた試します。
//!
//! 何を消すかを決めるのは `decide` の 1 か所で、片付けも設定の画面の数と名前（`Preview`）もこれを使います。
//! 時刻と git は外から渡します。

use std::path::{Path, PathBuf};

/// 1 日の秒数。
const DAY_SECS: u64 = 24 * 60 * 60;

/// アプリを起動してから（と、設定を選んでから）、最初に片付けるまでの秒数（tanacode と同じ 1 分）。
pub(crate) const FIRST_DELAY_SECS: f64 = 60.0;

/// 片付ける間隔（秒）。tanacode と同じ 6 時間。
pub(crate) const INTERVAL_SECS: f64 = 6.0 * 60.0 * 60.0;

/// 設定の画面の数と名前を数え直す間隔（秒）。アーカイブ・戻す・消す・設定を変えたときは、すぐ数え直す。
pub(crate) const PREVIEW_REFRESH_SECS: f64 = 60.0;

/// 画面の言葉に差し込む、最初に片付けるまでの分（`FIRST_DELAY_SECS` から）。
pub(crate) fn first_delay_minutes() -> u64 {
    (FIRST_DELAY_SECS / 60.0).round() as u64
}

/// 画面の言葉に差し込む、片付ける間隔の時間（`INTERVAL_SECS` から）。
pub(crate) fn interval_hours() -> u64 {
    (INTERVAL_SECS / 3600.0).round() as u64
}

/// 古いアーカイブを消すまでの日数の設定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Retention {
    Days7,
    Days30,
    Days90,
    /// 消さない（既定）。
    Never,
}

impl Retention {
    /// 選べる順（tanacode のメニューと同じ）。
    pub(crate) const ALL: [Self; 4] = [Self::Days7, Self::Days30, Self::Days90, Self::Never];

    /// 既定。tanacode の既定は 30 日ですが、tanacode-ex は消さないことを既定にします。
    pub(crate) const DEFAULT: Self = Self::Never;

    /// データベースに書く ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Days7 => "7",
            Self::Days30 => "30",
            Self::Days90 => "90",
            Self::Never => "never",
        }
    }

    /// ID から読みます。この版の知らない ID は `None`。
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|retention| retention.id() == id)
    }

    /// 消すまでの日数（消さないなら `None`）。
    pub(crate) fn days(self) -> Option<u64> {
        match self {
            Self::Days7 => Some(7),
            Self::Days30 => Some(30),
            Self::Days90 => Some(90),
            Self::Never => None,
        }
    }

    /// 最後に動いた時刻 `updated_at`（秒）のアーカイブが、今 `now`（秒）に消す頃を過ぎているか。
    pub(crate) fn expired(self, updated_at: u64, now: u64) -> bool {
        self.days()
            .is_some_and(|days| now.saturating_sub(updated_at) > days * DAY_SECS)
    }

    /// `ALL` の中の位置。
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|retention| *retention == self)
            .expect("Retention::ALL にすべての日数がある")
    }
}

/// 消すかを決める、アーカイブしたチャンネルのメンバー 1 人の様子。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Member {
    pub key: String,
    /// 作業中か、人の答え（確認・質問）を待っている。
    pub busy: bool,
    /// 予約したメッセージがある。
    pub scheduled: bool,
    /// 受け箱に、まだ始めていない依頼（届いたメンション）が残っている。
    pub inbox: bool,
    /// worktree を片付けているか、node_modules を用意している。
    pub preparing: bool,
    /// 画面に読み込んだまま（アプリを開いている間にアーカイブした）。画面は位置でエージェントを指すので、
    /// 開いている間は消さず、次に起動したあと（アーカイブしたものを読み込まない）に消す。
    pub loaded: bool,
    /// 片付けの要る worktree（無ければ `None`）。
    pub worktree: Option<PathBuf>,
}

/// 消すアーカイブの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// アーカイブしたチャンネル（会話・メンバーごと）。
    Channel,
    /// 生きているチャンネルの中でアーカイブしたエージェント（名前と顔は名簿に残す）。
    Agent,
}

impl Kind {
    pub(crate) const ALL: [Self; 2] = [Self::Channel, Self::Agent];

    /// データベース（消し始めの印）に書く ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Channel => "channel",
            Self::Agent => "agent",
        }
    }

    /// ID から読みます。この版の知らない ID は `None`。
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }
}

/// 消すかを決める、アーカイブしたもの 1 つ（チャンネルかエージェント）の様子。エージェントは、そのエージェント 1 人を
/// メンバーとし、チャンネルの予約は見ない。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub kind: Kind,
    pub id: String,
    /// 画面に出す名前（チャンネルは `#名前`、エージェントは `@名前`）。
    pub name: String,
    pub updated_at: u64,
    /// チャンネルに予約した投稿がある。
    pub scheduled: bool,
    pub members: Vec<Member>,
}

/// 消す頃だが消さない理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// メンバーが作業中か、確認待ち。
    Busy,
    /// 予約がある。
    Scheduled,
    /// 受け箱に、まだ始めていない依頼が残っている（消すと依頼が黙って消えるため）。
    Inbox,
    /// worktree を片付けているか、node_modules を用意している。
    Preparing,
    /// メンバーを画面に読み込んだまま（次に起動したあとに消す）。
    Loaded,
    /// 最後に動いた時刻が読めない（0）。いつ消すか分からないので消さない。
    UnknownTime,
}

impl Hold {
    pub(crate) const ALL: [Self; 6] = [
        Self::Busy,
        Self::Scheduled,
        Self::Inbox,
        Self::Preparing,
        Self::Loaded,
        Self::UnknownTime,
    ];

    /// `ALL` の中の位置（数の配列の添え字）。
    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|hold| *hold == self)
            .expect("Hold::ALL にすべての理由がある")
    }

    /// 設定の画面に出す、理由の名前の文言のキー（`{count}` を差し込む）。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Busy => "archive_hold_busy",
            Self::Scheduled => "archive_hold_scheduled",
            Self::Inbox => "archive_hold_inbox",
            Self::Preparing => "archive_hold_preparing",
            Self::Loaded => "archive_hold_loaded",
            Self::UnknownTime => "archive_hold_unknown_time",
        }
    }
}

/// チャンネル 1 つをどうするか。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Decision {
    /// まだ消す頃ではない（か、消さない設定）。
    Keep,
    /// 消す頃だが、今は消さない。
    Hold(Hold),
    /// すぐ消す（片付けの要る worktree が無い）。
    Delete,
    /// 先にメンバーの worktree を片付け（エージェントのキーと場所）、片付いたら決め直して消す。
    CleanupThenDelete(Vec<(String, PathBuf)>),
}

impl Decision {
    /// 消すことになるか（すぐ、か片付けてから）。
    pub(crate) fn deletes(&self) -> bool {
        matches!(self, Self::Delete | Self::CleanupThenDelete(_))
    }
}

/// チャンネル 1 つを、設定 `retention` と今の時刻 `now`（秒）で決めます。消すかを決めるのはここだけです。
pub(crate) fn decide(candidate: &Candidate, retention: Retention, now: u64) -> Decision {
    if retention.days().is_none() {
        return Decision::Keep;
    }
    if candidate.updated_at == 0 {
        return Decision::Hold(Hold::UnknownTime);
    }
    if !retention.expired(candidate.updated_at, now) {
        return Decision::Keep;
    }
    let members = &candidate.members;
    if members.iter().any(|member| member.busy) {
        return Decision::Hold(Hold::Busy);
    }
    if candidate.scheduled || members.iter().any(|member| member.scheduled) {
        return Decision::Hold(Hold::Scheduled);
    }
    if members.iter().any(|member| member.inbox) {
        return Decision::Hold(Hold::Inbox);
    }
    if members.iter().any(|member| member.preparing) {
        return Decision::Hold(Hold::Preparing);
    }
    if members.iter().any(|member| member.loaded) {
        return Decision::Hold(Hold::Loaded);
    }
    let worktrees: Vec<(String, PathBuf)> = members
        .iter()
        .filter_map(|member| {
            member
                .worktree
                .clone()
                .map(|path| (member.key.clone(), path))
        })
        .collect();
    if worktrees.is_empty() {
        Decision::Delete
    } else {
        Decision::CleanupThenDelete(worktrees)
    }
}

/// 設定の画面に出す、消すものの見通し（`decide` の結果から数える）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Preview {
    /// 日数ごと（`Retention::ALL` の順）の、今なら消えるチャンネルの数。
    pub counts: [usize; Retention::ALL.len()],
    /// 今の設定で、次の片付けで消えるチャンネルの名前。
    pub names: Vec<String>,
    /// 今の設定で、消す頃だが残すチャンネルの数（`Hold::ALL` の順）。
    pub held: [usize; Hold::ALL.len()],
}

/// アーカイブしたチャンネルの様子から、設定の画面の見通しを作ります。
pub(crate) fn preview(candidates: &[Candidate], current: Retention, now: u64) -> Preview {
    let mut preview = Preview::default();
    for retention in Retention::ALL {
        for candidate in candidates {
            let decision = decide(candidate, retention, now);
            if decision.deletes() {
                preview.counts[retention.index()] += 1;
            }
            if retention != current {
                continue;
            }
            match decision {
                Decision::Hold(hold) => preview.held[hold.index()] += 1,
                ref decision if decision.deletes() => preview.names.push(candidate.name.clone()),
                _ => {}
            }
        }
    }
    preview
}

/// 1 回の片付けの数（待っているものが無くなったらトーストで知らせる）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Round {
    /// 結果を待っている数（worktree の片付けと、裏で消している最中のチャンネル）。
    pub pending: usize,
    pub deleted: usize,
    /// worktree を片付けられず、消さずに残したチャンネルの数。
    pub worktree_failed: usize,
    /// データベースから消せず、残したチャンネルの数。
    pub delete_failed: usize,
    /// 消したチャンネルの、消せなかった画像やアバターのファイルの数（データベースは消してある）。
    pub file_failed: usize,
    /// 積んだあと、自分の番が来たときに決め直して、消すのを取りやめた数。
    pub withdrawn: usize,
}

impl Round {
    /// まだ結果を待っているか。
    pub(crate) fn waiting(&self) -> bool {
        self.pending > 0
    }

    /// 知らせることがあるか。
    pub(crate) fn has_news(&self) -> bool {
        self.deleted > 0
            || self.worktree_failed > 0
            || self.delete_failed > 0
            || self.file_failed > 0
            || self.withdrawn > 0
    }
}

/// チャンネルを消した結果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Deleted {
    /// 消せなかったファイルの数。
    pub file_failed: usize,
}

/// データベースが塞がっていて消せなかったとき（`busy_timeout` を待っても錠を取れなかった）に、待ち直す回数と間。
/// 消すトランザクションは丸ごと戻るので、待ち直しても半端には消えない。
const BUSY_ATTEMPTS: usize = 3;
const BUSY_RETRY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// 裏の糸でチャンネルを消した結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 消した。
    Deleted(Deleted),
    /// もうアーカイブしていなかった（戻した・もう無い）。
    Gone,
    /// 自分の番が来たときに決め直したら、消さないことになった（設定を変えた・作業中になったなど）。
    Withdrawn,
}

/// 裏の糸に積んだアーカイブ（チャンネルかエージェント）を、自分の番が来たときに消します。消す前（と、データベースが
/// 塞がっていて待ち直すたび）に `still_delete` で、そのときの設定と様子で決め直し、消すと決まったときだけ消します。
/// 塞がっていたら `BUSY_ATTEMPTS` 回まで待ち直します。
pub(crate) fn delete_retrying(
    db: &mut crate::db::Db,
    kind: Kind,
    id: &str,
    data_dir: Option<&Path>,
    mut still_delete: impl FnMut(&crate::db::Db) -> bool,
) -> rusqlite::Result<Outcome> {
    let mut attempt = 1;
    loop {
        if !still_delete(db) {
            return Ok(Outcome::Withdrawn);
        }
        let deleted = match kind {
            Kind::Channel => delete_channel(db, id, data_dir),
            Kind::Agent => delete_agent(db, id, data_dir),
        };
        match deleted {
            Err(error) if attempt < BUSY_ATTEMPTS && is_busy(&error) => {
                attempt += 1;
                std::thread::sleep(BUSY_RETRY_WAIT);
            }
            Ok(Some(deleted)) => return Ok(Outcome::Deleted(deleted)),
            Ok(None) => return Ok(Outcome::Gone),
            Err(error) => return Err(error),
        }
    }
}

/// データベースが塞がっていた失敗か（ほかのつながりが書き込みの錠を持ったままだった）。
fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

/// アーカイブしたチャンネルを丸ごと消し、ほかから使われていない画像とアバターのファイルも消します。
/// データベースを消せたあとにファイルを消し、ファイルを消せなくてもデータベースは戻しません（数を返す）。
/// 戻されていれば（アーカイブしていなければ）何もせず `None`。`data_dir` はデータ領域（無ければファイルは消さない）。
/// 裏の糸から呼びます（ネットワークのドライブで画面を止めない）。
pub(crate) fn delete_channel(
    db: &mut crate::db::Db,
    id: &str,
    data_dir: Option<&Path>,
) -> rusqlite::Result<Option<Deleted>> {
    let Some(orphans) = db.delete_archived_channel(id)? else {
        return Ok(None);
    };
    Ok(Some(remove_files(orphans, data_dir)))
}

/// 生きているチャンネルの中でアーカイブしたエージェントを消し（名前と顔は名簿に残す）、届いたメンションだけが使っていた
/// 画像のファイルも消します。消せない形（戻した・チャンネルマスター・もう無い）なら何もせず `None`。裏の糸から呼びます。
pub(crate) fn delete_agent(
    db: &mut crate::db::Db,
    id: &str,
    data_dir: Option<&Path>,
) -> rusqlite::Result<Option<Deleted>> {
    let Some(orphans) = db.delete_archived_agent(id)? else {
        return Ok(None);
    };
    Ok(Some(remove_files(orphans, data_dir)))
}

/// データベースから消したあとに、使われなくなったファイルを消します（消せなかった数を返す）。
fn remove_files(orphans: Vec<crate::db::Orphan>, data_dir: Option<&Path>) -> Deleted {
    let mut deleted = Deleted::default();
    let Some(data_dir) = data_dir else {
        return deleted;
    };
    for orphan in orphans {
        let path = orphan.path_in(data_dir);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            // もう無いファイルは、消せたのと同じ。
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => deleted.file_failed += 1,
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000 * DAY_SECS;

    fn channel(days_ago: u64, members: Vec<Member>) -> Candidate {
        Candidate {
            kind: Kind::Channel,
            id: "c1".to_owned(),
            name: "old".to_owned(),
            updated_at: NOW - days_ago * DAY_SECS,
            scheduled: false,
            members,
        }
    }

    fn member(key: &str) -> Member {
        Member {
            key: key.to_owned(),
            ..Member::default()
        }
    }

    #[test]
    fn 日数を過ぎたものだけを消し_消さないなら何も消さない() {
        let old = channel(31, vec![member("a")]);
        assert_eq!(decide(&old, Retention::Days30, NOW), Decision::Delete);
        assert_eq!(decide(&old, Retention::Days90, NOW), Decision::Keep);
        assert_eq!(decide(&old, Retention::Never, NOW), Decision::Keep);
        // ちょうど 30 日は、まだ消さない（過ぎてから）
        let edge = channel(30, vec![]);
        assert_eq!(decide(&edge, Retention::Days30, NOW), Decision::Keep);
        assert_eq!(decide(&edge, Retention::Days7, NOW), Decision::Delete);
        // 時計が戻っても（最後に動いた時刻が未来でも）消さない
        let future = Candidate {
            updated_at: NOW + DAY_SECS,
            ..channel(0, vec![])
        };
        assert_eq!(decide(&future, Retention::Days7, NOW), Decision::Keep);
    }

    #[test]
    fn 最後に動いた時刻が読めないものは_分からないとして消さない() {
        let unknown = Candidate {
            updated_at: 0,
            ..channel(0, vec![member("a")])
        };
        assert_eq!(
            decide(&unknown, Retention::Days7, NOW),
            Decision::Hold(Hold::UnknownTime)
        );
        // 消さない設定なら、理由も数えない
        assert_eq!(decide(&unknown, Retention::Never, NOW), Decision::Keep);
    }

    #[test]
    fn 作業中_確認待ち_予約_用意しているものは消さない() {
        let with = |member: Member| channel(100, vec![member]);
        let cases = [
            (
                with(Member {
                    busy: true,
                    ..member("a")
                }),
                Hold::Busy,
            ),
            (
                with(Member {
                    scheduled: true,
                    ..member("a")
                }),
                Hold::Scheduled,
            ),
            (
                Candidate {
                    scheduled: true,
                    ..with(member("a"))
                },
                Hold::Scheduled,
            ),
            (
                with(Member {
                    inbox: true,
                    ..member("a")
                }),
                Hold::Inbox,
            ),
            (
                with(Member {
                    preparing: true,
                    ..member("a")
                }),
                Hold::Preparing,
            ),
            (
                with(Member {
                    loaded: true,
                    ..member("a")
                }),
                Hold::Loaded,
            ),
        ];
        for (candidate, hold) in cases {
            assert_eq!(
                decide(&candidate, Retention::Days7, NOW),
                Decision::Hold(hold)
            );
        }
    }

    #[test]
    fn worktree_のあるメンバーがいれば_先に片付けてから消す() {
        let path = PathBuf::from("/repo/.tanacode/worktrees/coder");
        let with_worktree = channel(
            100,
            vec![
                member("master"),
                Member {
                    worktree: Some(path.clone()),
                    ..member("coder")
                },
            ],
        );
        assert_eq!(
            decide(&with_worktree, Retention::Days30, NOW),
            Decision::CleanupThenDelete(vec![("coder".to_owned(), path)])
        );
    }

    #[test]
    fn 見通しは_decide_と同じ判定で数え_残すものは理由ごとに数える() {
        let candidates = vec![
            Candidate {
                name: "a".to_owned(),
                ..channel(40, vec![member("a1")])
            },
            Candidate {
                name: "b".to_owned(),
                ..channel(
                    120,
                    vec![Member {
                        worktree: Some(PathBuf::from("/w")),
                        ..member("b1")
                    }],
                )
            },
            // 消す頃だが予約がある
            Candidate {
                name: "c".to_owned(),
                scheduled: true,
                ..channel(200, vec![member("c1")])
            },
            Candidate {
                name: "d".to_owned(),
                ..channel(10, vec![member("d1")])
            },
        ];
        let preview = preview(&candidates, Retention::Days30, NOW);
        // 7 日: a・b・d（c は予約で残す）、30 日: a・b、90 日: b、消さない: 0
        assert_eq!(preview.counts, [3, 2, 1, 0]);
        assert_eq!(preview.names, ["a", "b"]);
        let mut held = [0; Hold::ALL.len()];
        held[Hold::Scheduled.index()] = 1;
        assert_eq!(preview.held, held);
    }

    #[test]
    fn 設定のidは読み戻せ_知らないidは読まない() {
        for retention in Retention::ALL {
            assert_eq!(Retention::from_id(retention.id()), Some(retention));
        }
        assert_eq!(Retention::from_id("365"), None);
        assert_eq!(Retention::DEFAULT, Retention::Never);
        // 選べる日数は tanacode と同じ 7・30・90 と、消さない
        let days: Vec<Option<u64>> = Retention::ALL.iter().map(|r| r.days()).collect();
        assert_eq!(days, [Some(7), Some(30), Some(90), None]);
        // 画面の言葉に差し込む数は、定数から出す
        assert_eq!((first_delay_minutes(), interval_hours()), (1, 6));
    }

    #[test]
    fn 理由と日数の添え字はallの順で_すべてallにある() {
        let listed = |hold: Hold| match hold {
            Hold::Busy
            | Hold::Scheduled
            | Hold::Inbox
            | Hold::Preparing
            | Hold::Loaded
            | Hold::UnknownTime => Hold::ALL.contains(&hold),
        };
        for (index, hold) in Hold::ALL.iter().enumerate() {
            assert!(listed(*hold));
            assert_eq!(hold.index(), index);
        }
        for (index, retention) in Retention::ALL.iter().enumerate() {
            assert_eq!(retention.index(), index);
        }
    }

    #[test]
    fn チャンネルを消したら使われなくなった画像のファイルも消し_消せなくてもデータベースは戻さず数える()
     {
        use crate::channel::{Channel, Member as Author};
        let data = tempfile::tempdir().unwrap();
        let images = crate::post_image::dir_in(data.path());
        std::fs::create_dir_all(&images).unwrap();
        std::fs::write(images.join("gone.png"), b"png").unwrap();
        // 消せないファイル（同じ名前のフォルダ）
        std::fs::create_dir_all(images.join("stuck.png/inside")).unwrap();
        let mut db = crate::db::Db::memory().unwrap();
        let mut channel = Channel::new("old".to_owned(), String::new());
        channel.archived = true;
        channel.post(Author::User, "画像".to_owned(), None, vec![]);
        channel.posts.last_mut().unwrap().images = vec![
            "gone.png".to_owned(),
            "stuck.png".to_owned(),
            "missing.png".to_owned(),
        ];
        db.save_channel(&channel).unwrap();
        let deleted = delete_channel(&mut db, &channel.id, Some(data.path()))
            .unwrap()
            .unwrap();
        // もう無いファイル（missing.png）は消せたのと同じ。フォルダは消せないので 1 つ
        assert_eq!(deleted.file_failed, 1);
        assert!(!images.join("gone.png").exists());
        // データベースは消えたまま
        assert!(db.load_channels().unwrap().is_empty());
        // 戻されていれば（もう無ければ）何もしない
        assert_eq!(
            delete_channel(&mut db, &channel.id, Some(data.path())).unwrap(),
            None
        );
    }

    #[test]
    fn 決め直して消さないことになったら_何も消さずに取りやめる() {
        use crate::channel::Channel;
        let mut db = crate::db::Db::memory().unwrap();
        let mut channel = Channel::new("old".to_owned(), String::new());
        channel.archived = true;
        db.save_channel(&channel).unwrap();
        let outcome =
            delete_retrying(&mut db, Kind::Channel, &channel.id, None, |_| false).unwrap();
        assert_eq!(outcome, Outcome::Withdrawn);
        assert_eq!(db.load_channels().unwrap().len(), 1);
        // 消すと決まれば消し、もう無ければ Gone
        let outcome = delete_retrying(&mut db, Kind::Channel, &channel.id, None, |_| true).unwrap();
        assert_eq!(outcome, Outcome::Deleted(Deleted::default()));
        let outcome = delete_retrying(&mut db, Kind::Channel, &channel.id, None, |_| true).unwrap();
        assert_eq!(outcome, Outcome::Gone);
    }

    #[test]
    fn 待っている片付けが無くなるまで知らせない() {
        let mut round = Round {
            pending: 1,
            deleted: 2,
            ..Round::default()
        };
        assert!(round.waiting());
        round.pending = 0;
        assert!(!round.waiting() && round.has_news());
        assert!(!Round::default().has_news());
        for round in [
            Round {
                worktree_failed: 1,
                ..Round::default()
            },
            Round {
                delete_failed: 1,
                ..Round::default()
            },
            Round {
                file_failed: 1,
                ..Round::default()
            },
        ] {
            assert!(round.has_news());
        }
    }
}
