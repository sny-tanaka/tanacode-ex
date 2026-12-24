//! アプリの設定の「プラグイン」の欄と、右下の知らせ（読めなかった物）、言語サーバーのおすすめのカード。
//!
//! プラグインを入れる・外す・切り替えるのは、ターミナルの Claude Code（`/plugin` と `claude plugin`）で行う。
//! プラグインはエージェントごとの物ではないので、知らせはアプリの設定と右下の知らせ（新しく
//! 読めない物が出たときだけ、同じ中身は 1 回）に出す。読むのは今のエージェントの作業フォルダで、
//! 読めなかったプラグイン（`claude plugin list --json` の `errors`・`notes`）と、読めなかった言語サーバーの設定
//! （`lsp::servers` の skipped）を出す。おすすめのカードの「入れる」だけは CLI に頼み
//! （`claude plugin install --json`。`plugin_cli`）、正本は CLI の記録のまま。入れたら、そのエージェントのプラグインを
//! 読み直す（入力欄の `/reload-plugins` と同じ）。頼んだ事・答え・コマンドの確認は、頼んだエージェントと、そのときの
//! 作業フォルダ・追加フォルダ（`Target`）に結ぶ（ほかのエージェントの欄に出さず、ほかのフォルダで動かさない）。

use super::*;
use crate::plugin_cli::{
    self, Action, Failure, Listing, LspOffer, Outcome, RecommendationOff, ShownCommand,
};
use crate::wake::WakeOnDrop;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::oneshot;

/// 裏の仕事の答えの送り口。待つ間は見回りの描き直しをしないので、仕事が答えずに終わった（panic した・止めた）
/// ときも、送り口を捨てたところで画面を起こします（`WakeOnDrop`）。起きた画面には、受け口が閉じたことが見えます。
type Answer<T> = WakeOnDrop<Option<oneshot::Sender<T>>>;

/// 答えを送ります（送れるのは 1 度だけ。受け口がもう無ければ捨てる）。
fn send_answer<T>(answer: &mut Answer<T>, value: T) {
    if let Some(sender) = answer.take() {
        let _ = sender.send(value);
    }
}

/// 同時に動かす `claude plugin list` の数（作業フォルダが多くても CLI を並べすぎない。残りは順に。決めた値）。
const MAX_CONCURRENT_LISTS: usize = 2;
/// Claude Code の設定のファイル（ホームの下。おすすめを止める決めを読むだけで、書かない）。
const CLAUDE_JSON: &str = ".claude.json";

/// プラグインの仕事を頼んだ先（エージェントと、頼んだときの作業フォルダと追加フォルダ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    /// エージェントの id（`Agent::key`）。
    pub agent: String,
    pub workspace: PathBuf,
    pub added: Vec<PathBuf>,
}

/// マーケットプレイスが決めたコマンドを見せて、動かすかを聞いている事（`shownCommand`）。頼んだエージェントに付ける。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PendingCommand {
    pub target: Target,
    pub action: Action,
    pub shown: ShownCommand,
}

/// CLI に頼んだ仕事の失敗。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum CliError {
    /// Claude Code の CLI が無い（入れてもらう）。
    Missing,
    /// CLI が答えなかった・答えが読めなかった。
    Failed(Failure),
}

/// 頼んで、答えを待っている「入れる」仕事。
struct Job {
    target: Target,
    action: Action,
    answer: oneshot::Receiver<Result<Outcome, CliError>>,
    /// 動いている間に頼んだエージェントをアーカイブした（答えが届く前に戻しても、確認は付けずに捨てる）。
    discard: bool,
}

