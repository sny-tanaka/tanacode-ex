//! 設定のツール（チャンネルマスターが、アプリの設定を確認・変更する）と、接続とモデルの一覧。

use super::{Core, Effect, Failure, Shown};
use crate::core::SettingsEffect;
use crate::{
    ProviderKind,
    l10n::L10n,
    persona,
    provider::{self, Connection},
    runtime::UiEvent,
    settings::{self, ConnectionProfile, Settings},
    store,
    tools::ToolResult,
};
use std::path::PathBuf;

/// エージェントの `restart_app` の結果（エージェントに返す文は `text`）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestartReply {
    /// 待ち合わせを始めた。`busy` は区切りで止める、アプリ全体の作業中のエージェントの数（頼んだエージェントも含む）。
    Started { busy: usize, update: bool },
    /// もう待ち合わせの途中だった（二重に始めない）。
    AlreadyWaiting(crate::update_wait::AfterWait),
}

impl RestartReply {
    /// エージェントに返す文。
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Started { busy, update } => {
                let what = if *update {
                    "新しいバージョンに更新し、アプリを再起動します。"
                } else {
                    "アプリを再起動します。"
                };
                format!(
                    "{what}アプリのすべての（ほかのチャンネルも含む）作業中のエージェント {busy} 人（あなたも）は、実行中のツールが終わったところで停止し、再起動後に続きから再開します。このターンはここで終了してください。"
                )
            }
            Self::AlreadyWaiting(crate::update_wait::AfterWait::Quit) => "アプリは更新して終了するため、実行中の作業が一段落するのを待っています。このターンを終了してください。".to_owned(),
            Self::AlreadyWaiting(_) => "アプリは再起動するため、実行中の作業が一段落するのを待っています。このターンを終了してください。".to_owned(),
        }
    }
}

/// OS の優先する言語（先頭が最優先）。
pub(crate) fn os_locales() -> Vec<String> {
    sys_locale::get_locales().collect()
}

/// 接続を一覧に入れます（同じ ID があれば置き換え、置き換える前の物を返す）。
fn upsert_connection(
    connections: &mut Vec<ConnectionProfile>,
    profile: ConnectionProfile,
) -> Option<ConnectionProfile> {
    match connections.iter_mut().find(|other| other.id == profile.id) {
        Some(other) => Some(std::mem::replace(other, profile)),
        None => {
            connections.push(profile);
            None
        }
    }
}

/// 次に起動したときに続きから始められるよう、既定のモデルと、選んでいる作業フォルダを設定に入れます。
fn note_selection(settings: &mut Settings, model: &str, workspace: Option<Option<PathBuf>>) {
    settings.model = Some(model.to_owned()).filter(|model| !model.is_empty());
    if let Some(workspace) = workspace {
        settings.workspace = workspace;
    }
}

impl Core {
    /// チャンネルマスターからの、アプリの設定を読むか変える依頼に答えます。変えるのは、利用者が許した文と
    /// 今の状態から作った文が同じときだけです。
    pub(crate) fn agent_configure(
        &mut self,
        index: usize,
        request: &crate::config_tools::ConfigRequest,
        shown: &Shown,
    ) -> ToolResult {
        use crate::config_tools::{Outcome, plan};
        let Some(channel) = self.mastered_channel(index) else {
            return ToolResult::error(
                "アプリの設定を確認・変更できるのは、チャンネルマスターだけです。",
            );
        };
        let snapshot = self.config_snapshot(index, channel);
        let l = self.l.clone();
        let t = move |key: &str| l.t(key);
        let outcome = plan(&request.tool, &request.args, &snapshot, &t);
        drop(snapshot);
        match outcome {
            Err(error) => ToolResult::error(error),
            Ok(Outcome::Read(text)) => ToolResult::ok(text),
            Ok(Outcome::Change { summary, .. }) if request.approved.is_none() => {
                ToolResult::ok(summary)
            }
            Ok(Outcome::Change { change, summary }) => {
                if request.approved.as_deref() != Some(summary.as_str()) {
                    return ToolResult::error(
                        "確認の後に設定が変わったため、変更しませんでした。もう一度呼び出し、新しい確認を表示してください。",
                    );
                }
                ToolResult::ok(self.apply_config_change(*change, shown))
            }
        }
    }

