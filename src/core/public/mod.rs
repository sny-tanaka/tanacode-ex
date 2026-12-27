//! 画面に公開する状態。
//!
//! コアが [`Core::update_public`] で作り、画面は受け取った `Arc` の中身だけを読みます。公開した後の値は書き換えません。
//! 使い方と決まりは `docs/core-separation.md` の「段階 5 の進め方」にあります。

#[macro_use]
mod part;

mod agents;
mod channels;
mod input;
mod lists;
mod names;
mod settings;
mod talk;

pub(crate) use agents::AgentHead;
pub(crate) use channels::scheduled_root;
pub(crate) use lists::FileMarks;
pub(in crate::core) use lists::{AwaitText, master_swap_check};
pub(crate) use talk::Conversation;

use super::{ArchivedAgent, Core};
use crate::shared::Touched;
use crate::{
    channel::Channel, l10n::L10n, settings::Settings, shared::Shared, thread_name::ThreadNames,
    translate::Translations,
};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

public_part! {
    /// どの画面でも使う項目。
    CommonPublic {
        settings: Arc<Settings> = kept(settings),
        /// 人がスレッドに付けた名前。
        thread_names: Arc<ThreadNames> = kept(thread_names),
        /// アーカイブした（チャンネルから抜けた）エージェント。
        archived_agents: Arc<HashMap<String, ArchivedAgent>> = kept(archived_agents),
        /// 既定のモデル（既定の接続は `settings.provider`）。
        model: String = copied(model),
        /// アイコンの画像の保存先。
        avatars_dir: Option<PathBuf> = copied(avatars_dir),
        /// 自作のスタンプの画像の保存先。
        stamps_dir: Option<PathBuf> = copied(stamps_dir),
        /// 投稿に添えた画像とファイルの保存先。
        post_images_dir: Option<PathBuf> = copied(post_images_dir),
        /// 会話と投稿の訳文。
        translations: Shared<Translations> = copied(translations),
        /// 投稿の本文のパスと、付いたファイルの確認。
        post_files: Shared<crate::post_files::Store> = copied(post_files),
        /// 保存したファイルの、画面に出す中身。
        attached_shown: Shared<HashMap<String, crate::post_file::Shown>> = copied(attached_shown),
        /// アプリのデータの保存先。
        data_dir: Option<PathBuf> = copied(data_dir),
        /// 更新か起動し直しのために、作業中のエージェントの区切りを待っている様子。
        update_wait: Option<crate::update_wait::UpdateWait> = copied(update_wait),
        /// App Nap で遅らせないか。
        awake: bool = copied(awake),
        /// 終了してよいと決めたか。
        leaving: bool = with {
            make: |core: &Core| core.quit.leaving,
            same: |old: &bool, core: &Core| *old == core.quit.leaving
        },
        /// 内蔵ブラウザ。
        browsers: crate::browser::Browsers = copied(browsers),
        terminals: crate::terminal::Terminals = copied(terminals),
        /// バックグラウンドのコマンド。
        background: crate::background::Background = copied(background),
        walkthroughs: crate::walkthrough::Walkthroughs = copied(walkthroughs),
        /// ユーザーのステータス。
        presence: crate::status::Presence = copied(presence),
        /// 非同期の実行環境。
        runtime: RuntimeHandle = with {
            make: |core: &Core| RuntimeHandle(core.rt.handle().clone()),
            same: |old: &RuntimeHandle, core: &Core| old.0.id() == core.rt.handle().id()
        },
    }
}

/// 画面が非同期の仕事を始めるためのハンドル。
#[derive(Clone)]
pub(crate) struct RuntimeHandle(tokio::runtime::Handle);

impl PartialEq for RuntimeHandle {
    fn eq(&self, other: &Self) -> bool {
        self.0.id() == other.0.id()
    }
}

impl std::ops::Deref for RuntimeHandle {
    type Target = tokio::runtime::Handle;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// 画面が読む状態。前から変わらない物は、前と同じ `Arc` を持ちます。
///
/// 項目は、担当のファイル（`lists.rs` など）に加えます。どの画面でも使う項目は、そのまま読めます（`public.settings`）。
#[derive(Clone)]
pub(crate) struct Public {
    /// 画面の文言。
    pub l: L10n,
    common: CommonPublic,
    pub lists: lists::ListsPublic,
    pub threads: channels::ChannelsPublic,
    pub talk: talk::TalkPublic,
    pub input: input::InputPublic,
    pub dialogs: settings::SettingsPublic,
    /// エージェントの見出し。
    pub agents: Arc<Vec<Arc<AgentHead>>>,
    /// 開いている（アーカイブしていない）チャンネル。投稿と、数えた物（`Channel::counts`）も入る。
    pub channels: Arc<Vec<Arc<Channel>>>,
}

impl std::ops::Deref for Public {
    type Target = CommonPublic;