/// 1 つの作業フォルダで読んだ、読めなかった物（アーカイブされていないエージェントの作業フォルダごと。重なりは 1 つ）。
#[derive(Default)]
pub(super) struct FolderCheck {
    /// そのフォルダを使うエージェントの名前（見出しに出す）。
    pub(super) agents: Vec<String>,
    /// そのフォルダを使うエージェントの追加フォルダ（言語サーバーの設定を読む根）。同じ作業フォルダを 2 人が使うと
    /// きは、区切りは作業フォルダごとのまま、2 人の追加フォルダを合わせて読む。
    pub(super) added: Vec<PathBuf>,
    /// 読めなかった言語サーバーの設定（`lsp::servers` の skipped。Claude Code の `/plugin` の Errors に当たる）。
    pub(super) skipped: Vec<crate::lsp::SkippedSource>,
    /// `claude plugin list --json` の答え（まだなら `None`）。
    pub(super) listing: Option<Result<Listing, CliError>>,
    /// 読んでいる途中の仕事（新しく読むときは止めてから始める。同じフォルダの読み直しを重ねない）。
    pending: Option<(
        tokio::task::AbortHandle,
        oneshot::Receiver<Result<Listing, CliError>>,
    )>,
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
pub(super) struct PluginPanel {
    /// 作業フォルダごとの読んだ結果。
    pub(super) folders: BTreeMap<PathBuf, FolderCheck>,
    /// 右下の知らせで、もう伝えた読めなかった物（種類・id・作業フォルダ・わけの組。字では見ない。起動の間だけ）。
    pub(super) notified: HashSet<ProblemKey>,
    jobs: Vec<Job>,
    /// 使う CLI を決めておく（テスト。テストのビルドでは本物の CLI を探さない）。
    pub(super) fixed_cli: Option<PathBuf>,
}

impl PluginPanel {
    /// 何かを待っているか（入れる仕事か、読み直し）。
    pub(super) fn busy(&self) -> bool {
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
pub(super) enum ProblemKey {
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

/// 言語サーバーのおすすめ（エージェントごと。Claude Code と同じく、セッションで 1 回だけ出す）。
pub(super) struct Recommendation {
    /// このセッションで出したか。
    pub(super) shown: bool,
    /// 調べた拡張子（合うプラグインが無かった物は、また調べない）。
    checked: HashSet<String>,
    /// 調べている途中の答え（きっかけのファイルと）。
    job: Option<(PathBuf, oneshot::Receiver<Option<LspOffer>>)>,
    /// 出しているおすすめと、きっかけのファイル。
    pub(super) offer: Option<(LspOffer, PathBuf)>,
    /// 入れている途中か。
    pub(super) installing: bool,
    /// Runtime に、受け持たれていないファイルを知らせてほしいか（止めている・出し終えたら偽。`AgentEnv::lsp_unserved`）。
    pub(super) wanted: Arc<AtomicBool>,
}

impl Default for Recommendation {
    fn default() -> Self {
        Self {
            shown: false,
            checked: HashSet::new(),
            job: None,
            offer: None,
            installing: false,
            wanted: Arc::new(AtomicBool::new(true)),
        }
    }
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
pub(super) async fn find_offer<F, Fut>(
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
pub(super) fn failure_text(l: &L10n, failure: &Failure) -> String {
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

/// 入れた答えの文（できたか・文）。文は tanacode-ex の物で、CLI の `message` は「わけ」として添える。
pub(super) fn outcome_text(
    l: &L10n,
    action: &Action,
    result: &Result<Outcome, CliError>,
) -> (bool, String) {
    let plugin = action.plugin.as_str();
    let (done, failed) = ("plugin_done_install", "plugin_failed_install");
    let headline = |key: &str| l.t(key).replace("{plugin}", plugin);
    let with_reason = |text: String, reason: &str| {
        if reason.trim().is_empty() {
            text
        } else {
            format!(
                "{text}\n{}",
                l.t("plugin_reason").replace("{reason}", reason.trim())
            )
        }
    };
    match result {
        Ok(outcome) if outcome.succeeded() => (true, headline(done)),
        Ok(outcome) => {
            let key = if outcome.shown.is_some() {
                "plugin_fail_command_shown"
            } else {
                failed
            };
            (false, with_reason(headline(key), &outcome.message))
        }
        Err(CliError::Missing) => (false, l.t("plugin_install_cli_missing")),
        Err(CliError::Failed(failure)) => (
            false,
            with_reason(headline(failed), &failure_text(l, failure)),
        ),
    }
}

impl TanacodeApp {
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

    /// Runtime に、受け持たれていないファイルを知らせてもらうかを決め直します（止めた・出し終えたら知らせない。
    /// 知らせを受けても何もしないので、Runtime が受け持つサーバーを探す手間を省く）。
    pub(super) fn refresh_lsp_unserved(&mut self, index: usize) {
        let off = self.settings.lsp_recommendation_off;
        let recommendation = &self.agents[index].lsp_recommendation;
        recommendation
            .wanted
            .store(!off && !recommendation.shown, Ordering::Relaxed);
    }

    /// 頼んだ先（今のエージェントと、その作業フォルダと追加フォルダ）。
    pub(super) fn plugin_target(&self, index: usize) -> Option<Target> {
        let agent = self.agents.get(index)?;
        Some(Target {
            agent: agent.key.clone(),
            workspace: agent.workspace.clone()?,
            added: agent.added_folders.clone(),
        })
    }

    /// エージェントが書いたファイルを受け持つ言語サーバーが無い（`UiEvent::UnservedFile`）。合うプラグインがマーケット
    /// プレイスにあり、本体が PATH にあれば勧める（Claude Code の「LSP plugin recommendation」。セッションで 1 回）。
    pub(super) fn consider_lsp_recommendation(&mut self, index: usize, path: &Path) {
        let off = self.recommendation_off();
        if off.all {
            self.refresh_lsp_unserved(index);
            return;
        }
        let agent = &mut self.agents[index];
        let recommendation = &mut agent.lsp_recommendation;
        if recommendation.shown || recommendation.job.is_some() {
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
        let roots = crate::skills::Roots::of(&workspace, &agent.added_folders);
        let (answer, receiver) = oneshot::channel();
        recommendation.job = Some((path.to_owned(), receiver));
        let ctx = self.ctx.clone();
        let file = path.to_owned();
        let mut answer = WakeOnDrop::new(Some(answer));
        self.rt.spawn(async move {
            let offer = find_offer(&roots, &file, off, |command| {
                let folder = workspace.clone();
                async move { crate::lsp::on_login_path(&command, &folder).await }
            })
            .await;
            send_answer(&mut answer, offer);
            ctx.request_repaint();
        });
    }

    /// CLI に入れる事を頼みます（`target` の作業フォルダで、裏で動かす。終わったら `poll_plugin_jobs` が受ける）。
    pub(super) fn start_plugin_action(&mut self, target: Target, action: Action) {
        let (answer, receiver) = oneshot::channel();
        let fixed = self.plugin_panel.fixed_cli.clone();
        let ctx = self.ctx.clone();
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
            ctx.request_repaint();
        });
        self.plugin_panel.jobs.push(Job {
            target,
            action,
            answer: receiver,
            discard: false,
        });
    }

    /// そのエージェントで頼んだ事が動いているか（その間は、確認のカードとおすすめの「入れる」を押せなくする）。
    pub(super) fn plugin_busy_for(&self, agent: &str) -> bool {
        self.plugin_panel
            .jobs
            .iter()
            .any(|job| job.target.agent == agent)
    }

    /// 確認を付けたままにしてよいか（頼んだエージェントがアーカイブされておらず、今の作業フォルダ・追加フォルダが
    /// 頼んだときと同じ）。
    fn plugin_command_current(&self, index: usize, pending: &PendingCommand) -> bool {
        !self.agents[index].archived && self.plugin_target(index).as_ref() == Some(&pending.target)
    }

    /// 付けたままにできない確認（アーカイブした・フォルダが変わった）を捨てて知らせます（入力欄の上と欄の出し方を
    /// そろえる。毎フレーム）。
    fn prune_plugin_commands(&mut self, index: usize) {
        let (kept, dropped): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.agents[index].plugin_commands)
                .into_iter()
                .partition(|pending| self.plugin_command_current(index, pending));
        self.agents[index].plugin_commands = kept;
        for pending in dropped {
            self.notify_warning(
                self.l
                    .t("plugin_command_dropped")
                    .replace("{plugin}", &pending.action.plugin),
            );
        }
    }

    /// アーカイブされていないエージェントの作業フォルダの組（重なりは 1 つ。値はそこを使うエージェントの名前と、
    /// 合わせた追加フォルダ）。
    pub(super) fn plugin_folder_set(&self) -> BTreeMap<PathBuf, (Vec<String>, Vec<PathBuf>)> {
        let mut set: BTreeMap<PathBuf, (Vec<String>, Vec<PathBuf>)> = BTreeMap::new();
        for agent in self.agents.iter().filter(|agent| !agent.archived) {
            let Some(workspace) = &agent.workspace else {
                continue;
            };
            let (names, added) = set.entry(workspace.clone()).or_default();
            names.push(agent.name.clone());
            for folder in &agent.added_folders {
                if !added.contains(folder) {
                    added.push(folder.clone());
                }
            }
        }
        set
    }

    /// 作業フォルダの組が変わったときだけ、増えた・追加フォルダが変わったフォルダを読み直し、無くなったフォルダの
    /// 結果を捨てます（起動したときは全部が増えた物。エージェントを切り替えただけでは読まない。毎フレーム）。
    pub(super) fn ensure_plugin_check(&mut self) {
        let set = self.plugin_folder_set();
        self.plugin_panel
            .folders
            .retain(|workspace, _| set.contains_key(workspace));
        for (workspace, (names, added)) in set {
            let changed = self
                .plugin_panel
                .folders
                .get(&workspace)
                .is_none_or(|folder| folder.added != added);
            if changed {
                self.start_folder_check(workspace.clone(), added);
            }
            if let Some(folder) = self.plugin_panel.folders.get_mut(&workspace) {
                folder.agents = names;
            }
        }
    }

    /// 全部の作業フォルダを読み直します（欄の「読み直す」）。
    pub(super) fn recheck_all_plugin_folders(&mut self) {
        let set = self.plugin_folder_set();
        for (workspace, (_, added)) in set {
            self.start_folder_check(workspace, added);
        }
        self.ensure_plugin_check();
    }

    /// 1 つの作業フォルダの、読めなかった言語サーバーの設定と、入れた物の一覧を読み直します。動いている同じフォルダ
    /// の読み直しは止めてから始めます（重ねない）。言語サーバーの設定は CLI を待たずに読めるので、すぐ知らせます。
    pub(super) fn start_folder_check(&mut self, workspace: PathBuf, added: Vec<PathBuf>) {
        self.begin_folder_check(workspace, added, false);
    }

    /// `start_folder_check` と同じですが、読めなかった言語サーバーの設定はもう会話に出したので、右下では出しません
    /// （`/reload-plugins`。出したことにする）。
    pub(super) fn start_folder_check_shown(&mut self, workspace: PathBuf, added: Vec<PathBuf>) {
        self.begin_folder_check(workspace, added, true);
    }

    fn begin_folder_check(&mut self, workspace: PathBuf, added: Vec<PathBuf>, lsp_shown: bool) {
        let roots = crate::skills::Roots::of(&workspace, &added);
        let skipped = crate::lsp::servers(&roots).1;
        let entry = self
            .plugin_panel
            .folders
            .entry(workspace.clone())
            .or_default();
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
            .plugin_panel
            .folders
            .values()
            .filter(|folder| folder.pending.is_some())
            .count();
        let waiting: Vec<PathBuf> = self
            .plugin_panel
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
            let fixed = self.plugin_panel.fixed_cli.clone();
            let ctx = self.ctx.clone();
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
                ctx.request_repaint();
            });
            if let Some(entry) = self.plugin_panel.folders.get_mut(&workspace) {
                entry.queued = false;
                entry.pending = Some((task.abort_handle(), receiver));
                running += 1;
            } else {
                task.abort();
            }
        }
    }

    /// 待っている仕事とおすすめの答えを受けます（毎フレーム）。待つ間に見回りの描き直しは頼みません。仕事の側が、
    /// 答えを送ったあとと、答えずに終わったとき（送り口を捨てたとき。`Answer`）に画面を起こします。待ちの列に残った一覧は、動いている一覧が
    /// 終わって起こしたときに始めます。
    pub(super) fn poll_plugin_jobs(&mut self) {
        let mut finished = Vec::new();
        let mut listed = false;
        for folder in self.plugin_panel.folders.values_mut() {
            let Some((_, answer)) = &mut folder.pending else {
                continue;
            };
            match answer.try_recv() {
                Ok(result) => {
                    folder.listing = Some(result);
                    folder.pending = None;
                    listed = true;
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
                Err(oneshot::error::TryRecvError::Closed) => folder.pending = None,
            }
        }
        if listed {
            self.notify_new_plugin_problems();
        }
        // 終わった分だけ、待ちの列の次を始める。
        self.start_queued_lists();
        for mut job in std::mem::take(&mut self.plugin_panel.jobs) {
            match job.answer.try_recv() {
                Ok(result) => finished.push((job.target, job.action, result, job.discard)),
                Err(oneshot::error::TryRecvError::Empty) => self.plugin_panel.jobs.push(job),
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
            self.prune_plugin_commands(index);
            let recommendation = &mut self.agents[index].lsp_recommendation;
            let Some((path, mut answer)) = recommendation.job.take() else {
                continue;
            };
            match answer.try_recv() {
                Ok(Some(offer)) => {
                    recommendation.shown = true;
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
    pub(super) fn finish_plugin_action(
        &mut self,
        target: Target,
        action: Action,
        result: Result<Outcome, CliError>,
        discard: bool,
    ) {
        let (succeeded, message) = outcome_text(&self.l, &action, &result);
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
                self.notify_warning(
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
            self.notify_ok(message);
            // `reload_plugins` が、その作業フォルダの知らせも読み直す。
            self.reload_plugins(index);
        } else {
            self.agents[index].items.push(ChatItem::Notice {
                text: message,
                kind: NoticeKind::Error,
            });
            self.agents[index].scroll_to_bottom = true;
        }
    }

    /// エージェントをアーカイブした。そのエージェントに付いたコマンドの確認は捨てて知らせる（戻したときに、思わぬ
    /// フォルダで動かさない）。
    pub(super) fn drop_plugin_commands(&mut self, index: usize) {
        let dropped = std::mem::take(&mut self.agents[index].plugin_commands);
        for pending in dropped {
            self.notify_warning(
                self.l
                    .t("plugin_command_dropped")
                    .replace("{plugin}", &pending.action.plugin),
            );
        }
        let key = self.agents[index].key.clone();
        // 動いている仕事の答えが、戻したあとに届いても、確認は付けない。
        for job in &mut self.plugin_panel.jobs {
            if job.target.agent == key {
                job.discard = true;
            }
        }
    }

    /// コマンドの確認に答えた（許したら、頼んだときの先で `--accept-command` を付けて頼み直す）。
    pub(super) fn answer_plugin_command(&mut self, index: usize, position: usize, run: bool) {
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
            self.notify_warning(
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

    /// 入力欄の上の、コマンドの確認のカード（今のエージェントに付いた物）。
    pub(super) fn plugin_command_cards(&mut self, ui: &mut Ui) {
        let index = self.current();
        self.prune_plugin_commands(index);
        if self.agents[index].plugin_commands.is_empty() {
            return;
        }
        let l = self.l.clone();
        let name = self.agents[index].name.clone();
        let busy = self.plugin_busy_for(&self.agents[index].key);
        let mut answer = None;
        for (position, pending) in self.agents[index].plugin_commands.iter().enumerate() {
            if let Some(run) = conversation::plugin_command_card(ui, &l, &name, pending, !busy) {
                answer = Some((position, run));
            }
        }
        if let Some((position, run)) = answer {
            self.answer_plugin_command(index, position, run);
        }
    }

    /// 入力欄の上の、言語サーバーのおすすめのカード。
    pub(super) fn lsp_recommendation_card(&mut self, ui: &mut Ui) {
        let index = self.current();
        let Some((offer, path)) = self.agents[index].lsp_recommendation.offer.clone() else {
            return;
        };
        // 入れている途中と、このエージェントでほかの仕事が動いている間は、操作を出さない（2 回動かさない）。
        let installing = self.agents[index].lsp_recommendation.installing
            || self.plugin_busy_for(&self.agents[index].key);
        let l = self.l.clone();
        if let Some(action) =
            conversation::lsp_recommendation_card(ui, &l, &offer, &path, installing)
        {
            self.answer_lsp_recommendation(index, offer, action);
        }
    }

    /// おすすめのカードの答え（Claude Code の 4 つの選び肢と同じ。止める決めは tanacode-ex の設定に書き、
    /// Claude Code の `~/.claude.json` には書かない）。
    pub(super) fn answer_lsp_recommendation(
        &mut self,
        index: usize,
        offer: LspOffer,
        action: conversation::RecommendAction,
    ) {
        match action {
            conversation::RecommendAction::Install => {
                let Some(target) = self.plugin_target(index) else {
                    self.notify_error(self.l.t("channel_folder_choose"));
                    return;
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
            conversation::RecommendAction::NotNow => {
                self.agents[index].lsp_recommendation.offer = None;
            }
            conversation::RecommendAction::Never => {
                self.agents[index].lsp_recommendation.offer = None;
                self.settings.lsp_recommendation_never.insert(offer.id);
                self.save_settings();
            }
            conversation::RecommendAction::DisableAll => {
                self.agents[index].lsp_recommendation.offer = None;
                self.settings.lsp_recommendation_off = true;
                self.save_settings();
                for index in 0..self.agents.len() {
                    self.refresh_lsp_unserved(index);
                }
            }
        }
    }

    /// アプリの設定の「プラグイン」の欄（読むだけ。入れる・外す・切り替えるのはターミナルの
    /// Claude Code の `/plugin`）。読めなかった言語サーバーの設定と、CLI が読めなかったと言う
    /// プラグインだけを出し、何も無ければそう書く。
    pub(super) fn plugins_section(&mut self, ui: &mut Ui) {
        let l = self.l.clone();
        let busy = self.plugin_panel.busy();
        let mut reload = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(l.t("plugins_title")).color(theme::TEXT_SECONDARY));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                reload = icon_button(
                    ui,
                    Icon::Reload,
                    ButtonStyle::Small,
                    &l.t("plugins_reload"),
                    !busy,
                )
                .clicked();
            });
        });
        widgets::form_help(ui, &l.t("plugins_in_terminal"));
        if reload {
            self.recheck_all_plugin_folders();
        }
        if self.plugin_panel.folders.is_empty() {
            widgets::form_help(ui, &l.t("mcp_no_workspace"));
            return;
        }
        if self.plugin_panel.busy() {
            ui.label(
                RichText::new(l.t("plugin_working"))
                    .small()
                    .color(theme::TEXT_TERTIARY),
            );
        }
        let sections = plugin_sections(&l, &self.plugin_panel);
        let all_read = self
            .plugin_panel
            .folders
            .values()
            .all(|folder| matches!(folder.listing, Some(Ok(_))));
        if all_read && sections.iter().all(|section| section.problems.is_empty()) {
            widgets::form_help(ui, &l.t("plugins_no_problems"));
        }
        for section in &sections {
            if section.problems.is_empty() && section.failure.is_none() {
                continue;
            }
            ui.add_space(tokens::SP_8);
            ui.horizontal(|ui| match &section.place {
                SectionPlace::User => {
                    Icon::User.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                    ui.label(
                        RichText::new(l.t("plugins_user_place"))
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    );
                }
                SectionPlace::Folder { workspace, agents } => {
                    Icon::Folder.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                    let short = short_folder_name(workspace);
                    let names = agents
                        .iter()
                        .map(|name| format!("@{name}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{short} · {names}"))
                                .small()
                                .color(theme::TEXT_SECONDARY),
                        )
                        .truncate(),
                    )
                    .on_hover_text(workspace.display().to_string());
                }
            });
            match &section.failure {
                Some(CliError::Missing) => widgets::form_help(ui, &l.t("plugin_cli_missing")),
                Some(CliError::Failed(failure)) => {
                    ui.add(
                        egui::Label::new(
                            RichText::new(failure_text(&l, failure))
                                .small()
                                .color(theme::DANGER),
                        )
                        .wrap(),
                    );
                }
                None => {}
            }
            for problem in &section.problems {
                ui.horizontal(|ui| {
                    Icon::AlertCircle.show(ui, IconSize::Small, theme::DANGER);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&problem.subject).small().color(theme::DANGER),
                        )
                        .truncate(),
                    );
                });
                for line in &problem.lines {
                    let color = match line.level {
                        ProblemLevel::Error => theme::DANGER,
                        ProblemLevel::Note => theme::WARN,
                    };
                    ui.add(egui::Label::new(RichText::new(&line.text).small().color(color)).wrap());
                }
            }
        }
    }

    /// 読めなかった物のうち、まだ知らせていない物を「知らせた」にします（`/reload-plugins` が会話に出した物を、
    /// 右下で二度出さない）。
    pub(super) fn mark_plugin_problems_notified(&mut self, workspace: &Path) {
        let keys: Vec<ProblemKey> = plugin_sections(&self.l, &self.plugin_panel)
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
        self.plugin_panel.notified.extend(keys);
    }

    /// まだ知らせていない、読めなかった物があれば、右下の知らせで 1 回だけ伝えます（同じ中身は鍵で見分け、二度出さない。
    /// 全部の作業フォルダの分）。
    pub(super) fn notify_new_plugin_problems(&mut self) {
        let mut fresh = Vec::new();
        for section in plugin_sections(&self.l, &self.plugin_panel) {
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
                    if self.plugin_panel.notified.insert(key) {
                        fresh.push(format!("{place} · {}: {}", problem.subject, line.text));
                    }
                }
            }
        }
        if !fresh.is_empty() {
            self.notify_warning(
                self.l
                    .t("plugins_new_problems")
                    .replace("{items}", &fresh.join("\n")),
            );
        }
    }
}

