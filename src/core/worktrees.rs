//! エージェントの worktree の用意（node_modules）と片付け。始める条件と、結果の反映を受け持ちます。
//! 失われる作業の判定と控えの作成は `crate::worktree` が行います。

use super::{Core, Effect};
use crate::{db::Db, l10n::L10n, work_folder::WorkFolder, worktree};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// 裏で node_modules を用意している様子（エージェントのキーと、出来事）。
pub(crate) type WorktreePrepare = (String, PrepareEvent);

/// node_modules を用意している間の出来事。
pub(crate) enum PrepareEvent {
    /// install を流し始めた（worktree からの相対のフォルダとコマンド）。
    Installing(String, &'static str),
    /// 用意が終わった。
    Done(crate::node_modules::Prepared),
}

/// node_modules を用意している間の様子。文にしないで持ち、一覧の行に出すときに、そのときの言語の文言にします
/// （用意の途中で言語を変えても、前の言語の文が残らないように）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Preparing {
    /// 元のフォルダから写している。
    Copying,
    /// install を流している（worktree からの相対のフォルダとコマンド）。
    Installing(String, &'static str),
}

impl Preparing {
    pub(crate) fn text(&self, l: &L10n) -> String {
        match self {
            Self::Copying => l.t("worktree_preparing_row"),
            Self::Installing(dir, command) => {
                let at = if dir.is_empty() {
                    l.t("worktree_top_dir")
                } else {
                    dir.clone()
                };
                let what = l
                    .t("worktree_command_at")
                    .replace("{command}", command)
                    .replace("{dir}", &at);
                l.t("worktree_installing").replace("{command}", &what)
            }
        }
    }
}

/// 裏で片付けた worktree の結果（エージェントのキーと、片付けた結果）。
pub(crate) type WorktreeCleanup = (String, CleanupOutcome);

/// アーカイブしてから worktree を自動で消すまでの秒数（「元に戻す」のトーストより長くする）。
pub(crate) const AUTO_CLEANUP_DELAY_SECS: f64 = 30.0;

/// 裏のコマンドや node_modules の準備、ターミナルのタブ、ほかの削除が終わるのを待つ間、見直す間隔。
const AUTO_CLEANUP_RETRY: Duration = Duration::from_secs(2);

/// worktree を自動で消す予定。
pub(crate) struct AutoCleanup {
    /// 消す時刻（次の [`Core::auto_cleanup_tick`] で決める）。
    at: Option<f64>,
    /// チャンネルごとアーカイブしたときの、そのチャンネル。
    channel: Option<String>,
    /// この予定で削除を始めた（始める前に手動で削除したときは、手動の知らせ方をする）。
    started: bool,
}

/// 自動では消さずに残した理由。
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum KeptReason {
    /// ほかのエージェントかチャンネルが使っている。
    InUse,
    /// 閉じたチャンネルのターミナルのタブが使っている（画面に出ないので、閉じるのを待てない）。
    Terminal,
    /// ロックかサブモジュールがあって削除できなかった。知らせる文を持つ。
    Refused(String),
    /// git の操作に失敗して削除できなかった。エラーの詳細を持つ。
    Failed(String),
}

/// 自動では消さずに残し、まだ知らせていない worktree。
pub(crate) struct KeptWorktree {
    key: String,
    name: String,
    channel: Option<String>,
    reason: KeptReason,
}

/// worktree の片付けの結果。
pub(crate) enum CleanupOutcome {
    /// 片付けを流した（片付けた・断った）。
    Ran(Result<worktree::Removal, worktree::RemoveError>),
    /// 古いアーカイブを消す前の片付けで、消す直前に確かめ直したら、ほかのものがその worktree を使っていたので
    /// 片付けずに残した。
    InUse,
    /// 2 つ以上の worktree のうち 1 つを片付けた。残りの結果は、続けてほかの結果で 1 度だけ届く。
    Partly(worktree::Removal),
    /// 古いアーカイブを消す前の片付けで、順番を待つ間にアプリを閉じ始めたので、まだ始めていない分を残した。
    Postponed,
}

/// 古いアーカイブを消す前の片付けで、worktree を消す直前に確かめ直すための材料（`Db::workspace_in_use` に渡す）。
pub(crate) struct InUseCheck {
    pub db_path: PathBuf,
    /// 一緒に消すエージェント。
    pub deleting: Vec<String>,
    /// チャンネルごと消すときのチャンネル。
    pub channel: Option<String>,
}

/// install の終わり方の短い説明（失敗の知らせに添える）。
pub(crate) fn install_end_text(end: crate::node_modules::InstallEnd, l: &L10n) -> String {
    use crate::node_modules::InstallEnd;
    match end {
        InstallEnd::Exited(code) => l
            .t("worktree_install_exit")
            .replace("{code}", &code.to_string()),
        InstallEnd::TimedOut => l.t("worktree_install_timed_out").replace(
            "{minutes}",
            &(crate::node_modules::INSTALL_TIMEOUT.as_secs() / 60).to_string(),
        ),
        InstallEnd::NotStarted => l.t("worktree_install_not_started"),
        InstallEnd::NotMarked => l.t("worktree_install_not_marked"),
    }
}

/// worktree に node_modules を用意したことの知らせ（何も写さず install もしなかったら `None`）。
pub(crate) fn prepared_text(
    prepared: &crate::node_modules::Prepared,
    name: &str,
    l: &L10n,
) -> Option<String> {
    let separator = l.t("list_separator");
    let place = |dir: &str| {
        if dir.is_empty() {
            "node_modules".to_owned()
        } else {
            format!("{dir}/node_modules")
        }
    };
    let at = |dir: &str| {
        if dir.is_empty() {
            l.t("worktree_top_dir")
        } else {
            dir.to_owned()
        }
    };
    let mut parts = Vec::new();
    if !prepared.cloned.is_empty() {
        let paths: Vec<String> = prepared.cloned.iter().map(|dir| place(dir)).collect();
        parts.push(
            l.t("worktree_prepared_cloned")
                .replace("{paths}", &paths.join(&separator)),
        );
    }
    let not_copied = prepared.not_copied();
    if !not_copied.is_empty() {
        let paths: Vec<String> = not_copied.iter().map(|dir| place(dir)).collect();
        parts.push(
            l.t("worktree_prepared_not_copied")
                .replace("{paths}", &paths.join(&separator)),
        );
    }
    let (ok, failed): (Vec<_>, Vec<_>) = prepared.installs.iter().partition(|install| install.ok());
    if !ok.is_empty() {
        let commands: Vec<String> = ok
            .iter()
            .map(|install| {
                l.t("worktree_command_at")
                    .replace("{command}", install.command)
                    .replace("{dir}", &at(&install.dir))
            })
            .collect();
        parts.push(
            l.t("worktree_prepared_installed")
                .replace("{commands}", &commands.join(&separator)),
        );
    }
    if !failed.is_empty() {
        let commands: Vec<String> = failed
            .iter()
            .map(|install| {
                l.t("worktree_command_failed_at")
                    .replace("{command}", install.command)
                    .replace("{dir}", &at(&install.dir))
                    .replace("{code}", &install_end_text(install.end, l))
            })
            .collect();
        parts.push(
            l.t("worktree_prepared_install_failed")
                .replace("{commands}", &commands.join(&separator)),
        );
    }
    if parts.is_empty() {
        return None;
    }
    parts.insert(0, l.t("worktree_prepared").replace("{name}", name));
    Some(parts.join("\n"))
}

/// worktree を片付けたことの知らせ。何を残したか（未コミットの変更の控え・手元にしか無いコミットのあるブランチ）を添える。
pub(crate) fn cleanup_text(removal: &worktree::Removal, name: &str, l: &L10n) -> String {
    let mut parts = vec![l.t("worktree_cleaned").replace("{name}", name)];
    if let Some(backup) = &removal.backup {
        parts.push(l.t("worktree_cleaned_backup").replace("{ref}", backup));
    }
    for branch in &removal.branches {
        match branch {
            worktree::BranchFate::Kept(branch, count) => parts.push(
                l.t("worktree_cleaned_kept_branch")
                    .replace("{branch}", branch)
                    .replace("{count}", &count.to_string()),
            ),
            worktree::BranchFate::InUse(branch) => {
                parts.push(
                    l.t("worktree_cleaned_in_use_branch")
                        .replace("{branch}", branch),
                );
            }
            worktree::BranchFate::Deleted(_) => {}
        }
    }
    parts.join("\n")
}

/// 片付けた（フォルダが無くなった）worktree を、エージェントの作業フォルダから外します。
fn forget_removed(
    workspace: &mut Option<PathBuf>,
    branch: &mut Option<String>,
    others: &mut Vec<WorkFolder>,
) {
    if branch.is_some() && workspace.as_ref().is_some_and(|path| !path.is_dir()) {
        *workspace = None;
        *branch = None;
    }
    others.retain(|folder| folder.path.is_dir() || folder.path == folder.source);
}

impl Core {
    /// アーカイブしたエージェント（キー）の、片付けられる worktree の 1 つ（1 つ目の作業フォルダの物があればそれ）。
    pub(crate) fn archived_worktree(&self, key: &str) -> Option<PathBuf> {
        self.archived_worktrees(key).pop()
    }

