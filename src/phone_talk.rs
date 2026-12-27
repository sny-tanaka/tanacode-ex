//! スマホの、エージェントとの会話の操作。
//!
//! - 返事を待つ依頼（`remote_app::TalkRequest`）です。最適化圧縮・オンラインの切り替え・タスクの停止・入力の候補・追加フォルダ・
//!   書き出し・翻訳を受けます。できるかどうかの判定は Mac の操作と同じ物を使い、できない理由も同じ文で返します。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{PhonePlace, TalkDeed, TalkRequest};
use serde_json::{Value, json};

/// 入力の候補の数。
const SUGGESTIONS: usize = 8;
/// ファイルの一覧を覚えておく長さ（秒）。
const FILES_KEPT: f64 = 30.0;

/// 入力の候補の材料。
#[derive(Default)]
pub(super) struct PhoneTalk {
    /// 入力の候補にするファイル（エージェントの鍵・読んだ時刻・一覧）。
    files: Option<(String, f64, Vec<crate::file_ref::FileEntry>)>,
}

fn refused(reason: String) -> Value {
    json!({ "state": "refused", "reason": reason })
}

impl TanacodeApp {
    /// エージェントの画面に出す、会話の様子（コンテキストの量・オンライン・追加フォルダ）。
    pub(super) fn talk_info(&mut self, index: usize, now: f64) -> Value {
        let tasks: Vec<Value> = (self.core.tasks_of(index, now).iter())
            .map(|task| {
                let mut row = self.core.phone_task(task);
                if task.state != tasks::TaskState::Running {
                    row["state"] = json!(self.core.l.t(task.state.label_key()));
                }
                row
            })
            .collect();
        let agent = &self.core.agents[index];
        let (tokens, window) = self.core.context_usage_of(index);
        let connecting = agent.live.transition() == Some(crate::provider::Transition::Warming);
        let online = self.core.supports_live(index).then(|| {
            json!({
                "on": agent.busy || agent.live.is_open(),
                "note": match () {
                    () if connecting => self.core.l.t("agent_connecting"),
                    () if agent.busy => self.core.l.t("agent_live_busy"),
                    () => String::new(),
                },
            })
        });
        json!({
            "context": self
                .core.l
                .t("context_usage")
                .replace("{tokens}", &short_tokens(tokens))
                .replace("{window}", &short_tokens(window)),
            // 会話がまだ無ければ null。今は始められなければ、その理由の文。
            "compact": (!agent.history.is_empty()).then(|| {
                self.core.compact_refusal(index)
                    .map(|key| self.core.l.t(key))
                    .unwrap_or_default()
            }),
            "online": online,
            "exports": !agent.items.is_empty(),
            "tasks": tasks,
            "walk": self.core.phone_code_head(index)["walk"],
            "folders": agent
                .added_folders
                .iter()
                .map(|folder| folder.display().to_string())
                .collect::<Vec<_>>(),
        })
    }

    pub(super) fn answer_talk_request(&mut self, request: &TalkRequest, now: f64) {
        if let TalkDeed::Translate { row, retry } = &request.deed {
            let value = self.translate_for_phone(&request.agent, row, *retry);
            request.answer.send(value);
            return;
        }
        let value = match self.live_agent(&request.agent) {
            None => json!({ "state": "gone" }),
            Some(index) => self.do_talk_deed(index, &request.deed, now),
        };
        request.answer.send(value);
    }

