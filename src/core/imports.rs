//! 既存の会話（Claude Code の会話ログ）の取り込み。候補を探し、読んだ会話からエージェントを作ります。
//! Mac のダイアログとスマホの画面が、別々に 1 つずつ開けます。

use super::{ChatItem, Core, Effect, LOADED_AT, Shown, chat_item};
use crate::{
    ProviderKind,
    db::Db,
    import::{ImportDialog, ImportEvent, known_sessions},
    provider,
    settings::ConnectionProfile,
    shared::Kept,
    store::{self, NoticeKind},
    wake,
};
use std::{
    collections::HashSet,
    sync::mpsc::{self, Receiver, Sender},
};

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

/// 取り込みの状態。
pub(crate) struct Imports {
    /// Mac で開いているダイアログ。
    pub mac: Kept<Option<ImportDialog>>,
    /// スマホで開いている取り込み。
    pub phone: Option<PhoneImport>,
    /// ダイアログを開くか、接続を替えるたびに 1 つずつ増える番号。前に頼んだ結果を、今のダイアログに入れないために使う。
    generation: u64,
    pub(crate) events: (Sender<ImportEvent>, Receiver<ImportEvent>),
}

/// スマホで開いている取り込み。
#[derive(Default)]
pub(crate) struct PhoneImport {
    pub dialog: ImportDialog,
    /// 取り込んで作ったエージェントの鍵。
    pub made: Option<String>,
}

impl Default for Imports {
    fn default() -> Self {
        Self {
            mac: Kept::default(),
            phone: None,
            generation: 0,
            events: mpsc::channel(),
        }
    }
}

impl Core {
    /// 取り込みの元にできる接続（Claude Code で動く接続）。
    pub(crate) fn claude_connections(&self) -> Vec<&ConnectionProfile> {
        self.settings
            .connections
            .iter()
            .filter(|profile| profile.kind == ProviderKind::Claude)
            .collect()
    }

    /// 取り込みのダイアログと接続の新しい世代（アプリ全体で 1 つずつ増える）。
    pub(crate) fn next_import_generation(&mut self) -> u64 {
        self.imports.generation += 1;
        self.imports.generation
    }

    /// 接続 `connection` の取り込みの元（設定フォルダは、接続の設定のフォルダの読み方の正本 `claude_settings::Roots`）。
    pub(crate) fn import_source(&self, connection: &str) -> Option<provider::ConversationSource> {
        let profile = self.connection_profile(connection)?;
        let config_dir = self.claude_settings_roots.user_dir(&profile.claude_dir);
        provider::ConversationSource::of(profile.kind, config_dir)
    }

    /// 候補から外す会話 ID（DB に控えた、tanacode-ex が受け取った会話 ID と、今のエージェントの会話 ID）。
    /// 控えを読めなければ、知らせて今のエージェントの分だけで外します。
    pub(crate) fn known_claude_sessions(&mut self) -> HashSet<String> {
        let recorded = match self.db.as_ref().map(Db::claude_sessions) {
            Some(Ok(recorded)) => recorded,
            Some(Err(error)) => {
                self.fail("load_failed", error);
                HashSet::new()
            }
            None => HashSet::new(),
        };
        let live = self
            .agents
            .iter()
            .filter_map(|agent| agent.provider_session.as_ref())
            .filter(|session| provider::ConversationSource::importable(session.kind))
            .map(|session| session.id.as_str());
        known_sessions(recorded, live)
    }

    /// 世代 `generation` の取り込み（Mac のダイアログか、スマホの画面）。開き直していれば `None`。
    pub(crate) fn import_dialog_of(&mut self, generation: u64) -> Option<&mut ImportDialog> {
        let is_current = |dialog: &ImportDialog| dialog.generation == generation;
        if self.imports.mac.as_ref().is_some_and(is_current) {
            return self.imports.mac.as_mut();
        }
        let phone = self.imports.phone.as_mut().map(|import| &mut import.dialog);
        phone.filter(|dialog| is_current(dialog))
    }

    /// 開いているダイアログの接続の候補を、裏の糸で探し始めます（結果は `finish_imports` が受け取る）。
    pub(crate) fn start_import_list(&mut self, generation: u64) {
        let Some(connection) = self
            .import_dialog_of(generation)
            .map(|dialog| dialog.connection.clone())
        else {
            return;
        };
        let Some(source) = self.import_source(&connection) else {
            if let Some(dialog) = self.import_dialog_of(generation) {
                dialog.found = Some(Vec::new());
            }
            return;
        };
        let known = self.known_claude_sessions();
        let tx = self.imports.events.0.clone();
        self.rt.spawn(async move {
            let found = source.list_in_background(known).await;
            let _ = tx.send(ImportEvent::Found { generation, found });
            wake::wake();
        });
    }