    /// アーカイブしたエージェント（キー）の、片付けられる worktree。専用の worktree（ブランチがある）で、フォルダが
    /// まだあるときだけ。読み込んでいないエージェントは保存したものから読む。1 つ目の作業フォルダの物が最後です。
    pub(crate) fn archived_worktrees(&self, key: &str) -> Vec<PathBuf> {
        let (workspace, branch, others) = match self.agent_index(key) {
            Some(index) => (
                self.agents[index].workspace.clone(),
                self.agents[index].branch.clone(),
                self.agents[index].work_folders.clone(),
            ),
            None => {
                let stored = self.db.as_ref().and_then(|db| db.agent(key).ok().flatten());
                let Some(stored) = stored else {
                    return Vec::new();
                };
                (stored.workspace, stored.branch, stored.work_folders)
            }
        };
        let others = others.iter().filter_map(WorkFolder::worktree);
        others
            .chain(workspace.filter(|_| branch.is_some()))
            .filter(|path| worktree::removable(path))
            .collect()
    }

    /// 作業フォルダ `workspace` を、エージェント `except` のほかに、アーカイブしていないエージェントが使っているか。
    /// 自分のフォルダが無いエージェント（以前のバージョンでフォルダなしで作った物）は、次の依頼でチャンネルの作業フォルダを
    /// 受け継ぐので、そのフォルダを使う物として数えます。
    pub(crate) fn workspace_shared(&self, workspace: &Path, except: Option<usize>) -> bool {
        self.agents.iter().enumerate().any(|(index, agent)| {
            Some(index) != except
                && !agent.archived
                && match &agent.workspace {
                    Some(folder) => folder == workspace,
                    None => self.agent_channel_folder(index).as_deref() == Some(workspace),
                }
        })
    }

