//! 古いアーカイブの片付け。取り消せない削除なので、消す条件は `archive_retention::decide` だけで決めます。

use super::{Core, Effect, worktrees::InUseCheck};
use crate::{archive_retention, db::Db, l10n::L10n, scheduled::Scheduled, store, worktree};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    time::Instant,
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

/// 消すスレッドが決め直すのに使う、今の設定と様子のコピー。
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
    pub shown: Arc<archive_retention::Preview>,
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

    fn fresh(&self, now: f64) -> bool {
        self.at
            .is_some_and(|at| now - at < archive_retention::PREVIEW_REFRESH_SECS)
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
                let main = stored.workspace.filter(|_| stored.branch.is_some());
                let others = stored.work_folders.iter();
                main.into_iter()
                    .chain(others.filter_map(crate::work_folder::WorkFolder::worktree))
                    .find(|path| {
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

/// アーカイブのウィンドウに出すもの。チャンネルと、チャンネルごとのエージェントは別々のダイアログにします。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ArchiveKind {
    Channels,
    /// そのチャンネル（ID）のエージェント。
    Agents(String),
}

/// アーカイブしたエージェントとチャンネル（ID と名前、新しく閉じた順）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Archived {
    pub agents: Vec<(String, String)>,
    pub channels: Vec<(String, String)>,
    /// 片付けられる worktree のあるエージェント（キー）。一覧を作るときに一度だけ調べる（描くたびにフォルダや DB を見ない）。
    pub worktrees: HashSet<String>,
    /// 読めなかった。中身は前に読めた物で、無ければ空。
    pub failed: bool,
}

impl Archived {
    /// チャンネル（アーカイブした時刻、ID、名前）の一覧。新しく閉じた順に並べます。
    pub(crate) fn of_channels(channels: &[(u64, String, String)]) -> Self {
        let mut channels = channels.to_vec();
        channels.sort_by_key(|item| std::cmp::Reverse(item.0));
        Self {
            channels: channels
                .into_iter()
                .map(|(_, id, name)| (id, name))
                .collect(),
            ..Self::default()
        }
    }
}

/// アーカイブしたチャンネルの覚え。左の列の数と、投稿の検索の選択肢に使います（描くたびに DB を読まない）。
///
/// アーカイブ、復元、削除のときに `forget` で古い物とし、次に使うときに読み直します。
#[derive(Default)]
pub(crate) struct ClosedChannels {
    /// 一度でも読めたか。
    known: Cell<bool>,
    list: RefCell<Arc<Vec<(u64, String, String)>>>,
    state: Cell<ClosedState>,
}

#[derive(Clone, Copy, Default)]
enum ClosedState {
    /// 読み直す必要がある。
    #[default]
    Stale,
    Fresh,
    /// 読めなかったので、この時刻まで読み直さない。それまでは、前に読めた物を使う。
    Failed(Instant),
}

impl ClosedChannels {
    pub(crate) fn forget(&mut self) {
        self.state.set(ClosedState::Stale);
    }
}

impl Core {
    /// アーカイブしたチャンネル（アーカイブした時刻、ID、名前）。変わっていなければ、前と同じ `Arc` を返します。
    pub(crate) fn closed_channels(&self) -> Arc<Vec<(u64, String, String)>> {
        let known = &self.closed_channels;
        let read = match known.state.get() {
            ClosedState::Stale => true,
            ClosedState::Fresh => false,
            ClosedState::Failed(until) => Instant::now() >= until,
        };
        if read {
            // 読めなかったときは、0 件と覚えない。
            match self.read_closed_channels() {
                Ok(list) => {
                    known.list.replace(Arc::new(list));
                    known.state.set(ClosedState::Fresh);
                    known.known.set(true);
                }
                Err(_) => {
                    let until = Instant::now() + crate::channel::ARCHIVE_RETRY;
                    known.state.set(ClosedState::Failed(until));
                }
            }
        }
        #[cfg(all(test, debug_assertions))]
        self.check_closed_channels();
        Arc::clone(&known.list.borrow())
    }

    /// アーカイブしたチャンネルを、まだ一度も読めていないか（`closed_channels` の空の一覧が、0 件という意味ではない）。
    pub(crate) fn closed_channels_unread(&self) -> bool {
        self.closed_channels();
        !self.closed_channels.known.get()
    }

    /// アーカイブしたチャンネルを読めず、読み直しを待っているか。画面は `ARCHIVE_RETRY` 後の描き直しを頼む。
    pub(crate) fn closed_channels_failed(&self) -> bool {
        self.closed_channels();
        matches!(self.closed_channels.state.get(), ClosedState::Failed(_))
    }

    /// 覚えを捨て忘れた操作があれば、テストで気づけるようにします。別のスレッドで消している間は、消えるのが先に DB に出るので
    /// 比べません。時刻はテストが DB で直接変えるので、ID だけを比べます。
    #[cfg(all(test, debug_assertions))]
    fn check_closed_channels(&self) {
        let known = &self.closed_channels;
        if !matches!(known.state.get(), ClosedState::Fresh) || !self.deleting.is_empty() {
            return;
        }
        let ids = |list: &[(u64, String, String)]| {
            list.iter()
                .map(|(_, id, _)| id.clone())
                .collect::<HashSet<_>>()
        };
        if let Ok(now) = self.read_closed_channels() {
            assert_eq!(
                ids(&known.list.borrow()),
                ids(&now),
                "アーカイブの一覧の覚えが古い"
            );
        }
    }

    /// アーカイブして、いま開いていないチャンネル（アーカイブした時刻、ID、名前）を DB から読みます。
    fn read_closed_channels(&self) -> rusqlite::Result<Vec<(u64, String, String)>> {
        let Some(db) = &self.db else {
            return Ok(Vec::new());
        };
        let mut list = db.archived_channels()?;
        list.retain(|(_, id, _)| !self.channels.iter().any(|open| &open.id == id));
        Ok(list)
    }

    /// アーカイブしたチャンネルか、チャンネル（ID）のエージェントを、データベースから読んで並べます（新しく閉じた順）。
    /// 読めなければ空の一覧を返します（テスト用）。
    #[cfg(test)]
    pub(crate) fn archived(&self, kind: &ArchiveKind) -> Archived {
        self.read_archived(kind).unwrap_or_default()
    }

    /// `archived` と同じ一覧を、読めなかったことが分かる形で返します。
    pub(crate) fn read_archived(&self, kind: &ArchiveKind) -> rusqlite::Result<Archived> {
        let ArchiveKind::Agents(channel) = kind else {
            return Ok(Archived::of_channels(&self.read_closed_channels()?));
        };
        let Some(db) = &self.db else {
            return Ok(Archived::default());
        };
        let mut agents: Vec<(u64, String, String)> = db
            .load_agents()?
            .into_iter()
            .filter(|stored| match self.agent_index(&stored.id) {
                Some(index) => {
                    self.agents[index].archived && self.agents[index].channel == *channel
                }
                None => stored.archived && stored.channel == *channel,
            })
            .map(|stored| {
                let name = self
                    .agent_index(&stored.id)
                    .map(|index| self.agents[index].name.clone())
                    .unwrap_or(stored.name);
                (stored.updated_at, stored.id, name)
            })
            .collect();
        agents.sort_by_key(|item| std::cmp::Reverse(item.0));
        let worktrees = agents
            .iter()
            .filter(|(_, key, _)| self.archived_worktree(key).is_some())
            .map(|(_, key, _)| key.clone())
            .collect();
        Ok(Archived {
            agents: agents.into_iter().map(|(_, id, name)| (id, name)).collect(),
            worktrees,
            ..Archived::default()
        })
    }

    /// 今の「古いアーカイブを消す」の設定（このバージョンの知らない設定は、消さないものとして扱う）。
    pub(crate) fn archive_retention(&self) -> archive_retention::Retention {
        self.settings
            .archive_retention
            .unwrap_or(archive_retention::Retention::Never)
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

    /// 消すかを決める材料。片付けや削除を始めると変わるので、判定のたびに作り直します（使い回さない）。
    pub(crate) fn candidate_facts(&self) -> CandidateFacts {
        CandidateFacts {
            open_channels: self
                .channels
                .iter()
                .map(|channel| channel.id.clone())
                .collect(),
            // 読み込んだエージェント（ID → 作業中か確認待ちか）。
            loaded: self
                .agents
                .iter()
                .map(|agent| (agent.key.clone(), agent.busy || agent.waits_for_human()))
                .collect(),
            preparing: self
                .preparing_worktrees
                .union(&self.cleaning_worktrees)
                .cloned()
                .collect(),
            scheduled: self.scheduled.clone(),
        }
    }

    /// アーカイブしたチャンネル（開いていないもの）の、消すかを決める様子。
    /// 片付けのときに使う（6 時間ごとと、worktree が片付いたとき）。設定の画面の数え直しは別のスレッド（`prune_preview`）。
    pub(crate) fn prune_candidates(&self) -> Vec<archive_retention::Candidate> {
        self.db
            .as_ref()
            .map(|db| build_candidates(db, &self.candidate_facts()))
            .unwrap_or_default()
    }

    /// 見通しを数え直す頃か（アーカイブ・復元・削除・設定の変更の後と、`PREVIEW_REFRESH_SECS` ごと）。別のスレッドで数えた
    /// 結果が届いていれば、先に受け取ります。
    pub(crate) fn preview_is_old(&mut self, now: f64) -> bool {
        self.receive_preview(now);
        !self.prune_preview.fresh(now) && self.prune_preview.loading.is_none()
    }

    /// 別のスレッドで数え終わった見通しを受け取ります。
    fn receive_preview(&mut self, now: f64) {
        if let Some(receiver) = &self.prune_preview.loading {
            match receiver.try_recv() {
                Ok(shown) => {
                    self.prune_preview.shown = Arc::new(shown);
                    self.prune_preview.at = Some(now);
                    self.prune_preview.loading = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.prune_preview.loading = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// 見通しを数え直します（`decide` の結果から数える）。データベースとフォルダを読むので別のスレッドで数え、届くまでは
    /// 前の見通しを残します。
    pub(crate) fn refresh_preview(&mut self, now: f64) {
        use archive_retention::preview;
        let facts = self.candidate_facts();
        let current = self.archive_retention();
        match self.db.as_ref().and_then(Db::file_path) {
            Some(path) => {
                let (tx, rx) = mpsc::channel();
                self.rt.spawn_blocking(move || {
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
                let shown = preview(&candidates, current, store::now_secs());
                self.prune_preview.shown = Arc::new(shown);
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
    ) -> bool {
        let decision = self
            .prune_candidates()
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
    fn send_delete(
        &mut self,
        kind: archive_retention::Kind,
        id: &str,
        now: u64,
        resume: bool,
    ) -> Option<ArchiveDeleted> {
        use archive_retention::Kind;
        // スレッドが決め直すのに使う、今の設定と様子を渡しておく。
        self.share_prune_gate();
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

    /// 消すスレッドが決め直すのに使う、今の設定と様子のコピーを渡します。
    pub(crate) fn share_prune_gate(&self) {
        let shared = (self.archive_retention(), self.candidate_facts());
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
    /// （`Gone`）数えない）。名簿と下書きは、続けて `archive_deleted` が片付けます。
    fn count_deleted(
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
                self.closed_channels.forget();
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

    /// 古いアーカイブを片付ける頃なら片付けます（起動して `FIRST_DELAY_SECS` のあと、そのあとは `INTERVAL_SECS` ごと）。
    pub(crate) fn prune_archives_when_due(&mut self, now: f64) {
        self.receive_preview(now);
        match self.prune_due(now) {
            PruneDue::No => {}
            // 前に消し始めて途中で止まったものは、最初の片付けを待たずにすぐ消し切る。
            PruneDue::Resume => self.resume_started_deletions(),
            PruneDue::Prune => self.prune_archives(store::now_secs()),
        }
    }

    /// 設定の画面に出す、消すものの見通し（`refresh_preview`）。
    pub(crate) fn archive_preview(&mut self, now: f64) -> archive_retention::Preview {
        self.keep_preview_fresh(now);
        archive_retention::Preview::clone(&self.prune_preview.shown)
    }

    /// 見通しが古ければ、数え直しを始めます。
    pub(crate) fn keep_preview_fresh(&mut self, now: f64) {
        if self.preview_is_old(now) {
            self.refresh_preview(now);
        }
    }

    /// 設定の日数より前に最後に動いた、アーカイブしたチャンネルを丸ごと消します（`now` は今の時刻・秒）。
    /// メンバーに worktree が残っていれば先に 1 つずつ片付け（`cleanup_before_prune`。何も失わない）、すべて片付いたら消す。
    /// 作業中・確認待ち・予約のあるもの・画面に読み込んだままのものは消さない。消した数と残した数はトーストで知らせる。
    pub(crate) fn prune_archives(&mut self, now: u64) {
        use archive_retention::Decision;
        if self.archive_retention().days().is_none() {
            return;
        }
        for candidate in self.prune_candidates() {
            let target = (candidate.kind, candidate.id.clone());
            match self.prune_decision(&candidate, now) {
                // 消す頃だが残すものは、設定の画面にわけごとの数を出す（6 時間ごとに知らせ直さない）。
                Decision::Keep | Decision::Hold(_) => {}
                Decision::Delete => self.start_delete(candidate.kind, &candidate.id, now),
                Decision::CleanupThenDelete(worktrees) => {
                    // 片付けは裏で始まるので、その間にほかのものがこの worktree を使い始めるかもしれない。
                    // worktree を消す直前に確かめ直し、使われていれば片付けずに残す（候補を作るときと同じ扱い）。
                    let deleting: Vec<String> = candidate
                        .members
                        .iter()
                        .map(|member| member.key.clone())
                        .collect();
                    let channel = (candidate.kind == archive_retention::Kind::Channel)
                        .then(|| candidate.id.clone());
                    let db_path = self.db.as_ref().and_then(|db| db.file_path());
                    let mut wait = PruneWait {
                        now,
                        ..PruneWait::default()
                    };
                    for (key, _) in worktrees {
                        let check = db_path.clone().map(|db_path| InUseCheck {
                            db_path,
                            deleting: deleting.clone(),
                            channel: channel.clone(),
                        });
                        if self.cleanup_before_prune(&key, check) {
                            wait.pending.insert(key);
                        } else {
                            wait.failed = true;
                        }
                    }
                    self.wait_for_worktrees(target, wait);
                }
            }
        }
        self.report_prune_round();
    }

    /// 古いアーカイブを消す前の worktree の片付けが 1 つ終わったら、そのチャンネルの待ちを減らします。
    /// すべて終わって、どれも片付いていれば、その時の設定と様子で決め直し（待つ間に設定を変えた・戻してアーカイブし直した
    /// なら消さない）、消すと決まったときだけ消します。片付かないものがあれば消さずに残します（次の回にまた試す）。
    pub(crate) fn prune_worktree_done(&mut self, key: &str, cleaned: bool) {
        match self.worktree_done(key, cleaned) {
            WorktreesDone::Waiting => return,
            WorktreesDone::Failed => {}
            WorktreesDone::Cleaned { kind, id, now } => {
                if self.still_deletes(kind, &id, now) {
                    self.start_delete(kind, &id, now);
                }
            }
        }
        self.report_prune_round();
    }

    /// アーカイブしたチャンネル（丸ごと）かエージェント（名前と顔は名簿に残す）を消すのを、裏の糸で始めます
    /// （会話の行の CASCADE とファイルの削除で画面を止めない）。データベースのファイルが無い（メモリの上の）ときは、
    /// その場で消します。結果は `archive_deleted` が受け取る。
    /// `now` は消すと決めたときの時刻（秒）で、糸が自分の番で決め直すときにも使う。
    pub(crate) fn start_delete(&mut self, kind: archive_retention::Kind, id: &str, now: u64) {
        self.queue_delete(kind, id, now, false);
    }

    /// 前に消し始めて途中で止まったもの（消し始めの印があるもの）を、最初の片付けを待たずに続けて消し切ります
    /// （起動して最初に描くとき）。もう戻せないので、設定や様子で決め直しません。
    pub(crate) fn resume_started_deletions(&mut self) {
        for (kind, id) in self.started_deletions() {
            if !self.deleting.contains(&(kind, id.clone())) {
                self.queue_delete(kind, &id, store::now_secs(), true);
            }
        }
        self.report_prune_round();
    }

    /// 消す依頼を、消すスレッドに送ります（`send_delete`。`resume` は、消し始めの記録がある続き）。
    pub(crate) fn queue_delete(
        &mut self,
        kind: archive_retention::Kind,
        id: &str,
        now: u64,
        resume: bool,
    ) {
        if let Some((kind, id, members, result)) = self.send_delete(kind, id, now, resume) {
            self.archive_deleted(kind, id, members, result);
        }
    }

    /// 裏で消したチャンネルの結果を受け取ります。消している最中は、糸が決め直すのに使う設定と様子を渡し直します。
    pub(crate) fn finish_archive_deletes(&mut self) {
        while let Some((kind, id, members, result)) = self.take_deleted() {
            self.archive_deleted(kind, id, members, result);
        }
        if !self.deleting.is_empty() {
            self.share_prune_gate();
        }
    }

    /// アーカイブを消した結果を数えます。消す前に戻されていれば（`Gone`）数えません。
    /// チャンネルなら、メンバーと名簿の名前を外します。エージェントなら、名前と顔を名簿の形（`departed`）に変えて残し、
    /// チャンネルに残る投稿の書き手を出せるようにします。
    pub(crate) fn archive_deleted(
        &mut self,
        kind: archive_retention::Kind,
        id: String,
        members: Vec<String>,
        result: Result<archive_retention::Outcome, String>,
    ) {
        use archive_retention::Kind;
        let deleted = self.count_deleted(kind, &id, result);
        if deleted {
            match kind {
                Kind::Channel => {
                    for key in &members {
                        self.archived_agents.remove(key);
                    }
                    // 前に消したメンバーの名簿も、チャンネルと一緒に消えた。
                    self.archived_agents
                        .retain(|_, agent| !(agent.departed && agent.channel == id));
                    // そのチャンネルとその中のスレッドの下書き（文・画像・チップ）も消す。
                    self.effects.push(Effect::ChannelDeleted(id));
                }
                Kind::Agent => {
                    if let Some(agent) = self.archived_agents.get_mut(&id) {
                        agent.departed = true;
                        agent.left_at = store::now_secs();
                    }
                    // 裏のコマンドも止める（もう誰にも見えない。知らせの予約はデータベースと一緒に消えた）。
                    self.background.stop_agent(&id);
                    // アーカイブで閉じているはずだが、残っていれば閉じる。
                    for agent in self.agents.iter().filter(|agent| agent.key == id) {
                        crate::provider::close_live(
                            &agent.live,
                            crate::provider::CloseCause::Deleted,
                        );
                        agent.mcp.stop_all();
                    }
                }
            }
        }
        self.report_prune_round();
    }

    /// 待っている片付けと削除が無くなったら、消した数と残した数をわけごとに知らせ、数え直します（黙って消さない）。
    pub(crate) fn report_prune_round(&mut self) {
        let Some(round) = self.finish_prune_round() else {
            return;
        };
        let l = self.l.clone();
        let count = |key: &str, count: usize| l.t(key).replace("{count}", &count.to_string());
        if round.deleted > 0 {
            self.succeed(count("archive_pruned", round.deleted));
        }
        // 積んだあとに決め直して取りやめたもの（失ったものは無いので、ふつうの知らせ）。
        if round.withdrawn > 0 {
            self.inform(count("archive_prune_withdrawn", round.withdrawn));
        }
        for (key, number) in [
            ("archive_prune_kept", round.worktree_failed),
            ("archive_prune_delete_failed", round.delete_failed),
            ("archive_prune_file_failed", round.file_failed),
        ] {
            if number > 0 {
                self.warn(count(key, number));
            }
        }
        // 開いているアーカイブの一覧を読み直す（消した行を外す）。
        self.effects.push(Effect::ArchiveListChanged);
    }

    /// 古いアーカイブを消す日数の名前（今なら消える数があれば添える）。
    pub(crate) fn retention_label(
        &self,
        retention: crate::archive_retention::Retention,
        preview: &crate::archive_retention::Preview,
    ) -> String {
        retention_label(&self.l, retention, preview)
    }

    /// 古いアーカイブを消す設定の下に出す文（決まり・次に消えるもの・残すもの）。
    pub(crate) fn retention_lines(
        &self,
        preview: &crate::archive_retention::Preview,
    ) -> Vec<String> {
        retention_lines(&self.l, preview)
    }
}

/// 古いアーカイブを消す日数の名前（今なら消える数があれば添える）。
pub(crate) fn retention_label(
    l: &L10n,
    retention: crate::archive_retention::Retention,
    preview: &crate::archive_retention::Preview,
) -> String {
    let text = match retention.days() {
        Some(days) => l
            .t("archive_retention_days")
            .replace("{count}", &days.to_string()),
        None => l.t("archive_retention_never"),
    };
    let count = preview.counts[retention.index()];
    if count == 0 {
        return text;
    }
    let would = l.t("archive_retention_would_delete");
    format!("{text} · {}", would.replace("{count}", &count.to_string()))
}

/// 古いアーカイブを消す設定の下に出す文（決まり・次に消えるもの・残すもの）。
pub(crate) fn retention_lines(
    l: &L10n,
    preview: &crate::archive_retention::Preview,
) -> Vec<String> {
    use crate::archive_retention::Hold;
    let separator = l.t("list_separator");
    let mut lines = vec![l.t("archive_retention_help")];
    if !preview.names.is_empty() {
        // 名前はチャンネルなら `#名前`、エージェントなら `@名前` の形で届く。
        lines.push(
            l.t("archive_retention_next")
                .replace(
                    "{delay}",
                    &crate::archive_retention::first_delay_minutes().to_string(),
                )
                .replace(
                    "{interval}",
                    &crate::archive_retention::interval_hours().to_string(),
                )
                .replace("{names}", &preview.names.join(&separator)),
        );
    }
    // 消す頃だが残すものを、わけごとの数で出す（作業中・予約・用意中・読み込んだまま・時刻が読めない）。
    let held: Vec<String> = Hold::ALL
        .iter()
        .filter(|hold| preview.held[hold.index()] > 0)
        .map(|hold| {
            l.t(hold.label_key())
                .replace("{count}", &preview.held[hold.index()].to_string())
        })
        .collect();
    if !held.is_empty() {
        lines.push(
            l.t("archive_retention_held")
                .replace("{reasons}", &held.join(&separator)),
        );
    }
    lines
}
