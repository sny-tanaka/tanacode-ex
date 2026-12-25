//! 右ペインの「ソース管理」のタブ（tanacode の renderer/scm/ScmPanel.tsx の移植）。
//!
//! ブランチと同期（フェッチ・プル・プッシュ）、コミットの欄（直前のコミットの修正つき）、
//! ステージ済みの変更と変更の一覧（ステージ・取り消し・破棄）、選んだファイルの差分を出します。
//! git は裏の糸で動かし、画面を止めません。

use crate::status_ui::{EmptyPlace, EmptyState};
use crate::{
    dialog::{Confirm, ConfirmChoice},
    diff::{self, Patch},
    git::{self, BranchBase, BranchFile, Branches, ChangeKind, Checkout, RepoInfo, StatusEntry},
    icons::{ButtonStyle, ButtonTone, DialogButton, Icon, icon_button, text_button},
    list::{Lead, ListRow, RowKind, RowResponse},
    overlay::{MenuRow, Tip},
    prose::ProseUi,
    scm_tree::{self, Line, ScmLayout},
    theme,
    widgets::TextField,
};
use eframe::egui::{self, Frame, RichText, Ui};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// 画面を出している間に、描き直したとき状態を読み直す、いちばん短い間隔（秒。描き直しを頼む間隔ではない）。
const REFRESH: f64 = 3.0;

/// 読んだ状態。git の管理下でなければ `entries` が `None`。
#[derive(Clone, Default)]
struct Snapshot {
    info: RepoInfo,
    entries: Option<Vec<StatusEntry>>,
    branches: Branches,
    /// 作業中のブランチの基点と、そこからの変更。
    base: Option<BranchBase>,
    branch_files: Vec<BranchFile>,
}

/// 裏の糸から返るもの。
enum Done {
    Snapshot(PathBuf, Snapshot),
    Diff(PathBuf, Selected, Patch),
    /// 操作の終わり。失敗なら、その文。
    Op(Option<String>),
    LastMessage(String),
}

type Slot = Arc<Mutex<Vec<Done>>>;

/// 差分のどちら側を見るか。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Side {
    /// HEAD とステージ済み。
    Staged,
    /// ステージ済みと作業ツリー。
    Changed,
    /// ブランチの基点（コミットの ID）と作業ツリー。
    Branch(String),
}

/// 選んでいるファイル。
type Selected = (String, Side);

#[derive(Default)]
pub(crate) struct ScmView {
    root: Option<PathBuf>,
    snapshot: Option<Snapshot>,
    loading: bool,
    loaded_at: f64,
    busy: bool,
    error: Option<String>,
    message: String,
    amend: bool,
    selected: Option<Selected>,
    patch: Option<Patch>,
    /// 破棄の確かめを待っているもの。
    confirm_discard: Option<Discard>,
    new_branch: String,
    /// ツリーで畳んだフォルダ（一覧ごとのフォルダのパス）。画面を出している間だけ覚えます。
    collapsed: HashSet<(Group, String)>,
    slot: Slot,
    /// ファイルを増やす・消すことのある操作が終わったか（`take_files_changed`。操作の途中でタブやフォルダを替えても
    /// 伝わるよう、裏の糸が直に立てる）。
    files_changed: Arc<AtomicBool>,
}

/// 変更の一覧の種類（ツリーで畳んだフォルダを、一覧ごとに覚えるため）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Staged,
    Changed,
    Branch,
}

/// 破棄の確かめを待っているもの（確かめの文を選ぶ）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Discard {
    /// 変更の一覧のすべて。
    All,
    /// 1 つのファイル。
    File(String),
    /// ツリーのフォルダの中のすべて（フォルダのパスと、中のファイル）。
    Folder(String, Vec<String>),
}

/// 画面の操作。裏の糸で動かします。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    Stage(Vec<String>),
    Unstage(Vec<String>),
    Discard(Vec<String>),
    Commit(String, bool),
    Push,
    Pull,
    Fetch,
    Checkout(String, Checkout),
    LatestDefault,
}

impl Op {
    /// 作業ツリーのファイルを増やす・消すことがあるか（スマホの `remote_git::Action::touches_files` と同じ）。
    fn touches_files(&self) -> bool {
        match self {
            Self::Discard(_) | Self::Pull | Self::Checkout(..) | Self::LatestDefault => true,
            Self::Stage(_) | Self::Unstage(_) | Self::Commit(..) | Self::Push | Self::Fetch => {
                false
            }
        }
    }
}

