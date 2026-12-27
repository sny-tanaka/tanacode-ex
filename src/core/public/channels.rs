//! チャンネルとスレッド（段階 5 の B）が使う、公開する項目。

use super::{AgentHead, Public};
use crate::{
    channel::{Attached, Channel, Member, Post, PostQuote},
    core::{Agent, Core, MentionNotice, QuoteView, TurnKind, WorkEndRow, path_in, shown_in},
    post_file::Shown,
    scheduled::ScheduledPost,
    stamp::{self, Stamp},
    store::DeliveryReason,
};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

public_part! {
    ChannelsPublic {
        /// 予約した投稿（時刻の順。全部のチャンネルの分）。
        scheduled: ScheduledPosts = with {
            make: |core: &Core| ScheduledPosts {
                revision: core.scheduled.post_revision(),
                posts: Arc::new(core.scheduled.posts(None)),
            },
            same: |old: &ScheduledPosts, core: &Core| {
                old.revision == core.scheduled.post_revision()
            }
        },
        /// 右下の知らせ（新しい順）。
        notices: Arc<Vec<MentionNotice>> = kept(notices),
        /// 「もう一度依頼」で始められなかった理由（投稿とエージェントの ID ごと）。
        ask_refusals: Arc<HashMap<(String, String), String>> = kept(ask_refusals),
        /// 削除を待っている（まだ元に戻せる）自作のスタンプの名前。
        removing_stamps: Vec<String> = copied(removing_stamps),
        /// 投稿の範囲を縮める物があるチャンネル（ID）。画面は、この分だけ残す物を伝える。
        resizing: Vec<String> = with {
            make: |core: &Core| core.resizing_channels().map(str::to_owned).collect(),
            same: |old: &Vec<String>, core: &Core| {
                old.iter().map(String::as_str).eq(core.resizing_channels())
            }
        },
        /// 投稿の範囲を広げる読み込みを待っているチャンネル（ID）。
        widening: Vec<String> = with {
            make: |core: &Core| core.widening_channels().map(str::to_owned).collect(),
            same: |old: &Vec<String>, core: &Core| {
                old.iter().map(String::as_str).eq(core.widening_channels())
            }
        },
    }
}

agent_part! {
    ChannelsAgent {
        copied {
            /// 画面の部品の ID に使う番号（起動ごとに振り直す）。
            id: u64,
            created_at: u64,
            turn: TurnKind,
        }
        made {
            /// 順番を待っている依頼の元の投稿（チャンネルと投稿の ID）。
            waiting_posts: Vec<(String, String)> = waiting_posts,
        }
        live {
        }
    }
}

/// 順番を待っている依頼の元の投稿。人の 1 対 1 の依頼には無く、アーカイブしたエージェントの分は出しません。
fn waiting_posts(agent: &Agent) -> Vec<(String, String)> {
    let waiting = agent.waiting().filter(|_| !agent.archived);
    waiting
        .flat_map(|delivery| {
            let posts = match &delivery.reason {
                DeliveryReason::Mention
                | DeliveryReason::Allowed(_)
                | DeliveryReason::Answered(..) => std::slice::from_ref(&delivery.post),
                DeliveryReason::Unmentioned { posts, .. } => posts,
                DeliveryReason::Typed(_) => &[],
            };
            let channel = &delivery.channel;
            posts.iter().map(|post| (channel.clone(), post.clone()))
        })
        .collect()
}

impl AgentHead {
    /// `channel` のスレッド `root` の投稿から届いた依頼が、順番を待っているか。
    pub(crate) fn waits_in(&self, channel: &Channel, root: &str) -> bool {
        let mut posts = self.threads.waiting_posts.iter();
        posts.any(|(id, post)| *id == channel.id && channel.root_of(post).as_deref() == Some(root))
    }
}

/// 予約した投稿と、読んだときの書き換えた回数。
#[derive(Clone, PartialEq)]
pub(crate) struct ScheduledPosts {
    revision: u64,
    posts: Arc<Vec<ScheduledPost>>,
}

impl Public {
    /// 選べるスタンプ（同梱と自作）。削除を待っている自作のスタンプは隠します。
    pub(crate) fn stamps(&self) -> Vec<Stamp> {
        stamp::selectable(&self.settings.stamps, &self.threads.removing_stamps)
    }

    /// チャンネルのメンバーのうち、メンションできるもの（名前と相手）。
    pub(crate) fn mention_candidates(&self, channel: &Channel) -> Vec<(String, Member)> {
        crate::core::mention_candidates(channel, |key| {
            let agent = self.agent(key)?;
            Some((agent.name.as_str(), agent.archived))
        })
    }

    /// 投稿で始めた作業の、投稿からはわからない終わり方。
    pub(crate) fn work_ends(&self, post: &Post) -> Vec<WorkEndRow> {
        let refusals = &self.threads.ask_refusals;
        crate::core::work_ends(post, refusals, |member| self.member_name(member))
    }

    /// 引用した投稿の、出す中身。
    pub(crate) fn quote_view(&self, channel: &Channel, quote: &PostQuote, now: u64) -> QuoteView {
        QuoteView::of_post(&self.l, channel, quote, now, |member| {
            self.member_name(member)
        })
    }

    /// 投稿に付いた物の、画面に出す中身。
    pub(crate) fn attached(&self, item: &Attached) -> Shown {
        let dir = self.post_images_dir.as_deref();
        match item {
            Attached::Stored(name) => shown_in(dir, &self.attached_shown, name),
            Attached::Linked(path) => self.post_files.lock().linked(path),
        }
    }

    /// 投稿に付いた物の場所。
    pub(crate) fn attached_path(&self, item: &Attached) -> Option<PathBuf> {
        path_in(self.post_images_dir.as_deref(), item)
    }

    /// チャンネルに予約した投稿（時刻の順）。`thread` が `Some` ならその場所（`Some(None)` はチャンネル直下）だけ、
    /// `None` ならチャンネルとスレッドの全部です。スレッドの根が消えた予約は、チャンネル直下の物として数えます。
    pub(crate) fn scheduled_posts(
        &self,
        channel: &Channel,
        thread: Option<Option<&str>>,
    ) -> Vec<ScheduledPost> {
        let posts = self.threads.scheduled.posts.iter();
        posts
            .filter(|post| post.channel == channel.id)
            .filter(|post| {
                thread.is_none_or(|thread| scheduled_root(channel, post).as_deref() == thread)
            })
            .cloned()
            .collect()
    }

    /// チャンネル（ID）の投稿の範囲を広げる読み込みを待っているか。
    pub(crate) fn widening(&self, channel: &str) -> bool {
        self.threads.widening.iter().any(|id| id == channel)
    }
}

/// 予約した投稿の行き先のスレッドの根。根が消えていればチャンネル直下（`None`）。
pub(crate) fn scheduled_root(channel: &Channel, post: &ScheduledPost) -> Option<String> {
    let root = post.parent.clone();
    root.filter(|root| channel.find_any(root).is_some())
}
