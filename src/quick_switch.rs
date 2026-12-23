//! 名前を打って移る窓（⌘K）。左の列から行ける所（受信箱・スレッドの一覧・チャンネル・
//! チャンネルのエージェント・「エージェント」のテンプレ）と、名前の付いたスレッドを並べ、⌘P と同じあいまい一致（`search::fuzzy_score`）で
//! 絞り、選んだ所を出します。
//!
//! 窓の形は ⌘P（`search_view::QuickOpen`）と同じ（見出しの無いダイアログの頭に検索欄、下に補完の行）。行き先は
//! 画面が作って渡し（`Entry`）、ここは絞り込みと選ぶ操作だけを持ちます。

use crate::icons::Icon;
use crate::overlay::SuggestionLead;
use crate::widgets::TextField;
use eframe::egui::{self, Rect, Ui};

/// 行き先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Inbox,
    /// スレッドの一覧。
    Threads,
    /// チャンネルの ID。
    Channel(String),
    /// 名前の付いたスレッド（そのスレッドを開く）。
    Thread {
        /// チャンネルの ID。
        channel: String,
        /// スレッドの根の投稿の ID。
        root: String,
    },
    /// チャンネルのエージェントの保存用 ID（その会話を出す）。
    Agent(String),
    /// 左の列の「エージェント」のテンプレの ID（左の列と同じく、そのプロフィールを開く）。
    Template(String),
}

/// 窓の 1 行。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub target: Target,
    /// 絞り込みに使う名前（`#general`・`@coder`・「受信箱」）。
    pub name: String,
    /// 右に添える補足（エージェントならチャンネルの名前、未読があればその数など）。
    pub detail: String,
    /// 属するチャンネルの名前（エージェントとスレッド）。名前のあとに、これでも絞れる（同じ名前の物を見分ける）。
    pub channel: Option<String>,
}

/// 窓に一度に出す行の数。
const ROWS: f32 = 11.0;
/// 絞り込みで残す行の上限。
const MAX_RESULTS: usize = 50;
/// 名前では当たらず、チャンネルの名前まで含めて当たったものを、名前で当たったものより後ろにする差。
const CHANNEL_MATCH_PENALTY: usize = 1_000;

/// 行の当たり具合（小さいほど良い）。名前で当たればその点、当たらなければ「名前 チャンネル」で見た点を後ろに回す。
fn score(entry: &Entry, query: &str) -> Option<usize> {
    crate::search::fuzzy_score(&entry.name, query).or_else(|| {
        let channel = entry.channel.as_deref()?;
        crate::search::fuzzy_score(&format!("{} {channel}", entry.name), query)
            .map(|score| score + CHANNEL_MATCH_PENALTY)
    })
}

/// `query` で絞ります。空なら渡した並びのまま、打っていれば一致の良い順（同じなら名前の短い順）。
pub(crate) fn filter<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let query = query.trim();
    if query.is_empty() {
        return entries.iter().take(MAX_RESULTS).collect();
    }
    let mut scored: Vec<(usize, &Entry)> = entries
        .iter()
        .filter_map(|entry| score(entry, query).map(|score| (score, entry)))
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.name.len().cmp(&b.1.name.len())));
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, entry)| entry)
        .collect()
}

/// 窓の文言。
pub(crate) struct Texts {
    pub placeholder: String,
    pub empty: String,
    pub clear: String,
}

/// ⌘K の窓の中身（開いているか・打った字・選んでいる行）。
#[derive(Default)]
pub(crate) struct QuickSwitch {
    pub(crate) open: bool,
    query: String,
    selected: usize,
}

impl QuickSwitch {
    /// 開きます（打った字は空から）。
    pub(crate) fn show_window(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
    }

    /// 打った字を入れます（画面の写真用）。
    #[cfg(test)]
    pub(crate) fn set_query_for_test(&mut self, query: &str) {
        self.query = query.to_owned();
    }

