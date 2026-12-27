//! スマホからの、チャンネルへのエージェントの追加。
//!
//! - 返事を待つ頼み（`remote_app::MemberRequest`）です。選べる物の一覧は、スマホが画面を開いたときに作ります。
//! - 追加は、Mac の「エージェントを追加」のダイアログと同じ `add_choice` を通ります（名前の重なり・worktree・保存の決まりも同じ）。
//! - アーカイブしたエージェントの一覧と復元は `phone_agents` にあります。
//! - 追加したエージェントは、いつもの一覧の伝文でスマホに届きます。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{MemberDeed, MemberRequest, MemberSource};
use serde_json::{Value, json};

/// 定義のファイルの説明を出す長さ（字）。
const DESCRIPTION_CHARS: usize = 200;

impl TanacodeApp {
    pub(super) fn answer_member_request(&mut self, request: &MemberRequest) {
        let value = match (self.core.phone_channel(&request.channel), &request.deed) {
            (None, _) => json!({ "state": "gone" }),
            (Some(channel), MemberDeed::Choices) => self.member_choices(channel),
            (Some(channel), MemberDeed::Add(source)) => self.add_member_from_phone(channel, source),
            (Some(channel), MemberDeed::Archived) => self.archived_members(channel),
            (Some(channel), MemberDeed::Restore { agent }) => self.restore_member(channel, agent),
            (Some(channel), MemberDeed::CleanWorktree { agent }) => {
                self.clean_member_worktree(channel, agent)
            }
        };
        request.answer.send(value);
    }

    /// チャンネルの作業フォルダにある定義のファイル（`.claude/agents` など）。
    fn channel_personas(&self, channel: usize) -> Vec<Persona> {
        self.core
            .channel_workspace(&self.core.channels[channel])
            .map(|workspace| persona::load(&workspace))
            .unwrap_or_default()
    }

    /// 選べる物（エージェント定義と、作業フォルダの定義のファイル）と、作業フォルダが決まっているか。
    fn member_choices(&self, channel: usize) -> Value {
        let mut value = self.definition_list();
        value["state"] = json!("ready");
        value["folder"] = json!(
            self.core
                .channel_workspace(&self.core.channels[channel])
                .is_some()
        );
        value["personas"] = self
            .channel_personas(channel)
            .iter()
            .map(|persona| {
                json!({
                    "name": persona.name,
                    "note": truncate_chars(&persona.description, DESCRIPTION_CHARS),
                })
            })
            .collect();
        value
    }

    fn add_member_from_phone(&mut self, channel: usize, source: &MemberSource) -> Value {
        let refused = |reason: String| json!({ "state": "refused", "reason": reason });
        if self
            .core
            .channel_workspace(&self.core.channels[channel])
            .is_none()
        {
            return refused(self.core.l.t("remote_app_member_no_folder"));
        }
        let mut personas = Vec::new();
        let choice = match source {
            MemberSource::Definition(id) => self
                .core
                .template(id)
                .map(|template| InviteChoice::Template(template.id.clone())),
            MemberSource::Persona(name) => {
                personas = self.channel_personas(channel);
                personas
                    .iter()
                    .position(|persona| persona.name == *name)
                    .map(InviteChoice::Persona)
            }
        };
        let Some(choice) = choice else {
            return refused(self.core.l.t("remote_app_member_choice_gone"));
        };
        match self.add_choice(channel, &choice, &personas) {
            Ok(invited) => json!({
                "state": "added",
                "name": self.core.agents[invited.index].name,
                "note": invited.shared.then(|| self.core.l.t("worktree_not_repo")),
            }),
            Err(reason) => refused(reason),
        }
    }
}
