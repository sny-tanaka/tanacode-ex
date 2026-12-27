//! チャンネルとスレッドへの依頼の反映。

use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_channels_effect(&mut self, effect: ChannelsEffect) {
        match effect {
            ChannelsEffect::PostDeleted(post) => self.forget_deleted_post(&post),
            ChannelsEffect::WidenFailed { channel, reason } => {
                if let Some(index) = self.core.channel_index(&channel) {
                    self.widen_failed(index, reason);
                }
            }
        }
    }
}
