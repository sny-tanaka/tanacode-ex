//! スマホからの、既存の会話（Claude Code の会話ログ）の取り込み。
//!
//! - 返事を待つ依頼（`remote_app::ImportRequest`）です。探すのと読むのは Mac の画面と同じ裏の処理（`start_import_list`・
//!   `begin_import`）で、終わるまで `loading` を返し、スマホが聞き直します。
//! - Mac で開いている取り込みのダイアログとは別に状態を持ち、Mac の画面で選んでいる会話も変えません。
//! - 会話ログのパスと設定フォルダは送りません。取り込む会話は、見せた一覧の中の会話 ID で受け取ります。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::import::ImportDialog;
use crate::remote_app::{ImportDeed, ImportRequest};
use serde_json::{Value, json};

/// 一度に出す会話の数（多いときは、絞り込みの語で探してもらう）。
const SHOWN: usize = 50;

/// スマホで開いている取り込み。
#[derive(Default)]
pub(super) struct PhoneImport {
    pub(super) dialog: ImportDialog,
    /// 取り込んで作ったエージェントの鍵。
    pub(super) made: Option<String>,
}

impl TanacodeApp {
    pub(super) fn answer_import_request(&mut self, request: &ImportRequest) {
        let value = match &request.deed {
            ImportDeed::Open { connection } => self.open_phone_import(connection.as_deref()),
            ImportDeed::List { query } => self.phone_import_list(query),
            ImportDeed::Take {
                conversation,
                channel,
            } => self.take_phone_import(conversation, channel),
            ImportDeed::Wait => self.phone_import_result(),
        };
        request.answer.send(value);
    }

    fn open_phone_import(&mut self, connection: Option<&str>) -> Value {
        let connections: Vec<(String, String)> = self
            .claude_connections()
            .into_iter()
            .map(|profile| (profile.id.clone(), profile.name.clone()))
            .collect();
        let chosen = connections
            .iter()
            .find(|(id, _)| Some(id.as_str()) == connection)
            .or(connections.first())
            .map(|(id, _)| id.clone());
        if let Some(chosen) = &chosen {
            let generation = self.next_import_generation();
            let mut import = PhoneImport::default();
            import.dialog.restart(chosen.clone(), generation);
            self.phone_tools.import = Some(import);
            self.start_import_list(generation);
        }
        let named = |(id, label): &(String, String)| json!({ "id": id, "label": label });
        let channels: Vec<Value> = self
            .core
            .channels
            .iter()
            .filter(|channel| !channel.archived)
            .map(|channel| json!({ "id": channel.id, "label": format!("#{}", channel.name) }))
            .collect();
        json!({
            "state": "ready",
            "connection": chosen,
            "connections": connections.iter().map(named).collect::<Vec<_>>(),
            "channels": channels,
        })
    }

    fn phone_import_list(&mut self, query: &str) -> Value {
        let Some(import) = &mut self.phone_tools.import else {
            return json!({ "state": "gone" });
        };
        import.dialog.query = query.to_owned();
        if import.dialog.found.is_none() {
            return json!({ "state": "loading" });
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let now = store::now_secs();
        let shown = import.dialog.shown();
        let rows: Vec<Value> = shown
            .iter()
            .take(SHOWN)
            .map(|found| {
                let folder = import_folder(&found.cwd, home.as_deref());
                let time = post_clock(found.updated_at, now);
                json!({ "id": found.id, "title": found.title, "note": format!("{folder} · {time}") })
            })
            .collect();
        json!({ "state": "ready", "rows": rows, "more": shown.len().saturating_sub(SHOWN) })
    }

    fn take_phone_import(&mut self, conversation: &str, channel: &str) -> Value {
        let gone = json!({ "state": "gone" });
        if !self
            .core
            .channel_index(channel)
            .is_some_and(|index| !self.core.channels[index].archived)
        {
            return json!({ "state": "refused", "reason": self.core.l.t("import_channel_missing") });
        }
        let Some(mut import) = self.phone_tools.import.take() else {
            return gone;
        };
        if !import.dialog.reading {
            import.made = None;
            import.dialog.channel = channel.to_owned();
            import.dialog.selected = Some(conversation.to_owned());
            // 絞り込みを打ち直していても、見せた会話なら取り込む。
            import.dialog.query.clear();
            if import.dialog.chosen().is_none() {
                self.phone_tools.import = Some(import);
                return gone;
            }
            self.begin_import(&mut import.dialog, false);
        }
        self.phone_tools.import = Some(import);
        self.phone_import_result()
    }

    fn phone_import_result(&self) -> Value {
        match &self.phone_tools.import {
            None => json!({ "state": "gone" }),
            Some(import) if import.dialog.reading => json!({ "state": "loading" }),
            Some(import) => match (&import.made, &import.dialog.error) {
                (Some(agent), _) => json!({ "state": "done", "agent": agent }),
                (None, Some(reason)) => json!({ "state": "refused", "reason": reason }),
                (None, None) => json!({ "state": "gone" }),
            },
        }
    }
}