    /// 窓を描き、選んだ行き先を返します。`avatar` はエージェントの顔を描く関数。
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        entries: &[Entry],
        texts: &Texts,
        avatar: &dyn Fn(&Ui, Rect, &Target),
    ) -> Option<Target> {
        if !self.open {
            return None;
        }
        let results = filter(entries, &self.query);
        let mut chosen = None;
        let response = crate::dialog::Dialog::headless(
            "quick_switch",
            crate::dialog::DialogSize::Large,
        )
        .show(ctx, |parts| {
            parts.body(|ui| {
                let edit = TextField::search(&mut self.query, &texts.clear)
                    .hint(texts.placeholder.clone())
                    .width(ui.available_width())
                    .show(ui);
                edit.request_focus();
                if edit.changed() {
                    self.selected = 0;
                }
                let (down, up, enter) = ui.input(|input| {
                    (
                        input.key_pressed(egui::Key::ArrowDown),
                        input.key_pressed(egui::Key::ArrowUp),
                        input.key_pressed(egui::Key::Enter),
                    )
                });
                if down {
                    self.selected = (self.selected + 1).min(results.len().saturating_sub(1));
                }
                if up {
                    self.selected = self.selected.saturating_sub(1);
                }
                if enter && let Some(entry) = results.get(self.selected) {
                    chosen = Some(entry.target.clone());
                }
                if results.is_empty() {
                    crate::widgets::form_help(ui, &texts.empty);
                }
                egui::ScrollArea::vertical()
                    .id_salt("quick_switch_list")
                    .max_height(crate::tokens::ROW_MD * ROWS)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (index, entry) in results.iter().enumerate() {
                            let paint = |ui: &Ui, rect: Rect| avatar(ui, rect, &entry.target);
                            let lead = match &entry.target {
                                Target::Inbox => SuggestionLead::Icon(Icon::At),
                                Target::Channel(_) => SuggestionLead::Icon(Icon::Hash),
                                Target::Threads | Target::Thread { .. } => {
                                    SuggestionLead::Icon(Icon::Thread)
                                }
                                Target::Agent(_) | Target::Template(_) => {
                                    SuggestionLead::Avatar(&paint)
                                }
                            };
                            let response = crate::overlay::suggestion_row(
                                ui,
                                lead,
                                &entry.name,
                                &entry.detail,
                                index == self.selected,
                            );
                            if response.hovered() && ui.input(|input| input.pointer.is_moving()) {
                                self.selected = index;
                            }
                            if index == self.selected && (down || up) {
                                response.scroll_to_me(None);
                            }
                            if response.clicked() {
                                chosen = Some(entry.target.clone());
                            }
                        }
                    });
            });
        });
        if response.close || chosen.is_some() {
            self.open = false;
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(target: Target, name: &str) -> Entry {
        Entry {
            target,
            name: name.to_owned(),
            detail: String::new(),
            channel: None,
        }
    }

    #[test]
    fn 同じ名前のエージェントは_チャンネルの名前まで打てば見分けられる() {
        let agent = |key: &str, channel: &str| Entry {
            channel: Some(channel.to_owned()),
            ..entry(Target::Agent(key.to_owned()), "@coder")
        };
        let entries = vec![agent("s-1", "invoice"), agent("s-2", "docs")];
        let found: Vec<&Target> = filter(&entries, "coder docs")
            .iter()
            .map(|entry| &entry.target)
            .collect();
        assert_eq!(found, [&Target::Agent("s-2".to_owned())]);
        // 名前だけなら両方
        assert_eq!(filter(&entries, "coder").len(), 2);
        // 名前で当たるものは、チャンネルの名前で当たるものより前
        let mut mixed = entries.clone();
        mixed.push(entry(Target::Template("t-1".to_owned()), "@docs"));
        assert_eq!(
            filter(&mixed, "docs")[0].target,
            Target::Template("t-1".to_owned())
        );
    }

    #[test]
    fn 空なら並びのまま_打てばあいまい一致の良い順に絞る() {
        let entries = vec![
            entry(Target::Inbox, "受信箱"),
            entry(Target::Channel("c-1".to_owned()), "#general"),
            entry(Target::Channel("c-2".to_owned()), "#design"),
            entry(Target::Agent("s-1".to_owned()), "@designer"),
            entry(Target::Agent("s-2".to_owned()), "@coder"),
        ];
        let names = |found: Vec<&Entry>| -> Vec<String> {
            found.iter().map(|entry| entry.name.clone()).collect()
        };
        assert_eq!(names(filter(&entries, "  ")).len(), 5);
        // 一致するものだけを、名前の短い順（同じ点なら）に
        assert_eq!(names(filter(&entries, "des")), ["#design", "@designer"]);
        assert_eq!(names(filter(&entries, "cod")), ["@coder"]);
        assert!(filter(&entries, "zzz").is_empty());
    }
}
