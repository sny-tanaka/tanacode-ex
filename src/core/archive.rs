//! 古いアーカイブの片付け。取り消せない削除なので、消す条件は `archive_retention::decide` だけで決めます。

use crate::{archive_retention, db::Db, scheduled::Scheduled, worktree};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::Receiver,
};

/// 古いアーカイブを消す前に、メンバーの worktree の片付けを待っているチャンネル。
#[derive(Default)]
pub(crate) struct PruneWait {
    /// まだ終わっていない片付け（エージェントのキー）。
    pub pending: HashSet<String>,
    /// 片付けられなかったものがある（チャンネルは消さずに残し、次の回にまた試す）。
    pub failed: bool,
    /// 片付けを始めたときの時刻（秒）。片付いたあとに決め直すときに使う。
    pub now: u64,
}

/// 裏の糸でチャンネルを 1 つ消す頼み（データベースの場所・データ領域・チャンネルの ID・メンバーのキー・決めた時刻）。
pub(crate) struct DeleteJob {
    pub db_path: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub kind: archive_retention::Kind,
    pub id: String,
    pub members: Vec<String>,
    /// 消すと決めたときの時刻（秒）。糸が自分の番で決め直すときにも使う。
    pub now: u64,
    /// 前に消し始めて途中で止まったものの続き（消し始めの印がある）。もう戻せないので、決め直さずに消し切る。
    pub resume: bool,
}

/// 消す糸が決め直すのに使う、今の設定と、画面が持っている様子の写し。
pub(crate) type PruneGate = (archive_retention::Retention, CandidateFacts);

/// 消す糸が自分の番で決め直します: そのときの設定と様子で `decide` して、すぐ消すと決まったときだけ真。
/// 画面の糸から設定と様子をまだ受け取っていなければ消さない。もうアーカイブしていなければ真を返し、
/// 消す側で確かめて何もしない（`Outcome::Gone`）。
pub(crate) fn gate_allows_delete(
    db: &Db,
    gate: &std::sync::Mutex<Option<PruneGate>>,
    kind: archive_retention::Kind,
    id: &str,
    now: u64,
) -> bool {
    let shared = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some((retention, facts)) = shared.as_ref() else {
        return false;
    };
    match build_candidates(db, facts)
        .into_iter()
        .find(|candidate| candidate.kind == kind && candidate.id == id)
    {
        Some(candidate) => {
            archive_retention::decide(&candidate, *retention, now)
                == archive_retention::Decision::Delete
        }
        None => true,
    }
}

/// 設定の画面に出す、消すものの見通しの覚え。数え直しは裏の糸で動かし（データベースとフォルダを読むため）、
/// 届くまでは前の見通しを出す（ちらつかせない）。
#[derive(Default)]
pub(crate) struct PreviewCache {
    pub shown: archive_retention::Preview,
    /// 今の見通しを数えた時刻（画面の時計）。`None` なら次に描くときに数え直す。
    pub at: Option<f64>,
    /// 裏で数えている最中の結果の受け口。
    pub loading: Option<Receiver<archive_retention::Preview>>,
}

impl PreviewCache {
    /// 次に描くときに数え直させます（数えている最中の結果は古いので捨てる）。
    pub(crate) fn forget(&mut self) {
        self.at = None;
        self.loading = None;
    }
}

/// 消すかを決める材料のうち、画面が持っているもの（裏の糸へ渡せる写し）。
#[derive(Clone)]
pub(crate) struct CandidateFacts {
    /// 開いているチャンネル（アーカイブの候補から外す）。
    pub open_channels: HashSet<String>,
    /// 画面に読み込んだエージェント（キー → 作業中か確認待ちか）。
    pub loaded: HashMap<String, bool>,
    /// worktree を片付けているか、node_modules を用意しているエージェント。
    pub preparing: HashSet<String>,
    pub scheduled: Scheduled,
}

/// アーカイブしたもの（開いていないチャンネルと、生きているチャンネルの中でアーカイブしたエージェント）の、消すかを
/// 決める様子を、データベースと画面の材料から作ります。裏の糸からも呼びます。画面に読み込んだメンバーは消さない
/// （`Hold::Loaded`）ので、worktree は見ません。
pub(crate) fn build_candidates(
    db: &Db,
    facts: &CandidateFacts,
) -> Vec<archive_retention::Candidate> {
    use archive_retention::{Candidate, Kind, Member};
    // `deleting` は一緒に消すエージェント（同じ消す対象のメンバー同士は「ほか」に数えない）、`channel` はチャンネルごと
    // 消すときのチャンネル。
    let member = |key: String, deleting: &[String], channel: Option<&str>| {
        let loaded = facts.loaded.get(&key).copied();
        let worktree = if loaded.is_some() {
            None
        } else {
            // ほかのエージェントかチャンネルも、この worktree かその下のフォルダを使っているなら、片付けない。
            db.agent(&key).ok().flatten().and_then(|stored| {
                stored.branch?;
                stored.workspace.filter(|path| {
                    worktree::removable(path) && !db.workspace_in_use(path, deleting, channel)
                })
            })
        };
        Member {
            busy: loaded == Some(true),
            scheduled: !facts.scheduled.list(Some(&key)).is_empty(),
            inbox: db.has_inbox(&key).unwrap_or(true),
            preparing: facts.preparing.contains(&key),
            loaded: loaded.is_some(),
            worktree,
            key,
        }
    };
    let channels = db
        .archived_channels()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, id, _)| !facts.open_channels.contains(id))
        .map(|(updated_at, id, name)| {
            let keys = db.channel_agents(&id).unwrap_or_default();
            let members = keys
                .iter()
                .map(|key| member(key.clone(), &keys, Some(&id)))
                .collect();
            Candidate {
                kind: Kind::Channel,
                scheduled: !facts.scheduled.posts(Some(&id)).is_empty(),
                id,
                name: format!("#{name}"),
                updated_at,
                members,
            }
        });
    let agents = db
        .archived_agents_in_open_channels()
        .unwrap_or_default()
        .into_iter()
        .map(|(updated_at, id, name, _channel)| Candidate {
            kind: Kind::Agent,
            scheduled: false,
            members: vec![member(id.clone(), std::slice::from_ref(&id), None)],
            id,
            name: format!("@{name}"),
            updated_at,
        });
    channels.chain(agents).collect()
}

/// 裏で消したチャンネルの結果（チャンネルの ID・メンバーのキー・結果。戻されていれば `Ok(None)`）。
pub(crate) type ArchiveDeleted = (
    archive_retention::Kind,
    String,
    Vec<String>,
    Result<archive_retention::Outcome, String>,
);
