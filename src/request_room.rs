//! モデルへの頼み 1 回の大きさの、残りの量（上限は `provider::request_limit`。上限の分からない接続では数えない）。
//!
//! - 数えるのは、こちらから見える実際の大きさだけです（システムプロンプト・会話の文・ツールの定義を JSON の字にした物と、
//!   base64 にした画像・PDF）。余裕は引きません。CLI が自分で足す文は見えないので、少なめに数えることがあります
//!   （入る物を断るより、前と同じに送るほうへ倒す）。
//! - 依頼に添えた画像を中身で渡すか（`runtime::move_extra_images`）と、ツールで読んだ画像を添えるか
//!   （`read_media::Read::within`）が、これを見ます。後のほうは、こちらが頼みを組む接続だけです
//!   （`provider::tool_images`。CLI は途中で自分の会話を圧縮するので、残りが分からない）。

use crate::runtime::Message;
use std::sync::{Mutex, MutexGuard};

/// 今の頼みの上限と、使った量（バイト）。
#[derive(Clone, Copy, Debug)]
struct Used {
    limit: u64,
    bytes: u64,
}

/// エージェント 1 体の、今の頼みの残り。頼みを始めるときに [`Self::begin`] で入れ、ツールの結果のたびに足します。
#[derive(Debug, Default)]
pub(crate) struct RequestRoom(Mutex<Option<Used>>);

impl RequestRoom {
    fn used(&self) -> MutexGuard<'_, Option<Used>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 頼みを始めます（`bytes` は、始めるときの大きさ）。上限が分からなければ数えません。
    pub(crate) fn begin(&self, limit: Option<u64>, bytes: u64) {
        *self.used() = limit.map(|limit| Used { limit, bytes });
    }

    /// ツールの結果の分を足します。
    pub(crate) fn add(&self, bytes: u64) {
        if let Some(used) = self.used().as_mut() {
            used.bytes = used.bytes.saturating_add(bytes);
        }
    }

    /// 足した物を会話から外したので、その分を戻します。
    pub(crate) fn give_back(&self, bytes: u64) {
        if let Some(used) = self.used().as_mut() {
            used.bytes = used.bytes.saturating_sub(bytes);
        }
    }

    /// 残り。上限が分からなければ `None`。
    pub(crate) fn left(&self) -> Option<u64> {
        self.used()
            .map(|used| used.limit.saturating_sub(used.bytes))
    }
}

/// 文を JSON の字にしたときの大きさ。
pub(crate) fn text_bytes(text: &str) -> u64 {
    serde_json::to_string(text).map_or(text.len(), |json| json.len()) as u64
}

/// 会話の文とツールの呼び出しの大きさ（添えた物は `compact::attached_bytes`）。
pub(crate) fn history_bytes(history: &[Message]) -> u64 {
    history
        .iter()
        .map(|message| match message {
            Message::User(text) | Message::Skill { prompt: text, .. } => text_bytes(text),
            Message::Assistant { content, calls } => {
                let calls: usize = calls
                    .iter()
                    .map(|call| call.arguments.to_string().len())
                    .sum();
                text_bytes(content) + calls as u64
            }
            Message::Tool { content, .. } => text_bytes(content),
        })
        .sum()
}

/// ツールの定義の大きさ。
pub(crate) fn definitions_bytes(definitions: &[serde_json::Value]) -> u64 {
    definitions
        .iter()
        .map(|definition| definition.to_string().len() as u64)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 残りは_使った分だけ減り_上限が無ければ数えない() {
        let room = RequestRoom::default();
        room.add(10);
        assert_eq!(room.left(), None);
        room.begin(Some(100), 30);
        room.add(50);
        assert_eq!(room.left(), Some(20));
        room.add(50);
        assert_eq!(room.left(), Some(0));
        room.begin(None, 30);
        assert_eq!(room.left(), None);
    }

    #[test]
    fn 会話の大きさは_json_の字で数える() {
        assert_eq!(text_bytes("a\n\""), 7);
        let history = [
            Message::User("ab".to_owned()),
            Message::User("c".to_owned()),
        ];
        assert_eq!(history_bytes(&history), 4 + 3);
    }
}