    /// エージェントの worktree に node_modules を裏で用意し始めます（tanacode と同じく、終わるまで、そのエージェントには
    /// 指示を送らない）。画面を止めないよう待たず、終わったら `finish_worktree_prepares` が受け取る。
    /// 作業フォルダが 2 つ以上のエージェントの分は、1 つずつ順に用意します。
    pub(crate) fn start_prepare(&mut self, key: &str, root: PathBuf, path: PathBuf) {
        if self.preparing_worktrees.contains(key) {
            let queue = self.prepare_queue.entry(key.to_owned()).or_default();
            queue.push((root, path));
            return;
        }
        self.preparing_worktrees.insert(key.to_owned());
        self.preparing_notes
            .insert(key.to_owned(), Preparing::Copying);
        let tx = self.worktree_prepares.0.clone();
        let key = key.to_owned();
        self.rt.spawn(async move {
            let installing = |dir: &str, command: &'static str| {
                let _ = tx.send((
                    key.clone(),
                    PrepareEvent::Installing(dir.to_owned(), command),
                ));
                crate::wake::wake();
            };
            let prepared = crate::node_modules::prepare(&root, &path, installing).await;
            let _ = tx.send((key, PrepareEvent::Done(prepared)));
            crate::wake::wake();
        });
    }

