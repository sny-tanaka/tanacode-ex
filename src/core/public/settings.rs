//! 設定とダイアログ（段階 5 の D）が使う、公開する項目。

use super::{AgentHead, Public};
use crate::{
    ProviderKind,
    app_update::Status,
    archive_retention::{PREVIEW_REFRESH_SECS, Preview, Retention},
    avatar_id::Avatar,
    channel::{self, Member},
    claude_settings::Roots,
    claude_version::VersionMatch,
    compact, context_window,
    core::{
        ChannelDraft, CliError, Core, NamedAgent, PendingCommand, PersonaImport, PluginFolder,
        SecretCard, Section, blank_template, check_channel_draft, import_persona, name_taken,
        next_channel_name, persona_imports, plugin_sections_of, retention_label, retention_lines,
        template_name_taken,
        usage::{UsageAccount, usage_accounts},
    },
    import::ImportDialog,
    l10n::L10n,
    persona::Persona,
    plugin_cli::{Listing, LspOffer},
    provider::{self, Builtins, CliStatus},
    settings::{self, ConnectionProfile, Settings},
    store::StoredTemplate,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

public_part! {
    SettingsPublic {
        /// エージェント定義。
        templates: Arc<Vec<StoredTemplate>> = kept(templates),
        /// CLI で動く接続（ID）の、CLI の状態。
        cli_status: Arc<HashMap<String, CliStatus>> = kept(cli_status),
        /// 接続（ID）ごとのモデルの一覧か、読めなかった理由。
        models: Arc<HashMap<String, Result<Vec<String>, String>>> = kept(models_by_connection),
        /// 一覧を読んでいる途中の接続。
        models_pending: Arc<HashSet<String>> = kept(models_pending),
        /// サーバーが止まっていて、一覧をまだ読んでいない接続。
        servers_asleep: Arc<HashSet<String>> = kept(servers_asleep),
        /// Claude Code の CLI のバージョンを、確かめたバージョンと比べた結果。
        claude_version: Option<ClaudeVersion> = with {
            make: ClaudeVersion::of,
            same: |old: &Option<ClaudeVersion>, core: &Core| {
                old.as_ref().map(ClaudeVersion::mark) == core.claude_version.mark(ProviderKind::Claude)
            }
        },
        /// Claude Code の設定ファイルを探す場所。
        claude_settings_roots: Roots = copied(claude_settings_roots),
        /// Homebrew で更新できるか。
        updatable: bool = with {
            make: updatable,
            same: |old: &bool, core: &Core| *old == updatable(core)
        },
        /// アーカイブの削除の見通し。
        archive_preview: Arc<Preview> = with {
            make: |core: &Core| Arc::clone(&core.prune_preview.shown),
            same: |old: &Arc<Preview>, core: &Core| Arc::ptr_eq(old, &core.prune_preview.shown)
        },
        /// 見通しをいつ数えたか。
        archive_counted: PreviewAge = with {
            make: PreviewAge::of,
            same: |old: &PreviewAge, core: &Core| *old == PreviewAge::of(core)
        },
        /// プラグインを確かめた結果。
        plugins: PluginChecks = with {
            make: PluginChecks::of,
            same: PluginChecks::is_current
        },
        /// Mac で開いている、既存の会話の取り込み。
        import: Arc<Option<ImportDialog>> = with {
            make: |core: &Core| core.imports.mac.share(),
            same: |old: &Arc<Option<ImportDialog>>, core: &Core| core.imports.mac.is(old)
        },
        /// スマホの画面とつなぐハンドル。
        remote_link: RemoteLink = with {
            make: |core: &Core| RemoteLink(core.remote_app.link()),
            same: |old: &RemoteLink, core: &Core| *old == RemoteLink(core.remote_app.link())
        },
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
            /// 「ログインしてください」のカード（MCP サーバーの名前）。
            login_cards: Vec<String>,
            /// 「キーを入れてください」のカード。キーの名前だけで、値は持たない。
            secret_cards: Vec<SecretCard>,
            /// 確認を待っている、プラグインのコマンド。
            plugin_commands: Vec<PendingCommand>,
        }
        made {
            /// 言語サーバーのおすすめと、きっかけのファイル。
            lsp_offer: Option<(LspOffer, PathBuf)> = |agent| agent.lsp_recommendation.offer.clone(),
            /// おすすめのプラグインを入れている途中か。
            lsp_installing: bool = |agent| agent.lsp_recommendation.installing,
            /// MCP サーバーとの接続。
            mcp: McpHandle = |agent| McpHandle(Arc::clone(&agent.mcp)),
        }
        live {
        }
    }
}

