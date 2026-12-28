//! 設定とダイアログからの操作。

use crate::{
    ProviderKind,
    archive_retention::Retention,
    avatar_id::Avatar,
    channel::Member,
    core::{
        ChannelDraft, ChatItem, Core, Effect, Failure, InviteChoice, PendingCommand,
        RecommendAction, SecretCard, Shown, agent_settings,
    },
    import::ImportDialog,
    mcp,
    mcp_tools::WaitKind,
    onepassword::CredentialLink,
    persona::Persona,
    plugin_cli::LspOffer,
    provider::{self, Builtins},
    runtime::UiEvent,
    settings::{ConnectionProfile, JudgeModel, ProfileColor, ServerSettings},
    store::{NoticeKind, StoredTemplate},
    tool_groups::{self, ToolGroup},
};
use std::{path::PathBuf, sync::Arc};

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
        /// 2 つ目以降の作業フォルダ。
        folders: Vec<PathBuf>,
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
    /// エージェント自身の作業フォルダだけを変える（チャンネルの作業フォルダは変えない）。
    SetAgentFolder {
        agent: String,
        path: PathBuf,
    },
    RemoveAddedFolder {
        agent: String,
        folder: PathBuf,
    },
    /// 各社の側で動くツールを使うか。
    SetBuiltins {
        agent: String,
        builtins: Builtins,
    },
    /// MCP サーバーの OAuth のログインを始める。
    StartMcpLogin {
        agent: String,
        server: String,
    },
    /// ログインのカードを外す。
    DismissLogin {
        agent: String,
        server: String,
    },
    /// MCP サーバーのキーをキーチェーンに保存した。`card` は、入力したカード（エージェントとカードの番号）。
    /// キーの値は渡さない。
    SecretsSaved {
        card: Option<(String, u64)>,
    },
    /// キーのカードを外し、キーを待つのをやめる。
    DismissSecret {
        agent: String,
        card: u64,
    },
    /// プラグインのコマンドの確認に答える。
    AnswerPluginCommand {
        agent: String,
        pending: Box<PendingCommand>,
        run: bool,
    },
    AnswerLspOffer {
        agent: String,
        offer: Box<LspOffer>,
        action: RecommendAction,
    },
    /// 設定を 1 つ変える。
    Change(SettingChange),
    /// 自分の名前を変える（空なら既定の名前）。
    RenameUser {
        /// 結果を待つときの番号（ダイアログの保存）。
        ticket: Option<u64>,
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
    /// 確認なしに書いてよい、`.claude/` の下のフォルダを足す・外す。
    AddOutputFolder(String),
    RemoveOutputFolder(String),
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
    /// 接続（ID）を削除したので、その接続を変更している欄に知らせる。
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
                let result = self.save_agent_name(&agent, &name);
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
                folders,
            } => {
                let saved = match self.channel_index(&channel) {
                    Some(index) => self.apply_channel_edit(index, &name, workspace, folders, shown),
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
            SettingsCommand::SetAgentFolder { agent, path } => {
                let Some(index) = self.agent_index(&agent) else {
                    return Ok(());
                };
                let previous = self.agents[index].workspace.replace(path.clone());
                self.save_agent(index);
                let written = self.persist(shown);
                self.release_previous_folder(previous, &path);
                written
            }
            SettingsCommand::RemoveAddedFolder { agent, folder } => {
                if let Some(index) = self.agent_index(&agent) {
                    let folders = &mut self.agents[index].added_folders;
                    folders.retain(|added| *added != folder);
                    self.save_agent(index);
                }
                Ok(())
            }
            SettingsCommand::SetBuiltins { agent, builtins } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.agents[index].builtins = builtins;
                    self.save_agent(index);
                }
                Ok(())
            }
            SettingsCommand::StartMcpLogin { agent, server } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.start_mcp_login(Arc::clone(&self.agents[index].mcp), server);
                }
                Ok(())
            }
            SettingsCommand::DismissLogin { agent, server } => {
                if let Some(index) = self.agent_index(&agent) {
                    let cards = &mut self.agents[index].login_cards;
                    cards.retain(|card| *card != server);
                }
                Ok(())
            }
            SettingsCommand::SecretsSaved { card } => {
                if let Some((agent, number)) = card {
                    self.close_secret_card(&agent, number);
                }
                self.mark_secrets_saved(mcp::global_config_path().as_deref());
                Ok(())
            }
            SettingsCommand::DismissSecret { agent, card } => {
                if let Some((index, card)) = self.take_secret_card(&agent, card) {
                    let agent = &mut self.agents[index];
                    // 「あとで」は待つのをやめる（あとで入れても、このエージェントは起こさない）。
                    agent.mcp_waits.forget(&card.server, WaitKind::Secret);
                    agent.secret_dismissed.push((card.server, card.names));
                }
                Ok(())
            }
            SettingsCommand::AnswerPluginCommand {
                agent,
                pending,
                run,
            } => {
                let Some(index) = self.agent_index(&agent) else {
                    return Ok(());
                };
                // 見せた内容と同じ確認にだけ答える。
                let mut waiting = self.agents[index].plugin_commands.iter();
                if let Some(position) = waiting.position(|waiting| *waiting == *pending) {
                    self.answer_plugin_command(index, position, run);
                }
                Ok(())
            }
            SettingsCommand::AnswerLspOffer {
                agent,
                offer,
                action,
            } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.answer_lsp_recommendation(index, *offer, action);
                }
                Ok(())
            }
            SettingsCommand::Change(change) => self.change_setting(change, shown),
            SettingsCommand::RenameUser { ticket: None, name } => {
                self.rename_user(&name);
                Ok(())
            }
            SettingsCommand::RenameUser {
                ticket: Some(ticket),
                name,
            } => {
                let result = self.check_user_name(&name).map(|name| {
                    self.rename_user(&name);
                });
                let result = result.map_err(SaveRefusal::from);
                self.reply(SettingsEffect::Saved { ticket, result });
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

    /// MCP サーバーの OAuth のログインを始めます（やめると、受け口を閉じます）。認可の URL は外のブラウザで開き、済んだら
    /// 次の依頼でつなぎます。
    fn start_mcp_login(&self, hub: Arc<mcp::McpHub>, name: String) {
        let Some(ticket) = hub.begin_login(&name) else {
            return;
        };
        let page = crate::mcp_auth::LoginPage {
            done: self.l.t("mcp_login_done_page"),
            failed: self.l.t("mcp_login_failed_page"),
        };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let open = move |url: String| {
                let _ = tx.send(UiEvent::OpenUrl(url));
            };
            let crate::mcp::LoginTicket {
                server_url,
                discovery,
                oauth,
                attempt,
                cancel,
            } = ticket;
            let result = crate::mcp_auth::login(
                crate::mcp_auth::LoginRequest {
                    server_url: &server_url,
                    discovery: &discovery,
                    config: &oauth,
                    page: &page,
                    limits: crate::mcp_auth::LoginLimits::default(),
                    cancel,
                    // 受け口は login が結ぶ（登録した戻り先のポートを使うため）。
                    listener: None,
                    closed: None,
                },
                open,
            )
            .await;
            hub.finish_login(&name, attempt, result);
            crate::wake::wake();
        });
    }

    /// キーのカード（番号）を外して返します。もう無ければ `None`。
    fn take_secret_card(&mut self, agent: &str, number: u64) -> Option<(usize, SecretCard)> {
        let index = self.agent_index(agent)?;
        let cards = &self.agents[index].secret_cards;
        let position = cards.iter().position(|card| card.number == number)?;
        Some((index, self.agents[index].secret_cards.remove(position)))
    }

    /// キーを保存したカードを外し、会話に知らせます。
    fn close_secret_card(&mut self, agent: &str, number: u64) {
        if let Some((index, card)) = self.take_secret_card(agent, number) {
            let done = self.l.t("mcp_secret_card_done");
            let agent = &mut self.agents[index];
            agent.items.push(ChatItem::Notice {
                text: done.replace("{server}", &card.server),
                kind: NoticeKind::Info,
            });
            agent.news += 1;
        }
    }

    /// キーを保存したあと、キーを待っているエージェント（アーカイブしたものを除く、すべて）のうち、キーの揃った
    /// サーバーを待っていた物に「済んだ」印を付けます（`sync_mcp_waits` が起こす）。キーを保存するどの道
    /// （キーのカード・設定の画面）からも呼びます。`global` は全体の設定のファイル（テストでは一時フォルダ）。
    pub(crate) fn mark_secrets_saved(&mut self, global: Option<&std::path::Path>) {
        // 全体の設定が無い・読めないときは、揃ったと言い切れないので、印を付けない（次の依頼でまた確かめる）。
        let Some(ready) = global.and_then(mcp::servers_with_secrets_ready) else {
            return;
        };
        for index in 0..self.agents.len() {
            if self.agents[index].archived {
                continue;
            }
            for server in self.agents[index].mcp_waits.pending_of(WaitKind::Secret) {
                if ready.contains(&server) {
                    let waits = &mut self.agents[index].mcp_waits;
                    waits.done(&server, WaitKind::Secret);
                }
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

    /// エージェント定義を保存し、結果を返します。書けなければ一覧を変えず、理由を返してダイアログに出します。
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
        if let Err(error) = self.write_template(template) {
            let refusal = self.write_refusal("definition_save_failed", error);
            self.reply(SettingsEffect::Saved {
                ticket,
                result: Err(refusal),
            });
            return Ok(());
        }
        if !new {
            self.succeed(self.l.t("saved"));
        }
        self.reply(SettingsEffect::Saved {
            ticket,
            result: Ok(()),
        });
        Ok(())
    }

    /// 書き込みに失敗して保存しなかった理由。ダイアログの中に出すので、トーストでは知らせません。
    fn write_refusal(&self, key: &str, error: impl std::fmt::Display) -> SaveRefusal {
        SaveRefusal::from(format!("{}: {error}", self.l.t(key)))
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

    /// 編集のダイアログの入力を保存します。書けなければ何も変えず、理由を返します。
    fn save_agent_edit(&mut self, agent: &str, edited: &StoredTemplate) -> Result<(), SaveRefusal> {
        let index = self.agent_to_change(agent, &edited.name)?;
        // このダイアログにアイコンの欄は無い。開いた後に変えたアイコンを戻さないよう、今の物を使う。
        let edited = StoredTemplate {
            icon: self.agents[index].icon.as_ref().map(Avatar::id),
            ..edited.clone()
        };
        self.apply_agent_edit(index, &edited)
            .map_err(|error| self.write_refusal("agent_save_failed", error))
    }

    /// エージェントの名前だけを変えて保存します。書けなければ変えず、理由を返します。
    fn save_agent_name(&mut self, agent: &str, name: &str) -> Result<(), SaveRefusal> {
        let index = self.agent_to_change(agent, name)?;
        self.write_agent_name(index, name)
            .map_err(|error| self.write_refusal("agent_save_failed", error))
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
            if let Some(note) = invited.note(&self.l) {
                self.warn(note);
            }
            self.agents[invited.index].name.clone()
        });
        self.reply(SettingsEffect::MemberAdded { channel, result });
    }

    /// 接続の入力を保存します（キーはキーチェーンへ）。新しい接続で、既定がまだ無ければ既定にします。
    /// 設定を書けなければ何も変えず、理由を返します。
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
        let new_key = Some(key).filter(|key| draft.kind.accepts_key() && !key.is_empty());
        // 設定を書けなかったときに戻すため、置き換える前のキーを控える。
        let previous_key = new_key.map(|_| provider::stored_key(&id));
        if let Some(key) = new_key {
            provider::save_key(&id, key)
                .map_err(|error| self.write_refusal("connection_save_failed", error))?;
        }
        let profile = ConnectionProfile {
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
        };
        if let Err(error) = self.write_connection(profile, true) {
            // 戻せなくても、知らせるのは設定を書けなかった理由。
            let _ = match previous_key {
                Some(Ok(Some(previous))) => provider::save_key(&id, &previous),
                Some(Ok(None)) => provider::remove_key(&id),
                // 前のキーを読み取れなかったときは、新しいキーを残す。前のキーは上書きした後で戻せず、
                // 削除するとこの接続のキーが無くなる。
                Some(Err(_)) | None => Ok(()),
            };
            return Err(self.write_refusal("connection_save_failed", error));
        }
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

    /// 設定の 1 つの項目を変えて保存します。Mac とスマホの両方の操作が通ります。
    ///
    /// スマホの 2 つの操作は通りません。サイトの許可は使えない入力を返事に入れるので `set_browser_hosts` を呼び、
    /// 既定の接続は、モデルとエフォートと一緒に 1 回で変えます（`set_model_from_phone`）。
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
            SettingChange::AddOutputFolder(folder) => {
                let mut folders = self.settings.output_folders.clone();
                folders.push(folder);
                self.set_output_folders(&folders);
                return Ok(());
            }
            SettingChange::RemoveOutputFolder(folder) => {
                let mut folders = self.settings.output_folders.clone();
                folders.retain(|kept| *kept != folder);
                self.set_output_folders(&folders);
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
