//! エージェント定義と、ファイルの定義の取り込み。

use super::{Agent, Command, Core, Invited};
use crate::{
    ProviderKind,
    avatar_id::Avatar,
    persona::Persona,
    provider,
    store::{self, StoredTemplate},
};
use std::path::PathBuf;

/// メンバーを招く欄で選んだもの。
#[derive(Clone)]
pub(crate) enum InviteChoice {
    /// 人格（`invite_personas` の位置）から作るエージェント。
    Persona(usize),
    /// テンプレ（ID）から作るエージェント。
    Template(String),
}

/// エージェントの下書きに取り込める、ファイルの定義 1 つ。
#[derive(Clone, Debug)]
pub(crate) struct PersonaImport {
    /// 読んだフォルダ（`~/.claude/agents` のように、ホームは `~` で表す）。
    pub folder: String,
    pub persona: crate::persona::Persona,
}

/// テンプレの名前にする、エージェントの名前のもと。番号の付いた名前（`reviewer-2`）なら番号を外します。
pub(crate) fn template_base_name(name: &str) -> String {
    match name.rsplit_once('-') {
        Some((base, number))
            if !base.is_empty()
                && !number.is_empty()
                && number.chars().all(|c| c.is_ascii_digit()) =>
        {
            base.to_owned()
        }
        _ => name.to_owned(),
    }
}

/// 定義のアイコン（選んでいなければ ID から決めたもの）と、画像が読めないときに代わりに出す同梱のアイコンの番号。
pub(crate) fn template_avatar(template: &StoredTemplate) -> (Avatar, usize) {
    let fallback = match Avatar::default_for(&template.id) {
        Avatar::Template(index) => index,
        Avatar::Image(_) => 0,
    };
    let chosen = template
        .icon
        .as_deref()
        .and_then(Avatar::from_id)
        .unwrap_or(Avatar::Template(fallback));
    (chosen, fallback)
}

/// エージェントの今の設定を、エージェント定義の形にした物（編集の画面の中身。ID はエージェントの鍵）。
pub(crate) fn agent_settings(agent: &Agent) -> StoredTemplate {
    let (connection_id, model) = agent.connection.clone().unzip();
    StoredTemplate {
        id: agent.key.clone(),
        name: agent.name.clone(),
        persona: agent.persona.clone(),
        persona_prompt: agent.persona_prompt.clone(),
        icon: agent.icon.as_ref().map(Avatar::id),
        connection_id,
        model,
        builtins_off: agent.builtins.off(),
        context_size: agent.context_size,
        effort: agent.effort.clone(),
        created_at: agent.created_at,
        updated_at: agent.updated_at,
    }
}

