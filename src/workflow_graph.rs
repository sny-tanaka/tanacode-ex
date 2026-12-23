//! ワークフローの図（GitHub Actions の図のような形）。段を左から右へ列に並べ、エージェントを箱にして縦に積み、
//! 列と列を線でつなぎます。タスクのパネルでワークフローのカードを開いたときに出します（会話のカードは段の行のまま）。
//!
//! 段の並べ方は会話のカードと同じ `workflow_groups`（出てきた順）、段とエージェントの状態はワークフローの正本
//! （`workflow::Progress::phase_state`・`AgentState::run`）から引き、印はタスクのパネルと同じ `tasks::paint_state`
//! で描きます。図は動きを持たず、動いているエージェントのぐるぐるだけが描き直しを頼みます（動いている間だけ）。

use super::*;
use crate::workflow::{AgentRun, RunState};

/// 1 列に出す箱の数の上限。超えた分は列の下に「ほか N 件」と数だけ出す（多いと図が縦に長くなりすぎるため）。
pub(super) const MAX_NODES: usize = 12;
/// どちらかの列の箱がこの数を超えたら、箱どうしではなく列の見出しどうしを 1 本でつなぐ（線が束に見えないように）。
pub(super) const BUNDLE_OVER: usize = 6;

/// 図の箱 1 つ（エージェント）。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Node {
    pub label: String,
    pub state: AgentRun,
}

/// 図の列 1 つ（段）。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Column {
    /// 段の名前（段の無いエージェントの列は `None`）。
    pub title: Option<String>,
    pub state: AgentRun,
    /// 終わったエージェントの数と、全部の数。
    pub done: usize,
    pub total: usize,
    /// 出す箱（`MAX_NODES` まで）。
    pub nodes: Vec<Node>,
}

impl Column {
    /// 出しきれなかった箱の数。
    pub(super) fn hidden(&self) -> usize {
        self.total - self.nodes.len()
    }
}

/// ワークフローの進み具合から、図の列を作ります。`run` はワークフローの状態（`conversation::flow_state`）。
pub(super) fn columns(view: &WorkflowView, run: RunState) -> Vec<Column> {
    let progress = &view.progress;
    workflow_groups(progress)
        .into_iter()
        .map(|(phase, agents)| {
            let (state, done) = progress.phase_state(phase, &agents, run);
            let all: Vec<Node> = agents
                .iter()
                .map(|&index| {
                    let agent = &progress.agents[index];
                    Node {
                        label: agent.label.clone(),
                        state: agent.run(run),
                    }
                })
                .collect();
            let nodes = shown(all);
            Column {
                title: phase.map(str::to_owned),
                state,
                done,
                total: agents.len(),
                nodes,
            }
        })
        .collect()
}

/// 列に出す箱を `MAX_NODES` までに絞ります。動いているものと失敗したものを先に残し（隠れると、列の印が失敗なのに
/// どれか分からなくなるため）、残りを出てきた順で埋めて、並びは出てきた順に戻します。
fn shown(nodes: Vec<Node>) -> Vec<Node> {
    if nodes.len() <= MAX_NODES {
        return nodes;
    }
    let urgent = |node: &Node| matches!(node.state, AgentRun::Running | AgentRun::Failed);
    let mut keep: Vec<usize> = (0..nodes.len()).filter(|&i| urgent(&nodes[i])).collect();
    keep.truncate(MAX_NODES);
    let room = MAX_NODES - keep.len();
    keep.extend((0..nodes.len()).filter(|&i| !urgent(&nodes[i])).take(room));
    keep.sort_unstable();
    let mut nodes: Vec<Option<Node>> = nodes.into_iter().map(Some).collect();
    keep.into_iter().filter_map(|i| nodes[i].take()).collect()
}

/// 箱の左右の真ん中の点（線をつなぐ所）。
#[derive(Clone, Copy)]
struct Port {
    left: Pos2,
    right: Pos2,
}

