//! スマホの画面に出すチャンネル・スレッドと、すべてのチャンネルから集めた一覧（スレッド・自分に向いた物・後で見る）、
//! スマホからの投稿と、投稿への操作。
//!
//! - どれも、エージェントの会話と同じ道（`remote_app::Conversation`。開いた物だけを作り、変わった件だけを差分で送る）で
//!   出します。会話の鍵の代わりに、場所の字（[`PhonePlace::key`]）で指します。
//! - 何を未読とするか・受信箱に何を並べるか・スレッドの並びは、Mac の画面と同じ物（`Channel::counts`・`inbox`・
//!   `thread_list`・`saved`）を使い、ここでは決めません。
//! - スマホからの投稿は、Mac の入力欄と同じ `publish_with_images` を通ります（メンションした相手に届く決まりも同じ）。
//! - 投稿を直す・消すのは、自分の投稿だけです（`channel::edit_post`・`delete_post` が書き手を確かめる）。カードの答えは、
//!   スマホに出していたカードの印が今のカードと同じときだけ受けます。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::post_search::ChannelFilter;
use crate::remote_app::{
    self as ra, Conversation, PhonePlace, PhoneRequest, PostDeed, PostRequest, SearchFor,
    SendOutcome,
};
use serde_json::{Value, json};

/// 窓を広げる読みを、同じ所でもう一度頼むまでの間（秒。読めなかったときに、描くたびに頼み直さない）。
const WIDEN_RETRY_SECS: f64 = 30.0;

/// スマホが開いていない一覧を作り直す、いちばん短い間隔（秒）。
const LIST_EVERY: f64 = 5.0;
/// 開いていない一覧を作り直す間隔を、一覧にかかった時間のこの倍より短くしない（画面のスレッドを使う割合を
/// 1% 以下に抑える）。
const LIST_COST_RATIO: f64 = 100.0;

/// スマホに出す物のうち、フレームをまたいで覚えておく物。
#[derive(Default)]
pub(super) struct PhoneChannels {
    /// スレッドの一覧の並び（Mac の一覧の並びとは別に持つ。Mac の一覧は、並びが動いたかで見ている所を合わせるため）。
    threads: crate::thread_list::ThreadList,
    /// 自分に向いた物の一覧（受信箱を作る間だけ入れる）。
    inbox: Vec<crate::inbox::Item>,
    /// 作ってある受信箱に出した投稿を書いた人の鍵。
    inbox_authors: std::collections::BTreeSet<String>,
    /// 作っておいた一覧（`remote_app::LISTS`）。スマホの接続中だけ持つ。
    lists: HashMap<PhonePlace, KeptList>,
    /// 投稿を探した結果（開いている語ごと）。
    pub(super) searches: HashMap<SearchFor, crate::post_search::PostSearch>,
    /// 窓を広げる読みを頼んだチャンネル（頼んだときの窓の頭と、時刻）。
    widening: HashMap<String, (usize, f64)>,
    faces: std::cell::RefCell<Faces>,
}

/// 作っておいた一覧。
struct KeptList {
    shown: Arc<Conversation>,
    /// 作った件数の上限。全部が入っていれば `usize::MAX`。
    depth: usize,
    /// 作った時刻（画面の時刻）と、かかった時間（どちらも秒）。
    at: f64,
    cost: f64,
}

/// 顔とスタンプの絵の覚え。
#[derive(Default)]
struct Faces {
    /// 絵 1 つ（アイコンの ID・スタンプの見た目ごと）の data URL。
    images: HashMap<String, Arc<str>>,
    /// 前に作った物の材料（鍵と絵）と、作った JSON。
    made: Option<(Vec<String>, Arc<str>)>,
}

impl TanacodeApp {
    /// スマホが開いている場所を出す用意: スレッドの並びと受信箱を集め、上へ送って足りなくなった投稿を読み足す。
    pub(super) fn prepare_phone_places(&mut self, now: f64) {
        let places = self.remote_app.opened_places();
        self.prepare_phone_lists(&places, now);
        self.search_for_phone(&places);
        for place in &places {
            let PhonePlace::Channel(id) = place else {
                continue;
            };
            let Some(index) = self.phone_channel(id) else {
                continue;
            };
            let first = self.core.channels[index].posts.first();
            let asked = self.phone.widening.get(id);
            if first == 0
                || self.core.channels[index].top_level().count()
                    >= self.remote_app.depth(&place.key())
                || asked.is_some_and(|(at, since)| *at == first && now - since < WIDEN_RETRY_SECS)
            {
                continue;
            }
            self.phone.widening.insert(id.clone(), (first, now));
            self.widen_for_spacer(index);
        }
    }

    /// 一覧を作っておく。開いている物は毎回、開いていない物は `LISTS_AHEAD` だけを間隔をあけて
    /// 作り直す。作り直すための再描画は頼まない（スマホが開くと画面が起きて、必ずここで作り直す）。
    fn prepare_phone_lists(&mut self, places: &[PhonePlace], now: f64) {
        let started = std::time::Instant::now();
        let cost: f64 = self.phone.lists.values().map(|list| list.cost).sum();
        let every = LIST_EVERY.max(cost * LIST_COST_RATIO);
        let mut made = false;
        if !places.contains(&PhonePlace::Inbox) {
            self.phone.inbox_authors.clear();
        }
        for place in ra::LISTS {
            let open = places.contains(&place);
            if !open && !ra::LISTS_AHEAD.contains(&place) {
                self.phone.lists.remove(&place);
                continue;
            }
            let kept = self.phone.lists.get(&place);
            if open || kept.is_none_or(|list| now - list.at >= every) {
                self.make_phone_list(place, now);
                made = true;
            }
        }
        if made {
            self.remote_app
                .stall()
                .record(crate::stall::Wait::Lists, started.elapsed());
        }
    }