impl ScmView {
    /// 前に聞いてから、ファイルを増やす・消すことのある操作（破棄・pull・ブランチの切り替え）が終わったか。
    pub(crate) fn take_files_changed(&self) -> bool {
        self.files_changed.swap(false, Ordering::Relaxed)
    }

    fn spawn(&self, ctx: &egui::Context, work: impl FnOnce() -> Done + Send + 'static) {
        let slot = self.slot.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let done = work();
            slot.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(done);
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self, ctx: &egui::Context, now: f64) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.loading = true;
        self.loaded_at = now;
        self.spawn(ctx, move || {
            let info = git::repo_info(&root);
            let base = git::branch_base(&root, &info);
            let branch_files = base
                .as_ref()
                .map(|base| git::branch_files(&root, &base.merge_base))
                .unwrap_or_default();
            let snapshot = Snapshot {
                entries: git::status(&root),
                branches: git::branches(&root),
                info,
                base,
                branch_files,
            };
            Done::Snapshot(root, snapshot)
        });
    }

    fn load_diff(&mut self, ctx: &egui::Context) {
        let (Some(root), Some(selected)) = (self.root.clone(), self.selected.clone()) else {
            self.patch = None;
            return;
        };
        self.spawn(ctx, move || {
            let (before, after) = match &selected.1 {
                Side::Staged => git::diff_sides(&root, &selected.0, true),
                Side::Changed => git::diff_sides(&root, &selected.0, false),
                Side::Branch(base) => git::branch_diff_sides(&root, base, &selected.0),
            };
            Done::Diff(root, selected, diff::unified(&before, &after))
        });
    }

    fn run(&mut self, ctx: &egui::Context, op: Op, tr: &dyn Fn(&str) -> String) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.busy = true;
        self.error = None;
        let (required, bad, no_default, diverged) = (
            tr("scm_message_required"),
            tr("scm_bad_branch"),
            tr("scm_no_default_branch"),
            tr("scm_diverged"),
        );
        let (touches, files_changed) = (op.touches_files(), self.files_changed.clone());
        self.spawn(ctx, move || {
            let result = match op {
                Op::Stage(paths) => git::stage(&root, &paths),
                Op::Unstage(paths) => git::unstage(&root, &paths),
                Op::Discard(paths) => git::discard(&root, &paths),
                Op::Commit(message, amend) => git::commit(&root, &message, amend, &required),
                Op::Push => git::push(&root),
                Op::Pull => git::pull(&root),
                Op::Fetch => git::fetch(&root),
                Op::Checkout(branch, mode) => git::checkout(&root, &branch, mode, &bad),
                Op::LatestDefault => git::switch_to_latest_default(&root, &no_default, &diverged),
            };
            // 失敗しても、途中まで変えていることがある。
            if touches {
                files_changed.store(true, Ordering::Relaxed);
            }
            Done::Op(result.err())
        });
    }

    /// 画面を出さずに、1 つのファイルの変更を破棄し始めます（テスト用）。
    #[cfg(test)]
    pub(crate) fn discard_for_test(&mut self, ctx: &egui::Context, root: &Path, path: &str) {
        self.set_root(Some(root));
        self.run(ctx, Op::Discard(vec![path.to_owned()]), &|key| {
            key.to_owned()
        });
    }

    fn receive(&mut self, ctx: &egui::Context, now: f64) {
        let done: Vec<Done> = std::mem::take(
            &mut *self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for item in done {
            match item {
                Done::Snapshot(root, snapshot) if Some(&root) == self.root.as_ref() => {
                    self.loading = false;
                    // 選んでいたファイルが一覧から消えたら、選びをやめる。
                    if let Some((path, side)) = &self.selected {
                        let still = match side {
                            Side::Branch(base) => {
                                snapshot
                                    .base
                                    .as_ref()
                                    .is_some_and(|known| &known.merge_base == base)
                                    && snapshot.branch_files.iter().any(|file| &file.path == path)
                            }
                            side => snapshot.entries.iter().flatten().any(|entry| {
                                &entry.path == path
                                    && if *side == Side::Staged {
                                        entry.staged()
                                    } else {
                                        entry.changed()
                                    }
                            }),
                        };
                        if !still {
                            self.selected = None;
                            self.patch = None;
                        }
                    }
                    self.snapshot = Some(snapshot);
                    self.load_diff(ctx);
                }
                Done::Diff(root, selected, patch)
                    if Some(&root) == self.root.as_ref()
                        && self.selected.as_ref() == Some(&selected) =>
                {
                    self.patch = Some(patch);
                }
                Done::Op(error) => {
                    self.busy = false;
                    self.error = error;
                    self.refresh(ctx, now);
                }
                Done::LastMessage(message) if self.message.trim().is_empty() => {
                    self.message = message;
                }
                _ => {}
            }
        }
    }

    fn set_root(&mut self, root: Option<&Path>) {
        if self.root.as_deref() != root {
            *self = Self {
                root: root.map(Path::to_path_buf),
                slot: self.slot.clone(),
                files_changed: self.files_changed.clone(),
                ..Self::default()
            };
        }
    }

    /// ソース管理のタブ。`tr` は文言、`patch_view` は差分の出し方、`layout` は変更の見せ方（一覧かツリー）です。
    /// 差分の行を押したときなど、エディタで開くファイルを返します。
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        root: Option<&Path>,
        tr: &dyn Fn(&str) -> String,
        patch_view: &dyn Fn(&mut Ui, &Patch),
        layout: ScmLayout,
    ) -> Option<String> {
        let ctx = ui.ctx().clone();
        let now = ui.input(|input| input.time);
        self.set_root(root);
        self.receive(&ctx, now);
        if self.root.is_none() {
            EmptyState::new(Icon::Folder, &tr("scm_no_workspace")).show(ui);
            return None;
        }
        if !self.loading
            && !self.busy
            && (self.snapshot.is_none() || now - self.loaded_at > REFRESH)
        {
            self.refresh(&ctx, now);
        }
        // 見回りの描き直しは頼まない。描き直したとき（エージェントの出来事・ターミナルの出力・窓に戻った・操作した）に
        // 間が過ぎていれば読み直し、何も起きないときは画面の見直し（`SYNC_TICK`）で読み直す（`git_marks` と同じ）。
        let Some(snapshot) = self.snapshot.clone() else {
            crate::status_ui::loading(ui, &tr("scm_loading"));
            return None;
        };
        let Some(entries) = snapshot.entries.clone() else {
            EmptyState::new(Icon::Branch, &tr("scm_not_repo")).show(ui);
            return None;
        };
        let mut open = None;
        egui::ScrollArea::vertical()
            .id_salt("scm_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(crate::tokens::pad(
                        crate::tokens::SP_12,
                        crate::tokens::SP_12,
                    ))
                    .show(ui, |ui| {
                        self.branch_bar(ui, &ctx, &snapshot, tr);
                        ui.add_space(crate::tokens::SP_8);
                        self.commit_box(ui, &ctx, &snapshot, &entries, tr);
                        if let Some(error) = &self.error {
                            ui.add_space(crate::tokens::SP_8);
                            ui.prose(RichText::new(error).small().color(theme::DANGER));
                        }
                        ui.add_space(crate::tokens::SP_12);
                        let staged: Vec<&StatusEntry> =
                            entries.iter().filter(|entry| entry.staged()).collect();
                        let changed: Vec<&StatusEntry> =
                            entries.iter().filter(|entry| entry.changed()).collect();
                        if staged.is_empty() && changed.is_empty() {
                            EmptyState::new(Icon::CheckCircle, &tr("scm_clean"))
                                .place(EmptyPlace::Section)
                                .show(ui);
                        }
                        if !staged.is_empty() {
                            open = open
                                .take()
                                .or(self.group(ui, &ctx, &staged, true, layout, tr));
                            ui.add_space(crate::tokens::SP_8);
                        }
                        if !changed.is_empty() {
                            open = open
                                .take()
                                .or(self.group(ui, &ctx, &changed, false, layout, tr));
                        }
                        if let Some(base) = &snapshot.base
                            && !snapshot.branch_files.is_empty()
                        {
                            ui.add_space(crate::tokens::SP_8);
                            open = open.take().or(self.branch_group(
                                ui,
                                &ctx,
                                base,
                                &snapshot.branch_files,
                                layout,
                                tr,
                            ));
                        }
                        if let (Some((path, _)), Some(patch)) = (&self.selected, &self.patch) {
                            ui.add_space(crate::tokens::SP_12);
                            ui.prose(RichText::new(path).monospace().small());
                            if patch.lines.is_empty() {
                                ui.prose(
                                    RichText::new(tr("scm_no_text_diff"))
                                        .small()
                                        .color(theme::TEXT_SECONDARY),
                                );
                            } else {
                                patch_view(ui, patch);
                            }
                        }
                    });
            });
        self.discard_dialog(ui, &ctx, tr);
        open
    }

    fn branch_bar(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        snapshot: &Snapshot,
        tr: &dyn Fn(&str) -> String,
    ) {
        let info = &snapshot.info;
        ui.horizontal(|ui| {
            let current = info.branch.clone().unwrap_or_else(|| tr("scm_detached"));
            let enabled = !self.busy;
            // 右（4 つのボタン・ぐるぐる・先と後の数）を先に右から置き、残りの幅にブランチ名を「…」で切って入れる。
            let row = egui::Rect::from_min_size(
                ui.available_rect_before_wrap().min,
                egui::vec2(ui.available_width(), crate::tokens::CTL_MD),
            );
            let mut right = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(row)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            right.spacing_mut().item_spacing = ui.spacing().item_spacing;
            self.branch_actions(&mut right, ctx, info, tr);
            let room =
                (row.width() - right.min_rect().width() - ui.spacing().item_spacing.x).max(0.0);
            let button = ui
                .add_enabled_ui(enabled, |ui| {
                    crate::icons::Button::new(Icon::Branch, &current, ButtonTone::Normal)
                        .max_width(room)
                        .show(ui)
                })
                .inner
                .tip(format!("{}\n{current}", tr("scm_switch_branch")));
            let mut pick = None;
            crate::overlay::popover(&button, crate::overlay::POPOVER_MIN_WIDTH, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    crate::overlay::menu_heading(ui, &tr("scm_local_branches"));
                    for branch in &snapshot.branches.local {
                        if MenuRow::new(Icon::Branch, branch)
                            .checked(Some(branch) == info.branch.as_ref())
                            .show(ui)
                            .clicked()
                        {
                            pick = Some((branch.clone(), Checkout::Local));
                        }
                    }
                    let local = &snapshot.branches.local;
                    let remote: Vec<&String> = snapshot
                        .branches
                        .remote
                        .iter()
                        .filter(|name| {
                            // 手元に同じ名前があるものは出さない。
                            name.split_once('/')
                                .is_none_or(|(_, short)| !local.iter().any(|l| l == short))
                        })
                        .collect();
                    if !remote.is_empty() {
                        crate::overlay::menu_separator(ui);
                        crate::overlay::menu_heading(ui, &tr("scm_remote_branches"));
                        for branch in remote {
                            if MenuRow::new(Icon::Globe, branch).show(ui).clicked() {
                                pick = Some((branch.clone(), Checkout::Remote));
                            }
                        }
                    }
                    crate::overlay::menu_separator(ui);
                });
                let width = ui.available_width();
                let edit = TextField::single(&mut self.new_branch)
                    .mono()
                    .hint(tr("scm_new_branch"))
                    .width(width)
                    .show(ui);
                let ready = !self.new_branch.trim().is_empty();
                let entered =
                    edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if (ui
                        .add_enabled_ui(ready, |ui| {
                            text_button(ui, Icon::Add, &tr("scm_create"), ButtonTone::Primary)
                        })
                        .inner
                        .clicked()
                        || entered)
                        && ready
                    {
                        pick = Some((self.new_branch.trim().to_owned(), Checkout::Create));
                        self.new_branch.clear();
                    }
                });
                if pick.is_some() {
                    ui.close();
                }
            });
            if let Some((branch, mode)) = pick {
                self.run(ctx, Op::Checkout(branch, mode), tr);
            }
        });
    }

    /// ブランチの帯の右: 送る・取り込む・取ってくる・既定のブランチの最新へ、ぐるぐる、先と後の数（右から左に置く）。
    fn branch_actions(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        info: &git::RepoInfo,
        tr: &dyn Fn(&str) -> String,
    ) {
        let enabled = !self.busy && !info.empty;
        if icon_button(ui, Icon::Push, ButtonStyle::Small, &tr("scm_push"), enabled).clicked() {
            self.run(ctx, Op::Push, tr);
        }
        if icon_button(
            ui,
            Icon::Pull,
            ButtonStyle::Small,
            &tr("scm_pull"),
            enabled && info.upstream.is_some(),
        )
        .clicked()
        {
            self.run(ctx, Op::Pull, tr);
        }
        if icon_button(
            ui,
            Icon::Fetch,
            ButtonStyle::Small,
            &tr("scm_fetch"),
            !self.busy,
        )
        .clicked()
        {
            self.run(ctx, Op::Fetch, tr);
        }
        if icon_button(
            ui,
            Icon::DefaultBranch,
            ButtonStyle::Small,
            &tr("scm_latest_default"),
            enabled,
        )
        .clicked()
        {
            self.run(ctx, Op::LatestDefault, tr);
        }
        if self.busy || self.loading {
            crate::status_ui::spinner(ui, crate::status_ui::SpinnerSize::Small);
        }
        if info.upstream.is_some() && (info.ahead > 0 || info.behind > 0) {
            ui.label(
                RichText::new(format!("↓{} ↑{}", info.behind, info.ahead))
                    .small()
                    .color(theme::TEXT_SECONDARY),
            );
        }
    }

    fn commit_box(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        snapshot: &Snapshot,
        entries: &[StatusEntry],
        tr: &dyn Fn(&str) -> String,
    ) {
        crate::widgets::TextField::multi(&mut self.message, 3)
            .id_salt("scm_message")
            .hint(tr("scm_message_placeholder"))
            .show(ui);
        ui.add_space(crate::tokens::SP_8);
        ui.horizontal(|ui| {
            let can_amend = !snapshot.info.empty;
            let before = self.amend;
            ui.add_enabled_ui(can_amend, |ui| {
                crate::widgets::check(ui, &mut self.amend, tr("scm_amend"));
            });
            if self.amend && !before && self.message.trim().is_empty() {
                // 直前のコミットの文を入れておく。
                if let Some(root) = self.root.clone() {
                    self.spawn(ctx, move || {
                        Done::LastMessage(git::last_commit_message(&root))
                    });
                }
            }
        });
        ui.add_space(crate::tokens::SP_4);
        // コミットは次の段の右に置く（既定の幅 280 では、チェックの字と並べると重なる）。
        ui.horizontal(|ui| {
            let has_staged = entries.iter().any(StatusEntry::staged);
            let enabled = !self.busy
                && (has_staged || self.amend)
                && (self.amend || !self.message.trim().is_empty());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled_ui(enabled, |ui| {
                        text_button(ui, Icon::Commit, &tr("scm_commit"), ButtonTone::Primary)
                    })
                    .inner
                    .clicked()
                {
                    let message = std::mem::take(&mut self.message);
                    let amend = std::mem::take(&mut self.amend);
                    self.run(ctx, Op::Commit(message, amend), tr);
                }
            });
        });
    }
    /// ステージ済みか変更の一覧。押したファイルの差分を出し、ダブルクリックでエディタに開きます。
    /// ツリーでは、フォルダの行を押すと畳み、フォルダの行の操作はフォルダの中のすべてに効きます。
    fn group(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        entries: &[&StatusEntry],
        staged: bool,
        layout: ScmLayout,
        tr: &dyn Fn(&str) -> String,
    ) -> Option<String> {
        let all: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();
        let mut open = None;
        let title = if staged {
            tr("scm_staged")
        } else {
            tr("scm_changes")
        };
        let (unstage_all, stage_all, discard_all) = (
            tr("scm_unstage_all"),
            tr("scm_stage_all"),
            tr("scm_discard_all"),
        );
        let header_actions: Vec<(Icon, &str)> = if staged {
            vec![(Icon::Minus, unstage_all.as_str())]
        } else {
            vec![
                (Icon::Undo, discard_all.as_str()),
                (Icon::Add, stage_all.as_str()),
            ]
        };
        let enabled = !self.busy;
        let picked = ui
            .add_enabled_ui(enabled, |ui| {
                crate::list::section_header(ui, None, &title, Some(entries.len()), &header_actions)
            })
            .inner;
        match (staged, picked) {
            (true, Some(_)) => self.run(ctx, Op::Unstage(all.clone()), tr),
            (false, Some(0)) => self.confirm_discard = Some(Discard::All),
            (false, Some(_)) => self.run(ctx, Op::Stage(all.clone()), tr),
            (_, None) => {}
        }
        let (unstage, stage, discard) = (tr("scm_unstage"), tr("scm_stage"), tr("scm_discard"));
        let row_actions: Vec<(Icon, &str)> = if staged {
            vec![(Icon::Minus, unstage.as_str())]
        } else {
            // 前と同じく「取り消し・ステージ」の並び（ステージを右端に）。
            vec![(Icon::Undo, discard.as_str()), (Icon::Add, stage.as_str())]
        };
        // フォルダの行の操作は、同じ並びで「フォルダの中のすべてを」と添える。
        let folder_labels: Vec<String> = row_actions
            .iter()
            .map(|(_, label)| tr("scm_in_folder").replace("{action}", label))
            .collect();
        let folder_actions: Vec<(Icon, &str)> = row_actions
            .iter()
            .zip(&folder_labels)
            .map(|((icon, _), label)| (*icon, label.as_str()))
            .collect();
        let group = if staged {
            Group::Staged
        } else {
            Group::Changed
        };
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        for line in scm_tree::lines(&paths, layout, &self.collapsed_in(group)) {
            let (item, depth) = match line {
                Line::Dir {
                    name,
                    path,
                    depth,
                    open: folder_open,
                    items,
                } => {
                    let row = folder_row(
                        ui,
                        group,
                        &name,
                        &path,
                        depth,
                        folder_open,
                        if enabled { &folder_actions } else { &[] },
                    );
                    match row.action {
                        Some(action) => {
                            match folder_action(staged, action, path, entries, &items) {
                                FolderAction::Run(op) => self.run(ctx, op, tr),
                                FolderAction::Confirm(discard) => {
                                    self.confirm_discard = Some(discard)
                                }
                            }
                        }
                        None if row.clicked() => self.toggle(group, path),
                        None => {}
                    }
                    continue;
                }
                Line::File { item, depth } => (item, depth),
            };
            let entry = entries[item];
            let code = entry.code(staged);
            let side = if staged { Side::Staged } else { Side::Changed };
            let selected = self.selected.as_ref() == Some(&(entry.path.clone(), side.clone()));
            let (dir, name) = split_path(&entry.path);
            // 右に変更の種類の記号。乗せると、記号を隠してステージ・取り消しを出す。
            // 一覧では名前の右にフォルダを添え、ツリーではフォルダの行の下に字下げして並べる。
            let row = ui.push_id((&entry.path, staged), |ui| {
                file_row(name, depth)
                    .detail(if depth.is_some() { "" } else { dir })
                    .strike(code == 'D')
                    .mark(crate::list::Mark::Text(code.to_string(), code_color(code)))
                    .selected(selected)
                    .actions(if enabled { &row_actions } else { &[] })
                    .flush()
                    .show(ui)
            });
            let row = row.inner;
            let one = entry.path.clone();
            match (staged, row.action) {
                (true, Some(_)) => self.run(ctx, Op::Unstage(vec![one]), tr),
                (false, Some(0)) => self.confirm_discard = Some(Discard::File(one)),
                (false, Some(_)) => self.run(ctx, Op::Stage(vec![one]), tr),
                (_, None) => {}
            }
            if row.response.double_clicked() && code != 'D' {
                open = Some(entry.path.clone());
            } else if row.clicked() {
                self.select((entry.path.clone(), side), ctx);
            }
        }
        open
    }

    /// その一覧のツリーで畳んでいるフォルダ。
    fn collapsed_in(&self, group: Group) -> HashSet<String> {
        self.collapsed
            .iter()
            .filter(|(of, _)| *of == group)
            .map(|(_, path)| path.clone())
            .collect()
    }

    /// ツリーのフォルダを開く・畳む。
    fn toggle(&mut self, group: Group, path: String) {
        let key = (group, path);
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
    }

    fn select(&mut self, selected: Selected, ctx: &egui::Context) {
        self.selected = Some(selected);
        self.patch = None;
        self.load_diff(ctx);
    }

    /// 作業中のブランチの、基点からの変更（コミット済み・未コミットをまとめて）。
    fn branch_group(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        base: &BranchBase,
        files: &[BranchFile],
        layout: ScmLayout,
        tr: &dyn Fn(&str) -> String,
    ) -> Option<String> {
        let title = if base.from_branch {
            tr("scm_branch_changes")
        } else {
            tr("scm_unpushed_changes")
        }
        .replace("{base}", &base.reference);
        let (added, removed) = files
            .iter()
            .fold((0, 0), |(a, r), file| (a + file.added, r + file.removed));
        crate::list::section_header(
            ui,
            None,
            &format!("{title}  +{added} −{removed}"),
            Some(files.len()),
            &[],
        );
        let mut open = None;
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        for line in scm_tree::lines(&paths, layout, &self.collapsed_in(Group::Branch)) {
            let (item, depth) = match line {
                Line::Dir {
                    name,
                    path,
                    depth,
                    open: folder_open,
                    ..
                } => {
                    let row = folder_row(ui, Group::Branch, &name, &path, depth, folder_open, &[]);
                    if row.clicked() {
                        self.toggle(Group::Branch, path);
                    }
                    continue;
                }
                Line::File { item, depth } => (item, depth),
            };
            let file = &files[item];
            let side = Side::Branch(base.merge_base.clone());
            let selected = self.selected.as_ref() == Some(&(file.path.clone(), side.clone()));
            let code = file.kind.code();
            let counts = if file.binary {
                tr("scm_binary")
            } else {
                format!("+{} −{}", file.added, file.removed)
            };
            // 一覧ではパスをそのまま、ツリーでは名前だけを出す。
            let title = match depth {
                Some(_) => split_path(&file.path).1,
                None => file.path.as_str(),
            };
            let row = ui.push_id((&file.path, "branch"), |ui| {
                file_row(title, depth)
                    .detail(&counts)
                    .strike(file.kind == ChangeKind::Deleted)
                    .mark(crate::list::Mark::Text(code.to_string(), code_color(code)))
                    .selected(selected)
                    .flush()
                    .show(ui)
            });
            let row = row.inner;
            if row.response.double_clicked() && file.kind != ChangeKind::Deleted {
                open = Some(file.path.clone());
            } else if row.clicked() {
                self.select((file.path.clone(), side), ctx);
            }
        }
        open
    }

    fn discard_dialog(&mut self, ui: &mut Ui, ctx: &egui::Context, tr: &dyn Fn(&str) -> String) {
        let Some(discard) = self.confirm_discard.clone() else {
            return;
        };
        let mut close = false;
        let text = match &discard {
            Discard::All => tr("scm_discard_all_confirm"),
            Discard::File(path) => tr("scm_discard_confirm").replace("{path}", path),
            Discard::Folder(folder, paths) => tr("scm_discard_folder_confirm")
                .replace("{path}", folder)
                .replace("{count}", &paths.len().to_string()),
        };
        let title = tr("scm_discard");
        let close_label = tr("close");
        let choice = Confirm {
            id_salt: "scm_discard",
            icon: Icon::Undo,
            title: &title,
            message: &text,
            detail: None,
            avatar: None,
            close_label: &close_label,
            confirm: DialogButton::new(Icon::Undo, &title, ButtonTone::Danger),
            other: None,
        }
        .show(ui.ctx());
        match choice {
            Some(ConfirmChoice::Confirm) => {
                let paths = match discard {
                    Discard::All => self
                        .snapshot
                        .iter()
                        .flat_map(|snapshot| snapshot.entries.iter().flatten())
                        .filter(|entry| entry.changed())
                        .map(|entry| entry.path.clone())
                        .collect(),
                    Discard::File(path) => vec![path],
                    Discard::Folder(_, paths) => paths,
                };
                self.run(ctx, Op::Discard(paths), tr);
                close = true;
            }
            Some(_) => close = true,
            None => {}
        }
        if close {
            self.confirm_discard = None;
        }
    }
}

