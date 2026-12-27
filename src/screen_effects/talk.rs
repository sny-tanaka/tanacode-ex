//! 会話を読む側への依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_talk_effect(&mut self, effect: TalkEffect) {
        match effect {
            TalkEffect::CardAnswered(post) => {
                self.card_forms.borrow_mut().remove(&post);
            }
            TalkEffect::ItemNamed { agent, id, named } => {
                let quote = self
                    .quotes
                    .get_mut(&composer::ComposerKey::Agent(agent.clone()));
                if let Some(quote) = quote.filter(|quote| quote.post == id) {
                    quote.post.clone_from(&named);
                }
                let menu = &mut self.agent_views.of_mut(&agent).menu_item;
                if let Some((item, _)) = menu.as_mut().filter(|(item, _)| *item == id) {
                    *item = named;
                }
            }
        }
    }
}