    /// 一覧を 1 つ作り直す。
    pub(super) fn make_phone_list(&mut self, place: PhonePlace, now: f64) {
        let started = std::time::Instant::now();
        let depth = self.remote_app.depth(&place.key());
        let total = match place {
            PhonePlace::Threads => {
                self.phone.threads.refresh(&self.core.channels);
                self.phone.threads.rows().len()
            }
            PhonePlace::Inbox => {
                let collected = crate::inbox::collect_all(
                    &self.core.channels,
                    &|key: &str| self.core.agent_live(key),
                    self.core.agent_awaits(),
                );
                self.core.send_inbox_bodies(collected.wanted);
                self.phone.inbox = collected.items;
                self.phone.inbox_authors = self
                    .phone
                    .inbox
                    .iter()
                    .take(depth)
                    .map(|item| member_key(&item.from).to_owned())
                    .collect();
                self.phone.inbox.len()
            }
            PhonePlace::Later => self.core.saved.all().len(),
            // 一覧ではない場所は、開いている間だけ `remote_snapshot` が作る。
            PhonePlace::Search(_) | PhonePlace::Channel(_) | PhonePlace::Thread { .. } => return,
        };
        let shown = self.phone_place(&place);
        self.phone.inbox = Vec::new();
        if let Some(shown) = shown {
            let list = KeptList {
                shown: Arc::new(shown),
                depth: if total > depth { depth } else { usize::MAX },
                at: now,
                cost: started.elapsed().as_secs_f64(),
            };
            self.phone.lists.insert(place, list);
        }
    }

