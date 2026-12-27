//! 会話の行の並び。

use super::ChatItem;
use crate::channel_counts::next_rev;
use std::{
    ops::{Index, IndexMut},
    sync::Arc,
};

/// 会話の行の並び（古い順）。行を加えるか変えるたびに番号（`rev`）が進みます。
///
/// 投稿の並び（`channel_counts::Posts`）と同じく、並びも行も `Arc` で持ちます。画面に渡した後に変えると、並びと、変えた
/// 1 行だけを複製します。`&mut` で取り出した行は、書き換えなくても複製して番号を進めます。変える行を先に探し
/// （`rposition`）、その行だけを取り出してください。すべての行を `&mut` でたどるメソッドは、全部を複製するので作りません。
pub(crate) struct ChatItems {
    rows: Arc<Vec<Arc<ChatItem>>>,
    /// 行ごとの、アプリ全体で重ならない番号（`rows` と同じ並び）。行を書き換えても変わらないので、続きが届いた後も同じ行だと
    /// 分かります。保存はしません。
    serials: Arc<Vec<u64>>,
    /// アプリ全体で重ならない番号。同じ番号なら中身も同じです。
    rev: u64,
}

impl ChatItems {
    pub(crate) fn new() -> Self {
        Self::from(Vec::new())
    }

    /// 今の番号。
    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    /// 画面に渡す分。
    pub(crate) fn share(&self) -> Arc<Vec<Arc<ChatItem>>> {
        Arc::clone(&self.rows)
    }

    /// 画面に渡す、行ごとの番号。
    pub(crate) fn serials(&self) -> Arc<Vec<u64>> {
        Arc::clone(&self.serials)
    }

    /// 画面に渡した分と同じ形の並び。
    pub(crate) fn rows(&self) -> &[Arc<ChatItem>] {
        &self.rows
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &ChatItem> + ExactSizeIterator {
        self.rows.iter().map(|row| &**row)
    }

    pub(crate) fn get(&self, at: usize) -> Option<&ChatItem> {
        self.rows.get(at).map(|row| &**row)
    }

    /// 番号 `serial` の行の今の位置。
    pub(crate) fn place_of(&self, serial: u64) -> Option<usize> {
        self.serials.iter().rposition(|held| *held == serial)
    }

    pub(crate) fn last(&self) -> Option<&ChatItem> {
        self.rows.last().map(|row| &**row)
    }

    /// `wanted` に当たる最後の行の位置。
    pub(crate) fn rposition(&self, wanted: impl FnMut(&ChatItem) -> bool) -> Option<usize> {
        self.iter().rposition(wanted)
    }

    fn changed(&mut self) -> &mut Vec<Arc<ChatItem>> {
        self.rev = next_rev();
        Arc::make_mut(&mut self.rows)
    }

    /// 変える行。画面に渡してあれば、この行だけを複製します。
    pub(crate) fn get_mut(&mut self, at: usize) -> Option<&mut ChatItem> {
        if at >= self.len() {
            return None;
        }
        self.changed().get_mut(at).map(Arc::make_mut)
    }

    /// 最後の行を、変えるために取り出します。
    pub(crate) fn last_mut(&mut self) -> Option<&mut ChatItem> {
        self.get_mut(self.len().checked_sub(1)?)
    }

    pub(crate) fn push(&mut self, item: ChatItem) {
        self.changed().push(Arc::new(item));
        Arc::make_mut(&mut self.serials).push(next_rev());
    }

    pub(crate) fn pop(&mut self) -> Option<ChatItem> {
        if self.is_empty() {
            return None;
        }
        Arc::make_mut(&mut self.serials).pop();
        self.changed().pop().map(Arc::unwrap_or_clone)
    }

    pub(crate) fn remove(&mut self, at: usize) -> ChatItem {
        Arc::make_mut(&mut self.serials).remove(at);
        Arc::unwrap_or_clone(self.changed().remove(at))
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }

    /// 前に `head` を加えます。今ある行は複製しません。
    pub(crate) fn prepend(&mut self, head: impl Iterator<Item = ChatItem>) {
        let mut rows: Vec<_> = head.map(Arc::new).collect();
        Arc::make_mut(&mut self.serials).splice(0..0, rows.iter().map(|_| next_rev()));
        rows.append(self.changed());
        *self.changed() = rows;
    }

    /// 並びの形を `[ChatItem::User(_), …]` と比べるための参照。
    #[cfg(test)]
    pub(crate) fn refs(&self) -> Vec<&ChatItem> {
        self.iter().collect()
    }

    #[cfg(test)]
    pub(crate) fn insert(&mut self, at: usize, item: ChatItem) {
        self.changed().insert(at, Arc::new(item));
        Arc::make_mut(&mut self.serials).insert(at, next_rev());
    }

    #[cfg(test)]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.changed().truncate(len);
        Arc::make_mut(&mut self.serials).truncate(len);
    }