/// エージェントの MCP サーバーとの接続。比べるのは、同じ物を指すかだけです。
#[derive(Clone)]
pub(crate) struct McpHandle(Arc<crate::mcp::McpHub>);

impl std::fmt::Debug for McpHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpHandle")
    }
}

impl PartialEq for McpHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::ops::Deref for McpHandle {
    type Target = Arc<crate::mcp::McpHub>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Claude Code の CLI のバージョンと、確かめたバージョンと比べた結果。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClaudeVersion {
    pub found: VersionMatch,
    pub version: Option<String>,
}

impl ClaudeVersion {
    fn of(core: &Core) -> Option<Self> {
        let (found, version) = core.claude_version.mark(ProviderKind::Claude)?;
        Some(Self {
            found,
            version: version.map(str::to_owned),
        })
    }

    pub(crate) fn mark(&self) -> (VersionMatch, Option<&str>) {
        (self.found, self.version.as_deref())
    }
}

/// アーカイブの削除の見通しをいつ数えたか。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PreviewAge {
    /// 数えていないか、数え直す必要がある。
    No,
    /// 別のスレッドで数えている。
    Counting,
    /// 数え終わった時刻（画面の時計）。
    At(f64),
}

impl PreviewAge {
    fn of(core: &Core) -> Self {
        let preview = &core.prune_preview;
        match (&preview.loading, preview.at) {
            (Some(_), _) => Self::Counting,
            (None, Some(at)) => Self::At(at),
            (None, None) => Self::No,
        }
    }

    /// 数え直す頃か。
    pub(crate) fn is_old(self, now: f64) -> bool {
        match self {
            Self::No => true,
            Self::Counting => false,
            Self::At(at) => now - at >= PREVIEW_REFRESH_SECS,
        }
    }
}

/// Homebrew で入れたアプリか（確かめている途中は偽）。
fn updatable(core: &Core) -> bool {
    core.updater
        .as_ref()
        .is_some_and(|updater| !matches!(updater.status(), Status::Detecting | Status::Unmanaged))
}

/// スマホの画面とつなぐハンドル。
#[derive(Clone)]
pub(crate) struct RemoteLink(crate::remote_app::Link);

impl PartialEq for RemoteLink {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.clients, &other.0.clients)
    }
}

impl std::ops::Deref for RemoteLink {
    type Target = crate::remote_app::Link;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// 1 つの作業フォルダでプラグインを確かめた結果。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CheckedFolder {
    workspace: PathBuf,
    agents: Vec<String>,
    skipped: Vec<crate::lsp::SkippedSource>,
    listing: Option<Result<Listing, CliError>>,
}

/// プラグインを確かめた結果。フォルダの結果が変わったときだけ作り直します。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PluginChecks {
    /// 結果を書き換えた回数（`Plugins::folders`）。
    revision: u64,
    /// 読み直しか、プラグインを入れる途中か。
    pub busy: bool,
    /// プラグインを入れている途中のエージェント。
    pub installing: Vec<String>,
    pub folders: Arc<Vec<CheckedFolder>>,
}

impl PluginChecks {
    fn of(core: &Core) -> Self {
        let folders = core.plugins.folders.iter();
        let folders = folders.map(|(workspace, folder)| CheckedFolder {
            workspace: workspace.clone(),
            agents: folder.agents.clone(),
            skipped: folder.skipped.clone(),
            listing: folder.listing.clone(),
        });
        Self {
            revision: core.plugins.folders.revision(),
            busy: core.plugins.busy(),
            installing: core.plugins.busy_agents().map(str::to_owned).collect(),
            folders: Arc::new(folders.collect()),
        }
    }

    fn is_current(&self, core: &Core) -> bool {
        self.revision == core.plugins.folders.revision()
            && self.busy == core.plugins.busy()
            && core.plugins.busy_agents().eq(self.installing.iter())
    }

    /// すべてのフォルダを読み終えたか。
    pub(crate) fn all_read(&self) -> bool {
        self.folders
            .iter()
            .all(|folder| matches!(folder.listing, Some(Ok(_))))
    }

    /// 読めなかった物（`plugin_sections`）。
    pub(crate) fn sections(&self, l: &L10n) -> Vec<Section> {
        plugin_sections_of(
            l,
            self.folders.iter().map(|folder| PluginFolder {
                workspace: &folder.workspace,
                agents: &folder.agents,
                skipped: &folder.skipped,
                listing: folder.listing.as_ref(),
            }),
        )
    }
}

