//! 設定とダイアログからの操作。

use crate::{
    ProviderKind,
    archive_retention::Retention,
    avatar_id::Avatar,
    channel::Member,
    core::{ChannelDraft, Core, Effect, Failure, InviteChoice, Shown, agent_settings},
    import::ImportDialog,
    onepassword::CredentialLink,
    persona::Persona,
    provider,
    settings::{ConnectionProfile, JudgeModel, ProfileColor, ServerSettings},
    store::StoredTemplate,
    tool_groups::{self, ToolGroup},
};
use std::path::PathBuf;

#[derive(Debug)]
pub(crate) enum SettingsCommand {
    /// エージェント定義を保存する。結果は [`SettingsEffect::Saved`] で返す。
    SaveTemplate {
        ticket: u64,
        template: Box<StoredTemplate>,
        /// 新しく追加するか。偽なら、もう削除されていれば保存しない。
        new: bool,
    },
    DeleteTemplate {
        id: String,
    },
    /// エージェントの今の設定を、エージェント定義として残す。
    SaveAsTemplate {
        agent: String,
    },
    /// エージェントの設定を、編集のダイアログで開く。
    EditAgent {
        agent: String,
    },
    /// エージェントの設定を保存する。結果は [`SettingsEffect::Saved`] で返す。
    SaveAgent {
        ticket: u64,
        agent: String,
        edited: Box<StoredTemplate>,
    },
    RenameAgent {
        ticket: u64,
        agent: String,
        name: String,
    },
    /// エージェント定義から、チャンネルにエージェントを 1 人追加する。
    AddFromTemplate {
        channel: String,
        template: String,
    },
    /// 「エージェントを追加」で選んだ物から、チャンネルにエージェントを 1 人追加する。結果は
    /// [`SettingsEffect::MemberAdded`] で返す。
    AddMember {
        channel: String,
        member: NewMember,
    },
    /// チャンネルを作る。結果は [`SettingsEffect::Saved`] か [`SettingsEffect::ChannelRefused`] で返す。
    CreateChannel {
        ticket: u64,
        draft: Box<ChannelDraft>,
    },
    /// チャンネルの名前と作業フォルダを変える。結果は `CreateChannel` と同じ。
    SaveChannel {
        ticket: u64,
        channel: String,
        name: String,
        workspace: Option<PathBuf>,
    },
    SetChannelFolder {
        channel: String,
        path: PathBuf,
    },
    /// マスターが、メンションの無い投稿にも反応するか。
    SetMasterHearsAll {
        channel: String,
        on: bool,
    },
    MakeMaster {
        channel: String,
        agent: String,
    },
    /// 既存の会話の取り込みを開き、接続の候補を探し始める。開いていれば、探し直す。
    OpenImport {
        connection: String,
        channel: String,
    },
    CloseImport,
    /// 選んだ会話を取り込む。
    BeginImport {
        /// ダイアログの世代。開き直した後に届いたら、何もしない。
        generation: u64,
        conversation: String,
        channel: String,
    },
    /// 設定を 1 つ変える。
    Change(SettingChange),
    /// 自分の名前を変える（空なら既定の名前）。
    RenameUser {
        name: String,
    },
    /// 自分かエージェントのアイコンを変える（`None` で既定に戻す）。
    SetAvatar {
        member: Member,
        avatar: Option<Avatar>,
    },
    /// 接続の入力を保存する。結果は [`SettingsEffect::Saved`] で返す。
    SaveConnection {
        ticket: u64,
        draft: Box<ConnectionDraft>,
    },
    RemoveConnection {
        id: String,
    },
    /// 接続（ID）の API キーをキーチェーンから消す。
    RemoveKey {
        connection: String,
    },
    /// 接続（ID）のモデルの一覧を読み直す。
    LoadModels {
        connection: String,
        /// 起動コマンドのある接続のサーバーが止まっていれば、起動して読む。
        start_server: bool,
    },
    /// 接続（ID）のモデルの一覧を、まだ読んでいなければ読む。描くたびに頼んでも、重ねて読まない。
    EnsureModels {
        connection: String,
    },
    /// 登録したすべての接続がつながるかを確かめ直す。
    CheckConnections,
    /// アーカイブの削除の見通しを、古ければ数え直す。
    CountArchives,
    /// すべての作業フォルダのプラグインを確かめ直す。
    CheckPlugins,
    /// スマホへ知らせを送る送り口（リモート操作がオフなら `None`）。
    SetPushSender(Option<tokio::sync::mpsc::Sender<crate::remote_push::Notice>>),
}