    /// 前に用意の途中で止まった worktree（印が残っている）を、起動してから一度だけ探して、用意し直します
    /// （半端な node_modules は `node_modules::prepare` が作り直す）。
    pub(crate) fn resume_interrupted_prepares(&mut self) {
        if std::mem::replace(&mut self.checked_interrupted_prepares, true) {
            return;
        }
        let found: Vec<(String, PathBuf, PathBuf)> = self
            .agents
            .iter()
            .filter(|agent| !agent.archived)
            .flat_map(|agent| {
                let main = agent.workspace.clone().filter(|_| agent.branch.is_some());
                let others = agent.work_folders.iter().filter_map(WorkFolder::worktree);
                let paths: Vec<PathBuf> = main.into_iter().chain(others).collect();
                paths.into_iter().map(|path| (agent.key.clone(), path))
            })
            .filter_map(|(key, path)| {
                if worktree::containing(&path).as_ref() != Some(&path)
                    || !crate::node_modules::interrupted(&path)
                {
                    return None;
                }
                let root = worktree::root_of(&path)?;
                Some((key, root, path))
            })
            .collect();
        for (key, root, path) in found {
            self.start_prepare(&key, root, path);
        }
    }

    /// 裏で用意した結果を受け取り、そのエージェントに取っておいた指示を始められるようにし、何をしたかを知らせます
    /// （うまくいかなかったことがあれば注意として）。
    pub(crate) fn finish_worktree_prepares(&mut self) {
        while let Ok((key, event)) = self.worktree_prepares.1.try_recv() {
            let prepared = match event {
                // install は時間がかかるので、流している間は一覧のエージェントの行に様子を残す（tanacode の runInstall にならう）。
                PrepareEvent::Installing(dir, command) => {
                    self.preparing_notes
                        .insert(key, Preparing::Installing(dir, command));
                    continue;
                }
                PrepareEvent::Done(prepared) => prepared,
            };
            self.preparing_worktrees.remove(&key);
            self.preparing_notes.remove(&key);
            // 続けて用意する作業フォルダがあれば始める（すべて終わるまで、指示は待たせたまま）。
            let queue = self.prepare_queue.get_mut(&key);
            let next = queue.and_then(|queue| (!queue.is_empty()).then(|| queue.remove(0)));
            match next {
                Some((root, path)) => self.start_prepare(&key, root, path),
                None => {
                    self.prepare_queue.remove(&key);
                }
            }
            self.resume_inbox = true;
            // 用意を待って始められなかった予約を、すぐ見回り直す（予約は毎秒は見回らない）。
            if let Some(index) = self.agent_index(&key) {
                self.rewake_held_news(index);
            }
            let name = self
                .agent_index(&key)
                .map(|index| self.agents[index].name.clone())
                .unwrap_or_default();
            if let Some(text) = prepared_text(&prepared, &name, &self.l) {
                if prepared.has_trouble() {
                    self.warn(text);
                } else {
                    self.succeed(text);
                }
            }
        }
    }

    /// アーカイブしたエージェントの worktree の片付けを、裏で始めます（確認は出さない: 失われる作業は控えに残し、
    /// 手元にしか無いコミットのあるブランチは残し、submodule の中に失われる物があれば断るので、何も失わない）。
    /// 画面を止めないよう待たず、終わったら `finish_worktree_cleanups` が受け取る。
    /// 片付けを始めたら真を返します（片付ける物が無い・用意している・もう片付けているときは偽）。
    /// `in_use` があれば（古いアーカイブを消す前の片付け）、worktree を消す直前に、ほかのものが使っていないかを
    /// 確かめ直し、使っていれば片付けずに残します（`CleanupOutcome::InUse`）。
    /// 同じリポジトリの git を同時に動かすと失敗することがあるので、続けて呼んでも 1 つずつ順に片付けます
    /// （`worktree_turn`）。順番を待つ間も `cleaning_worktrees` に入れておき、復元と二重の削除を防ぎます。
    pub(crate) fn cleanup_worktree(&mut self, key: &str, in_use: Option<InUseCheck>) -> bool {
        self.start_cleanup(key, in_use, None)
    }

