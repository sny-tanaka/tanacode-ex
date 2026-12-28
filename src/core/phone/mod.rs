//! スマホの画面への公開。一覧、開いている会話、チャンネルなどの場所を作り、待ち受け（`remote_server`）へ渡します。
//!
//! 公開するのは、つながっている間だけです。中身を作るのは、スマホが開いている物と、先に作っておく一覧（`LISTS_AHEAD`）
//! だけです。
//!
//! スマホからの操作は、ここ（`Core::apply_remote_command`）で 1 件ずつ行います。画面が必要な所
//! （図を描く、エディタを読み直すなど）だけを `Effect` で頼みます。

mod agents;
mod asks;
mod channels;
mod code;
mod definitions;
mod heads;
mod imports;
mod me;
mod members;
mod memo;
mod places;
mod posts;
mod queue;
mod requests;
mod schedule;
mod settings;
mod talk;
mod tools;

pub(crate) use places::{PhonePermission, card_id, phone_questions};

use super::{
    Agent, ChatItem, Core, Effect, PendingPermission, PendingQuestion, SYNC_TICK, Shown, ToolState,
    aside_title, for_phone, is_aside_like, permission_plain, permission_title_key, quotable,
    remote_card_id, row_name, sent_files_notice, this_run,
};
use crate::core::ListsEffect;
use crate::{
    channel::Member,
    l10n::L10n,
    remote_app as ra,
    store::{self, NoticeKind},
};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::Arc,
    time::Duration,
};

/// スマホの画面へ一覧と会話を送り直す、いちばん短い間（秒）。届いた出来事のたびに作り直さないための間引き。
pub(crate) const REMOTE_PUBLISH_GAP: f64 = 0.3;

/// スマホの画面へ、開いている会話を差分でなく全部送り直させる間（秒。ずれの備え）。何もしていないときの画面の見直し
/// （`SYNC_TICK`）で起きたフレームでも越えるよう、少し短くする（見直しのフレームが少し早く来ても、その回で送る）。
pub(crate) const REMOTE_RESYNC_EVERY: f64 = SYNC_TICK.as_secs_f64() - 10.0;

/// スマホに出す物のうち、次に公開するときまで覚えておく物。
pub(crate) struct Phone {
    pub places: places::PhoneChannels,
    talk: heads::PhoneTalk,
    /// 最後に公開した時刻。すぐ公開するときは `NEG_INFINITY` にする。
    pub published: f64,
    /// 前に公開したときに、スマホが開いていた会話（変わったら、間引きを待たずにすぐ作る）。
    opened: HashSet<String>,
    /// ずれの備えの番号（`Snapshot::resync`）と、最後に進めた時刻（`REMOTE_RESYNC_EVERY` ごとに進める）。
    resync: u64,
    resynced_at: f64,
    /// 送る物ごとの印と結果（`requests::PHONE_SENDS_KEPT` 件まで）。同じ物がもう一度届いたら、始めずに前の結果を返す。
    sends: VecDeque<(String, crate::remote_app::SendOutcome)>,
    /// スマホから取り込んだ、エージェント定義の画像（アイコンの ID）。保存のときに受け取ってよい物。
    pictures: HashSet<String>,
    /// 自分のアイコン（ID と data URL）。アイコンが変わるまで使い回す。
    pub user_icon: std::cell::RefCell<Option<(String, Arc<str>)>>,
}

/// 知らせの、スマホに送る文。Mac の中の情報が入りうる行は、Mac で確認できるという 1 行に替える。
fn notice_for_phone<'a>(l: &L10n, text: &'a str, kind: NoticeKind) -> Cow<'a, str> {
    let Some(shown) = kind.phone_lines() else {
        return Cow::Borrowed(text);
    };
    let mut lines: Vec<&str> = text.lines().take(shown).collect();
    let more = l.t("remote_app_details_on_mac");
    lines.push(&more);
    Cow::Owned(lines.join("\n"))
}

impl Default for Phone {
    fn default() -> Self {
        Self {
            places: Default::default(),
            talk: Default::default(),
            published: f64::NEG_INFINITY,
            opened: HashSet::new(),
            resync: 0,
            resynced_at: f64::NEG_INFINITY,
            sends: VecDeque::new(),
            pictures: HashSet::new(),
            user_icon: Default::default(),
        }
    }
}