/// チャンネルに追加するエージェントの元。
#[derive(Clone, Debug)]
pub(crate) enum NewMember {
    /// エージェント定義（ID）。
    Template(String),
    /// 作業フォルダの人格。
    Persona(Box<Persona>),
}

/// 秘密の値。ログに残らないよう、`Debug` で中身を出しません。
#[derive(Clone, Default)]
pub(crate) struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// 接続の入力。
#[derive(Clone, Debug)]
pub(crate) struct ConnectionDraft {
    /// 変更する接続の ID（`None` なら新しく追加する）。
    pub editing: Option<String>,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    /// 入力した API キー。空なら、保存してあるキーをそのまま使う。
    pub key: Secret,
    pub claude_dir: String,
    pub color: ProfileColor,
    pub remote_control: bool,
    pub cli_mcp: bool,
    pub server: ServerSettings,
}

/// 保存しなかった理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SaveRefusal {
    /// 画面の言語の文。
    pub reason: String,
    /// 変更する元が、もう削除されている。
    pub gone: bool,
}

impl From<String> for SaveRefusal {
    fn from(reason: String) -> Self {
        Self {
            reason,
            gone: false,
        }
    }
}

/// 設定の 1 つの項目の、新しい値。
///
/// 設定全体は受け取りません。画面が見ていた内容は古いことがあり、ほかの項目の変更を戻してしまうためです。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SettingChange {
    Language(String),
    Notifications(bool),
    UsageResume(bool),
    AutoTranslate(bool),
    AutoCompact(u8),
    ContextWindow(Option<usize>),
    LiveIdleMinutes(u32),
    ArchiveRetention(Retention),
    UpdateOnQuit(bool),
    ToolGroup {
        group: ToolGroup,
        on: bool,
    },
    AlwaysAllow {
        tool: String,
        on: bool,
    },
    McpToolOffered {
        tool: String,
        offered: bool,
    },
    /// 判定に使うモデル（`None` ならエージェントと同じ）。
    JudgeModel(Option<JudgeModel>),
    /// 既定の接続。モデルとエフォートは、決めていない状態に戻る。
    DefaultConnection(String),
    DefaultModel(String),
    DefaultEffort(Option<String>),
    /// Claude Code の CLI の場所（空なら自動で探す）。
    ClaudePath(String),
    AllowBrowserHost(String),
    ForbidBrowserHost(String),
    AddCredentialLink(CredentialLink),
    /// サイトの 1Password のアイテムを外す。
    RemoveCredentialLink {
        site: String,
    },
    RemoteEnabled(bool),
    /// リモート操作の公開 URL とポート。
    RemoteAddress {
        url: String,
        port: u16,
    },
}

/// 画面だけができることの依頼。`src/screen_effects/settings.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SettingsEffect {
    /// エージェントが接続（ID）を追加したので、設定の画面で開く。
    ConnectionAdded(String),
    /// 接続（ID）を削除したので、その接続を変更する欄を閉じる。
    ConnectionRemoved(String),
    /// エージェント定義（ID）を削除したので、その定義を変更する欄を閉じる。
    TemplateDeleted(String),
    /// コンテキストの大きさの設定が変わったので、設定の画面の欄を合わせる。
    ContextWindowChanged,
    /// 判定に使うモデルを決めたので、選びかけの接続を捨てる。
    JudgeModelChosen,
    /// 入力を保存したか、保存しなかった理由。`ticket` は、保存を頼んだときの番号。
    Saved {
        ticket: u64,
        result: Result<(), SaveRefusal>,
    },
    /// チャンネルを作らなかったか、変えなかった理由（文言のキー）。
    ChannelRefused { ticket: u64, problem: &'static str },
    /// チャンネル（ID）にエージェントを追加した（名前）か、追加できなかった理由。
    MemberAdded {
        channel: String,
        result: Result<String, String>,
    },
    /// 編集のダイアログに出す、エージェントの今の設定（ID はエージェントの物）。
    AgentRead(Box<StoredTemplate>),
    /// リモート操作の設定が変わったので、待ち受けを始め直す。
    RemoteChanged,
}

