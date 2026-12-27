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
