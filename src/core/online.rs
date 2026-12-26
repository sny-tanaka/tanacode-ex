//! エージェントの接続とモデルの変更と、CLI と MCP のサーバーを依頼の前に起こすこと・閉じること。

use super::{Core, Failure, Shown, later_failure};
use crate::{
    provider,
    runtime::{self, UiEvent},
    store,
};

impl Core {
    /// エージェントの接続が、CLI を立ち上げたままにできる（オンライン・オフラインのある）接続か。
    pub(crate) fn supports_live(&self, index: usize) -> bool {
        self.agent_connection(index)
            .is_some_and(|(profile, _)| provider::supports_live(profile.kind))
    }

    /// MCP のサーバーをつないでおいてよい（オンラインの）エージェントか。エージェントの状態で見ます（手でも自動でも、
    /// オフラインにされていないこと）。CLI のプロセスが起きているかでは見ない（起動し直した直後や新しい
    /// エージェントでも、開けば `/` の候補に prompts が出る）。
    pub(crate) fn mcp_online(&self, index: usize) -> bool {
        !self.agents[index].went_offline
    }

    /// エージェントの接続とモデルを決めます（`None` なら既定に戻す）。接続が替わったら、
    /// 接続の側で続いている会話（Claude Code の会話の ID など）は続けられないので捨てます。
    pub(crate) fn set_agent_connection(
        &mut self,
        index: usize,
        connection: Option<(String, String)>,
    ) -> Result<(), Failure> {
        let mut written = Ok(());
        let id = |core: &Self| core.agent_connection(index).map(|(profile, _)| profile.id);
        let before = id(self);
        let changed = self.agents[index].connection != connection;
        self.agents[index].connection = connection;
        if id(self) != before {
            self.agents[index].provider_session = None;
            // 前の接続の CLI も閉じる（次の依頼は新しい接続で起こす）。
            provider::close_live(
                &self.agents[index].live,
                provider::CloseCause::ConnectionChanged,
            );
            // 前の接続（別のアカウント・設定フォルダ）の Remote Control のセッションには付け直せない。
            written = self.try_forget_remote_session(index);
            // 探して読んだ MCP のツールは、前の接続のモデルが知っている物なので、覚えを消す。
            self.agents[index].mcp.forget_loaded();
        }
        // 前のモデルの大きさは当てはまらない。次の依頼で決め直す。
        if changed {
            self.agents[index].context_window = None;
            // 前の接続のキャッシュの数も当てはまらない。
            self.agents[index].cache_usage = None;
        }
        later_failure(written, self.try_store_agent(index).map(|_| ()))
    }