/// パスをフォルダと名前に分けます（フォルダが無ければ空）。
fn split_path(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// ツリーのフォルダの行の操作で、すること。
#[derive(Debug, PartialEq, Eq)]
enum FolderAction {
    /// すぐ動かす（ステージ・ステージの取り消し）。
    Run(Op),
    /// 確かめてから動かす（破棄）。
    Confirm(Discard),
}

/// フォルダの行の操作（`action` は行の操作の位置）を、フォルダの中のファイル（`items` は `entries` の番号）への操作にします。
/// ステージ済みの一覧は取り消しだけ、変更の一覧は「破棄・ステージ」の並び（ファイルの行と同じ）です。
fn folder_action(
    staged: bool,
    action: usize,
    folder: String,
    entries: &[&StatusEntry],
    items: &[usize],
) -> FolderAction {
    let inside: Vec<String> = items
        .iter()
        .map(|&item| entries[item].path.clone())
        .collect();
    match (staged, action) {
        (true, _) => FolderAction::Run(Op::Unstage(inside)),
        (false, 0) => FolderAction::Confirm(Discard::Folder(folder, inside)),
        (false, _) => FolderAction::Run(Op::Stage(inside)),
    }
}

/// ファイルの行の型。一覧はゆったりの行、ツリーはフォルダの深さで字下げしたツリーの行です。
fn file_row(title: &str, depth: Option<usize>) -> ListRow<'_> {
    let kind = depth.map_or(RowKind::Relaxed, |depth| RowKind::Tree {
        depth,
        open: None,
    });
    ListRow::new(kind, title).lead(Lead::Icon(Icon::File))
}

