//! タスクの一覧（右のパネルの「タスク」と、入力欄の上のタスクのトレイ）。
//!
//! エージェントが動かしている・動かしたもののうち、時間のかかるもの（裏のコマンド・ワークフロー・
//! 別のモデルへの委任）を 1 つの形（`Task`）にまとめます。正本はそれぞれの持ち主（裏のコマンドは
//! `Background`、ワークフローと委任は会話のツールの行と `WorkflowView`）にあり、ここは描くたびに組み立てる写しです。
//! 種類と状態は enum で持ち、画面の字では判定しません。
//!
//! 止められるのは裏のコマンドだけです。ワークフローと委任はエージェントの依頼の中で動いているので、
//! 1 つだけを止める口がありません（止めるときは入力欄の「止める」で依頼ごと止めます）。

use super::*;
use crate::workflow::{AgentRun, RunState};

/// パネルに出す、終わったものの数の上限（会話の履歴から読んだものが溜まっても重くしない）。
pub(super) const MAX_FINISHED: usize = 50;
/// 進み具合の一言にする、裏のコマンドの出力の最後の行の長さの上限（字数）。
const PROGRESS_CHARS: usize = 120;

/// タスクの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TaskKind {
    /// 裏で動かすコマンド（`run_command` の `run_in_background`）。
    Command,
    /// ワークフロー（`run_workflow`）。
    Workflow,
    /// 別のモデルへの委任（`delegate_task`）。
    Delegate,
}

impl TaskKind {
    pub(super) fn icon(self) -> Icon {
        match self {
            Self::Command => Icon::Terminal,
            // 委任（会話と同じ Flow）と見分けるため、ワークフローは段が下がっていく TreeView。
            Self::Workflow => Icon::TreeView,
            // 会話の委任の行と同じ印。
            Self::Delegate => Icon::Flow,
        }
    }

    pub(super) fn label_key(self) -> &'static str {
        match self {
            Self::Command => "task_kind_command",
            Self::Workflow => "task_kind_workflow",
            Self::Delegate => "task_kind_delegate",
        }
    }
}

/// タスクの状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskState {
    Running,
    Done,
    Failed,
    Stopped,
}

impl TaskState {
    pub(super) fn label_key(self) -> &'static str {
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
pub(super) struct TaskId {
    pub kind: TaskKind,
    pub id: String,
}

/// 進み具合の一言（字にするのは描くとき）。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TaskProgress {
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
pub(super) struct Task {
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
    pub(super) fn stoppable(&self) -> bool {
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
fn from_tool(row: &ToolRow, workflows: &HashMap<String, WorkflowView>, now: f64) -> Option<Task> {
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
    let run = view.map(|view| conversation::flow_state(view, row));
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
pub(super) fn collect(
    items: &[ChatItem],
    workflows: &HashMap<String, WorkflowView>,
    jobs: &[crate::background::JobView],
    stopping: &HashSet<String>,
    now: f64,
) -> Vec<Task> {
    let mut all: Vec<Task> = items
        .iter()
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
pub(super) fn running_count(tasks: &[Task]) -> usize {
    tasks
        .iter()
        .filter(|task| task.state == TaskState::Running)
        .count()
}

/// 進み具合の一言を字にします。
pub(super) fn progress_text(progress: &TaskProgress, l: &L10n) -> Option<String> {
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

/// パネルの 1 枚で押されたこと。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PanelAction {
    /// 開く・閉じる（選んだ印を付け替える）。
    Toggle(TaskId),
    /// 止める（裏のコマンド）。
    Stop(TaskId),
}

/// 「タスク」のパネルの中身: 「実行中」と「終わったもの」の 2 つの区切りに、カードを並べます。
/// `open` のカードは紫の地と枠にし、下に中身（コマンドの出力の終わり・ワークフローのエージェント）を出します。
pub(super) fn panel(
    ui: &mut Ui,
    l: &L10n,
    tasks: &[Task],
    open: Option<&TaskId>,
    detail: &dyn Fn(&TaskId) -> Detail,
) -> Option<PanelAction> {
    let mut action = None;
    if tasks.is_empty() {
        let title = l.t("task_empty");
        let body = l.t("task_empty_hint");
        crate::status_ui::EmptyState::new(Icon::Parent, &title)
            .body(&body)
            .show(ui);
        return None;
    }
    let running: Vec<&Task> = tasks
        .iter()
        .filter(|task| task.state == TaskState::Running)
        .collect();
    let finished: Vec<&Task> = tasks
        .iter()
        .filter(|task| task.state != TaskState::Running)
        .collect();
    egui::ScrollArea::vertical()
        .id_salt("task_panel")
        .auto_shrink(false)
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(tokens::SP_8 as i8, tokens::SP_4 as i8))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = tokens::SP_8;
                    // 「実行中」は空でも出し（「動いているものはありません」）、「終わったもの」は空なら出さない。
                    for (title, group, always) in [
                        (l.t("task_group_running"), &running, true),
                        (l.t("task_group_finished"), &finished, false),
                    ] {
                        if group.is_empty() && !always {
                            continue;
                        }
                        list::section_header(ui, None, &title, Some(group.len()), &[]);
                        if group.is_empty() {
                            ui.prose(
                                RichText::new(l.t("task_none_running"))
                                    .font(tokens::TextRole::Caption.font())
                                    .color(theme::TEXT_TERTIARY),
                            );
                        }
                        for task in group.iter() {
                            let is_open = open == Some(&task.id);
                            if let Some(chosen) = card(ui, l, task, is_open, detail) {
                                action = Some(chosen);
                            }
                        }
                    }
                });
        });
    action
}

