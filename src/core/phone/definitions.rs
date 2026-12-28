//! スマホからのエージェント定義（保存の型は `StoredTemplate`）の一覧・追加・編集。
//!
//! - どれも返事を待つ頼み（`remote_app::DefinitionRequest`）です。会話のような自動の送信はせず、スマホが画面を開いたときに作ります。
//! - スマホに送るのは画面に表示する情報だけです。接続は名前・ID・選択できるエフォートだけを送り、URL・キー・設定フォルダは
//!   送りません。モデルの一覧を読み込めなかったときも、URL を含みうるエラーの原文は送らず、失敗したことだけを伝えます。
//! - 受け取った値は、Mac の「エージェントを追加」の画面で選べる値かをここで検証します。不正なら保存せずに項目と理由を返します。
//! - 同じ定義が Mac や別のスマホで先に変更されていたら（開いたときの識別子が現在と違う）、保存せずに上書きするかを尋ねます。
//! - 編集画面に出さない項目（ファイルの人格・無効にした各社のツール）は現在の値を保ちます。

use crate::{
    ProviderKind,
    avatar_id::{self, Avatar},
    channel,
    core::{Core, PersonaImport, agent_settings, template_avatar},
    provider,
    remote_app::{DefinitionDeed, DefinitionDraft, DefinitionRequest},
    store::{self, StoredTemplate},
};
use serde_json::{Value, json};

/// 指示の長さの上限（字）。
const MAX_INSTRUCTIONS: usize = 100_000;
/// 手で決めるコンテキストの大きさ（トークン）の範囲。下は Mac の欄と同じ。
const CONTEXT_SIZES: std::ops::RangeInclusive<u64> = 1_000..=1_000_000_000;

/// 保存できないわけ（どの欄かと、画面の言語の文）。
struct Refusal {
    field: &'static str,
    reason: String,
}

impl Core {
    pub(super) fn answer_definition_request(&mut self, request: &DefinitionRequest) {
        let value = match &request.deed {
            DefinitionDeed::List => self.definition_list(),
            DefinitionDeed::Personas => self.personas_for_phone(),
            DefinitionDeed::Persona { id } => {
                let imports = self.persona_imports();
                match imports.iter().find(|import| persona_id(import) == *id) {
                    Some(import) => {
                        let mut draft = self.blank_template(store::new_id());
                        self.import_persona(&mut draft, &import.persona);
                        self.definition_form(&draft, false)
                    }
                    None => json!({ "state": "gone" }),
                }
            }
            DefinitionDeed::Picture { data } => {
                match self.import_for_phone(data, self.avatars_dir.clone()) {
                    Ok(image) => self.picture_for_phone(&image),
                    Err(reason) => json!({ "state": "refused", "reason": reason }),
                }
            }
            DefinitionDeed::Delete { id } => {
                if self.template(id).is_none() {
                    json!({ "state": "gone" })
                } else if self.delete_template(id).is_ok() {
                    json!({ "state": "done" })
                } else {
                    self.unsaved()
                }
            }
            DefinitionDeed::Open { id } => match id {
                Some(id) => match self.template(id) {
                    Some(template) => self.definition_form(template, true),
                    None => json!({ "state": "gone" }),
                },
                None => self.definition_form(&self.blank_template(store::new_id()), false),
            },
            DefinitionDeed::OpenAgent { agent } => match self.live_agent(agent) {
                Some(index) => self.definition_form(&agent_settings(&self.agents[index]), true),
                None => json!({ "state": "gone" }),
            },
            DefinitionDeed::Models { connection, reload } => {
                self.definition_models(connection, *reload)
            }
            DefinitionDeed::Save(draft) => self.save_definition(draft),
            DefinitionDeed::SaveAgent(draft) => self.save_agent_settings(draft),
        };
        request.answer.send(value);
    }

    /// 一覧（並びは Mac と同じ）と、その顔。
    pub(super) fn definition_list(&self) -> Value {
        let rows: Vec<Value> = self
            .templates
            .iter()
            .map(|template| {
                let shown = self.shown_definition(template);
                let uses = self.uses_label(shown.connection_id.as_deref(), shown.model.as_deref());
                json!({
                    "id": template.id,
                    "name": template.name,
                    "face": template_avatar(template).0.id(),
                    "uses": uses,
                })
            })
            .collect();
        json!({ "definitions": rows, "faces": self.definition_faces(self.templates.iter()) })
    }

