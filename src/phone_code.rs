//! スマホの、コードを見ながらの操作: 行へのコメントと、ウォークスルー。
//!
//! - 返事を待つ依頼（`remote_app::CodeRequest`）です。コメントは Mac のエディタで付ける物と同じ一覧（`review_comments`）に入れるので、
//!   Mac とスマホのどちらから送っても、次の依頼に添えられます。引用するコードは、Mac の側でファイルから読みます。
//! - ウォークスルーは、エージェントごとの今の 1 つを Mac と一緒に見ます。スマホで進めると、Mac の表示も進みます。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::diff::DiffLine;
use crate::remote_app::{CodeDeed, CodeRequest, SendOutcome};
use crate::review::ReviewComment;
use crate::walkthrough::{self, Step, View};
use serde_json::{Value, json};

/// 示す範囲の前後に添える行の数。
const AROUND: usize = 3;
/// 一度に送る行の数の上限。
const MAX_LINES: usize = 200;

impl TanacodeApp {
    pub(super) fn answer_code_request(&mut self, request: &CodeRequest, now: f64) {
        if let CodeDeed::Diagram { source } = &request.deed {
            request.answer.send(self.diagram_for_phone(source, now));
            return;
        }
        let value = match self.live_agent(&request.agent) {
            None => json!({ "state": "gone" }),
            Some(index) => self.do_code_deed(index, &request.deed, now),
        };
        request.answer.send(value);
    }

    /// スマホに頼まれた図を描くのを進めます（毎フレーム呼ぶ）。
    pub(super) fn pump_phone_diagrams(&mut self, now: f64) {
        if !self.phone_diagrams.is_empty() {
            self.phone_diagrams.pump(&self.ctx, now);
        }
    }

