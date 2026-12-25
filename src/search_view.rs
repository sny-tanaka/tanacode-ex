//! 右ペインの「検索」のタブ（⌘⇧F）と、ファイル名で探して開く窓（⌘P）。

use crate::{
    icons::{Icon, ToggleSize, toggle_button},
    list::{CountTone, Lead, ListRow, Mark, RowKind, TREE_INDENT},
    prose::ProseUi,
    search::{self, Found, Options},
    theme,
    tokens::TextRole,
    widgets::TextField,
};
use eframe::egui::{
    self, Frame, RichText, Ui,
    text::{LayoutJob, TextFormat},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// 打つのが止まってから探し始めるまでの秒（ファイルの検索と投稿の検索で同じ値を使う）。
pub(crate) const DEBOUNCE: f64 = 0.25;

/// 画面の文言。
pub(crate) struct Texts {
    pub placeholder: String,
    pub case_sensitive: String,
    pub regex: String,
    /// トグルのツールチップの後ろに付ける、いまの入・切。
    pub now_on: String,
    pub now_off: String,
    pub searching: String,
    /// `{files}` と `{matches}` を入れる。
    pub summary: String,
    pub summary_truncated: String,
    pub invalid_regex: String,
    pub quick_open_placeholder: String,
    pub quick_open_empty: String,
    /// 検索の欄の × のツールチップ。
    pub clear: String,
    /// 空の状態: 作業フォルダが無い・見つからない・探せなかった。
    pub no_workspace: String,
    pub no_results: String,
    pub failed: String,
}

/// 探した結果の受け口。裏の糸が書き、画面が読みます。
type Slot = Arc<Mutex<Option<(u64, Found)>>>;

#[derive(Default)]
pub(crate) struct SearchView {
    query: String,
    options: Options,
    /// 最後に打った時刻と、まだ探していないこと。
    changed_at: Option<f64>,
    generation: u64,
    searching: bool,
    found: Option<Found>,
    root: Option<PathBuf>,
    slot: Slot,
    /// 検索の欄に字を入れる位置を移す（⌘⇧F で開いたとき）。
    pub(crate) focus: bool,
}

impl SearchView {
    /// 検索の語を入れて、次に描くときに探します（画面の写真を撮るテスト）。
    #[cfg(test)]
    pub(crate) fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.changed_at = Some(0.0);
    }

    /// ワークスペースが変わったら、結果を消します。
    fn set_root(&mut self, root: Option<&Path>) {
        if self.root.as_deref() != root {
            self.root = root.map(Path::to_path_buf);
            self.found = None;
            if !self.query.is_empty() {
                self.changed_at = Some(0.0);
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context, texts: &Texts) {
        self.generation += 1;
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.query.is_empty() {
            self.found = None;
            self.searching = false;
            return;
        }
        self.searching = true;
        let generation = self.generation;
        let query = self.query.clone();
        let options = self.options;
        let invalid = texts.invalid_regex.clone();
        let slot = self.slot.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let found = search::search(&root, &query, options, &invalid);
            *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some((generation, found));
            ctx.request_repaint();
        });
    }

    /// 検索のタブ。押した結果のファイルと行を返します。
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        root: Option<&Path>,
        texts: &Texts,
    ) -> Option<(String, usize)> {
        self.set_root(root);
        if self.root.is_none() {
            crate::status_ui::EmptyState::new(Icon::Folder, &texts.no_workspace).show(ui);
            return None;
        }
        let now = ui.input(|input| input.time);
        if let Some((generation, found)) = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            && generation == self.generation
        {
            self.found = Some(found);
            self.searching = false;
        }
        let mut opened = None;
        Frame::new()
            .inner_margin(crate::tokens::pad(
                crate::tokens::SP_12,
                crate::tokens::SP_8,
            ))
            .show(ui, |ui| {
                // 検索の欄の中の右端に、大文字と小文字の区別・正規表現のトグルを置く。
                let mut toggled = false;
                let options = &mut self.options;
                let edit = TextField::search(&mut self.query, &texts.clear)
                    .hint(texts.placeholder.clone())
                    .show_with(ui, |ui| {
                        // 右から左に並ぶので、右端の正規表現から足す。
                        for (on, icon, name) in [
                            (&mut options.regex, Icon::Regex, &texts.regex),
                            (
                                &mut options.case_sensitive,
                                Icon::Case,
                                &texts.case_sensitive,
                            ),
                        ] {
                            let state = if *on { &texts.now_on } else { &texts.now_off };
                            let tip = format!("{name}{state}");
                            toggled |=
                                toggle_button(ui, icon, ToggleSize::Field, on, &tip).changed();
                        }
                    });
                if std::mem::take(&mut self.focus) {
                    edit.request_focus();
                }
                if edit.changed() || toggled {
                    self.changed_at = Some(now);
                }
                if let Some(at) = self.changed_at {
                    if now - at >= DEBOUNCE {
                        self.changed_at = None;
                        self.start(ui.ctx(), texts);
                    } else {
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_secs_f64(DEBOUNCE));
                    }
                }
                let summary = if self.searching {
                    texts.searching.clone()
                } else if let Some(found) = &self.found {
                    // 探せなかったときは、下の空の状態（エラー）に生のメッセージを出す。
                    found
                        .error
                        .as_ref()
                        .map(|_| String::new())
                        .unwrap_or_else(|| {
                            let template = if found.truncated {
                                &texts.summary_truncated
                            } else {
                                &texts.summary
                            };
                            template
                                .replace("{files}", &found.files.len().to_string())
                                .replace("{matches}", &found.count().to_string())
                        })
                } else {
                    String::new()
                };
                ui.add_space(crate::tokens::SP_8);
                ui.prose(
                    RichText::new(summary)
                        .size(crate::tokens::TextRole::Caption.size())
                        .color(theme::TEXT_SECONDARY),
                );
            });
        let Some(found) = &self.found else {
            return None;
        };
        if let Some(error) = &found.error {
            crate::status_ui::EmptyState::error(Icon::Search, &texts.failed, error).show(ui);
            return None;
        }
        if found.files.is_empty() && !self.searching {
            crate::status_ui::EmptyState::new(Icon::Search, &texts.no_results)
                .place(crate::status_ui::EmptyPlace::Section)
                .show(ui);
            return None;
        }
        egui::ScrollArea::vertical()
            .id_salt("search_results")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (path, matches) in &found.files {
                    let (dir, name) = match path.rsplit_once('/') {
                        Some((dir, name)) => (dir, name),
                        None => ("", path.as_str()),
                    };
                    // ファイルの行: アイコン・名前・フォルダ（12 `TEXT_SECONDARY`）・右に見つけた数。
                    // 長い名前とフォルダは「…」で切り、パネルを広げない。
                    ListRow::new(RowKind::Single, name)
                        .id(egui::Id::unique(("search_file_row", path)))
                        .lead(Lead::Icon(Icon::File))
                        .detail(dir)
                        .mark(Mark::Count(matches.len(), CountTone::Outline))
                        .hover_only()
                        .show(ui);
                    for hit in matches {
                        if match_row(ui, path, hit) {
                            opened = Some((path.clone(), hit.line));
                        }
                    }
                }
            });
        opened
    }
}

