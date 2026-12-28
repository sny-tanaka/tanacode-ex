//! プラグイン: 読めなかった物の確認と知らせ、言語サーバーのおすすめ、CLI への「入れる」の依頼。
//!
//! 入れる・外す・切り替えるのは、ターミナルの Claude Code（`/plugin` と `claude plugin`）で行います。ここで CLI に頼むのは、
//! おすすめのカードの「インストール」だけです（`claude plugin install --json`。`plugin_cli`）。正本は CLI の記録のままで、
//! 入れたら、そのエージェントのプラグインを読み直します（入力欄の `/reload-plugins` と同じ）。
//! 依頼、答え、コマンドの確認は、頼んだエージェントと、そのときの作業フォルダと追加フォルダ（`Target`）に結び付けます。
//! 画面に出すのは `plugin_panel.rs` です。

use super::{ChatItem, Core};
use crate::{
    l10n::L10n,
    plugin_cli::{
        self, Action, Failure, Listing, LspOffer, Outcome, RecommendationOff, ShownCommand,
    },
    provider,
    shared::Counted,
    store::NoticeKind,
    wake::{self, WakeOnDrop},
};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};
use tokio::sync::oneshot;

/// 裏の仕事の答えの送り口。待つ間は見回りの描き直しをしないので、仕事が答えずに終わった（panic した・止めた）
/// ときも、送り口を捨てたところで画面を起こします（`WakeOnDrop`）。起きた画面には、受け口が閉じたことが見えます。
type Answer<T> = WakeOnDrop<Option<oneshot::Sender<T>>>;

/// 入れた物の一覧の答えの受け口。届いたかを、`Plugins::folders` を書き換えられる形で借りずに確かめるためロックに入れます。
type ListingAnswer = Mutex<oneshot::Receiver<Result<Listing, CliError>>>;

/// 答えを送ります（送れるのは 1 度だけ。受け口がもう無ければ捨てる）。
fn send_answer<T>(answer: &mut Answer<T>, value: T) {
    if let Some(sender) = answer.take() {
        let _ = sender.send(value);
    }
}

/// 同時に動かす `claude plugin list` の数（作業フォルダが多くても CLI を並べすぎない。残りは順に。決めた値）。
pub(crate) const MAX_CONCURRENT_LISTS: usize = 2;
/// Claude Code の設定のファイル（ホームの下。おすすめを止める決めを読むだけで、書かない）。
pub(crate) const CLAUDE_JSON: &str = ".claude.json";

/// プラグインの仕事を頼んだ先（エージェントと、頼んだときの作業フォルダと追加フォルダ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// エージェントの id（`Agent::key`）。
    pub agent: String,
    pub workspace: PathBuf,
    pub added: Vec<PathBuf>,
}

/// マーケットプレイスが決めたコマンドを見せて、動かすかを聞いている事（`shownCommand`）。頼んだエージェントに付ける。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingCommand {
    pub target: Target,
    pub action: Action,
    pub shown: ShownCommand,
}

/// CLI に頼んだ仕事の失敗。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CliError {
    /// Claude Code の CLI が無い（入れてもらう）。
    Missing,
    /// CLI が答えなかった・答えが読めなかった。
    Failed(Failure),
}

/// 頼んで、答えを待っている「入れる」仕事。
pub(crate) struct Job {
    target: Target,
    action: Action,
    answer: oneshot::Receiver<Result<Outcome, CliError>>,
    /// 動いている間に頼んだエージェントをアーカイブした（答えが届く前に戻しても、確認は付けずに捨てる）。
    discard: bool,
}

/// 1 つの作業フォルダで読んだ、読めなかった物（アーカイブされていないエージェントの作業フォルダごと。重なりは 1 つ）。
#[derive(Default)]
pub(crate) struct FolderCheck {
    /// そのフォルダを使うエージェントの名前（見出しに出す）。
    pub(crate) agents: Vec<String>,
    /// そのフォルダを使うエージェントの追加フォルダ（言語サーバーの設定を読む根）。同じ作業フォルダを 2 人が使うと
    /// きは、区切りは作業フォルダごとのまま、2 人の追加フォルダを合わせて読む。
    pub(crate) added: Vec<PathBuf>,
    /// 読めなかった言語サーバーの設定（`lsp::servers` の skipped。Claude Code の `/plugin` の Errors に当たる）。
    pub(crate) skipped: Vec<crate::lsp::SkippedSource>,
    /// `claude plugin list --json` の答え（まだなら `None`）。
    pub(crate) listing: Option<Result<Listing, CliError>>,
    /// 読んでいる途中の仕事（新しく読むときは止めてから始める。同じフォルダの読み直しを重ねない）。
    pub(crate) pending: Option<(tokio::task::AbortHandle, ListingAnswer)>,
    /// 読み直しを待っている（同時に動かす数の上限に当たって、まだ始めていない）。
    queued: bool,
}

impl Drop for FolderCheck {
    fn drop(&mut self) {
        if let Some((task, _)) = &self.pending {
            task.abort();
        }
    }
}

