//! 会話を読む側への依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_talk_effect(&mut self, effect: TalkEffect) {
        match effect {
            TalkEffect::CardAnswered(post) => {
                self.card_forms.borrow_mut().remove(&post);
            }
            TalkEffect::Renamed(agent) => {
                let renaming = self.renaming.as_ref().map(|(index, _)| *index);
                if renaming.and_then(|index| self.agent_key(index)).as_ref() == Some(&agent) {
                    self.renaming = None;
                }
            }
            TalkEffect::Exported { name, html } => {
                // 待つ間にダイアログを閉じていたら、保存先を聞かない。
                if self.exporting.is_some() {
                    self.pick_export(name, html);
                }
            }
        }
    }
}
