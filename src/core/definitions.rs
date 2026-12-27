//! エージェント定義と、ファイルの定義の取り込み。

use super::Agent;
use crate::{avatar_id::Avatar, store::StoredTemplate};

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