    fn do_talk_deed(&mut self, index: usize, deed: &TalkDeed, now: f64) -> Value {
        let done = || json!({ "state": "done" });
        match deed {
            TalkDeed::Compact => match self.start_compact(index, now) {
                Ok(()) => done(),
                Err(key) => refused(self.core.l.t(key)),
            },
            TalkDeed::Online { on: true } => match self.go_online(index) {
                Ok(()) => done(),
                Err(key) => refused(self.core.l.t(key)),
            },
            TalkDeed::Online { on: false } => {
                if self.core.agents[index].busy {
                    return refused(self.core.l.t("agent_live_busy"));
                }
                self.core.go_offline(index);
                done()
            }
            TalkDeed::StopTask { task } => {
                let key = self.core.agents[index].key.clone();
                if !self
                    .core
                    .background
                    .brief(&key)
                    .iter()
                    .any(|job| &job.id == task)
                {
                    return refused(self.core.l.t("task_already_finished"));
                }
                self.stop_task(&tasks::TaskId {
                    kind: tasks::TaskKind::Command,
                    id: task.clone(),
                });
                done()
            }
            TalkDeed::Tools => self.tools_for_phone(index),
            TalkDeed::Builtin { name, on } => self.set_builtin_from_phone(index, name, *on),
            TalkDeed::Server { name, act } => self.server_act_from_phone(index, name, act),
            TalkDeed::Offer { id, reply } => self.answer_offer_from_phone(index, id, *reply),
            TalkDeed::PluginCommand { id, plugin, run } => {
                self.answer_command_from_phone(index, id, plugin, *run)
            }
            TalkDeed::Task { task } => self.phone_task_detail(index, task, now),
            TalkDeed::Suggest { text } => {
                json!({ "state": "ready", "rows": self.suggest_for_phone(index, text, now) })
            }
            TalkDeed::AddFolder { folder } => {
                let Some(workspace) = self.core.agents[index].workspace.clone() else {
                    return refused(self.core.l.t("added_folder_no_workspace"));
                };
                let Ok(path) = crate::remote_folders::resolve(folder) else {
                    return refused(self.core.l.t("remote_app_error_outside"));
                };
                match self.add_folder_path(index, &workspace, &path) {
                    Ok(()) => done(),
                    Err(error) => refused(error),
                }
            }
            TalkDeed::RemoveFolder { folder } => {
                let agent = &mut self.core.agents[index];
                let before = agent.added_folders.len();
                agent
                    .added_folders
                    .retain(|added| added.display().to_string() != *folder);
                if agent.added_folders.len() != before {
                    self.save_agent(index);
                }
                done()
            }
            TalkDeed::Export { options } => {
                let entries = self
                    .core
                    .entries_with_notes(self.core.agents[index].items.iter().map(entry).collect());
                let dialog = ExportDialog {
                    agent: index,
                    from: 0,
                    to: crate::export::prompts(&entries).len().saturating_sub(1),
                    options: *options,
                };
                let (name, html) = self.core.export_html(&dialog, &entries);
                json!({ "state": "ready", "name": name, "html": html })
            }
            TalkDeed::Translate { .. } => json!({ "state": "gone" }),
        }
    }

    /// タスク 1 つの中身: 裏のコマンドは出力の終わり、ワークフローは段ごとのエージェント。
    fn phone_task_detail(&self, index: usize, id: &str, now: f64) -> Value {
        let Some(task) = (self.core.tasks_of(index, now))
            .into_iter()
            .find(|task| task.id.id == id)
        else {
            return json!({ "state": "gone" });
        };
        let mut lines: Vec<Value> = Vec::new();
        let agent = &self.core.agents[index];
        match task.id.kind {
            tasks::TaskKind::Command => {
                let output = self.core.background.output_tail(id, tasks::DETAIL_LINES);
                lines.extend(output.unwrap_or_default().iter().map(|line| json!(line)));
            }
            tasks::TaskKind::Workflow => {
                let view = agent.workflows.get(id).zip(agent.tool_row(id));
                if let Some((view, row)) = view {
                    let run = flow_state(view, row);
                    for column in crate::core::flow::columns(view, run) {
                        let title = column.title.clone().unwrap_or_default();
                        lines.push(json!(
                            format!("{title} {}/{}", column.done, column.total).trim()
                        ));
                        lines.extend(column.nodes.iter().map(|node| {
                            let state = tasks::TaskState::from(node.state);
                            json!(format!(
                                "・{}（{}）",
                                node.label,
                                self.core.l.t(state.label_key())
                            ))
                        }));
                    }
                }
            }
            tasks::TaskKind::Delegate => {}
        }
        json!({
            "state": "ready",
            "status": self.core.l.t(if task.stopping { "task_stopping" } else { task.state.label_key() }),
            "progress": tasks::progress_text(&task.progress, &self.core.l),
            "lines": lines,
        })
    }

