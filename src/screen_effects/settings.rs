//! 設定とダイアログへの依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_settings_effect(&mut self, effect: SettingsEffect) {
        match effect {
            SettingsEffect::ConnectionAdded(id) => self.show_added_connection(&id),
            SettingsEffect::ConnectionRemoved(id) => {
                let form = self.connection_form.as_ref();
                if form.and_then(|form| form.editing.as_ref()) == Some(&id) {
                    self.connection_form = None;
                }
            }
            SettingsEffect::TemplateDeleted(id) => {
                let profile = self.agent_profile.as_ref();
                if profile.is_some_and(|profile| profile.template == id) {
                    self.agent_profile = None;
                }
            }
            SettingsEffect::ContextWindowChanged => {
                let window = self.core.settings.context_window;
                self.context_window_input = window.map(|size| size.to_string()).unwrap_or_default();
            }
            SettingsEffect::JudgeModelChosen => self.judge_connection_pending = None,
        }
    }
}