/// 図を描きます。幅が足りなければ横にスクロールします（右のパネルは狭いので）。`salt` は図ごとの区別。
/// `waiting` は列が無いときの文（まだ動いていない・動かなかった）。
/// 開いたとき（前のフレームで描いていなかったとき）と、動いている列が変わったときは、その列まで横に寄せます。
/// 右に続きがあれば、右の端を地の色（`ground`）へ薄くして、続きがあると分かるようにします（スクロールバーも常に出す）。
pub(super) fn show(
    ui: &mut Ui,
    l: &L10n,
    columns: &[Column],
    waiting: &str,
    ground: Color32,
    current: Option<&str>,
    salt: impl std::hash::Hash + std::fmt::Debug,
) {
    if columns.is_empty() {
        ui.label(
            RichText::new(waiting)
                .font(tokens::TextRole::Caption.font())
                .color(theme::TEXT_SECONDARY),
        );
        return;
    }
    let rows = columns
        .iter()
        .map(|column| column.nodes.len() + usize::from(column.hidden() > 0))
        .max()
        .unwrap_or(0);
    let count = columns.len() as f32;
    let size = Vec2::new(
        count * tokens::FLOW_NODE_W + (count - 1.0) * tokens::FLOW_COL_GAP,
        tokens::ROW_SM + rows as f32 * (tokens::FLOW_NODE_H + tokens::FLOW_NODE_GAP),
    );
    let id = ui.make_persistent_id(("workflow_graph", &salt));
    let step = tokens::FLOW_NODE_W + tokens::FLOW_COL_GAP;
    let mut area = egui::ScrollArea::horizontal()
        .id_salt(("workflow_graph", salt))
        .auto_shrink([false, true])
        // 図が幅に収まっているときはバーを出さない。
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded);
    if let Some(column) = scroll_target(ui, id, columns, current) {
        // 寄せる位置は列の境目（列の左の辺を見える所の左の端に）。右の端まで寄せきれないときは、寄せられる所までの
        // 境目にそろえ、列が半端に切れないようにする。
        let max = (size.x - ui.available_width()).max(0.0);
        let target = (column as f32 * step).min(max);
        area = area.horizontal_scroll_offset((target / step).floor() * step);
    }
    // この図のスクロールだけ、乗せていないときもバーが見える濃さにする（浮くバーの既定は、乗せていないと見えない）。
    let output = ui
        .scope(|ui| {
            let scroll = &mut ui.style_mut().spacing.scroll;
            scroll.floating_width = tokens::FLOW_SCROLL_BAR_W;
            scroll.foreground_color = true;
            scroll.dormant_handle_opacity = tokens::FLOW_SCROLL_HANDLE_OPACITY;
            area.show(ui, |ui| draw(ui, l, columns, size))
        })
        .inner;
    // 左右に続きがあれば、その端を地の色へ薄くする（図の高さだけ。スクロールバーとカードの余白には掛けない）。
    let view = output.inner_rect;
    let graph = Rect::from_min_size(view.min, Vec2::new(view.width(), size.y.min(view.height())));
    let offset = output.state.clamped_offset().x;
    if offset > 0.0 {
        fade(ui, graph, ground, Side::Left);
    }
    if offset + view.width() < output.content_size.x - 1.0 {
        fade(ui, graph, ground, Side::Right);
    }
}

/// 図そのもの（列の見出し・箱・線）を描きます。
fn draw(ui: &mut Ui, l: &L10n, columns: &[Column], size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let mut ports: Vec<ColumnPorts> = Vec::with_capacity(columns.len());
    for (index, column) in columns.iter().enumerate() {
        let left = rect.left() + index as f32 * (tokens::FLOW_NODE_W + tokens::FLOW_COL_GAP);
        ports.push(column_view(
            ui,
            l,
            column,
            index,
            Pos2::new(left, rect.top()),
        ));
    }
    for (index, pair) in ports.windows(2).enumerate() {
        // 動いている列へ入る線は少し明るく（動きは付けない）。
        let color = if columns[index + 1].state == AgentRun::Running {
            theme::TEXT_SECONDARY
        } else {
            theme::BORDER_STRONG
        };
        let (from, to) = (&pair[0], &pair[1]);
        if from.nodes.len() > BUNDLE_OVER || to.nodes.len() > BUNDLE_OVER {
            // 見出しどうしは、数の字と状態の印にくっつかないよう、両端を離す。
            let gap = Vec2::new(tokens::SP_8, 0.0);
            curve(
                ui,
                from.head.right + gap,
                to.head.left - gap,
                Stroke::new(1.0, color),
            );
        } else {
            edges(ui, &from.nodes, &to.nodes, color);
        }
    }
}

