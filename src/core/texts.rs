//! エージェントに渡す文。投稿、引用、名前を、今の内容から作ります。

use super::{ChatItem, Core};
use crate::{
    channel::{Channel, Member, Post},
    handover::Quoted,
    part::Cited,
    stamp,
    store::EntryMarks,
};
use std::path::PathBuf;

impl Core {
    pub(crate) fn agent_index(&self, key: &str) -> Option<usize> {
        self.agents.iter().position(|agent| agent.key == key)
    }

    /// 投稿した人やメンションの相手の、画面に出す名前。
    pub(crate) fn member_name(&self, member: &Member) -> String {
        match member {
            Member::User => format!("@{}", self.user_name()),
            Member::Agent(key) => self
                .agent_index(key)
                .map(|index| self.agents[index].name.clone())
                .or_else(|| {
                    self.archived_agents
                        .get(key)
                        .map(|agent| agent.name.clone())
                })
                .filter(|name| !name.is_empty())
                .map(|name| format!("@{name}"))
                .unwrap_or_else(|| self.l.t("unknown_agent")),
        }
    }

    /// 自分（人）の名前。
    pub(crate) fn user_name(&self) -> &str {
        &self.settings.user_name
    }

    /// セッションがどこかのチャンネルに参加しているか。
    pub(crate) fn is_member(&self, key: &str) -> bool {
        self.channels
            .iter()
            .any(|channel| channel.members.iter().any(|member| member == key))
    }

    /// チャンネルのメンバーのうち、メンションできるもの（名前と相手）。
    pub(crate) fn mention_candidates(&self, channel: usize) -> Vec<(String, Member)> {
        self.channels[channel]
            .members
            .iter()
            .filter_map(|key| self.agent_index(key))
            .filter(|&index| !self.agents[index].archived)
            .map(|index| {
                let agent = &self.agents[index];
                (agent.name.clone(), Member::Agent(agent.key.clone()))
            })
            .collect()
    }

    /// 今の名前のほかに、このチャンネルで自分のこととみなす名前（前に使った名前と既定の名前）。その名前のエージェントが
    /// 今いれば、そのエージェントのものにするので除きます。メンションとメモの担当で使います。
    pub(crate) fn free_user_names(&self, channel: usize) -> Vec<String> {
        let agents = self.mention_candidates(channel);
        let mut names = self.settings.other_user_names();
        names.retain(|name| !agents.iter().any(|(taken, _)| taken == name));
        names
    }

    /// エージェントに渡す、1 件の投稿（ID、書いた人、引用した投稿の ID と書いた人、付いたスタンプ、本文）。
    pub(crate) fn post_for_agent(&self, channel: &Channel, post: &Post) -> String {
        if post.deleted() {
            return Self::deleted_for_agent(&post.id);
        }
        let mut text = format!("[{}] {}", post.id, self.member_name(&post.author));
        if let Some(quote) = &post.quote {
            // 元の投稿は `[ID]` の形で書かない（その投稿の中身を渡したと数えないように。`handover::holds_post`）。
            let note = match channel.find_any(&quote.post) {
                Some(quoted) if !quoted.deleted() => self
                    .l
                    .t("post_quotes")
                    .replace("{from}", &self.member_name(&quoted.author)),
                _ => self.l.t("post_quotes_deleted"),
            };
            text.push_str(&format!(" {}", note.replace("{post}", &quote.post)));
        }
        if post.edited_at.is_some() {
            text.push_str(" （編集済み）");
        }
        // エージェントの既読は、ほとんどの人の投稿に付くだけの印なので渡さない（人が付けた物は渡す）。
        let stamps: Vec<String> = post
            .reactions
            .iter()
            .filter_map(|reaction| {
                let count = if reaction.stamp == stamp::SEEN {
                    reaction.by.iter().filter(|by| **by == Member::User).count()
                } else {
                    reaction.by.len()
                };
                (count > 0).then(|| format!(":{}: {count}", reaction.stamp))
            })
            .collect();
        if !stamps.is_empty() {
            text.push_str(&format!(" （スタンプ {}）", stamps.join(", ")));
        }
        let images = inline_images(&post.images);
        if images > 0 {
            text.push_str(&format!(" （画像 {images} 枚）"));
        }
        text.push('\n');
        text.push_str(&crate::handover::quoted(&post.text));
        // 添えたファイルの場所も出し、あとからスレッドを読んだエージェントも中身を読めるようにする。
        for files in [
            self.files_for_agent(&post.images),
            self.linked_for_agent(&post.files),
        ] {
            if !files.is_empty() {
                text.push_str(files.trim_start());
                text.push('\n');
            }
        }
        text
    }