/// アプリの設定の「プラグイン」と右下の知らせの状態（アプリで 1 つ。全部の作業フォルダの分を持つ）。
#[derive(Default)]
pub(crate) struct Plugins {
    /// 作業フォルダごとの読んだ結果。
    pub(crate) folders: Counted<BTreeMap<PathBuf, FolderCheck>>,
    /// 右下の知らせで、もう伝えた読めなかった物（種類・id・作業フォルダ・わけの組。字では見ない。起動の間だけ）。
    pub(crate) notified: HashSet<ProblemKey>,
    pub(crate) jobs: Vec<Job>,
    /// 使う CLI を決めておく（テスト。テストのビルドでは本物の CLI を探さない）。
    pub(crate) fixed_cli: Option<PathBuf>,
}

impl Plugins {
    /// プラグインを入れている途中のエージェント。
    pub(crate) fn busy_agents(&self) -> impl Iterator<Item = &str> {
        self.jobs.iter().map(|job| job.target.agent.as_str())
    }

    /// 何かを待っているか（入れる仕事か、読み直し）。
    pub(crate) fn busy(&self) -> bool {
        !self.jobs.is_empty()
            || self
                .folders
                .values()
                .any(|folder| folder.pending.is_some() || folder.queued)
    }
}

/// 右下の知らせで「同じ中身」を見分ける鍵（種類・id・作業フォルダ・わけ）。自分（user）の置き場の物はフォルダを
/// 持たない（どのフォルダでも同じ物）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ProblemKey {
    /// 読めなかった言語サーバーの設定。
    LspSource {
        folder: Option<PathBuf>,
        source: crate::lsp::SkippedSource,
    },
    /// CLI が `errors` を付けたプラグイン。
    PluginError {
        folder: Option<PathBuf>,
        plugin: String,
        reason: String,
    },
}

/// 言語サーバーのおすすめのカードで押されたもの（Claude Code の「LSP plugin recommendation」の 4 つの選び肢）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecommendAction {
    /// 個人（user）に入れる。
    Install,
    /// 今は入れない（次のセッションでまた勧める）。
    NotNow,
    /// このプラグインは勧めない。
    Never,
    /// 全部の言語で勧めない。
    DisableAll,
}

/// 言語サーバーのおすすめ（エージェントごと。Claude Code と同じく、セッションで 1 回だけ出す。出したかは
/// `Agent::lsp_shown` が持つ）。
#[derive(Default)]
pub(crate) struct Recommendation {
    /// 調べた拡張子（合うプラグインが無かった物は、また調べない）。
    checked: HashSet<String>,
    /// 調べている途中の答え（きっかけのファイルと）。
    pub(crate) job: Option<(PathBuf, oneshot::Receiver<Option<LspOffer>>)>,
    /// 出しているおすすめと、きっかけのファイル。
    pub(crate) offer: Option<(LspOffer, PathBuf)>,
    /// 入れている途中か。
    pub(crate) installing: bool,
}

/// CLI の場所（テストのビルドでは決めておいた物だけ）。
async fn find_cli(fixed: Option<PathBuf>) -> Option<PathBuf> {
    if cfg!(test) {
        return fixed;
    }
    match fixed {
        Some(path) => Some(path),
        None => provider::claude_cli().await,
    }
}

/// `path` の拡張子を受け持つプラグインのうち、本体が PATH にある最初の物（公式が先）。`on_path` はコマンドが PATH に
/// あるか（アプリはログインシェルで探す。`lsp::on_login_path`）。
pub(crate) async fn find_offer<F, Fut>(
    roots: &crate::skills::Roots,
    path: &Path,
    off: RecommendationOff,
    on_path: F,
) -> Option<LspOffer>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let plugins = roots.plugins.as_ref()?;
    let claude = roots
        .home
        .as_ref()
        .and_then(|home| std::fs::read_to_string(home.join(CLAUDE_JSON)).ok())
        .map(|text| RecommendationOff::from_claude_json(&text))
        .unwrap_or_default();
    let off = off.merged(claude);
    let offers = plugin_cli::lsp_offers(plugins);
    let installed: Vec<String> = crate::plugins::installs(plugins)
        .into_iter()
        .map(|install| install.id)
        .collect();
    for offer in plugin_cli::candidates(&offers, path, &installed, &off) {
        for command in &offer.commands {
            if on_path(command.clone()).await {
                return Some(offer.clone());
            }
        }
    }
    None
}

/// CLI を動かせなかった・答えが読めなかったわけの文。
pub(crate) fn failure_text(l: &L10n, failure: &Failure) -> String {
    let with = |key: &str, detail: Option<&str>| match detail {
        Some(detail) => l.t(key).replace("{detail}", detail),
        None => l.t(key).replace("{detail}", "-"),
    };
    match failure {
        Failure::UnreadableList(detail) => with("plugin_failure_unreadable", detail.as_deref()),
        Failure::TimedOut(seconds) => l
            .t("plugin_failure_timeout")
            .replace("{seconds}", &seconds.to_string()),
        Failure::NotStarted(detail) => with("plugin_failure_not_started", Some(detail)),
        Failure::NoResult(detail) => with("plugin_failure_no_result", detail.as_deref()),
    }
}