/// ツリーのフォルダの行（押すと開閉。`actions` はフォルダの中のすべてに効く操作）。
fn folder_row(
    ui: &mut Ui,
    group: Group,
    name: &str,
    path: &str,
    depth: usize,
    open: bool,
    actions: &[(Icon, &str)],
) -> RowResponse {
    ui.push_id(("scm_dir", group, path), |ui| {
        let key = ui.scope_id();
        ListRow::new(
            RowKind::Tree {
                depth,
                open: Some(open),
            },
            name,
        )
        .lead(Lead::Icon(Icon::Folder))
        .key(key)
        .actions(actions)
        .flush()
        .show(ui)
    })
    .inner
}

/// 変更の種類の記号の色（追加・追跡していない `OK`・削除 `DANGER`・ほか `WARN`）。
fn code_color(code: char) -> egui::Color32 {
    crate::git_marks::tone_color(git::CodeTone::of(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, index: char, worktree: char) -> StatusEntry {
        StatusEntry {
            path: path.into(),
            from: None,
            index,
            worktree,
        }
    }

    /// src と src2 を混ぜた変更から、ツリーの src の行を探す。
    fn src_folder(entries: &[&StatusEntry]) -> (String, Vec<usize>) {
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        scm_tree::lines(&paths, ScmLayout::Tree, &HashSet::new())
            .into_iter()
            .find_map(|line| match line {
                Line::Dir { path, items, .. } if path == "src" => Some((path, items)),
                _ => None,
            })
            .expect("src のフォルダの行がある")
    }

    #[test]
    fn フォルダの行の操作は_そのフォルダの中のファイルだけに効く() {
        let owned = [
            entry("src2/b.rs", ' ', 'M'),
            entry("src/a.rs", ' ', 'M'),
            entry("src/ui/c.rs", '?', '?'),
            entry("src2/d.rs", '?', '?'),
        ];
        let entries: Vec<&StatusEntry> = owned.iter().collect();
        let (folder, items) = src_folder(&entries);
        let inside = vec!["src/a.rs".to_owned(), "src/ui/c.rs".to_owned()];
        // 変更の一覧: 0 番目は破棄（確かめる。件数と対象はフォルダの中だけ）、1 番目はステージ
        match folder_action(false, 0, folder.clone(), &entries, &items) {
            FolderAction::Confirm(Discard::Folder(path, paths)) => {
                assert_eq!(path, "src");
                assert_eq!(paths.len(), 2);
                assert_eq!(paths, inside);
            }
            other => panic!("破棄の確かめになっていない: {other:?}"),
        }
        assert_eq!(
            folder_action(false, 1, folder.clone(), &entries, &items),
            FolderAction::Run(Op::Stage(inside.clone()))
        );
        // ステージ済みの一覧: 操作は取り消しだけ
        assert_eq!(
            folder_action(true, 0, folder, &entries, &items),
            FolderAction::Run(Op::Unstage(inside))
        );
    }

    #[test]
    fn 作業フォルダが替わったら畳んだフォルダを忘れる() {
        let mut view = ScmView::default();
        view.set_root(Some(Path::new("/a")));
        view.toggle(Group::Changed, "src".to_owned());
        assert_eq!(view.collapsed_in(Group::Changed).len(), 1);
        view.set_root(Some(Path::new("/a")));
        assert_eq!(view.collapsed_in(Group::Changed).len(), 1);
        view.set_root(Some(Path::new("/b")));
        assert!(view.collapsed.is_empty());
    }

    #[test]
    fn パスをフォルダと名前に分ける() {
        assert_eq!(split_path("src/ui/a.rs"), ("src/ui", "a.rs"));
        assert_eq!(split_path("a.rs"), ("", "a.rs"));
    }
}
