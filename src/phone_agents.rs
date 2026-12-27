//! スマホからのエージェントの操作（編集・アーカイブと復元・チャンネルマスターの交代・エージェント定義としての保存）。
//!
//! - 返事を待つ頼み（`remote_app::AgentRequest`）です。できるかどうかの判定は Mac の操作と同じ物を使い、押せない理由も同じ文で返します。
//! - 編集の欄と検証は、エージェント定義の編集（`phone_definitions`）と同じ物を使います。
//! - アーカイブとマスターの交代では、Mac にも「元に戻す」付きのお知らせを出します。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{AgentDeed, AgentRequest};
use serde_json::{Value, json};

impl TanacodeApp {
    pub(super) fn answer_agent_request(&mut self, request: &AgentRequest, now: f64) {
        let value = match self.live_agent(&request.agent) {
            None => json!({ "state": "gone" }),
            Some(index) => match request.deed {
                AgentDeed::Info => self.agent_info(index, now),
                AgentDeed::Archive => self.archive_from_phone(index),
                AgentDeed::Master => self.make_master_from_phone(index),
                AgentDeed::SaveDefinition => {
                    self.save_as_template(index);
                    json!({ "state": "done" })
                }
            },
        };
        request.answer.send(value);
    }

    /// アーカイブしていないエージェント。
    pub(super) fn live_agent(&self, key: &str) -> Option<usize> {
        self.core
            .agent_index(key)
            .filter(|&index| !self.core.agents[index].archived)
    }

    /// エージェントの画面に出す中身と、今できない操作の理由。
    fn agent_info(&mut self, index: usize, now: f64) -> Value {
        let talk = self.talk_info(index, now);
        let agent = &self.core.agents[index];
        let master = self.core.mastered_channel(index).is_some();
        let channel = self.core.channel_index(&agent.channel);
        let swap = channel.and_then(|channel| self.core.master_swap_check(channel, index));
        let definition = template_base_name(&agent.name);
        json!({
            "state": "ready",
            "uses": self.uses_label(
                agent.connection.as_ref().map(|(id, _)| id.as_str()),
                agent.connection.as_ref().map(|(_, model)| model.as_str()),
            ),
            "master": master,
            // 交代の操作を出さないときは null、出すが今は押せないときは理由の文、押せるなら空。
            "swap": swap.map(|check| match check {
                Ok(()) => String::new(),
                Err(block) => self.core.l.t(block.note_key()),
            }),
            "archive": self.archive_block(index).unwrap_or_default(),
            "talk": talk,
            "definition": definition,
            "overwrites": self.core.templates.iter().any(|template| template.name == definition),
        })
    }

    /// 接続の名前とモデル（消えた接続・決めていないときは、既定の接続）。
    pub(super) fn uses_label(&self, connection: Option<&str>, model: Option<&str>) -> String {
        match connection.and_then(|id| self.core.connection_profile(id)) {
            Some(profile) => [profile.name.as_str(), model.unwrap_or_default()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            None => self.core.l.t("template_default_connection"),
        }
    }

    /// アーカイブできない理由（`archive_agent` が断るときと同じ文）。
    fn archive_block(&self, index: usize) -> Option<String> {
        if self.core.agents[index].busy {
            Some(self.core.l.t("archive_busy"))
        } else {
            let key = &self.core.agents[index].key;
            self.core
                .channels
                .iter()
                .any(|channel| &channel.master == key)
                .then(|| self.core.l.t("archive_master"))
        }
    }

    fn archive_from_phone(&mut self, index: usize) -> Value {
        if let Some(reason) = self.archive_block(index) {
            return json!({ "state": "refused", "reason": reason });
        }
        self.archive_agent_with_undo(index, ArchiveCause::Archive);
        json!({ "state": "done" })
    }

    fn make_master_from_phone(&mut self, index: usize) -> Value {
        let channel = self.core.channel_index(&self.core.agents[index].channel);
        match channel
            .and_then(|channel| Some((channel, self.core.master_swap_check(channel, index)?)))
        {
            None => json!({ "state": "gone" }),
            Some((_, Err(block))) => {
                json!({ "state": "refused", "reason": self.core.l.t(block.note_key()) })
            }
            Some((channel, Ok(()))) => {
                self.make_master_with_undo(channel, index);
                json!({ "state": "done" })
            }
        }
    }

    /// チャンネルのアーカイブしたエージェント（新しくアーカイブした順）と、その顔。
    pub(super) fn archived_members(&self, channel: usize) -> Value {
        let archived = self.archived(&ArchiveKind::Agents(self.core.channels[channel].id.clone()));
        let mut faces = serde_json::Map::new();
        let agents: Vec<Value> = archived
            .agents
            .iter()
            .map(|(key, name)| {
                let (avatar, fallback) = self.core.avatar_of(&Member::Agent(key.clone()));
                faces.entry(avatar.id()).or_insert_with(|| {
                    json!(crate::face_image::avatar_url(
                        &avatar,
                        fallback,
                        self.core.avatars_dir.as_deref()
                    ))
                });
                json!({
                    "key": key,
                    "name": name,
                    "face": avatar.id(),
                    // 専用の worktree が残っているか・削除しているところか・削除できなかったわけ。
                    "worktree": archived.worktrees.contains(key),
                    "cleaning": self.core.cleaning_worktrees.contains(key),
                    "failed": self.core.cleanup_failures.get(key),
                })
            })
            .collect();
        json!({ "state": "ready", "agents": agents, "faces": faces })
    }

    /// アーカイブしたエージェントの worktree の削除を始めます（終わったかは、一覧を読み直して見る）。
    pub(super) fn clean_member_worktree(&mut self, channel: usize, key: &str) -> Value {
        let id = self.core.channels[channel].id.clone();
        if !self
            .archived(&ArchiveKind::Agents(id))
            .worktrees
            .contains(key)
        {
            return json!({ "state": "gone" });
        }
        if self.core.preparing_worktrees.contains(key) {
            let reason = self.core.l.t("worktree_cleanup_preparing");
            return json!({ "state": "refused", "reason": reason });
        }
        self.core.cleanup_failures.remove(key);
        self.cleanup_worktree(key);
        json!({ "state": "done" })
    }

    /// アーカイブしたエージェントを、属していたチャンネルに戻します。
    pub(super) fn restore_member(&mut self, channel: usize, key: &str) -> Value {
        let id = self.core.channels[channel].id.clone();
        let listed = self
            .archived(&ArchiveKind::Agents(id))
            .agents
            .iter()
            .any(|(archived, _)| archived == key);
        if !listed {
            return json!({ "state": "gone" });
        }
        let refused = |reason: String| json!({ "state": "refused", "reason": reason });
        if self.core.cleaning_worktrees.contains(key) {
            return refused(self.core.cleaning_restore_text(key));
        }
        if self
            .core
            .delete_in_progress(crate::archive_retention::Kind::Agent, key)
        {
            return refused(self.core.l.t("archive_restore_deleting"));
        }
        if self.restore_agent(key) {
            json!({ "state": "done" })
        } else {
            refused(self.core.l.t("remote_app_error_failed"))
        }
    }
}
