//! スマホの、エージェントとの会話の操作。
//!
//! - 返事を待つ依頼（`remote_app::TalkRequest`）です。最適化圧縮・オンラインの切り替え・タスクの停止・入力の候補・追加フォルダ・
//!   書き出し・翻訳を受けます。できるかどうかの判定は Mac の操作と同じ物を使い、できない理由も同じ文で返します。

use super::notice_for_phone;
use crate::store::Entry;
use crate::{
    core::{
        Core, ExportDialog, Shown, entry, failure_reason, short_tokens,
        tasks::{self, flow_state},
    },
    remote_app::{PhonePlace, TalkDeed, TalkRequest},
};
use serde_json::{Value, json};
use std::path::PathBuf;

/// 入力の候補の数。
const SUGGESTIONS: usize = 8;
/// ファイルの一覧を覚えておく長さ（秒）。
const FILES_KEPT: f64 = 30.0;

fn refused(reason: String) -> Value {
    json!({ "state": "refused", "reason": reason })
}

impl Core {
    /// エージェントの画面に出す、会話の様子（コンテキストの量・オンライン・追加フォルダ）。
    pub(crate) fn talk_info(&mut self, index: usize, now: f64) -> Value {
        let tasks: Vec<Value> = (self.tasks_of(index, now).iter())
            .map(|task| {
                let mut row = self.phone_task(task);
                if task.state != tasks::TaskState::Running {
                    row["state"] = json!(self.l.t(task.state.label_key()));
                }
                row
            })
            .collect();
        let agent = &self.agents[index];
        let (tokens, window) = self.context_usage_of(index);
        let connecting = agent.live.transition() == Some(crate::provider::Transition::Warming);
        let online = self.supports_live(index).then(|| {
            json!({
                "on": agent.busy || agent.live.is_open(),
                "note": match () {
                    () if connecting => self.l.t("agent_connecting"),
                    () if agent.busy => self.l.t("agent_live_busy"),
                    () => String::new(),
                },
            })
        });
        json!({
            "context": self.l
                .t("context_usage")
                .replace("{tokens}", &short_tokens(tokens))
                .replace("{window}", &short_tokens(window)),
            // 会話がまだ無ければ null。今は始められなければ、その理由の文。
            "compact": (!agent.history.is_empty()).then(|| {
                self.compact_refusal(index)
                    .map(|key| self.l.t(key))
                    .unwrap_or_default()
            }),
            "online": online,
            "exports": !agent.items.is_empty(),
            "tasks": tasks,
            "walk": self.phone_code_head(index)["walk"],
            "folders": agent
                .added_folders
                .iter()
                .map(|folder| folder.display().to_string())
                .collect::<Vec<_>>(),
        })
    }

    pub(super) fn answer_talk_request(&mut self, request: &TalkRequest, shown: &Shown) {
        if let TalkDeed::Translate { row, retry } = &request.deed {
            let value = self.translate_for_phone(&request.agent, row, *retry);
            request.answer.send(value);
            return;
        }
        let value = match self.live_agent(&request.agent) {
            None => json!({ "state": "gone" }),
            Some(index) => self.do_talk_deed(index, &request.deed, shown),
        };
        request.answer.send(value);
    }