/// 自分の名前として使えるか確かめ、そろえた名前（前後の空白と頭の `@` を除き、空なら既定の名前）を返します。
/// どのチャンネルのエージェント（アーカイブしたものも含む）とも、大文字と小文字・全角と半角の違いを除いて重ならない
/// ようにします（`channel::same_name`。今の名前のままなら確かめない）。メンションの相手は投稿するときに名前から
/// 決めるので、同じ名前だと、どちらに宛てたのか決められないためです。
fn check_user_name<'a>(
    l: &L10n,
    current: &str,
    name: &str,
    mut agents: impl Iterator<Item = &'a str>,
) -> Result<String, String> {
    let name = name.trim().trim_start_matches('@');
    let name = if name.is_empty() {
        settings::DEFAULT_USER_NAME
    } else {
        name
    };
    if name == current {
        return Ok(name.to_owned());
    }
    if !channel::valid_name(name) {
        return Err(l.t("name_invalid"));
    }
    if agents.any(|agent| channel::same_name(agent, name)) {
        return Err(l.t("name_taken_by_agent").replace("{name}", name));
    }
    Ok(name.to_owned())
}

/// エフォートの値の表示名（`effort_level_<値>`。文言が無ければ値のまま）。
fn effort_label(l: &L10n, effort: &str) -> String {
    let key = format!("effort_level_{effort}");
    let text = l.t(&key);
    if text == key { effort.to_owned() } else { text }
}