/// 横に寄せる先の列。開いたとき（前のフレームで描いていない）か、今の段（`current`。ワークフローが動いている
/// ときの `progress.phase`）が変わったときだけ返し、ほかは人のスクロールに任せます（並んで動く段で手前の段が
/// 終わっても寄せ直さない）。寄せる先は今の段の列、無ければ動いている最初の列。覚えるのは画面の中だけ（保存しない）。
fn scroll_target(
    ui: &Ui,
    id: egui::Id,
    columns: &[Column],
    current: Option<&str>,
) -> Option<usize> {
    let pass = ui.ctx().cumulative_pass_nr();
    let last: Option<(u64, Option<String>)> = ui.ctx().data(|data| data.get_temp(id));
    ui.ctx()
        .data_mut(|data| data.insert_temp(id, (pass, current.map(str::to_owned))));
    if !should_scroll(
        last.as_ref().map(|(seen, phase)| (*seen, phase.as_deref())),
        pass,
        current,
    ) {
        return None;
    }
    columns
        .iter()
        .position(|column| current.is_some() && column.title.as_deref() == current)
        .or_else(|| {
            columns
                .iter()
                .position(|column| column.state == AgentRun::Running)
        })
}

/// `scroll_target` の寄せるかどうか（画面に依らない部分）。`last` は前に描いたフレームの番号と、そのときの今の段。
fn should_scroll(last: Option<(u64, Option<&str>)>, pass: u64, current: Option<&str>) -> bool {
    let reopened = last.is_none_or(|(seen, _)| seen + 1 < pass);
    let changed = last.is_some_and(|(_, phase)| phase != current);
    reopened || changed
}