    /// 古いアーカイブを消す前の片付けを始めます（`cleanup_worktree` と同じ）。順番を待つ間にアプリを閉じ始めたら、
    /// 片付けずに次の回へ回します（`CleanupOutcome::Postponed`）。待つ数が多いと閉じる前の待ち時間の上限を過ぎ、
    /// git が途中で止まって半端なフォルダが残るためです。
    pub(super) fn cleanup_before_prune(&mut self, key: &str, in_use: Option<InUseCheck>) -> bool {
        let quitting = self.quit.postpone_prune.clone();
        self.start_cleanup(key, in_use, Some(quitting))
    }

    fn start_cleanup(
        &mut self,
        key: &str,
        in_use: Option<InUseCheck>,
        quitting: Option<Arc<AtomicBool>>,
    ) -> bool {
        let paths = self.archived_worktrees(key);
        if paths.is_empty() {
            return false;
        }
        // node_modules を用意している間は片付けない（作っている最中のフォルダを消さない）。終わってから片付けられる。
        if self.preparing_worktrees.contains(key) {
            self.warn(self.l.t("worktree_cleanup_preparing"));
            return false;
        }
        if self.cleaning_worktrees.contains(key) {
            return false;
        }
        self.cleaning_worktrees.insert(key.to_owned());
        let tx = self.worktree_cleanups.0.clone();
        let key = key.to_owned();
        // 消す worktree で動いている言語サーバーは、消す前に止める（同じフォルダを使うエージェントがいれば残す）。
        let paths: Vec<_> = paths
            .into_iter()
            .map(|path| {
                let servers = (!self.workspace_shared(&path, None))
                    .then(|| self.lsp.clone())
                    .filter(|manager| manager.serves(&path));
                (path, servers)
            })
            .collect();
        let in_use = in_use.map(Arc::new);
        let turn = self.worktree_turn.clone();
        self.rt.spawn(async move {
            // 失敗しても途中で落ちても、この変数が無くなると次の片付けへ順番が回る。
            let _turn = turn.lock().await;
            // 1 つ残しても、ほかの worktree は片付ける。
            let mut kept = false;
            let mut postponed = false;
            let mut failed = None;
            let mut removed = Vec::new();
            for (path, servers) in paths {
                // 閉じ始めたら、まだ始めていない worktree は次の回へ回す。
                if (quitting.as_ref()).is_some_and(|quitting| quitting.load(Ordering::Relaxed)) {
                    postponed = true;
                    break;
                }
                if let Some(check) = in_use.clone() {
                    let path = path.clone();
                    // データベースを読むのは、実行器を塞がないよう別の糸で。開けない・読めないときは使っている側に倒す。
                    let used = tokio::task::spawn_blocking(move || {
                        Db::open(&check.db_path).map_or(true, |db| {
                            db.workspace_in_use(&path, &check.deleting, check.channel.as_deref())
                        })
                    })
                    .await
                    .unwrap_or(true);
                    if used {
                        kept = true;
                        continue;
                    }
                }
                if let Some(manager) = servers {
                    manager.shutdown_workspace(&path).await;
                }
                match worktree::remove(&path).await {
                    Ok(removal) => removed.push(removal),
                    Err(error) => {
                        failed.get_or_insert(error);
                    }
                }
            }
            let last = match failed {
                Some(error) => CleanupOutcome::Ran(Err(error)),
                None if postponed => CleanupOutcome::Postponed,
                None if kept => CleanupOutcome::InUse,
                None => removed
                    .pop()
                    .map_or(CleanupOutcome::InUse, |last| CleanupOutcome::Ran(Ok(last))),
            };
            for removal in removed {
                let _ = tx.send((key.clone(), CleanupOutcome::Partly(removal)));
            }
            let _ = tx.send((key, last));
            crate::wake::wake();
        });
        true
    }

    /// アーカイブしたエージェントの worktree を、自動で消す予定に入れます。`channel` は、チャンネルごとアーカイブした
    /// ときのチャンネル。予定はアプリを閉じると無くなります。
    pub(crate) fn schedule_auto_cleanup(&mut self, key: &str, channel: Option<&str>) {
        if self.archived_worktree(key).is_some() {
            let planned = AutoCleanup {
                at: None,
                channel: channel.map(str::to_owned),
                started: false,
            };
            self.auto_cleanups.insert(key.to_owned(), planned);
        }
    }