/// 見つけた 1 行（ツリーの 1 段下に字下げ）。長い行は「…」で切ります。押されたら true。
fn match_row(ui: &mut Ui, path: &str, hit: &search::Match) -> bool {
    let font = TextRole::Mono.font();
    let mut job = LayoutJob::default();
    let plain = TextFormat {
        font_id: font.clone(),
        color: theme::TEXT_PRIMARY,
        ..Default::default()
    };
    job.append(
        &format!("{:>5}  ", hit.line),
        0.0,
        TextFormat {
            color: theme::TEXT_TERTIARY,
            ..plain.clone()
        },
    );
    let end = hit.start + hit.len;
    job.append(hit.text[..hit.start].trim_start(), 0.0, plain.clone());
    job.append(
        &hit.text[hit.start..end],
        0.0,
        TextFormat {
            background: theme::BG_SELECTED_IDE,
            color: theme::TEXT_HEADING,
            ..plain.clone()
        },
    );
    job.append(&hit.text[end..], 0.0, plain);
    // 読み上げの名前は「パス:行 その行の文」。
    let title = format!("{path}:{} {}", hit.line, hit.text.trim());
    ListRow::new(RowKind::Single, &title)
        .id(egui::Id::unique(("search_match_row", path, hit.line)))
        .title_job(job)
        .indent(TREE_INDENT)
        .show(ui)
        .clicked()
}

/// ⌘P の窓の中身。
#[derive(Default)]
pub(crate) struct QuickOpen {
    pub(crate) open: bool,
    query: String,
    selected: usize,
    files: Vec<String>,
    root: Option<PathBuf>,
}

/// ⌘P の一覧で一度に見せる行の数。
const QUICK_OPEN_ROWS: f32 = 11.0;

impl QuickOpen {
    /// 開きます。ファイルの一覧はそのときに読み直します。
    pub(crate) fn show_for(&mut self, root: &Path) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.files = search::list_files(root);
        self.root = Some(root.to_path_buf());
    }

    /// ファイルを並べているフォルダ。
    #[cfg(test)]
    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// 選んだファイルの絶対パスを返します。
    pub(crate) fn show(&mut self, ctx: &egui::Context, texts: &Texts) -> Option<PathBuf> {
        if !self.open {
            return None;
        }
        let results = search::quick_open(&self.files, &self.query);
        let mut chosen = None;
        let response = crate::dialog::Dialog::headless(
            "quick_open",
            crate::dialog::DialogSize::Large,
        )
        .show(ctx, |parts| {
            parts.body(|ui| {
                let edit = TextField::search(&mut self.query, &texts.clear)
                    .hint(texts.quick_open_placeholder.clone())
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
                if enter && let Some(path) = results.get(self.selected) {
                    chosen = Some(path.clone());
                }
                if results.is_empty() {
                    crate::widgets::form_help(ui, &texts.quick_open_empty);
                }
                egui::ScrollArea::vertical()
                    .id_salt("quick_open_list")
                    .max_height(crate::tokens::ROW_MD * QUICK_OPEN_ROWS)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (index, path) in results.iter().enumerate() {
                            let (dir, name) = match path.rsplit_once('/') {
                                Some((dir, name)) => (dir, name),
                                None => ("", path.as_str()),
                            };
                            let response = crate::overlay::suggestion_row(
                                ui,
                                crate::overlay::SuggestionLead::Icon(crate::icons::Icon::File),
                                name,
                                dir,
                                index == self.selected,
                            );
                            if response.hovered() && ui.input(|input| input.pointer.is_moving()) {
                                self.selected = index;
                            }
                            if index == self.selected && (down || up) {
                                response.scroll_to_me(None);
                            }
                            if response.clicked() {
                                chosen = Some(path.clone());
                            }
                        }
                    });
            });
        });
        if response.close {
            self.open = false;
        }
        let chosen = chosen?;
        self.open = false;
        self.root.as_ref().map(|root| root.join(chosen))
    }
}