/// 薄くする端。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// 端の `FLOW_FADE_W` を、内側の透明から端の地の色へ薄くする。
fn fade(ui: &Ui, view: Rect, ground: Color32, side: Side) {
    let (rect, inner_left) = match side {
        Side::Left => (
            Rect::from_min_max(
                view.left_top(),
                Pos2::new(view.left() + tokens::FLOW_FADE_W, view.bottom()),
            ),
            false,
        ),
        Side::Right => (
            Rect::from_min_max(
                Pos2::new(view.right() - tokens::FLOW_FADE_W, view.top()),
                view.right_bottom(),
            ),
            true,
        ),
    };
    let clear = ground.gamma_multiply(0.0);
    let (left, right) = if inner_left {
        (clear, ground)
    } else {
        (ground, clear)
    };
    let mut mesh = egui::epaint::Mesh::default();
    mesh.colored_vertex(rect.left_top(), left);
    mesh.colored_vertex(rect.right_top(), right);
    mesh.colored_vertex(rect.left_bottom(), left);
    mesh.colored_vertex(rect.right_bottom(), right);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// 列の線をつなぐ点（見出しと、箱ごと）。
struct ColumnPorts {
    head: Port,
    nodes: Vec<Port>,
}

/// 列の見出し（状態の印 14・段の名前・終わった数）と箱を描き、線をつなぐ点を返します。`number` は列の番号。
fn column_view(
    ui: &mut Ui,
    l: &L10n,
    column: &Column,
    number: usize,
    top_left: Pos2,
) -> ColumnPorts {
    let width = tokens::FLOW_NODE_W;
    let head = Rect::from_min_size(top_left, Vec2::new(width, tokens::ROW_SM));
    let icon = IconSize::Small.px();
    tasks::paint_state(
        ui,
        Pos2::new(head.left() + icon / 2.0, head.center().y),
        tasks::TaskState::from(column.state),
    );
    let count = format!("{}/{}", column.done, column.total);
    let count_galley = ui.painter().layout_no_wrap(
        count,
        tokens::TextRole::MonoSmall.font(),
        theme::TEXT_SECONDARY,
    );
    let count_pos = Pos2::new(
        head.right() - count_galley.size().x,
        head.center().y - count_galley.size().y / 2.0,
    );
    let title = column
        .title
        .clone()
        .unwrap_or_else(|| l.t("workflow_graph_unphased"));
    let title_left = head.left() + icon + tokens::SP_8;
    let title_width = (count_pos.x - tokens::SP_8 - title_left).max(0.0);
    paint_truncated(
        ui,
        &title,
        tokens::TextRole::Label.font(),
        theme::TEXT_PRIMARY,
        Pos2::new(title_left, head.center().y),
        title_width,
    );
    ui.painter()
        .galley(count_pos, count_galley, theme::TEXT_SECONDARY);
    let mut ports = Vec::with_capacity(column.nodes.len());
    let mut y = head.bottom();
    for (index, node) in column.nodes.iter().enumerate() {
        let rect = Rect::from_min_size(
            Pos2::new(head.left(), y),
            Vec2::new(width, tokens::FLOW_NODE_H),
        );
        node_view(ui, l, node, rect, (number, index));
        ports.push(Port {
            left: rect.left_center(),
            right: rect.right_center(),
        });
        y += tokens::FLOW_NODE_H + tokens::FLOW_NODE_GAP;
    }
    if column.hidden() > 0 {
        let more = l
            .t("workflow_graph_more")
            .replace("{count}", &column.hidden().to_string());
        paint_truncated(
            ui,
            &more,
            tokens::TextRole::Caption.font(),
            theme::TEXT_SECONDARY,
            Pos2::new(head.left() + tokens::SP_8, y + tokens::FLOW_NODE_H / 2.0),
            width - tokens::SP_8,
        );
    }
    ColumnPorts {
        head: Port {
            left: head.left_center(),
            right: head.right_center(),
        },
        nodes: ports,
    }
}

/// エージェントの箱（地 `BG_PANEL`・枠 1px・`R_SM`）。中に状態の印 14 と名前（切り詰める）。乗せると名前と状態の全文。
/// 枠は 失敗 `DANGER_A40`・動いている `TEXT_SECONDARY`・ほか `BORDER_STRONG`。
fn node_view(ui: &mut Ui, l: &L10n, node: &Node, rect: Rect, id: (usize, usize)) {
    let border = match node.state {
        AgentRun::Failed => tokens::DANGER_A40,
        AgentRun::Running => theme::TEXT_SECONDARY,
        AgentRun::Done | AgentRun::Cached | AgentRun::Stopped => theme::BORDER_STRONG,
    };
    let painter = ui.painter();
    painter.rect_filled(rect, tokens::R_SM, theme::BG_PANEL);
    painter.rect_stroke(
        rect,
        tokens::R_SM,
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    let icon = IconSize::Small.px();
    let state = tasks::TaskState::from(node.state);
    tasks::paint_state(
        ui,
        Pos2::new(rect.left() + tokens::SP_8 + icon / 2.0, rect.center().y),
        state,
    );
    let text_left = rect.left() + tokens::SP_8 + icon + tokens::SP_8;
    let text = match node.state {
        AgentRun::Running | AgentRun::Failed => theme::TEXT_PRIMARY,
        AgentRun::Done | AgentRun::Cached | AgentRun::Stopped => theme::TEXT_SECONDARY,
    };
    paint_truncated(
        ui,
        &node.label,
        tokens::TextRole::Label.font(),
        text,
        Pos2::new(text_left, rect.center().y),
        rect.right() - tokens::SP_8 - text_left,
    );
    // 状態は会話のカードの補足と同じ言葉で出す（前回の結果を使ったものは、そうと分かるように）。
    let state_label = match node.state {
        AgentRun::Cached => l.t("workflow_cached"),
        _ => l.t(state.label_key()),
    };
    let speak = format!("{} · {state_label}", node.label);
    let response = ui.interact(
        rect,
        ui.scope_id().with(("workflow_node", id)),
        Sense::hover(),
    );
    // 読み上げの名前にも、名前と状態を入れる（図は字を描くだけなので）。
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ListItem, true, &speak));
    response.tip(speak);
}

/// 列と列の箱を線でつなぎます。片側が 1 つならじかに、両側が複数なら列の間の 1 点に集めてから分けます
/// （tanacode の図と同じ。箱が多いときに線が増えすぎないため）。
fn edges(ui: &Ui, from: &[Port], to: &[Port], color: Color32) {
    if from.is_empty() || to.is_empty() {
        return;
    }
    let stroke = Stroke::new(1.0, color);
    if from.len() == 1 || to.len() == 1 {
        for a in from {
            for b in to {
                curve(ui, a.right, b.left, stroke);
            }
        }
        return;
    }
    let mid_x = (from[0].right.x + to[0].left.x) / 2.0;
    let points = from.len() + to.len();
    let hub_y = (from.iter().map(|port| port.right.y).sum::<f32>()
        + to.iter().map(|port| port.left.y).sum::<f32>())
        / points as f32;
    let hub = Pos2::new(mid_x, hub_y);
    for a in from {
        curve(ui, a.right, hub, stroke);
    }
    for b in to {
        curve(ui, hub, b.left, stroke);
    }
}

/// 横向きの S 字の線。
fn curve(ui: &Ui, start: Pos2, end: Pos2, stroke: Stroke) {
    let mid = (start.x + end.x) / 2.0;
    let shape = egui::epaint::CubicBezierShape::from_points_stroke(
        [start, Pos2::new(mid, start.y), Pos2::new(mid, end.y), end],
        false,
        Color32::TRANSPARENT,
        stroke,
    );
    ui.painter().add(shape);
}