/// タスクの 1 枚（地 `BG_SURFACE`・`R_MD`。開いたものは紫の地 `BG_SELECTED_IDE` と枠 `IDE_A40`）。
/// 1 行目: 種類のアイコン 18＋種類＋状態（動いている間は、上の見出しが「実行中」なので出さない）、右に経過時間と停止。
/// 2 行目: 名前 12 `TEXT_PRIMARY`。3 行目: 進み具合 11 `TEXT_SECONDARY`。
fn card(
    ui: &mut Ui,
    l: &L10n,
    task: &Task,
    open: bool,
    detail: &dyn Fn(&TaskId) -> Detail,
) -> Option<PanelAction> {
    let mut action = None;
    let (fill, stroke) = if open {
        (theme::BG_SELECTED_IDE, tokens::IDE_A40)
    } else {
        (theme::BG_SURFACE, theme::BORDER_SUBTLE)
    };
    // カードのどこを押しても開けるよう、先に押せる場所を取る（止めるボタンはその上で受ける）。
    let scope = ui.scope_builder(
        egui::UiBuilder::new()
            .id_salt(("task_card", &task.id))
            .sense(Sense::click()),
        |ui| {
            Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, stroke))
                .corner_radius(tokens::radius(tokens::R_MD))
                .inner_margin(Margin::symmetric(tokens::SP_8 as i8, tokens::SP_8 as i8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = tokens::SP_2;
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), tokens::CTL_SM),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = tokens::SP_8;
                            task.id
                                .kind
                                .icon()
                                .show(ui, IconSize::Medium, theme::TEXT_SECONDARY);
                            ui.label(
                                RichText::new(l.t(task.id.kind.label_key()))
                                    .font(tokens::TextRole::Caption.font())
                                    .color(theme::TEXT_SECONDARY),
                            );
                            state_mark(ui, l, task.state, task.stopping);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = tokens::SP_4;
                                let stop_label = if task.stopping {
                                    l.t("task_stopping")
                                } else {
                                    l.t("background_stop")
                                };
                                if task.stoppable()
                                    && icon_button(
                                        ui,
                                        Icon::Stop,
                                        ButtonStyle::SmallDanger,
                                        &stop_label,
                                        !task.stopping,
                                    )
                                    .clicked()
                                {
                                    action = Some(PanelAction::Stop(task.id.clone()));
                                }
                                if let Some(seconds) = task.elapsed {
                                    ui.label(
                                        RichText::new(conversation::clock_text(seconds))
                                            .font(tokens::TextRole::MonoSmall.font())
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                }
                            });
                        },
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(first_line(&task.name))
                                .font(tokens::TextRole::Label.font())
                                .color(theme::TEXT_PRIMARY),
                        )
                        .truncate(),
                    );
                    if let Some(progress) = progress_text(&task.progress, l) {
                        ui.add(
                            egui::Label::new(
                                RichText::new(progress)
                                    .font(tokens::TextRole::Caption.font())
                                    .color(theme::TEXT_SECONDARY),
                            )
                            .truncate(),
                        );
                    }
                    if open {
                        match detail(&task.id) {
                            Detail::Lines(lines) => {
                                for (state, line) in lines {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                                        if let Some(state) = state {
                                            state_icon(ui, state);
                                        }
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(line)
                                                    .font(tokens::TextRole::MonoSmall.font())
                                                    .color(theme::TEXT_SECONDARY),
                                            )
                                            .truncate(),
                                        );
                                    });
                                }
                            }
                            Detail::Flow {
                                columns,
                                waiting,
                                current,
                            } => {
                                ui.add_space(tokens::SP_4);
                                let waiting = l.t(waiting);
                                workflow_graph::show(
                                    ui,
                                    l,
                                    &columns,
                                    &waiting,
                                    fill,
                                    current.as_deref(),
                                    &task.id,
                                );
                            }
                        }
                    }
                });
        },
    );
    let response = scope
        .response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .tip(&task.name);
    if response.clicked() && action.is_none() {
        action = Some(PanelAction::Toggle(task.id.clone()));
    }
    action
}

