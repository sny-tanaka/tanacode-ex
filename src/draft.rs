//! チャンネルとスレッドの下書き。`app` の子のモジュールで、鍵は入力欄の
//! 場所（`composer::ComposerKey` の `Channel`・`Thread`）です。
//!
//! 画面の入力欄の文は、チャンネル直下の欄とスレッドの欄の 2 つ（`channel_input`・`thread_input`）だけです。
//! 見ている場所が変わったら、欄の文を前の場所の下書きとしてしまい、新しい場所の下書きを欄に出します
//! （`Drafts::switch`）。空になった下書きは消します。添えた画像と貼り付けのチップは、もとから場所ごとに分けて
//! 画面が持っています。下書きはデータベースの `drafts` に、文・画像（置き場のファイルの名前）・チップを置き、
//! 起動し直しても残します。保存の名前（`channel`・`thread`）への変換は、ここの `storage_kind`・`from_storage` だけです。

use super::composer::ComposerKey;
use crate::core::Returned;
use std::collections::HashMap;

/// 保存するときの場所の種類の名前（データベースの `drafts.kind`）。判定は `ComposerKey` でし、名前は保存のためだけ。
pub(super) const KIND_CHANNEL: &str = "channel";
pub(super) const KIND_THREAD: &str = "thread";

/// 打つのが止まってから、欄の書きかけをデータベースに書くまでの秒（打つ字ごとには書かない）。
pub(super) const SAVE_DELAY: f64 = 1.0;

/// 場所を、保存の種類と ID にします（エージェントの欄は下書きにしない）。
pub(super) fn storage_kind(key: &ComposerKey) -> Option<(&'static str, &str)> {
    match key {
        ComposerKey::Channel(id) => Some((KIND_CHANNEL, id)),
        ComposerKey::Thread(id) => Some((KIND_THREAD, id)),
        ComposerKey::Agent(_) => None,
    }
}

/// 保存の種類と ID から場所に戻します（知らない種類は `None`）。
pub(super) fn from_storage(kind: &str, id: String) -> Option<ComposerKey> {
    match kind {
        KIND_CHANNEL => Some(ComposerKey::Channel(id)),
        KIND_THREAD => Some(ComposerKey::Thread(id)),
        _ => None,
    }
}

/// 入力欄の列（チャンネル直下の欄か、スレッドの欄か）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Column {
    Channel,
    Thread,
}

/// 下書きの置き場と、いま欄に出している場所。
#[derive(Default)]
pub(super) struct Drafts {
    /// しまってある下書きの文（欄に出していない場所の物）。空の物は持たない。
    stored: HashMap<ComposerKey, String>,
    /// 場所が属するチャンネルの ID（チャンネルを消すときに、その中のスレッドの下書きも消すため）。
    channels: HashMap<ComposerKey, String>,
    /// いまチャンネル直下の欄・スレッドの欄に出している場所。
    channel: Option<ComposerKey>,
    thread: Option<ComposerKey>,
    /// しまってある物が、保存したあとに変わったか。
    pub(super) dirty: bool,
}

impl Drafts {
    /// 保存から読んだ下書き（場所・属するチャンネル・文）で始めます。
    pub(super) fn with(stored: impl IntoIterator<Item = (ComposerKey, String, String)>) -> Self {
        let mut drafts = Self::default();
        for (key, channel, text) in stored {
            drafts.channels.insert(key.clone(), channel);
            if !text.trim().is_empty() {
                drafts.stored.insert(key, text);
            }
        }
        drafts
    }

    /// 列（`column`）の欄に出す場所を `key`（属するチャンネルの ID と組）にします。前の場所と違えば、欄の文
    /// （`buffer`）を前の場所の下書きとしてしまい、新しい場所の下書きを欄に出します。まだどの場所も出して
    /// いなければ、欄の文は新しい場所の物とみなし、しまってある下書きがあれば後ろに改行で足します（どちらも捨て
    /// ない。予約を取り消して入力欄に戻すときと同じ形）。場所を変えたら真。
    pub(super) fn switch(
        &mut self,
        column: Column,
        key: Option<(ComposerKey, String)>,
        buffer: &mut String,
    ) -> bool {
        let next = key.as_ref().map(|(key, _)| key.clone());
        let current = match column {
            Column::Channel => &mut self.channel,
            Column::Thread => &mut self.thread,
        };
        if *current == next {
            return false;
        }
        let previous = std::mem::replace(current, next.clone());
        if let Some((key, channel)) = &key {
            self.channels.insert(key.clone(), channel.clone());
        }
        match previous {
            Some(previous) => {
                let text = std::mem::take(buffer);
                if text.trim().is_empty() {
                    self.dirty |= self.stored.remove(&previous).is_some();
                } else {
                    self.stored.insert(previous, text);
                    self.dirty = true;
                }
                if let Some(text) = next.as_ref().and_then(|key| self.stored.remove(key)) {
                    *buffer = text;
                    self.dirty = true;
                }
            }
            None => {
                if let Some(text) = next.as_ref().and_then(|key| self.stored.remove(key)) {
                    append(buffer, &text);
                    self.dirty = true;
                }
            }
        }
        true
    }