    /// 会話の頭に足す物（次の依頼に添えるコメントと、ウォークスルーの今の場所）。
    pub(super) fn phone_code_head(&self, index: usize) -> Value {
        let key = &self.core.agents[index].key;
        let comments: Vec<Value> = self
            .core
            .review_comments
            .get(key)
            .into_iter()
            .flatten()
            .map(|comment| json!({ "place": comment.place(), "text": comment.text }))
            .collect();
        let walk = self.core.walkthroughs.get(key).and_then(|walk| {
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

    fn do_code_deed(&mut self, index: usize, deed: &CodeDeed, now: f64) -> Value {
        let done = json!({ "state": "done" });
        let gone = json!({ "state": "gone" });
        let key = self.core.agents[index].key.clone();
        match deed {
            CodeDeed::Comment {
                path,
                start,
                end,
                text,
            } => {
                let Some(root) = self.core.agents[index].workspace.clone() else {
                    return gone;
                };
                let place = crate::remote_contents::Workspace {
                    root: root.clone(),
                    added: Vec::new(),
                };
                let source = crate::remote_contents::watch_target(Some(&place), path)
                    .ok()
                    .and_then(|path| crate::editor::read_text(&path));
                let Some(source) = source.filter(|source| *end <= source.lines().count()) else {
                    return json!({ "state": "refused", "reason": self.core.l.t("phone_comment_changed") });
                };
                let path = Path::new(path)
                    .strip_prefix(&root)
                    .map_or_else(|_| path.clone(), |inside| inside.display().to_string());
                self.core
                    .review_comments
                    .entry(key)
                    .or_default()
                    .push(ReviewComment {
                        path,
                        start: *start,
                        end: *end,
                        quote: crate::review::quote(&source, *start, *end),
                        text: text.trim().to_owned(),
                    });
                done
            }
            CodeDeed::Uncomment { row, place, text } => {
                // 並びは Mac でも変わるので、見えていた物と同じかを確かめてから消す。
                let list = self.core.review_comments.entry(key).or_default();
                let same =
                    |comment: &ReviewComment| comment.place() == *place && comment.text == *text;
                if !list.get(*row).is_some_and(same) {
                    return gone;
                }
                list.remove(*row);
                done
            }
            CodeDeed::Diagram { .. } => gone,
            CodeDeed::Walk => self.walk_for_phone(index).unwrap_or(gone),
            CodeDeed::WalkGo { step } => {
                self.core.walkthroughs.go(&key, *step);
                self.walk_for_phone(index).unwrap_or(gone)
            }
            CodeDeed::WalkClose => {
                self.core.walkthroughs.close(&key);
                done
            }
            CodeDeed::WalkAsk { text } => {
                let Some(walk) = self.core.walkthroughs.get(&key) else {
                    return gone;
                };
                let asked = walkthrough::step_question(
                    &walk,
                    text,
                    &self.core.l.t("walkthrough_step_question"),
                    &self.core.l.t("walkthrough_aside_question"),
                );
                match self.send_from_phone_quoting(
                    index,
                    (&asked.prompt(), None),
                    Some(&[asked.quote()]),
                    &[],
                    now,
                ) {
                    SendOutcome::Refused { reason, .. } => {
                        json!({ "state": "refused", "reason": reason })
                    }
                    _ => done,
                }
            }
        }
    }

    /// 図の絵。描くのは Mac の内蔵ブラウザなので、描き終わるまで `loading` を返し、スマホが聞き直します。
    fn diagram_for_phone(&mut self, source: &str, now: f64) -> Value {
        use base64::Engine;
        let texts = self.diagram_texts();
        let drawn = self.phone_diagrams.png(source, now, &texts);
        self.phone_diagrams.pump(&self.ctx, now);
        match drawn {
            None => json!({ "state": "loading" }),
            Some(Ok(png)) => json!({
                "state": "ready",
                "data": base64::engine::general_purpose::STANDARD.encode(png),
            }),
            Some(Err(reason)) => json!({ "state": "refused", "reason": reason }),
        }
    }

    fn walk_for_phone(&self, index: usize) -> Option<Value> {
        let agent = &self.core.agents[index];
        let walk = self.core.walkthroughs.get(&agent.key)?;
        let step = walk.shown_step()?;
        let root = agent.workspace.as_deref()?;
        let steps: Vec<Value> = walk
            .steps
            .iter()
            .enumerate()
            .map(|(at, step)| {
                json!({
                    "title": step.title,
                    "place": step.location(),
                    "seen": walk.visited.contains(&at),
                })
            })
            .collect();
        let (from, lines) = excerpt(&root.join(&step.path), step);
        let diff = (step.view == View::Diff).then(|| {
            crate::walkthrough_view::step_diff(root, step).map_or(Value::Null, |patch| {
                let lines: Vec<Value> = patch
                    .lines
                    .iter()
                    .take(MAX_LINES)
                    .map(|line| json!({ "text": line, "kind": DiffLine::of(line).id() }))
                    .collect();
                json!({
                    "lines": lines,
                    "omitted": patch.omitted + patch.lines.len().saturating_sub(MAX_LINES),
                })
            })
        });
        Some(json!({
            "state": "ready",
            "title": walk.title,
            "seq": walk.seq,
            "current": walk.current,
            "aside": walk.aside.is_some(),
            "steps": steps,
            "step": {
                "title": step.title,
                "body": step.body,
                "path": step.path,
                "place": step.location(),
                "start": step.start,
                "end": step.end,
                "from": from,
                "lines": lines,
                "view": if step.view == View::Diff { "diff" } else { "file" },
                "diff": diff,
            },
        }))
    }
}

/// 示す範囲と、その前後の行（初めの行の番号と、行の並び）。読めなければ空です。
fn excerpt(path: &Path, step: &Step) -> (usize, Vec<String>) {
    let from = step.start.saturating_sub(AROUND).max(1);
    let count = (step.end + AROUND + 1).saturating_sub(from).min(MAX_LINES);
    let text = crate::editor::read_text(path).unwrap_or_default();
    let lines = text.lines().skip(from - 1).take(count);
    (from, lines.map(str::to_owned).collect())
}