/// 状態のアイコン 14 と文字。停止している途中だけスピナー 14 にし、動いている間は何も出しません。
fn state_mark(ui: &mut Ui, l: &L10n, state: TaskState, stopping: bool) {
    if stopping {
        crate::status_ui::spinner(ui, crate::status_ui::SpinnerSize::Small);
    } else if state == TaskState::Running {
        return;
    } else {
        state_icon(ui, state);
    }
    let color = match state {
        TaskState::Failed => theme::DANGER,
        _ => theme::TEXT_SECONDARY,
    };
    ui.label(
        RichText::new(if stopping {
            l.t("task_stopping")
        } else {
            l.t(state.label_key())
        })
        .font(tokens::TextRole::Caption.font())
        .color(color),
    );
}

fn state_icon(ui: &mut Ui, state: TaskState) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(IconSize::Small.px()), Sense::hover());
    paint_state(ui, rect.center(), state);
}

/// 状態のアイコン 14 を `center` に描きます（場所は取らない）。タスクのカードとワークフローの図で同じ物を使う正本：
/// 動いている ArrowRight `TEXT_PRIMARY`（箱ごとに回さない）・完了 CheckCircle `OK`・失敗 ErrorCircle `DANGER`・
/// 止めた Stop `TEXT_TERTIARY`。
pub(super) fn paint_state(ui: &Ui, center: Pos2, state: TaskState) {
    match state {
        TaskState::Running => {
            Icon::ArrowRight.paint(ui, center, IconSize::Small, theme::TEXT_PRIMARY);
        }
        TaskState::Done => Icon::CheckCircle.paint(ui, center, IconSize::Small, theme::OK),
        TaskState::Failed => Icon::ErrorCircle.paint(ui, center, IconSize::Small, theme::DANGER),
        TaskState::Stopped => Icon::Stop.paint(ui, center, IconSize::Small, theme::TEXT_TERTIARY),
    }
}

/// 開いたカードの下に出す、コマンドの出力の終わりの行数。
pub(super) const DETAIL_LINES: usize = 8;