impl Core {
    pub(super) fn run_settings(
        &mut self,
        command: SettingsCommand,
        shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            SettingsCommand::SaveTemplate {
                ticket,
                template,
                new,
            } => self.submit_template(ticket, *template, new),
            SettingsCommand::DeleteTemplate { id } => self.delete_template(&id),
            SettingsCommand::SaveAsTemplate { agent } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.save_as_template(index);
                }
                Ok(())
            }
            SettingsCommand::EditAgent { agent } => {
                if let Some(index) = self.agent_index(&agent) {
                    let settings = Box::new(agent_settings(&self.agents[index]));
                    self.reply(SettingsEffect::AgentRead(settings));
                }
                Ok(())
            }
            SettingsCommand::SaveAgent {
                ticket,
                agent,
                edited,
            } => {
                let result = self.save_agent_edit(&agent, &edited);
                self.reply(SettingsEffect::Saved { ticket, result });
                Ok(())
            }
            SettingsCommand::RenameAgent {
                ticket,
                agent,
                name,
            } => {
                let result = self.agent_to_change(&agent, &name).map(|index| {
                    self.rename_agent(index, &name);
                });
                self.reply(SettingsEffect::Saved { ticket, result });
                Ok(())
            }
            SettingsCommand::AddFromTemplate { channel, template } => {
                self.add_from_template(&channel, &template);
                Ok(())
            }
            SettingsCommand::AddMember { channel, member } => {
                self.add_new_member(channel, member);
                Ok(())
            }
            SettingsCommand::CreateChannel { ticket, draft } => {
                let made = self.make_channel(&draft).map(|index| {
                    let id = self.channels[index].id.clone();
                    self.effects.push(Effect::ChannelOpened(id));
                });
                self.reply_channel(ticket, made);
                Ok(())
            }
            SettingsCommand::SaveChannel {
                ticket,
                channel,
                name,
                workspace,
            } => {
                let saved = match self.channel_index(&channel) {
                    Some(index) => self.apply_channel_edit(index, &name, workspace, shown),
                    None => Err("channel_gone"),
                };
                self.reply_channel(ticket, saved);
                Ok(())
            }
            SettingsCommand::SetChannelFolder { channel, path } => {
                if let Some(index) = self.channel_index(&channel) {
                    self.set_channel_folder(index, path, shown);
                }
                Ok(())
            }
            SettingsCommand::SetMasterHearsAll { channel, on } => {
                if let Some(index) = self.channel_index(&channel) {
                    self.set_master_hears_all(index, on);
                }
                Ok(())
            }
            SettingsCommand::MakeMaster { channel, agent } => {
                let agent = self.agent_index(&agent);
                if let Some((channel, agent)) = self.channel_index(&channel).zip(agent) {
                    self.make_master_with_undo(channel, agent);
                }
                Ok(())
            }
            SettingsCommand::OpenImport {
                connection,
                channel,
            } => {
                let generation = self.next_import_generation();
                let mut dialog = ImportDialog {
                    channel,
                    ..Default::default()
                };
                dialog.restart(connection, generation);
                *self.imports.mac = Some(dialog);
                self.start_import_list(generation);
                Ok(())
            }
            SettingsCommand::CloseImport => {
                *self.imports.mac = None;
                Ok(())
            }
            SettingsCommand::BeginImport {
                generation,
                conversation,
                channel,
            } => {
                let is_current = |dialog: &ImportDialog| dialog.generation == generation;
                if self.imports.mac.as_ref().is_some_and(is_current)
                    && let Some(mut dialog) = self.imports.mac.take()
                {
                    dialog.selected = Some(conversation);
                    dialog.channel = channel;
                    self.begin_import(&mut dialog, Some(shown));
                    *self.imports.mac = Some(dialog);
                }
                Ok(())
            }
            SettingsCommand::Change(change) => self.change_setting(change, shown),
            SettingsCommand::RenameUser { name } => {
                self.rename_user(&name);
                Ok(())
            }
            SettingsCommand::SetAvatar { member, avatar } => {
                self.set_avatar(&member, avatar);
                Ok(())
            }
            SettingsCommand::SaveConnection { ticket, draft } => {
                let result = self.save_connection(&draft);
                self.reply(SettingsEffect::Saved { ticket, result });
                Ok(())
            }
            SettingsCommand::RemoveConnection { id } => self.drop_connection(&id, shown),
            SettingsCommand::RemoveKey { connection } => {
                match provider::remove_key(&connection) {
                    Ok(()) => self.succeed(self.l.t("key_removed")),
                    Err(error) => {
                        self.save_failed(error);
                    }
                }
                self.refresh_models_for(&connection);
                Ok(())
            }
            SettingsCommand::LoadModels {
                connection,
                start_server,
            } => {
                self.load_models(&connection, start_server);
                Ok(())
            }
            SettingsCommand::EnsureModels { connection } => {
                if !self.models_by_connection.contains_key(&connection) {
                    self.check_connection(&connection);
                }
                Ok(())
            }
            SettingsCommand::CheckConnections => {
                let profiles = self.settings.connections.iter();
                let ids: Vec<String> = profiles.map(|profile| profile.id.clone()).collect();
                for id in ids {
                    self.check_connection(&id);
                }
                Ok(())
            }
            SettingsCommand::CountArchives => {
                self.keep_preview_fresh(shown.now);
                Ok(())
            }
            SettingsCommand::CheckPlugins => {
                self.recheck_all_plugin_folders();
                Ok(())
            }
            SettingsCommand::SetPushSender(sender) => {
                self.push_sender = sender;
                Ok(())
            }
        }
    }

    fn reply(&mut self, effect: SettingsEffect) {
        self.effects.push(Effect::Settings(effect));
    }

    fn reply_channel(&mut self, ticket: u64, result: Result<(), &'static str>) {
        self.reply(match result {
            Ok(()) => SettingsEffect::Saved {
                ticket,
                result: Ok(()),
            },
            Err(problem) => SettingsEffect::ChannelRefused { ticket, problem },
        });
    }

    /// エージェント定義を保存し、結果を返します。書けなくても、開いている間は新しい内容を使い、失敗を知らせます。
    fn submit_template(
        &mut self,
        ticket: u64,
        template: StoredTemplate,
        new: bool,
    ) -> Result<(), Failure> {
        if !new && self.template(&template.id).is_none() {
            let refusal = SaveRefusal {
                reason: self.l.t("template_gone"),
                gone: true,
            };
            self.reply(SettingsEffect::Saved {
                ticket,
                result: Err(refusal),
            });
            return Ok(());
        }
        let written = self.save_template(template);
        if written.is_ok() && !new {
            self.succeed(self.l.t("saved"));
        }
        self.reply(SettingsEffect::Saved {
            ticket,
            result: Ok(()),
        });
        written
    }

    /// 名前を `name` に変えるエージェントの位置。もういないか、使えない名前なら、理由を返します。
    fn agent_to_change(&self, agent: &str, name: &str) -> Result<usize, SaveRefusal> {
        let Some(index) = self.agent_index(agent) else {
            return Err(SaveRefusal {
                reason: self.l.t("agent_gone"),
                gone: true,
            });
        };
        let name = name.trim().trim_start_matches('@');
        self.check_name(name, &self.agents[index].channel, Some(index))?;
        Ok(index)
    }

    fn save_agent_edit(&mut self, agent: &str, edited: &StoredTemplate) -> Result<(), SaveRefusal> {
        let index = self.agent_to_change(agent, &edited.name)?;
        self.apply_agent_edit(index, edited);
        Ok(())
    }

    fn add_from_template(&mut self, channel: &str, template: &str) {
        let Some(channel) = self.channel_index(channel) else {
            self.refuse(self.l.t("channel_gone"));
            return;
        };
        if let Some(index) = self.add_member(channel, Some(template), None) {
            let text = self
                .l
                .t("agent_profile_added")
                .replace("{name}", &self.agents[index].name)
                .replace("{channel}", &self.channels[channel].name);
            self.succeed(text);
        }
    }

    fn add_new_member(&mut self, channel: String, member: NewMember) {
        let added = match (self.channel_index(&channel), member) {
            (None, _) => Err(self.l.t("channel_gone")),
            (Some(index), NewMember::Template(id)) => {
                self.add_choice(index, &InviteChoice::Template(id), &[])
            }
            (Some(index), NewMember::Persona(persona)) => {
                self.add_choice(index, &InviteChoice::Persona(0), &[*persona])
            }
        };
        let result = added.map(|invited| {
            if invited.shared {
                self.warn(self.l.t("worktree_not_repo"));
            }
            self.agents[invited.index].name.clone()
        });
        self.reply(SettingsEffect::MemberAdded { channel, result });
    }

    /// 接続の入力を保存します（キーはキーチェーンへ）。新しい接続で、既定がまだ無ければ既定にします。
    /// 設定を書けなくても、開いている間は新しい内容を使い、失敗を知らせます。
    pub(crate) fn save_connection(&mut self, draft: &ConnectionDraft) -> Result<(), SaveRefusal> {
        // 削除された接続のキーをキーチェーンに残さないよう、何よりも先に確かめる。
        if let Some(id) = &draft.editing
            && self.connection_profile(id).is_none()
        {
            return Err(SaveRefusal {
                reason: self.l.t("connection_gone"),
                gone: true,
            });
        }
        let base_url = if draft.kind == ProviderKind::Compatible {
            provider::normalize_base_url(&draft.base_url)
                .ok_or_else(|| self.l.t("endpoint_invalid"))?
        } else {
            String::new()
        };
        let claude_dir = if draft.kind == ProviderKind::Claude {
            provider::claude_dir(&draft.claude_dir)
                .map_err(|()| self.l.t("claude_dir_invalid"))?
                .map(|dir| dir.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let name = match draft.name.trim() {
            "" => draft.kind.label().to_owned(),
            name => name.to_owned(),
        };
        let editing = draft.editing.clone();
        let id = editing.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let key = draft.key.0.trim();
        if draft.kind.accepts_key() && !key.is_empty() {
            provider::save_key(&id, key)
                .map_err(|error| format!("{}: {error}", self.l.t("save_failed")))?;
        }
        self.put_connection(ConnectionProfile {
            id: id.clone(),
            name,
            kind: draft.kind,
            base_url,
            claude_dir,
            color: draft.color,
            // Remote Control は Claude Code の接続だけ（種類を替えたときに残さない）。
            remote_control: draft.kind == ProviderKind::Claude && draft.remote_control,
            // CLI の側の MCP サーバーは、CLI で動く接続だけ（同じく、種類を替えたときに残さない）。
            cli_mcp: draft.kind.uses_cli() && draft.cli_mcp,
            // 起動コマンドは OpenAI 互換 API の接続だけ（種類を替えたときに残さない）。
            server: if draft.kind == ProviderKind::Compatible {
                ServerSettings {
                    command: draft.server.command.trim().to_owned(),
                    idle_minutes: draft.server.idle_minutes,
                }
            } else {
                Default::default()
            },
        });
        if self.default_connection().is_none() || self.settings.provider.is_none() {
            self.settings.provider = Some(id.clone());
        }
        let _ = self.save_settings();
        self.refresh_models_for(&id);
        self.apply_remote_control(&id);
        Ok(())
    }

    /// 接続の Remote Control の設定を、その接続で動くエージェントにすぐ反映します（立ち上げたままの CLI があれば、
    /// 閉じずに切り替える）。
    fn apply_remote_control(&self, id: &str) {
        for index in 0..self.agents.len() {
            if let Some((profile, _)) = self.agent_connection(index)
                && profile.id == id
            {
                let live = &self.agents[index].live;
                live.set_remote_control(profile.remote_control);
            }
        }
    }

    /// 接続がつながるかを確かめ、モデルの一覧を読みます。読んでいる途中なら何もしません。
    fn check_connection(&mut self, id: &str) {
        if !self.models_pending.contains(id) {
            self.refresh_models_for(id);
        }
    }

    /// 設定の 1 つの項目を変えて保存します。Mac とスマホのどちらの操作もここを通します。
    pub(in crate::core) fn change_setting(
        &mut self,
        change: SettingChange,
        shown: &Shown,
    ) -> Result<(), Failure> {
        match change {
            SettingChange::Language(language) => return self.set_language(language),
            SettingChange::UsageResume(on) => {
                self.set_usage_resume(on);
                return Ok(());
            }
            SettingChange::ArchiveRetention(retention) => {
                self.set_archive_retention(Some(retention), shown.now);
                return Ok(());
            }
            SettingChange::AlwaysAllow { tool, on } => {
                self.set_always_allow(&tool, on);
                return Ok(());
            }
            SettingChange::McpToolOffered { tool, offered } => {
                self.set_mcp_tool_offered(&tool, offered);
                return Ok(());
            }
            SettingChange::AllowBrowserHost(host) => {
                let mut hosts = self.settings.browser_hosts.clone();
                hosts.push(host);
                // 書き方は画面で確かめてある。合わない物が届いても保存しない。
                let _ = self.set_browser_hosts(&hosts);
                return Ok(());
            }
            SettingChange::ForbidBrowserHost(host) => {
                let mut hosts = self.settings.browser_hosts.clone();
                hosts.retain(|kept| *kept != host);
                let _ = self.set_browser_hosts(&hosts);
                return Ok(());
            }
            SettingChange::AddCredentialLink(link) => {
                let mut links = self.settings.credential_links.clone();
                links.push(link);
                return self.set_credential_links(links);
            }
            SettingChange::RemoveCredentialLink { site } => {
                let mut links = self.settings.credential_links.clone();
                links.retain(|link| link.site != site);
                return self.set_credential_links(links);
            }
            SettingChange::DefaultConnection(id) => {
                if self.connection_profile(&id).is_none() {
                    return Ok(());
                }
                self.settings.provider = Some(id);
                self.settings.effort = None;
                self.model.clear();
                let written = self.persist(shown);
                self.refresh_models();
                return written;
            }
            SettingChange::DefaultModel(model) => {
                self.model = model;
                return self.persist(shown);
            }
            SettingChange::DefaultEffort(effort) => {
                self.settings.effort = effort;
                return self.persist(shown);
            }
            SettingChange::ClaudePath(path) => {
                self.settings.claude_path = path;
                let written = self.persist(shown);
                self.refresh_models();
                return written;
            }
            SettingChange::ToolGroup { group, on } => {
                if !tool_groups::set(&mut self.settings.tool_groups_off, group, on) {
                    return Ok(());
                }
            }
            SettingChange::AutoTranslate(on) => {
                self.settings.auto_translate = on;
                self.translations.lock().set_auto(on);
            }
            SettingChange::RemoteEnabled(on) => {
                self.settings.remote_enabled = on;
                self.remote_changed();
            }
            SettingChange::RemoteAddress { url, port } => {
                self.settings.remote_url = url;
                self.settings.remote_port = port;
                self.remote_changed();
            }
            SettingChange::Notifications(on) => self.settings.notifications = on,
            SettingChange::AutoCompact(percent) => self.settings.auto_compact = percent,
            SettingChange::ContextWindow(window) => self.settings.context_window = window,
            SettingChange::LiveIdleMinutes(minutes) => self.settings.live_idle_minutes = minutes,
            SettingChange::UpdateOnQuit(on) => self.settings.update_on_quit = on,
            SettingChange::JudgeModel(model) => self.settings.judge_model = model,
        }
        self.save_settings()
    }

    fn remote_changed(&mut self) {
        let effect = SettingsEffect::RemoteChanged;
        self.effects.push(Effect::Settings(effect));
    }

    /// サイトごとの 1Password のアイテムをそろえて保存し、内蔵ブラウザにもすぐ効かせます。
    pub(crate) fn set_credential_links(
        &mut self,
        links: Vec<CredentialLink>,
    ) -> Result<(), Failure> {
        self.settings.credential_links = crate::onepassword::clean_links(links);
        let links = &self.settings.credential_links;
        self.browsers.set_credential_links(links);
        self.save_settings()
    }
}