    /// 消した投稿の代わりに、エージェントに渡す行。
    pub(crate) fn deleted_for_agent(id: &str) -> String {
        format!("[{id}] （削除された投稿）\n")
    }

    /// 依頼を始める直前に本文のすぐ前へ入れる、引用した投稿の文と、全文を入れたか（渡ったら元の投稿にも既読を付ける）。
    /// 中身は今の元の投稿から作り、消した投稿なら消したことだけを渡します。長い本文は頭だけにして、続きの読み方を書きます。
    /// `channel` はチャンネルの ID です。
    pub(crate) fn quote_for_agent(
        &self,
        channel: &str,
        quote: &crate::handover::Quoted,
    ) -> (String, bool) {
        let head = if quote.part.is_some() {
            "quote_part_for_agent"
        } else {
            "quote_for_agent"
        };
        let mut text = format!("{}\n", self.l.t(head));
        let reply = format!("\n{}\n", self.l.t("quote_for_agent_reply"));
        let found = self.channel_index(channel).and_then(|at| {
            let channel = &self.channels[at];
            let post = channel.find_any(&quote.post)?;
            (!post.deleted()).then_some((channel, post))
        });
        let Some((channel, post)) = found else {
            text.push_str(&Self::deleted_for_agent(&quote.post));
            text.push_str(&reply);
            return (text, false);
        };
        let root = post.parent.as_deref().unwrap_or(&post.id);
        let rest = |key: &str| format!("{}\n", self.l.t(key).replace("{thread}", root));
        // 一部だけの引用: その所だけを渡し、全文の読み方を添える（全文を渡していないので、既読は付けない）。
        match crate::part::cited(&post.text, false, quote.part) {
            Cited::Whole => {}
            Cited::Part(part) => {
                let mut quoted = post.clone().into_owned();
                quoted.text = part.chars().take(MAX_QUOTE_CHARS).collect();
                // 添えた画像とファイルは、引用した所には入らない。
                quoted.images.clear();
                quoted.files.clear();
                text.push_str(&self.post_for_agent(channel, &quoted));
                if part.chars().count() > MAX_QUOTE_CHARS {
                    text.push_str(&format!("{}\n", self.l.t("quote_part_for_agent_cut")));
                }
                text.push_str(&rest("quote_part_for_agent_rest"));
                text.push_str(&reply);
                return (text, false);
            }
            Cited::Lost => {
                let author = self.member_name(&post.author);
                text.push_str(&format!("[{}] {author}\n", post.id));
                text.push_str(&rest("quote_part_lost_for_agent"));
                text.push_str(&reply);
                return (text, false);
            }
        }
        let cut = post.text.chars().count() > MAX_QUOTE_CHARS;
        if cut {
            let mut head = post.clone().into_owned();
            head.text = head.text.chars().take(MAX_QUOTE_CHARS).collect();
            text.push_str(&self.post_for_agent(channel, &head));
        } else {
            text.push_str(&self.post_for_agent(channel, &post));
        }
        if cut {
            text.push_str(&rest("quote_for_agent_cut"));
        }
        let replies = channel
            .counts()
            .thread(&post.id)
            .map_or(0, |fold| fold.count);
        // 同じスレッドの中の引用では、そのスレッドの投稿をもう添えてあるので、読み方は書かない。
        if replies > 0 && !quote.in_thread {
            text.push_str(&format!(
                "{}\n",
                self.l
                    .t("quote_for_agent_thread")
                    .replace("{count}", &replies.to_string())
                    .replace("{thread}", &post.id)
            ));
        }
        text.push_str(&reply);
        (text, !cut)
    }

    /// 依頼を始める直前に文へ入れる、引用の中身（`handover::open_quotes`）。
    pub(crate) fn quoted_for_agent(
        &self,
        index: usize,
        channel: &str,
        quote: &Quoted,
    ) -> (String, bool) {
        if quote.direct {
            self.entry_for_agent(index, quote)
        } else {
            self.quote_for_agent(channel, quote)
        }
    }

