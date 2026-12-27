//! スマホの「概要」「メモ」「コンテキスト」の画面: チャンネルのメモ・エージェントのメモ・コンテキストの内訳。
//!
//! - 返事を待つ依頼（`remote_app::MemoRequest`）です。中身と操作は、Mac の作業台の同じ名前のタブと同じ物を使います。
//! - カードの番号はスマホから届くので、開いている場所のカードかをここで確かめてから変えます。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{MemoDeed, MemoRequest};
use serde_json::{Value, json};

/// コンテキストの内訳で、一度に送る行の数。残りは件数だけを送ります。
const CONTEXT_ROWS: usize = 300;

/// 依頼された場所。
enum Place {
    Channel(String),
    Agent(usize),
}

impl TanacodeApp {
    pub(super) fn answer_memo_request(&mut self, request: &MemoRequest) {
        let place = match request.agent.strip_prefix("channel:") {
            Some(id) => self
                .core
                .phone_channel(id)
                .map(|index| Place::Channel(self.core.channels[index].id.clone())),
            None => self.core.live_agent(&request.agent).map(Place::Agent),
        };
        let gone = json!({ "state": "gone" });
        let value = match place {
            None => gone,
            Some(Place::Channel(id)) => match &request.deed {
                MemoDeed::Open { closed } => self.overview_for_phone(&id, *closed),
                deed => self.do_overview_deed(&id, deed).unwrap_or(gone),
            },
            Some(Place::Agent(index)) => match &request.deed {
                MemoDeed::Open { closed } => self.memo_for_phone(index, *closed),
                MemoDeed::Context { by_size } => self.context_for_phone(index, *by_size),
                deed => self.do_memo_deed(index, deed).unwrap_or(gone),
            },
        };
        request.answer.send(value);
    }

    fn saved(&self, result: rusqlite::Result<()>) -> Value {
        match result {
            Ok(()) => json!({ "state": "done" }),
            Err(error) => json!({
                "state": "refused",
                "reason": format!("{}: {error}", self.core.l.t("save_failed")),
            }),
        }
    }

    fn overview_for_phone(&self, channel: &str, closed: bool) -> Value {
        use channel_memo::Section;
        let cards = channel_memo::cards(&self.core.memo, channel, closed).unwrap_or_default();
        let sections: Vec<Value> = Section::ALL
            .into_iter()
            .map(|section| {
                let cards: Vec<Value> = cards
                    .iter()
                    .filter(|card| card.section == section)
                    .map(|card| {
                        json!({
                            "id": card.id,
                            "number": card.number,
                            "title": card.title,
                            // 進捗はエージェントごとの 1 枚なので、持ち主を出す。
                            "owner": (section == Section::Progress)
                                .then(|| self.core.overview_who(&card.author)),
                            "assignee": card.assignee.as_ref()
                                .filter(|_| section == Section::Remaining)
                                .map(|id| self.core.overview_who(id)),
                            "thread": card.thread.as_ref()
                                .map(|root| format!("thread:{channel}:{root}")),
                            "checked": card.checked,
                            "closed": card.closed.is_some(),
                        })
                    })
                    .collect();
                json!({
                    "id": section.as_str(),
                    "checkable": section.checkable(),
                    // 進捗を書くのは、その持ち主のエージェントだけ。
                    "writable": section != Section::Progress,
                    "cards": cards,
                })
            })
            .collect();
        json!({ "state": "ready", "sections": sections })
    }

    fn do_overview_deed(&mut self, channel: &str, deed: &MemoDeed) -> Option<Value> {
        use channel_memo::Section;
        if let MemoDeed::Add { section, title } = deed {
            let section =
                Section::parse(section).filter(|section| *section != Section::Progress)?;
            let result = channel_memo::add_by_user(&self.core.memo, channel, section, title);
            return Some(self.saved(result));
        }
        let id = deed.card()?;
        let card = channel_memo::cards(&self.core.memo, channel, true)
            .ok()?
            .into_iter()
            .find(|card| card.id == id)?;
        let open = card.closed.is_none();
        let result = match deed {
            MemoDeed::Card { .. } => {
                let notes: Vec<Value> = channel_memo::notes(&self.core.memo, id)
                    .unwrap_or_default()
                    .iter()
                    .map(
                        |note| json!({ "who": self.core.overview_who(&note.author), "text": crate::memo::shown_note(&note.author, &note.text, &self.core.l) }),
                    )
                    .collect();
                return Some(json!({
                    "state": "ready",
                    "title": card.title,
                    "body": card.body,
                    "notes": notes,
                }));
            }
            MemoDeed::Check { on, .. } if card.section.checkable() && open => {
                channel_memo::set_checked_by_user(&self.core.memo, id, *on)
            }
            MemoDeed::Remove { on, .. } => {
                channel_memo::set_removed_by_user(&self.core.memo, id, *on)
            }
            MemoDeed::Edit { title, body, .. } if card.section != Section::Progress && open => {
                channel_memo::edit_by_user(&self.core.memo, id, title, body)
            }
            _ => return None,
        };
        Some(self.saved(result))
    }

