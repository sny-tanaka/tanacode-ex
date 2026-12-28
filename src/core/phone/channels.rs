//! スマホからのチャンネルの操作（作成・編集・「メンション以外にも反応する」・アーカイブと復元）。
//!
//! - 返事を待つ依頼（`remote_app::ChannelRequest`）です。検証と作成は Mac のダイアログと同じ関数を使います。
//! - 作業フォルダは、スマホがフォルダの一覧（`remote_folders`）から選んだ物を、受け取ったときにもう一度確かめます。
//! - スマホの操作では、Mac で見ている画面を切り替えません。

use crate::{
    core::{ArchiveKind, ChannelDraft, Core, Effect, RestoreRefusal, Shown, settings_workspace},
    remote_app::{ChannelDeed, ChannelDraft as PhoneDraft, ChannelRequest},
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

impl Core {
    pub(super) fn answer_channel_request(&mut self, request: &ChannelRequest, shown: &mut Shown) {
        let value = match &request.deed {
            ChannelDeed::Open { channel: None } => self.new_channel_form(),
            ChannelDeed::Create(draft) => self.create_channel_from_phone(draft, shown),
            ChannelDeed::Archived => self.archived_channels_for_phone(),
            ChannelDeed::Restore { channel } => self.restore_channel_from_phone(channel),
            ChannelDeed::Open {
                channel: Some(channel),
            } => self.with_channel(channel, Self::channel_form),
            ChannelDeed::Save {
                channel,
                name,
                folder,
                folders,
            } => self.with_channel(channel, |core, index| {
                core.save_channel_from_phone(
                    index,
                    name,
                    folder.as_deref(),
                    folders.as_deref(),
                    shown,
                )
            }),
            ChannelDeed::HearsAll { channel, on } => self.with_channel(channel, |core, index| {
                match core.set_master_hears_all(index, *on) {
                    Ok(()) => json!({ "state": "done" }),
                    Err(_) => core.unsaved(),
                }
            }),
            ChannelDeed::Archive { channel } => self.with_channel(channel, |core, index| {
                core.archive_channel_from_phone(index, shown)
            }),
        };
        request.answer.send(value);
    }

    fn with_channel(&mut self, id: &str, act: impl FnOnce(&mut Self, usize) -> Value) -> Value {
        match self.phone_channel(id) {
            Some(index) => act(self, index),
            None => json!({ "state": "gone" }),
        }
    }

    fn refused(&self, field: &str, key: &str) -> Value {
        json!({ "state": "refused", "field": field, "reason": self.l.t(key) })
    }

    /// 新しいチャンネルの初めの中身（Mac のダイアログと同じ）と、選べるエージェント定義。
    fn new_channel_form(&self) -> Value {
        let mut value = self.definition_list();
        value["state"] = json!("ready");
        value["name"] = json!(self.next_channel_name());
        value["folder"] = json!(settings_workspace(&self.settings));
        value["folders"] = json!([]);
        value["master"] = match self.templates.as_slice() {
            [only] => json!(only.id),
            _ => Value::Null,
        };
        value
    }

    fn channel_form(&mut self, index: usize) -> Value {
        let channel = &self.channels[index];
        json!({
            "state": "ready",
            "name": channel.name,
            "folder": self.channel_workspace(channel),
            "folders": channel.folders,
        })
    }

    fn create_channel_from_phone(&mut self, draft: &PhoneDraft, shown: &mut Shown) -> Value {
        let Ok(workspace) = crate::remote_folders::resolve(&draft.folder) else {
            return self.refused("folder", "channel_folder_choose");
        };
        let Some(folders) = more_folders(&draft.folders, &[]) else {
            return self.refused("folder", "channel_folder_gone");
        };
        let mac = ChannelDraft {
            name: draft.name.clone(),
            workspace: Some(workspace),
            folders,
            master: Some(draft.master.clone()),
            ..ChannelDraft::default()
        };
        let index = match self.make_channel(&mac) {
            Ok(index) => index,
            Err(problem) => return self.refused(problem_field(problem), problem),
        };
        // 初めてのチャンネルなら、Mac も案内の画面からそのチャンネルへ移る。
        if self.channels.len() == 1 {
            let channel = &self.channels[index];
            shown.show_channel(&channel.id, &channel.master, self.viewing.focused);
            self.effects.push(Effect::ChannelOpened(channel.id.clone()));
        }
        // 追加できなかったエージェントがあっても、チャンネルはできている。理由を添えて返す。
        let mut notes: Vec<String> = Vec::new();
        for (definition, count) in &draft.members {
            for _ in 0..*count {
                let note = match self.try_add_member(index, Some(definition), None) {
                    Ok(invited) => invited.note(&self.l),
                    Err(reason) => Some(reason),
                };
                notes.extend(note.filter(|note| !notes.contains(note)));
            }
        }
        json!({
            "state": "done",
            "key": crate::remote_app::PhonePlace::Channel(self.channels[index].id.clone()).key(),
            "note": notes.join("\n"),
        })
    }

    fn save_channel_from_phone(
        &mut self,
        index: usize,
        name: &str,
        folder: Option<&str>,
        folders: Option<&[String]>,
        shown: &Shown,
    ) -> Value {
        // 変えていないフォルダは、開ける場所の外にあってもそのままにできる。
        let current = self.channel_workspace(&self.channels[index]);
        let same = |folder: &str| current.as_deref() == Some(Path::new(folder));
        let workspace = match folder.filter(|folder| !same(folder)) {
            None => current.clone(),
            Some(folder) => match crate::remote_folders::resolve(folder) {
                Ok(path) => Some(path),
                Err(_) => return self.refused("folder", "channel_folder_choose"),
            },
        };
        let known = self.channels[index].folders.clone();
        let folders = match folders {
            None => known,
            Some(folders) => match more_folders(folders, &known) {
                Some(folders) => folders,
                None => return self.refused("folder", "channel_folder_gone"),
            },
        };
        match self.apply_channel_edit(index, name, workspace, folders, shown) {
            Ok(()) => json!({ "state": "done" }),
            Err("channel_save_failed") => self.unsaved(),
            Err(problem) => self.refused(problem_field(problem), problem),
        }
    }

    fn archive_channel_from_phone(&mut self, index: usize, shown: &mut Shown) -> Value {
        let id = self.channels[index].id.clone();
        if self
            .agents
            .iter()
            .any(|agent| agent.busy && !agent.archived && agent.channel == id)
        {
            return self.refused("", "archive_busy");
        }
        self.archive_channel_with_undo(index, shown);
        if self.channel_index(&id).is_some() {
            return self.refused("", "remote_app_error_failed");
        }
        json!({ "state": "done" })
    }

    pub(crate) fn archived_channels_for_phone(&self) -> Value {
        let Ok(archived) = self.read_archived(&ArchiveKind::Channels) else {
            return self.refused("", "archive_read_failed");
        };
        let channels: Vec<Value> = archived
            .channels
            .into_iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect();
        json!({ "state": "ready", "channels": channels })
    }

    fn restore_channel_from_phone(&mut self, id: &str) -> Value {
        match self.restore_channel(id) {
            Ok(()) => json!({ "state": "done" }),
            Err(RestoreRefusal::Deleting) => self.refused("", "archive_restore_deleting"),
            Err(RestoreRefusal::MasterCleaning(reason)) => {
                json!({ "state": "refused", "field": "", "reason": reason })
            }
            Err(RestoreRefusal::Unavailable) => json!({ "state": "gone" }),
        }
    }
}

/// スマホが選んだ 2 つ目以降の作業フォルダを確かめます。`known`（今の設定）にある物は、開ける場所の外にあってもそのままに
/// できます。開けない物があれば `None`。
fn more_folders(folders: &[String], known: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let resolve = |folder: &String| {
        let kept = known.iter().find(|path| *path == Path::new(folder));
        kept.cloned()
            .or_else(|| crate::remote_folders::resolve(folder).ok())
    };
    folders.iter().map(resolve).collect()
}

/// 作れなかった理由（文言のキー）が、どの欄のことか。
fn problem_field(problem: &str) -> &'static str {
    match problem {
        "channel_folder_choose"
        | "channel_folder_gone"
        | "channel_folder_duplicate"
        | "channel_folder_contains"
        | "channel_folder_inside" => "folder",
        "template_missing" => "master",
        _ => "name",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 今の設定にある作業フォルダはそのまま使え_ほかは開ける場所だけを受ける() {
        let known = [PathBuf::from("/srv/front")];
        let more = |folder: &str| more_folders(&[folder.to_owned()], &known);
        assert_eq!(more("/srv/front"), Some(known.to_vec()));
        assert_eq!(more("/srv/other"), None);
        assert_eq!(more("front"), None);
        assert_eq!(more_folders(&[], &known), Some(Vec::new()));
    }
}
