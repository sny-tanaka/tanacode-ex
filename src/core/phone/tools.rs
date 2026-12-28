//! スマホの会話とエージェントの画面にある、ツールの操作: MCP サーバーの一覧、プロバイダーのツールの入り切り、言語サーバーの
//! おすすめと、プラグインのコマンドの確認。
//!
//! - 返事を待つ依頼（`remote_app::TalkRequest`）です。Mac の画面と同じ処理を通ります。
//! - MCP サーバーの接続先（コマンドと URL）とエラーの原文は、キーを含みうるため送りません。キーの入力とログインは Mac だけで行います。

use crate::{
    core::{Core, localized_text},
    mcp, permission,
    remote_app::{OfferReply, ServerAct},
};
use serde_json::{Value, json};

fn done() -> Value {
    json!({ "state": "done" })
}

impl Core {
    pub(super) fn answer_offer_from_phone(
        &mut self,
        index: usize,
        id: &str,
        reply: OfferReply,
    ) -> Value {
        let offer = (self.agents[index].lsp_recommendation.offer.as_ref())
            .map(|(offer, _)| offer.clone())
            .filter(|offer| offer.id == id);
        let Some(offer) = offer else {
            return json!({ "state": "gone" });
        };
        let key = self.agents[index].key.clone();
        if self.agents[index].lsp_recommendation.installing || self.plugin_busy_for(&key) {
            return done();
        }
        use super::super::RecommendAction as Action;
        let action = match reply {
            OfferReply::Install => Action::Install,
            OfferReply::NotNow => Action::NotNow,
            OfferReply::Never => Action::Never,
            OfferReply::DisableAll => Action::DisableAll,
        };
        match self.answer_lsp_recommendation(index, offer, action) {
            Ok(()) => done(),
            Err(_) => self.unsaved(),
        }
    }

    pub(super) fn answer_command_from_phone(
        &mut self,
        index: usize,
        id: &str,
        plugin: &str,
        run: bool,
    ) -> Value {
        let position = self.agents[index]
            .plugin_commands
            .iter()
            .position(|pending| pending.shown.sha256 == id && pending.action.plugin == plugin);
        let Some(position) = position else {
            return json!({ "state": "gone" });
        };
        self.answer_plugin_command(index, position, run);
        done()
    }

    /// プロバイダーのツールの入り切りと、MCP サーバーの一覧。
    pub(super) fn tools_for_phone(&self, index: usize) -> Value {
        let l = &self.l;
        let agent = &self.agents[index];
        let builtins = [
            (
                "web_search",
                "agent_builtin_web_search",
                agent.builtins.web_search,
            ),
            (
                "image_generation",
                "agent_builtin_image_generation",
                agent.builtins.image_generation,
            ),
        ]
        .map(|(id, label, on)| json!({ "id": id, "label": l.t(label), "on": on }));
        let mut servers = Vec::new();
        let mut empty = l.t("mcp_no_workspace");
        let mut warnings = Vec::new();
        if let Some(root) = &agent.workspace {
            let config = mcp::load(root);
            warnings.extend(config.warnings.iter().map(|text| localized_text(l, text)));
            empty = l.t("mcp_empty");
            servers.extend(
                agent
                    .mcp
                    .status(&config)
                    .iter()
                    .map(|server| self.server_for_phone(server)),
            );
        }
        json!({
            "state": "ready",
            "builtins": builtins,
            "servers": servers,
            "empty": empty,
            "warnings": warnings,
        })
    }

    fn server_for_phone(&self, server: &mcp::ServerStatus) -> Value {
        use mcp::ServerState as State;
        let l = &self.l;
        let (tone, state) = match &server.state {
            State::Connected(tools) => (
                "ok",
                l.t("mcp_connected")
                    .replace("{n}", &tools.len().to_string()),
            ),
            State::Waiting => ("", l.t("mcp_waiting")),
            State::Denied => ("", l.t("mcp_denied")),
            State::Failed(_) | State::AuthFailed(_) => ("danger", l.t("mcp_failed")),
            State::Invalid(_) => ("danger", l.t("mcp_invalid")),
            State::NeedsLogin {
                signing_in: true, ..
            } => ("warn", l.t("mcp_signing_in")),
            State::NeedsLogin { .. } => ("warn", l.t("mcp_needs_login")),
        };
        // 直すのに Mac の画面が必要な物（エラーの原文・キー・ログイン）。
        let on_mac = matches!(
            server.state,
            State::Failed(_) | State::AuthFailed(_) | State::Invalid(_) | State::NeedsLogin { .. }
        );
        let act = match &server.state {
            State::Connected(_) => Some("stop"),
            State::Denied | State::Failed(_) | State::AuthFailed(_) => Some("retry"),
            _ => None,
        };
        let tools: Vec<Value> = match &server.state {
            State::Connected(tools) => tools
                .iter()
                .map(|tool| {
                    let id = permission::mcp_tool_id(&server.name, &tool.name);
                    let marks: Vec<String> = [
                        (tool.read_only, "mcp_read_only"),
                        (tool.destructive, "mcp_destructive"),
                    ]
                    .into_iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, key)| l.t(key))
                    .collect();
                    json!({
                        "name": tool.name,
                        "note": marks.join(&l.t("list_separator")),
                        "offered": !self.settings.mcp_tools_off.contains(&id),
                        "allowed": self.settings.always_allow.contains(&id),
                    })
                })
                .collect(),
            _ => Vec::new(),
        };
        json!({
            "name": server.name,
            "transport": server.transport,
            "tone": tone,
            "state": state,
            "on_mac": on_mac,
            "act": act,
            "tools": tools,
        })
    }

    pub(super) fn set_builtin_from_phone(&mut self, index: usize, id: &str, on: bool) -> Value {
        let mut builtins = self.agents[index].builtins;
        match id {
            "web_search" => builtins.web_search = on,
            "image_generation" => builtins.image_generation = on,
            _ => return json!({ "state": "gone" }),
        }
        match self.change_agent_or_tell(index, |agent| agent.builtins = builtins) {
            Ok(()) => done(),
            Err(_) => self.unsaved(),
        }
    }

    /// MCP サーバーを止める・つなぎ直す、そのツールを AI に提供する・常に許可する。
    pub(super) fn server_act_from_phone(
        &mut self,
        index: usize,
        name: &str,
        act: &ServerAct,
    ) -> Value {
        let gone = json!({ "state": "gone" });
        let hub = self.agents[index].mcp.clone();
        let Some(root) = &self.agents[index].workspace else {
            return gone;
        };
        let list = hub.status(&mcp::load(root));
        let Some(server) = list.iter().find(|server| server.name == name) else {
            return gone;
        };
        match act {
            ServerAct::Stop => hub.stop(name),
            ServerAct::Retry => hub.retry(name),
            ServerAct::Offer { tool, on } | ServerAct::Allow { tool, on } => {
                // 今つながっているサーバーのツールだけを受ける。
                let mcp::ServerState::Connected(tools) = &server.state else {
                    return gone;
                };
                if !tools.iter().any(|known| known.name == *tool) {
                    return gone;
                }
                let id = permission::mcp_tool_id(name, tool);
                let saved = if matches!(act, ServerAct::Offer { .. }) {
                    self.set_mcp_tool_offered(&id, *on)
                } else {
                    self.set_always_allow(&id, *on)
                };
                if saved.is_err() {
                    return self.unsaved();
                }
            }
        }
        done()
    }
}
