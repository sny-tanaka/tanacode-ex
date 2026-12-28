//! 人への知らせ。右下の知らせを積み、OS の通知とスマホへのプッシュ通知を出すかを決めます。

use super::{
    Core, Effect, MentionNotice, NoticeTarget, Shown, ViewedPlace, elicitation_id, first_line,
};
use crate::{
    channel::Member, notice::NotificationKind, remote_push::Waiting, store, tools::truncate_chars,
};
use std::sync::atomic::{AtomicU64, Ordering};

impl Core {
    /// 右下に知らせを積みます（新しいものを先頭に、`MAX_NOTICES` まで。あふれたら古いものから落とす）。ほかのアプリを
    /// 見ているときは、OS の通知とスマホへのプッシュでも知らせます（押すとその場所へ移る）。予約の遅れは右下だけです。
    pub(crate) fn push_notice(&mut self, notice: MentionNotice) {
        let in_app_only = notice.kind == NotificationKind::ScheduleMissed;
        if !self.viewing.focused && !in_app_only {
            let body = format!("{}: {}", self.member_name(&notice.from), notice.text);
            let target = NoticeTarget::Place(notice.channel.clone(), notice.root.clone());
            self.notify_out(notice.place.clone(), body, target, notice.waits.clone());
        }
        self.notices.insert(0, notice);
        self.notices.truncate(MAX_NOTICES);
        self.attention |= !in_app_only;
    }

    /// 右下の知らせを 1 つ作ります（文は 1 行目を `NOTICE_TEXT_CHARS` 字まで）。
    pub(crate) fn new_notice(
        &self,
        index: usize,
        (root, place): (Option<String>, String),
        from: &Member,
        text: &str,
        kind: NotificationKind,
    ) -> MentionNotice {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        MentionNotice {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            kind,
            channel: self.channels[index].id.clone(),
            root,
            place,
            from: from.clone(),
            text: truncate_chars(first_line(text), NOTICE_TEXT_CHARS),
            post: None,
            waits: None,
            at: store::now_secs(),
        }
    }

    /// 人へのメンションに、未読の印と知らせを付けます。その場所を見ているときは付けません。
    pub(crate) fn notify_user(
        &mut self,
        index: usize,
        (root, place): (Option<String>, String),
        from: &Member,
        text: &str,
        shown: &Shown,
    ) {
        if self.viewing_place(index, root.as_deref(), shown.place.as_ref()) {
            return;
        }
        let kind = NotificationKind::Mention;
        let notice = self.new_notice(index, (root, place), from, text, kind);
        self.push_notice(notice);
    }

    /// チャンネルを開いた。そのチャンネル直下の知らせは読んだことにして外し、最初の未読の投稿（「ここから未読」の線を引く
    /// 所）を返します。
    pub(crate) fn open_channel_top(&mut self, index: usize) -> Option<String> {
        let id = self.channels[index].id.clone();
        self.drop_notices(&id, None);
        self.channels[index].first_unread(crate::channel::ReadPlace::Top)
    }

    /// 場所（スレッドの根。チャンネル直下なら `None`）の知らせを外します。
    pub(crate) fn drop_notices(&mut self, channel: &str, root: Option<&str>) {
        let here =
            |notice: &MentionNotice| notice.channel == channel && notice.root.as_deref() == root;
        // 外す物が無ければ書き換えない（書き換えると、公開する分を作り直す）。
        if self.notices.iter().any(here) {
            self.notices.retain(|notice| !here(notice));
        }
    }

    /// その場所（チャンネルか、開いているスレッド）を見ているか。ほかのアプリを使っている間は、開いていても見ていない。
    pub(crate) fn viewing_place(
        &self,
        index: usize,
        root: Option<&str>,
        viewed: Option<&ViewedPlace>,
    ) -> bool {
        viewed.is_some_and(|viewed| viewed.shows(&self.channels[index].id, root))
    }