    fn still_archived(&self, key: &str) -> bool {
        match self.agent_index(key) {
            Some(index) => self.agents[index].archived,
            None => self
                .db
                .as_ref()
                .and_then(|db| db.agent(key).ok().flatten())
                .is_some_and(|stored| stored.archived),
        }
    }

    /// 時刻が来た予定の worktree を消し始めます。戻したエージェントの予定は取り消します。そのエージェントの裏の
    /// コマンドが動いている間と、node_modules を準備している間、ターミナルのタブが使っている間は待ちます。
    /// 同じリポジトリの git を同時に動かすと失敗することがあるので、1 つずつ順に消します。
    pub(crate) fn auto_cleanup_tick(&mut self, now: f64) {
        let mut due = Vec::new();
        let mut wait: Option<f64> = None;
        for (key, planned) in &mut self.auto_cleanups {
            let at = *planned.at.get_or_insert(now + AUTO_CLEANUP_DELAY_SECS);
            if now >= at {
                due.push(key.clone());
            } else {
                wait = Some(wait.map_or(at - now, |wait| wait.min(at - now)));
            }
        }
        if let Some(wait) = wait {
            self.wake_after(Duration::from_secs_f64(wait));
        }
        for key in due {
            if !self.still_archived(&key) {
                self.auto_cleanups.remove(&key);
                continue;
            }
            if self.cleaning_worktrees.contains(&key) {
                continue;
            }
            if self.preparing_worktrees.contains(&key) || self.background.running_count(&key) > 0 {
                self.wake_after(AUTO_CLEANUP_RETRY);
                continue;
            }
            let paths = self.archived_worktrees(&key);
            if !paths.is_empty() {
                let owners: Vec<_> = (paths.iter())
                    .flat_map(|path| self.terminals.owners_using(path))
                    .collect();
                // 閉じたチャンネルのタブはユーザーが閉じられないので、待たずに残す。
                if owners.iter().any(|id| self.channel_index(id).is_none()) {
                    if let Some(planned) = self.auto_cleanups.remove(&key) {
                        self.keep_worktree(&key, planned.channel, KeptReason::Terminal);
                    }
                    continue;
                }
                if !owners.is_empty() {
                    self.wake_after(AUTO_CLEANUP_RETRY);
                    continue;
                }
            }
            if !self.cleaning_worktrees.is_empty() {
                self.wake_after(AUTO_CLEANUP_RETRY);
                continue;
            }
            let check = self
                .db
                .as_ref()
                .and_then(|db| db.file_path())
                .map(|db_path| InUseCheck {
                    db_path,
                    deleting: vec![key.clone()],
                    channel: None,
                });
            let channel = self
                .auto_cleanups
                .get(&key)
                .and_then(|planned| planned.channel.clone());
            if self.cleanup_worktree(&key, check) {
                if let Some(planned) = self.auto_cleanups.get_mut(&key) {
                    planned.started = true;
                }
                self.effects.push(Effect::ArchiveUndoExpired {
                    agent: key,
                    channel,
                });
            } else {
                self.auto_cleanups.remove(&key);
            }
        }
        self.report_kept_worktrees();
    }

    /// エージェント（キー）の名前。読み込んでいなければ保存したものから読む。
    pub(crate) fn agent_name(&self, key: &str) -> String {
        match self.agent_index(key) {
            Some(index) => self.agents[index].name.clone(),
            None => self
                .db
                .as_ref()
                .and_then(|db| db.agent(key).ok().flatten())
                .map(|stored| stored.name)
                .unwrap_or_default(),
        }
    }

    fn keep_worktree(&mut self, key: &str, channel: Option<String>, reason: KeptReason) {
        let name = self.agent_name(key);
        self.auto_kept.push(KeptWorktree {
            key: key.to_owned(),
            name,
            channel,
            reason,
        });
    }

