//! 設定とダイアログへの依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_settings_effect(&mut self, effect: SettingsEffect) {
        match effect {
            SettingsEffect::ConnectionAdded(id) => self.show_added_connection(&id),
            SettingsEffect::ConnectionRemoved(id) => {
                // 保存の結果を待っている入力は残す（「削除されています」と返ってくる）。
                let form = self.connection_form.as_ref();
                let form = form.filter(|_| !self.saves.waits(SaveForm::Connection));
                if form.and_then(|form| form.editing.as_ref()) == Some(&id) {
                    self.connection_form = None;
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
                if let Some(form) = self.saves.finish(ticket) {
                    self.show_saved(form, result);
                }
            }
            SettingsEffect::RemoteChanged => self.apply_remote(),
        }
    }

    /// 保存の結果を欄に反映します。保存しなかったら、入力を残して理由を出します。
    fn show_saved(&mut self, form: SaveForm, result: Result<(), SaveRefusal>) {
        match (form, result) {
            (SaveForm::Connection, Ok(())) => self.connection_form = None,
            (SaveForm::Connection, Err(refusal)) => match &mut self.connection_form {
                Some(form) => {
                    if refusal.gone {
                        // もう一度保存すると、新しい接続として追加する。
                        form.editing = None;
                    }
                    form.error = Some(refusal.reason);
                }
                None => self.notify_error(refusal.reason),
            },
            _ => {}
        }
    }
}
