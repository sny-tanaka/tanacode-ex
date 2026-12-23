//! 後で見る。人が投稿に「後で見る」の印を付け、受信箱の「後で」に並べます。
//! 「あとで知らせる」で時刻を入れると、その時刻に右下の知らせ（と、ほかのアプリを見ていれば OS の通知）で
//! 知らせます。済んだ物は「済み」にして下にまとめ、要らなくなったら外します。
//!
//! 印はデータベースの `saved_posts` に 1 投稿 1 行で置き、起動し直しても残します。投稿の中身は持たず、投稿の ID と
//! 属するチャンネルの ID だけを持ちます（本文は画面がチャンネルから引く。チャンネルを消したら、その印も消す）。

/// 後で見る投稿 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedPost {
    /// 投稿の ID。
    pub post: String,
    /// 投稿のあるチャンネルの ID。
    pub channel: String,
    /// 印を付けた時刻（UNIX 秒）。並びに使う。
    pub saved_at: u64,
    /// 知らせる時刻（UNIX 秒）。知らせないなら `None`。
    pub remind_at: Option<u64>,
    /// `remind_at` で、もう知らせた。
    pub notified: bool,
    /// 済みにした時刻（UNIX 秒）。まだなら `None`。
    pub done_at: Option<u64>,
}

impl SavedPost {
    /// まだ知らせていない、これから来る知らせの時刻。
    pub(crate) fn pending_remind(&self) -> Option<u64> {
        self.remind_at
            .filter(|_| !self.notified && self.done_at.is_none())
    }
}

/// 後で見る投稿の一覧。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Saved {
    items: Vec<SavedPost>,
}

impl Saved {
    /// 保存から読んだ物で始めます。
    pub(crate) fn with(items: Vec<SavedPost>) -> Self {
        Self { items }
    }

    /// すべて（保存に書くため）。
    pub(crate) fn all(&self) -> &[SavedPost] {
        &self.items
    }

    /// 投稿の印（無ければ `None`）。
    pub(crate) fn get(&self, post: &str) -> Option<&SavedPost> {
        self.items.iter().find(|item| item.post == post)
    }

    /// まだ済んでいない「後で見る」の印があるか（投稿のメニューの「後で見る」と「外す」の出し分け）。
    pub(crate) fn is_open(&self, post: &str) -> bool {
        self.get(post).is_some_and(|item| item.done_at.is_none())
    }

    /// 投稿に「後で見る」の印を付けます。済みにした物なら、済みを外して戻します。
    pub(crate) fn save(&mut self, post: &str, channel: &str, now: u64) {
        match self.items.iter_mut().find(|item| item.post == post) {
            Some(item) => item.done_at = None,
            None => self.items.push(SavedPost {
                post: post.to_owned(),
                channel: channel.to_owned(),
                saved_at: now,
                remind_at: None,
                notified: false,
                done_at: None,
            }),
        }
    }

    /// 印を付け（まだなら）、`at` に知らせるようにします。前の時刻は置き換えます。
    pub(crate) fn remind(&mut self, post: &str, channel: &str, at: u64, now: u64) {
        self.save(post, channel, now);
        if let Some(item) = self.items.iter_mut().find(|item| item.post == post) {
            item.remind_at = Some(at);
            item.notified = false;
        }
    }

    /// 知らせる時刻を取り消します（印は残す）。
    pub(crate) fn cancel_remind(&mut self, post: &str) {
        if let Some(item) = self.items.iter_mut().find(|item| item.post == post) {
            item.remind_at = None;
            item.notified = false;
        }
    }

    /// 済みにします（済んでいる間は知らせない）。もう過ぎた知らせの時刻は、知らせたことにします（「済みを戻す」で、
    /// 過ぎた古い時刻の知らせがいきなり出ないように）。時刻がまだ先の物は残し、戻したらその時刻に知らせます。
    pub(crate) fn done(&mut self, post: &str, now: u64) {
        if let Some(item) = self.items.iter_mut().find(|item| item.post == post) {
            item.done_at = Some(now);
            if item.remind_at.is_some_and(|at| at <= now) {
                item.notified = true;
            }
        }
    }

    /// 残っている投稿（`live` が真の ID）の印だけを残します（起動したときの孤児の片付け）。外したら真。
    pub(crate) fn retain_posts(&mut self, live: impl Fn(&str) -> bool) -> bool {
        let before = self.items.len();
        self.items.retain(|item| live(&item.post));
        self.items.len() != before
    }

