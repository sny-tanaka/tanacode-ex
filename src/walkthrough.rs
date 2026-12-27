//! ウォークスルー（tanacode の walkthrough の移植）。エージェントがエディタでコードを示しながら説明し、
//! 利用者が「次へ」「戻る」で自分の速さで進めて、その場で質問します。
//!
//! 保存はしません（コードが進むと行番号がずれるため）。エージェントごとに今の 1 つだけを持ち、利用者が閉じても、
//! エージェントが作り直すまではもう一度開けます。ツールは利用者を待たずに返しますが、示した場所を画面がどう扱ったか
//! （動かした・帯で知らせた・別のエージェントを見ていた）を少しだけ待って、結果に書きます。

use crate::tools::ToolResult;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) const START_TOOL: &str = "start_walkthrough";
pub(crate) const SHOW_TOOL: &str = "show_code";
pub(crate) const STATUS_TOOL: &str = "walkthrough_status";
pub(crate) const POST_TOOL: &str = "post_walkthrough";

const MAX_STEPS: usize = 40;
const MAX_TITLE_CHARS: usize = 120;
const MAX_BODY_CHARS: usize = 4000;
/// 画面の返事を待つ長さ。
const SHOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    /// エディタに出す。
    File,
    /// ブランチの差分（基点と作業ツリー）を添えて出す。
    Diff,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// ワークスペースからの相対パス（`/` 区切り）。外のファイルは絶対パス。
    pub path: String,
    pub start: usize,
    pub end: usize,
    pub title: String,
    pub body: String,
    pub view: View,
}

impl Step {
    pub(crate) fn location(&self) -> String {
        if self.start == self.end {
            format!("{}:{}", self.path, self.start)
        } else {
            format!("{}:{}-{}", self.path, self.start, self.end)
        }
    }
}

/// 示した場所を、画面がどう扱ったか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// エディタをその場所へ動かした。
    Moved,
    /// 利用者が別のファイルなどを見ていたので動かさず、帯で知らせた。
    Band,
    /// 利用者が別のエージェントを見ていた（戻ったときに開く）。
    Unseen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mover {
    Agent,
    Human,
}

#[derive(Clone, Debug)]
pub(crate) struct Walkthrough {
    pub title: String,
    pub steps: Vec<Step>,
    /// 利用者が見ている（閉じたら false）。
    pub open: bool,
    pub current: usize,
    /// 質問に答えるための寄り道（show_code）。
    pub aside: Option<Step>,
    pub visited: Vec<usize>,
    pub moved_by: Mover,
    /// 示す場所が変わるたびに増えます。
    pub seq: u64,
    /// 画面の返事（`seq` と、どう扱ったか）。
    pub shown: Option<(u64, Shown)>,
}

impl Walkthrough {
    /// 今示している場所（寄り道があればそれ）。
    pub(crate) fn shown_step(&self) -> Option<&Step> {
        self.aside.as_ref().or_else(|| self.steps.get(self.current))
    }

    fn status(&self, elsewhere: Option<&str>) -> String {
        let total = self.steps.len();
        if total == 0 {
            let at = self.aside.as_ref().map(Step::location).unwrap_or_default();
            return [
                format!("No walkthrough has been started. Showing {at} as an aside."),
                elsewhere.unwrap_or_default().to_owned(),
            ]
            .join(" ")
            .trim()
            .to_owned();
        }
        let at = match &self.aside {
            Some(aside) => format!(
                "{}, which you showed as an aside (going back returns to {}/{total})",
                aside.location(),
                self.current + 1
            ),
            None => format!(
                "{}/{total} \"{}\"",
                self.current + 1,
                self.steps[self.current].title
            ),
        };
        let now = if !self.open {
            format!(
                "The user has closed the walkthrough (last viewed {}/{total}; it can be reopened from the editor).",
                self.current + 1
            )
        } else if let Some(elsewhere) = elsewhere {
            format!("{elsewhere} The walkthrough is at {at}.")
        } else {
            format!("The user is viewing {at}.")
        };
        let lines: Vec<String> = self
            .steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                let mark = if index == self.current {
                    " (current)"
                } else if self.visited.contains(&index) {
                    " (viewed)"
                } else {
                    ""
                };
                format!("{}. {} — {}{mark}", index + 1, step.title, step.location())
            })
            .collect();
        format!(
            "Walkthrough \"{}\" ({}). {now}\n{}",
            self.title,
            step_count(total),
            lines.join("\n")
        )
    }
}