    /// 作ってある一覧（鍵・中身・作った件数の上限）。
    pub(super) fn phone_lists(
        &self,
    ) -> impl Iterator<Item = (String, Arc<Conversation>, usize)> + '_ {
        self.phone
            .lists
            .iter()
            .map(|(place, list)| (place.key(), list.shown.clone(), list.depth))
    }

    /// 作っておいた一覧を捨てる（スマホの接続が無くなった）。捨てる物があれば真。
    pub(super) fn forget_phone_lists(&mut self) -> bool {
        self.phone.inbox_authors.clear();
        !std::mem::take(&mut self.phone.lists).is_empty()
    }

    /// スマホが開いている語で投稿を探す（語を開いたときに 1 回だけ。裏の糸で探し、届いたら次に出すときに受ける）。
    /// 探すのは、Mac の「検索」のタブと同じく、アーカイブしていないチャンネル。
    fn search_for_phone(&mut self, places: &[PhonePlace]) {
        let wanted: Vec<&SearchFor> = places
            .iter()
            .filter_map(|place| match place {
                PhonePlace::Search(wanted) => Some(wanted),
                _ => None,
            })
            .collect();
        self.phone
            .searches
            .retain(|search, _| wanted.contains(&search));
        for wanted in wanted {
            if let Some(search) = self.phone.searches.get_mut(wanted) {
                search.receive();
                continue;
            }
            let open: Vec<String> = self
                .core
                .channels
                .iter()
                .filter(|channel| !channel.archived)
                .map(|channel| channel.id.clone())
                .collect();
            let archived: Vec<(String, String)> = if wanted.archived {
                self.core
                    .closed_archived_channels()
                    .into_iter()
                    .map(|(_, id, name)| (id, name))
                    .collect()
            } else {
                Vec::new()
            };
            let mut search = crate::post_search::PostSearch::default();
            search.include_archived = wanted.archived;
            if let Some(channel) = &wanted.channel {
                search.channel = ChannelFilter::One(channel.clone());
            }
            let ids: Vec<String> = archived.iter().map(|(id, _)| id.clone()).collect();
            let channels = search.channel_ids(&open, &ids);
            // 場所の名前に使う（投稿からは、アーカイブしたチャンネルの名前が分からない）。
            search.archived(|| archived);
            let author = wanted.author.as_ref().map(|key| match key.as_str() {
                channel_memo::USER => Member::User,
                key => Member::Agent(key.to_owned()),
            });
            self.core
                .start_post_search(&mut search, wanted.text.clone(), channels, author);
            self.phone.searches.insert(wanted.clone(), search);
        }
    }

    /// 場所の中身を、まだ用意しているところか（スマホには、無いと出さずに待たせる）。
    pub(super) fn phone_preparing(&self, place: &PhonePlace) -> bool {
        let PhonePlace::Search(query) = place else {
            return false;
        };
        self.phone
            .searches
            .get(query)
            .is_none_or(|search| search.searching)
    }

    /// スマホが、このチャンネル（ID）の投稿の列を開いているか（開いている間は、読み足した所を捨てない）。
    pub(super) fn phone_reads(&self, channel: &str) -> bool {
        self.remote_app
            .opened_agents()
            .contains(&PhonePlace::Channel(channel.to_owned()).key())
    }

    /// 一覧にある（アーカイブしていない）チャンネルの位置。
    pub(super) fn phone_channel(&self, id: &str) -> Option<usize> {
        self.core
            .channel_index(id)
            .filter(|&index| !self.core.channels[index].archived)
    }

    /// 名前（頭の `@` を付けない）。
    fn phone_name(&self, member: &Member) -> String {
        let name = self.core.member_name(member);
        name.strip_prefix('@').map(str::to_owned).unwrap_or(name)
    }

    /// 書いた人（スマホは `key` で顔を引く。人は `user`）。
    fn phone_member(&self, member: &Member) -> Value {
        json!({ "key": member_key(member), "name": self.phone_name(member) })
    }

    /// 一覧に足す、受信箱とスレッドの未読。
    pub(super) fn phone_unread(&self) -> Value {
        let inbox = crate::inbox::counts(
            &self.core.channels,
            &|key: &str| self.core.agent_live(key),
            self.core.awaiting_agents().count(),
        );
        let threads = self
            .core
            .channels
            .iter()
            .filter(|channel| !channel.archived)
            .map(|channel| channel.counts().thread_summary())
            .fold(channel::Unread::default(), |sum, unread| channel::Unread {
                mentions: sum.mentions + unread.mentions,
                new_posts: sum.new_posts || unread.new_posts,
            });
        json!({
            "awaits": inbox.awaits,
            "mentions": inbox.mentions,
            "threads": { "mentions": threads.mentions, "new": threads.new_posts },
            "later": self
                .core.saved
                .ordered()
                .iter()
                .filter(|item| item.done_at.is_none())
                .count(),
        })
    }

    /// 場所 `place` に出す中身。無い（アーカイブした・消えた）なら `None`。
    pub(super) fn phone_place(&self, place: &PhonePlace) -> Option<Conversation> {
        let depth = self.remote_app.depth(&place.key());
        match place {
            PhonePlace::Threads => Some(self.phone_threads(depth)),
            PhonePlace::Inbox => Some(self.phone_inbox(depth)),
            PhonePlace::Later => Some(self.phone_later(depth)),
            PhonePlace::Search(query) => Some(self.phone_search(query, depth)),
            PhonePlace::Channel(id) => Some(self.phone_top(self.phone_channel(id)?, depth)),
            PhonePlace::Thread { channel, root } => {
                self.phone_thread(self.phone_channel(channel)?, root, depth)
            }
        }
    }

    /// チャンネルなどの場所で、ファイルの頼み（添付・投稿の画像）に使う作業フォルダ。チャンネルのフォルダが決まって
    /// いなければ、添えたファイルの置き場を基にする。
    pub(super) fn phone_workspace(
        &self,
        place: &PhonePlace,
    ) -> Option<crate::remote_contents::Workspace> {
        let index = self.phone_channel(place.posts()?.0)?;
        Some(crate::remote_contents::Workspace {
            root: self
                .core
                .channel_workspace(&self.core.channels[index])
                .or_else(|| self.core.post_images_dir.clone())?,
            added: Vec::new(),
        })
    }

    /// チャンネル直下の投稿。
    fn phone_top(&self, index: usize, depth: usize) -> Conversation {
        let channel = &self.core.channels[index];
        let counts = channel.counts();
        let posts: Vec<&Post> = channel.top_level().collect();
        let skip = posts.len().saturating_sub(depth);
        let now = store::now_secs();
        let items: Vec<Value> = posts[skip..]
            .iter()
            .map(|post| self.phone_post(index, post, Some(&counts), now))
            .collect();
        let place = PhonePlace::Channel(channel.id.clone());
        let mut head = self.phone_head(index, &place);
        head["title"] = json!(channel.name);
        head["more"] = json!(skip > 0 || channel.posts.first() > 0);
        head["unread"] = json!(channel.first_unread(channel::ReadPlace::Top));
        head["last"] = json!(last_shown(&posts));
        Conversation::new(&head, skip, &items)
    }

    /// スレッド（根の投稿と返信）。根の投稿が無ければ `None`。
    fn phone_thread(&self, index: usize, root: &str, depth: usize) -> Option<Conversation> {
        let channel = &self.core.channels[index];
        let posts = channel.thread_any(root);
        let first = posts.first().filter(|post| post.id == root)?;
        if first.parent.is_some() || (first.deleted() && posts.len() == 1) {
            return None;
        }
        // 根はいつも出し、返信は新しい方から出す。
        let skip = (posts.len() - 1).saturating_sub(depth);
        let now = store::now_secs();
        let items: Vec<Value> = std::iter::once(first)
            .chain(&posts[1 + skip..])
            .map(|post| self.phone_post(index, post, None, now))
            .collect();
        let place = PhonePlace::of(&channel.id, Some(root));
        let mut head = self.phone_head(index, &place);
        head["title"] = json!(self.core.thread_names.get(root));
        head["replies"] = json!(posts.len() - 1);
        head["skipped"] = json!(skip);
        head["more"] = json!(skip > 0);
        head["unread"] = json!(channel.first_unread(channel::ReadPlace::Thread(root)));
        head["last"] = json!(last_shown(&posts[1..].iter().collect::<Vec<_>>()));
        Some(Conversation::new(&head, 0, &items))
    }

    /// チャンネルとスレッドに共通の頭（名前・メンションできるメンバー・作業中のメンバー）。
    fn phone_head(&self, index: usize, place: &PhonePlace) -> Value {
        let channel = &self.core.channels[index];
        let root = place.posts().and_then(|(_, root)| root);
        let members: Vec<Value> = self
            .core
            .mention_candidates(index)
            .into_iter()
            .map(|(name, member)| json!({ "key": member_key(&member), "name": name }))
            .collect();
        // スレッドでは、そのスレッドの投稿から始めた作業だけを出す。
        let busy: Vec<&str> = self
            .core
            .agents
            .iter()
            .filter(|agent| agent.busy && !agent.archived && agent.channel == channel.id)
            .filter(|agent| root.is_none_or(|root| started_in_thread(agent, channel, root)))
            .map(|agent| agent.name.as_str())
            .collect();
        // スレッドでは、Mac のスレッドの入力欄の上に出すカード（MCP の質問・ブラウザの操作の頼み）も出す。
        let asks = root.map_or_else(Vec::new, |root| {
            self.phone_thread_asks(&CardPost {
                channel: channel.id.clone(),
                root: root.to_owned(),
            })
        });
        json!({
            "key": place.key(),
            "kind": if root.is_some() { "thread" } else { "channel" },
            "channel": channel.id,
            "name": channel.name,
            "root": root,
            "members": members,
            "working": busy,
            "asks": asks,
            "translates": self.core.translations.borrow().available(),
            "scheduled": self.phone_scheduled_posts(index, root),
        })
    }

    /// 投稿 1 件。`counts` があれば（チャンネル直下）、返信のまとめを付ける。
    fn phone_post(
        &self,
        index: usize,
        post: &Post,
        counts: Option<&channel::ChannelCounts>,
        now: u64,
    ) -> Value {
        let mut item = json!({
            "kind": "post",
            "row": post.id,
            "from": self.phone_member(&post.author),
            "time": post.created_at,
            "text": "",
        });
        if let Some(summary) = counts.and_then(|counts| ThreadSummary::of(counts, &post.id)) {
            item["replies"] = json!({
                "count": summary.count,
                "last": summary.last_at,
                "unread": summary.mentions > 0 || summary.new_replies > 0,
                "faces": summary.participants.iter().take(3).map(member_key).collect::<Vec<_>>(),
            });
        }
        if post.deleted() {
            item["deleted"] = json!(true);
            return item;
        }
        item["text"] = json!(ra::clip(&post.text));
        if post.text.chars().nth(ra::MAX_TEXT).is_some() {
            item["cut"] = json!(true);
        }
        if post.edited_at.is_some() {
            item["edited"] = json!(true);
        }
        if self.core.saved.is_open(&post.id) {
            item["saved"] = json!(true);
        }
        if let Some(at) = self
            .core
            .saved
            .get(&post.id)
            .and_then(|item| item.pending_remind())
        {
            item["remind"] = json!(at);
        }
        if let Some(name) = self.core.thread_names.get(&post.id) {
            item["thread_name"] = json!(name);
        }
        if !post.reactions.is_empty() {
            item["stamps"] = post
                .reactions
                .iter()
                .map(|reaction| {
                    let names: Vec<String> = reaction
                        .by
                        .iter()
                        .map(|member| self.phone_name(member))
                        .collect();
                    json!({
                        "name": reaction.stamp,
                        "count": reaction.by.len(),
                        "mine": reaction.by.contains(&Member::User),
                        "by": names.join(", "),
                    })
                })
                .collect();
        }
        let files: Vec<channel::Attached> = post.attached().collect();
        if !files.is_empty() {
            item["files"] = files
                .iter()
                .map(|attached| {
                    let file = self.core.file_for_phone(attached);
                    let shown = self.core.shown(attached);
                    // スマホで開ける大きさの画像は、その場に絵で出す（種類を調べない貼った画像と、確かめている間は `picture`）。
                    let image = shown.info.map_or(shown.picture, |info| {
                        info.kind == crate::post_file::Kind::Image
                            && info.size <= crate::remote_contents::MAX_IMAGE_BYTES
                    });
                    json!({
                        "path": file.path,
                        "name": file.name,
                        "note": file.note,
                        "image": image,
                        "video": file.video,
                        "checking": shown.checking,
                        "version": shown.version.map(|version| format!("{version:x}")),
                    })
                })
                .collect();
        }
        if let Some(quote) = &post.quote {
            let view = self.core.quote_view(index, quote, now);
            item["quote"] =
                entry_quote::for_phone(&self.core.l, (quote.post.as_str(), quote.part), &view);
        }
        if let Some(card) = &post.card
            && let Some(card) = self.phone_card(post, card)
        {
            item["card"] = card;
        }
        let quiet = self.core.work_ends(post);
        if !quiet.is_empty() {
            item["quiet"] = quiet
                .iter()
                .map(|(name, end, _)| {
                    let (text, time) = work_end_words(&self.core.l, *end, now);
                    let text = text.replace("{name}", name);
                    match time {
                        Some(time) => format!("{text} {time}"),
                        None => text,
                    }
                })
                .collect();
        }
        item
    }

    /// 投稿のカード。答えを待っていれば答えるための中身、答えたあとなら題と答え、記録なら題と行。
    fn phone_card(&self, post: &Post, card: &crate::card::Card) -> Option<Value> {
        use crate::card::CardKind;
        let l = &self.core.l;
        let title = match &card.kind {
            CardKind::Permission { detail, .. } => l.t(permission_title_key(detail)),
            CardKind::Question { .. } => l.t("question_title"),
            CardKind::PastPlan { .. } => l.t("permission_plan"),
            CardKind::MasterLog { member, entries } => {
                let name = self
                    .core
                    .agent_index(member)
                    .map_or(card.label.as_str(), |index| &self.core.agents[index].name);
                let key = if entries.len() == 1 {
                    "master_log_title_one"
                } else {
                    "master_log_title"
                };
                let skip = entries.len().saturating_sub(ra::MAX_TOOL_ROWS);
                return Some(json!({
                    "state": "log",
                    "title": l
                        .t(key)
                        .replace("{name}", name)
                        .replace("{count}", &entries.len().to_string()),
                    "rows": entries[skip..]
                        .iter()
                        .map(|entry| truncate_chars(&entry.target, 200))
                        .collect::<Vec<_>>(),
                }));
            }
            CardKind::Unknown(_) => return None,
        };
        if !card.waiting() {
            let answered = card.answered.as_ref();
            let answers = answered.map_or(&[][..], |answered| &answered.answers);
            let text = if answers.is_empty() {
                answered.map_or_else(
                    || l.t("plan_mode_removed"),
                    |answered| answered.text.clone(),
                )
            } else {
                answers
                    .iter()
                    .map(|item| item.answer.as_str())
                    .collect::<Vec<_>>()
                    .join(" · ")
            };
            // 頼んだエージェントがもういなければ、答えは届いていない（Mac のカードと同じ文を先に出す）。
            let undelivered = answered.is_some_and(|answered| answered.delivered == Some(false));
            let gone = l.t("card_agent_gone");
            let text = if undelivered && text != gone {
                format!("{gone} · {text}")
            } else {
                text
            };
            return Some(json!({
                "state": "answered",
                "title": title,
                "text": ra::clip(&text),
                "undelivered": undelivered,
                "declined": answered.is_none_or(|answered| answered.declined),
            }));
        }
        let id = card_id(post, card);
        match &card.kind {
            CardKind::Permission {
                description,
                detail,
                ..
            } => {
                let mut shown = PhonePermission::of(description.as_deref(), detail).card();
                shown["state"] = json!("permission");
                shown["id"] = json!(id);
                shown["title"] = json!(title);
                shown["agent"] = json!(card.label);
                shown["session"] = json!(crate::session_scope::label(detail, l));
                Some(shown)
            }
            CardKind::Question { questions } => Some(json!({
                "state": "question",
                "id": id,
                "title": title,
                "agent": card.label,
                "questions": phone_questions(questions),
            })),
            _ => None,
        }
    }

    /// スレッドの一覧（最後の返信が新しい順）。
    fn phone_threads(&self, depth: usize) -> Conversation {
        let rows = self.phone.threads.rows();
        let shown = &rows[..rows.len().min(depth)];
        self.core.prefetch_thread_rows(shown);
        let items: Vec<Value> = shown
            .iter()
            .filter_map(|row| {
                let index = self.core.channel_index(&row.channel)?;
                let channel = &self.core.channels[index];
                let counts = channel.counts();
                let summary = ThreadSummary::of(&counts, &row.root)?;
                let last = counts
                    .thread(&row.root)
                    .and_then(|fold| fold.last.as_ref())
                    .and_then(|last| channel.last_reply(last))
                    .filter(|post| !post.deleted());
                Some(json!({
                    "kind": "thread",
                    "row": row.root,
                    "open": PhonePlace::of(&channel.id, Some(&row.root)).key(),
                    "where": format!("#{}", channel.name),
                    "title": self
                        .core.thread_label(index, &row.root, BODY_PREVIEW_CHARS)
                        .unwrap_or_else(|| self.core.l.t("tab_thread")),
                    "count": summary.count,
                    "time": summary.last_at,
                    "mentions": summary.mentions,
                    "unread": summary.mentions > 0 || summary.new_replies > 0,
                    "from": last.as_ref().map(|post| self.phone_member(&post.author)),
                    "text": last.as_ref().map(|post| self.phone_preview(post)),
                }))
            })
            .collect();
        self.phone_view(&PhonePlace::Threads, rows.len() > shown.len(), &items)
    }

    /// 自分に向いた物の一覧（Mac の受信箱の「すべて」と同じ並び）。
    fn phone_inbox(&self, depth: usize) -> Conversation {
        use crate::inbox::{Kind, Place};
        let all = &self.phone.inbox;
        let items: Vec<Value> = all
            .iter()
            .take(depth)
            .filter_map(|item| {
                let (open, post, place) = match &item.place {
                    Place::Post {
                        channel,
                        root,
                        post,
                    } => (
                        PhonePlace::of(channel, Some(root.as_deref().unwrap_or(post))).key(),
                        Some(post.as_str()),
                        self.core.place_of(self.core.channel_index(channel)?, root.as_deref()),
                    ),
                    Place::Agent(key) => (key.clone(), None, self.core.l.t("inbox_agent_place")),
                };
                let kind = match item.kind {
                    Kind::Await => "await",
                    Kind::Mention => "mention",
                    Kind::Stamp => "stamp",
                };
                let text = match (&item.place, item.loading) {
                    (_, true) => self.core.l.t("posts_loading"),
                    (Place::Post { .. }, _) => body_preview(&item.text),
                    (Place::Agent(_), _) => one_line(&item.text),
                };
                Some(json!({
                    "kind": "news",
                    "row": format!("{kind}/{}/{}/{}", open, post.unwrap_or_default(), item.stamp.as_deref().unwrap_or_default()),
                    "what": kind,
                    "open": open,
                    "post": post,
                    "where": place,
                    "from": (!item.loading).then(|| self.phone_member(&item.from)),
                    "text": text,
                    "stamp": item.stamp,
                    "time": item.at,
                    "unread": item.unread,
                }))
            })
            .collect();
        self.phone_view(&PhonePlace::Inbox, all.len() > depth, &items)
    }

    /// 後で見る投稿の一覧（完了にした物は最後）。
    fn phone_later(&self, depth: usize) -> Conversation {
        // 完了にした物は下に続く（`ordered`）。
        let open = self.core.saved.ordered();
        for channel in self
            .core
            .channels
            .iter()
            .filter(|channel| channel.posts.first() > 0)
        {
            channel.prefetch_far(
                open.iter()
                    .take(depth)
                    .filter(|item| item.channel == channel.id)
                    .map(|item| item.post.as_str()),
            );
        }
        let items: Vec<Value> = open
            .iter()
            .take(depth)
            .filter_map(|item| {
                let index = self.phone_channel(&item.channel)?;
                let post = self.core.channels[index]
                    .find_any(&item.post)
                    .filter(|post| !post.deleted())?;
                let root = post.parent.as_deref();
                Some(json!({
                    "kind": "news",
                    "row": item.post,
                    "what": "later",
                    "done": item.done_at.is_some(),
                    "remind": item.pending_remind(),
                    "open": PhonePlace::of(&item.channel, Some(root.unwrap_or(&item.post))).key(),
                    "post": item.post,
                    "where": self.core.place_of(index, root),
                    "from": self.phone_member(&post.author),
                    "text": self.phone_preview(&post),
                    "time": post.created_at,
                    "unread": false,
                }))
            })
            .collect();
        self.phone_view(&PhonePlace::Later, open.len() > depth, &items)
    }

    /// 投稿を探した結果（合う順は Mac の「検索」のタブと同じ）。
    fn phone_search(&self, query: &SearchFor, depth: usize) -> Conversation {
        let search = self.phone.searches.get(query);
        let archived: HashMap<&String, &String> = search
            .into_iter()
            .flat_map(|search| search.known_archived())
            .map(|(id, name)| (id, name))
            .collect();
        let hits: Vec<&crate::db::Hit> = search
            .and_then(|search| search.hits.as_ref())
            .into_iter()
            .flatten()
            .filter(|hit| !self.core.search_hit_deleted(hit))
            .collect();
        let items: Vec<Value> = hits
            .iter()
            .take(depth)
            .filter_map(|hit| {
                let post = &hit.post;
                let root = post.parent.as_deref();
                // アーカイブしたチャンネルの投稿は、見せるだけ（開くには、チャンネルを復元する）。
                let (open, place) = match self.phone_channel(&hit.channel) {
                    Some(index) => (
                        Some(PhonePlace::of(&hit.channel, Some(root.unwrap_or(&post.id))).key()),
                        self.core.place_of(index, root),
                    ),
                    None => (
                        None,
                        self.core
                            .l
                            .t("post_search_archived_place")
                            .replace("{channel}", archived.get(&hit.channel)?),
                    ),
                };
                Some(json!({
                    "kind": "news",
                    "row": post.id,
                    "what": "search",
                    "open": open,
                    "post": post.id,
                    "where": place,
                    "from": self.phone_member(&post.author),
                    "text": self.phone_preview(post),
                    "time": post.created_at,
                    "unread": false,
                }))
            })
            .collect();
        let place = PhonePlace::Search(query.clone());
        self.phone_view(&place, hits.len() > depth, &items)
    }

    /// 一覧の場所の中身。
    fn phone_view(&self, place: &PhonePlace, more: bool, items: &[Value]) -> Conversation {
        let head = json!({ "key": place.key(), "kind": "view", "more": more });
        Conversation::new(&head, 0, items)
    }

    /// 一覧の行に出す、投稿の書き出し（文が無ければ、添えた物の数）。
    fn phone_preview(&self, post: &Post) -> String {
        match body_preview(&post.text) {
            text if text.is_empty() && !post.images.is_empty() => {
                self.core.l.tn("drafts_images", post.images.len())
            }
            text => text,
        }
    }

    /// 開いている場所と、作ってある受信箱に出す投稿を書いた人（アーカイブした・消えたエージェントの顔も出すため）。
    pub(super) fn phone_authors(&self) -> std::collections::BTreeSet<String> {
        let mut authors = self.phone.inbox_authors.clone();
        for place in self.remote_app.opened_places() {
            if let Some((channel, _)) = place.posts()
                && let Some(index) = self.phone_channel(channel)
            {
                let posts = self.core.channels[index].posts.iter();
                authors.extend(posts.map(|post| member_key(&post.author).to_owned()));
            }
        }
        // 検索の結果は、開いている語の分だけを持っている。
        let hits = self.phone.searches.values();
        let hits = hits.filter_map(|search| search.hits.as_ref()).flatten();
        authors.extend(hits.map(|hit| member_key(&hit.post.author).to_owned()));
        authors
    }

    /// スマホに出す顔（`shown` は、開いている場所に出した投稿を書いた人）とスタンプの絵。材料が変わらなければ、
    /// 前に作った物をそのまま返す。
    pub(super) fn phone_faces(&self, shown: &std::collections::BTreeSet<String>) -> Arc<str> {
        let mut keys = shown.clone();
        keys.extend(
            self.core
                .agents
                .iter()
                .filter(|agent| !agent.archived)
                .map(|agent| agent.key.clone()),
        );
        let people: Vec<(String, Avatar, usize)> = keys
            .into_iter()
            .filter(|key| key != USER_KEY)
            .map(|key| {
                let (avatar, fallback) = self.core.avatar_of(&Member::Agent(key.clone()));
                (key, avatar, fallback)
            })
            .collect();
        let stamps = self.core.stamps();
        let mut parts: Vec<String> = people
            .iter()
            .map(|(key, avatar, _)| format!("{key} {}", avatar.id()))
            .collect();
        parts.extend(stamps.iter().map(|stamp| {
            let (label, meaning) = (stamp.label(&self.core.l), stamp.shown_meaning(&self.core.l));
            format!("{:?} {} {label} {meaning}", stamp.look, stamp.name)
        }));
        let mut faces = self.phone.faces.borrow_mut();
        if let Some((made, json)) = &faces.made
            && *made == parts
        {
            return json.clone();
        }
        let mut image = |id: String, make: &dyn Fn() -> Option<String>| -> Arc<str> {
            faces
                .images
                .entry(id)
                .or_insert_with(|| Arc::from(make().unwrap_or_default()))
                .clone()
        };
        let members: serde_json::Map<String, Value> = people
            .iter()
            .map(|(key, avatar, fallback)| {
                let url = image(format!("{} {fallback}", avatar.id()), &|| {
                    crate::face_image::avatar_url(
                        avatar,
                        *fallback,
                        self.core.avatars_dir.as_deref(),
                    )
                });
                (key.clone(), json!(&*url))
            })
            .collect();
        let stamps: Vec<Value> = stamps
            .iter()
            .map(|stamp| {
                let url = image(format!("stamp {:?}", stamp.look), &|| {
                    crate::face_image::stamp_url(stamp, self.core.stamps_dir.as_deref())
                });
                json!({
                    // `name` は投稿に付けるときの識別子で、画面には `label` を出す。
                    "name": stamp.name,
                    "label": stamp.label(&self.core.l),
                    "meaning": stamp.shown_meaning(&self.core.l),
                    "image": &*url,
                    // 既読はアプリが付ける物なので、選ぶ一覧には出さない。
                    "auto": stamp.name == stamp::SEEN,
                })
            })
            .collect();
        let json: Arc<str> = Arc::from(json!({ "members": members, "stamps": stamps }).to_string());
        faces.made = Some((parts, json.clone()));
        json
    }

    /// スマホからの投稿。Mac の入力欄と同じ道で投稿し、メンションした相手に届けます。始められなければ、写しを送る前の形に
    /// 残してわけを返します（スマホは文と添付を入力欄に残す）。
    pub(super) fn post_from_phone(
        &mut self,
        place: &PhonePlace,
        request: &PhoneRequest,
        now: f64,
    ) -> SendOutcome {
        let found = place
            .posts()
            .and_then(|(channel, root)| Some((self.phone_channel(channel)?, root)));
        let Some((index, root)) = found else {
            return SendOutcome::refused(self.core.l.t("remote_app_not_found"));
        };
        let gone = |root: &str| {
            self.core.channels[index]
                .find_any(root)
                .is_none_or(|post| post.parent.is_some())
        };
        if root.is_some_and(gone) {
            return SendOutcome::refused(self.core.l.t("remote_app_not_found"));
        }
        let (items, shown_once) = match self.phone_attachments(&request.files) {
            Ok(found) => found,
            Err(refused) => return refused,
        };
        let Some(placed) = self.place_attachments("post", &items) else {
            return SendOutcome::refused(self.core.l.t("post_images_failed"));
        };
        self.publish_with_images(
            index,
            Member::User,
            NewPost {
                text: request.text.clone(),
                parts: request.parts(),
                parent: root.map(str::to_owned),
                images: PostImages::Saved(placed.names),
                files: Vec::new(),
                quote: request.quote.clone(),
            },
            now,
        );
        shown_once.iter().for_each(|file| file.discard());
        SendOutcome::Started
    }

    /// 投稿への操作をして、返事をします。返事の `state` は、済んだ（`done`）・断った（`refused` とわけ）・もう無い
    /// （`gone`）・全文（`text`）のどれか。
    pub(super) fn answer_post_request(&mut self, request: &PostRequest, now: f64) {
        let value = match self.phone_channel(&request.channel) {
            Some(index) => self.do_post_deed(index, &request.post, &request.deed, now),
            None => json!({ "state": "gone" }),
        };
        request.answer.send(value);
    }

    fn do_post_deed(&mut self, index: usize, post: &str, deed: &PostDeed, now: f64) -> Value {
        let done = || json!({ "state": "done" });
        let gone = || json!({ "state": "gone" });
        let refused = |reason: String| json!({ "state": "refused", "reason": reason });
        let live = self.core.channels[index]
            .find_any(post)
            .filter(|post| !post.deleted())
            .map(|post| (post.parent.clone(), post.author.clone(), post.text.clone()));
        let Some((root, author, text)) = live else {
            return gone();
        };
        match deed {
            PostDeed::React { stamp, on } => {
                match self.react(index, post, stamp, Member::User, *on, now) {
                    Ok(_) => done(),
                    Err(reason) => refused(reason),
                }
            }
            PostDeed::Edit { text: new } => {
                if author != Member::User {
                    return refused(self.core.l.t("remote_app_not_own"));
                }
                match self.edit_own_post(index, post, new.clone()) {
                    Ok(Some(Ok(_))) => done(),
                    Ok(Some(Err(reason))) => refused(reason),
                    Ok(None) => gone(),
                    Err(_) => refused(self.core.l.t("remote_app_error_failed")),
                }
            }
            PostDeed::Delete => {
                if author != Member::User {
                    return refused(self.core.l.t("remote_app_not_own"));
                }
                match self.delete_post(index, post, &Member::User) {
                    Ok(Ok(())) => done(),
                    Ok(Err(reason)) => refused(reason),
                    Err(_) => refused(self.core.l.t("remote_app_error_failed")),
                }
            }
            PostDeed::Read => {
                // スマホに出ていた最後の投稿のあとに、もう次が来ていれば進めない（それも出てから、また頼まれる）。
                // 根の投稿だけを読んだとき（スレッドの画面の一番上）は、返信の既読は動かさない。
                let place = root.as_deref();
                let last = self.core.channels[index]
                    .posts
                    .iter()
                    .rev()
                    .find(|other| other.parent.as_deref() == place && !other.deleted());
                if last.is_some_and(|last| last.id == post) {
                    self.on_core(|core| core.read_to_end(index, place));
                    let id = self.core.channels[index].id.clone();
                    self.core
                        .notices
                        .retain(|notice| notice.channel != id || notice.root.as_deref() != place);
                }
                done()
            }
            PostDeed::Save { on } => {
                let channel = self.core.channels[index].id.clone();
                if *on {
                    self.core.saved.save(post, &channel, store::now_secs());
                } else {
                    self.core.saved.remove(post);
                }
                self.save_saved();
                done()
            }
            PostDeed::Text => json!({ "state": "text", "text": text }),
            PostDeed::Quote { pick } => self.quote_post_for_phone(index, post, *pick),
            PostDeed::Remind { at } => {
                let now = store::now_secs();
                if at.is_some_and(|at| at <= now) {
                    return refused(self.core.l.t("schedule_past"));
                }
                let channel = self.core.channels[index].id.clone();
                match at {
                    Some(at) => self.core.saved.remind(post, &channel, *at, now),
                    None => self.core.saved.cancel_remind(post),
                }
                self.save_saved();
                done()
            }
            PostDeed::Done { on } => {
                if self.core.saved.get(post).is_none() {
                    return gone();
                }
                let (channel, now) = (self.core.channels[index].id.clone(), store::now_secs());
                if *on {
                    self.core.saved.done(post, now);
                } else {
                    // 完了を外して戻す（知らせる時刻は残る）。
                    self.core.saved.save(post, &channel, now);
                }
                self.save_saved();
                done()
            }
            PostDeed::ThreadName { name } => {
                if root.is_some() {
                    return gone();
                }
                if self.name_thread(index, post, name) {
                    done()
                } else {
                    refused(self.core.l.t("save_failed"))
                }
            }
            PostDeed::CardText { id } => {
                let Some(card) = self.waiting_card(index, post, id) else {
                    return gone();
                };
                let crate::card::CardKind::Permission {
                    description,
                    detail,
                    ..
                } = &card.kind
                else {
                    return gone();
                };
                PhonePermission::of(description.as_deref(), detail)
                    .whole()
                    .unwrap_or_else(gone)
            }
            PostDeed::Permission { id, reply, whole } => {
                let Some(card) = self.waiting_card(index, post, id) else {
                    return gone();
                };
                let crate::card::CardKind::Permission {
                    description,
                    detail,
                    ..
                } = &card.kind
                else {
                    return gone();
                };
                if !PhonePermission::of(description.as_deref(), detail).accepts(reply, *whole) {
                    return refused(self.core.l.t("remote_app_permission_unread"));
                }
                let Some(answer) = phone_permission(detail, reply) else {
                    return gone();
                };
                self.answer_card(index, post, CardReply::Permission(answer));
                done()
            }
            PostDeed::Question { id, answers } => {
                let Some(card) = self.waiting_card(index, post, id) else {
                    return gone();
                };
                let crate::card::CardKind::Question { questions } = &card.kind else {
                    return gone();
                };
                let reply = match answers {
                    None => CardReply::Dismiss,
                    Some(answers) => match phone_answers(questions, answers) {
                        Some(answers) => CardReply::Question(answers),
                        None => return refused(self.core.l.t("remote_app_error_bad_request")),
                    },
                };
                self.answer_card(index, post, reply);
                done()
            }
        }
    }

    /// 答えを待っているカードのうち、スマホに出していた物（印 `id`）と同じ物。
    fn waiting_card(&self, index: usize, post: &str, id: &str) -> Option<crate::card::Card> {
        let post = self.core.channels[index].find(post)?;
        let card = post.card.as_ref().filter(|card| card.waiting())?;
        (card_id(post, card) == id).then(|| card.clone())
    }
}