/// 入れた答えの文（できたか・文・会話に残すときの種類）。文は tanacode-ex の物で、CLI の `message` は「わけ」として添える。
pub(crate) fn outcome_text(
    l: &L10n,
    action: &Action,
    result: &Result<Outcome, CliError>,
) -> (bool, String, NoticeKind) {
    let plugin = action.plugin.as_str();
    let (done, failed) = ("plugin_done_install", "plugin_failed_install");
    let headline = |key: &str| l.t(key).replace("{plugin}", plugin);
    // 理由には CLI の出力がそのまま入るので、添えた文は種類を分ける。
    let with_reason = |text: String, reason: &str| {
        if reason.trim().is_empty() {
            (false, text, NoticeKind::Error)
        } else {
            let reason = l.t("plugin_reason").replace("{reason}", reason.trim());
            (false, format!("{text}\n{reason}"), NoticeKind::LocalDetail)
        }
    };
    match result {
        Ok(outcome) if outcome.succeeded() => (true, headline(done), NoticeKind::Info),
        Ok(outcome) => {
            let key = if outcome.shown.is_some() {
                "plugin_fail_command_shown"
            } else {
                failed
            };
            with_reason(headline(key), &outcome.message)
        }
        Err(CliError::Missing) => (false, l.t("plugin_install_cli_missing"), NoticeKind::Error),
        Err(CliError::Failed(failure)) => with_reason(headline(failed), &failure_text(l, failure)),
    }
}

impl Core {
    /// tanacode-ex の設定の、おすすめを止める決め。
    fn recommendation_off(&self) -> RecommendationOff {
        RecommendationOff {
            all: self.settings.lsp_recommendation_off,
            never: self
                .settings
                .lsp_recommendation_never
                .iter()
                .cloned()
                .collect(),
        }
    }

    /// 頼んだ先（今のエージェントと、その作業フォルダと追加フォルダ）。
    pub(crate) fn plugin_target(&self, index: usize) -> Option<Target> {
        let agent = self.agents.get(index)?;
        Some(Target {
            agent: agent.key.clone(),
            workspace: agent.workspace.clone()?,
            added: agent.other_folders(),
        })
    }

