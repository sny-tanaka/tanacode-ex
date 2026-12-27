//! タスクの一覧の中身。
//!
//! エージェントが動かしている・動かしたもののうち、時間のかかるもの（バックグラウンドのコマンド、ワークフロー、別のモデルへの
//! 委任）を 1 つの形（`Task`）にまとめます。正本はそれぞれの持ち主（コマンドは `Background`、ワークフローと委任は会話のツールの
//! 行と `WorkflowView`）にあり、ここは毎回作り直すコピーです。種類と状態は enum で持ち、画面の文字では判定しません。

use super::{ChatItem, Core, ToolRow, ToolState, WorkflowView, public::Public};
use crate::{
    icon_id::Icon,
    l10n::L10n,
    tools::ToolKind,
    workflow::{AgentRun, RunState},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// タスクが動いている間、経過時間と出力を描き直す間隔。
pub(crate) const TASK_TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// パネルに出す、終わったものの数の上限（会話の履歴から読んだものが溜まっても重くしない）。
pub(crate) const MAX_FINISHED: usize = 50;

/// 開いたカードの下に出す、コマンドの出力の終わりの行数。
pub(crate) const DETAIL_LINES: usize = 8;

/// 進み具合の一言にする、裏のコマンドの出力の最後の行の長さの上限（字数）。
const PROGRESS_CHARS: usize = 120;

/// タスクの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TaskKind {
    /// 裏で動かすコマンド（`run_command` の `run_in_background`）。
    Command,
    /// ワークフロー（`run_workflow`）。
    Workflow,
    /// 別のモデルへの委任（`delegate_task`）。
    Delegate,
}

impl TaskKind {
    pub(crate) fn icon(self) -> Icon {
        match self {
            Self::Command => Icon::Terminal,
            // 委任（会話と同じ Flow）と見分けるため、ワークフローは段が下がっていく TreeView。
            Self::Workflow => Icon::TreeView,
            // 会話の委任の行と同じ印。
            Self::Delegate => Icon::Flow,
        }
    }

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Command => "task_kind_command",
            Self::Workflow => "task_kind_workflow",
            Self::Delegate => "task_kind_delegate",
        }
    }
}

/// タスクの状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskState {
    Running,
    Done,
    Failed,
    Stopped,
}

impl TaskState {
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Running => "task_state_running",
            Self::Done => "task_state_done",
            Self::Failed => "task_state_failed",
            Self::Stopped => "task_state_stopped",
        }
    }
}

impl From<RunState> for TaskState {
    fn from(state: RunState) -> Self {
        match state {
            RunState::Running => Self::Running,
            RunState::Completed => Self::Done,
            RunState::Failed => Self::Failed,
            RunState::Stopped => Self::Stopped,
        }
    }
}

impl From<AgentRun> for TaskState {
    fn from(state: AgentRun) -> Self {
        match state {
            AgentRun::Running => Self::Running,
            AgentRun::Done | AgentRun::Cached => Self::Done,
            AgentRun::Failed => Self::Failed,
            AgentRun::Stopped => Self::Stopped,
        }
    }
}

/// タスクを指すもの（種類と、裏のコマンドなら作業の ID・ほかはツールの呼び出しの ID）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TaskId {
    pub kind: TaskKind,
    pub id: String,
}

/// 進み具合の一言（字にするのは描くとき）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TaskProgress {
    None,
    /// 裏のコマンドの出力の最後の行。
    Output(String),
    /// 終わったコマンドの終了コード。
    ExitCode(i32),
    /// シグナルで終わった。
    Signal,
    /// 起動か待つのに失敗した理由。
    Error(String),
    /// ワークフローのエージェントの数（終わった数・全部・動いている数）と、今の段。
    Agents {
        done: usize,
        total: usize,
        running: usize,
        phase: Option<String>,
    },
}

/// 一覧の 1 件。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Task {
    pub id: TaskId,
    /// 名前（コマンドの説明かコマンド・ワークフローの名前・委任の内容）。
    pub name: String,
    pub state: TaskState,
    /// 経過時間（秒）。分からないもの（履歴から読んだツール）は `None`。
    pub elapsed: Option<f64>,
    pub progress: TaskProgress,
    /// 止めるを押して、終わるのを待っている（止めるボタンを押せなくし、「止めています」と出す）。
    pub stopping: bool,
}