    fn do_talk_deed(&mut self, index: usize, deed: &TalkDeed, shown: &Shown) -> Value {
        let done = || json!({ "state": "done" });
        match deed {
            TalkDeed::Compact => match self.start_compact(index, shown) {
                Ok(()) => done(),
                Err(key) => refused(self.l.t(key)),
            },
            TalkDeed::Online { on: true } => match self.go_online(index) {
                Ok(()) => done(),
                Err(key) => refused(self.l.t(key)),
            },
            TalkDeed::Online { on: false } => {
                if self.agents[index].busy {
                    return refused(self.l.t("agent_live_busy"));
                }
                self.go_offline(index);
                done()
            }
            TalkDeed::StopTask { task } => {
                let key = self.agents[index].key.clone();
                if !self
                    .background
                    .brief(&key)
                    .iter()
                    .any(|job| &job.id == task)
                {
                    return refused(self.l.t("task_already_finished"));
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
            TalkDeed::Task { task } => self.phone_task_detail(index, task, shown.now),
            TalkDeed::Suggest { text } => {
                json!({ "state": "ready", "rows": self.suggest_for_phone(index, text, shown.now) })
            }
            TalkDeed::AddFolder { folder } => {
                let Some(workspace) = self.agents[index].workspace.clone() else {
                    return refused(self.l.t("added_folder_no_workspace"));
                };
                let Ok(path) = crate::remote_folders::resolve(folder) else {
                    return refused(self.l.t("remote_app_error_outside"));
                };
                match self.add_folder_path(index, &workspace, &path) {
                    Ok(()) => done(),
                    Err(error) => refused(error),
                }
            }
            TalkDeed::RemoveFolder { folder } => {
                let removed = |added: &PathBuf| added.display().to_string() == *folder;
                if !self.agents[index].added_folders.iter().any(removed) {
                    return done();
                }
                let saved = self.change_agent_or_tell(index, |agent| {
                    agent.added_folders.retain(|added| !removed(added));
                });
                match saved {
                    Ok(()) => done(),
                    Err(_) => self.unsaved(),
                }
            }
            TalkDeed::Export { options } => {
                let mut entries =
                    self.entries_with_notes(self.agents[index].items.iter().map(entry).collect());
                for entry in &mut entries {
                    if let Entry::Notice { text, kind } = entry {
                        *text = notice_for_phone(&self.l, text, *kind).into_owned();
                    }
                }
                let dialog = ExportDialog {
                    agent: index,
                    from: 0,
                    to: crate::export::prompts(&entries).len().saturating_sub(1),
                    options: *options,
                };
                let (name, html) = self.export_html(&dialog, &entries);
                json!({ "state": "ready", "name": name, "html": html })
            }
            TalkDeed::Translate { .. } => json!({ "state": "gone" }),
        }
    }

    /// タスク 1 つの中身: 裏のコマンドは出力の終わり、ワークフローは段ごとのエージェント。
    fn phone_task_detail(&self, index: usize, id: &str, now: f64) -> Value {
        let Some(task) = (self.tasks_of(index, now))
            .into_iter()
            .find(|task| task.id.id == id)
        else {
            return json!({ "state": "gone" });
        };
        let mut lines: Vec<Value> = Vec::new();
        let agent = &self.agents[index];
        match task.id.kind {
            tasks::TaskKind::Command => {
                let output = self.background.output_tail(id, tasks::DETAIL_LINES);
                lines.extend(output.unwrap_or_default().iter().map(|line| json!(line)));
            }
            tasks::TaskKind::Workflow => {
                let view = agent.workflows.get(id).zip(agent.tool_row(id));
                if let Some((view, row)) = view {
                    let run = flow_state(view, row);
                    for column in super::super::flow::columns(view, run) {
                        let title = column.title.clone().unwrap_or_default();
                        lines.push(json!(
                            format!("{title} {}/{}", column.done, column.total).trim()
                        ));
                        lines.extend(column.nodes.iter().map(|node| {
                            let state = tasks::TaskState::from(node.state);
                            json!(format!(
                                "・{}（{}）",
                                node.label,
                                self.l.t(state.label_key())
                            ))
                        }));
                    }
                }
            }
            tasks::TaskKind::Delegate => {}
        }
        json!({
            "state": "ready",
            "status": self.l.t(if task.stopping { "task_stopping" } else { task.state.label_key() }),
            "progress": tasks::progress_text(&task.progress, &self.l),
            "lines": lines,
        })
    }

    /// 入力欄の文（キャレットの前まで）に合う候補。選んだあとの文も作って返します（Mac の入力欄と同じ決まり）。
    fn suggest_for_phone(&mut self, index: usize, text: &str, now: f64) -> Vec<Value> {
        let agent = &self.agents[index];
        let (key, added) = (agent.key.clone(), agent.other_folders());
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
                        "detail": self.command_detail(command),
                        "text": format!("/{} ", command.name),
                    })
                })
                .collect();
        }
        let Some((at, query)) = crate::file_ref::partial(text) else {
            return Vec::new();
        };
        let fresh = (self.phone.talk.files.as_ref())
            .is_some_and(|(seen, read, _)| *seen == key && now - read < FILES_KEPT);
        if !fresh {
            let files = crate::file_ref::list(&workspace, &added);
            self.phone.talk.files = Some((key, now, files));
        }
        let files = self
            .phone
            .talk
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
                .and_then(|(id, _)| self.phone_channel(id))
                .and_then(|index| self.channels[index].find_any(row))
                .filter(|post| !post.deleted())
                .map(|post| post.text.clone()),
            None => self.live_agent(place).and_then(|index| {
                let (_, text) = self.agents[index].named_row(row)?;
                Some(text.to_owned())
            }),
        };
        let Some(text) = text else {
            return gone;
        };
        let mut translations = self.translations.lock();
        if !translations.available() {
            return refused(self.l.t("auto_translate_unavailable"));
        }
        match translations.state(&text) {
            None => translations.toggle(&text),
            Some(State::Failed(_)) if retry => translations.retry(&text),
            _ => {}
        }
        match translations.state(&text) {
            Some(State::Open(translated)) => json!({ "state": "ready", "text": &**translated }),
            Some(State::Failed(outcome)) => {
                let reason = failure_reason(&self.l, outcome);
                refused(reason.unwrap_or_else(|| self.l.t("translate_same_language")))
            }
            Some(State::Loading) | None => json!({ "state": "loading" }),
        }
    }
}
