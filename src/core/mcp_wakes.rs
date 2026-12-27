//! MCP サーバーのログインとキーの入力を待っているエージェントを、済んだら起こす処理。

use super::{ChatItem, Core, Effect, Shown};
use crate::{judge::Task, runtime::Request, store::NoticeKind};

/// MCP サーバーのログインが済んで、エージェントを起こすときに渡す依頼の文（モデル向けの英語）。
pub(crate) fn mcp_wake_prompt(done: &[(String, crate::mcp_tools::WaitKind)]) -> String {
    use crate::mcp_tools::WaitKind;
    let lines: Vec<String> = done
        .iter()
        .map(|(server, kind)| {
            let what = match kind {
                WaitKind::Login => "signed in to",
                WaitKind::Secret => "entered the keys for",
            };
            format!(
                "The user {what} the MCP server \"{server}\"; it connects on this request and its tools are named mcp__{server}__<tool>."
            )
        })
        .collect();
    format!(
        "[tanacode-ex] {} You were waiting for this: continue the user's earlier request.",
        lines.join(" ")
    )
}

impl Core {
    /// どのエージェントの分も（表示していなくても）、MCP のログイン・キーの待ちを見ます。
    /// - 待ちが無くなったログインのカードは外す。
    /// - ログインを待っていて済んだら「済んだ」印を付け、やめた・つなぎ直したなら待つのをやめる。
    /// - 済んだ印があり、エージェントが動いていなければ（受け箱を止めてもいなければ）、続きを頼む依頼で起こす。
    ///   動いている間は印を残し、ターンが終わってから起こす。
    pub(crate) fn sync_mcp_waits(&mut self, shown: &Shown) {
        use crate::mcp_tools::WaitKind;
        for index in 0..self.agents.len() {
            // 毎回全員を見るので、変わる物があるときだけ書き換える。
            let agent = &self.agents[index];
            // アーカイブしたエージェントは起こさない（アーカイブのときにも消すが、ここでも見る）。
            if agent.archived {
                if agent.mcp_waits != crate::mcp_tools::McpWaits::default() {
                    self.agents[index].mcp_waits = crate::mcp_tools::McpWaits::default();
                }
                continue;
            }
            let hub = agent.mcp.clone();
            let waiting = |server: &String| hub.login_view(server).is_some();
            if !agent.login_cards.iter().all(waiting) {
                self.agents[index].login_cards.retain(waiting);
            }
            for (server, kind) in self.agents[index].mcp_waits.pending() {
                if kind != WaitKind::Login || hub.login_view(&server).is_some() {
                    continue;
                }
                let agent = &mut self.agents[index];
                if hub.take_signed_in(&server) {
                    agent.mcp_waits.done(&server, kind);
                } else {
                    agent.mcp_waits.forget(&server, kind);
                }
            }
            // 受け箱を止めているかは、済んだ印があるときだけ見る（毎回すべてのエージェントで調べない）。起こせなかった
            // あとは、変わり目（接続・モデル・作業フォルダ・用意の済み・依頼）があるまで試し直さない。
            if !self.agents[index].mcp_waits.has_done() {
                continue;
            }
            let fingerprint = self.wake_fingerprint(index);
            if !self.agents[index].mcp_waits.ready_to_wake(&fingerprint) {
                continue;
            }
            let held = self.agents[index].busy || self.inbox_held(index);
            let done = self.agents[index].mcp_waits.take_done(held);
            if !done.is_empty() {
                self.wake_after_mcp(index, done, shown);
            }
        }
    }

    /// エージェント `index` を起こせるかに効く物（使う接続とモデル・作業フォルダ・worktree の用意中か）の目印。
    /// 起こせなかったときと違えば、変わり目があったとみて試し直す（`McpWaits::ready_to_wake`）。
    pub(crate) fn wake_fingerprint(&self, index: usize) -> String {
        let agent = &self.agents[index];
        format!(
            "{:?}|{:?}|{}",
            self.agent_connection(index)
                .map(|(profile, model)| (profile.id, model)),
            agent.workspace,
            self.preparing_worktrees.contains(&agent.key)
        )
    }

    /// ログインかキーの入力が済んだ MCP サーバーを使って、エージェント `index` に続きをさせます（予約の起こし方と
    /// 同じく、知らせを会話に出して依頼を始める）。始められなければ（接続が無い・worktree を用意中など）、済んだ印を
    /// 戻して次の機会に起こし直します（知らせと失敗の知らせは、続けて失敗する間は初めの 1 回だけ出す）。
    pub(crate) fn wake_after_mcp(
        &mut self,
        index: usize,
        done: Vec<(String, crate::mcp_tools::WaitKind)>,
        shown: &Shown,
    ) {
        use crate::mcp_tools::WaitKind;
        let servers: Vec<&str> = done.iter().map(|(server, _)| server.as_str()).collect();
        let key = if done.iter().all(|(_, kind)| *kind == WaitKind::Secret) {
            "mcp_secret_wake"
        } else {
            "mcp_login_wake"
        };
        let text = self.l.t(key).replace("{server}", &servers.join(", "));
        let item = |text: String| ChatItem::Notice {
            text,
            kind: NoticeKind::Info,
        };
        let prompt = mcp_wake_prompt(&done);
        match self.start_run(
            index,
            item(text.clone()),
            Request::Prompt(prompt),
            "",
            Task::App,
            shown,
        ) {
            // 起こせた（`start_run` が印の止めを解く）。
            Ok(()) => {}
            Err(key) => {
                // 起こせなかった。印を戻し、次の変わり目（接続を選んだ・用意が済んだ・依頼が来たなど）に起こし直す。
                let fingerprint = self.wake_fingerprint(index);
                let first = self.agents[index].mcp_waits.restore(done, fingerprint);
                if first {
                    let agent = &mut self.agents[index];
                    agent.items.push(item(text));
                    agent.news += 1;
                    self.effects.push(Effect::Error(self.l.t(key)));
                    self.save_agent(index);
                }
            }
        }
    }
}