    /// エージェントが書いたファイルを受け持つ言語サーバーが無い（`UiEvent::UnservedFile`）。合うプラグインがマーケット
    /// プレイスにあり、本体が PATH にあれば勧める（Claude Code の「LSP plugin recommendation」。セッションで 1 回）。
    pub(crate) fn consider_lsp_recommendation(&mut self, index: usize, path: &Path) {
        let off = self.recommendation_off();
        if off.all {
            self.refresh_lsp_unserved(index);
            return;
        }
        let folders = self.agents[index].other_folders();
        let agent = &mut self.agents[index];
        let recommendation = &mut agent.lsp_recommendation;
        if agent.lsp_shown || recommendation.job.is_some() {
            return;
        }
        let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
            return;
        };
        if !recommendation.checked.insert(extension.to_owned()) {
            return;
        }
        let Some(workspace) = agent.workspace.clone() else {
            return;
        };
        let roots = crate::skills::Roots::of(&workspace, &folders);
        let (answer, receiver) = oneshot::channel();
        recommendation.job = Some((path.to_owned(), receiver));
        let file = path.to_owned();
        let mut answer = WakeOnDrop::new(Some(answer));
        self.rt.spawn(async move {
            let offer = find_offer(&roots, &file, off, |command| {
                let folder = workspace.clone();
                async move { crate::lsp::on_login_path(&command, &folder).await }
            })
            .await;
            send_answer(&mut answer, offer);
            wake::wake();
        });
    }

    /// CLI に入れる事を頼みます（`target` の作業フォルダで、裏で動かす。終わったら `poll_plugin_jobs` が受ける）。
    pub(crate) fn start_plugin_action(&mut self, target: Target, action: Action) {
        let (answer, receiver) = oneshot::channel();
        let fixed = self.plugins.fixed_cli.clone();
        let task_action = action.clone();
        let folder = target.workspace.clone();
        let mut answer = WakeOnDrop::new(Some(answer));
        self.rt.spawn(async move {
            let result = match find_cli(fixed).await {
                None => Err(CliError::Missing),
                Some(cli) => plugin_cli::act(&cli, &folder, &task_action)
                    .await
                    .map_err(CliError::Failed),
            };
            send_answer(&mut answer, result);
            wake::wake();
        });
        self.plugins.jobs.push(Job {
            target,
            action,
            answer: receiver,
            discard: false,
        });
    }

    /// そのエージェントで頼んだ事が動いているか（その間は、確認のカードとおすすめの「入れる」を押せなくする）。
    pub(crate) fn plugin_busy_for(&self, agent: &str) -> bool {
        self.plugins.busy_agents().any(|busy| busy == agent)
    }

    /// 確認を付けたままにしてよいか（頼んだエージェントがアーカイブされておらず、今の作業フォルダ・追加フォルダが
    /// 頼んだときと同じ）。
    fn plugin_command_current(&self, index: usize, pending: &PendingCommand) -> bool {
        !self.agents[index].archived && self.plugin_target(index).as_ref() == Some(&pending.target)
    }

    /// 付けたままにできない確認（アーカイブした・フォルダが変わった）を捨てて知らせます（入力欄の上と欄の出し方を
    /// そろえる。毎フレーム）。
    pub(crate) fn prune_plugin_commands(&mut self, index: usize) {
        if self.agents[index].plugin_commands.is_empty() {
            return;
        }
        let (kept, dropped): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.agents[index].plugin_commands)
                .into_iter()
                .partition(|pending| self.plugin_command_current(index, pending));
        self.agents[index].plugin_commands = kept;
        for pending in dropped {
            self.warn(
                self.l
                    .t("plugin_command_dropped")
                    .replace("{plugin}", &pending.action.plugin),
            );
        }
    }

    /// アーカイブされていないエージェントの作業フォルダの組（重なりは 1 つ。値はそこを使うエージェントの名前と、
    /// 合わせた追加フォルダ）。
    pub(crate) fn plugin_folder_set(&self) -> BTreeMap<PathBuf, (Vec<String>, Vec<PathBuf>)> {
        let mut set: BTreeMap<PathBuf, (Vec<String>, Vec<PathBuf>)> = BTreeMap::new();
        for agent in self.agents.iter().filter(|agent| !agent.archived) {
            let Some(workspace) = &agent.workspace else {
                continue;
            };
            let (names, added) = set.entry(workspace.clone()).or_default();
            names.push(agent.name.clone());
            for folder in agent.other_folders() {
                if !added.contains(&folder) {
                    added.push(folder);
                }
            }
        }
        set
    }

    /// 作業フォルダの組が変わったときだけ、増えた・追加フォルダが変わったフォルダを読み直し、無くなったフォルダの
    /// 結果を捨てます（起動したときは全部が増えた物。エージェントを切り替えただけでは読まない。毎フレーム）。
    pub(crate) fn ensure_plugin_check(&mut self) {
        let set = self.plugin_folder_set();
        // 借りるだけで「書き換えた」と数えるので、変えるときだけ借りる。
        let mut known = self.plugins.folders.keys();
        if known.any(|workspace| !set.contains_key(workspace)) {
            let folders = &mut self.plugins.folders;
            folders.retain(|workspace, _| set.contains_key(workspace));
        }
        for (workspace, (names, added)) in set {
            let changed = self
                .plugins
                .folders
                .get(&workspace)
                .is_none_or(|folder| folder.added != added);
            if changed {
                self.start_folder_check(workspace.clone(), added);
            }
            let folder = self.plugins.folders.get(&workspace);
            if folder.is_some_and(|folder| folder.agents != names)
                && let Some(folder) = self.plugins.folders.get_mut(&workspace)
            {
                folder.agents = names;
            }
        }
    }

    /// 全部の作業フォルダを読み直します（欄の「読み直す」）。
    pub(crate) fn recheck_all_plugin_folders(&mut self) {
        let set = self.plugin_folder_set();
        for (workspace, (_, added)) in set {
            self.start_folder_check(workspace, added);
        }
        self.ensure_plugin_check();
    }

    /// 1 つの作業フォルダの、読めなかった言語サーバーの設定と、入れた物の一覧を読み直します。動いている同じフォルダ
    /// の読み直しは止めてから始めます（重ねない）。言語サーバーの設定は CLI を待たずに読めるので、すぐ知らせます。
    pub(crate) fn start_folder_check(&mut self, workspace: PathBuf, added: Vec<PathBuf>) {
        self.begin_folder_check(workspace, added, false);
    }

    /// `start_folder_check` と同じですが、読めなかった言語サーバーの設定はもう会話に出したので、右下では出しません
    /// （`/reload-plugins`。出したことにする）。
    pub(crate) fn start_folder_check_shown(&mut self, workspace: PathBuf, added: Vec<PathBuf>) {
        self.begin_folder_check(workspace, added, true);
    }

    fn begin_folder_check(&mut self, workspace: PathBuf, added: Vec<PathBuf>, lsp_shown: bool) {
        let roots = crate::skills::Roots::of(&workspace, &added);
        let skipped = crate::lsp::servers(&roots).1;
        let entry = self.plugins.folders.entry(workspace.clone()).or_default();
        if let Some((previous, _)) = entry.pending.take() {
            previous.abort();
        }
        entry.added = added;
        entry.skipped = skipped;
        // CLI は待ちの列に積み、同時に動かす数を超えない分だけ始める（`start_queued_lists`）。
        entry.queued = true;
        if lsp_shown {
            self.mark_plugin_problems_notified(&workspace);
        }
        self.notify_new_plugin_problems();
        self.start_queued_lists();
    }

    /// 待ちの列のフォルダの `claude plugin list` を、同時に `MAX_CONCURRENT_LISTS` 本まで始めます（残りは前の物が
    /// 終わってから順に。外れたフォルダは `folders` から消えるので、待ちの列からも外れる）。
    fn start_queued_lists(&mut self) {
        let mut running = self
            .plugins
            .folders
            .values()
            .filter(|folder| folder.pending.is_some())
            .count();
        let waiting: Vec<PathBuf> = self
            .plugins
            .folders
            .iter()
            .filter(|(_, folder)| folder.queued)
            .map(|(workspace, _)| workspace.clone())
            .collect();
        for workspace in waiting {
            if running >= MAX_CONCURRENT_LISTS {
                break;
            }
            let (answer, receiver) = oneshot::channel();
            let fixed = self.plugins.fixed_cli.clone();
            let folder = workspace.clone();
            let mut answer = WakeOnDrop::new(Some(answer));
            let task = self.rt.spawn(async move {
                let result = match find_cli(fixed).await {
                    None => Err(CliError::Missing),
                    Some(cli) => plugin_cli::list(&cli, &folder)
                        .await
                        .map_err(CliError::Failed),
                };
                send_answer(&mut answer, result);
                wake::wake();
            });
            if let Some(entry) = self.plugins.folders.get_mut(&workspace) {
                entry.queued = false;
                entry.pending = Some((task.abort_handle(), Mutex::new(receiver)));
                running += 1;
            } else {
                task.abort();
            }
        }
    }

    /// 待っている仕事とおすすめの答えを受けます（毎フレーム）。待つ間に見回りの描き直しは頼みません。仕事の側が、
    /// 答えを送ったあとと、答えずに終わったとき（送り口を捨てたとき。`Answer`）に画面を起こします。待ちの列に残った一覧は、動いている一覧が
    /// 終わって起こしたときに始めます。
    pub(crate) fn poll_plugin_jobs(&mut self) {
        let mut finished = Vec::new();
        let mut listed = false;
        // 届いていない間に `folders` を書き換えられる形で借りると、公開した状態が毎回作り直しになる。
        let mut answered = Vec::new();
        for (workspace, folder) in self.plugins.folders.iter() {
            let Some((_, answer)) = &folder.pending else {
                continue;
            };
            let mut answer = answer.lock().unwrap_or_else(PoisonError::into_inner);
            match answer.try_recv() {
                Ok(result) => answered.push((workspace.clone(), Some(result))),
                Err(oneshot::error::TryRecvError::Empty) => {}
                Err(oneshot::error::TryRecvError::Closed) => {
                    answered.push((workspace.clone(), None));
                }
            }
        }
        for (workspace, result) in answered {
            if let Some(folder) = self.plugins.folders.get_mut(&workspace) {
                folder.pending = None;
                if result.is_some() {
                    folder.listing = result;
                    listed = true;
                }
            }
        }
        if listed {
            self.notify_new_plugin_problems();
        }
        // 終わった分だけ、待ちの列の次を始める。
        self.start_queued_lists();
        for mut job in std::mem::take(&mut self.plugins.jobs) {
            match job.answer.try_recv() {
                Ok(result) => finished.push((job.target, job.action, result, job.discard)),
                Err(oneshot::error::TryRecvError::Empty) => self.plugins.jobs.push(job),
                Err(oneshot::error::TryRecvError::Closed) => {
                    let stopped = Failure::NoResult(None);
                    finished.push((
                        job.target,
                        job.action,
                        Err(CliError::Failed(stopped)),
                        job.discard,
                    ));
                }
            }
        }
        for (target, action, result, discard) in finished {
            self.finish_plugin_action(target, action, result, discard);
        }
        for index in 0..self.agents.len() {
            let agent = &self.agents[index];
            if agent.plugin_commands.is_empty() && agent.lsp_recommendation.job.is_none() {
                continue;
            }
            self.prune_plugin_commands(index);
            let agent = &mut self.agents[index];
            let recommendation = &mut agent.lsp_recommendation;
            let Some((path, mut answer)) = recommendation.job.take() else {
                continue;
            };
            match answer.try_recv() {
                Ok(Some(offer)) => {
                    agent.lsp_shown = true;
                    recommendation.offer = Some((offer, path));
                    self.refresh_lsp_unserved(index);
                }
                Ok(None) | Err(oneshot::error::TryRecvError::Closed) => {}
                Err(oneshot::error::TryRecvError::Empty) => {
                    recommendation.job = Some((path, answer));
                }
            }
        }
    }

    /// 1 つの事が終わった。できたら、そのエージェントのプラグインを読み直し、一覧も読み直す。マーケットプレイスが
    /// 決めたコマンドを見せただけなら、頼んだエージェントに確認を付ける（`--accept-command` で頼み直す）。頼んだ
    /// エージェントがもういない・アーカイブしたなら、確認は捨てて知らせる。
    pub(crate) fn finish_plugin_action(
        &mut self,
        target: Target,
        action: Action,
        result: Result<Outcome, CliError>,
        discard: bool,
    ) {
        let (succeeded, message, kind) = outcome_text(&self.l, &action, &result);
        let shown = match &result {
            Ok(outcome) if !succeeded => outcome.shown.clone(),
            _ => None,
        };
        let index = self
            .agent_index(&target.agent)
            .filter(|index| !self.agents[*index].archived)
            .filter(|_| !(discard && shown.is_some()));
        let Some(index) = index else {
            if shown.is_some() {
                self.warn(
                    self.l
                        .t("plugin_command_dropped")
                        .replace("{plugin}", &action.plugin),
                );
            }
            return;
        };
        let recommendation = &mut self.agents[index].lsp_recommendation;
        if recommendation
            .offer
            .as_ref()
            .is_some_and(|(offer, _)| offer.id == action.plugin)
        {
            recommendation.installing = false;
            recommendation.offer = None;
        }
        if let Some(shown) = shown {
            // 動かすかは人に聞く（その間は「できませんでした」と言わない）。同じプラグイン・同じコマンドの確認は、
            // 後から来た方で置き換える（2 回動かさない）。
            self.agents[index].plugin_commands.retain(|pending| {
                !(pending.action.plugin == action.plugin && pending.shown.sha256 == shown.sha256)
            });
            self.agents[index].plugin_commands.push(PendingCommand {
                target,
                action,
                shown,
            });
            return;
        }
        if succeeded {
            self.succeed(message);
            // `reload_plugins` が、その作業フォルダの知らせも読み直す。
            self.reload_plugins(index);
        } else {
            self.agents[index].items.push(ChatItem::Notice {
                text: message,
                kind,
            });
            self.agents[index].news += 1;
        }
    }

    /// エージェントをアーカイブした。そのエージェントに付いたコマンドの確認は捨てて知らせる（戻したときに、思わぬ
    /// フォルダで動かさない）。
    pub(crate) fn drop_plugin_commands(&mut self, index: usize) {
        let dropped = std::mem::take(&mut self.agents[index].plugin_commands);
        for pending in dropped {
            self.warn(
                self.l
                    .t("plugin_command_dropped")
                    .replace("{plugin}", &pending.action.plugin),
            );
        }
        let key = self.agents[index].key.clone();
        // 動いている仕事の答えが、戻したあとに届いても、確認は付けない。
        for job in &mut self.plugins.jobs {
            if job.target.agent == key {
                job.discard = true;
            }
        }
    }

    /// コマンドの確認に答えた（許したら、頼んだときの先で `--accept-command` を付けて頼み直す）。
    pub(crate) fn answer_plugin_command(&mut self, index: usize, position: usize, run: bool) {
        if position >= self.agents[index].plugin_commands.len() {
            return;
        }
        let pending = self.agents[index].plugin_commands.remove(position);
        if !run {
            return;
        }
        // 許すときにもう一度確かめる（アーカイブした・フォルダが変わったなら動かさずに捨てて知らせる）。
        if pending.target.agent != self.agents[index].key
            || !self.plugin_command_current(index, &pending)
        {
            self.warn(
                self.l
                    .t("plugin_command_dropped")
                    .replace("{plugin}", &pending.action.plugin),
            );
            return;
        }
        if self.plugin_busy_for(&pending.target.agent) {
            self.agents[index].plugin_commands.insert(position, pending);
            return;
        }
        let action = Action {
            accept: Some(pending.shown.sha256.clone()),
            ..pending.action
        };
        if self.agents[index]
            .lsp_recommendation
            .offer
            .as_ref()
            .is_some_and(|(offer, _)| offer.id == action.plugin)
        {
            self.agents[index].lsp_recommendation.installing = true;
        }
        self.start_plugin_action(pending.target, action);
    }

    /// おすすめのカードの答え（Claude Code の 4 つの選び肢と同じ。止める決めは tanacode-ex の設定に書き、
    /// Claude Code の `~/.claude.json` には書かない）。
    pub(crate) fn answer_lsp_recommendation(
        &mut self,
        index: usize,
        offer: LspOffer,
        action: RecommendAction,
    ) -> Result<(), super::Failure> {
        match action {
            RecommendAction::Install => {
                let Some(target) = self.plugin_target(index) else {
                    self.refuse(self.l.t("channel_folder_choose"));
                    return Ok(());
                };
                self.agents[index].lsp_recommendation.installing = true;
                // 文書の「Yes, install: Claude Code installs the plugin for your user account」（`Action::args`）。
                self.start_plugin_action(
                    target,
                    Action {
                        plugin: offer.id.clone(),
                        accept: None,
                    },
                );
            }
            RecommendAction::NotNow => {
                self.agents[index].lsp_recommendation.offer = None;
            }
            RecommendAction::Never => {
                self.change_settings(|settings| {
                    settings.lsp_recommendation_never.insert(offer.id);
                })?;
                self.agents[index].lsp_recommendation.offer = None;
            }
            RecommendAction::DisableAll => {
                self.change_settings(|settings| settings.lsp_recommendation_off = true)?;
                self.agents[index].lsp_recommendation.offer = None;
                for index in 0..self.agents.len() {
                    self.refresh_lsp_unserved(index);
                }
            }
        }
        Ok(())
    }

    /// 読めなかった物のうち、まだ知らせていない物を「知らせた」にします（`/reload-plugins` が会話に出した物を、
    /// 右下で二度出さない）。
    pub(crate) fn mark_plugin_problems_notified(&mut self, workspace: &Path) {
        let keys: Vec<ProblemKey> = plugin_sections(&self.l, &self.plugins)
            .into_iter()
            .flat_map(|section| section.problems)
            .flat_map(|problem| problem.lines)
            .filter_map(|line| line.key)
            .filter(|key| match key {
                ProblemKey::LspSource { folder, .. } => {
                    folder.as_deref().is_none_or(|folder| folder == workspace)
                }
                ProblemKey::PluginError { .. } => false,
            })
            .collect();
        self.plugins.notified.extend(keys);
    }

    /// まだ知らせていない、読めなかった物があれば、右下の知らせで 1 回だけ伝えます（同じ中身は鍵で見分け、二度出さない。
    /// 全部の作業フォルダの分）。
    pub(crate) fn notify_new_plugin_problems(&mut self) {
        let mut fresh = Vec::new();
        for section in plugin_sections(&self.l, &self.plugins) {
            // どの置き場の物か（同じわけが別のフォルダにも出たときに見分けられるよう、頭に付ける）。
            let place = match &section.place {
                SectionPlace::User => self.l.t("plugins_user_place"),
                SectionPlace::Folder { workspace, .. } => short_folder_name(workspace),
            };
            for problem in section.problems {
                for line in problem.lines {
                    let Some(key) = line.key else {
                        continue;
                    };
                    if self.plugins.notified.insert(key) {
                        fresh.push(format!("{place} · {}: {}", problem.subject, line.text));
                    }
                }
            }
        }
        if !fresh.is_empty() {
            self.warn(
                self.l
                    .t("plugins_new_problems")
                    .replace("{items}", &fresh.join("\n")),
            );
        }
    }

    /// 入力欄の `/reload-plugins`（Claude Code と同じ）。プラグインの部品（スキル・コマンド・エージェント・出力の
    /// スタイル・言語サーバーの設定）を読み直し、その作業フォルダの言語サーバーを止める（次に使うときに新しく起こす。
    /// 起こし直す回数を使い切って止まった物も、0 から数え直す。文書の「stays stopped until you run
    /// `/reload-plugins`」）。読めなかった言語サーバーの設定があれば、わけも出す。新しく入った言語サーバーの `lsp`
    /// ツールは、立ち上げたままの Claude Code の CLI には次の依頼で渡る（ツールの一覧は起動の中身に入るので、
    /// 変わったら CLI を `--resume` で起こし直す。`list_changed` で知らせる形は、CLI が読み直すかを確かめられないので
    /// 入れない）。
    pub(crate) fn reload_plugins(&mut self, index: usize) {
        let Some(workspace) = self.agents[index].workspace.clone() else {
            self.refuse(self.l.t("channel_folder_choose"));
            return;
        };
        let roots = crate::skills::Roots::of(&workspace, &self.agents[index].other_folders());
        crate::skills::forget(&roots);
        let retired = self.lsp.retire_workspace(&workspace);
        let restarted = retired.len();
        if !retired.is_empty() {
            let manager = self.lsp.clone();
            self.rt.spawn(async move {
                manager.stop_servers(retired).await;
            });
        }
        let (servers, skipped) = crate::lsp::servers(&roots);
        let mut text = self
            .l
            .t("plugins_reloaded")
            .replace(
                "{plugins}",
                &crate::plugins::enabled_plugins(&roots).len().to_string(),
            )
            .replace("{servers}", &servers.len().to_string())
            .replace("{restarted}", &restarted.to_string());
        let kind = if skipped.is_empty() {
            NoticeKind::Info
        } else {
            text.push('\n');
            text.push_str(&self.l.t("plugins_reload_skipped"));
            for reason in &skipped {
                text.push_str("\n- ");
                text.push_str(&reason.to_string());
            }
            NoticeKind::ReloadSkipped
        };
        self.agents[index]
            .items
            .push(ChatItem::Notice { text, kind });
        // プラグインの操作が裏で終わったときにも通るので、上を見ている人は動かさない（打ったときは `send` が動かす）。
        self.agents[index].news += 1;
        // アプリの設定の「プラグイン」と右下の知らせも、この作業フォルダの分を読み直す。読めなかった言語サーバーの
        // 設定は会話に出したので、右下では出さない（出したことにする）。
        let added = self
            .plugin_folder_set()
            .remove(&workspace)
            .map(|(_, added)| added)
            .unwrap_or_default();
        self.start_folder_check_shown(workspace, added);
    }
}