    /// 文のある下書き（しまってある物と、欄に出している文）。場所・属するチャンネル・文。
    pub(super) fn texts(
        &self,
        channel_input: &str,
        thread_input: &str,
    ) -> Vec<(ComposerKey, String)> {
        let mut all: HashMap<ComposerKey, String> = self.stored.clone();
        for (key, text) in [(&self.channel, channel_input), (&self.thread, thread_input)] {
            if let Some(key) = key
                && !text.trim().is_empty()
            {
                all.insert(key.clone(), text.to_owned());
            }
        }
        all.into_iter().collect()
    }

    /// いまチャンネル直下の欄・スレッドの欄に出している場所。
    pub(super) fn shown(&self) -> (Option<&ComposerKey>, Option<&ComposerKey>) {
        (self.channel.as_ref(), self.thread.as_ref())
    }

    /// 場所が属するチャンネルの ID（覚えていなければ `None`）。
    pub(super) fn channel_of(&self, key: &ComposerKey) -> Option<&str> {
        self.channels.get(key).map(String::as_str)
    }

    /// チャンネル `channel` の、文の下書きをしまってあるスレッドの根（窓の遠い所を捨てるときに残す。欄に出して
    /// いるスレッドは開いているスレッドなので、別に残る）。
    pub(super) fn thread_roots(&self, channel: &str) -> Vec<&str> {
        self.stored
            .keys()
            .filter_map(|key| match key {
                ComposerKey::Thread(root) if self.channel_of(key) == Some(channel) => {
                    Some(root.as_str())
                }
                _ => None,
            })
            .collect()
    }

    /// `key` の場所に文の下書きがあるか（欄に出している文も含める）。
    pub(super) fn has_text(
        &self,
        key: &ComposerKey,
        channel_input: &str,
        thread_input: &str,
    ) -> bool {
        self.stored.contains_key(key)
            || [(&self.channel, channel_input), (&self.thread, thread_input)]
                .into_iter()
                .any(|(shown, text)| shown.as_ref() == Some(key) && !text.trim().is_empty())
    }

    /// チャンネル（ID）を本当に消したので、そのチャンネルとその中のスレッドの下書きを忘れます。忘れた場所を返します
    /// （画面が、その場所の画像とチップも捨てる）。
    pub(super) fn forget_channel(&mut self, channel: &str) -> Vec<ComposerKey> {
        let keys: Vec<ComposerKey> = self
            .channels
            .iter()
            .filter(|(_, owner)| owner.as_str() == channel)
            .map(|(key, _)| key.clone())
            .collect();
        for key in &keys {
            self.channels.remove(key);
            self.dirty |= self.stored.remove(key).is_some();
        }
        keys
    }

    /// 欄に出していない場所の下書きの後ろに文を足します。`channel` は属するチャンネルの ID。足す前が空だったら真。
    pub(super) fn add(&mut self, key: &ComposerKey, channel: Option<String>, text: &str) -> bool {
        self.put(key, channel, text, Returned::Back)
    }

    /// 欄に出していない場所の下書きの、前か後ろに文を足します。足す前が空だったら真。
    pub(super) fn put(
        &mut self,
        key: &ComposerKey,
        channel: Option<String>,
        text: &str,
        at: Returned,
    ) -> bool {
        if let Some(channel) = channel {
            self.channels.insert(key.clone(), channel);
        }
        let mut stored = self.stored.remove(key).unwrap_or_default();
        let fresh = stored.trim().is_empty();
        put(&mut stored, text, at);
        // 添付だけを戻したときに、空の下書きを作らない。
        if !stored.trim().is_empty() {
            self.stored.insert(key.clone(), stored);
        }
        self.dirty = true;
        fresh
    }

    /// 場所の文の下書きを忘れます（送って欄が空になったとき）。
    pub(super) fn forget(&mut self, key: &ComposerKey) {
        self.dirty |= self.stored.remove(key).is_some();
    }
}