/// 1 行の字を、幅に収まらなければ「…」で切り詰めて、左の真ん中を `left_center` にして描きます。
fn paint_truncated(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    left_center: Pos2,
    width: f32,
) {
    let mut job =
        egui::text::LayoutJob::simple_singleline(first_line(text).to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    let galley = ui.painter().layout_job(job);
    let pos = Pos2::new(left_center.x, left_center.y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::{AgentState, Progress};

    fn view(
        status: &str,
        phase: Option<&str>,
        agents: Vec<(&str, Option<&str>, &'static str)>,
    ) -> WorkflowView {
        WorkflowView {
            name: "review".to_owned(),
            status: status.to_owned(),
            progress: Progress {
                phase: phase.map(str::to_owned),
                logs: Vec::new(),
                agents: agents
                    .into_iter()
                    .map(|(label, phase, state)| AgentState {
                        label: label.to_owned(),
                        phase: phase.map(str::to_owned),
                        state,
                        key: String::new(),
                        result: None,
                    })
                    .collect(),
            },
        }
    }

    #[test]
    fn 寄せるのは開いたときと今の段が変わったときだけ() {
        // 初めて開いた・閉じて開き直した（前のフレームで描いていない）。
        assert!(should_scroll(None, 10, Some("Verify")));
        assert!(should_scroll(Some((5, Some("Verify"))), 10, Some("Verify")));
        // 描き続けていて、今の段が同じなら寄せない（並んで動く段で手前の段が終わっても寄せ直さない）。
        assert!(!should_scroll(
            Some((9, Some("Verify"))),
            10,
            Some("Verify")
        ));
        // 今の段が次へ移った・ワークフローが終わった。
        assert!(should_scroll(Some((9, Some("Verify"))), 10, Some("Report")));
        assert!(should_scroll(Some((9, Some("Verify"))), 10, None));
        assert!(!should_scroll(Some((9, None)), 10, None));
    }

    #[test]
    fn 段を出てきた順の列にし_状態は正本から引く() {
        let view = view(
            "running",
            Some("Verify"),
            vec![
                ("review:a", Some("Review"), "done"),
                ("review:b", Some("Review"), "cached"),
                ("verify:a", Some("Verify"), "running"),
                ("verify:b", Some("Verify"), "failed"),
                ("note", None, "done"),
            ],
        );
        let columns = columns(&view, RunState::Running);
        let titles: Vec<Option<&str>> = columns.iter().map(|c| c.title.as_deref()).collect();
        assert_eq!(titles, vec![Some("Review"), Some("Verify"), None]);
        assert_eq!(
            (columns[0].state, columns[0].done, columns[0].total),
            (AgentRun::Done, 2, 2)
        );
        assert_eq!(columns[1].state, AgentRun::Running);
        assert_eq!(columns[0].nodes[1].state, AgentRun::Cached);
        assert_eq!(columns[1].nodes[1].state, AgentRun::Failed);
        // 止まったワークフローでは、動いているままのエージェントも止まったとして出す（会話のカードと同じ）。
        let stopped = columns_of(&view, RunState::Stopped);
        assert_eq!(stopped[1].nodes[0].state, AgentRun::Stopped);
        assert_eq!(stopped[1].state, AgentRun::Failed);
    }

    fn columns_of(view: &WorkflowView, run: RunState) -> Vec<Column> {
        columns(view, run)
    }

    #[test]
    fn 箱が多い列は上限までにして_残りの数を持ち_失敗したものは隠さない() {
        let mut agents: Vec<(&str, Option<&str>, &'static str)> = (0..MAX_NODES + 3)
            .map(|_| ("a", Some("Many"), "done"))
            .collect();
        agents.push(("broken", Some("Many"), "failed"));
        let columns = columns(&view("completed", None, agents), RunState::Completed);
        assert_eq!(columns[0].nodes.len(), MAX_NODES);
        assert_eq!(columns[0].hidden(), 4);
        assert_eq!(columns[0].total, MAX_NODES + 4);
        // 最後に出てきた失敗も残り、並びは出てきた順（いちばん後ろ）。
        assert_eq!(columns[0].nodes.last().unwrap().label, "broken");
        assert_eq!(columns[0].state, AgentRun::Failed);
    }
}