fn step_count(count: usize) -> String {
    format!("{count} {}", if count == 1 { "step" } else { "steps" })
}

#[derive(Default)]
struct Inner {
    walks: HashMap<String, Walkthrough>,
    /// 変わるたびに増えます（画面が読み直すかどうかに使う）。
    revision: u64,
    /// 利用者が見ているエージェントと、その示している場所を見ているか。
    viewing: Option<(String, bool)>,
    /// エージェントごとの、今のウォークスルーを載せたコメントの URL（始め直すと消えます）。
    posted: HashMap<String, String>,
    /// PR に載せるコメントの見出し・要約・一言（画面の言語。`{title}` `{count}` `{commit}`）。
    comment_texts: Option<[String; 3]>,
}

/// エージェントごとのウォークスルー。アプリとエージェントのループで共有します。
#[derive(Clone, Default)]
pub(crate) struct Walkthroughs(Arc<Mutex<Inner>>);

/// 中身ではなく、同じ物を指しているかを比べます。
impl PartialEq for Walkthroughs {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Walkthroughs {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn revision(&self) -> u64 {
        self.lock().revision
    }

    pub(crate) fn get(&self, agent: &str) -> Option<Walkthrough> {
        self.lock().walks.get(agent).cloned()
    }

    pub(crate) fn set(&self, agent: &str, walkthrough: Walkthrough) {
        let mut inner = self.lock();
        inner.walks.insert(agent.to_owned(), walkthrough);
        inner.revision += 1;
    }

    fn update(&self, agent: &str, change: impl FnOnce(&mut Walkthrough)) {
        let mut inner = self.lock();
        if let Some(walkthrough) = inner.walks.get_mut(agent) {
            change(walkthrough);
            inner.revision += 1;
        }
    }

    /// 利用者が見るステップを変えた。寄り道からも戻り、閉じていれば開きます。
    pub(crate) fn go(&self, agent: &str, index: usize) {
        self.update(agent, |walkthrough| {
            if walkthrough.steps.is_empty() {
                return;
            }
            let index = index.min(walkthrough.steps.len() - 1);
            walkthrough.open = true;
            walkthrough.current = index;
            walkthrough.aside = None;
            if !walkthrough.visited.contains(&index) {
                walkthrough.visited.push(index);
                walkthrough.visited.sort_unstable();
            }
            walkthrough.moved_by = Mover::Human;
            walkthrough.seq += 1;
        });
    }

    /// 利用者が閉じた。手順は残します（寄り道だけなら捨てる）。
    pub(crate) fn close(&self, agent: &str) {
        let mut inner = self.lock();
        let Some(walkthrough) = inner.walks.get_mut(agent) else {
            return;
        };
        if walkthrough.steps.is_empty() {
            inner.walks.remove(agent);
        } else {
            walkthrough.open = false;
            walkthrough.aside = None;
            walkthrough.moved_by = Mover::Human;
            walkthrough.seq += 1;
        }
        inner.revision += 1;
    }

    /// 画面が、エージェントの示した場所をどう扱ったか。
    pub(crate) fn shown(&self, agent: &str, seq: u64, shown: Shown) {
        let mut inner = self.lock();
        if let Some(walkthrough) = inner.walks.get_mut(agent)
            && walkthrough.seq == seq
        {
            walkthrough.shown = Some((seq, shown));
        }
    }

    /// 利用者が見ているエージェントと、そこで示している場所を見ているか。
    /// 今のウォークスルーを PR に載せたコメントの URL。
    pub(crate) fn posted(&self, agent: &str) -> Option<String> {
        self.lock().posted.get(agent).cloned()
    }

    pub(crate) fn set_comment_texts(&self, texts: [String; 3]) {
        self.lock().comment_texts = Some(texts);
    }

    pub(crate) fn comment_texts(&self) -> Option<[String; 3]> {
        self.lock().comment_texts.clone()
    }

    pub(crate) fn mark_posted(&self, agent: &str, url: String) {
        let mut inner = self.lock();
        inner.posted.insert(agent.to_owned(), url);
        inner.revision += 1;
    }

