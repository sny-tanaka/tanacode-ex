//! 画面に公開する状態。
//!
//! コアが [`Core::update_public`] で作り、画面は受け取った `Arc` の中身だけを読みます。公開した後の値は書き換えません。
//! 使い方と決まりは `docs/core-separation.md` の「段階 5 の進め方」にあります。

mod agents;
mod names;

pub(crate) use agents::AgentHead;

use super::{ArchivedAgent, Core};
use crate::{
    channel::Channel, l10n::L10n, saved::Saved, settings::Settings, store::StoredTemplate,
    thread_name::ThreadNames,
};
use std::{collections::HashMap, sync::Arc};

/// 画面が読む状態。前から変わらない物は、前と同じ `Arc` を持ちます。
#[derive(Clone)]
pub(crate) struct Public {
    /// 画面の文言。
    pub l: L10n,
    pub settings: Arc<Settings>,
    /// エージェント定義。
    pub templates: Arc<Vec<StoredTemplate>>,
    /// 後で見る投稿。
    pub saved: Arc<Saved>,
    /// 人がスレッドに付けた名前。
    pub thread_names: Arc<ThreadNames>,
    /// アーカイブした（チャンネルから抜けた）エージェント。
    pub archived_agents: Arc<HashMap<String, ArchivedAgent>>,
    /// エージェントの見出し。
    pub agents: Arc<Vec<Arc<AgentHead>>>,
    /// 開いている（アーカイブしていない）チャンネル。投稿と、数えた物（`Channel::counts`）も入る。
    pub channels: Arc<Vec<Arc<Channel>>>,
}

impl Public {
    /// コアの今の状態から、すべてを作ります。
    pub(crate) fn of(core: &Core) -> Self {
        Self {
            l: core.l.clone(),
            settings: core.settings.share(),
            templates: core.templates.share(),
            saved: core.saved.share(),
            thread_names: core.thread_names.share(),
            archived_agents: core.archived_agents.share(),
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

/// 1 件ずつ比べ、変わった物だけを作り直した並び。どれも変わっていなければ `None`。
fn renewed<S, T>(
    old: &[Arc<T>],
    now: &[S],
    same: impl Fn(&T, &S) -> bool,
    make: impl Fn(&S) -> Arc<T>,
) -> Option<Vec<Arc<T>>> {
    let unchanged = |(old, now): (&Arc<T>, &S)| same(old, now);
    if old.len() == now.len() && old.iter().zip(now).all(unchanged) {
        return None;
    }
    let next = now.iter().enumerate().map(|(index, now)| {
        // 追加と、途中の 1 件の変更では、位置が同じ。並べ替えたときは作り直す。
        match old.get(index).filter(|old| same(old, now)) {
            Some(old) => Arc::clone(old),
            None => make(now),
        }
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
        macro_rules! kept {
            ($($field:ident)*) => {$(
                if !self.$field.is(&public.$field) {
                    Arc::make_mut(public).$field = self.$field.share();
                }
            )*};
        }
        kept!(settings templates saved thread_names archived_agents);
        if let Some(agents) = renewed(
            &public.agents,
            &self.agents,
            AgentHead::shows,
            AgentHead::shared,
        ) {
            Arc::make_mut(public).agents = Arc::new(agents);
        }
        if let Some(channels) = renewed(
            &public.channels,
            &self.channels,
            Channel::same_as,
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
        let whole = Self::of(core);
        macro_rules! compare {
            ($($field:ident)*) => {
                // 項目を足したら、ここにも足すまでコンパイルが通らない。
                let Self { l, $($field),* } = &whole;
                if !self.l.same(l) {
                    return Some("l");
                }
                $(if self.$field != *$field {
                    return Some(stringify!($field));
                })*
            };
        }
        compare!(settings templates saved thread_names archived_agents agents channels);
        None
    }

    /// 変わった所だけを作り直した状態が、全部作り直した物と同じかを確かめます。
    fn check(&self, core: &Core) {
        assert_eq!(self.differs(core), None, "公開していない変更があります");
    }
}
