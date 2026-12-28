//! 設定とダイアログへの依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_settings_effect(&mut self, effect: SettingsEffect) {
        match effect {
            SettingsEffect::ConnectionAdded(id) => self.show_added_connection(&id),
            SettingsEffect::ConnectionRemoved(id) => {
                // 保存の結果を待っていれば、保存しなかった理由として届く。
                if !self.saves.waits(SaveForm::Connection)
                    && let Some(form) = &mut self.connection_form
                    && form.editing.as_ref() == Some(&id)
                {
                    form.keep_as_new(self.public.l.t("connection_gone"));
                }
            }
            SettingsEffect::TemplateDeleted(id) => {
                // 直した内容があれば閉じない（`agent_profile_dialog` が下書きとして残す）。
                let profile = self.agent_profile.as_ref();
                if profile.is_some_and(|open| open.template == id && open.editing.is_none()) {
                    self.agent_profile = None;
                }
            }
            SettingsEffect::ContextWindowChanged => {
                let window = self.snapshot().settings.context_window;
                self.context_window_input = window.map(|size| size.to_string()).unwrap_or_default();
            }
            SettingsEffect::JudgeModelChosen => self.judge_connection_pending = None,
            SettingsEffect::Saved { ticket, result } => {
                match (self.saves.finish(ticket), result) {
                    (Some(form), result) => self.show_saved(form, result),
                    // 欄を開き直していても、保存できなかったことは知らせる。
                    (None, Err(refusal)) => self.notify_error(refusal.reason),
                    (None, Ok(())) => {}
                }
            }
            SettingsEffect::ChannelRefused { ticket, problem } => match self.saves.finish(ticket) {
                Some(SaveForm::ChannelDraft) if let Some(draft) = &mut self.channel_draft => {
                    draft.problem = Some(problem);
                }
                Some(SaveForm::ChannelEdit) if let Some(edit) = &mut self.channel_edit => {
                    edit.problem = Some(problem);
                }
                _ => self.notify_error(self.public.l.t(problem)),
            },
            SettingsEffect::MemberAdded { channel, result } => {
                let adding = self.add_agents.as_mut();
                match (adding.filter(|adding| adding.channel == channel), result) {
                    // 作れなかった理由はダイアログの中だけに出す（トーストには出さない）。
                    (Some(adding), Ok(name)) => {
                        adding.added.push(name);
                        adding.error = None;
                    }
                    (Some(adding), Err(reason)) => adding.error = Some(reason),
                    (None, Ok(_)) => {}
                    (None, Err(reason)) => self.notify_error(reason),
                }
            }
            SettingsEffect::AgentRead(settings) => self.show_agent_edit(*settings),
            SettingsEffect::RemoteChanged => self.apply_remote(),
            SettingsEffect::Added(SettingList::BrowserHosts) => self.browser_host_input.clear(),
            SettingsEffect::Added(SettingList::OutputFolders) => self.output_folder_input.clear(),
            SettingsEffect::Added(SettingList::CredentialLinks) => {
                self.credential_site_input.clear();
                self.credential_link_input.clear();
            }
            SettingsEffect::Removed { text, undo } => {
                self.toasts.undoable(Icon::Trash, text, undo);
            }
        }
    }

    /// 保存の結果を欄に反映します。保存しなかったら、入力を残して理由を出します。
    fn show_saved(&mut self, form: SaveForm, result: Result<(), SaveRefusal>) {
        match (form, result) {
            (SaveForm::Connection, Ok(())) => self.connection_form = None,
            (SaveForm::Connection, Err(refusal)) => match &mut self.connection_form {
                Some(form) => {
                    if refusal.gone {
                        form.keep_as_new(refusal.reason);
                    } else {
                        form.error = Some(refusal.reason);
                        self.reveal_save_error = true;
                    }
                }
                None => self.notify_error(refusal.reason),
            },
            (SaveForm::Definition, Ok(())) => {
                let profile = self.agent_profile.take();
                // チャンネルを作るダイアログから来たなら、作った定義をマスターに選んで戻る。
                if let Some(made) = profile.and_then(|profile| profile.draft)
                    && let Some(draft) = &mut self.channel_draft
                    && draft.master.is_none()
                {
                    draft.master = Some(made.id);
                }
            }
            (SaveForm::Definition, Err(refusal)) if !refusal.gone => {
                match &mut self.agent_profile {
                    Some(profile) => {
                        profile.error = Some(refusal.reason);
                        self.reveal_save_error = true;
                    }
                    None => self.notify_error(refusal.reason),
                }
            }
            (SaveForm::Definition, Err(refusal)) => {
                let edited = self
                    .agent_profile
                    .as_mut()
                    .and_then(|profile| Some((profile.editing.take()?, profile)));
                match edited {
                    Some((edited, profile)) => profile.keep_as_new(edited, refusal.reason),
                    None => self.notify_error(refusal.reason),
                }
            }
            (SaveForm::Agent, Ok(())) => self.agent_edit = None,
            (SaveForm::Agent, Err(refusal)) if !refusal.gone => match &mut self.agent_edit {
                Some(editing) => {
                    editing.error = Some(refusal.reason);
                    self.reveal_save_error = true;
                }
                None => self.notify_error(refusal.reason),
            },
            (SaveForm::ChannelDraft, Ok(())) => self.channel_draft = None,
            (SaveForm::ChannelEdit, Ok(())) => self.channel_edit = None,
            (SaveForm::Profile, Ok(())) => self.profile = None,
            (SaveForm::ProfilePage, Ok(())) => {}
            (
                SaveForm::Agent
                | SaveForm::ChannelDraft
                | SaveForm::ChannelEdit
                | SaveForm::Profile,
                Err(refusal),
            ) => self.notify_error(refusal.reason),
            (SaveForm::ProfilePage, Err(refusal)) => {
                self.unsaved_name.clone_from(&self.settings_profile);
                self.notify_error(refusal.reason);
            }
        }
    }
}