    pub(crate) fn viewing(&self, agent: &str, on_walkthrough: bool) {
        self.lock().viewing = Some((agent.to_owned(), on_walkthrough));
    }

    fn elsewhere(&self, agent: &str) -> Option<&'static str> {
        match &self.lock().viewing {
            Some((viewing, _)) if viewing != agent => {
                Some("The user is viewing another agent in tanacode-ex now.")
            }
            Some((_, false)) => Some(
                "The user has opened another file or tab instead (a band above the editor offers to go back).",
            ),
            _ => None,
        }
    }

    /// エージェントが示す場所を変えて、画面の返事を少し待ちます。
    async fn show(&self, agent: &str, walkthrough: Walkthrough) -> Option<Shown> {
        let seq = walkthrough.seq;
        self.set(agent, walkthrough);
        let deadline = tokio::time::Instant::now() + SHOWN_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if let Some((answered, shown)) = self.get(agent).and_then(|walk| walk.shown)
                && answered == seq
            {
                return Some(shown);
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        None
    }

    pub(crate) async fn call(
        &self,
        agent: &str,
        workspace: &Path,
        name: &str,
        args: &Value,
    ) -> ToolResult {
        let previous = self.get(agent);
        match name {
            START_TOOL => {
                let title = match text(&args["title"], "title", MAX_TITLE_CHARS) {
                    Ok(title) => title,
                    Err(error) => return ToolResult::error(error),
                };
                let raw = args["steps"].as_array().cloned().unwrap_or_default();
                if raw.is_empty() {
                    return ToolResult::error("Pass at least one step in steps.");
                }
                if raw.len() > MAX_STEPS {
                    return ToolResult::error(format!(
                        "A walkthrough can have up to {MAX_STEPS} steps (got {}). Combine steps, or split it into several walkthroughs.",
                        raw.len()
                    ));
                }
                let mut steps = Vec::new();
                let mut errors = Vec::new();
                for (index, step) in raw.iter().enumerate() {
                    match read_step(workspace, step, true) {
                        Ok(step) => steps.push(step),
                        Err(error) => errors.push(format!("Step {}: {error}", index + 1)),
                    }
                }
                if !errors.is_empty() {
                    return ToolResult::error(format!(
                        "Could not start the walkthrough. Fix these and call start_walkthrough again.\n{}",
                        errors.join("\n")
                    ));
                }
                let total = steps.len();
                let first = format!("1/{total} \"{}\" ({})", steps[0].title, steps[0].location());
                let walkthrough = Walkthrough {
                    title: title.clone(),
                    steps,
                    open: true,
                    current: 0,
                    aside: None,
                    visited: vec![0],
                    moved_by: Mover::Agent,
                    seq: previous.as_ref().map_or(0, |walk| walk.seq) + 1,
                    shown: None,
                };
                self.lock().posted.remove(agent);
                let shown = self.show(agent, walkthrough).await;
                let replaced = previous
                    .filter(|walk| !walk.steps.is_empty())
                    .map(|walk| {
                        format!(" It replaced the previous walkthrough \"{}\".", walk.title)
                    })
                    .unwrap_or_default();
                let where_ = match shown {
                    Some(Shown::Moved) => {
                        format!("Opened {first} in the user's tanacode-ex editor.")
                    }
                    Some(Shown::Unseen) => format!(
                        "Prepared {first}. The user is viewing another agent, so it opens when the user comes back to you."
                    ),
                    Some(Shown::Band) => format!(
                        "Did not move the user's editor to {first}: the user has opened another file or tab. A band above the editor lets them open it."
                    ),
                    None => format!(
                        "Sent {first} to the user's editor, but the tanacode-ex window did not confirm that it opened it."
                    ),
                };
                ToolResult::ok(format!(
                    "Started the walkthrough \"{title}\" ({}).{replaced} {where_} The user moves through the steps with Next and Back at their own pace. Write only a short line in the chat, end your turn and wait for questions.",
                    step_count(total)
                ))
            }
            SHOW_TOOL => {
                let aside = match read_step(workspace, args, false) {
                    Ok(step) => step,
                    Err(error) => return ToolResult::error(error),
                };
                let base = previous.unwrap_or(Walkthrough {
                    title: String::new(),
                    steps: Vec::new(),
                    open: true,
                    current: 0,
                    aside: None,
                    visited: Vec::new(),
                    moved_by: Mover::Agent,
                    seq: 0,
                    shown: None,
                });
                let (step, total) = (base.current + 1, base.steps.len());
                let where_ = aside.location();
                let walkthrough = Walkthrough {
                    open: true,
                    aside: Some(aside),
                    moved_by: Mover::Agent,
                    seq: base.seq + 1,
                    shown: None,
                    ..base
                };
                let shown = self.show(agent, walkthrough).await;
                let back = if total > 0 {
                    format!(
                        " When the user goes back to the walkthrough, the editor returns to {step}/{total}."
                    )
                } else {
                    String::new()
                };
                let mention = " Mention the location in your reply so that the user can find it.";
                ToolResult::ok(match shown {
                    Some(Shown::Moved) => {
                        format!("Showed {where_} in the user's editor (an aside).{back}")
                    }
                    Some(Shown::Band) => format!(
                        "Did not move the user's editor to {where_}: the user has opened another file or tab. A band above the editor tells them that you are showing {where_}, with a button to open it.{mention}{back}"
                    ),
                    Some(Shown::Unseen) => format!(
                        "Did not move the user's editor: the user is viewing another agent. {where_} opens when the user comes back to you.{mention}{back}"
                    ),
                    None => format!(
                        "Sent {where_} to the user's editor as an aside, but the tanacode-ex window did not confirm that it showed it.{mention}{back}"
                    ),
                })
            }
            STATUS_TOOL => ToolResult::ok(match previous {
                Some(walkthrough) => walkthrough.status(self.elsewhere(agent)),
                None => {
                    "There is no walkthrough (the user has finished it, or none has been started)."
                        .to_owned()
                }
            }),
            _ => ToolResult::error(format!("Unknown tool: {name}")),
        }
    }
}

fn text(value: &Value, key: &str, max: usize) -> Result<String, String> {
    let text = value.as_str().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Err(format!("Pass {key}."));
    }
    let count = text.chars().count();
    if count > max {
        return Err(format!(
            "{key} can be up to {max} characters (got {count})."
        ));
    }
    Ok(text.to_owned())
}