    /// 人が手でエージェントをオンラインにします。依頼を待たずに CLI を起こし、続いている会話があれば `--resume` で
    /// 続きに付けます（依頼のときと同じ中身で起こすので、次の依頼でそのまま使い回せる）。作業中・もう起きている・
    /// 立ち上げたままにできない接続では何もしません。始められないときは、理由の文言のキーを返します。
    pub(crate) fn go_online(&mut self, index: usize, shown: &Shown) -> Result<(), &'static str> {
        let agent = &self.agents[index];
        if agent.busy || agent.archived || agent.live.is_open() || !self.supports_live(index) {
            return Ok(());
        }
        let (workspace, connection, model) = self.launch_connection(index)?;
        // 起こしている途中の印は、押したときにここで付ける（すぐあとの依頼やメンションが、起き終わるのを待つように）。
        // もう起こしている途中なら、2 度目に押しても何もしない。
        let Some(ticket) = self.agents[index].live.begin_warming() else {
            return Ok(());
        };
        let own_worktree = self.own_worktree(index);
        let (env, model) = self.launch_env(
            index,
            workspace,
            (&connection, model),
            own_worktree,
            "",
            shown,
        );
        let agent = &mut self.agents[index];
        agent.last_active = store::now_secs();
        // 手でオンラインにしたら、開いたときの MCP のつなぎも、また動く。
        agent.went_offline = false;
        let history_len = agent.history.len();
        let provider_session = agent.provider_session.clone();
        let tx = agent.tx.clone();
        self.rt.spawn(async move {
            let result = runtime::warm_up(
                env,
                connection,
                model,
                history_len,
                provider_session,
                ticket,
            )
            .await;
            if let Err(error) = result {
                let _ = tx.send(UiEvent::WarmUpFailed(format!("{error:#}")));
            }
            // 起きたら（起こせなかったら）一覧の印を描き直す。
            crate::wake::wake();
        });
        Ok(())
    }

    /// 人が手でエージェントをオフラインにします（CLI を閉じる）。次のメンションや依頼で起こして続きから答えます。
    pub(crate) fn go_offline(&mut self, index: usize) {
        provider::close_live(&self.agents[index].live, provider::CloseCause::Manual);
        // MCP のサーバーも止める（CLI と同じく、次の依頼でまたつなぐ）。
        self.agents[index].stop_mcp();
    }

    /// 開いたエージェントの MCP のサーバーを、依頼を待たずにつなぎます（Claude Code と同じく、開いたら最初からつなぐ。
    /// 入力欄の `/` の候補に prompts が出る）。作業フォルダ・接続が決まっていない・作業中・アーカイブ済み・この作業フォルダで
    /// もうつないだ物には何もしません。起動の確認は、依頼の前のつなぎと同じく出します（`runtime::connect_mcp`）。
    pub(crate) fn connect_mcp_on_open(&mut self, index: usize, shown: &Shown) {
        let agent = &self.agents[index];
        if agent.busy || agent.archived || agent.workspace.is_none() {
            return;
        }
        if agent.mcp_opened.is_some() && agent.mcp_opened == agent.workspace {
            return;
        }
        // オフラインのまま画面に出しているときは、つながない（CLI と同じ扱い。オンラインに戻ったら、つなぐ）。
        if !self.mcp_online(index) {
            return;
        }
        self.start_mcp_connect(index, shown);
    }

    /// MCP のサーバーを、依頼を待たずに裏でつなぎます。終わったら `UiEvent::McpConnected` を送ります（つながるのを
    /// 待っていた `/mcp__…` を送り直す）。つなぎ始めたら `true`（作業フォルダか接続が決まっていなければ `false`）。
    pub(crate) fn start_mcp_connect(&mut self, index: usize, shown: &Shown) -> bool {
        let Ok((workspace, connection, model)) = self.launch_connection(index) else {
            return false;
        };
        self.agents[index].mcp_opened = Some(workspace.clone());
        let own_worktree = self.own_worktree(index);
        let (env, model) = self.launch_env(
            index,
            workspace,
            (&connection, model),
            own_worktree,
            "",
            shown,
        );
        let label = runtime::agent_label(connection.kind, &model);
        let tx = self.agents[index].tx.clone();
        self.agents[index].mcp_connecting = true;
        self.rt.spawn(async move {
            runtime::connect_mcp(env, label).await;
            let _ = tx.send(UiEvent::McpConnected);
            // つないだら、`/` の候補を描き直す。
            crate::wake::wake();
        });
        true
    }

    /// 接続を消します（キーチェーンのキーも消す）。その接続を選んでいたエージェントは既定に戻ります。既定の接続だったら、
    /// 残った最初の接続を既定にして真を返します。接続が無ければ `None`。設定の保存は呼ぶ側が行います。
    pub(crate) fn remove_connection(&mut self, id: &str) -> Option<(bool, Result<(), Failure>)> {
        let connections = &mut self.settings.connections;
        let position = connections.iter().position(|profile| profile.id == id)?;
        let profile = connections.remove(position);
        provider::server_settings_changed(Some(&profile), connections);
        if profile.kind.accepts_key() {
            let _ = provider::remove_key(id);
        }
        let was_default = self.settings.provider.as_deref() == Some(id);
        if was_default {
            let first = self.settings.connections.first();
            self.settings.provider = first.map(|profile| profile.id.clone());
            self.model.clear();
        }
        let mut written = Ok(());
        for index in 0..self.agents.len() {
            let chosen = self.agents[index].connection.as_ref();
            if chosen.is_some_and(|(connection, _)| connection == id) {
                written = later_failure(written, self.set_agent_connection(index, None));
            }
        }
        Some((was_default, written))
    }
}
