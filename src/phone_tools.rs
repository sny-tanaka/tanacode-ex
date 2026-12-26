//! スマホの会話とエージェントの画面にある、ツールの操作: MCP サーバーの一覧、プロバイダーのツールの入り切り、言語サーバーの
//! おすすめと、プラグインのコマンドの確認。
//!
//! - 返事を待つ依頼（`remote_app::TalkRequest`）です。Mac の画面と同じ処理を通ります。
//! - MCP サーバーの接続先（コマンドと URL）とエラーの原文は、キーを含みうるため送りません。キーの入力とログインは Mac だけで行います。
//! - スマホが取り込んだ画像と、進んでいる会話の取り込みも、ここの `PhoneTools` に覚えます。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{OfferReply, ServerAct};
use serde_json::{Value, json};

/// スマホの画面のために覚えておく物。
#[derive(Default)]
pub(super) struct PhoneTools {
    /// スマホから取り込んだ、エージェント定義の画像（アイコンの ID）。保存のときに受け取ってよい物。
    pub(super) pictures: HashSet<String>,
    /// スマホで開いている、会話の取り込み。
    pub(super) import: Option<phone_import::PhoneImport>,
    /// アーカイブしたエージェントの worktree を削除できなかったわけ（鍵ごと）。
    pub(super) cleanup_failures: HashMap<String, String>,
}

fn done() -> Value {
    json!({ "state": "done" })
}

impl TanacodeApp {
    /// 会話の頭に足す物（入力欄の上のカード）。
    pub(super) fn phone_tools_head(&self, index: usize) -> Value {
        let agent = &self.core.agents[index];
        let view = self.agent_view(index);
        let busy = self.plugin_busy_for(&agent.key);
        let offer = view.lsp_recommendation.offer.as_ref().map(|(offer, path)| {
            let file = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            json!({
                "id": offer.id,
                "text": self
                    .core.l
                    .t("lsp_recommend_body")
                    .replace("{plugin}", &offer.id)
                    .replace("{file}", &file)
                    .replace("{command}", &offer.commands.join(", ")),
                "note": offer.description,
                "busy": view.lsp_recommendation.installing || busy,
            })
        });
        let commands: Vec<Value> = view
            .plugin_commands
            .iter()
            .map(|pending| {
                let place = self
                    .core
                    .l
                    .t("plugin_command_place")
                    .replace("{agent}", &format!("@{}", agent.name))
                    .replace("{folder}", &pending.target.workspace.display().to_string());
                let lines: Vec<String> = pending
                    .shown
                    .details
                    .iter()
                    .map(|(key, value)| {
                        let heading = match key.as_str() {
                            "command" => self.core.l.t("plugin_command_field_command"),
                            "plugin" => self.core.l.t("plugin_command_field_plugin"),
                            _ => key.clone(),
                        };
                        format!("{heading}: {value}")
                    })
                    .collect();
                json!({
                    // 見せた中身の印。違う中身の確認には効かない。
                    "id": pending.shown.sha256,
                    "plugin": pending.action.plugin,
                    "text": self
                        .core.l
                        .t("plugin_command_confirm")
                        .replace("{plugin}", &pending.action.plugin),
                    "place": place,
                    "lines": lines,
                    "busy": busy,
                })
            })
            .collect();
        json!({ "lsp_offer": offer, "plugin_commands": commands })
    }

    pub(super) fn answer_offer_from_phone(
        &mut self,
        index: usize,
        id: &str,
        reply: OfferReply,
    ) -> Value {
        let offer = (self.agent_view(index).lsp_recommendation.offer.as_ref())
            .map(|(offer, _)| offer.clone())
            .filter(|offer| offer.id == id);
        let Some(offer) = offer else {
            return json!({ "state": "gone" });
        };
        let key = self.core.agents[index].key.clone();
        if self.agent_view(index).lsp_recommendation.installing || self.plugin_busy_for(&key) {
            return done();
        }
        use conversation::RecommendAction as Action;
        let action = match reply {
            OfferReply::Install => Action::Install,
            OfferReply::NotNow => Action::NotNow,
            OfferReply::Never => Action::Never,
            OfferReply::DisableAll => Action::DisableAll,
        };
        self.answer_lsp_recommendation(index, offer, action);
        done()
    }

    pub(super) fn answer_command_from_phone(
        &mut self,
        index: usize,
        id: &str,
        plugin: &str,
        run: bool,
    ) -> Value {
        let position = self
            .agent_view(index)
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
        let l = &self.core.l;
        let agent = &self.core.agents[index];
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
        let l = &self.core.l;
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
                        "offered": !self.core.settings.mcp_tools_off.contains(&id),
                        "allowed": self.core.settings.always_allow.contains(&id),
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
        let agent = &mut self.core.agents[index];
        match id {
            "web_search" => agent.builtins.web_search = on,
            "image_generation" => agent.builtins.image_generation = on,
            _ => return json!({ "state": "gone" }),
        }
        self.save_agent(index);
        done()
    }

    /// MCP サーバーを止める・つなぎ直す、そのツールを AI に提供する・常に許可する。
    pub(super) fn server_act_from_phone(
        &mut self,
        index: usize,
        name: &str,
        act: &ServerAct,
    ) -> Value {
        let gone = json!({ "state": "gone" });
        let hub = self.core.agents[index].mcp.clone();
        let Some(root) = &self.core.agents[index].workspace else {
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
                if matches!(act, ServerAct::Offer { .. }) {
                    self.set_mcp_tool_offered(&id, *on);
                } else {
                    self.set_always_allow(&id, *on);
                }
            }
        }
        done()
    }
}