/// ステップのパス。ワークスペースの中は相対パスにし、外は絶対パスのまま示します。
fn step_path(workspace: &Path, raw: &str) -> (String, PathBuf) {
    let absolute = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        workspace.join(raw)
    };
    let canonical_root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    for root in [workspace, canonical_root.as_path()] {
        if let Ok(relative) = absolute.strip_prefix(root)
            && !relative
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
            && !relative.as_os_str().is_empty()
        {
            let parts: Vec<String> = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            return (parts.join("/"), absolute);
        }
    }
    (absolute.to_string_lossy().into_owned(), absolute)
}

fn read_step(workspace: &Path, raw: &Value, titled: bool) -> Result<Step, String> {
    let path = raw["path"].as_str().map(str::trim).unwrap_or_default();
    if path.is_empty() {
        return Err("Pass path.".to_owned());
    }
    let (path, absolute) = step_path(workspace, path);
    let start = raw["start_line"].as_u64().unwrap_or(0) as usize;
    if start < 1 {
        return Err(format!(
            "{path}: start_line must be an integer of 1 or more."
        ));
    }
    let end = match &raw["end_line"] {
        Value::Null => start,
        value => value.as_u64().unwrap_or(0) as usize,
    };
    if end < start {
        return Err(format!(
            "{path}: end_line must be an integer of start_line or more."
        ));
    }
    let view = match raw["view"].as_str() {
        None | Some("file") => View::File,
        Some("diff") => View::Diff,
        Some(_) => return Err(format!("{path}: view must be \"file\" or \"diff\".")),
    };
    let title = if titled {
        text(&raw["title"], "title", MAX_TITLE_CHARS)?
    } else {
        String::new()
    };
    let body = text(&raw["body"], "body", MAX_BODY_CHARS)?;
    let Ok(bytes) = std::fs::read(&absolute) else {
        return Err(format!("{path} was not found."));
    };
    let Ok(content) = String::from_utf8(bytes) else {
        return Err(format!("{path} is not a text file."));
    };
    let lines = content.lines().count();
    if end > lines.max(1) {
        return Err(format!(
            "{path} has {lines} {} (there is no line {end}).",
            if lines == 1 { "line" } else { "lines" }
        ));
    }
    Ok(Step {
        path,
        start,
        end,
        title,
        body,
        view,
    })
}