    /// 残した worktree を理由ごとにまとめて知らせます。チャンネルごとアーカイブした分は、そのチャンネルの予定が
    /// すべて終わってから知らせます。
    fn report_kept_worktrees(&mut self) {
        if self.auto_kept.is_empty() {
            return;
        }
        let (waiting, ready): (Vec<_>, Vec<_>) = std::mem::take(&mut self.auto_kept)
            .into_iter()
            .partition(|kept| {
                kept.channel.is_some()
                    && self
                        .auto_cleanups
                        .values()
                        .any(|planned| planned.channel == kept.channel)
            });
        self.auto_kept = waiting;
        // 待つ間に戻したエージェントの分は知らせない。
        let ready: Vec<KeptWorktree> = ready
            .into_iter()
            .filter(|kept| self.still_archived(&kept.key))
            .collect();
        // 失敗は詳細が 1 件ずつ違うので、名前と詳細を並べた 1 件のエラーにする。
        let failures: Vec<String> = ready
            .iter()
            .filter_map(|kept| match &kept.reason {
                KeptReason::Failed(detail) => Some(format!("@{}: {detail}", kept.name)),
                _ => None,
            })
            .collect();
        if !failures.is_empty() {
            self.fail("worktree_cleanup_failed", failures.join("\n"));
        }
        let mut reasons: Vec<&KeptReason> = Vec::new();
        for kept in &ready {
            if !matches!(kept.reason, KeptReason::Failed(_)) && !reasons.contains(&&kept.reason) {
                reasons.push(&kept.reason);
            }
        }
        for reason in reasons {
            let mut names: Vec<String> = ready
                .iter()
                .filter(|kept| kept.reason == *reason)
                .map(|kept| format!("@{}", kept.name))
                .collect();
            names.sort();
            let names = names.join(&self.l.t("list_separator"));
            match reason {
                KeptReason::InUse => {
                    self.inform(self.l.t("worktree_kept_in_use").replace("{names}", &names));
                }
                KeptReason::Terminal => {
                    self.inform(
                        self.l
                            .t("worktree_kept_terminal")
                            .replace("{names}", &names),
                    );
                }
                KeptReason::Refused(text) => {
                    let line = self.l.t("worktree_kept_failed").replace("{names}", &names);
                    self.warn(line.replace("{reason}", text));
                }
                KeptReason::Failed(_) => {}
            }
        }
    }

    /// 裏で片付けた worktree の結果を受け取ります。片付けたら、エージェントの作業フォルダとブランチを外し
    /// （戻すときは、作業するフォルダを選び直す）、何を残したかをトーストで知らせる。断ったときは、わけを知らせる。
    pub(crate) fn finish_worktree_cleanups(&mut self) {
        while let Ok((key, result)) = self.worktree_cleanups.1.try_recv() {
            self.worktree_cleanup_done(&key, result);
        }
        self.report_kept_worktrees();
    }

    /// 裏で worktree を片付けているか、古いアーカイブのチャンネルを消している最中か（閉じるときに待つ）。
    pub(crate) fn background_cleaning(&self) -> bool {
        !self.cleaning_worktrees.is_empty() || !self.deleting.is_empty()
    }