/// 作業フォルダの短い名前（見出しと知らせに出す。名前が無ければ場所の全部）。
pub(super) fn short_folder_name(workspace: &Path) -> String {
    workspace.file_name().map_or_else(
        || workspace.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// 知らせの区切り（自分の置き場の物か、作業フォルダ 1 つ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SectionPlace {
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
pub(super) struct Section {
    pub place: SectionPlace,
    /// そのフォルダで CLI に聞けなかったわけ（自分の置き場の区切りは持たない）。
    pub failure: Option<CliError>,
    pub problems: Vec<Problem>,
}

/// 読めなかった物の 1 つ（見出しと、その行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub subject: String,
    pub lines: Vec<ProblemLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProblemLine {
    pub level: ProblemLevel,
    pub text: String,
    /// 右下の知らせで見分ける鍵（読めなかったわけの行だけ。注は知らせない）。
    pub key: Option<ProblemKey>,
}

/// 行の重さ（読めなかったわけか、注か）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProblemLevel {
    Error,
    Note,
}

/// 欄と知らせに出す、読めなかった物（読めなかった言語サーバーの設定と、CLI が `errors`・`notes` を付けた
/// プラグインだけ。正本はここ 1 か所）。自分（user）の置き場の物は、最初の区切りに 1 つだけまとめ、あとに作業
/// フォルダごとの区切りが続きます。
pub(super) fn plugin_sections(l: &L10n, panel: &PluginPanel) -> Vec<Section> {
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
    for (workspace, folder) in &panel.folders {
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
        let failure = match &folder.listing {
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
                agents: folder.agents.clone(),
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

#[cfg(test)]
#[path = "plugin_panel_tests.rs"]
mod tests;
