//! 一覧と受信箱、エディタ、ターミナル、ブラウザへの依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_lists_effect(&mut self, effect: ListsEffect) {
        match effect {
            ListsEffect::BrowserAsked { agent } => {
                // 右のブラウザは、選んでいるエージェントの物。届くまでに別の場所へ移っていたら、タブを切り替えない。
                if self.current_agent() == Some(agent.as_str()) {
                    self.tab = WorkbenchTab::Browser;
                }
            }
            ListsEffect::ReviewCommentRemoved {
                agent,
                comment,
                position,
            } => self.toasts.undoable(
                Icon::Trash,
                self.public.l.t("review_comment_removed"),
                UndoAction::RemovedReviewComment {
                    agent,
                    comment,
                    position,
                },
            ),
            ListsEffect::FilesChanged { folder, change } => self.files_changed(folder, &change),
        }
    }
}