    fn memo_for_phone(&self, index: usize, closed: bool) -> Value {
        let lists: Vec<Value> = self
            .core
            .memo
            .lists(&self.core.agents[index].key, closed)
            .unwrap_or_default()
            .iter()
            .map(|list| {
                let kind = match list.kind {
                    memo::Kind::Todo => {
                        let (done, total) = list.progress();
                        format!("{done}/{total}")
                    }
                    memo::Kind::Decisions => self.core.l.t("memo_kind_decisions"),
                    memo::Kind::State => self.core.l.t("memo_kind_state"),
                };
                let cards: Vec<Value> = list
                    .cards
                    .iter()
                    .map(|card| {
                        json!({
                            "id": card.id,
                            "number": card.number,
                            "title": card.title,
                            "checked": card.checked,
                            "closed": card.closed.is_some(),
                        })
                    })
                    .collect();
                json!({
                    "id": list.id,
                    "name": list.name,
                    // 名前が種類そのものなら、同じ字を 2 つ並べない。
                    "kind": (kind != list.name).then_some(kind),
                    "todo": list.kind == memo::Kind::Todo,
                    "removable": list.kind != memo::Kind::Decisions,
                    "note": list.description,
                    "closed": list.deleted,
                    "cards": cards,
                })
            })
            .collect();
        json!({ "state": "ready", "lists": lists })
    }

    fn do_memo_deed(&mut self, index: usize, deed: &MemoDeed) -> Option<Value> {
        let lists = self
            .core
            .memo
            .lists(&self.core.agents[index].key, true)
            .ok()?;
        if let MemoDeed::RemoveList { list, on } = deed {
            lists
                .iter()
                .find(|other| other.id == *list && other.kind != memo::Kind::Decisions)?;
            let result = self.core.memo.set_list_deleted(*list, *on);
            return Some(self.saved(result));
        }
        let id = deed.card()?;
        let card = lists
            .iter()
            .flat_map(|list| &list.cards)
            .find(|card| card.id == id)?;
        match deed {
            MemoDeed::Card { .. } => {
                let notes: Vec<Value> = self
                    .core.memo
                    .notes(id)
                    .unwrap_or_default()
                    .iter()
                    .map(|note| {
                        let who = if note.author == channel_memo::USER {
                            "memo_by_user"
                        } else {
                            "memo_by_agent"
                        };
                        json!({ "who": self.core.l.t(who), "text": crate::memo::shown_note(&note.author, &note.text, &self.core.l) })
                    })
                    .collect();
                Some(json!({
                    "state": "ready",
                    "title": card.title,
                    "body": card.body,
                    "notes": notes,
                }))
            }
            MemoDeed::Remove { on, .. } => {
                let result = self.core.memo.set_card_removed(id, *on);
                Some(self.saved(result))
            }
            _ => None,
        }
    }

    fn context_for_phone(&self, index: usize, by_size: bool) -> Value {
        use crate::context_view::Kind;
        let mut items = crate::context_view::items(&self.core.agents[index].history);
        if by_size {
            items.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(a.order.cmp(&b.order)));
        }
        let (tokens, window) = self.core.context_usage_of(index);
        let count = items.len();
        let largest = items.iter().map(|item| item.tokens).max().unwrap_or(1);
        let rows: Vec<Value> = items
            .iter()
            .take(CONTEXT_ROWS)
            .map(|item| {
                json!({
                    "kind": match item.kind {
                        Kind::Request => "request",
                        Kind::Reply => "reply",
                        Kind::Call => "call",
                        Kind::Result => "result",
                    },
                    "label": item.label,
                    "size": short_tokens(item.tokens),
                    // いちばん大きい行に対する割合（棒の長さ）。
                    "share": item.tokens * 100 / largest.max(1),
                })
            })
            .collect();
        json!({
            "state": "ready",
            "total": self.core.l.t("context_total")
                .replace("{tokens}", &short_tokens(tokens))
                .replace("{window}", &short_tokens(window))
                .replace("{count}", &count.to_string()),
            "percent": (tokens * 100).checked_div(window).unwrap_or(0),
            "items": rows,
            "more": count.saturating_sub(CONTEXT_ROWS),
        })
    }
}
