//! スマホに出す会話とスレッドの頭に入れる物: やること、実行中のタスク、順番待ち、人への依頼、予約、プラグインの確認など。

use crate::{
    core::{
        Agent, CardPost, Core, PendingElicitation, background_news_text, elicitation_id,
        first_line, of_delivery,
        tasks::{self, TASK_TICK},
    },
    elicitation::{Choice, Field, Format, Input, Kind, Mode},
    memo, remote_app as ra,
    scheduled::{By, State},
    store,
    tools::truncate_chars,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// 予約の行に出す文の長さ（字）。
const ROW_CHARS: usize = 300;

/// 開いている会話の、頭に入れる物。
#[derive(Default)]
pub(crate) struct PhoneTalk {
    /// エージェントの鍵ごとの、やること（メモのバージョンと、送る形）。
    todos: HashMap<String, (u64, Value)>,
    /// エージェントの鍵ごとの、タスク（送る形）。
    tasks: HashMap<String, Value>,
    /// タスクの始まった時刻（UNIX 秒）。経過時間から求めるとぶれるので、初めに求めた値を使い続ける。
    started: HashMap<String, u64>,
    /// 入力の候補にするファイル（エージェントの鍵、読んだ時刻、一覧）。
    pub(super) files: Option<(String, f64, Vec<crate::file_ref::FileEntry>)>,
}

impl Core {
    /// 開いている会話の、やることとタスクを集めます。実行中のタスクがある間は、経過と出力を送り続けます。
    pub(crate) fn prepare_phone_talk(&mut self, now: f64) {
        let opened: Vec<usize> = self
            .phone
            .opened
            .iter()
            .filter_map(|key| self.agent_index(key))
            .collect();
        let keys: HashSet<&String> = opened.iter().map(|&at| &self.agents[at].key).collect();
        self.phone.talk.todos.retain(|key, _| keys.contains(key));
        self.phone.talk.tasks.retain(|key, _| keys.contains(key));
        let mut running = HashSet::new();
        for index in opened {
            let key = self.agents[index].key.clone();
            self.refresh_phone_todos(&key);
            let tasks = self.tasks_of(index, now);
            let rows: Vec<Value> = tasks
                .iter()
                .filter(|task| task.state == tasks::TaskState::Running)
                .map(|task| {
                    running.insert(task.id.id.clone());
                    self.phone_task(task)
                })
                .collect();
            self.phone.talk.tasks.insert(key, json!(rows));
        }
        if !running.is_empty() {
            self.wake_after(TASK_TICK);
        }
        self.phone.talk.started.retain(|id, _| running.contains(id));
    }

    pub(crate) fn refresh_phone_todos(&mut self, key: &str) {
        let revision = self.memo.revision();
        if (self.phone.talk.todos.get(key)).is_some_and(|(seen, _)| *seen == revision) {
            return;
        }
        let lists = self.memo.lists(key, false).unwrap_or_default();
        let rows: Vec<Value> = memo::todo_progress(&lists)
            .iter()
            .map(|list| {
                let cards: Vec<Value> = list
                    .cards
                    .iter()
                    .map(|(title, mark)| {
                        let mark = match mark {
                            memo::TodoMark::Done => "done",
                            memo::TodoMark::Current => "current",
                            memo::TodoMark::Pending => "pending",
                        };
                        json!({ "title": title, "mark": mark })
                    })
                    .collect();
                json!({
                    "id": list.list,
                    "name": list.name,
                    "done": list.done,
                    "total": list.total,
                    "current": list.current(),
                    "cards": cards,
                })
            })
            .collect();
        self.phone
            .talk
            .todos
            .insert(key.to_owned(), (revision, json!(rows)));
    }

    pub(crate) fn phone_task(&mut self, task: &tasks::Task) -> Value {
        let started = task.elapsed.map(|elapsed| {
            let start = store::now_secs().saturating_sub(elapsed.max(0.0) as u64);
            *(self.phone.talk.started)
                .entry(task.id.id.clone())
                .or_insert(start)
        });
        json!({
            "id": task.id.id,
            "kind": self.l.t(task.id.kind.label_key()),
            "icon": match task.id.kind {
                tasks::TaskKind::Command => "terminal",
                tasks::TaskKind::Workflow | tasks::TaskKind::Delegate => "branch",
            },
            "name": first_line(&task.name),
            "progress": tasks::progress_text(&task.progress, &self.l),
            "started": started,
            "stoppable": task.stoppable(),
            "stopping": task.stopping,
        })
    }

    /// 会話の頭に足す物。
    pub(crate) fn phone_talk_head(&self, index: usize) -> Value {
        let agent = &self.agents[index];
        let kept = |found: Option<&Value>| found.cloned().unwrap_or_else(|| json!([]));
        let (tokens, window) = self.context_usage_of(index);
        json!({
            "todos": kept(self.phone.talk.todos.get(&agent.key).map(|(_, rows)| rows)),
            "tasks": kept(self.phone.talk.tasks.get(&agent.key)),
            "context": (tokens * 100).checked_div(window).unwrap_or(0).min(999),
            "translates": self.translations.borrow().available(),
        })
    }

    /// 会話の頭に足す物（入力欄の上のカード）。
    pub(crate) fn phone_tools_head(&self, index: usize) -> Value {
        let agent = &self.agents[index];
        let busy = self.plugin_busy_for(&agent.key);
        let offer = agent
            .lsp_recommendation
            .offer
            .as_ref()
            .map(|(offer, path)| {
                let file = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                json!({
                    "id": offer.id,
                    "text": self.l
                        .t("lsp_recommend_body")
                        .replace("{plugin}", &offer.id)
                        .replace("{file}", &file)
                        .replace("{command}", &offer.commands.join(", ")),
                    "note": offer.description,
                    "busy": agent.lsp_recommendation.installing || busy,
                })
            });
        let commands: Vec<Value> = agent
            .plugin_commands
            .iter()
            .map(|pending| {
                let place = self
                    .l
                    .t("plugin_command_place")
                    .replace("{agent}", &format!("@{}", agent.name))
                    .replace("{folder}", &pending.target.workspace.display().to_string());
                let lines: Vec<String> = pending
                    .shown
                    .details
                    .iter()
                    .map(|(key, value)| {
                        let heading = match key.as_str() {
                            "command" => self.l.t("plugin_command_field_command"),
                            "plugin" => self.l.t("plugin_command_field_plugin"),
                            _ => key.clone(),
                        };
                        format!("{heading}: {value}")
                    })
                    .collect();
                json!({
                    // 見せた中身の印。違う中身の確認には効かない。
                    "id": pending.shown.sha256,
                    "plugin": pending.action.plugin,
                    "text": self.l
                        .t("plugin_command_confirm")
                        .replace("{plugin}", &pending.action.plugin),
                    "place": place,
                    "lines": lines,
                    "busy": busy,
                })
            })
            .collect();
        json!({ "lsp_offer": offer, "plugin_commands": commands })
    }

    /// 会話の頭に足す物（次の依頼に添えるコメントと、ウォークスルーの今の場所）。
    pub(crate) fn phone_code_head(&self, index: usize) -> Value {
        let key = &self.agents[index].key;
        let comments: Vec<Value> = self
            .review_comments
            .get(key)
            .into_iter()
            .flatten()
            .map(|comment| json!({ "place": comment.place(), "text": comment.text }))
            .collect();
        let walk = self.walkthroughs.get(key).and_then(|walk| {
            let place = walk.shown_step()?.location();
            Some(json!({
                "title": walk.title,
                "open": walk.open,
                "current": walk.current,
                "total": walk.steps.len(),
                "aside": walk.aside.is_some(),
                "place": place,
                "seq": walk.seq,
            }))
        });
        json!({ "reviews": comments, "walk": walk })
    }

    /// スマホの会話に出す、順番待ちまわりの欄（`head` に足す物）。
    pub(crate) fn queue_for_phone(&self, index: usize) -> Value {
        let agent = &self.agents[index];
        let rows: Vec<Value> = agent
            .queue_rows()
            .filter_map(|(delivery, unsure)| {
                let typed = delivery.typed()?;
                let quote = of_delivery(delivery).map(|quote| self.entry_quote_view(index, &quote));
                let label = |view: &crate::core::QuoteView| view.boxed_label(&self.l);
                Some(json!({
                    // 付いている引用の、読み上げの 1 行（無ければ null）と、一部だけの引用なら「一部」。
                    "quote": quote.as_ref().map(|view| truncate_chars(&label(view), 200)),
                    "quote_tag": quote.as_ref().and_then(|view| view.tag.as_ref()),
                    "id": typed.id,
                    "text": truncate_chars(first_line(&self.queued_text(delivery)), 200),
                    "attached": !delivery.images.is_empty(),
                    "leaving": typed.leaving.is_some(),
                    // 接続に渡したので、もう取り消せない。
                    "handing": agent.hands_over(&typed.id),
                    // 届いたか分からない。もう一度送るか取り消すかを人が選ぶ。
                    "unsure": unsure,
                }))
            })
            .collect();
        let queue = (!rows.is_empty()).then(|| {
            let head = self.queue_head(index);
            json!({
                "title": head.title,
                "note": head.note,
                "start": head.start,
                "rows": rows,
            })
        });
        json!({
            // 今の作業の印（中断が、押したときに見えていた作業だけに効くように）。
            "run": agent.busy.then_some(&agent.run_id),
            "stopping": agent.stopping(),
            "next_waits": agent.busy && self.next_waits(index),
            "offer": agent.resume_offer && !agent.busy,
            "queue": queue,
            "queue_seq": agent.queue_seq,
        })
    }

    /// エージェントの会話に出す頼み（Mac のセッション画面と同じ）。
    pub(crate) fn phone_asks(&self, agent: &Agent) -> Vec<Value> {
        let mut asks = Vec::new();
        asks.extend(agent.pending_elicitation.as_ref().map(elicitation_ask));
        asks.extend(agent.browser_ask.and_then(|_| self.browser_ask(agent)));
        for server in &agent.login_cards {
            asks.push(json!({ "kind": "login", "server": server }));
        }
        for card in &agent.secret_cards {
            asks.push(json!({ "kind": "secret", "server": card.server }));
        }
        for ask in &mut asks {
            ask["agent"] = json!(agent.key);
        }
        asks
    }

    /// スレッドに出す頼み（Mac のスレッドの入力欄の上と同じ）。誰からの頼みかの名前を付ける。
    pub(crate) fn phone_thread_asks(&self, here: &CardPost) -> Vec<Value> {
        let mut asks = Vec::new();
        for agent in &self.agents {
            let elicitation = agent
                .pending_elicitation
                .as_ref()
                .filter(|_| agent.elicitation_post.as_ref() == Some(here))
                .map(elicitation_ask);
            let browser = agent
                .browser_post
                .as_ref()
                .filter(|(id, card)| agent.browser_ask == Some(*id) && card == here)
                .and_then(|_| self.browser_ask(agent));
            for mut ask in elicitation.into_iter().chain(browser) {
                ask["agent"] = json!(agent.key);
                ask["name"] = json!(agent.name);
                asks.push(ask);
            }
        }
        asks
    }

    pub(crate) fn browser_ask(&self, agent: &Agent) -> Option<Value> {
        let ask = self.browsers.ask(&agent.key)?;
        Some(json!({
            "kind": "browser",
            "id": ask.id.to_string(),
            "message": ask.message,
        }))
    }

    /// チャンネル（`root` があればそのスレッド）の予約した投稿の行。
    pub(crate) fn phone_scheduled_posts(&self, index: usize, root: Option<&str>) -> Vec<Value> {
        let channel = &self.channels[index].id;
        self.schedule_post_cache
            .1
            .iter()
            .filter(|post| {
                &post.channel == channel && self.scheduled_post_root(index, post).as_deref() == root
            })
            .map(|post| {
                json!({
                    "id": post.id,
                    "at": post.at,
                    "text": truncate_chars(&post.text, ROW_CHARS),
                    "files": post.images.len(),
                    "quote": post.quote.is_some(),
                    "missed": post.state == State::Missed,
                    "mine": true,
                    "status": (post.state == State::Sending)
                        .then(|| self.l.t("schedule_post_sending")),
                })
            })
            .collect()
    }

    /// エージェントの予約の行（Mac の入力欄の上の一覧と同じ）。
    pub(crate) fn phone_scheduled_messages(&self, key: &str) -> Vec<Value> {
        self.schedule_cache
            .1
            .iter()
            .filter(|message| message.agent == key)
            .map(|message| {
                let by = match message.by {
                    By::Agent => Some("schedule_by_agent"),
                    By::UsageLimit => Some("schedule_by_usage_limit"),
                    By::Update => Some("schedule_by_update"),
                    By::Resume => Some("schedule_by_resume"),
                    By::Background => Some("schedule_by_background"),
                    By::User => None,
                };
                let text = match message.by {
                    By::Background => first_line(&background_news_text(
                        &self.l,
                        &[crate::background::Stored::decode(&message.text)],
                    ))
                    .to_owned(),
                    _ => message.text.clone(),
                };
                json!({
                    "id": message.id,
                    "at": message.at,
                    "by": by.map(|key| self.l.t(key)),
                    "text": truncate_chars(&text, ROW_CHARS),
                    "files": 0,
                    "quote": message.quote.is_some(),
                    "missed": message.state == State::Missed,
                    "mine": message.by == By::User,
                    "status": (message.state == State::Sending)
                        .then(|| self.l.t("schedule_sending")),
                    // 裏のコマンドの知らせは、Mac でも時刻を変えられない。
                    "fixed": message.by == By::Background,
                })
            })
            .collect()
    }

    /// 一覧に出す予約を、最新にしておく（`remote_snapshot` は読むだけなので、送る前に呼ぶ）。
    pub(crate) fn refresh_phone_schedules(&mut self) {
        self.refresh_schedule_cache();
        self.refresh_schedule_post_cache();
    }
}

fn elicitation_ask(pending: &PendingElicitation) -> Value {
    let request = &pending.request;
    let mut ask = json!({
        "kind": "elicitation",
        "id": elicitation_id(pending),
        "server": request.server,
        "message": ra::clip(&request.message),
    });
    match &request.mode {
        Mode::Form {
            fields,
            unsupported,
        } => {
            ask["fields"] = fields.iter().map(phone_field).collect();
            ask["unsupported"] = json!(unsupported);
        }
        Mode::Url { url, .. } => ask["host"] = json!(host_of(url)),
    }
    ask
}

/// URL のホスト名。パスやクエリは、一時的な鍵が入ることがあるので出さない。
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.rsplit('@').next().unwrap_or_default()
}

fn phone_field(field: &Field) -> Value {
    let choices = |choices: &[Choice]| -> Value {
        choices
            .iter()
            .map(|choice| json!({ "id": choice.value, "label": choice.label }))
            .collect()
    };
    let mut value = json!({
        "title": field.title,
        "description": field.description,
        "required": field.required,
        "value": match &field.default {
            Input::Text(text) => json!(text),
            Input::Flag(flag) => json!(flag),
            Input::Picks(picks) => json!(picks),
        },
    });
    value["kind"] = json!(match &field.kind {
        Kind::Text { format, .. } => match format {
            None => "text",
            Some(Format::Email) => "email",
            Some(Format::Uri) => "url",
            Some(Format::Date) => "date",
            Some(Format::DateTime) => "datetime-local",
        },
        Kind::Number { .. } => "number",
        Kind::Boolean => "boolean",
        Kind::Select(list) => {
            value["choices"] = choices(list);
            "select"
        }
        Kind::Multi { choices: list, .. } => {
            value["choices"] = choices(list);
            "multi"
        }
    });
    value
}