    /// チャンネルの知らせを、OS の通知とスマホへのプッシュ通知で出します（同じ文）。
    /// 遠隔操作の知らせ（ログインなど）は、スマホへは送らないので `os_notify` だけを使います。
    pub(crate) fn notify_out(
        &mut self,
        subtitle: String,
        body: String,
        target: NoticeTarget,
        waits: Option<Waiting>,
    ) {
        self.push_notify(&subtitle, &body, &target, waits);
        self.os_notify(subtitle, body, target);
    }

    /// スマホへのプッシュ通知の知らせを、送る係へ渡します（送るのを待たない。詰まっていたら捨てる）。
    /// 通知を切っていれば送らず、取り込み中は送らず、離席は送ります（`UserStatus::pushes`）。
    pub(crate) fn push_notify(
        &mut self,
        title: &str,
        body: &str,
        target: &NoticeTarget,
        waits: Option<Waiting>,
    ) {
        if !self.settings.notifications || !self.presence.status().pushes() {
            return;
        }
        let agent = match target {
            // チャンネルの知らせは、押したらスマホでその場所（チャンネルかスレッド）を開く
            NoticeTarget::Place(channel, root) => {
                crate::remote_app::PhonePlace::of(channel, root.as_deref()).key()
            }
            NoticeTarget::Remote => return,
        };
        self.send_push(crate::remote_push::Notice {
            agent,
            title: title.to_owned(),
            body: body.to_owned(),
            waits,
            only: None,
        });
    }

    pub(crate) fn send_push(&mut self, notice: crate::remote_push::Notice) {
        #[cfg(test)]
        self.push_notices.push(notice.clone());
        let Some(sender) = &self.push_sender else {
            return;
        };
        match sender.try_send(notice) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                eprintln!("プッシュ通知が溜まっているため、1 件破棄しました");
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                eprintln!("プッシュ通知の送信処理が停止しているため、通知を破棄しました");
            }
        }
    }

    /// OS の通知を出します。押されたら `target` へ移ります。通知を切っていれば出しません。
    pub(crate) fn os_notify(&mut self, subtitle: String, body: String, target: NoticeTarget) {
        // 取り込み中と離席の間は出さない（一覧の未読の印だけ）。
        if !self.settings.notifications || !self.presence.status().notifies() {
            return;
        }
        self.effects.push(Effect::OsNotice {
            subtitle,
            body,
            target,
        });
    }

    /// 知らせた物の回答を、まだ待っているか。
    pub(crate) fn still_waits(&self, waits: &Waiting) -> bool {
        let agent = |key: &str| {
            self.agents
                .iter()
                .find(|agent| agent.key == key && !agent.archived)
        };
        match waits {
            Waiting::Card(id) => self
                .channels
                .iter()
                .filter(|channel| !channel.archived)
                .filter_map(|channel| channel.find(id))
                .any(|post| {
                    post.card
                        .as_ref()
                        .is_some_and(|card| card.waits_for_human())
                }),
            Waiting::Elicitation { agent: key, id } => agent(key)
                .and_then(|agent| agent.pending_elicitation.as_ref())
                .is_some_and(|pending| elicitation_id(pending) == *id),
            Waiting::Browser { agent: key, id } => {
                agent(key).is_some_and(|agent| agent.browser_ask == Some(*id))
            }
        }
    }

    /// 回答待ちの知らせが、見ているはずのスマホに届いていなかった。まだ待っていれば、その端末へ送ります。送らない条件は、
    /// はじめに知らせるとき（`push_notice`・`push_notify`）と同じです。
    pub(crate) fn push_missed(&mut self, notice: crate::remote_push::Notice) {
        if self.viewing.focused
            || !self.settings.notifications
            || !self.presence.status().pushes()
            || !notice
                .waits
                .as_ref()
                .is_some_and(|waits| self.still_waits(waits))
        {
            return;
        }
        self.send_push(notice);
    }
}

/// 画面に残しておく知らせの数。
pub(crate) const MAX_NOTICES: usize = 4;

/// 知らせの文の長さの上限（字）。
pub(crate) const NOTICE_TEXT_CHARS: usize = 80;