    /// 会話 ID `id` を続けているエージェント（取り込み済みなら、そのエージェント）。
    pub(crate) fn agent_with_claude_session(&self, id: &str) -> Option<usize> {
        self.agents.iter().position(|agent| {
            agent.provider_session.as_ref().is_some_and(|session| {
                provider::ConversationSource::importable(session.kind) && session.id == id
            })
        })
    }

    /// 会話を開いたので、メモリに無ければ読み、未読を消します。
    pub(crate) fn open_agent(&mut self, index: usize) {
        self.failed_reads.remove(&self.agents[index].key);
        self.read_conversation(index);
        self.show_talk(index);
        let agent = &mut self.agents[index];
        agent.unread = false;
        agent.latest += 1;
    }

    /// エージェントの会話を、Mac の画面に出します。画面は、`shown` の場所から移っていたら従いません。
    fn select_agent(&mut self, index: usize, shown: &mut Shown) {
        self.open_agent(index);
        let agent = self.agents[index].key.clone();
        let from = shown.spot();
        shown.show_agent(&agent);
        self.effects.push(Effect::AgentSelected { agent, from });
    }

    /// もう取り込んだ会話なら、断るわけを返します（`mac` があれば、その会話を続けている今のエージェントを Mac の画面で選ぶ）。
    pub(crate) fn refuse_known_import(
        &mut self,
        id: &str,
        mac: Option<&mut Shown>,
    ) -> Option<String> {
        if let Some(index) = self.agent_with_claude_session(id) {
            if let Some(shown) = mac {
                self.select_agent(index, shown);
            }
            return Some(self.l.t("import_already"));
        }
        self.known_claude_sessions()
            .contains(id)
            .then(|| self.l.t("import_already"))
    }

    /// 「取り込む」を押した。もう一度重なりを確かめてから、会話を裏で読み始めます。
    pub(crate) fn begin_import(&mut self, dialog: &mut ImportDialog, mac: Option<&mut Shown>) {
        let from = mac.as_deref().map(|shown| Box::new(shown.spot()));
        let Some(found) = dialog.chosen().cloned() else {
            return;
        };
        if let Some(reason) = self.refuse_known_import(&found.id, mac) {
            dialog.error = Some(reason);
            return;
        }
        let Some(source) = self.import_source(&dialog.connection) else {
            dialog.error = Some(self.l.t("import_no_config"));
            return;
        };
        dialog.reading = true;
        dialog.error = None;
        let tx = self.imports.events.0.clone();
        let (connection, channel) = (dialog.connection.clone(), dialog.channel.clone());
        let generation = dialog.generation;
        self.rt.spawn(async move {
            let result = Box::new(source.read_in_background(found.path.clone()).await);
            let _ = tx.send(ImportEvent::Read {
                generation,
                connection,
                channel,
                found,
                from,
                result,
            });
            wake::wake();
        });
    }

    /// 取り込めないわけの文。
    pub(crate) fn import_error_text(&self, error: &provider::ImportError) -> String {
        // 大きさは MB で小数 1 桁（上限ちょうどを少し超えた物も「50.0 MB」と同じに見えないように）。
        let megabytes = |bytes: u64| format!("{:.1}", bytes as f64 / BYTES_PER_MB);
        match error {
            provider::ImportError::TooLarge(bytes) => self
                .l
                .t("import_too_large")
                .replace("{size}", &megabytes(*bytes))
                .replace("{max}", &megabytes(provider::MAX_TRANSCRIPT_BYTES)),
            provider::ImportError::Unreadable(reason) => {
                self.l.t("import_unreadable").replace("{error}", reason)
            }
            provider::ImportError::NoFolder => self.l.t("import_no_folder"),
            provider::ImportError::MissingFolder(path) => self
                .l
                .t("import_missing_folder")
                .replace("{path}", &path.to_string_lossy()),
        }
    }