impl Task {
    /// 1 つだけを止められるもの（動いている裏のコマンド）。
    pub(crate) fn stoppable(&self) -> bool {
        self.state == TaskState::Running && self.id.kind == TaskKind::Command
    }
}

/// 裏のコマンドの写しをタスクにします。
fn from_job(job: &crate::background::JobView) -> Task {
    use crate::background::JobState;
    // 実行中は `JobState::Running` だけ（`JobState::running` と同じ。左の一覧の裏の作業待ちの数
    // `Background::running_count` もそれで数える）。
    let (state, progress) = match &job.state {
        JobState::Running => {
            let last = job
                .output
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(PROGRESS_CHARS).collect::<String>());
            (
                TaskState::Running,
                last.map_or(TaskProgress::None, TaskProgress::Output),
            )
        }
        JobState::Exited(Some(0)) => (TaskState::Done, TaskProgress::ExitCode(0)),
        JobState::Exited(Some(code)) => (TaskState::Failed, TaskProgress::ExitCode(*code)),
        JobState::Exited(None) => (TaskState::Failed, TaskProgress::Signal),
        JobState::Stopped => (TaskState::Stopped, TaskProgress::None),
        JobState::Failed(error) => (TaskState::Failed, TaskProgress::Error(error.clone())),
    };
    Task {
        id: TaskId {
            kind: TaskKind::Command,
            id: job.id.clone(),
        },
        name: job
            .description
            .clone()
            .unwrap_or_else(|| job.command.clone()),
        state,
        elapsed: Some(job.elapsed.as_secs_f64()),
        progress,
        stopping: false,
    }
}

/// 会話のツールの行（ワークフローと委任）をタスクにします。ほかのツールは `None`。
fn from_tool(
    row: &ToolRow,
    workflows: &HashMap<String, Arc<WorkflowView>>,
    now: f64,
) -> Option<Task> {
    let kind = if row.kind == ToolKind::Delegate {
        TaskKind::Delegate
    } else if row.name == crate::workflow::RUN_TOOL {
        TaskKind::Workflow
    } else {
        return None;
    };
    let view = workflows
        .get(&row.id)
        .filter(|_| kind == TaskKind::Workflow);
    // ワークフローの状態は会話のカードと同じ正本（`workflow::RunState::of`）で決める。
    let run = view.map(|view| flow_state(view, row));
    let state = match run {
        Some(run) => TaskState::from(run),
        None => match row.state {
            ToolState::Running => TaskState::Running,
            ToolState::Done => TaskState::Done,
            ToolState::Failed => TaskState::Failed,
        },
    };
    let progress = match (view, run) {
        (Some(view), Some(run)) => {
            let agents = &view.progress.agents;
            let count = |wanted: fn(AgentRun) -> bool| {
                agents.iter().filter(|agent| wanted(agent.run(run))).count()
            };
            TaskProgress::Agents {
                done: count(AgentRun::finished),
                total: agents.len(),
                running: count(|state| state == AgentRun::Running),
                phase: view.progress.phase.clone(),
            }
        }
        _ => TaskProgress::None,
    };
    let name = view
        .map(|view| view.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| row.summary.clone());
    let elapsed = row
        .started_at
        .map(|start| row.finished_at.unwrap_or(now) - start);
    Some(Task {
        id: TaskId {
            kind,
            id: row.id.clone(),
        },
        name,
        state,
        elapsed,
        progress,
        stopping: false,
    })
}