pub(crate) fn is_walkthrough_tool(name: &str) -> bool {
    matches!(name, START_TOOL | SHOW_TOOL | STATUS_TOOL)
}

/// 画面から送る質問。どこを見ての質問かの文（題はエージェントが付け、コードはファイルから来る）と、人が書いた文を分けて持つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    /// 質問の前に添える文（空なら無い）。
    pub head: String,
    /// 人が書いた質問。
    pub question: String,
}

impl Asked {
    /// 質問の前に添える文（人が打っていない）。
    pub(crate) fn quote(&self) -> crate::judge::TextPart {
        crate::judge::TextPart::quote(&self.head)
    }

    /// 書いた人ごとに分けた文。
    pub(crate) fn parts(&self) -> crate::judge::UserText {
        crate::judge::UserText::split(&self.prompt(), &[self.quote()])
    }

    /// エージェントに送る文。
    pub(crate) fn prompt(&self) -> String {
        format!("{}{}", self.head, self.question)
    }
}

/// 画面の「質問する」から送る発言。どこを見ての質問かを添えます。`templates` は
/// (ステップ: `{walkthrough}` `{step}` `{total}` `{title}` `{location}`、寄り道: `{walkthrough}` `{location}`)。
pub(crate) fn step_question(
    walkthrough: &Walkthrough,
    question: &str,
    step_template: &str,
    aside_template: &str,
) -> Asked {
    let question = question.trim().to_owned();
    let Some(step) = walkthrough.shown_step() else {
        return Asked {
            head: String::new(),
            question,
        };
    };
    let location = step.location();
    let head = if walkthrough.aside.is_some() {
        aside_template
            .replace("{walkthrough}", &walkthrough.title)
            .replace("{location}", &location)
    } else {
        step_template
            .replace("{walkthrough}", &walkthrough.title)
            .replace("{step}", &(walkthrough.current + 1).to_string())
            .replace("{total}", &walkthrough.steps.len().to_string())
            .replace("{title}", &step.title)
            .replace("{location}", &location)
    };
    Asked {
        head: format!("{head}\n\n"),
        question,
    }
}

/// エディタで範囲を選んで「ここを聞く」から送る発言。選んだコードを添えます。
pub(crate) fn range_question(location: &str, quote: &str, question: &str, template: &str) -> Asked {
    let fence = if quote.contains("```") { "````" } else { "```" };
    Asked {
        head: format!(
            "{}\n{fence}\n{quote}\n{fence}\n\n",
            template.replace("{location}", location)
        ),
        question: question.trim().to_owned(),
    }
}

const PATH: &str = "File path (relative to your working folder, or absolute). Files outside the folder can be shown too";
const START_LINE: &str = "First line of the range to show (1-based)";
const END_LINE: &str =
    "Last line of the range to show (inclusive). Omit it to show only start_line";
const VIEW: &str = "file: show it in the editor (default). diff: also show the branch diff of that range (merge base ↔ working tree) right below the explanation. Line numbers are those of the current file";
const BODY: &str = "Explanation (Markdown, shown next to the range in the editor). In 2-6 sentences, write why rather than what: the intent, the alternatives you did not choose and what you were careful about";