/// 人の顔と、メンションの相手としての鍵（エージェントは保存用 ID）。
const USER_KEY: &str = "user";

fn member_key(member: &Member) -> &str {
    match member {
        Member::User => USER_KEY,
        Member::Agent(key) => key,
    }
}

/// 出している最後の、消していない投稿（既読を進めるときに、スマホが返す）。
fn last_shown(posts: &[&Post]) -> Option<String> {
    posts
        .iter()
        .rev()
        .find(|post| !post.deleted())
        .map(|post| post.id.clone())
}

/// カードの印（中身から作る。投稿ごとに違う）。
fn card_id(post: &Post, card: &crate::card::Card) -> String {
    use crate::card::CardKind;
    let mut parts = vec![post.id.clone(), card.label.clone()];
    match &card.kind {
        CardKind::Permission {
            description,
            detail,
            ..
        } => {
            parts.extend(description.clone());
            parts.push(permission_plain(detail));
        }
        CardKind::Question { questions } => {
            for question in questions {
                parts.push(question.question.clone());
                parts.extend(question.options.iter().map(|option| option.label.clone()));
            }
        }
        CardKind::MasterLog { .. } | CardKind::PastPlan { .. } | CardKind::Unknown(_) => {}
    }
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    ra::fingerprint(&parts)
}