    /// 片付けの結果を 1 つ反映します。
    pub(crate) fn worktree_cleanup_done(&mut self, key: &str, outcome: CleanupOutcome) {
        if let CleanupOutcome::Partly(removal) = &outcome {
            self.worktree_cleaned(key, removal);
            return;
        }
        self.cleaning_worktrees.remove(key);
        self.cleanup_failures.remove(key);
        // 消せなくても、自動ではやり直さない（アーカイブの一覧からは削除できる）。
        let planned = self.auto_cleanups.remove(key);
        let planned = planned.filter(|planned| planned.started);
        let result = match outcome {
            CleanupOutcome::Ran(result) => result,
            CleanupOutcome::Partly(_) => return,
            CleanupOutcome::InUse => {
                // 自動の削除なら、残した理由を知らせる（古いアーカイブを消す前の片付けは、消した数と残した数を知らせる）。
                if let Some(planned) = planned {
                    self.keep_worktree(key, planned.channel, KeptReason::InUse);
                }
                // 片付けずに残した。消す待ちは「片付いた」として決め直す（決め直しでは、使われている worktree は
                // 片付けるものに入らないので、そのまま消せる）。
                self.prune_worktree_done(key, true);
                return;
            }
            CleanupOutcome::Postponed => {
                // worktree が残っているので、アーカイブも残す（次の回にまた試す）。
                self.prune_worktree_done(key, false);
                return;
            }
        };
        let cleaned = result.is_ok();
        // 自動の削除で残した理由は、名前を付けてまとめて知らせる。
        let failed = match &result {
            Ok(_) => None,
            Err(_) => planned,
        };
        match result {
            Ok(removal) => self.worktree_cleaned(key, &removal),
            Err(worktree::RemoveError::Locked(reason)) => {
                let reason = if reason.is_empty() {
                    self.l.t("worktree_cleanup_locked")
                } else {
                    self.l
                        .t("worktree_cleanup_locked_reason")
                        .replace("{reason}", &reason)
                };
                self.cleanup_failed(key, reason, failed);
            }
            Err(worktree::RemoveError::SubmoduleChanges(paths)) => {
                let reason = self
                    .l
                    .t("worktree_cleanup_submodules")
                    .replace("{paths}", &paths.join(", "));
                self.cleanup_failed(key, reason, failed);
            }
            Err(error @ worktree::RemoveError::Failed(_)) => {
                let reason = self.l.t("worktree_cleanup_failed");
                self.cleanup_failures.insert(key.to_owned(), reason);
                match failed {
                    Some(planned) => {
                        let detail = KeptReason::Failed(error.to_string());
                        self.keep_worktree(key, planned.channel, detail);
                    }
                    None => {
                        self.fail("worktree_cleanup_failed", error);
                    }
                }
            }
        }
        // 古いアーカイブを消す前の片付けなら、そのチャンネルの待ちを減らす（すべて片付いたら消す）。
        self.prune_worktree_done(key, cleaned);
        // 開いているアーカイブの一覧を読み直す（片付けた行のボタンを消す）。
        self.effects.push(Effect::ArchiveListChanged);
    }

    /// 削除できなかった理由を残して知らせます。自動の削除（`planned` がある）なら、まとめて知らせます。
    fn cleanup_failed(&mut self, key: &str, reason: String, planned: Option<AutoCleanup>) {
        self.cleanup_failures.insert(key.to_owned(), reason.clone());
        match planned {
            Some(planned) => {
                self.keep_worktree(key, planned.channel, KeptReason::Refused(reason));
            }
            None => self.warn(reason),
        }
    }

    /// 片付けた worktree のエージェントの作業フォルダとブランチを外して保存し、何を残したかを知らせます。
    pub(crate) fn worktree_cleaned(&mut self, key: &str, removal: &worktree::Removal) {
        // その worktree の投稿のリンクを、チャンネルのフォルダの物に替える。
        self.post_files.lock().refresh();
        let name = match self.agent_index(key) {
            Some(index) => {
                let agent = &mut self.agents[index];
                forget_removed(
                    &mut agent.workspace,
                    &mut agent.branch,
                    &mut agent.work_folders,
                );
                self.save_agent(index);
                self.agents[index].name.clone()
            }
            None => {
                let stored = self.db.as_ref().and_then(|db| db.agent(key).ok().flatten());
                match stored {
                    Some(mut stored) => {
                        forget_removed(
                            &mut stored.workspace,
                            &mut stored.branch,
                            &mut stored.work_folders,
                        );
                        if let Some(db) = self.db.as_mut()
                            && let Err(error) = db.save_agent(&stored)
                        {
                            self.save_failed(error);
                        }
                        stored.name
                    }
                    None => String::new(),
                }
            }
        };
        self.succeed(cleanup_text(removal, &name, &self.l));
    }

    /// worktree を片付けている間は戻せないことの知らせ（だれか・終わってから戻せばよいことを添える。失う物は無い）。
    /// チャンネルを戻すときも、片付けている最中のメンバーごとにこの知らせを出し、そのメンバーはアーカイブのまま残す。
    pub(crate) fn cleaning_restore_text(&self, key: &str) -> String {
        let name = self.agent_name(key);
        self.l
            .t("worktree_cleaning_restore")
            .replace("{name}", &name)
    }
}