    /// 引用した会話の行の文（一部だけの引用なら、その所）と、全文を入れたか。中身は今の行から作り、長い文は頭だけにします。
    pub(crate) fn entry_for_agent(&self, index: usize, quote: &Quoted) -> (String, bool) {
        let agent = &self.agents[index];
        let head = self.l.t(if quote.part.is_some() {
            "quote_entry_part_for_agent"
        } else {
            "quote_entry_for_agent"
        });
        let end = self.l.t("quote_entry_for_agent_end");
        let found = place(&agent.item_marks, &quote.post).and_then(|at| {
            let item = agent.items.get(at)?;
            Some((item, quotable(item)?))
        });
        let Some((item, text)) = found else {
            let gone = self.l.t("quote_entry_gone_for_agent");
            return (format!("{head}\n{gone}\n{end}\n\n"), false);
        };
        let who = match item {
            ChatItem::User(_) => self.member_name(&Member::User),
            _ => self.l.t("quote_entry_yours"),
        };
        let cited = crate::part::cited(text, matches!(item, ChatItem::User(_)), quote.part);
        let text = match &cited {
            Cited::Whole => text,
            Cited::Part(part) => part,
            Cited::Lost => {
                let lost = self.l.t("quote_entry_part_lost_for_agent");
                return (format!("{head}\n{who}\n{lost}\n{end}\n\n"), false);
            }
        };
        let cut = text.chars().count() > MAX_QUOTE_CHARS;
        let shown: String = text.chars().take(MAX_QUOTE_CHARS).collect();
        let mut out = format!("{head}\n{who}\n{}", crate::handover::quoted(&shown));
        if cut {
            out.push_str(&self.l.t("quote_entry_for_agent_cut"));
            out.push('\n');
        }
        out.push_str(&format!("{end}\n\n"));
        (out, !cut && cited == Cited::Whole)
    }

    /// エージェントに渡す、添えたファイルの案内（前に空行を挟む）。ファイルが無ければ空。
    pub(crate) fn files_for_agent(&self, names: &[String]) -> String {
        self.post_images_dir
            .as_deref()
            .and_then(|dir| crate::post_file::lines_for_agent(dir, names))
            .map(|lines| {
                let count = lines.lines().count().to_string();
                format!(
                    "\n\n[{}]\n{lines}",
                    self.l
                        .t("attached_files_for_agent")
                        .replace("{count}", &count)
                        .replace("{tool}", crate::tools::READ_FILE)
                )
            })
            .unwrap_or_default()
    }

    /// エージェントに渡す、エージェントが付けたファイルの案内（前に空行を挟む）。渡すのはパスだけです。無ければ空。
    pub(crate) fn linked_for_agent(&self, files: &[PathBuf]) -> String {
        if files.is_empty() {
            return String::new();
        }
        format!(
            "\n\n[{}]\n{}",
            self.l
                .t("linked_files_for_agent")
                .replace("{count}", &files.len().to_string()),
            crate::post_file::path_lines(files)
        )
    }
}

/// メンションで渡す、引用した投稿の本文の字数の上限（超えた分は省き、read_thread で読めます）。
pub(crate) const MAX_QUOTE_CHARS: usize = 4_000;

/// 投稿に添えた物のうち、依頼に中身を添える画像の数（ほかは `post_file` で写したファイルで、場所を文で渡す）。
pub(crate) fn inline_images(names: &[String]) -> usize {
    names
        .iter()
        .filter(|name| !crate::post_file::is_file(name))
        .count()
}

/// 最初の行。
pub(crate) fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// 引用できる行なら、その文。
pub(crate) fn quotable(item: &ChatItem) -> Option<&str> {
    match item {
        ChatItem::User(text) | ChatItem::Assistant { text, .. } if !text.trim().is_empty() => {
            Some(text)
        }
        _ => None,
    }
}

/// ID `id` を振った行の位置。
pub(crate) fn place(marks: &EntryMarks, id: &str) -> Option<usize> {
    marks
        .iter()
        .find(|(_, mark)| mark.id.as_deref() == Some(id))
        .map(|(at, _)| *at)
}
