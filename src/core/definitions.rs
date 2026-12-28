//! エージェント定義と、ファイルの定義の取り込み。

use super::{Agent, Core, Failure, Invited};
use crate::{
    ProviderKind,
    avatar_id::Avatar,
    l10n::L10n,
    persona::Persona,
    provider,
    settings::ConnectionProfile,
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
#[derive(Clone, Debug, PartialEq)]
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

/// 作る前の、空の下書き（名前は空いているもの）。Mac のダイアログとスマホの画面で同じ物から始める。
/// `model` は既定のモデル、`connection` は既定の接続。
pub(crate) fn blank_template(
    id: String,
    templates: &[StoredTemplate],
    model: &str,
    connection: Option<&ConnectionProfile>,
) -> StoredTemplate {
    let now = store::now_secs();
    // 最初の 1 つは、どの接続とモデルで動くかを見て選べるよう、既定の接続とモデルを選んだ状態で始める。
    let first = connection
        .filter(|_| templates.is_empty())
        .map(|profile| profile.id.clone());
    let model = first
        .is_some()
        .then(|| model.trim().to_owned())
        .filter(|model| !model.is_empty());
    StoredTemplate {
        id,
        name: unique_template_name(templates, "agent"),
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
fn unique_template_name(templates: &[StoredTemplate], base: &str) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                base.to_owned()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|name| !templates.iter().any(|template| &template.name == name))
        .unwrap_or_default()
}

/// 名前 `name` を、`id` のほかの定義が使っているか。
pub(crate) fn template_name_taken(templates: &[StoredTemplate], id: &str, name: &str) -> bool {
    templates
        .iter()
        .any(|other| other.id != id && other.name == name)
}

/// 下書きに取り込める定義を読みます。ホーム（`~/.claude/agents`）と、各チャンネルの作業フォルダ `workspaces`
/// （`.tanacode/agents`・`.claude/agents`）から。同じフォルダは 1 度だけ読みます。
pub(crate) fn persona_imports<'a>(
    l: &L10n,
    workspaces: impl Iterator<Item = &'a PathBuf>,
) -> Vec<PersonaImport> {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    let mut roots: Vec<PathBuf> = home.iter().cloned().collect();
    for workspace in workspaces {
        if !roots.contains(workspace) {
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
                Some(plugin) => l.t("persona_import_plugin").replace("{plugin}", plugin),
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

/// ファイルの定義を下書きに写します（名前・指示・モデル・エフォート）。`default` は既定の接続。
/// モデルは Claude Code 用の書き方なので、Claude Code の接続があればそれで使い、無ければ既定のままにします。
pub(crate) fn import_persona(
    draft: &mut StoredTemplate,
    persona: &Persona,
    templates: &[StoredTemplate],
    connections: &[ConnectionProfile],
    default: Option<&ConnectionProfile>,
) {
    // ID を変えて、名前の欄に残った入力の控えを捨て、取り込んだ名前を出す。
    draft.id = store::new_id();
    // プラグインのエージェントの `:` は、`@` でメンションできる字にする。
    draft.name = unique_template_name(templates, &persona.agent_name_base());
    draft.persona_prompt = persona.prompt.clone();
    let claude = connections
        .iter()
        .find(|profile| profile.kind == ProviderKind::Claude);
    let model = claude.map(|_| persona.model_for(ProviderKind::Claude, ""));
    let chosen = claude.zip(model.filter(|model| !model.is_empty()));
    let kind = chosen
        .as_ref()
        .map(|(profile, _)| *profile)
        .or(default)
        .map(|profile| profile.kind);
    (draft.connection_id, draft.model) = chosen
        .map(|(profile, model)| (profile.id.clone(), model))
        .unzip();
    draft.effort = persona
        .effort
        .as_deref()
        .zip(kind)
        .and_then(|(effort, kind)| provider::clean_effort(kind, effort));
}

impl Core {
    /// 作る前の、空の下書き（名前は空いているもの）。
    pub(crate) fn blank_template(&self, id: String) -> StoredTemplate {
        blank_template(id, &self.templates, &self.model, self.default_connection())
    }

    /// 名前 `name` を、`id` のほかの定義が使っているか。
    pub(crate) fn template_name_taken(&self, id: &str, name: &str) -> bool {
        template_name_taken(&self.templates, id, name)
    }

    /// 下書きに取り込める定義を読みます。
    pub(crate) fn persona_imports(&self) -> Vec<PersonaImport> {
        let channels = self.channels.iter();
        persona_imports(
            &self.l,
            channels.filter_map(|channel| channel.workspace.as_ref()),
        )
    }

    /// ファイルの定義を下書きに写します。
    pub(crate) fn import_persona(&self, draft: &mut StoredTemplate, persona: &Persona) {
        let connections = &self.settings.connections;
        let default = self.default_connection();
        import_persona(draft, persona, &self.templates, connections, default);
    }

    /// エージェントの今の設定（名前・人格・アイコン・接続とモデル・ツール）を、新しいテンプレとして残します。
    /// 同じ名前のテンプレがあれば、それを書き換えます。保存したことは、書けてから知らせます。
    pub(crate) fn save_as_template(&mut self, index: usize) -> Result<(), Failure> {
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
        self.save_template(template)?;
        self.succeed(text);
        Ok(())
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