    /// 入力欄の文（キャレットの前まで）に合う候補。選んだあとの文も作って返します（Mac の入力欄と同じ決まり）。
    fn suggest_for_phone(&mut self, index: usize, text: &str, now: f64) -> Vec<Value> {
        let agent = &self.core.agents[index];
        let (key, added) = (agent.key.clone(), agent.added_folders.clone());
        let Some(workspace) = agent.workspace.clone() else {
            return Vec::new();
        };
        if let Some(query) = crate::commands::partial(text) {
            let list = crate::commands::list(
                &crate::skills::Roots::of(&workspace, &added),
                &agent.mcp.prompts(),
            );
            return crate::commands::suggestions(&list, query)
                .into_iter()
                .take(SUGGESTIONS)
                .map(|command| {
                    json!({
                        "label": format!("/{}", command.name),
                        "detail": self.core.command_detail(command),
                        "text": format!("/{} ", command.name),
                    })
                })
                .collect();
        }
        let Some((at, query)) = crate::file_ref::partial(text) else {
            return Vec::new();
        };
        let fresh = (self.phone_talk.files.as_ref())
            .is_some_and(|(seen, read, _)| *seen == key && now - read < FILES_KEPT);
        if !fresh {
            let files = crate::file_ref::list(&workspace, &added);
            self.phone_talk.files = Some((key, now, files));
        }
        let files = self
            .phone_talk
            .files
            .as_ref()
            .map_or(&[][..], |(_, _, files)| files);
        crate::file_ref::suggestions(files, query)
            .into_iter()
            .take(SUGGESTIONS)
            .map(|file| {
                let mut completed = text.to_owned();
                crate::file_ref::complete(&mut completed, at, &file.path);
                json!({
                    "label": format!("@{}", file.shown.rsplit('/').next().unwrap_or(&file.shown)),
                    "detail": file.shown,
                    "text": completed,
                })
            })
            .collect()
    }

    /// 返事か投稿の文を日本語に訳します。訳し終わるまでは `loading` を返し、スマホが聞き直します。
    fn translate_for_phone(&mut self, place: &str, row: &str, retry: bool) -> Value {
        use crate::translate::State;
        let gone = json!({ "state": "gone" });
        let text = match PhonePlace::parse(place) {
            Some(place) => place
                .posts()
                .and_then(|(id, _)| self.core.phone_channel(id))
                .and_then(|index| self.core.channels[index].find_any(row))
                .filter(|post| !post.deleted())
                .map(|post| post.text.clone()),
            None => self.live_agent(place).and_then(|index| {
                let (_, text) = self.core.agents[index].named_row(row)?;
                Some(text.to_owned())
            }),
        };
        let Some(text) = text else {
            return gone;
        };
        let translations = self.core.translations.get_mut();
        if !translations.available() {
            return refused(self.core.l.t("auto_translate_unavailable"));
        }
        match translations.state(&text) {
            None => translations.toggle(&text),
            Some(State::Failed(_)) if retry => translations.retry(&text),
            _ => {}
        }
        match translations.state(&text) {
            Some(State::Open(translated)) => json!({ "state": "ready", "text": translated }),
            Some(State::Failed(outcome)) => {
                let reason = failure_reason(&self.core.l, outcome);
                refused(reason.unwrap_or_else(|| self.core.l.t("translate_same_language")))
            }
            Some(State::Loading) | None => json!({ "state": "loading" }),
        }
    }
}