    /// 設定のツールに見せる、今の状態の写し（秘密は入れません）。
    pub(crate) fn config_snapshot(
        &self,
        index: usize,
        channel: usize,
    ) -> crate::config_tools::Snapshot<'_> {
        use crate::config_tools::{ConnectionState, MemberView, Snapshot};
        let members = self.channels[channel]
            .members
            .iter()
            .filter_map(|key| self.agent_index(key))
            .map(|found| {
                let agent = &self.agents[found];
                MemberView {
                    key: agent.key.clone(),
                    name: agent.name.clone(),
                    busy: agent.busy,
                    connection: agent.connection.clone(),
                    context_size: agent.context_size,
                    builtins_off: agent.builtins.off(),
                }
            })
            .collect();
        let states = self
            .settings
            .connections
            .iter()
            .map(|profile| {
                let state = ConnectionState {
                    ready: provider::ready(profile),
                    logged_in: self
                        .cli_status
                        .get(&profile.id)
                        .and_then(|status| status.logged_in),
                    models: self.models_by_connection.get(&profile.id).cloned(),
                };
                (profile.id.clone(), state)
            })
            .collect();
        let personas = self
            .agent_channel_folder(index)
            .as_deref()
            .map(persona::load)
            .unwrap_or_default();
        Snapshot {
            settings: &self.settings,
            default_model: self.model.trim(),
            templates: &self.templates,
            members,
            states,
            personas,
            update: crate::config_tools::UpdateView {
                current: env!("CARGO_PKG_VERSION").to_owned(),
                status: self.updater.as_ref().map(|updater| updater.status()),
            },
            new_id: store::new_id(),
            now: store::now_secs(),
        }
    }

    /// 設定のツールで許された変更を行い、エージェントに返す文を作ります。
    pub(crate) fn apply_config_change(
        &mut self,
        change: crate::config_tools::Change,
        shown: &Shown,
    ) -> String {
        use crate::config_tools::Change;
        // 途中で失敗しても残りは続け、最後の失敗だけを返事に添える。
        let mut written = Ok(());
        let mut text = match change {
            Change::RestartApp { update } => self.restart_app(update.is_some(), shown.now).text(),
            Change::CreateTemplate(template) => {
                let name = template.name.clone();
                written = self.save_template(template);
                match &written {
                    Ok(()) => format!(
                        "エージェント定義 {name} を作成しました。チャンネルでは create_agent の template で使えます。"
                    ),
                    Err(_) => format!("エージェント定義 {name} を作成できませんでした。"),
                }
            }
            Change::UpdateTemplate(template) => {
                let name = template.name.clone();
                written = self.save_template(template);
                match &written {
                    Ok(()) => format!(
                        "エージェント定義 {name} を変更しました。既に作成したエージェントは変わりません。"
                    ),
                    Err(_) => format!("エージェント定義 {name} を変更できませんでした。"),
                }
            }
            Change::DeleteTemplate { id } => {
                let name = self
                    .template(&id)
                    .map(|template| template.name.clone())
                    .unwrap_or_default();
                written = self.delete_template(&id);
                if written.is_ok() {
                    self.effects
                        .push(Effect::Settings(SettingsEffect::TemplateDeleted(id)));
                    format!(
                        "エージェント定義 {name} を削除しました。この定義から作成したエージェントはそのまま残ります。"
                    )
                } else {
                    format!("エージェント定義 {name} を削除できませんでした。")
                }
            }
            Change::AddConnection(profile) => {
                let id = profile.id.clone();
                let name = profile.name.clone();
                let kind = profile.kind;
                written = self.save_connection_profile(profile, true);
                if written.is_ok() {
                    self.refresh_models_for(&id);
                    // ユーザーがキーを入力するかログインできるよう、設定画面でその接続を開いておく。
                    self.effects
                        .push(Effect::Settings(SettingsEffect::ConnectionAdded(
                            id.clone(),
                        )));
                    let next = if kind.uses_cli() {
                        "ユーザーが、開いた設定ウインドウ（接続）のログインボタンで CLI にログインします。ログインが完了するまで、この接続は使えません。"
                    } else if kind.accepts_key() {
                        "ユーザーが、開いた設定ウインドウ（接続）で API キーを入力します（キーはキーチェーンに保存されます）。キーが入力されるまで、この接続は使えません。"
                    } else {
                        "このまま使えます。"
                    };
                    format!(
                        "接続 {name}（id={id}）を追加しました。{next}キーを尋ねたり受け取ったりしないでください。準備ができたかどうかは list_connections で確認できます。"
                    )
                } else {
                    format!("接続 {name} を追加できませんでした。")
                }
            }
            Change::UpdateConnection(mut profile) => {
                let id = profile.id.clone();
                let name = profile.name.clone();
                if let Some(existing) = self.connection_profile(&id) {
                    // 起動コマンドは人が設定の画面でだけ変える（頼みを確かめている間に人が変えた物も、戻さない）。
                    profile.server = existing.server.clone();
                    written = self.save_connection_profile(profile, false);
                }
                if written.is_ok() {
                    self.refresh_models_for(&id);
                    format!("接続 {name} を変更しました。")
                } else {
                    format!("接続 {name} を変更できませんでした。")
                }
            }
            Change::RemoveConnection { id } => {
                let name = self
                    .connection_profile(&id)
                    .map(|profile| profile.name.clone())
                    .unwrap_or_default();
                written = self.drop_connection(&id, shown);
                match &written {
                    Ok(()) => format!(
                        "接続 {name} を削除しました。この接続を使っていたエージェントは既定の接続に戻りました。"
                    ),
                    Err(_) => format!("接続 {name} を削除できませんでした。"),
                }
            }
            Change::AppSettings(change) => {
                let switched = change
                    .default
                    .as_ref()
                    .is_some_and(|(id, _)| self.settings.provider.as_deref() != Some(id.as_str()));
                let relabel = change.language.is_some();
                let resized = change.context_window.is_some();
                let (provider, model) = change.default.unzip();
                let edit = |settings: &mut Settings| {
                    if let Some(id) = provider {
                        settings.provider = Some(id);
                    }
                    if let Some(effort) = change.effort {
                        settings.effort = effort;
                    }
                    if let Some(percent) = change.auto_compact {
                        settings.auto_compact = percent;
                    }
                    if let Some(window) = change.context_window {
                        settings.context_window = window;
                    }
                    if let Some(on) = change.notifications {
                        settings.notifications = on;
                    }
                    if let Some(language) = change.language {
                        settings.language = language;
                    }
                };
                // 1 回で書き、頼まれた変更の一部だけが残らないようにする。
                written = match model {
                    Some(model) => self.change_defaults(model, shown, edit),
                    None => self.change_settings(edit),
                };
                if written.is_ok() {
                    if switched {
                        self.refresh_models();
                    }
                    if resized {
                        self.effects
                            .push(Effect::Settings(SettingsEffect::ContextWindowChanged));
                    }
                    if relabel {
                        self.apply_language();
                    }
                    "アプリの設定を変更しました。".to_owned()
                } else {
                    "アプリの設定を変更できませんでした。".to_owned()
                }
            }
            Change::ConfigureAgent {
                key,
                connection,
                context_size,
                builtins_off,
            } => {
                let Some(target) = self.agent_index(&key) else {
                    return "そのエージェントが見つかりませんでした。".to_owned();
                };
                written = self.change_agent_or_tell(target, |agent| {
                    if let Some(connection) = connection {
                        agent.connection = connection;
                    }
                    if let Some(size) = context_size {
                        agent.context_size = size;
                    }
                    if let Some(off) = builtins_off {
                        agent.builtins = provider::Builtins::from_off(&off);
                    }
                });
                let name = &self.agents[target].name;
                match &written {
                    Ok(()) => {
                        format!("@{name} の設定を変更しました。次の依頼から適用されます。")
                    }
                    Err(_) => format!("@{name} の設定を変更できませんでした。"),
                }
            }
        };
        if let Err(reason) = written {
            text.push_str(&format!("（{}）", self.failure_text(&reason)));
        }
        text
    }

    /// エージェントの `restart_app`（利用者が確認のカードで許したもの）。「再起動して更新」と同じく、作業中のエージェント
    /// （頼んだエージェントも）は区切りで止め、起動し直したら続きから再開する。`update` は新しいバージョンを入れ替えるか。
    /// すでに待ち合わせの途中なら、それに任せる（二重に始めない）。エージェントに返す文を返します。
    pub(crate) fn restart_app(&mut self, update: bool, now: f64) -> RestartReply {
        if let Some(wait) = &self.update_wait {
            return RestartReply::AlreadyWaiting(wait.after);
        }
        let after = if update {
            crate::update_wait::AfterWait::Relaunch
        } else {
            crate::update_wait::AfterWait::Restart
        };
        // 区切りで止めるのはアプリ全体の作業中のエージェント（チャンネルの外も、頼んだエージェント自身も）。
        let busy = self.agents.iter().filter(|agent| agent.busy).count();
        self.begin_update_wait(now, after);
        RestartReply::Started { busy, update }
    }

    /// 区切りの待ち合わせを始めます（作業中のエージェントがいなければ、すぐ閉じる）。`after` は待ち終わったあとにすること。
    pub(crate) fn begin_update_wait(&mut self, now: f64, after: crate::update_wait::AfterWait) {
        if self.update_wait.is_some() {
            return;
        }
        self.wait_after = after;
        if !self.update_waits_for_any() {
            self.update_relaunch = after.relaunches();
            self.ask_close();
            return;
        }
        self.update_wait = Some(crate::update_wait::UpdateWait::new(now, after));
        self.pause_busy_for_update();
    }

    /// 作業中で、まだ合図を出していないエージェントに、区切りで止める合図を出します（待つ間に動き出したものにも）。
    pub(crate) fn pause_busy_for_update(&mut self) {
        let Some(wait) = &mut self.update_wait else {
            return;
        };
        for agent in self.agents.iter().filter(|agent| agent.busy) {
            if let Some(handle) = &agent.cancel
                && !handle.is_cancelled()
            {
                wait.ask(&agent.key);
                handle.pause();
            }
        }
    }

    pub(crate) fn any_busy(&self) -> bool {
        self.agents.iter().any(|agent| agent.busy)
    }

    /// アップデートの区切りを待つ相手がいるか。作業中のエージェントに加え、スマホ・claude.ai から来た依頼のターンの途中も
    /// 数える（そのターンは止められないので、終わるのを待つ）。アプリを閉じるだけのときは数えない（今までどおり、CLI を
    /// 標準入力を閉じて待つ止め方で閉じる）。
    pub(crate) fn update_waits_for_any(&self) -> bool {
        self.any_busy() || self.agents.iter().any(|agent| agent.live.in_foreign_turn())
    }

    /// エージェントのツールで追加か変更した接続を保存します。書けなければ何も変えず、失敗を知らせます。
    fn save_connection_profile(
        &mut self,
        profile: ConnectionProfile,
        may_default: bool,
    ) -> Result<(), Failure> {
        self.write_connection(profile, may_default)
            .map_err(|error| self.fail("connection_save_failed", error))
    }

    /// 接続を設定に書き、書けたら反映します。先に反映すると、保存していない接続がアプリを終了するまで使われます。
    /// `may_default` なら、既定の接続がまだ無いときにこの接続を既定にします。失敗は知らせずに返します。
    pub(in crate::core) fn write_connection(
        &mut self,
        profile: ConnectionProfile,
        may_default: bool,
    ) -> rusqlite::Result<()> {
        let id = profile.id.clone();
        // 別のサーバーになったら、前のサーバーから読んだ一覧は使わない。
        let moved = self.connection_profile(&id).is_some_and(|existing| {
            existing.base_url != profile.base_url
                || existing.server.command != profile.server.command
        });
        let mut before = None;
        self.edit_settings(|settings| {
            before = upsert_connection(&mut settings.connections, profile);
            if may_default {
                settings.provider.get_or_insert_with(|| id.clone());
            }
        })?;
        if moved {
            self.models_by_connection.remove(&id);
            self.models_known.remove(&id);
        }
        provider::server_settings_changed(before.as_ref(), &self.settings.connections);
        Ok(())
    }

    pub(crate) fn load_models(&mut self, id: &str, start_server: bool) {
        let Some(profile) = self.connection_profile(id).cloned() else {
            return;
        };
        let connection = Connection::of(&profile, None);
        let tx = self.tx.clone();
        self.servers_asleep.remove(id);
        self.models_by_connection.remove(id);
        self.models_pending.insert(id.to_owned());
        if connection.kind.uses_cli() {
            self.cli_status.remove(id);
        }
        self.rt.spawn(async move {
            let kind = connection.kind;
            if kind.uses_cli() {
                // CLI の場所・バージョン・ログインの状態を調べる。場所が分かると、この後の一覧も通る。
                let status = provider::cli_status(kind, connection.claude_dir.as_deref()).await;
                let _ = tx.send(UiEvent::CliStatus(connection.id.clone(), status));
            }
            let event = match provider::list_models_for_screen(&connection, start_server).await {
                Ok(provider::Listed::Models(models)) => {
                    UiEvent::Models(connection.id.clone(), models)
                }
                Ok(provider::Listed::Asleep) => UiEvent::ModelsAsleep(connection.id.clone()),
                Err(error) => UiEvent::ModelsFailed(connection.id.clone(), error.to_string()),
            };
            let _ = tx.send(event);
        });
    }

    /// 既定の接続のモデルの一覧を読み直します。
    pub(crate) fn refresh_models(&mut self) {
        if let Some(id) = self.default_connection().map(|profile| profile.id.clone()) {
            self.refresh_models_for(id.as_str());
        }
    }

    /// 接続のモデルの一覧を読み直します（届いたら `models_by_connection` に入れる）。
    /// 起動コマンドのある接続のサーバーが止まっていれば、起動せずに「止まっている」と出します。
    pub(crate) fn refresh_models_for(&mut self, id: &str) {
        self.load_models(id, false);
    }

    /// Claude Code CLI のバージョンを、`claude_version::RECHECK_SECS` ごとに確かめ直します（バージョンの印のため）。
    /// Claude Code の接続があるときだけ、`--version` だけを動かします（ログインの状態は聞かず、ほかの CLI も起こさない）。
    /// 前のバージョンは届くまで残すので、確かめている間も印は消えません。
    pub(crate) fn recheck_claude_version(&mut self, now: f64) {
        let has_claude = self
            .settings
            .connections
            .iter()
            .any(|profile| profile.kind == ProviderKind::Claude);
        if !has_claude {
            return;
        }
        let Some(ticket) = self.claude_version.start_due(now) else {
            return;
        };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let version = provider::claude_version().await;
            let _ = tx.send(UiEvent::ClaudeVersion(ticket, version));
        });
    }

    /// 失敗を、エージェントなどへの返事に入れる 1 行にします。
    fn failure_text(&self, failure: &Failure) -> String {
        format!("{}: {}", self.l.t(failure.key), failure.detail)
    }

    /// 前回の続きから始められるよう、選んでいるものを設定に残します。
    pub(crate) fn persist(&mut self, shown: &Shown) -> Result<(), Failure> {
        let workspace = self.selected_workspace(shown);
        note_selection(&mut self.settings, &self.model, workspace);
        self.save_settings()
    }

    /// 画面で選んでいるエージェントの作業フォルダ。初めての案内の間は、まだエージェントがいない。
    fn selected_workspace(&self, shown: &Shown) -> Option<Option<PathBuf>> {
        let index = self.agent_index(shown.selected.as_ref()?)?;
        Some(self.agents[index].workspace.clone())
    }

    /// 既定のモデルを `model` に、ほかの設定を `change` で変えて保存し、選んでいるものも残します。書けなければ何も
    /// 変えず、失敗を知らせます。
    pub(in crate::core) fn change_defaults(
        &mut self,
        model: String,
        shown: &Shown,
        change: impl FnOnce(&mut Settings),
    ) -> Result<(), Failure> {
        self.edit_defaults(model, shown, change)
            .map_err(|error| self.fail("settings_save_failed", error))
    }

    /// `change_defaults` と同じ。失敗を知らせずに返します。
    fn edit_defaults(
        &mut self,
        model: String,
        shown: &Shown,
        change: impl FnOnce(&mut Settings),
    ) -> rusqlite::Result<()> {
        let workspace = self.selected_workspace(shown);
        self.edit_settings(|settings| {
            change(settings);
            note_selection(settings, &model, workspace);
        })?;
        self.model = model;
        Ok(())
    }

    /// 画面の言葉を変えます。
    pub(crate) fn set_language(&mut self, language: String) -> Result<(), Failure> {
        self.change_settings(|settings| settings.language = language)?;
        self.apply_language();
        Ok(())
    }

    /// 設定の言葉を、画面に反映します。
    fn apply_language(&mut self) {
        let is_ja = settings::resolve_japanese(&self.settings.language, &os_locales());
        self.l = L10n::load(is_ja);
        crate::locale::set_japanese(is_ja);
        // 訳すのは画面が日本語のときだけ（訳す先は日本語）。
        self.translations.lock().set_enabled(is_ja);
        self.effects.push(Effect::LanguageChanged);
    }

    /// 接続を削除します（キーチェーンのキーと、読んだモデルの一覧も）。その接続を選んでいたエージェントは既定に戻ります。
    /// 既定の接続だったら、残った最初の接続を既定にします。書けなければ何も変えず、失敗を知らせます。
    pub(crate) fn drop_connection(&mut self, id: &str, shown: &Shown) -> Result<(), Failure> {
        let Some(profile) = self.connection_profile(id).cloned() else {
            return Ok(());
        };
        let was_default = self.settings.provider.as_deref() == Some(id);
        let model = if was_default {
            String::new()
        } else {
            self.model.clone()
        };
        self.edit_defaults(model, shown, |settings| {
            settings.connections.retain(|profile| profile.id != id);
            if was_default {
                let first = settings.connections.first();
                settings.provider = first.map(|profile| profile.id.clone());
            }
        })
        .map_err(|error| self.fail("connection_delete_failed", error))?;
        provider::server_settings_changed(Some(&profile), &self.settings.connections);
        if profile.kind.accepts_key() {
            let _ = provider::remove_key(id);
        }
        for index in 0..self.agents.len() {
            let chosen = self.agents[index].connection.as_ref();
            if chosen.is_some_and(|(connection, _)| connection == id) {
                // 書けなくても、無い接続を選んだエージェントは既定の接続で動く。失敗は知らせてある。
                let _ = self.set_agent_connection(index, None);
            }
        }
        self.models_by_connection.remove(id);
        self.models_known.remove(id);
        if was_default {
            self.refresh_models();
        }
        self.effects
            .push(Effect::Settings(SettingsEffect::ConnectionRemoved(
                id.to_owned(),
            )));
        Ok(())
    }

    /// ツールの「常に許可」を切り替え、保存して、動いているエージェントにもすぐ効かせます。
    pub(crate) fn set_always_allow(&mut self, tool: &str, on: bool) -> Result<(), Failure> {
        if self.settings.always_allow.contains(tool) == on {
            return Ok(());
        }
        self.change_settings(|settings| {
            if on {
                settings.always_allow.insert(tool.to_owned());
            } else {
                settings.always_allow.remove(tool);
            }
        })?;
        for agent in &self.agents {
            agent
                .permissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .set_standing(&self.settings.always_allow);
        }
        Ok(())
    }

    /// MCP のツールを、モデルに渡すかを切り替え、保存して、どのエージェントにも次のモデルへの依頼から効かせます。
    pub(crate) fn set_mcp_tool_offered(
        &mut self,
        tool: &str,
        offered: bool,
    ) -> Result<(), Failure> {
        if self.settings.mcp_tools_off.contains(tool) != offered {
            return Ok(());
        }
        self.change_settings(|settings| {
            if offered {
                settings.mcp_tools_off.remove(tool);
            } else {
                settings.mcp_tools_off.insert(tool.to_owned());
            }
        })?;
        for agent in &self.agents {
            agent.mcp.set_tools_off(&self.settings.mcp_tools_off);
        }
        Ok(())
    }
}