    #[cfg(test)]
    pub(crate) fn extend(&mut self, items: impl IntoIterator<Item = ChatItem>) {
        items.into_iter().for_each(|item| self.push(item));
    }
}

impl From<Vec<ChatItem>> for ChatItems {
    fn from(items: Vec<ChatItem>) -> Self {
        items.into_iter().collect()
    }
}

impl FromIterator<ChatItem> for ChatItems {
    fn from_iter<I: IntoIterator<Item = ChatItem>>(items: I) -> Self {
        let rows: Vec<_> = items.into_iter().map(Arc::new).collect();
        Self {
            serials: Arc::new(rows.iter().map(|_| next_rev()).collect()),
            rows: Arc::new(rows),
            rev: next_rev(),
        }
    }
}

impl Index<usize> for ChatItems {
    type Output = ChatItem;

    fn index(&self, at: usize) -> &ChatItem {
        &self.rows[at]
    }
}

impl IndexMut<usize> for ChatItems {
    fn index_mut(&mut self, at: usize) -> &mut ChatItem {
        Arc::make_mut(&mut self.changed()[at])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::{Agent, ToolState},
        l10n::L10n,
        runtime::UiEvent,
        tools::ToolKind,
    };

    /// 渡した分 `shown` と違う行の位置。
    fn copied(items: &ChatItems, shown: &[Arc<ChatItem>]) -> Vec<usize> {
        let rows = items.share();
        (0..rows.len())
            .filter(|&at| shown.get(at).is_none_or(|old| !Arc::ptr_eq(old, &rows[at])))
            .collect()
    }

    fn started(id: &str) -> UiEvent {
        UiEvent::ToolStarted {
            id: id.to_owned(),
            name: "read_workspace_file".to_owned(),
            kind: ToolKind::Read,
            summary: "README.md".to_owned(),
            file: None,
            arguments: Default::default(),
        }
    }

    #[test]
    fn 渡した後に変えると_変えた_1_行だけを複製し_番号が進み_渡した分は変わらない() {
        let mut items: ChatItems = ["1", "2", "3"]
            .map(|text| ChatItem::User(text.to_owned()))
            .into_iter()
            .collect();
        let (shown, rev) = (items.share(), items.rev());
        let serials = items.serials();
        assert_eq!(items.get(1).map(said), Some("2"));
        assert_eq!(items.rev(), rev, "読むだけでは進まない");
        items[1] = ChatItem::User("変更".to_owned());
        assert_ne!(items.rev(), rev);
        assert_eq!(copied(&items, &shown), [1]);
        assert_eq!(said(&shown[1]), "2");
        assert_eq!(items.serials(), serials, "書き換えても同じ行");
        let (shown, rev) = (items.share(), items.rev());
        items.push(ChatItem::User("4".to_owned()));
        assert_ne!(items.rev(), rev);
        assert_eq!(copied(&items, &shown), [3]);
        assert_eq!(shown.len(), 3);
        // 渡していない間は複製しない。
        let mut alone = ChatItems::from(vec![ChatItem::User("1".to_owned())]);
        let before = Arc::as_ptr(&alone.rows[0]);
        alone[0] = ChatItem::User("変更".to_owned());
        assert_eq!(Arc::as_ptr(&alone.rows[0]), before);
    }

