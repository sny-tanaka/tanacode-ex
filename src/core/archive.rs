//! 古いアーカイブの片付け。取り消せない削除なので、消す条件は `archive_retention::decide` だけで決めます。

use super::Core;
use crate::{archive_retention, db::Db, scheduled::Scheduled, store, worktree};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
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

/// 別のスレッドでチャンネルを 1 つ消す依頼（データベースの場所・データ領域・チャンネルの ID・メンバーのキー・決めた時刻）。
pub(crate) struct DeleteJob {
    pub db_path: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub kind: archive_retention::Kind,
    pub id: String,
    pub members: Vec<String>,
    /// 消すと決めたときの時刻（秒）。スレッドが自分の番で決め直すときにも使う。
    pub now: u64,
    /// 前に消し始めて途中で止まったものの続き（消し始めの印がある）。もう戻せないので、決め直さずに消し切る。
    pub resume: bool,
}

/// 消すスレッドが決め直すのに使う、今の設定と、画面が持っている様子の写し。
pub(crate) type PruneGate = (archive_retention::Retention, CandidateFacts);

/// 消すスレッドが自分の番で決め直します: そのときの設定と様子で `decide` して、すぐ消すと決まったときだけ真。
/// 呼び出し元のスレッドから設定と様子をまだ受け取っていなければ消さない。もうアーカイブしていなければ真を返し、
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

/// 設定の画面に出す、消すものの見通しの覚え。数え直しは別のスレッドで動かし（データベースとフォルダを読むため）、
/// 届くまでは前の見通しを出す（ちらつかせない）。
#[derive(Default)]
pub(crate) struct PreviewCache {
    pub shown: archive_retention::Preview,
    /// 今の見通しを数えた時刻（画面の時計）。`None` なら次に描くときに数え直す。
    pub at: Option<f64>,
    /// 別のスレッドで数えている最中の結果の受信側。
    pub loading: Option<Receiver<archive_retention::Preview>>,
}

impl PreviewCache {
    /// 次に描くときに数え直させます（数えている最中の結果は古いので捨てる）。
    pub(crate) fn forget(&mut self) {
        self.at = None;
        self.loading = None;
    }
}

/// 消すかを決める材料のうち、画面が持っているもの（別のスレッドへ渡せる写し）。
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
/// 決める様子を、データベースと画面の材料から作ります。別のスレッドからも呼びます。画面に読み込んだメンバーは消さない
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

/// 別のスレッドで消したチャンネルの結果（チャンネルの ID・メンバーのキー・結果。戻されていれば `Ok(None)`）。
pub(crate) type ArchiveDeleted = (
    archive_retention::Kind,
    String,
    Vec<String>,
    Result<archive_retention::Outcome, String>,
);

/// 消すかを決める材料のうち、画面側が持っている物。
pub(crate) struct AgentFacts {
    /// 読み込んだエージェント（ID → 作業中か確認待ちか）。
    pub loaded: HashMap<String, bool>,
    /// worktree を片付けているか、node_modules を用意しているエージェント。
    pub preparing: HashSet<String>,
}

/// 古いアーカイブを片付ける頃か。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PruneDue {
    No,
    /// 起動して最初の 1 回。途中で止まった削除だけを続ける。
    Resume,
    Prune,
}

/// 消す前の worktree の片付けが 1 つ終わった結果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorktreesDone {
    /// まだほかの片付けを待っている（か、待っていない物が終わった）。
    Waiting,
    /// 片付けられない物があった。
    Failed,
    /// すべて片付いた。`now` は片付けを始めた時刻。
    Cleaned {
        kind: archive_retention::Kind,
        id: String,
        now: u64,
    },
}

impl Core {
    /// 今の「古いアーカイブを消す」の設定（このバージョンの知らない設定は、消さないものとして扱う）。
    pub(crate) fn archive_retention(&self) -> archive_retention::Retention {
        self.settings
            .archive_retention
            .unwrap_or(archive_retention::Retention::Never)
    }