/// 開いたカードの下に出す 1 行（状態の印があれば左に出す）。コマンドの出力の終わりの数行に使う。
pub(super) type DetailLine = (Option<TaskState>, String);

/// 開いたカードの下に出す中身。
pub(super) enum Detail {
    /// 行（コマンドの出力の終わり）。
    Lines(Vec<DetailLine>),
    /// ワークフローの図（段を列・エージェントを箱にしたもの）。`waiting` は列が無いときの文言の鍵。
    Flow {
        columns: Vec<workflow_graph::Column>,
        waiting: &'static str,
        /// 今の段（ワークフローが動いているときの `progress.phase`）。図を横に寄せる先と時機に使う。
        current: Option<String>,
    },
}

/// ワークフローの図の中身。状態はワークフローの正本（`conversation::flow_state` と `AgentState::run`）で決め、
/// ワークフローが終わっていれば、動いているままのエージェントは止まったとして出します。
pub(super) fn workflow_flow(view: &WorkflowView, run: RunState) -> Detail {
    Detail::Flow {
        columns: workflow_graph::columns(view, run),
        current: (run == RunState::Running)
            .then(|| view.progress.phase.clone())
            .flatten(),
        waiting: if run == RunState::Running {
            "workflow_waiting"
        } else {
            "workflow_no_agents"
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::{JobState, JobView};
    use std::time::Duration;

    fn row(id: &str, name: &str, kind: ToolKind, state: ToolState) -> ToolRow {
        ToolRow {
            id: id.to_owned(),
            name: name.to_owned(),
            kind,
            summary: format!("{name} の中身"),
            state,
            output: std::sync::Arc::from(""),
            patch: None,
            file: None,
            arguments: Default::default(),
            started_at: Some(10.0),
            finished_at: (state != ToolState::Running).then_some(15.0),
            judged: Vec::new(),
        }
    }

    fn job(id: &str, state: JobState, output: &str) -> JobView {
        JobView {
            id: id.to_owned(),
            command: "npm run dev".to_owned(),
            description: None,
            state,
            elapsed: Duration::from_secs(3),
            output: output.to_owned(),
            truncated: false,
        }
    }

    #[test]
    fn ワークフローと委任と裏のコマンドだけを集め動いているものを先にする() {
        let items = vec![ChatItem::Tools(vec![
            row("1", "read_workspace_file", ToolKind::Read, ToolState::Done),
            row(
                "2",
                crate::tools::DELEGATE_TOOL,
                ToolKind::Delegate,
                ToolState::Done,
            ),
            row(
                "3",
                crate::workflow::RUN_TOOL,
                ToolKind::Other,
                ToolState::Running,
            ),
        ])];
        let jobs = vec![
            job("bg-1", JobState::Exited(Some(2)), ""),
            job("bg-2", JobState::Running, "compiling\nready on :3000\n\n"),
        ];
        let stopping = HashSet::from(["bg-2".to_owned(), "bg-1".to_owned()]);
        let tasks = collect(&items, &HashMap::new(), &jobs, &stopping, 30.0);
        let ids: Vec<(TaskKind, &str)> = tasks
            .iter()
            .map(|task| (task.id.kind, task.id.id.as_str()))
            .collect();
        assert_eq!(
            ids,
            vec![
                (TaskKind::Command, "bg-2"),
                (TaskKind::Workflow, "3"),
                (TaskKind::Command, "bg-1"),
                (TaskKind::Delegate, "2"),
            ]
        );
        assert_eq!(running_count(&tasks), 2);
        // 動いているコマンドは出力の最後の空でない行、終わったものは終了コード。
        assert_eq!(
            tasks[0].progress,
            TaskProgress::Output("ready on :3000".to_owned())
        );
        assert_eq!(tasks[2].state, TaskState::Failed);
        assert_eq!(tasks[2].progress, TaskProgress::ExitCode(2));
        // 経過時間: 動いているツールは今まで、終わったものは終わるまで。
        assert_eq!(tasks[1].elapsed, Some(20.0));
        assert_eq!(tasks[3].elapsed, Some(5.0));
        // 止められるのは動いている裏のコマンドだけ。
        let stoppable: Vec<bool> = tasks.iter().map(Task::stoppable).collect();
        assert_eq!(stoppable, vec![true, false, false, false]);
        // 止めている途中の印は、動いているものにだけ付く（終わったものは外れる）。
        let stopping: Vec<bool> = tasks.iter().map(|task| task.stopping).collect();
        assert_eq!(stopping, vec![true, false, false, false]);
    }

    #[test]
    fn ワークフローは会話のカードと同じ状態を出し_終わったら動いているエージェントを残さない() {
        let tools = |state: ToolState| {
            vec![ChatItem::Tools(vec![row(
                "w",
                crate::workflow::RUN_TOOL,
                ToolKind::Other,
                state,
            )])]
        };
        let agent = |state: &'static str| crate::workflow::AgentState {
            label: "review".to_owned(),
            phase: None,
            state,
            key: String::new(),
            result: None,
        };
        let mut workflows = HashMap::new();
        workflows.insert(
            "w".to_owned(),
            WorkflowView {
                name: "review-changes".to_owned(),
                status: "running".to_owned(),
                progress: crate::workflow::Progress {
                    phase: Some("Verify".to_owned()),
                    logs: Vec::new(),
                    agents: vec![agent("done"), agent("cached"), agent("running")],
                },
            },
        );
        let none = HashSet::new();
        // 動いている間: 動いているエージェントを数え、中身もぐるぐる。
        let items = tools(ToolState::Running);
        let tasks = collect(&items, &workflows, &[], &none, 30.0);
        assert_eq!(tasks[0].name, "review-changes");
        assert_eq!(tasks[0].state, TaskState::Running);
        assert_eq!(
            tasks[0].progress,
            TaskProgress::Agents {
                done: 2,
                total: 3,
                running: 1,
                phase: Some("Verify".to_owned()),
            }
        );
        assert_eq!(
            workflow_graph::columns(&workflows["w"], RunState::Running)[0].nodes[2].state,
            AgentRun::Running
        );
        // 依頼を止めた（ツールの行は失敗、保存は running のまま）: 会話のカードと同じく「止めた」。
        // 動いているままのエージェントは止まったものとして数え、印も止めたにする。
        let items = tools(ToolState::Failed);
        let row = match &items[0] {
            ChatItem::Tools(rows) => &rows[0],
            _ => unreachable!(),
        };
        let run = conversation::flow_state(&workflows["w"], row);
        assert_eq!(run, RunState::Stopped);
        let tasks = collect(&items, &workflows, &[], &none, 30.0);
        assert_eq!(tasks[0].state, TaskState::Stopped);
        assert_eq!(
            tasks[0].progress,
            TaskProgress::Agents {
                done: 2,
                total: 3,
                running: 0,
                phase: Some("Verify".to_owned()),
            }
        );
        assert_eq!(
            workflow_graph::columns(&workflows["w"], run)[0].nodes[2].state,
            AgentRun::Stopped
        );
        // 保存が failed なら、ツールの行に関わらず「失敗」（会話のカードと同じ）。
        workflows.get_mut("w").unwrap().status = "failed".to_owned();
        let tasks = collect(&items, &workflows, &[], &none, 30.0);
        assert_eq!(tasks[0].state, TaskState::Failed);
    }

    #[test]
    fn 終わったものは上限までにする() {
        let jobs: Vec<JobView> = (0..MAX_FINISHED + 5)
            .map(|n| job(&format!("bg-{n}"), JobState::Stopped, ""))
            .collect();
        let tasks = collect(&[], &HashMap::new(), &jobs, &HashSet::new(), 0.0);
        assert_eq!(tasks.len(), MAX_FINISHED);
        // 新しいものが上。
        assert_eq!(tasks[0].id.id, format!("bg-{}", MAX_FINISHED + 4));
    }
}
