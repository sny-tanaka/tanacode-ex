//! 設定とダイアログからの操作。

use crate::{
    core::{Core, Failure, Shown},
    store::StoredTemplate,
};

#[derive(Debug)]
pub(crate) enum SettingsCommand {
    /// エージェント定義を保存する（同じ ID なら置き換える）。
    SaveTemplate(Box<StoredTemplate>),
    DeleteTemplate {
        id: String,
    },
}

impl Core {
    pub(super) fn run_settings(
        &mut self,
        command: SettingsCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            SettingsCommand::SaveTemplate(template) => self.save_template(*template),
            SettingsCommand::DeleteTemplate { id } => self.delete_template(&id),
        }
    }
}