    fn deref(&self) -> &CommonPublic {
        &self.common
    }
}

impl Public {
    /// コアの今の状態から、すべてを作ります。
    pub(crate) fn of(core: &Core) -> Self {
        Self {
            l: core.l.clone(),
            common: CommonPublic::of(core),
            lists: lists::ListsPublic::of(core),
            threads: channels::ChannelsPublic::of(core),
            talk: talk::TalkPublic::of(core),
            input: input::InputPublic::of(core),
            dialogs: settings::SettingsPublic::of(core),
            agents: Arc::new(core.agents.iter().map(AgentHead::shared).collect()),
            channels: Arc::new(core.channels.iter().map(shared_channel).collect()),
        }
    }

    /// エージェント（ID）の見出し。
    pub(crate) fn agent(&self, key: &str) -> Option<&Arc<AgentHead>> {
        self.agents.iter().find(|agent| agent.key == key)
    }

    /// 開いているチャンネル（ID）。作ったばかりでまだ公開していなければ `None`。
    pub(crate) fn channel(&self, id: &str) -> Option<&Arc<Channel>> {
        self.channels.iter().find(|channel| channel.id == id)
    }
}

fn shared_channel(channel: &Channel) -> Arc<Channel> {
    // 数えた物も一緒に複製されるよう、先に数えておく（画面で数え直さない）。
    channel.counts();
    Arc::new(channel.clone())
}

/// 変わった物だけを作り直した並び。どれも変わっていなければ `None`。
///
/// `touched` の位置だけを `same` で比べ、ほかの位置は `live`（書き換えなくても変わる項目）だけを比べます。
fn renewed<S, T>(
    old: &[Arc<T>],
    now: &[S],
    touched: &Touched,
    same: impl Fn(&T, &S) -> bool,
    live: impl Fn(&T, &S) -> bool,
    make: impl Fn(&S) -> Arc<T>,
) -> Option<Vec<Arc<T>>> {
    let same_live = |(old, now): (&Arc<T>, &S)| live(old, now);
    if touched.is_none() && old.len() == now.len() && old.iter().zip(now).all(same_live) {
        return None;
    }
    let kept = |index: usize| {
        let (old, now) = (old.get(index)?, &now[index]);
        let may_differ = match touched {
            Touched::All => true,
            Touched::Some(places) => places.contains(&index),
        };
        let unchanged = live(old, now) && (!may_differ || same(old, now));
        unchanged.then_some(old)
    };
    if old.len() == now.len() && (0..now.len()).all(|index| kept(index).is_some()) {
        return None;
    }
    // 途中に入れたときは、ずれた所を作り直す。
    let next = (0..now.len()).map(|index| match kept(index) {
        Some(old) => Arc::clone(old),
        None => make(&now[index]),
    });
    Some(next.collect())
}

impl Core {
    /// 前に公開した `public` から変わった物を作り直し、変わっていれば差し替えます。何も変わっていなければ、`public` は
    /// 前と同じ `Arc` のままです。
    pub(crate) fn update_public(&self, public: &mut Arc<Public>) {
        if !public.l.same(&self.l) {
            Arc::make_mut(public).l = self.l.clone();
        }
        macro_rules! renew {
            ($($part:ident)*) => {$(
                if let Some(next) = public.$part.renewed(self) {
                    Arc::make_mut(public).$part = next;
                }
            )*};
        }
        renew!(common lists threads talk input dialogs);
        if let Some(agents) = renewed(
            &public.agents,
            &self.agents,
            &self.agents.take_touched(),
            AgentHead::shows,
            AgentHead::shows_live,
            AgentHead::shared,
        ) {
            Arc::make_mut(public).agents = Arc::new(agents);
        }
        if let Some(channels) = renewed(
            &public.channels,
            &self.channels,
            &self.channels.take_touched(),
            Channel::same_as,
            |_, _| true,
            shared_channel,
        ) {
            Arc::make_mut(public).channels = Arc::new(channels);
        }
        #[cfg(all(test, debug_assertions))]
        public.check(self);
    }
}

#[cfg(all(test, debug_assertions))]
impl Public {
    /// 公開した状態が、コアの今の状態と同じか。違えば、違う物の名前を返します。
    pub(crate) fn differs(&self, core: &Core) -> Option<&'static str> {
        // まとまりを足したら、ここで比べるまでコンパイルが通らない。
        let Self {
            l,
            common,
            lists,
            threads,
            talk,
            input,
            dialogs,
            agents,
            channels,
        } = &Self::of(core);
        (!self.l.same(l))
            .then_some("l")
            .or_else(|| self.common.differs(common))
            .or_else(|| self.lists.differs(lists))
            .or_else(|| self.threads.differs(threads))
            .or_else(|| self.talk.differs(talk))
            .or_else(|| self.input.differs(input))
            .or_else(|| self.dialogs.differs(dialogs))
            .or_else(|| (self.agents != *agents).then_some("agents"))
            .or_else(|| (self.channels != *channels).then_some("channels"))
    }

    /// 変わった所だけを作り直した状態が、全部作り直した物と同じかを確かめます。
    fn check(&self, core: &Core) {
        assert_eq!(self.differs(core), None, "公開していない変更があります");
    }
}