pub(crate) fn definitions() -> Vec<Value> {
    let step = |titled: bool| {
        let mut properties = json!({
            "path": {"type":"string","description": PATH},
            "start_line": {"type":"integer","minimum":1,"description": START_LINE},
            "end_line": {"type":"integer","minimum":1,"description": END_LINE},
            "body": {"type":"string","description": BODY},
            "view": {"type":"string","enum":["file","diff"],"description": VIEW},
        });
        let mut required = vec!["path", "start_line", "body"];
        if titled {
            properties["title"] = json!({"type":"string","description":"Heading of the step (short, e.g. \"Read the tax rate from the settings\")"});
            required.push("title");
        }
        json!({"type":"object","properties": properties,"required": required})
    };
    vec![
        json!({"type":"function","function":{
            "name": START_TOOL,
            "description": "Start a walkthrough by passing all its steps (replaces the previous one). Opens the first step in the user's tanacode-ex editor and returns immediately. The user moves through the steps with Next and Back at their own pace, and their questions arrive in the chat. After passing the steps, end your turn and wait",
            "parameters":{"type":"object","properties":{
                "title":{"type":"string","description":"Name of the walkthrough (e.g. \"Make the tax rate configurable\")"},
                "steps":{"type":"array","minItems":1,"maxItems":MAX_STEPS,"description":"Steps in the order to show them. One intent per step","items": step(true)}
            },"required":["title","steps"]}
        }}),
        json!({"type":"function","function":{
            "name": SHOW_TOOL,
            "description": "Show a place outside the steps in the user's editor while answering a question (an aside). When the user goes back to the walkthrough, the editor returns to the step they were on. Works even when no walkthrough has been started. The result says whether the editor actually moved",
            "parameters": step(false)
        }}),
        json!({"type":"function","function":{
            "name": POST_TOOL,
            "description": "Post the current walkthrough as a comment on the open GitHub PR of the current branch, after the user approves it. Use it only when the user asks to put the walkthrough on the PR. The comment is built from the steps (heading, a link to the lines at the PR's latest commit, which GitHub embeds, and the explanation); you do not write it. It needs the branch pushed with HEAD equal to the PR's latest commit, and the step files committed without changes. It does not push or create a PR. If it fails, tell the user the reason instead of posting a comment of your own",
            "parameters":{"type":"object","properties":{
                "repost":{"type":"boolean","description":"Post again even though this walkthrough was already posted (only when the user asks for it)"}
            }}
        }}),
        json!({"type":"function","function":{
            "name": STATUS_TOOL,
            "description": "Return the steps of the current walkthrough and which step the user is viewing now (the steps already viewed, any aside), or that the user is viewing another agent or file. If the user has closed it, it says so",
            "parameters":{"type":"object","properties":{}}
        }}),
    ]
}

/// システムプロンプトに足す説明。
pub(crate) const INSTRUCTIONS: &str = "
Walkthroughs (start_walkthrough, show_code, walkthrough_status): you open code in the user's tanacode-ex editor and explain a change or how something works while showing it, the way a reviewee shares their screen with a reviewer. You are the reviewee and the user is the reviewer.
- The user may not know about walkthroughs, so do not wait to be asked:
  - When you finish a change that spans several files or contains design decisions worth reviewing, end your turn by starting a walkthrough of it instead of only summarizing it in the chat. Skip this for small or obvious edits, when the user said they do not need it, and when the work came from another agent's mention rather than from the user, since no one is watching your editor then.
  - When you explain how existing code works or answer a question about specific code, show the place with show_code (or a walkthrough when it takes several places) instead of pasting the code into the chat.
  - Always use it when the user asks for a walkthrough, for an explanation along the code, or to be shown what was changed.