    /// アーカイブして、いま開いていないチャンネルの（最後に変えた時刻・ID・名前）。
    /// アーカイブのダイアログと、左の一覧の数の印の両方がここで絞り込みます。
    pub(crate) fn closed_archived_channels(&self) -> Vec<(u64, String, String)> {
        self.db
            .as_ref()
            .and_then(|db| db.archived_channels().ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, id, _)| !self.channels.iter().any(|open| &open.id == id))
            .collect()
    }

    /// アーカイブしたチャンネルの数（左の一覧の数の印）。数えたものを覚えておき、
    /// チャンネルをアーカイブ・戻すときに数え直します（`archived_channel_count = None`）。
    pub(crate) fn archived_channel_count(&mut self) -> usize {
        if let Some(count) = self.archived_channel_count {
            return count;
        }
        let count = self.closed_archived_channels().len();
        self.archived_channel_count = Some(count);
        count
    }

    /// 古いアーカイブとして消している最中か: スレッドに積んであるか、データベースに消し始めの印がある（途中で止まった
    /// ものは、起動し直しても印で分かる）。消している最中のものは戻せません。
    pub(crate) fn delete_in_progress(&self, kind: archive_retention::Kind, id: &str) -> bool {
        self.deleting.contains(&(kind, id.to_owned()))
            || self
                .db
                .as_ref()
                .is_some_and(|db| db.deletion_started(kind, id))
    }

    /// 消すかを決める材料。エージェントの様子は画面側から受け取ります。
    pub(crate) fn candidate_facts(&self, agents: AgentFacts) -> CandidateFacts {
        let AgentFacts { loaded, preparing } = agents;
        CandidateFacts {
            open_channels: self
                .channels
                .iter()
                .map(|channel| channel.id.clone())
                .collect(),
            loaded,
            preparing,
            scheduled: self.scheduled.clone(),
        }
    }

    /// アーカイブしたチャンネル（開いていないもの）の、消すかを決める様子。
    /// 片付けのときに使う（6 時間ごとと、worktree が片付いたとき）。設定の画面の数え直しは別のスレッド（`prune_preview`）。
    pub(crate) fn prune_candidates(&self, agents: AgentFacts) -> Vec<archive_retention::Candidate> {
        self.db
            .as_ref()
            .map(|db| build_candidates(db, &self.candidate_facts(agents)))
            .unwrap_or_default()
    }

    /// 見通しを数え直す頃か（アーカイブ・復元・削除・設定の変更の後と、`PREVIEW_REFRESH_SECS` ごと）。別のスレッドで数えた
    /// 結果が届いていれば、先に受け取ります。
    pub(crate) fn preview_is_old(&mut self, now: f64) -> bool {
        use archive_retention::PREVIEW_REFRESH_SECS;
        if let Some(receiver) = &self.prune_preview.loading {
            match receiver.try_recv() {
                Ok(shown) => {
                    self.prune_preview.shown = shown;
                    self.prune_preview.at = Some(now);
                    self.prune_preview.loading = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.prune_preview.loading = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let fresh = self
            .prune_preview
            .at
            .is_some_and(|at| now - at < PREVIEW_REFRESH_SECS);
        !fresh && self.prune_preview.loading.is_none()
    }

    /// 見通しを数え直します（`decide` の結果から数える）。データベースとフォルダを読むので別のスレッドで数え、届くまでは
    /// 前の見通しを残します。
    pub(crate) fn refresh_preview(
        &mut self,
        now: f64,
        rt: &tokio::runtime::Handle,
        agents: AgentFacts,
    ) {
        use archive_retention::preview;
        let facts = self.candidate_facts(agents);
        let current = self.archive_retention();
        match self.db.as_ref().and_then(Db::file_path) {
            Some(path) => {
                let (tx, rx) = mpsc::channel();
                rt.spawn_blocking(move || {
                    let candidates = Db::open(&path)
                        .map(|db| build_candidates(&db, &facts))
                        .unwrap_or_default();
                    let _ = tx.send(preview(&candidates, current, store::now_secs()));
                    crate::wake::wake();
                });
                self.prune_preview.loading = Some(rx);
            }
            // メモリの上のデータベース（ほかのつながりで開けない）は、その場で数える。
            None => {
                let candidates = self
                    .db
                    .as_ref()
                    .map(|db| build_candidates(db, &facts))
                    .unwrap_or_default();
                self.prune_preview.shown = preview(&candidates, current, store::now_secs());
                self.prune_preview.at = Some(now);
            }
        }
    }

    /// 古いアーカイブを片付ける頃かを決め、次の時刻を進めます。最初の 1 回は時刻だけを決めます。
    pub(crate) fn prune_due(&mut self, now: f64) -> PruneDue {
        use archive_retention::{FIRST_DELAY_SECS, INTERVAL_SECS};
        let Some(at) = self.archive_prune_at else {
            self.archive_prune_at = Some(now + FIRST_DELAY_SECS);
            return PruneDue::Resume;
        };
        if now < at {
            return PruneDue::No;
        }
        self.archive_prune_at = Some(now + INTERVAL_SECS);
        PruneDue::Prune
    }

    /// 候補 `candidate` をどうするか。もう片付けているか消している物は、そのままにします（1 件ずつ、始める直前に呼ぶ）。
    pub(crate) fn prune_decision(
        &self,
        candidate: &archive_retention::Candidate,
        now: u64,
    ) -> archive_retention::Decision {
        let target = (candidate.kind, candidate.id.clone());
        if self.pruning.contains_key(&target) || self.deleting.contains(&target) {
            return archive_retention::Decision::Keep;
        }
        archive_retention::decide(candidate, self.archive_retention(), now)
    }

    /// 消す前の worktree の片付けを待ちます。どれも始められなければ、消さずに残します（次の回にまた試す）。
    pub(crate) fn wait_for_worktrees(
        &mut self,
        target: (archive_retention::Kind, String),
        wait: PruneWait,
    ) {
        if wait.pending.is_empty() {
            self.prune_round.worktree_failed += 1;
        } else {
            self.pruning.insert(target, wait);
        }
    }

    /// 片付けが 1 つ終わったので、そのチャンネルの待ちを減らします。すべて終わって、どれも片付いていれば、判定し直す物
    /// （種類・ID・片付けを始めた時刻）を返します。片付かないものがあれば消さずに残します（次の回にまた試す）。
    pub(crate) fn worktree_done(&mut self, key: &str, cleaned: bool) -> WorktreesDone {
        let Some(target) = self
            .pruning
            .iter()
            .find(|(_, wait)| wait.pending.contains(key))
            .map(|(target, _)| target.clone())
        else {
            return WorktreesDone::Waiting;
        };
        let Some(wait) = self.pruning.get_mut(&target) else {
            return WorktreesDone::Waiting;
        };
        wait.pending.remove(key);
        wait.failed |= !cleaned;
        if !wait.pending.is_empty() {
            return WorktreesDone::Waiting;
        }
        let failed = wait.failed;
        let now = wait.now;
        self.pruning.remove(&target);
        if failed {
            self.prune_round.worktree_failed += 1;
            return WorktreesDone::Failed;
        }
        let (kind, id) = target;
        WorktreesDone::Cleaned { kind, id, now }
    }

    /// 片付けを待つ間に設定を変えた・戻してアーカイブし直したなら消さないよう、今の設定と様子で判定し直します。
    /// すぐ消すと決まったときだけ真。新しい worktree ができていれば、消さずに残して次の回に回し、片付けられなかった数に
    /// 入れて知らせます。
    pub(crate) fn still_deletes(
        &mut self,
        kind: archive_retention::Kind,
        id: &str,
        now: u64,
        agents: AgentFacts,
    ) -> bool {
        let decision = self
            .prune_candidates(agents)
            .into_iter()
            .find(|candidate| candidate.kind == kind && candidate.id == id)
            .map(|candidate| archive_retention::decide(&candidate, self.archive_retention(), now));
        match decision {
            Some(archive_retention::Decision::Delete) => true,
            Some(archive_retention::Decision::CleanupThenDelete(_)) => {
                self.prune_round.worktree_failed += 1;
                false
            }
            _ => false,
        }
    }

    /// 消す依頼を、消すスレッドに送ります（`resume` は、消し始めの記録がある続き）。その場で結果が決まったとき（メモリ上の
    /// データベース・スレッドを起動できない）は、結果を返します。
    pub(crate) fn queue_delete(
        &mut self,
        kind: archive_retention::Kind,
        id: &str,
        now: u64,
        resume: bool,
        agents: AgentFacts,
    ) -> Option<ArchiveDeleted> {
        use archive_retention::Kind;
        // スレッドが決め直すのに使う、今の設定と様子を渡しておく。
        self.share_prune_gate(agents);
        let db = self.db.as_mut()?;
        let members = match kind {
            Kind::Channel => db.channel_agents(id).unwrap_or_default(),
            Kind::Agent => vec![id.to_owned()],
        };
        let data_dir = self.data_dir.clone();
        let Some(path) = db.file_path() else {
            // メモリの上のデータベースは、その場で消す（今決めたばかりなので、決め直さない）。
            let result =
                archive_retention::delete_retrying(db, kind, id, data_dir.as_deref(), |_| true)
                    .map_err(|error| error.to_string());
            return Some((kind, id.to_owned(), members, result));
        };
        self.deleting.insert((kind, id.to_owned()));
        let mut job = DeleteJob {
            db_path: path,
            data_dir,
            kind,
            id: id.to_owned(),
            members,
            now,
            resume,
        };
        // 消すスレッドは 1 本だけで、依頼を 1 つずつ流す（別々のつながりで同時に書くと、データベースが塞がって失敗するため）。
        // スレッドが終わっていれば（送れなければ）、起動し直して送り直す。
        for _ in 0..2 {
            match self.delete_worker().send(job) {
                Ok(()) => return None,
                Err(mpsc::SendError(back)) => {
                    self.delete_jobs = None;
                    job = back;
                }
            }
        }
        Some((
            job.kind,
            job.id,
            job.members,
            Err("消す糸を立てられませんでした".to_owned()),
        ))
    }

    /// 古いアーカイブのチャンネルを消す、ただ 1 本の別のスレッドへの送信側（まだ無ければ起動する）。
    /// アプリの非同期の実行器ではなく専用のスレッドにする（受信側で待ち続けるので、実行器を閉じるときに止めないため）。
    fn delete_worker(&mut self) -> Sender<DeleteJob> {
        if let Some(jobs) = &self.delete_jobs {
            return jobs.clone();
        }
        let (jobs, receiver) = mpsc::channel::<DeleteJob>();
        let results = self.archive_deletes.0.clone();
        let gate = self.prune_gate.clone();
        let spawned = std::thread::Builder::new()
            .name("archive-prune".to_owned())
            .spawn(move || {
                // つながりは 1 つを使い回す（開けなかったら、次の依頼でまた開く）。
                let mut db: Option<Db> = None;
                for job in receiver {
                    if db.is_none() {
                        db = Db::open(&job.db_path).ok();
                    }
                    // 自分の番が来たとき（と待ち直すたび）に、そのときの設定と様子で決め直す。
                    // 消し始めの印がある続きは、もう戻せないので決め直さない。
                    let still_delete = |db: &Db| {
                        job.resume || gate_allows_delete(db, &gate, job.kind, &job.id, job.now)
                    };
                    let result = match db.as_mut() {
                        Some(db) => archive_retention::delete_retrying(
                            db,
                            job.kind,
                            &job.id,
                            job.data_dir.as_deref(),
                            still_delete,
                        )
                        .map_err(|error| format!("削除できません: {error}")),
                        None => Err("データベースを開けません".to_owned()),
                    };
                    let _ = results.send((job.kind, job.id, job.members, result));
                    crate::wake::wake();
                }
            });
        if spawned.is_ok() {
            self.delete_jobs = Some(jobs.clone());
        }
        jobs
    }

    /// 消すスレッドが決め直すのに使う、今の設定と、画面が持っている様子の写しを渡します。
    pub(crate) fn share_prune_gate(&self, agents: AgentFacts) {
        let shared = (self.archive_retention(), self.candidate_facts(agents));
        *self
            .prune_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(shared);
    }

    /// 前に消し始めて途中で止まったもの（消し始めの記録がある物）。
    pub(crate) fn started_deletions(&self) -> Vec<(archive_retention::Kind, String)> {
        self.db
            .as_ref()
            .and_then(|db| db.started_deletions().ok())
            .unwrap_or_default()
    }

    /// 届いた、消した結果を 1 つ取り出します。
    pub(crate) fn take_deleted(&mut self) -> Option<ArchiveDeleted> {
        self.archive_deletes.1.try_recv().ok()
    }

    /// 消した結果を数え、チャンネルなら、覚えている物からも外します。消していれば真を返します（消す前に戻されていれば
    /// （`Gone`）数えない）。エージェントの名簿と下書きは、続けて画面側が片付けます。
    pub(crate) fn archive_deleted(
        &mut self,
        kind: archive_retention::Kind,
        id: &str,
        result: Result<archive_retention::Outcome, String>,
    ) -> bool {
        use archive_retention::{Kind, Outcome};
        self.deleting.remove(&(kind, id.to_owned()));
        // 設定の画面に出す、数と名前も数え直す。
        self.prune_preview.forget();
        match result {
            Ok(Outcome::Withdrawn) => self.prune_round.withdrawn += 1,
            Ok(Outcome::Deleted(deleted)) => {
                if kind == Kind::Channel {
                    self.deleted_channels.insert(id.to_owned());
                    // その中の投稿の「後で見る」の記録も外す。
                    if self.saved.forget_channel(id) {
                        self.save_saved();
                    }
                    self.thread_names.forget_channel(id);
                }
                self.archived_channel_count = None;
                self.prune_round.deleted += 1;
                self.prune_round.file_failed += deleted.file_failed;
                return true;
            }
            Ok(Outcome::Gone) => {}
            Err(error) => {
                let what = match kind {
                    Kind::Channel => "チャンネル",
                    Kind::Agent => "エージェント",
                };
                eprintln!("古いアーカイブの{what}（{id}）を削除できませんでした: {error}");
                self.prune_round.delete_failed += 1;
            }
        }
        false
    }

    /// 待っている片付けと削除が無くなったら、知らせる数を返して数え直します。
    pub(crate) fn finish_prune_round(&mut self) -> Option<archive_retention::Round> {
        self.prune_round.pending = self.pruning.len() + self.deleting.len();
        if self.prune_round.waiting() || !self.prune_round.has_news() {
            return None;
        }
        let round = std::mem::take(&mut self.prune_round);
        self.last_prune_report = Some(round);
        self.prune_preview.forget();
        Some(round)
    }
}
