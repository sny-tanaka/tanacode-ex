//! チャンネルとスレッドへの依頼の反映。

use crate::app::composer::ComposerKey;
use crate::app::*;

impl TanacodeApp {
    pub(crate) fn show_channels_effect(&mut self, effect: ChannelsEffect) {
        match effect {
            ChannelsEffect::PostDeleted(post) => self.forget_deleted_post(&post),
            ChannelsEffect::PostEdited(post) => {
                self.editing_post.take_if(|editing| *editing == post);
            }
            ChannelsEffect::InputTaken(place) => match place {
                InputPlace::Channel(id) => self.sent_draft(&ComposerKey::Channel(id)),
                InputPlace::Thread { root, .. } => self.sent_draft(&ComposerKey::Thread(root)),
                InputPlace::Agent(_) => {}
            },
            ChannelsEffect::ThreadNamed { root, saved } => self.thread_named(&root, saved),
            ChannelsEffect::StampAdded(name) => {
                if let Some(draft) = &mut self.stamp_window
                    && draft.name.trim() == name
                {
                    *draft = StampDraft::default();
                }
            }
            ChannelsEffect::RangeChanged {
                channel,
                widened,
                thread,
            } => self.range_changed(&channel, widened, thread),
            ChannelsEffect::WidenFailed { channel, reason } => {
                let mut channels = self.public.channels.iter();
                if let Some(index) = channels.position(|held| held.id == channel) {
                    self.widen_failed(index, reason);
                }
            }
        }
    }

    /// 名前を保存できたら欄を閉じます。できなければ、もう一度決められるよう、打った文を残してフォーカスを戻します。
    fn thread_named(&mut self, root: &str, saved: bool) {
        self.naming_thread
            .take_if(|naming| saved && naming.saving && naming.root == root);
        if let Some(naming) = self
            .naming_thread
            .as_mut()
            .filter(|naming| naming.root == root)
        {
            naming.saving = false;
            naming.focused = false;
        }
    }

    /// メモリに持つ範囲が変わったチャンネルを、見ている投稿に合わせ直します。
    fn range_changed(
        &mut self,
        channel: &str,
        widened: bool,
        thread: Option<(String, Option<String>)>,
    ) {
        // 足した行の高さの分だけ、見ている物が動かないように合わせ直す（飛ぶ先へ送るときは送る道が決める）。この後に届く
        // `WidenFailed` は送る先を外すことがあるので、必ずその前に決める。
        if !widened || self.scroll_to_post.is_none() {
            self.anchor_to_top(channel);
        }
        // 範囲より前の空け場所の高さは、次に描くときに決め直す。
        self.spacer_heights.remove(channel);
        if self.range_asked.as_deref() == Some(channel) {
            self.range_asked = None;
        }
        // 根が範囲より前だったスレッドの未読の線は、広げたあとに決める。
        if let Some((root, unread)) = thread
            && self.open_channel() == Some(channel)
            && self.open_thread.as_ref() == Some(&root)
            && self.pending_thread_line.as_ref() == Some(&root)
        {
            self.thread_line = UnreadLine::at(&root, unread);
            self.pending_thread_line = None;
        }
    }
}