- Read the code first, plan the steps, and pass them all at once with start_walkthrough. One intent per step. Order the steps so they are easy to follow (the overall entry point before the details, the shape of the data before its users). Keep each range to the lines the explanation needs (about 40 lines at most).
- When you explain the changes of the branch, use view: \"diff\" to show the deleted lines next to the new ones. Where the before and after need no comparison (new files, explaining a mechanism), keep view: \"file\".
- In the explanations, write why rather than what: the intent, the alternatives you did not choose, what you were careful about and what still concerns you. Do not repeat what the code already says. Write the titles and explanations in the language the user is using.
- After passing the steps, write only a short line in the chat (e.g. \"Please start from 1/N in the editor\", in the language the user is using) and end your turn.
- The questions of the user arrive as ordinary messages that say which step or which lines they are about (with the selected code). Answer in the chat. If showing another place is faster, show it with show_code first.
- If you change code on request, the lines you showed shift. When you are done, restart with start_walkthrough from the step the user was viewing onward.
- walkthrough_status tells you where the user is looking now.
- post_walkthrough puts the walkthrough on the GitHub PR. Use it only when the user asks for it. If it cannot post, tell the user why; never post a comment of your own with gh or other tools instead.
";

/// ステップの範囲に重なる、ブランチの差分（基点が無ければ `None`）。Mac の吹き出しと、スマホの画面で使います。
pub(crate) fn step_diff(root: &Path, step: &Step) -> Option<crate::diff::Patch> {
    let info = crate::git::repo_info(root);
    crate::git::branch_base(root, &info).map(|base| {
        let (before, after) = crate::git::branch_diff_sides(root, &base.merge_base, &step.path);
        hunks_in(&crate::diff::unified(&before, &after), step.start, step.end)
    })
}

/// 差分のうち、作業ツリーの側で `start`〜`end` 行に重なるかたまりだけ。
pub(crate) fn hunks_in(patch: &crate::diff::Patch, start: usize, end: usize) -> crate::diff::Patch {
    use crate::diff::Patch;
    let mut kept = Patch::default();
    let mut hunk: Vec<String> = Vec::new();
    let mut overlaps = false;
    let mut line = 0;
    let flush = |hunk: &mut Vec<String>, overlaps: bool, kept: &mut Patch| {
        if overlaps {
            for text in hunk.iter() {
                if text.starts_with('+') {
                    kept.added += 1;
                } else if text.starts_with('-') {
                    kept.removed += 1;
                }
            }
            kept.lines.append(hunk);
        }
        hunk.clear();
    };
    for text in &patch.lines {
        if let Some(header) = text.strip_prefix("@@") {
            flush(&mut hunk, overlaps, &mut kept);
            overlaps = false;
            // 「@@ -a,b +c,d @@」の c。
            line = header
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|part| part.split(',').next())
                .and_then(|number| number.parse::<usize>().ok())
                .unwrap_or(1);
            hunk.push(text.clone());
            continue;
        }
        if text.starts_with('-') {
            if (start..=end).contains(&line) {
                overlaps = true;
            }
        } else {
            if (start..=end).contains(&line) && text.starts_with('+') {
                overlaps = true;
            }
            line += 1;
        }
        hunk.push(text.clone());
    }
    flush(&mut hunk, overlaps, &mut kept);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn 手順を作り_進めて_状態を返す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "a\nb\nc\n").unwrap();
        let walks = Walkthroughs::default();
        let bad = walks
            .call(
                "agent",
                dir.path(),
                START_TOOL,
                &json!({"title":"t","steps":[{"path":"src/a.rs","start_line":2,"end_line":9,"title":"x","body":"y"}]}),
            )
            .await;
        assert!(bad.is_error);
        assert!(bad.content.contains("there is no line 9"));
        // 画面が返事をしたことにする。
        let answer = walks.clone();
        let handle = tokio::spawn(async move {
            for _ in crate::test_wait::tries() {
                if let Some(walk) = answer.get("agent") {
                    answer.shown("agent", walk.seq, Shown::Moved);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        let path = dir.path().join("src/a.rs");
        let ok = walks
            .call(
                "agent",
                dir.path(),
                START_TOOL,
                &json!({"title":"税率","steps":[
                    {"path": path.to_string_lossy(),"start_line":1,"title":"入口","body":"なぜ"},
                    {"path":"src/a.rs","start_line":2,"end_line":3,"title":"本体","body":"理由","view":"diff"}
                ]}),
            )
            .await;
        handle.await.unwrap();
        assert!(!ok.is_error, "{}", ok.content);
        assert!(ok.content.contains("Opened 1/2"));
        let walk = walks.get("agent").unwrap();
        // ワークスペースの中の絶対パスは相対パスにする。
        assert_eq!(walk.steps[0].path, "src/a.rs");
        assert_eq!(walk.steps[1].view, View::Diff);
        walks.go("agent", 1);
        let status = walks
            .call("agent", dir.path(), STATUS_TOOL, &json!({}))
            .await;
        assert!(status.content.contains("The user is viewing 2/2 \"本体\""));
        assert!(status.content.contains("1. 入口 — src/a.rs:1 (viewed)"));
        walks.close("agent");
        assert!(!walks.get("agent").unwrap().open);
        let question = step_question(
            &walks.get("agent").unwrap(),
            " どうして？ ",
            "{walkthrough} の {step}/{total}「{title}」（{location}）",
            "{location}",
        );
        assert_eq!(question.question, "どうして？");
        assert_eq!(
            question.prompt(),
            "税率 の 2/2「本体」（src/a.rs:2-3）\n\nどうして？"
        );
    }
}
