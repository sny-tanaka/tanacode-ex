//! スマホからのエージェントの操作（編集・アーカイブと復元・チャンネルマスターの交代・エージェント定義としての保存）。
//!
//! - 返事を待つ頼み（`remote_app::AgentRequest`）です。できるかどうかの判定は Mac の操作と同じ物を使い、押せない理由も同じ文で返します。
//! - 編集の欄と検証は、エージェント定義の編集（`definitions`）と同じ物を使います。
//! - アーカイブとマスターの交代では、Mac にも「元に戻す」付きのお知らせを出します。

use crate::{
    channel::Member,
    core::{ArchiveCause, ArchiveKind, Core, Shown, template_base_name},
    remote_app::{AgentDeed, AgentRequest},
};
use serde_json::{Value, json};

impl Core {
    pub(super) fn answer_agent_request(&mut self, request: &AgentRequest, shown: &mut Shown) {
        let value = match self.live_agent(&request.agent) {
            None => json!({ "state": "gone" }),
            Some(index) => match request.deed {
                AgentDeed::Info => self.agent_info(index, shown),
                AgentDeed::Archive => self.archive_from_phone(index, shown),
                AgentDeed::Master => self.make_master_from_phone(index),
                AgentDeed::SaveDefinition => match self.save_as_template(index) {
                    Ok(()) => json!({ "state": "done" }),
                    Err(_) => json!({
                        "state": "refused",
                        "reason": self.l.t("remote_app_def_save_failed"),
                    }),
                },
            },
        };
        request.answer.send(value);
    }

    /// エージェントの画面に出す中身と、今できない操作の理由。
    fn agent_info(&mut self, index: usize, shown: &Shown) -> Value {
        let talk = self.talk_info(index, shown.now);
        let agent = &self.agents[index];
        let master = self.mastered_channel(index).is_some();
        let channel = self.channel_index(&agent.channel);
        let swap = channel.and_then(|channel| self.master_swap_check(channel, index));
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
                Err(block) => self.l.t(block.note_key()),
            }),
            "archive": self.archive_block(index).unwrap_or_default(),
            "talk": talk,
            "definition": definition,
            "overwrites": self.templates.iter().any(|template| template.name == definition),
        })
    }

    /// 接続の名前とモデル（消えた接続・決めていないときは、既定の接続）。
    pub(super) fn uses_label(&self, connection: Option<&str>, model: Option<&str>) -> String {
        match connection.and_then(|id| self.connection_profile(id)) {
            Some(profile) => [profile.name.as_str(), model.unwrap_or_default()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            None => self.l.t("template_default_connection"),
        }
    }

    /// アーカイブできない理由（`archive_agent` が断るときと同じ文）。
    fn archive_block(&self, index: usize) -> Option<String> {
        if self.agents[index].busy {
            Some(self.l.t("archive_busy"))
        } else {
            let key = &self.agents[index].key;
            self.channels
                .iter()
                .any(|channel| &channel.master == key)
                .then(|| self.l.t("archive_master"))
        }
    }

    fn archive_from_phone(&mut self, index: usize, shown: &mut Shown) -> Value {
        if let Some(reason) = self.archive_block(index) {
            return json!({ "state": "refused", "reason": reason });
        }
        self.archive_with_undo(index, ArchiveCause::Archive, shown);
        json!({ "state": "done" })
    }

    fn make_master_from_phone(&mut self, index: usize) -> Value {
        let channel = self.channel_index(&self.agents[index].channel);
        match channel.and_then(|channel| Some((channel, self.master_swap_check(channel, index)?))) {
            None => json!({ "state": "gone" }),
            Some((_, Err(block))) => {
                json!({ "state": "refused", "reason": self.l.t(block.note_key()) })
            }
            Some((channel, Ok(()))) => {
                self.make_master_with_undo(channel, index);
                json!({ "state": "done" })
            }
        }
    }

    /// チャンネルのアーカイブしたエージェント（新しくアーカイブした順）と、その顔。
    pub(crate) fn archived_members(&self, channel: usize) -> Value {
        let kind = ArchiveKind::Agents(self.channels[channel].id.clone());
        let Ok(archived) = self.read_archived(&kind) else {
            return self.archive_unread();
        };
        let mut faces = serde_json::Map::new();
        let agents: Vec<Value> = archived
            .agents
            .iter()
            .map(|(key, name)| {
                let (avatar, fallback) = self.avatar_of(&Member::Agent(key.clone()));
                faces.entry(avatar.id()).or_insert_with(|| {
                    json!(crate::face_image::avatar_url(
                        &avatar,
                        fallback,
                        self.avatars_dir.as_deref()
                    ))
                });
                json!({
                    "key": key,
                    "name": name,
                    "face": avatar.id(),
                    // 専用の worktree が残っているか・削除しているところか・削除できなかったわけ。
                    "worktree": archived.worktrees.contains(key),
                    "cleaning": self.cleaning_worktrees.contains(key),
                    "failed": self.cleanup_failures.get(key),
                })
            })
            .collect();
        json!({ "state": "ready", "agents": agents, "faces": faces })
    }

    /// アーカイブの一覧を読めなかった返事。無くなった（`gone`）や 0 件とは区別します。
    fn archive_unread(&self) -> Value {
        json!({ "state": "refused", "reason": self.l.t("archive_read_failed") })
    }

    /// アーカイブしたエージェントの worktree の削除を始めます（終わったかは、一覧を読み直して見る）。
    pub(crate) fn clean_member_worktree(&mut self, channel: usize, key: &str) -> Value {
        let id = self.channels[channel].id.clone();
        let Ok(archived) = self.read_archived(&ArchiveKind::Agents(id)) else {
            return self.archive_unread();
        };
        if !archived.worktrees.contains(key) {
            return json!({ "state": "gone" });
        }
        if self.preparing_worktrees.contains(key) {
            let reason = self.l.t("worktree_cleanup_preparing");
            return json!({ "state": "refused", "reason": reason });
        }
        self.cleanup_failures.remove(key);
        self.cleanup_worktree(key, None);
        json!({ "state": "done" })
    }

    /// アーカイブしたエージェントを、属していたチャンネルに戻します。
    pub(crate) fn restore_member(&mut self, channel: usize, key: &str) -> Value {
        let id = self.channels[channel].id.clone();
        let Ok(archived) = self.read_archived(&ArchiveKind::Agents(id)) else {
            return self.archive_unread();
        };
        if !archived.agents.iter().any(|(archived, _)| archived == key) {
            return json!({ "state": "gone" });
        }
        let refused = |reason: String| json!({ "state": "refused", "reason": reason });
        if self.cleaning_worktrees.contains(key) {
            return refused(self.cleaning_restore_text(key));
        }
        if self.delete_in_progress(crate::archive_retention::Kind::Agent, key) {
            return refused(self.l.t("archive_restore_deleting"));
        }
        if self.restore_agent(key) {
            json!({ "state": "done" })
        } else {
            refused(self.l.t("remote_app_error_failed"))
        }
    }
}