    #[test]
    fn 渡した後に前へ加えても外しても_残る行は複製せず_渡した分は変わらない() {
        let user = |text: &str| ChatItem::User(text.to_owned());
        let texts = |rows: &[Arc<ChatItem>]| -> Vec<String> {
            rows.iter().map(|row| said(row).to_owned()).collect()
        };
        let mut items = ChatItems::from(vec![user("3"), user("4")]);
        let (shown, rev) = (items.share(), items.rev());
        let serials = items.serials();
        items.prepend(["1", "2"].map(user).into_iter());
        assert_ne!(items.rev(), rev);
        assert_eq!(texts(&items.share()), ["1", "2", "3", "4"]);
        assert_eq!(texts(&shown), ["3", "4"]);
        let now = items.share();
        assert!(Arc::ptr_eq(&now[2], &shown[0]) && Arc::ptr_eq(&now[3], &shown[1]));

        let (shown, rev) = (now, items.rev());
        assert_eq!(said(&items.remove(1)), "2");
        assert_ne!(items.rev(), rev);
        let rev = items.rev();
        assert_eq!(items.pop().as_ref().map(said), Some("4"));
        assert_ne!(items.rev(), rev);
        assert_eq!(texts(&shown), ["1", "2", "3", "4"]);
        let now = items.share();
        assert_eq!(texts(&now), ["1", "3"]);
        assert!(Arc::ptr_eq(&now[0], &shown[0]) && Arc::ptr_eq(&now[1], &shown[2]));
        // 残った行の番号は変わらず、外した行の番号では見つからない。
        assert_eq!(items.serials().len(), items.len());
        assert_eq!(items.place_of(serials[0]), Some(1));
        assert_eq!(items.place_of(serials[1]), None);
        let mut empty = ChatItems::new();
        let rev = empty.rev();
        assert!(empty.pop().is_none());
        assert_eq!(empty.rev(), rev);
    }

    fn said(item: &ChatItem) -> &str {
        match item {
            ChatItem::User(text) | ChatItem::Assistant { text, .. } => text,
            _ => "",
        }
    }

    #[test]
    fn 応答とツールの出来事は_当たる行だけを複製し_何も変えない出来事では番号も進めない() {
        let l = L10n::load(true);
        let mut agent = Agent::new(1, "a".to_owned(), None);
        let finished = |id: &str| UiEvent::ToolFinished {
            id: id.to_owned(),
            output: "結果".to_owned(),
            is_error: false,
            patch: None,
        };
        let progress = |id: &str, text: &str| UiEvent::ToolProgress {
            id: id.to_owned(),
            text: text.to_owned(),
        };
        for event in [
            started("t1"),
            UiEvent::Delta("応答".to_owned()),
            started("t2"),
            UiEvent::Thinking("考え".to_owned()),
        ] {
            agent.apply(event, 1.0, &l);
        }
        assert_eq!(agent.items.len(), 4);
        for (event, changed) in [
            // 前のまとまりの 1 つが終わる。
            (finished("t1"), vec![0]),
            (progress("t2", "途中"), vec![2]),
            (progress("t2", "途中"), vec![]),
            (finished("t2"), vec![2]),
            (UiEvent::Thinking("続き".to_owned()), vec![3]),
            (UiEvent::Thinking(String::new()), vec![]),
            // 無いツールの出来事と、考えの後の空の続きは、何も変えない。
            (finished("無い"), vec![]),
            (UiEvent::Delta("\n".to_owned()), vec![]),
            // 終わったツールに遅れて届いた進み具合も同じ。
            (progress("t1", "遅れた"), vec![]),
            (UiEvent::Delta("次".to_owned()), vec![4]),
            (UiEvent::Delta("の文".to_owned()), vec![4]),
            (UiEvent::Delta(String::new()), vec![]),
        ] {
            let (shown, rev) = (agent.items.share(), agent.items.rev());
            agent.apply(event, 2.0, &l);
            assert_eq!(copied(&agent.items, &shown), changed);
            assert_eq!(agent.items.rev() != rev, !changed.is_empty());
        }
        assert_eq!(said(&agent.items[4]), "次の文");
    }

    #[test]
    fn 作業の終わりは_動いているツールのある行だけを複製する() {
        let l = L10n::load(true);
        let mut agent = Agent::new(1, "a".to_owned(), None);
        for event in [
            started("t1"),
            UiEvent::Delta("応答".to_owned()),
            started("t2"),
        ] {
            agent.apply(event, 1.0, &l);
        }
        agent.settle_running_tools(1.0);
        agent.apply(UiEvent::Delta("次".to_owned()), 2.0, &l);
        agent.apply(started("t3"), 2.0, &l);
        let shown = agent.items.share();
        agent.settle_running_tools(3.0);
        assert_eq!(copied(&agent.items, &shown), [4]);
        assert!(
            matches!(&agent.items[4], ChatItem::Tools(rows) if rows[0].state == ToolState::Failed)
        );
        let rev = agent.items.rev();
        agent.settle_running_tools(4.0);
        assert_eq!(agent.items.rev(), rev);
    }
}