    /// 印を外します。外したら真。
    pub(crate) fn remove(&mut self, post: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.post != post);
        self.items.len() != before
    }

    /// チャンネル（ID）を本当に消したので、その中の投稿の印を外します。外したら真。
    pub(crate) fn forget_channel(&mut self, channel: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.channel != channel);
        self.items.len() != before
    }

    /// 時刻（`now`）が来た知らせを、知らせたことにして返します（知らせるのは 1 回だけ）。開いていないチャンネル
    /// （`open` が偽。アーカイブ中や「元に戻す」の間）の物は、知らせたことにせず残し、戻したあとの見回りで知らせます
    /// （予約した投稿と同じ扱い）。
    pub(crate) fn take_due(&mut self, now: u64, open: impl Fn(&str) -> bool) -> Vec<SavedPost> {
        let mut due = Vec::new();
        for item in &mut self.items {
            if item.pending_remind().is_some_and(|at| at <= now) && open(&item.channel) {
                item.notified = true;
                due.push(item.clone());
            }
        }
        due
    }

    /// 開いているチャンネル（`open` が真）の、いちばん早い、これから来る知らせの時刻（描き直しを頼むため。
    /// アーカイブ中の過ぎた時刻で、見回りが過去にならないよう外す）。
    pub(crate) fn next_remind(&self, open: impl Fn(&str) -> bool) -> Option<u64> {
        self.items
            .iter()
            .filter(|item| open(&item.channel))
            .filter_map(SavedPost::pending_remind)
            .min()
    }

    /// 受信箱の「後で」に並べる順: 済んでいない物を先に、その中は知らせる時刻の近い物（時刻の無い物は後）、
    /// 次に新しく印を付けた順。済んだ物はそのあとに、新しく済んだ順。
    pub(crate) fn ordered(&self) -> Vec<&SavedPost> {
        let mut items: Vec<&SavedPost> = self.items.iter().collect();
        items.sort_by(|a, b| {
            let done = |item: &SavedPost| item.done_at.is_some();
            done(a)
                .cmp(&done(b))
                .then_with(|| match (a.done_at, b.done_at) {
                    (Some(x), Some(y)) => y.cmp(&x),
                    _ => {
                        let remind = |item: &SavedPost| item.pending_remind().unwrap_or(u64::MAX);
                        remind(a).cmp(&remind(b)).then(b.saved_at.cmp(&a.saved_at))
                    }
                })
        });
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 印を付けると開いた物になり_済みにして付け直すと戻る() {
        let mut saved = Saved::default();
        saved.save("p1", "c1", 10);
        assert!(saved.is_open("p1"));
        saved.done("p1", 20);
        assert!(!saved.is_open("p1"));
        assert!(saved.get("p1").is_some());
        saved.save("p1", "c1", 30);
        assert!(saved.is_open("p1"));
        // 付け直しても、1 行のまま（最初に付けた時刻を保つ）
        assert_eq!(saved.all().len(), 1);
        assert_eq!(saved.all()[0].saved_at, 10);
    }

    #[test]
    fn 知らせは時刻が来たら_1_回だけ返す() {
        let mut saved = Saved::default();
        saved.remind("p1", "c1", 100, 10);
        assert!(saved.is_open("p1"));
        assert_eq!(saved.next_remind(all), Some(100));
        assert!(saved.take_due(99, all).is_empty());
        let due = saved.take_due(100, all);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].post, "p1");
        assert!(saved.take_due(200, all).is_empty());
        assert_eq!(saved.next_remind(all), None);
        // 時刻を入れ直すと、また知らせる
        saved.remind("p1", "c1", 300, 200);
        assert_eq!(saved.take_due(300, all).len(), 1);
    }

    /// どのチャンネルも開いている。
    fn all(_: &str) -> bool {
        true
    }

    #[test]
    fn 開いていないチャンネルの知らせは_知らせたことにせず残し_開いたら_1_回だけ返す() {
        let mut saved = Saved::default();
        saved.remind("p1", "archived", 100, 10);
        // アーカイブ中: 返さず、次の見回りの時刻にも入れない
        assert!(saved.take_due(200, |_| false).is_empty());
        assert_eq!(saved.next_remind(|_| false), None);
        assert_eq!(saved.all()[0].pending_remind(), Some(100));
        // 戻した: 1 回だけ返す
        assert_eq!(saved.take_due(300, all).len(), 1);
        assert!(saved.take_due(400, all).is_empty());
    }

    #[test]
    fn 済みにした物と取り消した物は知らせない() {
        let mut saved = Saved::default();
        saved.remind("p1", "c1", 100, 10);
        saved.remind("p2", "c1", 100, 10);
        saved.done("p1", 50);
        saved.cancel_remind("p2");
        assert!(saved.take_due(100, all).is_empty());
        assert!(saved.is_open("p2"));
    }

    #[test]
    fn 済みにしたとき過ぎていた知らせは_済みを戻しても出さず_まだ先の知らせは戻すと出す() {
        let mut saved = Saved::default();
        saved.remind("past", "c1", 100, 10);
        saved.remind("future", "c1", 500, 10);
        // 時刻 200 で両方済み（past の時刻はアーカイブ中などで知らせずに過ぎていた）
        saved.done("past", 200);
        saved.done("future", 200);
        saved.save("past", "c1", 300);
        saved.save("future", "c1", 300);
        assert!(saved.take_due(300, all).is_empty());
        assert_eq!(saved.next_remind(all), Some(500));
        let due = saved.take_due(500, all);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].post, "future");
    }

    #[test]
    fn 残っている投稿の印だけを残す() {
        let mut saved = Saved::default();
        saved.save("live", "c1", 10);
        saved.save("gone", "c1", 10);
        assert!(saved.retain_posts(|post| post == "live"));
        assert!(!saved.retain_posts(|post| post == "live"));
        assert_eq!(saved.all().len(), 1);
    }

    #[test]
    fn 並びは済んでいない物が先で_知らせの近い順_次に新しい順() {
        let mut saved = Saved::default();
        saved.save("old", "c1", 10);
        saved.save("new", "c1", 20);
        saved.remind("soon", "c1", 100, 5);
        saved.save("done", "c1", 30);
        saved.done("done", 40);
        let order: Vec<&str> = saved
            .ordered()
            .iter()
            .map(|item| item.post.as_str())
            .collect();
        assert_eq!(order, ["soon", "new", "old", "done"]);
    }

    #[test]
    fn チャンネルを消すと_その中の印を外す() {
        let mut saved = Saved::default();
        saved.save("p1", "c1", 10);
        saved.save("p2", "c2", 10);
        assert!(saved.forget_channel("c1"));
        assert!(!saved.forget_channel("c1"));
        assert!(saved.get("p1").is_none());
        assert!(saved.remove("p2"));
        assert!(saved.all().is_empty());
    }
}
