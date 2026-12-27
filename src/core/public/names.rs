//! 画面に出す名前。コアと画面が同じ決まりで作ります。

use super::Public;
use crate::{
    channel::{Channel, Member},
    core::{Core, PLACE_THREAD_CHARS, People, body_preview},
    l10n::L10n,
    thread_name::ThreadNames,
    tools::truncate_chars,
};

/// 投稿した人やメンションの相手の、画面に出す名前。`agent` は、エージェントの名前を引く物。
fn member_name<'a>(
    l: &L10n,
    user: &str,
    member: &Member,
    agent: impl FnOnce(&str) -> Option<&'a str>,
) -> String {
    let name = match member {
        Member::User => return format!("@{user}"),
        Member::Agent(key) => agent(key),
    };
    match name.filter(|name| !name.is_empty()) {
        Some(name) => format!("@{name}"),
        None => l.t("unknown_agent"),
    }
}

/// スレッド（根の ID）の呼び名。人が付けた名前があればそれ（投稿は読まない）、無ければ根の投稿の書き出しを `max` 文字まで。
/// 根を消していれば「削除されました」、文が無ければ（画像だけなど）「スレッド」。名前も無く、根の投稿も見つからなければ
/// `None`。
fn thread_label(
    l: &L10n,
    names: &ThreadNames,
    channel: &Channel,
    root: &str,
    max: usize,
) -> Option<String> {
    if let Some(name) = names.get(root) {
        return Some(name.to_owned());
    }
    let counts = channel.counts();
    // 返信があれば、その位置から前へ探す（毎フレームの一覧が、行ごとに全部の投稿を頭から探さない）。
    let post = match counts.thread(root).and_then(|fold| fold.last.as_ref()) {
        Some(last) => channel.find_back(root, last.at),
        None => channel.find_any(root),
    }?;
    if post.deleted() {
        return Some(l.t("post_deleted"));
    }
    Some(match body_preview(&post.text) {
        text if text.is_empty() => l.t("tab_thread"),
        text => truncate_chars(&text, max),
    })
}

/// チャンネルの中の場所の名前（スレッドなら、その呼び名を添える）。
fn place_of(l: &L10n, names: &ThreadNames, channel: &Channel, root: Option<&str>) -> String {
    let thread = root.and_then(|root| thread_label(l, names, channel, root, PLACE_THREAD_CHARS));
    match thread {
        Some(thread) => l
            .t("thread_place")
            .replace("{channel}", &channel.name)
            .replace("{root}", &thread),
        None => format!("#{}", channel.name),
    }
}

impl Public {
    /// 投稿した人やメンションの相手の、画面に出す名前。
    pub(crate) fn member_name(&self, member: &Member) -> String {
        member_name(&self.l, &self.settings.user_name, member, |key| {
            let agent = self.agent(key).map(|agent| agent.name.as_str());
            agent.or_else(|| Some(self.archived_agents.get(key)?.name.as_str()))
        })
    }

    /// 1 対 1 の会話の 2 人。エージェント（ID）が見つからなければ `None`。
    pub(crate) fn people(&self, agent: &str) -> Option<People> {
        let agent = Member::Agent(self.agent(agent)?.key.clone());
        Some(People {
            user: (Member::User, self.member_name(&Member::User)),
            agent: (agent.clone(), self.member_name(&agent)),
        })
    }

    /// チャンネルの中の場所の名前（スレッドなら、その呼び名を添える）。
    pub(crate) fn place_of(&self, channel: &Channel, root: Option<&str>) -> String {
        place_of(&self.l, &self.thread_names, channel, root)
    }

    /// スレッド（根の ID）の呼び名（上の `thread_label`）。
    pub(crate) fn thread_label(&self, channel: &Channel, root: &str, max: usize) -> Option<String> {
        thread_label(&self.l, &self.thread_names, channel, root, max)
    }
}

impl Core {
    /// 投稿した人やメンションの相手の、画面に出す名前。
    pub(crate) fn member_name(&self, member: &Member) -> String {
        member_name(&self.l, self.user_name(), member, |key| {
            let agent = self
                .agent_index(key)
                .map(|at| self.agents[at].name.as_str());
            agent.or_else(|| Some(self.archived_agents.get(key)?.name.as_str()))
        })
    }

    /// チャンネルの中の場所の名前（スレッドなら、その呼び名を添える）。
    pub(crate) fn place_of(&self, index: usize, root: Option<&str>) -> String {
        place_of(&self.l, &self.thread_names, &self.channels[index], root)
    }

    /// スレッド（根の ID）の呼び名（上の `thread_label`）。
    pub(crate) fn thread_label(&self, index: usize, root: &str, max: usize) -> Option<String> {
        thread_label(
            &self.l,
            &self.thread_names,
            &self.channels[index],
            root,
            max,
        )
    }
}