/// スマホに出す、2 つ目以降の作業フォルダの名前と場所。`place` は、チャンネルに設定したフォルダと、そこで働く場所を返します。
fn folder_names<'a, T: 'a>(
    folders: impl Iterator<Item = &'a T>,
    place: impl Fn(&'a T) -> (&'a Path, &'a Path),
) -> Vec<serde_json::Value> {
    let folders: Vec<(&Path, &Path)> = folders.map(place).collect();
    let all: Vec<&Path> = folders.iter().map(|(source, _)| *source).collect();
    let row = |(source, path): &(&Path, &Path)| serde_json::json!({ "name": crate::work_folder::label(source, &all), "path": path });
    folders.iter().map(row).collect()
}

impl Core {
    /// スマホから届いた操作を、届いた順に 1 件ずつ行います。
    pub(crate) fn serve_phone(&mut self, shown: &mut Shown) {
        for (sent, command) in self.remote_app.take_timed_commands() {
            self.apply_remote_command(command, shown);
            self.remote_app
                .stall()
                .record(crate::stall::Wait::Command, sent.elapsed());
            self.phone.published = f64::NEG_INFINITY;
        }
        // スマホの画面で答えた質問と確認も、すぐ届ける。
        self.deliver_answers(shown);
        self.publish_to_phone(shown);
    }

    /// スマホからの操作を 1 つ行い、返事をします。
    pub(crate) fn apply_remote_command(&mut self, command: ra::Command, shown: &mut Shown) {
        use ra::Command;
        match command {
            Command::Missed(notice) => self.push_missed(notice),
            Command::Send(request) => {
                let index = self.live_agent(&request.agent);
                self.answer_phone_request(index, &request, shown);
            }
            Command::Queue(request) => {
                let value = match self.live_agent(&request.agent) {
                    Some(index) => self.answer_queue_request(index, &request.action),
                    // アーカイブした会話。取り消していない依頼は受け箱に残っている。受け取ったあとなら、失わないよう
                    // スマホに残させる。
                    None => {
                        let taken = matches!(request.action, ra::QueueAction::Taken { .. });
                        serde_json::json!({ "state": if taken { "returned" } else { "gone" } })
                    }
                };
                request.answer.send(value);
            }
            Command::Post(request) => self.answer_post_request(&request, shown),
            Command::Ask(request) => self.answer_ask_request(&request),
            Command::Schedule(request) => self.answer_schedule_request(&request),
            Command::Talk(request) => self.answer_talk_request(&request, shown),
            // 以前のバージョンの画面からの回答。返事は待っていない。
            Command::Permission { agent, id, reply } => {
                self.answer_ask_request(&ra::AskRequest {
                    agent,
                    id,
                    deed: ra::AskDeed::Permission {
                        reply,
                        whole: false,
                    },
                    answer: ra::Answer::default(),
                });
            }
            Command::Question { agent, id, answers } => {
                self.answer_ask_request(&ra::AskRequest {
                    agent,
                    id,
                    deed: ra::AskDeed::Question(answers),
                    answer: ra::Answer::default(),
                });
            }
            Command::Definition(request) => self.answer_definition_request(&request),
            Command::Member(request) => self.answer_member_request(&request),
            Command::Agent(request) => self.answer_agent_request(&request, shown),
            Command::Channel(request) => self.answer_channel_request(&request, shown),
            Command::Me(request) => self.answer_me_request(&request, shown),
            Command::Memo(request) => self.answer_memo_request(&request),
            Command::Code(request) => self.answer_code_request(&request, shown),
            Command::Settings(request) => self.answer_settings_request(&request, shown),
            Command::Import(request) => self.answer_import_request(&request),
            Command::FilesChanged { agent, change } => self.phone_changed_files(&agent, change),
        }
    }

    /// スマホがエージェントの作業フォルダのファイルを変えた。`place` は、エージェントの鍵か、開いていた場所です。
    fn phone_changed_files(&mut self, place: &str, change: crate::remote_contents::Change) {
        // エクスプローラーとエディタには、変えたエージェントの（チャンネルとスレッドで開いたファイルなら、チャンネルの）
        // 作業フォルダを添えて伝える。
        let (main, others) = match ra::PhonePlace::parse(place) {
            Some(place) => match self.phone_workspace(&place) {
                Some(found) => (Some(found.root), found.added),
                None => (None, Vec::new()),
            },
            None => match self.live_agent(place) {
                Some(index) => {
                    let agent = &self.agents[index];
                    (agent.workspace.clone(), agent.other_folders())
                }
                None => return,
            },
        };
        self.post_files.lock().refresh();
        // 2 つ目以降の作業フォルダの中を変えたなら、そのフォルダを添える。git の操作はどのフォルダか分からないので、すべてに伝える。
        let folders = match change.path() {
            Some(path) => {
                let found = others.into_iter().find(|folder| path.starts_with(folder));
                vec![found.or(main)]
            }
            None => std::iter::once(main)
                .chain(others.into_iter().map(Some))
                .collect(),
        };
        for folder in folders {
            let change = change.clone();
            let changed = ListsEffect::FilesChanged { folder, change };
            self.effects.push(Effect::Lists(changed));
        }
    }

    /// スマホがつながっている間、一覧と会話を出します。
    pub(in crate::core) fn publish_to_phone(&mut self, shown: &Shown) {
        let now = shown.now;
        if !self.remote_app.watched() {
            if self.forget_phone_lists() {
                self.remote_app.forget_lists();
                self.phone.published = f64::NEG_INFINITY;
            }
            return;
        }
        self.refresh_phone_schedules();
        // スマホが開いた会話は、外していたら読み、すぐ出す（読むまでは、その会話を出さずに待たせる。`Snapshot::pending`）。
        // スマホが会話を開くと待ち受けが画面を起こすので、定期の描き直しを待たない。読めなかった会話は読み直さず、
        // スマホには読めなかったことを出す（`remote_snapshot`）。
        let opened = self.remote_app.opened_agents();
        for key in &opened {
            if let Some(index) = self.agent_index(key)
                && self.agents[index].held == store::Held::Header
                && !self.failed_reads.contains_key(key)
            {
                self.read_conversation(index);
                self.phone.published = f64::NEG_INFINITY;
            }
        }
        // 開いた会話が変わった（読んである会話を開いた・閉じた）ときも、間引きを待たずにすぐ作る（直前に送っていても、
        // 開いた会話を最大 `REMOTE_PUBLISH_GAP` 待たせない）
        if opened != self.phone.opened {
            self.phone.opened = opened;
            self.phone.published = f64::NEG_INFINITY;
        }
        // 届いた出来事で描き直すたびに作り直さないよう、間をあける。見回りの描き直しは頼まない（一覧と会話は、
        // 変わったときに描き直したフレームで作る。スマホがつないだとき・頼みが届いたときは待ち受けの側が画面を起こす）。
        let since = now - self.phone.published;
        if since < REMOTE_PUBLISH_GAP {
            // 間引いた分は、間が空いたときに送る（ウィンドウが隠れていて次の出来事が来なくても、1 秒待たせない）。
            self.wake_after(Duration::from_secs_f64(REMOTE_PUBLISH_GAP - since));
            return;
        }
        self.phone.published = now;
        // ずれの備え: 数分に 1 回、待ち受けに開いている会話を全部送り直させる（差分を当て損ねていても残さない）。
        // 時計は見回らない。何もしていなくても画面は `SYNC_TICK` ごとに見直すので、そのフレームで進む
        if now - self.phone.resynced_at >= REMOTE_RESYNC_EVERY {
            self.phone.resync += 1;
            self.phone.resynced_at = now;
        }
        let started = std::time::Instant::now();
        self.refresh_schedule_cache();
        self.prepare_phone_places(now);
        self.prepare_phone_talk(now);
        for key in &self.phone.opened {
            let depth = self.remote_app.depth(key);
            if let Some(agent) = self.agents.iter_mut().find(|agent| agent.key == *key) {
                agent.offer_rows(depth);
            }
        }
        let selected = shown.selected.as_deref();
        let selected = selected.and_then(|key| self.agent_index(key));
        let snapshot = self.remote_snapshot(selected.unwrap_or_default());
        self.remote_app
            .stall()
            .record(crate::stall::Wait::Snapshot, started.elapsed());
        self.remote_app.publish(snapshot);
    }

    /// スマホへ出す自分のアイコン（小さくした画像の data URL。作れなければ空）。
    pub(crate) fn remote_user_icon(&self) -> Arc<str> {
        let (avatar, fallback) = self.avatar_of(&Member::User);
        let id = avatar.id();
        let mut kept = self.phone.user_icon.borrow_mut();
        if let Some((kept_id, url)) = kept.as_ref()
            && *kept_id == id
        {
            return url.clone();
        }
        let url: Arc<str> =
            crate::face_image::avatar_url(&avatar, fallback, self.avatars_dir.as_deref())
                .unwrap_or_default()
                .into();
        *kept = Some((id, url.clone()));
        url
    }

    /// スマホの画面へ出す一覧と会話。
    pub(crate) fn remote_snapshot(&self, selected: usize) -> crate::remote_app::Snapshot {
        use crate::remote_app as ra;
        use serde_json::{Value, json};
        let row = |agent: &Agent| {
            json!({
                "key": agent.key,
                "name": agent.name,
                "title": agent.title.clone().unwrap_or_default(),
                "busy": agent.busy,
                "waiting": agent.pending_permission.is_some() || agent.waits_for_answer(),
                "unread": agent.unread,
                // Mac の一覧と同じ数え方。作業中や対応待ちとどれを出すかは、画面の側で決める。
                "background": self.background.running_count(&agent.key) > 0,
                "folders": folder_names(
                    agent.work_folders.iter().filter(|folder| folder.active),
                    |folder| (&folder.source, &folder.path),
                ),
            })
        };
        let live: Vec<&Agent> = self.agents.iter().filter(|agent| !agent.archived).collect();
        let mut groups: Vec<Value> = self
            .channels
            .iter()
            .filter(|channel| !channel.archived)
            .map(|channel| {
                let unread = channel.counts().summary();
                json!({
                    "id": channel.id,
                    "key": ra::PhonePlace::Channel(channel.id.clone()).key(),
                    "name": channel.name,
                    "mentions": unread.mentions,
                    "unread": unread.mentions > 0 || unread.new_posts,
                    "master": channel.master,
                    "archived": self.archived_agent_count(&channel.id),
                    "hears_all": channel.master_hears_all,
                    "folders": folder_names(channel.folders.iter(), |folder| (folder, folder)),
                    "agents": live
                        .iter()
                        .filter(|agent| agent.channel == channel.id)
                        .map(|agent| row(agent))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let others: Vec<Value> = live
            .iter()
            .filter(|agent| {
                !self
                    .channels
                    .iter()
                    .any(|channel| !channel.archived && channel.id == agent.channel)
            })
            .map(|agent| row(agent))
            .collect();
        if !others.is_empty() {
            groups.push(json!({ "id": "", "name": "", "agents": others }));
        }
        let list = json!({
            "me": { "name": self.user_name(), "status": self.presence.status().id() },
            "unread": self.phone_unread(),
            "channels": groups,
            "archived": self.closed_channels().len(),
        })
        .to_string();
        let mut tools = HashMap::new();
        // 会話は、スマホが開いている物だけ作る（スマホが見るのはそれだけ）。裏に回った画面が開いている物も作る（待ち受けは
        // 裏の画面には送らないが、前に出たときに Mac の次のフレームを待たずに全部を送り、開いたツールの中身も引けるように）。
        // メモリに読んである物だけ作り（外した会話は、スマホが開いたときに読む。`publish_to_phone`）、読めなかった会話は、
        // 待たせずに読めなかったことを出す。作らない会話は `pending` に入れ、待ち受けは無い会話として出さずに待つ。
        let opened = self.remote_app.opened_agents();
        let mut conversations = HashMap::new();
        let mut pending = std::collections::HashSet::new();
        for agent in &live {
            let failed = self.failed_reads.get(&agent.key);
            let conversation = match (opened.contains(&agent.key), agent.held, failed) {
                (true, store::Held::Full, _) => {
                    let mut shown = HashMap::new();
                    let conversation = self.remote_conversation(agent, &mut shown);
                    if !shown.is_empty() {
                        tools.insert(agent.key.clone(), shown);
                    }
                    conversation
                }
                (true, store::Held::Header, Some(reason)) => crate::remote_app::Conversation::new(
                    &json!({
                        "key": agent.key,
                        "name": agent.name,
                        "title": agent.title.clone().unwrap_or_default(),
                        "load_failed": true,
                        "reason": reason,
                    }),
                    0,
                    &[],
                ),
                _ => {
                    pending.insert(agent.key.clone());
                    continue;
                }
            };
            conversations.insert(agent.key.clone(), std::sync::Arc::new(conversation));
        }
        // チャンネルなどの場所も、スマホが開いている物だけ作る。無い場所は、見たこと（`places`）だけを残す。
        let mut places = std::collections::HashSet::new();
        let mut place_workspaces = Vec::new();
        let mut list_depths = HashMap::new();
        for (key, list, depth) in self.phone_lists() {
            conversations.insert(key.clone(), list);
            places.insert(key.clone());
            list_depths.insert(key, depth);
        }
        for place in self.remote_app.opened_places() {
            if ra::LISTS.contains(&place) || self.phone_preparing(&place) {
                continue;
            }
            let key = place.key();
            if let Some(conversation) = self.phone_place(&place) {
                conversations.insert(key.clone(), std::sync::Arc::new(conversation));
            }
            if let Some(workspace) = self.phone_workspace(&place) {
                place_workspaces.push((key.clone(), workspace));
            }
            places.insert(key);
        }
        let workspaces = live
            .iter()
            .filter_map(|agent| {
                let workspace = crate::remote_contents::Workspace {
                    root: agent.workspace.clone()?,
                    added: agent.other_folders(),
                };
                Some((agent.key.clone(), workspace))
            })
            .chain(place_workspaces)
            .collect();
        // 作業台を出す相手（スマホで開いている鍵と、チャンネル・エージェントの位置）。エージェントのほかに、スマホが開いている
        // チャンネルとスレッドも、Mac でそのチャンネルを出しているときと同じ物を引けるようにする。
        let desks: Vec<(String, Option<usize>, usize)> = self
            .agents
            .iter()
            .enumerate()
            .filter(|(_, agent)| !agent.archived)
            .map(|(index, agent)| {
                let channel = self
                    .channels
                    .iter()
                    .position(|channel| channel.id == agent.channel);
                (agent.key.clone(), channel, index)
            })
            .chain(self.remote_app.opened_places().iter().filter_map(|place| {
                let channel = self.phone_channel(place.posts()?.0)?;
                Some((place.key(), Some(channel), selected))
            }))
            .collect();
        // ターミナルの持ち主と開ける場所は、Mac のターミナルのタブと同じ作り（エージェントのチャンネルのもの）
        let terminals = desks
            .iter()
            .map(|(key, channel, agent)| {
                let (owner, places) = self.terminal_places_for(*channel, *agent);
                (
                    key.clone(),
                    crate::remote_terminal::TerminalPlaces { owner, places },
                )
            })
            .collect();
        // ブラウザのタブの持ち主は、Mac のブラウザのタブと同じ作り（エージェントのチャンネルのメンバーと人）
        let browsers = desks
            .iter()
            .map(|(key, channel, agent)| {
                let owners = self
                    .browser_owners_for(*channel, *agent)
                    .into_iter()
                    .map(|(key, member)| crate::remote_browser::Owner {
                        label: self.member_name(&member),
                        key,
                    })
                    .collect();
                (key.clone(), owners)
            })
            .collect();
        ra::Snapshot {
            user_icon: self.remote_user_icon(),
            faces: self.phone_faces(&self.phone_authors()),
            places,
            list_depths,
            list: std::sync::Arc::from(list),
            conversations,
            resync: self.phone.resync,
            pending,
            workspaces,
            terminals,
            browsers,
            tools,
            attached_files: self.post_images_dir.clone(),
        }
    }

    /// スマホへ出す会話。出したツールの行の中身（入力・差分・出力）を `tools` に入れる（スマホが開いたときに引く）。
    pub(crate) fn remote_conversation(
        &self,
        agent: &Agent,
        tools: &mut HashMap<String, crate::remote_app::ToolShown>,
    ) -> crate::remote_app::Conversation {
        use crate::remote_app as ra;
        use serde_json::json;
        let l = &self.l;
        // 出す行の数（スマホで上へ送ると増える）。
        let depth = self.remote_app.depth(&agent.key);
        let people = self.agent_index(&agent.key).map(|index| self.people(index));
        let now = store::now_secs();
        // 引用できる行の名前と、引用した行の中身（箱に出す）を足す。
        let marked = |at: usize, item: &ChatItem, mut value: serde_json::Value| {
            if let Some(mark) = agent.item_marks.get(&at) {
                let text = quotable(item);
                let row = text.and_then(|_| row_name(mark));
                let quote = mark.quote.as_ref().zip(people.as_ref());
                let quote = quote.map(|(id, people)| {
                    let quote = (id.as_str(), mark.part);
                    let view = agent.rows().quote_view(l, people, quote, now);
                    for_phone(l, quote, &view)
                });
                ra::mark_item(&mut value, row, text.unwrap_or_default(), quote);
            }
            value
        };
        // `at` は会話の中の位置（ツールの行の、重ならない印に使う）。
        let mut convert = |at: usize, item: &ChatItem| match item {
            // 添えたファイルは、すぐ後ろの行のカードで出す（Mac と同じく、文に名前の一言は足さない）。
            ChatItem::User(text) => marked(at, item, ra::user_item(text)),
            ChatItem::Assistant { label, text } => {
                marked(at, item, ra::assistant_item(label, text))
            }
            ChatItem::Notice { text, kind } => {
                ra::notice_item(&notice_for_phone(l, text, *kind), kind.is_error())
            }
            ChatItem::Mention { header, text, .. } => ra::mention_item(header, text),
            ChatItem::Tools(rows) => {
                let rows: Vec<ra::ToolLine> = rows
                    .iter()
                    .map(|row| ra::ToolLine {
                        id: &row.id,
                        name: &row.name,
                        summary: &row.summary,
                        state: match row.state {
                            ToolState::Running => ra::ToolLineState::Running,
                            ToolState::Done => ra::ToolLineState::Done,
                            ToolState::Failed => ra::ToolLineState::Failed,
                        },
                        file: row.file.as_deref(),
                        patch: row.patch.as_ref(),
                        arguments: &row.arguments,
                        output: &row.output,
                    })
                    .collect();
                ra::tools_item(&rows, at, tools)
            }
            // 断ったときは、見出しとファイルの名前とわけを、危ない色の 1 行の知らせで出す。
            ChatItem::SentFiles(sent) if sent.refusal.is_some() => {
                ra::notice_item(&sent_files_notice(l, &agent.name, sent), true)
            }
            // 届いたファイルは、押すと開けるカードで出す（会話を出すたびにディスクを見ないよう、名前だけ）。
            ChatItem::SentFiles(sent) => {
                let files: Vec<ra::FileShown> = sent
                    .paths
                    .iter()
                    .map(|path| ra::FileShown {
                        path: path.display().to_string(),
                        name: crate::post_file::file_name(path),
                        note: String::new(),
                        video: crate::remote_media::named_like_video(path),
                    })
                    .collect();
                ra::files_item(
                    &l.t("sent_files_title").replace("{name}", &agent.name),
                    sent.caption.as_deref().unwrap_or_default(),
                    &files,
                )
            }
            ChatItem::AttachedFiles(names) => ra::files_item("", "", &self.files_for_phone(names)),
            // 補足は下でまとめるので、ここには来ない。
            ChatItem::Thinking(text) => ra::thinking_item(text),
            ChatItem::Aside(_) => serde_json::Value::Null,
        };
        // 考えは畳んで出す。続いた補足の行は 1 行にまとめて、件数の枠を食わないようにする。
        // 新しい方から `depth` 件だけ作る（`run` は続いた補足の行で、新しい順）。
        let summary = |run: &[&crate::aside::Aside]| {
            let title = aside_title(l, run[0]);
            let text = if run.len() == 1 {
                title
            } else {
                l.t("aside_many")
                    .replace("{n}", &run.len().to_string())
                    .replace("{title}", &title)
            };
            ra::notice_item(&text, false)
        };
        let mut items: Vec<serde_json::Value> = Vec::new();
        let mut run: Vec<&crate::aside::Aside> = Vec::new();
        // 出した中でいちばん古い行の位置（それより前は省く）。
        let mut skip = agent.items.len();
        for (at, item) in agent.items.iter().enumerate().rev() {
            match item {
                ChatItem::Thinking(_) | ChatItem::Aside(_) if items.len() >= depth => break,
                ChatItem::Thinking(text) if text.trim().is_empty() => {}
                ChatItem::Aside(aside) => run.push(aside),
                // 文を書かずにファイルだけを送った依頼は、すぐ後ろの行のカードだけを出す（引用があれば、箱は出す）。
                ChatItem::User(text)
                    if text.is_empty()
                        && agent
                            .item_marks
                            .get(&at)
                            .is_none_or(|mark| mark.quote.is_none()) => {}
                _ => {
                    if !run.is_empty() {
                        items.push(summary(&run));
                        run.clear();
                    }
                    if items.len() >= depth {
                        break;
                    }
                    items.push(convert(at, item));
                }
            }
            skip = at;
        }
        if !run.is_empty() && items.len() < depth {
            items.push(summary(&run));
        }
        items.reverse();
        let permission = agent.pending_permission.as_ref().map(|request| {
            let mut card =
                PhonePermission::of(request.description.as_deref(), &request.detail).card();
            card["id"] = json!(remote_permission_id(request));
            card["title"] = json!(l.t(permission_title_key(&request.detail)));
            card["agent"] = json!(request.agent);
            card["session"] = json!(crate::session_scope::label(&request.detail, l));
            card
        });
        let question = agent.pending_question.as_ref().map(|pending| {
            json!({
                "id": remote_question_id(pending),
                "agent": pending.request.agent,
                "questions": phone_questions(&pending.request.questions),
            })
        });
        let mut head = json!({
            "key": agent.key,
            "name": agent.name,
            "title": agent.title.clone().unwrap_or_default(),
            "busy": agent.busy,
            "permission": permission,
            "question": question,
            "asks": self.phone_asks(agent),
            "scheduled": self.phone_scheduled_messages(&agent.key),
        });
        if let (Some(index), Some(head)) = (self.agent_index(&agent.key), head.as_object_mut()) {
            for more in [
                self.queue_for_phone(index),
                self.phone_talk_head(index),
                self.phone_tools_head(index),
                self.phone_code_head(index),
            ] {
                if let serde_json::Value::Object(more) = more {
                    head.extend(more);
                }
            }
        }
        head["more"] = json!(skip > 0 && depth < ra::MAX_POSTS);
        // 省いたのは会話の行だけを数える（考えと、まとめる補足は数えない）。
        let omitted = agent
            .items
            .iter()
            .take(skip)
            .filter(|item| !is_aside_like(item))
            .count();
        ra::Conversation::new(&head, omitted, &items)
    }
}

/// スマホの画面で確認に答えるときの ID。
pub(crate) fn remote_permission_id(pending: &PendingPermission) -> String {
    let content = [
        pending.agent.as_str(),
        pending.description.as_deref().unwrap_or_default(),
        &permission_plain(&pending.detail),
    ];
    remote_card_id(this_run(), pending.number, &content)
}

/// スマホの画面で質問に答えるときの ID。
pub(crate) fn remote_question_id(pending: &PendingQuestion) -> String {
    let request = &pending.request;
    let mut content = vec![request.agent.as_str()];
    for question in &request.questions {
        content.push(&question.question);
        for option in &question.options {
            content.push(&option.label);
        }
    }
    remote_card_id(this_run(), pending.number, &content)
}