    /// 取り込めるファイルの定義。
    fn personas_for_phone(&self) -> Value {
        let rows: Vec<Value> = self
            .persona_imports()
            .iter()
            .map(|import| {
                json!({
                    "id": persona_id(import),
                    "label": format!("{} ({})", import.persona.name, import.folder),
                })
            })
            .collect();
        json!({ "state": "ready", "rows": rows })
    }

    /// スマホから取り込んだ画像の、アイコンの ID と顔。保存で受け取れるよう覚えておく。
    fn picture_for_phone(&mut self, image: &str) -> Value {
        let icon = Avatar::Image(image.to_owned());
        self.phone.pictures.insert(icon.id());
        json!({
            "state": "done",
            "icon": icon.id(),
            "face": crate::face_image::avatar_url(&icon, 0, self.avatars_dir.as_deref()),
        })
    }

    /// 定義の顔（アイコンの ID ごとの data URL）。
    fn definition_faces<'a>(
        &self,
        templates: impl Iterator<Item = &'a StoredTemplate>,
    ) -> serde_json::Map<String, Value> {
        let mut faces = serde_json::Map::new();
        for template in templates {
            let (avatar, fallback) = template_avatar(template);
            faces.entry(avatar.id()).or_insert_with(|| {
                json!(crate::face_image::avatar_url(
                    &avatar,
                    fallback,
                    self.avatars_dir.as_deref()
                ))
            });
        }
        faces
    }

    /// 編集の画面に出す形。Mac のダイアログと同じく、消えた接続とそのモデル、今の接続で選べないエフォートは外して出す。
    fn shown_definition(&self, template: &StoredTemplate) -> StoredTemplate {
        let mut shown = template.clone();
        let found = shown
            .connection_id
            .as_deref()
            .is_some_and(|id| self.connection_profile(id).is_some());
        if !found || shown.model.is_none() {
            shown.connection_id = None;
            shown.model = None;
        }
        let kind = self.definition_kind(shown.connection_id.as_deref());
        shown.effort = shown
            .effort
            .zip(kind)
            .and_then(|(effort, kind)| provider::clean_effort(kind, &effort));
        shown
    }

    /// 選んだ接続（選んでいなければ既定の接続）の種類。
    fn definition_kind(&self, connection: Option<&str>) -> Option<ProviderKind> {
        match connection {
            Some(id) => self.connection_profile(id),
            None => self.default_connection(),
        }
        .map(|profile| profile.kind)
    }

    /// 編集の画面の中身と、選べる物。
    /// `saved` は保存済みの物か（新しい定義の下書きなら、識別子を付けない）。
    fn definition_form(&self, template: &StoredTemplate, saved: bool) -> Value {
        let version = saved.then(|| definition_version(template));
        let shown = self.shown_definition(template);
        let default = self.default_connection();
        let follow = match default {
            Some(profile) => format!(
                "{} ({})",
                self.l.t("template_default_connection"),
                profile.name
            ),
            None => self.l.t("template_default_connection"),
        };
        let efforts = |kind: Option<ProviderKind>| -> Vec<Value> {
            let known = kind.map(provider::efforts).unwrap_or_default();
            std::iter::once(json!({ "id": null, "label": self.effort_follow_label(kind) }))
                .chain(
                    known
                        .iter()
                        .map(|effort| json!({ "id": effort, "label": self.effort_label(effort) })),
                )
                .collect()
        };
        let connections: Vec<Value> = std::iter::once(json!({
            "id": null,
            "label": follow,
            // 既定の接続のままなら、モデルも設定の既定（選べない）。
            "model": self.l
                .t("template_default_model")
                .replace("{model}", self.model.trim()),
            "efforts": efforts(default.map(|profile| profile.kind)),
        }))
        .chain(self.settings.connections.iter().map(|profile| {
            json!({
                "id": profile.id,
                "label": profile.name,
                "efforts": efforts(Some(profile.kind)),
            })
        }))
        .collect();
        // 選べる顔: 同梱の物と、この定義に今ついている取り込んだ画像。
        let bundled: Vec<StoredTemplate> = (0..avatar_id::TEMPLATES)
            .map(|index| StoredTemplate {
                icon: Some(Avatar::Template(index).id()),
                ..shown.clone()
            })
            .collect();
        let faces = self.definition_faces(bundled.iter().chain([template]));
        let mut icons: Vec<String> = bundled
            .iter()
            .filter_map(|look| look.icon.clone())
            .collect();
        icons.extend(
            template
                .icon
                .clone()
                .filter(|icon| Avatar::from_id(icon).is_some() && !icons.contains(icon)),
        );
        json!({
            "state": "ready",
            "definition": {
                "id": shown.id,
                "version": version,
                "name": shown.name,
                "icon": shown.icon.filter(|icon| icons.contains(icon)),
                "prompt": shown.persona_prompt,
                "connection": shown.connection_id,
                "model": shown.model,
                "effort": shown.effort,
                "context_size": shown.context_size,
            },
            "connections": connections,
            "icons": icons,
            "faces": faces,
        })
    }

    /// 接続のモデルの一覧。まだ読んでいなければ読み始めて「読んでいる」と返し、スマホが少し待って聞き直す。
    fn definition_models(&mut self, connection: &str, reload: bool) -> Value {
        if self.connection_profile(connection).is_none() {
            return json!({ "state": "gone" });
        }
        if !self.models_pending.contains(connection) {
            match self.models_by_connection.get(connection) {
                Some(Ok(models)) if !reload => {
                    return json!({ "state": "ready", "models": models });
                }
                Some(Err(_)) if !reload => {
                    let asleep = self.servers_asleep.contains(connection);
                    return json!({ "state": if asleep { "asleep" } else { "failed" } });
                }
                _ => self.load_models(connection, reload),
            }
        }
        json!({ "state": "loading" })
    }

    fn save_definition(&mut self, draft: &DefinitionDraft) -> Value {
        let before = self.template(&draft.id).cloned();
        if before.is_none() && draft.version.is_some() {
            return json!({ "state": "gone" });
        }
        let name = |name: &str| {
            if !channel::valid_name(name) {
                Err(self.l.t("name_invalid"))
            } else if self.template_name_taken(&draft.id, name) {
                Err(self.l.t("name_taken"))
            } else {
                Ok(())
            }
        };
        let mut after = match self.checked_definition(before.as_ref(), draft, name) {
            Ok(after) => after,
            Err(Refusal { field, reason }) => {
                return json!({ "state": "refused", "field": field, "reason": reason });
            }
        };
        let now = store::now_secs();
        if let Some(before) = &before {
            // 前の保存の返事が届かずに、同じ物がもう一度来たときも、済んだと返す。
            if after == self.shown_definition(before) || after == *before {
                return json!({ "state": "saved" });
            }
            let version = definition_version(before);
            // 印の無い頼みは、自分が作った物の返事が届かず、書き足して送り直した物（ID は Mac が下書きごとに作る）。
            if draft
                .version
                .as_ref()
                .is_some_and(|known| *known != version)
            {
                return json!({ "state": "conflict", "version": version });
            }
            after.updated_at = now.max(before.updated_at);
        } else {
            after.created_at = now;
            after.updated_at = now;
        }
        if self.save_template(after).is_ok() {
            json!({ "state": "saved" })
        } else {
            self.unsaved()
        }
    }

    /// 書き込みに失敗して保存しなかったことを伝える返事。スマホは入力を残して理由を出します。
    pub(super) fn unsaved(&self) -> Value {
        json!({ "state": "refused", "field": "", "reason": self.l.t("remote_app_def_save_failed") })
    }

    /// チャンネルのエージェントの設定を、届いた値に変えます。名前は同じチャンネルのメンバーと重ならないこと。
    /// ほかの検証と、先に変わっていたときの扱いは、定義の保存と同じです。
    fn save_agent_settings(&mut self, draft: &DefinitionDraft) -> Value {
        let Some(index) = self.live_agent(&draft.id) else {
            return json!({ "state": "gone" });
        };
        let before = agent_settings(&self.agents[index]);
        let home = &self.agents[index].channel;
        let name = |name: &str| self.check_name(name, home, Some(index));
        let after = match self.checked_definition(Some(&before), draft, name) {
            Ok(after) => after,
            Err(Refusal { field, reason }) => {
                return json!({ "state": "refused", "field": field, "reason": reason });
            }
        };
        if after == self.shown_definition(&before) || after == before {
            return json!({ "state": "saved" });
        }
        let version = definition_version(&before);
        if draft.version.as_ref() != Some(&version) {
            return json!({ "state": "conflict", "version": version });
        }
        match self.apply_agent_edit(index, &after) {
            Ok(()) => json!({ "state": "saved" }),
            Err(error) => {
                self.fail("agent_save_failed", error);
                self.unsaved()
            }
        }
    }

    /// 届いた値を確かめて、定義にします。`check_name` は、使えない名前の理由を返します。
    fn checked_definition(
        &self,
        before: Option<&StoredTemplate>,
        draft: &DefinitionDraft,
        check_name: impl Fn(&str) -> Result<(), String>,
    ) -> Result<StoredTemplate, Refusal> {
        let refuse = |field: &'static str, key: &str| Refusal {
            field,
            reason: self.l.t(key),
        };
        let name = draft.name.trim().trim_start_matches('@');
        check_name(name).map_err(|reason| Refusal {
            field: "name",
            reason,
        })?;
        // アイコンは、同梱の物か、今ついている物か、スマホから取り込んだ物だけ（ほかの取り込んだ画像の名前は受けない）。
        let kept = before.and_then(|before| before.icon.as_ref());
        if let Some(icon) = &draft.icon
            && kept != Some(icon)
            && !self.phone.pictures.contains(icon)
            && !matches!(Avatar::from_id(icon), Some(Avatar::Template(_)))
        {
            return Err(refuse("icon", "remote_app_def_icon_gone"));
        }
        if draft.prompt.chars().count() > MAX_INSTRUCTIONS {
            return Err(refuse("prompt", "remote_app_def_prompt_long"));
        }
        let connection = draft.connection.as_deref();
        let model = match connection {
            // 既定の接続なら、モデルも設定の既定。
            None => None,
            Some(id) => {
                if self.connection_profile(id).is_none() {
                    return Err(refuse("connection", "remote_app_def_connection_gone"));
                }
                // 選べるのは一覧にあるモデルだけ。今のモデルは、一覧から無くなっていてもそのままにできる。
                let listed = |model: &String| match self.models_by_connection.get(id) {
                    Some(Ok(models)) => models.contains(model),
                    _ => false,
                };
                let same = |model: &String| {
                    before.is_some_and(|before| {
                        before.connection_id.as_deref() == Some(id)
                            && before.model.as_ref() == Some(model)
                    })
                };
                match draft.model.as_ref() {
                    Some(model) if listed(model) || same(model) => Some(model.clone()),
                    _ => return Err(refuse("model", "remote_app_def_model_missing")),
                }
            }
        };
        let kind = self.definition_kind(connection);
        let effort = match (&draft.effort, kind) {
            (None, _) => None,
            (Some(effort), Some(kind)) if provider::efforts(kind).contains(&effort.as_str()) => {
                Some(effort.clone())
            }
            _ => return Err(refuse("effort", "remote_app_def_effort_gone")),
        };
        let context_size = match draft.context_size {
            None => None,
            Some(size) if CONTEXT_SIZES.contains(&size) => usize::try_from(size).ok(),
            Some(_) => return Err(refuse("context_size", "remote_app_def_context_small")),
        };
        let base = before
            .cloned()
            .unwrap_or_else(|| self.blank_template(draft.id.clone()));
        Ok(StoredTemplate {
            name: name.to_owned(),
            icon: draft.icon.clone(),
            persona_prompt: draft.prompt.clone(),
            connection_id: draft.connection.clone(),
            model,
            effort,
            context_size,
            ..base
        })
    }
}

/// 取り込めるファイルの定義の印（置き場と名前）。
fn persona_id(import: &PersonaImport) -> String {
    crate::remote_app::fingerprint(&[&import.folder, &import.persona.name])
}

/// 定義の中身の印（スマホが開いてから変わったかを見る）。
fn definition_version(template: &StoredTemplate) -> String {
    let size = template.context_size.map(|size| size.to_string());
    let optional = |value: &Option<String>| match value {
        Some(value) => format!("+{value}"),
        None => "-".to_owned(),
    };
    crate::remote_app::fingerprint(&[
        &template.id,
        &template.name,
        &template.persona_prompt,
        &optional(&template.persona),
        &optional(&template.icon),
        &optional(&template.connection_id),
        &optional(&template.model),
        &optional(&template.effort),
        &optional(&size),
        &template.builtins_off.join(","),
    ])
}