/// 質問の、スマホに出す形（会話の質問と、投稿のカードで同じ）。
pub(super) fn phone_questions(questions: &[question::Question]) -> Value {
    questions
        .iter()
        .map(|question| {
            json!({
                "question": question.question,
                "header": question.header,
                "multi": question.multi_select,
                "options": question.options.iter().map(|option| json!({
                    "label": option.label,
                    "description": option.description,
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// スマホに出す確認の、切っていない説明と中身。会話の確認と投稿のカードで同じ物を使います。
pub(super) struct PhonePermission {
    description: Option<String>,
    body: String,
}

impl PhonePermission {
    pub(super) fn of(description: Option<&str>, detail: &PermissionDetail) -> Self {
        Self {
            description: description.map(str::to_owned),
            body: permission_plain(detail),
        }
    }

    fn chars(&self) -> usize {
        let description = self.description.as_deref().unwrap_or_default();
        description.chars().count().max(self.body.chars().count())
    }

    /// カードに出す形。長ければ切り、`cut` を真にします。`too_long` は、全文も送らないことを表します。
    pub(super) fn card(&self) -> Value {
        json!({
            "description": self.description.as_deref().map(ra::clip),
            "body": ra::clip(&self.body),
            "cut": self.chars() > ra::MAX_TEXT,
            "too_long": self.chars() > ra::MAX_WHOLE_PERMISSION,
        })
    }

    /// 全文（長すぎれば `None`）。
    pub(super) fn whole(&self) -> Option<Value> {
        (self.chars() <= ra::MAX_WHOLE_PERMISSION)
            .then(|| json!({ "state": "text", "description": self.description, "body": self.body }))
    }

    /// この回答を受けてよいか。切って出した確認への許可は、全文を画面に出してからだけ受けます（`whole`）。
    pub(super) fn accepts(&self, reply: &ra::PermissionReply, whole: bool) -> bool {
        matches!(reply, ra::PermissionReply::Deny(_))
            || self.chars() <= ra::MAX_TEXT
            || (whole && self.chars() <= ra::MAX_WHOLE_PERMISSION)
    }
}

/// スマホの確認への答えを、Mac の答えにします（「今後は聞かない」を出していない確認への、その答えは受けない）。
pub(super) fn phone_permission(
    detail: &PermissionDetail,
    reply: &ra::PermissionReply,
) -> Option<PermissionAnswer> {
    match reply {
        ra::PermissionReply::Allow => Some(PermissionAnswer::Allow),
        ra::PermissionReply::AllowForSession => {
            PermissionEngine::can_remember(detail).then_some(PermissionAnswer::AllowForSession)
        }
        ra::PermissionReply::Deny(reason) => Some(PermissionAnswer::Deny(reason.clone())),
    }
}

/// スマホの質問への答えを、質問ごとの答えにします。数が違う・答えていない質問があれば `None`。
pub(super) fn phone_answers(
    questions: &[question::Question],
    answers: &[ra::QuestionDraft],
) -> Option<Vec<question::Answer>> {
    if answers.len() != questions.len() {
        return None;
    }
    questions
        .iter()
        .zip(answers)
        .map(|(question, answer)| {
            let mut draft = question::Draft::default();
            for label in &answer.picked {
                if question.options.iter().any(|option| &option.label == label) {
                    draft.pick(question, label);
                }
            }
            draft.text = answer.text.clone();
            draft.answered().then(|| draft.answer(question))
        })
        .collect()
}
