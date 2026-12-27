//! 一覧と受信箱、エディタ、ターミナル、ブラウザへの依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_lists_effect(&mut self, effect: ListsEffect) {
        match effect {
            ListsEffect::BrowserAsked { agent } => {
                // 右の枠は、選んでいるセッションのもの。
                if self.core.agent_index(&agent) == Some(self.current()) {
                    self.tab = WorkbenchTab::Browser;
                }
            }
            ListsEffect::FilesChanged { folder, change } => self.files_changed(folder, &change),
        }
    }
}