/// エフォートを決めていないときの表示（「設定の既定に合わせる（high）」のように、今の既定を添える）。
fn effort_follow_label(l: &L10n, default: Option<String>) -> String {
    // 括弧の中なので、値だけを出す（「high（高）」のように括弧を重ねない）。
    let value = default.unwrap_or_else(|| l.t("effort_default"));
    l.t("effort_follow_default").replace("{effort}", &value)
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

/// 大きさを手で決めていないときのコンテキストの大きさ。前に読めたそのモデルの大きさか OpenAI の表の大きさを、アプリの
/// 設定の上限で抑えます。どちらも無ければ設定の大きさか、接続先ごとの既定。
fn auto_context_window(
    settings: &Settings,
    connection: Option<(&ConnectionProfile, &str)>,
) -> usize {
    let cap = settings.context_window;
    let Some((profile, model)) = connection else {
        return cap.unwrap_or_else(|| compact::default_window(ProviderKind::Ollama));
    };
    let known = context_window::remembered(&profile.id, model)
        .or_else(|| provider::known_context_length(profile.kind, model));
    context_window::choose(profile.kind, known, cap)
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

impl AgentHead {
    fn named(&self) -> NamedAgent<'_> {
        NamedAgent {
            key: &self.key,
            name: &self.name,
            channel: &self.channel,
            archived: self.archived,
        }
    }
}

impl Public {
    /// 登録した接続（ID）。
    pub(crate) fn connection_profile(&self, id: &str) -> Option<&ConnectionProfile> {
        connection_profile(&self.settings, id)
    }

    /// 既定の接続。選んでいる接続が無くなっていれば、登録した最初の接続。
    pub(crate) fn default_connection(&self) -> Option<&ConnectionProfile> {
        default_connection(&self.settings)
    }

    /// 取り込みの元にできる接続（Claude Code で動く接続）。
    pub(crate) fn claude_connections(&self) -> impl Iterator<Item = &ConnectionProfile> {
        let connections = self.settings.connections.iter();
        connections.filter(|profile| profile.kind == ProviderKind::Claude)
    }

    /// エージェントが使う接続とモデル。選んでいないか、選んだ接続が消えていれば既定。接続が 1 つも無ければ `None`。
    pub(crate) fn agent_connection<'a>(
        &'a self,
        agent: &'a AgentHead,
    ) -> Option<(&'a ConnectionProfile, &'a str)> {
        connection_of(&self.settings, &self.model, agent.connection.as_ref())
    }

    /// エージェントで大きさを手で決めていないときの、コンテキストの大きさ。
    pub(crate) fn auto_context_window(&self, agent: &AgentHead) -> usize {
        auto_context_window(&self.settings, self.agent_connection(agent))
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

    /// 自分の名前。
    pub(crate) fn user_name(&self) -> &str {
        &self.settings.user_name
    }

    /// エージェント定義（ID）。
    pub(crate) fn template(&self, id: &str) -> Option<&StoredTemplate> {
        let mut templates = self.dialogs.templates.iter();
        templates.find(|template| template.id == id)
    }

    /// 作る前の、空の下書き（名前は空いているもの）。
    pub(crate) fn blank_template(&self) -> StoredTemplate {
        let id = crate::store::new_id();
        blank_template(
            id,
            &self.dialogs.templates,
            &self.model,
            self.default_connection(),
        )
    }

    /// 名前 `name` を、`id` のほかの定義が使っているか。
    pub(crate) fn template_name_taken(&self, id: &str, name: &str) -> bool {
        template_name_taken(&self.dialogs.templates, id, name)
    }

    /// 下書きに取り込める定義を、ホームと各チャンネルの作業フォルダから読みます。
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
        import_persona(
            draft,
            persona,
            &self.dialogs.templates,
            connections,
            default,
        );
    }

    /// 名前を、エージェント `agent` のほかのだれかが、同じチャンネルで使っているか。
    pub(crate) fn agent_name_taken(&self, name: &str, agent: &AgentHead) -> bool {
        let user = self.user_name();
        let agents = self.agents.iter().map(|agent| agent.named());
        let place = (name, agent.channel.as_str());
        name_taken(place, Some(&agent.key), user, agents, &self.archived_agents)
    }

    /// まだ使っていないチャンネルの名前。
    pub(crate) fn next_channel_name(&self) -> String {
        next_channel_name(self.channels.iter().map(|channel| channel.name.as_str()))
    }

    /// チャンネルを作るダイアログの 1 段目を確かめ、使えない物があれば理由の文言のキーを返します。
    pub(crate) fn check_channel_draft(&self, draft: &ChannelDraft) -> Result<(), &'static str> {
        let taken = |name: &str| self.channels.iter().any(|channel| channel.name == name);
        check_channel_draft(draft, taken, &self.dialogs.templates).map(drop)
    }

    /// 自分の名前として使えるか確かめ、そろえた名前か、使えない理由を返します。
    pub(crate) fn check_user_name(&self, name: &str) -> Result<String, String> {
        let archived = self.archived_agents.values();
        let archived = archived.filter(|agent| !agent.departed);
        let names = self.agents.iter().map(|agent| agent.name.as_str());
        let names = names.chain(archived.map(|agent| agent.name.as_str()));
        check_user_name(&self.l, self.user_name(), name, names)
    }

    /// エフォートの値の表示名。
    pub(crate) fn effort_label(&self, effort: &str) -> String {
        effort_label(&self.l, effort)
    }

    /// エフォートを決めていないときの表示（今の既定を添える）。
    pub(crate) fn effort_follow_label(&self, kind: Option<ProviderKind>) -> String {
        effort_follow_label(&self.l, kind.and_then(|kind| self.default_effort(kind)))
    }

    /// 利用枠のある接続と、その利用枠。同じアカウントの接続は、最初の 1 つにまとめます。
    pub(crate) fn usage_accounts(&self) -> Vec<UsageAccount> {
        usage_accounts(&self.settings.connections)
    }

    /// 古いアーカイブを消す日数の名前（今なら消える数があれば添える）。
    pub(crate) fn retention_label(&self, retention: Retention) -> String {
        retention_label(&self.l, retention, &self.dialogs.archive_preview)
    }

    /// 古いアーカイブを消す設定の下に出す文。
    pub(crate) fn retention_lines(&self) -> Vec<String> {
        retention_lines(&self.l, &self.dialogs.archive_preview)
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

    /// エージェント（`index`）で大きさを手で決めていないときの、コンテキストの大きさ。
    pub(crate) fn auto_context_window(&self, index: usize) -> usize {
        let connection = self.agent_connection(index);
        let connection = connection.as_ref();
        auto_context_window(
            &self.settings,
            connection.map(|(profile, model)| (profile, model.as_str())),
        )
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

    /// 自分の名前として使えるか確かめ、そろえた名前か、使えない理由を返します。
    pub(crate) fn check_user_name(&self, name: &str) -> Result<String, String> {
        let archived = self.archived_agents.values();
        let archived = archived.filter(|agent| !agent.departed);
        let names = self.agents.iter().map(|agent| agent.name.as_str());
        let names = names.chain(archived.map(|agent| agent.name.as_str()));
        check_user_name(&self.l, self.user_name(), name, names)
    }

    /// エフォートの値の表示名。
    pub(crate) fn effort_label(&self, effort: &str) -> String {
        effort_label(&self.l, effort)
    }

    /// エフォートを決めていないときの表示（今の既定を添える）。
    pub(crate) fn effort_follow_label(&self, kind: Option<ProviderKind>) -> String {
        effort_follow_label(&self.l, kind.and_then(|kind| self.default_effort(kind)))
    }
}
