//! ワークフローの図の中身。段を列に、エージェントを箱にまとめます。描くのは `workflow_graph` です。

use super::WorkflowView;
use crate::workflow::{AgentRun, Progress, RunState};

/// 1 列に出す箱の数の上限。超えた分は列の下に「ほか N 件」と数だけ出す（多いと図が縦に長くなりすぎるため）。
pub(crate) const MAX_NODES: usize = 12;

/// 図の箱 1 つ（エージェント）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Node {
    pub label: String,
    pub state: AgentRun,
}

/// 図の列 1 つ（段）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Column {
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
    pub(crate) fn hidden(&self) -> usize {
        self.total - self.nodes.len()
    }
}

/// ワークフローの進み具合から、図の列を作ります。`run` はワークフローの状態（`conversation::flow_state`）。
pub(crate) fn columns(view: &WorkflowView, run: RunState) -> Vec<Column> {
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

/// 段階ごとのエージェント（出てきた順）。段階の無いものは None にまとめる。
pub(crate) fn workflow_groups(progress: &Progress) -> Vec<(Option<&str>, Vec<usize>)> {
    let mut groups: Vec<(Option<&str>, Vec<usize>)> = Vec::new();
    for (index, agent) in progress.agents.iter().enumerate() {
        let phase = agent.phase.as_deref();
        match groups.iter_mut().find(|(name, _)| *name == phase) {
            Some((_, indexes)) => indexes.push(index),
            None => groups.push((phase, vec![index])),
        }
    }
    groups
}
