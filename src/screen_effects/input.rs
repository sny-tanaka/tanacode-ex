//! 入力欄から送る側への依頼の反映。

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
        }
    }
}