impl Core {
    /// 作る前の、空の下書き（名前は空いているもの）。Mac のダイアログとスマホの画面で同じ物から始める。
    pub(crate) fn blank_template(&self, id: String) -> StoredTemplate {
        let now = store::now_secs();
        // 最初の 1 つは、どの接続とモデルで動くかを見て選べるよう、既定の接続とモデルを選んだ状態で始める。
        let first = self
            .default_connection()
            .filter(|_| self.templates.is_empty())
            .map(|profile| profile.id.clone());
        let model = first
            .is_some()
            .then(|| self.model.trim().to_owned())
            .filter(|model| !model.is_empty());
        StoredTemplate {
            id,
            name: self.unique_template_name("agent"),
            persona: None,
            persona_prompt: String::new(),
            icon: None,
            connection_id: first,
            model,
            builtins_off: Vec::new(),
            context_size: None,
            effort: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// テンプレの名前に `base` を使えなければ、`base-2`・`base-3`… の空いているもの。
    pub(crate) fn unique_template_name(&self, base: &str) -> String {
        (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base}-{n}")
                }
            })
            .find(|name| !self.templates.iter().any(|template| &template.name == name))
            .unwrap_or_default()
    }

    /// 名前 `name` を、`id` のほかの定義が使っているか。
    pub(crate) fn template_name_taken(&self, id: &str, name: &str) -> bool {
        self.templates
            .iter()
            .any(|other| other.id != id && other.name == name)
    }

    /// 下書きに取り込める定義を読みます。ホーム（`~/.claude/agents`）と、各チャンネルの作業フォルダ
    /// （`.tanacode/agents`・`.claude/agents`）から。同じフォルダは 1 度だけ読みます。
    pub(crate) fn persona_imports(&self) -> Vec<PersonaImport> {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        let mut roots: Vec<PathBuf> = home.iter().cloned().collect();
        for channel in &self.channels {
            if let Some(workspace) = &channel.workspace
                && !roots.contains(workspace)
            {
                roots.push(workspace.clone());
            }
        }
        let mut imports = Vec::new();
        for root in roots {
            let shown = match &home {
                Some(home) if root == *home => "~".to_owned(),
                _ => root.to_string_lossy().into_owned(),
            };
            for persona in crate::persona::load(&root) {
                // プラグインのエージェントは置き場をプラグインの名前で出し、どのフォルダから読んでも 1 度だけ並べる。
                let folder = match &persona.plugin {
                    Some(plugin) => self
                        .l
                        .t("persona_import_plugin")
                        .replace("{plugin}", plugin),
                    None => format!("{shown}/{}", persona.source),
                };
                if persona.plugin.is_some()
                    && imports.iter().any(|known: &PersonaImport| {
                        known.persona.plugin == persona.plugin && known.persona.name == persona.name
                    })
                {
                    continue;
                }
                imports.push(PersonaImport { folder, persona });
            }
        }
        imports
    }

    /// ファイルの定義を下書きに写します（名前・指示・モデル・エフォート）。
    /// モデルは Claude Code 用の書き方なので、Claude Code の接続があればそれで使い、無ければ既定のままにします。
    pub(crate) fn import_persona(
        &self,
        draft: &mut StoredTemplate,
        persona: &crate::persona::Persona,
    ) {
        // ID を変えて、名前の欄に残った入力の控えを捨て、取り込んだ名前を出す。
        draft.id = store::new_id();
        // プラグインのエージェントの `:` は、`@` でメンションできる字にする。
        draft.name = self.unique_template_name(&persona.agent_name_base());
        draft.persona_prompt = persona.prompt.clone();
        let claude = self
            .settings
            .connections
            .iter()
            .find(|profile| profile.kind == ProviderKind::Claude);
        let model = claude.map(|_| persona.model_for(ProviderKind::Claude, ""));
        match (claude, model.filter(|model| !model.is_empty())) {
            (Some(profile), Some(model)) => {
                draft.connection_id = Some(profile.id.clone());
                draft.model = Some(model);
            }
            _ => {
                draft.connection_id = None;
                draft.model = None;
            }
        }
        let kind = draft
            .connection_id
            .as_deref()
            .and_then(|id| self.connection_profile(id))
            .or_else(|| self.default_connection())
            .map(|profile| profile.kind);
        draft.effort = persona
            .effort
            .as_deref()
            .zip(kind)
            .and_then(|(effort, kind)| provider::clean_effort(kind, effort));
    }

    /// エージェントの今の設定（名前・人格・アイコン・接続とモデル・ツール）を、新しいテンプレとして残します。
    /// 同じ名前のテンプレがあれば、それを書き換えます。
    pub(crate) fn save_as_template(&mut self, index: usize) {
        let agent = &self.agents[index];
        let now = store::now_secs();
        // 番号の付いた名前（reviewer-2）は、もとの名前のテンプレにする。
        let name = template_base_name(&agent.name);
        let existing = self.templates.iter().position(|t| t.name == name);
        let template = StoredTemplate {
            id: existing
                .map(|position| self.templates[position].id.clone())
                .unwrap_or_else(store::new_id),
            name,
            persona: agent.persona.clone(),
            persona_prompt: agent.persona_prompt.clone(),
            icon: agent.icon.as_ref().map(Avatar::id),
            connection_id: agent.connection.as_ref().map(|(id, _)| id.clone()),
            model: agent.connection.as_ref().map(|(_, model)| model.clone()),
            builtins_off: agent.builtins.off(),
            context_size: agent.context_size,
            effort: agent.effort.clone(),
            created_at: existing
                .map(|position| self.templates[position].created_at)
                .unwrap_or(now),
            updated_at: now,
        };
        let text = self.l.t("template_saved").replace("{name}", &template.name);
        self.succeed(text);
        let _ = self.run(Command::SaveTemplate(Box::new(template)));
    }

    /// エフォートの値の表示名（`effort_level_<値>`。文言が無ければ値のまま）。
    pub(crate) fn effort_label(&self, effort: &str) -> String {
        let key = format!("effort_level_{effort}");
        let text = self.l.t(&key);
        if text == key { effort.to_owned() } else { text }
    }

    /// エフォートを決めていないときの表示（「設定の既定に合わせる（high）」のように、今の既定を添える）。
    pub(crate) fn effort_follow_label(&self, kind: Option<ProviderKind>) -> String {
        let value = match kind.and_then(|kind| self.default_effort(kind)) {
            // 括弧の中なので、値だけを出す（「high（高）」のように括弧を重ねない）。
            Some(effort) => effort,
            None => self.l.t("effort_default"),
        };
        self.l
            .t("effort_follow_default")
            .replace("{effort}", &value)
    }

    /// 「エージェントを追加」で選んだもとから、チャンネルにエージェントを 1 人作ります。作れたら、その位置を返します。
    pub(crate) fn add_choice(
        &mut self,
        channel: usize,
        choice: &InviteChoice,
        personas: &[Persona],
    ) -> Result<Invited, String> {
        match choice {
            InviteChoice::Persona(persona) => {
                self.try_invite_new_agent(channel, personas.get(*persona).cloned(), None)
            }
            InviteChoice::Template(template) => self.try_add_member(channel, Some(template), None),
        }
    }
}
