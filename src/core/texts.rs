//! エージェントに渡す文。投稿、引用、名前を、今の内容から作ります。

use super::{ChatItem, Core, ToolState};
use crate::{
    channel::{Channel, Member, Post},
    elicitation,
    handover::Quoted,
    l10n::L10n,
    mcp,
    part::Cited,
    permission::PermissionDetail,
    stamp,
    store::EntryMarks,
};
use std::path::{Path, PathBuf};

impl Core {
    pub(crate) fn agent_index(&self, key: &str) -> Option<usize> {
        self.agents.iter().position(|agent| agent.key == key)
    }

    /// アーカイブしていないエージェント。
    pub(crate) fn live_agent(&self, key: &str) -> Option<usize> {
        self.agent_index(key)
            .filter(|&index| !self.agents[index].archived)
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

    /// コマンドの候補に添える説明。
    pub(crate) fn command_detail(&self, command: &crate::commands::Command) -> String {
        use crate::commands::{Builtin, Source};
        match &command.source {
            Source::Builtin(Builtin::Compact) => self.l.t("command_compact"),
            Source::Builtin(Builtin::Export) => self.l.t("command_export"),
            Source::Builtin(Builtin::OutputStyle) => self.l.t("command_output_style"),
            Source::Builtin(Builtin::ReloadPlugins) => self.l.t("command_reload_plugins"),
            // MCP の prompt は、どのサーバーの物かと引数（必須は <名前>、ほかは [名前]）を出す。
            Source::McpPrompt(prompt) => mcp_prompt_detail(prompt, &self.l),
            _ => command.description.clone(),
        }
    }

    /// 書き手・担当の ID を、画面に出す名前にします。
    pub(crate) fn overview_who(&self, id: &str) -> String {
        if id == crate::channel_memo::USER {
            return self.user_name().to_owned();
        }
        self.agents
            .iter()
            .find(|agent| agent.key == id)
            .map_or_else(|| id.to_owned(), |agent| agent.name.clone())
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

/// スマホの画面に出す、確認の中身（文だけ）。
pub(crate) fn permission_plain(detail: &PermissionDetail) -> String {
    match detail {
        PermissionDetail::Command { command, .. } => command.clone(),
        PermissionDetail::Write { path, content, .. } => format!("{path}\n\n{content}"),
        PermissionDetail::Edit { path, old, new, .. } => {
            let lines = |text: &str, mark: char| {
                text.lines()
                    .map(|line| format!("{mark} {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            format!("{path}\n\n{}\n{}", lines(old, '-'), lines(new, '+'))
        }
        PermissionDetail::ReadOutside { path, .. } => path.clone(),
        PermissionDetail::Delegate {
            provider,
            model,
            task,
        } => format!(
            "{}\n\n{task}",
            crate::runtime::agent_label(*provider, model)
        ),
        PermissionDetail::Workflow { name, script } => format!("{name}\n\n{script}"),
        PermissionDetail::McpServer { name, command, .. } => format!("{name}\n\n{command}"),
        PermissionDetail::McpTool {
            server,
            tool,
            arguments,
        } => format!("{server} / {tool}\n\n{arguments}"),
        PermissionDetail::McpResource { server, uri } => format!("{server}\n\n{uri}"),
        PermissionDetail::Terminal { terminal, typed } => format!("{terminal}\n\n{typed}"),
        PermissionDetail::PostComment { target, body } => format!("{target}\n\n{body}"),
        PermissionDetail::Browser { url, .. }
        | PermissionDetail::BrowserLeave { url }
        | PermissionDetail::WebFetch { url, .. } => url.clone(),
        PermissionDetail::BrowserScript { url, expression } => format!("{url}\n\n{expression}"),
        PermissionDetail::BrowserUpload { url, paths } => {
            format!("{url}\n\n{}", paths.join("\n"))
        }
        PermissionDetail::Skill {
            name,
            allowed_tools,
            disallowed_tools,
            hooks,
        } => crate::permission::skill_text(name, allowed_tools, disallowed_tools, *hooks),
        PermissionDetail::Setting { change, .. } => change.clone(),
        PermissionDetail::McpSetup { change } => {
            format!("{}\n\n{}", change.summary(), change.entry)
        }
        PermissionDetail::LanguageServer {
            plugin,
            name,
            command,
            args,
            env,
            sent,
            fingerprint: _,
        } => {
            let mut text = format!(
                "{name} ({plugin})\n\n{}",
                crate::permission::command_line(command, args)
            );
            if !env.is_empty() {
                text.push_str("\n\n");
                text.push_str(&crate::permission::env_lines(env));
            }
            if !sent.is_empty() {
                text.push_str("\n\n");
                text.push_str(&crate::permission::sent_lines(sent));
            }
            text
        }
    }
}

/// 通知に出す、許可の確認の中身の短い説明。コマンドならコマンド、ファイルならパス。
pub(crate) fn permission_summary(detail: &PermissionDetail, l: &L10n) -> String {
    match detail {
        PermissionDetail::Command { command, .. } => command.clone(),
        PermissionDetail::Write { path, .. } | PermissionDetail::Edit { path, .. } => {
            format!("{} {path}", l.t(permission_title_key(detail)))
        }
        _ => l.t(permission_title_key(detail)),
    }
}

/// 許可の確認のカードの題（訳語のキー）。
pub(crate) fn permission_title_key(detail: &PermissionDetail) -> &'static str {
    match detail {
        PermissionDetail::Command { .. } => "permission_command",
        PermissionDetail::Write {
            overwrites: true, ..
        } => "permission_overwrite",
        PermissionDetail::Write { .. } => "permission_create",
        PermissionDetail::Edit { .. } => "permission_edit",
        PermissionDetail::ReadOutside { tool, .. } => match tool {
            crate::permission::ReadTool::Read => "permission_read_outside",
            crate::permission::ReadTool::List => "permission_list_outside",
            crate::permission::ReadTool::Find | crate::permission::ReadTool::Search => {
                "permission_search_outside"
            }
        },
        PermissionDetail::Delegate { .. } => "permission_title",
        PermissionDetail::Workflow { .. } => "permission_workflow",
        PermissionDetail::McpServer { remote: true, .. } => "permission_mcp_remote",
        PermissionDetail::McpServer { .. } => "permission_mcp_server",
        PermissionDetail::McpTool { .. } => "permission_mcp_tool",
        PermissionDetail::McpResource { .. } => "permission_mcp_resource",
        PermissionDetail::Terminal { .. } => "permission_terminal",
        PermissionDetail::PostComment { .. } => "permission_post_comment",
        PermissionDetail::Browser { .. } => "permission_browser",
        PermissionDetail::BrowserScript { .. } => "permission_browser_script",
        PermissionDetail::BrowserUpload { .. } => "permission_browser_upload",
        PermissionDetail::BrowserLeave { .. } => "permission_browser_leave",
        PermissionDetail::WebFetch { .. } => "permission_web_fetch",
        PermissionDetail::Skill { .. } => "permission_skill",
        PermissionDetail::Setting { .. } => "permission_setting",
        PermissionDetail::McpSetup { change } => change.action.label_key(),
        PermissionDetail::LanguageServer { .. } => "permission_language_server",
    }
}

pub(crate) fn post_clock(secs: u64, now: u64) -> String {
    let (year, month, day, hour, minute) = local_parts(secs);
    let (this_year, this_month, today, ..) = local_parts(now);
    if (year, month, day) == (this_year, this_month, today) {
        format!("{hour}:{minute:02}")
    } else if year == this_year {
        format!("{month}/{day} {hour}:{minute:02}")
    } else {
        format!("{year}/{month}/{day} {hour}:{minute:02}")
    }
}

/// 手元の時刻の年・月・日・時・分。
#[cfg(unix)]
pub(crate) fn local_parts(secs: u64) -> (i64, u32, u32, u32, u32) {
    let time = secs as libc::time_t;
    // SAFETY: `tm` はただの数の集まりで、0 で埋めてよい。localtime_r は書き込む先を渡すだけで、共有の領域を使わない。
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let filled = unsafe { !libc::localtime_r(&time, &mut tm).is_null() };
    if !filled {
        return utc_parts(secs);
    }
    (
        i64::from(tm.tm_year) + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
    )
}

#[cfg(not(unix))]
pub(crate) fn local_parts(secs: u64) -> (i64, u32, u32, u32, u32) {
    utc_parts(secs)
}

/// UTC の年・月・日・時・分（日付の求め方は Howard Hinnant の civil_from_days）。
pub(crate) fn utc_parts(secs: u64) -> (i64, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        month,
        day,
        (rest / 3600) as u32,
        (rest % 3600 / 60) as u32,
    )
}

/// いちばん新しいメンションのあとの返事の文と、作った画像（画像の生成の行に出した保存先から読む）。
pub(crate) fn last_reply(items: &[ChatItem]) -> (String, Vec<crate::attachment::Image>) {
    let start = items
        .iter()
        .rposition(|item| matches!(item, ChatItem::Mention { .. }))
        .map_or(0, |at| at + 1);
    let mut texts = Vec::new();
    let mut images = Vec::new();
    for item in &items[start..] {
        match item {
            ChatItem::Assistant { text, .. } if !text.trim().is_empty() => {
                texts.push(text.trim().to_owned());
            }
            ChatItem::Tools(rows) => images.extend(
                rows.iter()
                    .filter(|row| row.name == "image_generation" && row.state == ToolState::Done)
                    .filter_map(|row| crate::attachment::load(Path::new(&*row.output)).ok()),
            ),
            _ => {}
        }
    }
    images.truncate(crate::post_image::MAX_IMAGES);
    (texts.join("\n\n"), images)
}

/// 依頼の文の頭に入れる、会話の行の引用（ID だけの形）。
pub(crate) fn closed_quote(
    quote: Option<&crate::channel::PostQuote>,
) -> Vec<crate::handover::Quoted> {
    quote
        .map(|quote| crate::handover::Quoted::entry(quote.post.clone(), 0).of_part(quote.part))
        .into_iter()
        .collect()
}

/// 補足の行の見出し（「警告: …」「hooks: PreToolUse:Bash」など）。
pub(crate) fn aside_title(l: &L10n, aside: &crate::aside::Aside) -> String {
    // 名前の無い出来事でも、見出しが「警告: 」で切れないようにする。tanacode-ex が出す行は、文言の鍵を今の言葉で引く
    // （言語を変えても、その言語で出す）。
    let name = if let Some(key) = aside.key {
        l.t(key)
    } else if aside.name.is_empty() {
        l.t("aside_no_name")
    } else {
        aside.name.clone()
    };
    l.t(aside.kind.label_key()).replace("{name}", &name)
}

/// スマホの画面に出す、届いたファイルの 1 行の知らせ（見出し・ファイルの名前・断ったわけ）。区切りはどれも文言
/// （`sent_files_notice`・`sent_files_separator`・`sent_files_notice_refused`）から取り、言葉ごとの書き方に合わせます。
pub(crate) fn sent_files_notice(l: &L10n, name: &str, sent: &crate::store::SentFiles) -> String {
    let names = sent
        .paths
        .iter()
        .map(|path| {
            path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        })
        .collect::<Vec<_>>()
        .join(&l.t("sent_files_separator"));
    let text = l
        .t("sent_files_notice")
        .replace("{title}", &l.t("sent_files_title").replace("{name}", name))
        .replace("{files}", &names);
    match sent.refusal {
        Some(refusal) => l
            .t("sent_files_notice_refused")
            .replace("{text}", &text)
            .replace("{reason}", &l.t(refusal.reason_key())),
        None => text,
    }
}

/// 「最新へ戻る」で数える、会話の項目の件数。自分の頼み（`ChatItem::User`）は「新しい」に入れない。
/// 考えか補足の行か（遠隔の画面では、会話の行として数えない）。
pub(crate) fn is_aside_like(item: &ChatItem) -> bool {
    matches!(item, ChatItem::Thinking(_) | ChatItem::Aside(_))
}

/// 投稿の下に出す、作業の終わり方の文（`{name}` を名前に替える前の形）と、起きた時刻。
pub(crate) fn work_end_words(
    l: &L10n,
    end: crate::channel::WorkEnd,
    now: u64,
) -> (String, Option<String>) {
    use crate::channel::WorkEnd;
    match end {
        WorkEnd::Quiet => (l.t("ended_without_post"), None),
        WorkEnd::Failed { at } => (l.t("event_failed"), Some(post_clock(at, now))),
        WorkEnd::Unsure { at } => (l.t("event_unsure"), Some(post_clock(at, now))),
        WorkEnd::UsageLimit { at, resume_at } => {
            let text = match resume_at {
                Some(resume) => l
                    .t("event_usage_limit_resume")
                    .replace("{time}", &post_clock(resume, now)),
                None => l.t("event_usage_limit"),
            };
            (text, Some(post_clock(at, now)))
        }
    }
}

/// `/` の候補に出す、MCP の prompt の説明（サーバー・引数・説明）。
fn mcp_prompt_detail(prompt: &mcp::McpPrompt, l: &L10n) -> String {
    let mut parts = vec![
        l.t("command_mcp_prompt")
            .replace("{server}", &prompt.server),
    ];
    let arguments: Vec<String> = prompt
        .arguments
        .iter()
        .map(|argument| {
            if argument.required {
                format!("<{}>", argument.name)
            } else {
                format!("[{}]", argument.name)
            }
        })
        .collect();
    if !arguments.is_empty() {
        parts.push(arguments.join(" "));
    }
    if !prompt.description.is_empty() {
        parts.push(prompt.description.clone());
    }
    parts.join(" · ")
}

/// MCP の OAuth の失敗の訳と、設定の `oauth` の訳を、画面の言葉にします（ロケールのキーに値を差し込む）。
pub(crate) fn localized_text(l: &L10n, reason: &dyn crate::mcp_auth::Localized) -> String {
    let mut text = l.t(reason.locale_key());
    for (name, value) in reason.locale_params() {
        text = text.replace(&format!("{{{name}}}"), &value);
    }
    text
}

/// MCP サーバーの質問の項目の、入力の誤りの文（スマホにも同じ文を返す）。
pub(crate) fn elicitation_problem(l: &L10n, problem: &elicitation::Problem) -> String {
    use elicitation::Problem;
    match problem {
        Problem::Required => l.t("elicitation_required"),
        Problem::TooShort(n) => l.t("elicitation_too_short").replace("{n}", &n.to_string()),
        Problem::TooLong(n) => l.t("elicitation_too_long").replace("{n}", &n.to_string()),
        Problem::Format(_) => l.t("elicitation_format"),
        Problem::Number => l.t("elicitation_number"),
        Problem::Integer => l.t("elicitation_integer"),
        Problem::TooSmall(n) => l.t("elicitation_too_small").replace("{n}", &n.to_string()),
        Problem::TooLarge(n) => l.t("elicitation_too_large").replace("{n}", &n.to_string()),
        Problem::TooFew(n) => l.t("elicitation_too_few").replace("{n}", &n.to_string()),
        Problem::TooMany(n) => l.t("elicitation_too_many").replace("{n}", &n.to_string()),
    }
}

/// 訳せなかったわけ（日本語の文だったときは無し）。
pub(crate) fn failure_reason(l: &L10n, outcome: &crate::translate::Outcome) -> Option<String> {
    use crate::translate::{Error, Outcome};
    let Outcome::Failed {
        error,
        source,
        message,
    } = outcome
    else {
        return None;
    };
    let language = source.as_deref().map_or_else(
        || l.t("translate_source_language"),
        crate::translate::language_name,
    );
    Some(match error {
        Error::SameLanguage => l.t("translate_same_language"),
        Error::NotInstalled => l
            .t("translate_not_installed")
            .replace("{language}", &language),
        Error::Unsupported if source.is_some() => l
            .t("translate_unsupported")
            .replace("{language}", &language),
        Error::Unsupported => l.t("translate_undetected"),
        Error::Failed => l.t("translate_failed").replace(
            "{reason}",
            &message
                .clone()
                .unwrap_or_else(|| l.t("translate_unknown_reason")),
        ),
    })
}