/// 欄の文の後ろに、改行で `text` を足します（欄が空なら置く）。予約を取り消したときと、下書きを戻したときの形。
pub(super) fn append(input: &mut String, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    if input.trim().is_empty() {
        *input = text.to_owned();
    } else {
        let kept = input.trim_end().len();
        input.truncate(kept);
        input.push('\n');
        input.push_str(text);
    }
}

/// 欄の文の前か後ろに、改行を挟んで `text` を足します（欄が空なら置く）。
pub(super) fn put(input: &mut String, text: &str, at: Returned) {
    match at {
        Returned::Back => append(input, text),
        Returned::Front if text.trim().is_empty() => {}
        Returned::Front => {
            let written = std::mem::replace(input, text.to_owned());
            append(input, &written);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(id: &str) -> Option<(ComposerKey, String)> {
        Some((ComposerKey::Channel(id.to_owned()), id.to_owned()))
    }

    fn key(id: &str) -> ComposerKey {
        ComposerKey::Channel(id.to_owned())
    }

    #[test]
    fn 場所を移ると書きかけをしまい_戻ると出す_空の書きかけは残さない() {
        let mut drafts = Drafts::default();
        let mut input = String::new();
        input.push_str("書きかけ A");
        assert!(drafts.switch(Column::Channel, channel("a"), &mut input));
        assert_eq!(input, "書きかけ A");
        assert!(!drafts.switch(Column::Channel, channel("a"), &mut input));
        drafts.switch(Column::Channel, channel("b"), &mut input);
        assert_eq!(input, "");
        assert!(drafts.has_text(&key("a"), &input, ""));
        assert!(!drafts.has_text(&key("b"), &input, ""));
        input.push_str("書きかけ B");
        drafts.switch(Column::Channel, channel("a"), &mut input);
        assert_eq!(input, "書きかけ A");
        let mut texts = drafts.texts(&input, "");
        texts.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            texts,
            [
                (key("a"), "書きかけ A".to_owned()),
                (key("b"), "書きかけ B".to_owned()),
            ]
        );
        input.clear();
        drafts.switch(Column::Channel, None, &mut input);
        assert!(!drafts.has_text(&key("a"), &input, ""));
        assert!(drafts.dirty);
    }

    #[test]
    fn 最初に出す前の欄の文と_しまってあった下書きは_どちらも捨てずに後ろに足す() {
        let mut drafts = Drafts::with([(key("a"), "a".to_owned(), "前の書きかけ".to_owned())]);
        let mut input = "起動してすぐ打った文".to_owned();
        drafts.switch(Column::Channel, channel("a"), &mut input);
        assert_eq!(input, "起動してすぐ打った文\n前の書きかけ");
    }

    #[test]
    fn チャンネルを消すと_その中のスレッドの下書きも忘れる() {
        let thread = |root: &str, owner: &str| {
            Some((ComposerKey::Thread(root.to_owned()), owner.to_owned()))
        };
        let mut drafts = Drafts::with([
            (key("gone"), "gone".to_owned(), "直下".to_owned()),
            (key("kept"), "kept".to_owned(), "残る".to_owned()),
        ]);
        let mut input = String::new();
        drafts.switch(Column::Thread, thread("r-1", "gone"), &mut input);
        input.push_str("返信");
        drafts.switch(Column::Thread, thread("r-2", "kept"), &mut input);
        assert_eq!(
            drafts.channel_of(&ComposerKey::Thread("r-1".to_owned())),
            Some("gone")
        );
        let mut forgotten = drafts.forget_channel("gone");
        forgotten.sort_by_key(|key| format!("{key:?}"));
        assert_eq!(
            forgotten,
            [key("gone"), ComposerKey::Thread("r-1".to_owned())]
        );
        let texts: Vec<String> = drafts
            .texts("", "")
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        assert_eq!(texts, ["残る"]);
    }

    #[test]
    fn 保存の名前は一か所で変換し_知らない種類とエージェントの欄は下書きにしない() {
        let thread = ComposerKey::Thread("root".to_owned());
        let (kind, id) = storage_kind(&thread).unwrap();
        assert_eq!(kind, KIND_THREAD);
        assert_eq!(from_storage(kind, id.to_owned()), Some(thread));
        assert_eq!(from_storage(KIND_CHANNEL, "c".to_owned()), Some(key("c")));
        assert_eq!(from_storage("later", "x".to_owned()), None);
        assert_eq!(storage_kind(&ComposerKey::Agent("s".to_owned())), None);
        let mut input = "a".to_owned();
        append(&mut input, "");
        append(&mut input, "b");
        assert_eq!(input, "a\nb");
    }
}