/// 作業フォルダの短い名前（見出しと知らせに出す。名前が無ければ場所の全部）。
pub(crate) fn short_folder_name(workspace: &Path) -> String {
    workspace.file_name().map_or_else(
        || workspace.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// 知らせの区切り（自分の置き場の物か、作業フォルダ 1 つ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SectionPlace {
    /// どの作業フォルダでも同じ物（自分・管理者の置き場の物と、CLI に組み込みの物。言語サーバーの設定は自分の置き場の
    /// 物。1 か所にまとめる）。CLI が無いことの知らせも、ここに 1 回だけ出す。
    User,
    /// 作業フォルダと、そこを使うエージェントの名前。
    Folder {
        workspace: PathBuf,
        agents: Vec<String>,
    },
}

/// 知らせの区切り 1 つ。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Section {
    pub place: SectionPlace,
    /// そのフォルダで CLI に聞けなかったわけ（自分の置き場の区切りは持たない）。
    pub failure: Option<CliError>,
    pub problems: Vec<Problem>,
}

/// 読めなかった物の 1 つ（見出しと、その行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Problem {
    pub subject: String,
    pub lines: Vec<ProblemLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProblemLine {
    pub level: ProblemLevel,
    pub text: String,
    /// 右下の知らせで見分ける鍵（読めなかったわけの行だけ。注は知らせない）。
    pub key: Option<ProblemKey>,
}