    /// 裏の糸から届いた取り込みの結果を受け取ります（候補・読んだ会話）。
    pub(crate) fn finish_imports(&mut self, shown: &mut Shown) {
        while let Ok(event) = self.imports.events.1.try_recv() {
            match event {
                ImportEvent::Found { generation, found } => {
                    if let Some(dialog) = self.import_dialog_of(generation) {
                        if dialog
                            .selected
                            .as_ref()
                            .is_some_and(|id| !found.iter().any(|found| &found.id == id))
                        {
                            dialog.selected = None;
                        }
                        dialog.found = Some(found);
                    }
                }
                ImportEvent::Read {
                    generation,
                    connection,
                    channel,
                    found,
                    from,
                    result,
                } => {
                    let phone = (self.imports.phone.as_ref())
                        .is_some_and(|import| import.dialog.generation == generation);
                    // スマホで始めたか、読む間にユーザーがほかの場所へ移っていたら、Mac の画面で開いている会話を変えない。
                    let stayed = from.is_some_and(|from| *from == shown.spot());
                    let outcome = match *result {
                        Ok(imported) => self.create_imported_agent(
                            &connection,
                            &channel,
                            &found,
                            imported,
                            stayed.then_some(&mut *shown),
                        ),
                        Err(error) => Err(self.import_error_text(&error)),
                    };
                    // 結果を当てるのは、「取り込む」を押したダイアログ（世代が同じ）だけ。閉じた・開き直した・接続を
                    // 替えたあとに届いた結果は、今のダイアログには触れず、失敗だけをトーストで知らせる（作れたときは
                    // `create_imported_agent` が知らせている）。
                    if let (Ok(index), true) = (&outcome, phone) {
                        let made = Some(self.agents[*index].key.clone());
                        if let Some(import) = &mut self.imports.phone {
                            import.dialog.reading = false;
                            import.made = made;
                        }
                        continue;
                    }
                    let current = self.import_dialog_of(generation);
                    match (outcome, current) {
                        (Ok(_), Some(_)) => *self.imports.mac = None,
                        (Ok(_), None) => {}
                        (Err(reason), Some(dialog)) => {
                            dialog.reading = false;
                            dialog.error = Some(reason);
                        }
                        (Err(reason), None) => self.refuse(reason),
                    }
                }
            }
        }
    }

    /// 写した会話からエージェントを作り、チャンネルに入れます。`mac` があれば、Mac の画面で選びます。作る直前にも重なりを
    /// 確かめ、重なっていれば断ります。作業フォルダは会話ログの cwd、接続は探した Claude の接続で、Claude Code の会話 ID を
    /// 控えて次の依頼で `--resume` します（`runtime::run_agent` は、接続の種類・作業フォルダ・履歴の件数が合うときだけ続ける）。
    pub(crate) fn create_imported_agent(
        &mut self,
        connection: &str,
        channel: &str,
        found: &provider::FoundConversation,
        imported: provider::ImportedConversation,
        mut mac: Option<&mut Shown>,
    ) -> Result<usize, String> {
        if let Some(reason) = self.refuse_known_import(&imported.session.id, mac.as_deref_mut()) {
            return Err(reason);
        }
        let Some(channel_index) = self.channel_index(channel) else {
            return Err(self.l.t("import_channel_missing"));
        };
        let Some(profile) = self.connection_profile(connection).cloned() else {
            return Err(self.l.t("import_no_config"));
        };
        let model = imported
            .model
            .clone()
            .or_else(|| {
                (self.default_connection().map(|default| &default.id) == Some(&profile.id))
                    .then(|| self.model.trim().to_owned())
                    .filter(|model| !model.is_empty())
            })
            .unwrap_or_else(|| provider::claude_default_model().to_owned());
        let images = imported
            .rows
            .iter()
            .filter(|row| matches!(row, provider::ImportedRow::ImageSkipped))
            .count();
        let image_note = self.l.t("import_image_skipped");
        let title = imported
            .title
            .clone()
            .unwrap_or_else(|| found.title.clone());
        let skipped = imported.skipped;
        let index = self.add_agent(Some(imported.cwd.clone()), channel);
        let agent = &mut self.agents[index];
        agent.key = store::new_id();
        agent.title = Some(title.clone());
        agent.connection = Some((profile.id.clone(), model));
        agent.items = imported
            .rows
            .into_iter()
            .map(|row| match row {
                provider::ImportedRow::Entry(entry) => chat_item(entry),
                provider::ImportedRow::ImageSkipped => ChatItem::Notice {
                    text: image_note.clone(),
                    kind: NoticeKind::Info,
                },
            })
            .collect();
        agent.set_history(imported.history);
        agent.provider_session = Some(imported.session);
        // 読み込んだツールは、終わってから時間がたったものとして描く（完了の動きを出さない）。
        agent.settle_running_tools(LOADED_AT);
        self.invite(channel_index, index);
        self.save_agent(index);
        if let Some(shown) = mac {
            self.select_agent(index, shown);
        }
        self.succeed(self.l.t("import_done").replace("{title}", &title));
        if skipped > 0 {
            self.warn(
                self.l
                    .t("import_skipped_lines")
                    .replace("{n}", &skipped.to_string()),
            );
        }
        if images > 0 {
            self.warn(
                self.l
                    .t("import_images_skipped")
                    .replace("{n}", &images.to_string()),
            );
        }
        Ok(index)
    }
}

/// 取り込む会話の作業フォルダの表示（ホームの下は `~` で始める）。
pub(crate) fn import_folder(cwd: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|home| cwd.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => cwd.to_string_lossy().into_owned(),
    }
}
