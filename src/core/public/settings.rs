//! 設定とダイアログ（段階 5 の D）が使う、公開する項目。

use super::{AgentHead, Public};
use crate::{
    ProviderKind,
    avatar_id::Avatar,
    channel::Member,
    core::Core,
    provider::{self, Builtins},
    settings::{ConnectionProfile, Settings},
    store::StoredTemplate,
};
use std::sync::Arc;

public_part! {
    SettingsPublic {
        /// エージェント定義。
        templates: Arc<Vec<StoredTemplate>> = kept(templates),
    }
}

agent_part! {
    SettingsAgent {
        copied {
            created_at: u64,
            updated_at: u64,
            persona: Option<String>,
            builtins: Builtins,
            context_size: Option<usize>,
            effort: Option<String>,
        }
        made {
        }
        live {
        }
    }
}

// 接続とアイコンの決め方。コアと画面が同じ決まりで選びます。

/// 登録した接続（ID）。
fn connection_profile<'a>(settings: &'a Settings, id: &str) -> Option<&'a ConnectionProfile> {
    settings.connections.iter().find(|profile| profile.id == id)
}

/// 既定の接続。選んでいる接続が無くなっていれば、登録した最初の接続。
fn default_connection(settings: &Settings) -> Option<&ConnectionProfile> {
    settings
        .provider
        .as_deref()
        .and_then(|id| connection_profile(settings, id))
        .or_else(|| settings.connections.first())
}

/// 使う接続とモデル。`chosen`（接続の ID とモデル）が無いか、その接続が消えていれば、既定の接続とモデル。
fn connection_of<'a>(
    settings: &'a Settings,
    model: &'a str,
    chosen: Option<&'a (String, String)>,
) -> Option<(&'a ConnectionProfile, &'a str)> {
    chosen
        .and_then(|(id, model)| Some((connection_profile(settings, id)?, model.as_str())))
        .or_else(|| Some((default_connection(settings)?, model.trim())))
}

/// 既定のエフォートのうち、`kind` の接続で選べるもの（選べなければモデルの既定）。
fn default_effort(settings: &Settings, kind: ProviderKind) -> Option<String> {
    let effort = settings.effort.as_deref()?;
    provider::clean_effort(kind, effort)
}

/// メンバーのアイコンと、画像が読めないときに代わりに使う同梱のアイコンの番号。`agent` は、エージェントが選んだ
/// アイコンを引く物。
fn avatar_of(
    settings: &Settings,
    member: &Member,
    agent: impl FnOnce(&str) -> Option<Avatar>,
) -> (Avatar, usize) {
    let (chosen, key) = match member {
        Member::User => (
            settings.user_icon.as_deref().and_then(Avatar::from_id),
            "user",
        ),
        Member::Agent(key) => (agent(key), key.as_str()),
    };
    let fallback = match Avatar::default_for(key) {
        Avatar::Template(index) => index,
        Avatar::Image(_) => 0,
    };
    (chosen.unwrap_or(Avatar::Template(fallback)), fallback)
}

#[allow(
    dead_code,
    reason = "段階 5 の D の置き換えで 5 つとも使うので、D の PR で外す"
)]
impl Public {
    /// 登録した接続（ID）。
    pub(crate) fn connection_profile(&self, id: &str) -> Option<&ConnectionProfile> {
        connection_profile(&self.settings, id)
    }

    /// 既定の接続。選んでいる接続が無くなっていれば、登録した最初の接続。
    pub(crate) fn default_connection(&self) -> Option<&ConnectionProfile> {
        default_connection(&self.settings)
    }

    /// エージェントが使う接続とモデル。選んでいないか、選んだ接続が消えていれば既定。接続が 1 つも無ければ `None`。
    pub(crate) fn agent_connection<'a>(
        &'a self,
        agent: &'a AgentHead,
    ) -> Option<(&'a ConnectionProfile, &'a str)> {
        connection_of(&self.settings, &self.model, agent.connection.as_ref())
    }

    /// 既定のエフォートのうち、`kind` の接続で選べるもの（選べなければモデルの既定）。
    pub(crate) fn default_effort(&self, kind: ProviderKind) -> Option<String> {
        default_effort(&self.settings, kind)
    }

    /// メンバーのアイコンと、画像が読めないときに代わりに使う同梱のアイコンの番号。
    pub(crate) fn avatar_of(&self, member: &Member) -> (Avatar, usize) {
        avatar_of(&self.settings, member, |key| match self.agent(key) {
            Some(agent) => agent.icon.clone(),
            None => {
                let icon = self.archived_agents.get(key)?.icon.as_deref()?;
                Avatar::from_id(icon)
            }
        })
    }
}

impl Core {
    /// 登録した接続。
    pub(crate) fn connection_profile(&self, id: &str) -> Option<&ConnectionProfile> {
        connection_profile(&self.settings, id)
    }

    /// 既定の接続。選んでいる接続が無くなっていれば、登録した最初の接続。
    pub(crate) fn default_connection(&self) -> Option<&ConnectionProfile> {
        default_connection(&self.settings)
    }

    /// エージェントが使う接続とモデル。選んでいないか、選んだ接続が消えていれば既定。接続が 1 つも無ければ `None`。
    pub(crate) fn agent_connection(&self, index: usize) -> Option<(ConnectionProfile, String)> {
        let chosen = self
            .agents
            .get(index)
            .and_then(|agent| agent.connection.as_ref());
        connection_of(&self.settings, &self.model, chosen)
            .map(|(profile, model)| (profile.clone(), model.to_owned()))
    }

    /// 既定のエフォートのうち、`kind` の接続で選べるもの（選べなければモデルの既定）。
    pub(crate) fn default_effort(&self, kind: ProviderKind) -> Option<String> {
        default_effort(&self.settings, kind)
    }

    /// メンバーのアイコンと、画像が読めないときに代わりに使う同梱のアイコンの番号。
    pub(crate) fn avatar_of(&self, member: &Member) -> (Avatar, usize) {
        avatar_of(&self.settings, member, |key| match self.agent_index(key) {
            Some(index) => self.agents[index].icon.clone(),
            // 画面に読み込んでいないアーカイブしたエージェントと、消したエージェント（名簿）のアイコンも出す。
            None => {
                let icon = self.archived_agents.get(key)?.icon.as_deref()?;
                Avatar::from_id(icon)
            }
        })
    }
}