/// エージェントのタスクの一覧。動いているものを先に、それぞれ新しいものを上にします
/// （会話のツール → 裏のコマンドの順に起きた順で並べ、裏返す）。終わったものは `MAX_FINISHED` まで。
/// `jobs` は出力を最後の行だけにした写し（`Background::brief`）でよい。`stopping` は止めるを押した裏のコマンドの ID。
pub(crate) fn collect<'a>(
    items: impl IntoIterator<Item = &'a ChatItem>,
    workflows: &HashMap<String, Arc<WorkflowView>>,
    jobs: &[crate::background::JobView],
    stopping: &HashSet<String>,
    now: f64,
) -> Vec<Task> {
    let mut all: Vec<Task> = items
        .into_iter()
        .filter_map(|item| match item {
            ChatItem::Tools(rows) => Some(rows),
            _ => None,
        })
        .flatten()
        .filter_map(|row| from_tool(row, workflows, now))
        .chain(jobs.iter().map(|job| Task {
            stopping: stopping.contains(&job.id) && job.state.running(),
            ..from_job(job)
        }))
        .collect();
    all.reverse();
    let (mut running, finished): (Vec<Task>, Vec<Task>) = all
        .into_iter()
        .partition(|task| task.state == TaskState::Running);
    running.extend(finished.into_iter().take(MAX_FINISHED));
    running
}

/// 動いているものの数（アイコンバーの数の印・トレイの見出し）。
pub(crate) fn running_count(tasks: &[Task]) -> usize {
    tasks
        .iter()
        .filter(|task| task.state == TaskState::Running)
        .count()
}

/// 進み具合の一言を字にします。
pub(crate) fn progress_text(progress: &TaskProgress, l: &L10n) -> Option<String> {
    match progress {
        TaskProgress::None => None,
        TaskProgress::Output(line) => Some(line.clone()),
        TaskProgress::ExitCode(code) => Some(
            l.t("background_exit_code")
                .replace("{code}", &code.to_string()),
        ),
        TaskProgress::Signal => Some(l.t("background_signal")),
        TaskProgress::Error(error) => Some(error.clone()),
        TaskProgress::Agents {
            done,
            total,
            running,
            phase,
        } => {
            let key = if *running > 0 {
                "task_agents_running"
            } else {
                "task_agents"
            };
            let agents = l
                .t(key)
                .replace("{done}", &done.to_string())
                .replace("{total}", &total.to_string())
                .replace("{count}", &running.to_string());
            Some(match phase {
                Some(phase) if !phase.is_empty() => format!("{phase} · {agents}"),
                _ => agents,
            })
        }
    }
}

/// 会話のツールの行から見た、ワークフローの状態（正本は `workflow::RunState::of`）。
pub(crate) fn flow_state(view: &WorkflowView, row: &ToolRow) -> RunState {
    RunState::of(&view.status, row.state == ToolState::Running)
}

impl Public {
    /// エージェント（ID）のタスクの一覧。会話をまだ公開していなければ、バックグラウンドのコマンドだけ。
    pub(crate) fn tasks_of(&self, agent: &str, now: f64) -> Vec<Task> {
        let talk = self.conversation(agent);
        let none = HashMap::new();
        collect(
            talk.into_iter()
                .flat_map(|talk| talk.rows.iter().map(|row| &**row)),
            talk.map_or(&none, |talk| &talk.workflows),
            &self.background.brief(agent),
            &self.talk.task_stopping,
            now,
        )
    }
}

impl Core {
    /// エージェント（`index`）のタスクの一覧。
    pub(crate) fn tasks_of(&self, index: usize, now: f64) -> Vec<Task> {
        let agent = &self.agents[index];
        collect(
            agent.items.iter(),
            &agent.workflows,
            &self.background.brief(&agent.key),
            &self.task_stopping,
            now,
        )
    }

    /// タスクを止めます（今は裏のコマンドだけ。ほかは止める口が無いので何もしない）。止める頼みを送れたら、
    /// 終わるまで「止めている途中」にして、ボタンを押せなくします。
    pub(crate) fn stop_task(&mut self, id: &TaskId) {
        if id.kind != TaskKind::Command || self.task_stopping.contains(&id.id) {
            return;
        }
        if self.background.stop(&id.id) {
            // 終わった物は「止めている途中」から外す。
            let background = &self.background;
            self.task_stopping.retain(|id| background.is_running(id));
            self.task_stopping.insert(id.id.clone());
        } else {
            // 押したときにはもう終わっていた。一覧は次の描画で終わったものに移る。
            self.inform(self.l.t("task_already_finished"));
        }
    }
}
