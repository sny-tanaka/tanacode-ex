//! 入力欄から送る側への依頼の反映。

use crate::app::composer::ComposerKey;
use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_input_effect(&mut self, effect: InputEffect) {
        match effect {
            InputEffect::Sent(place) => {
                let (key, _) = input_key(place);
                // 断られた物は、戻したときに外して保存してある。
                if self.in_flight.remove(&key).is_some() && !matches!(key, ComposerKey::Agent(_)) {
                    self.save_drafts();
                }
            }
            InputEffect::Waiting { agent } => {
                let rest = self.rest_of_input(&ComposerKey::Agent(agent.clone()));
                let view = self.agent_views.of_mut(&agent);
                let body = view.input.clone();
                view.waiting_prompt = Some(WaitingPrompt { body, rest });
            }
            InputEffect::WaitEnded { agent, sent } => {
                let view = self.agent_views.of_mut(&agent);
                let waiting = view.waiting_prompt.take();
                // 送り直すのと同時に書き換えた文は、残す。
                if sent && waiting.is_some_and(|waiting| waiting.body == view.input) {
                    view.input.clear();
                    self.clear_attachments(&ComposerKey::Agent(agent));
                }
            }
            InputEffect::OpenExport { agent } => {
                let agents = &self.snapshot().agents;
                if let Some(index) = agents.iter().position(|head| head.key == agent) {
                    self.open_export(index);
                }
            }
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
        let (key, channel) = input_key(place);
        if at == Returned::Front {
            // 断られた。欄に戻すので、二重に保存しないよう控えを外す。
            self.in_flight.remove(&key);
        }
        self.put_input(&key, channel, (&text, inserted), at);
        if let Some(quote) = quote {
            self.quotes.entry(key.clone()).or_insert(quote);
        }
        let items = match files {
            ReturnedFiles::Stored { names, image_names } => {
                let (items, copies) = self.open_stored(&names, &image_names);
                self.keep_copies(&key, copies);
                items
            }
            ReturnedFiles::Held(items) => items,
        };
        // 返事を待つ間に添付が増えていても、失わないよう、数の上限を超えて戻す。
        put_all(&mut self.pastes, &key, pastes, at);
        put_all(&mut self.attachments, &key, items, at);
        if !matches!(key, ComposerKey::Agent(_)) {
            self.save_drafts();
        }
    }
}

/// 入力欄の場所と、属するチャンネルの ID（1 対 1 の会話には無い）。
fn input_key(place: InputPlace) -> (ComposerKey, Option<String>) {
    match place {
        InputPlace::Agent(agent) => (ComposerKey::Agent(agent), None),
        InputPlace::Channel(id) => (ComposerKey::Channel(id.clone()), Some(id)),
        InputPlace::Thread { channel, root } => (ComposerKey::Thread(root), Some(channel)),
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