/// 行の重さ（読めなかったわけか、注か）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProblemLevel {
    Error,
    Note,
}

/// 欄と知らせに出す、読めなかった物（読めなかった言語サーバーの設定と、CLI が `errors`・`notes` を付けた
/// プラグインだけ。正本はここ 1 か所）。自分（user）の置き場の物は、最初の区切りに 1 つだけまとめ、あとに作業
/// フォルダごとの区切りが続きます。
pub(crate) fn plugin_sections(l: &L10n, panel: &Plugins) -> Vec<Section> {
    let folders = panel.folders.iter();
    let folders = folders.map(|(workspace, folder)| PluginFolder {
        workspace,
        agents: &folder.agents,
        skipped: &folder.skipped,
        listing: folder.listing.as_ref(),
    });
    plugin_sections_of(l, folders)
}

/// 1 つの作業フォルダの、確かめた結果。
pub(crate) struct PluginFolder<'a> {
    pub workspace: &'a Path,
    pub agents: &'a [String],
    pub skipped: &'a [crate::lsp::SkippedSource],
    pub listing: Option<&'a Result<Listing, CliError>>,
}

/// `plugin_sections` の中身。画面は、公開した結果から作ります。
pub(crate) fn plugin_sections_of<'a>(
    l: &L10n,
    checked: impl Iterator<Item = PluginFolder<'a>>,
) -> Vec<Section> {
    let lsp_problem = |sources: Vec<&crate::lsp::SkippedSource>, folder: Option<&Path>| Problem {
        subject: l.t("plugins_errors"),
        lines: sources
            .into_iter()
            .map(|source| ProblemLine {
                level: ProblemLevel::Error,
                text: source.to_string(),
                key: Some(ProblemKey::LspSource {
                    folder: folder.map(Path::to_path_buf),
                    source: source.clone(),
                }),
            })
            .collect(),
    };
    let plugin_problem = |installed: &plugin_cli::Installed, folder: Option<&Path>| {
        let errors = installed.errors.iter().map(|text| ProblemLine {
            level: ProblemLevel::Error,
            text: text.clone(),
            key: Some(ProblemKey::PluginError {
                folder: folder.map(Path::to_path_buf),
                plugin: installed.id.clone(),
                reason: text.clone(),
            }),
        });
        let notes = installed.notes.iter().map(|text| ProblemLine {
            level: ProblemLevel::Note,
            text: text.clone(),
            key: None,
        });
        Problem {
            subject: installed
                .display_name
                .clone()
                .unwrap_or_else(|| installed.id.clone()),
            lines: errors.chain(notes).collect(),
        }
    };
    let mut user_sources: Vec<&crate::lsp::SkippedSource> = Vec::new();
    let mut user_plugins: Vec<&plugin_cli::Installed> = Vec::new();
    let mut cli_missing = false;
    let mut folders = Vec::new();
    for folder in checked {
        let workspace = folder.workspace;
        let (user, own): (Vec<_>, Vec<_>) = folder.skipped.iter().partition(|source| source.user);
        for source in user {
            if !user_sources.contains(&source) {
                user_sources.push(source);
            }
        }
        let mut problems = Vec::new();
        if !own.is_empty() {
            problems.push(lsp_problem(own, Some(workspace)));
        }
        let failure = match folder.listing {
            // CLI が無いのはどのフォルダでも同じなので、最初の区切りに 1 回だけ出す。
            Some(Err(CliError::Missing)) => {
                cli_missing = true;
                None
            }
            Some(Err(error)) => Some(error.clone()),
            Some(Ok(listing)) => {
                for installed in listing.installed.iter().filter(|p| p.has_problem()) {
                    if !installed.shared {
                        problems.push(plugin_problem(installed, Some(workspace)));
                    } else if !user_plugins.iter().any(|known| known.id == installed.id) {
                        user_plugins.push(installed);
                    }
                }
                None
            }
            None => None,
        };
        folders.push(Section {
            place: SectionPlace::Folder {
                workspace: workspace.to_path_buf(),
                agents: folder.agents.to_vec(),
            },
            failure,
            problems,
        });
    }
    let mut user = Vec::new();
    if !user_sources.is_empty() {
        user.push(lsp_problem(user_sources, None));
    }
    user.extend(user_plugins.into_iter().map(|p| plugin_problem(p, None)));
    let mut sections = vec![Section {
        place: SectionPlace::User,
        failure: cli_missing.then_some(CliError::Missing),
        problems: user,
    }];
    sections.extend(folders);
    sections
}
