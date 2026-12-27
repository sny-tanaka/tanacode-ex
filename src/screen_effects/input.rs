//! 入力欄から送る側への依頼の反映。

use crate::app::composer::ComposerKey;
use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_input_effect(&mut self, effect: InputEffect) {
        match effect {
            InputEffect::McpConnected { agent, wait } => self.mcp_connected(&agent, wait),
            InputEffect::ScheduleChanged(ScheduleChange::None) => {}
            InputEffect::ScheduleChanged(ScheduleChange::All) => self.schedule_texts.clear(),
            InputEffect::ScheduleChanged(ScheduleChange::Ids(ids)) => {
                self.schedule_texts.retain(|id, _| !ids.contains(id));
            }
            InputEffect::Return(returned) => self.return_input(*returned),
        }
    }

    /// 取り消した物か断った物を、欄か下書きに戻します。コアには残っていないので、続けて下書きに保存します。1 対 1 の会話の
    /// 欄は下書きに保存しないので、画面で持つだけです。
    fn return_input(&mut self, returned: ReturnedInput) {
        let ReturnedInput {
            place,
            at,
            text,
            inserted,
            pastes,
            files,
            quote,
        } = returned;
        let (key, channel) = match place {
            InputPlace::Agent(agent) => (ComposerKey::Agent(agent), None),
            InputPlace::Channel(id) => (ComposerKey::Channel(id.clone()), Some(id)),
            InputPlace::Thread { channel, root } => (ComposerKey::Thread(root), Some(channel)),
        };
        let stored = channel.is_some();
        self.put_input(&key, channel, (&text, inserted), at);
        if let Some(quote) = quote {
            self.quotes.entry(key.clone()).or_insert(quote);
        }
        let (items, copies) = match files {
            ReturnedFiles::Stored { names, image_names } => {
                let (items, copies) = self.open_stored(&names, &image_names);
                (items, Some(copies))
            }
            ReturnedFiles::Held(items) => (items, None),
        };
        // 返事を待つ間に添付が増えていても、失わないよう、数の上限を超えて戻す。
        put_all(&mut self.pastes, &key, pastes, at);
        put_all(&mut self.attachments, &key, items, at);
        let saved = !stored || self.try_save_drafts();
        // 画像の写しは、下書きに保存できてから消す。
        if let Some(copies) = copies.filter(|_| saved) {
            copies.remove();
        }
    }
}

/// 欄（`key`）の並びの、前か後ろに足します。
fn put_all<T>(
    lists: &mut HashMap<ComposerKey, Vec<T>>,
    key: &ComposerKey,
    mut added: Vec<T>,
    at: Returned,
) {
    if added.is_empty() {
        return;
    }
    let list = lists.entry(key.clone()).or_default();
    match at {
        Returned::Front => {
            added.append(list);
            *list = added;
        }
        Returned::Back => list.append(&mut added),
    }
}
