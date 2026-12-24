//! 右ペインの「ターミナル」のタブ。チャンネルのターミナルを、タブで切り替えて使います。
//! 新しいターミナルは、チャンネルの作業フォルダか、メンバーのエージェントの作業フォルダ（worktree）で開けます。

use crate::{
    icons::{ButtonStyle, ButtonTone, Icon, icon_button},
    overlay::Tip,
    terminal::Terminals,
    terminal_input::{InputMode, Mouse, input_bytes, mouse_bytes, wheel_bytes},
    theme, tokens,
};
use eframe::egui::{
    self, Color32, FontId, Frame, Rect, RichText, Sense, Stroke, Ui, Vec2,
    text::{LayoutJob, TextFormat},
};
use std::path::PathBuf;

const FONT_SIZE: f32 = tokens::TextRole::Mono.size();
/// URL の下線を、行の下の端からどれだけ上に引くか。
const LINK_UNDERLINE_RAISE: f32 = 2.0;

/// 画面の文言。
pub(crate) struct Texts {
    pub new_terminal: String,
    /// タブの並びの右の ＋（空の状態の「新しいターミナル」と見分けられる名前）。
    pub add_tab: String,
    pub close: String,
    pub empty: String,
    pub exited: String,
    /// URL に乗せたときの言葉（`{url}` に URL を入れる）。
    pub link_tip: String,
    /// 選んだ文をエージェントに送るボタンの名前。
    pub send_selection: String,
    /// ベルが鳴ったタブの印の説明。
    pub bell: String,
}

/// 新しいターミナルを開ける場所（タブに添える名前と、フォルダ）。先頭が既定（チャンネルの作業フォルダ）。
/// スマホの画面のターミナルも、同じ場所の一覧を使います。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// タブに添える名前（`@reviewer` など）。既定の場所なら `None`。
    pub tag: Option<String>,
    /// 選ぶ一覧に出す名前。
    pub label: String,
    pub cwd: PathBuf,
}

/// ターミナルの画面での操作のうち、画面の外（ブラウザ）に関わるもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// URL を開く。⌘ クリックはアプリの中のブラウザ、⌘⇧ クリックはふだんのブラウザ（`external`。tanacode と同じ）。
    OpenLink { url: String, external: bool },
    /// 選んだ文をエージェントに送る（見えている入力欄に、コードブロックにして入れる）。
    SendSelection(String),
    /// ターミナルのプログラムがクリップボードにコピーした（知らせを出す。クリップボードにはもう入れてある）。
    Copied,
}

/// URL を押したときの開き方（⌘ を押していなければ開かない。tanacode と同じ）。
fn link_action(url: &str, modifiers: egui::Modifiers) -> Option<Action> {
    modifiers.mac_cmd.then(|| Action::OpenLink {
        url: url.to_owned(),
        external: modifiers.shift,
    })
}

fn terminal_focus_id() -> egui::Id {
    egui::Id::unique("terminal_focus")
}

/// このターミナルの画面にキーがあることを覚えます。
fn remember_focus(ctx: &egui::Context, focus_id: egui::Id) {
    ctx.data_mut(|data| data.insert_temp(terminal_focus_id(), focus_id));
}

/// ターミナルの画面（`response`）がキーを持っているかを返し、持っていれば覚えます（`has_focus` が見る）。
fn track_focus(ctx: &egui::Context, response: &egui::Response) -> bool {
    let focused = response.has_focus();
    if focused {
        remember_focus(ctx, response.id);
    }
    focused
}

/// `focus_id` の欄をターミナルの画面として覚えさせます（本物の端末を立てずに、アプリのショートカットが
/// ターミナルにキーを譲るかを確かめるテスト用）。
#[cfg(test)]
pub(crate) fn remember_focus_for_test(ctx: &egui::Context, focus_id: egui::Id) {
    remember_focus(ctx, focus_id);
}

/// いまターミナルの画面のどれかにキーがあるか（`composer::has_focus` と同じ見方）。アプリのショートカットのうち
/// ターミナルと同じキーを使うもの（⌘K）を、ターミナルに譲るかを決めるのに使います。
pub(crate) fn has_focus(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<egui::Id>(terminal_focus_id()))
        .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
}

/// ⌘K（ほかの修飾キーを押していないとき）を受け取り、打鍵からは取り除きます。押されていたら `true`。
/// macOS の ⌘（`mac_cmd`）だけを見ます（`Modifiers::COMMAND` はほかの OS では Ctrl になるため）。
fn take_clear_key(input: &mut egui::InputState) -> bool {
    let exact = egui::Modifiers {
        mac_cmd: true,
        command: true,
        ..Default::default()
    };
    let is_clear = |event: &egui::Event| {
        matches!(
            event,
            egui::Event::Key { key: egui::Key::K, modifiers, .. } if *modifiers == exact
        )
    };
    // 押したときだけ消す（離したときの知らせも、シェルには渡さないよう取り除く）。
    let pressed = input
        .events
        .iter()
        .any(|event| is_clear(event) && matches!(event, egui::Event::Key { pressed: true, .. }));
    input.events.retain(|event| !is_clear(event));
    pressed
}

/// タブの帯と、選んでいるターミナルの画面を出します。`owner` は持ち主のチャンネル、
/// `active` は選んでいるターミナルの ID。URL を開くときは、その操作を返します。
pub(crate) fn show(
    ui: &mut Ui,
    terminals: &Terminals,
    owner: &str,
    places: &[Place],
    active: &mut Option<String>,
    texts: &Texts,
) -> Option<Action> {
    let tabs = terminals.tab_parts(owner);
    ring(ui, terminals, &tabs, active.as_deref());
    if active
        .as_ref()
        .is_none_or(|id| !tabs.iter().any(|tab| &tab.id == id))
    {
        *active = tabs.first().map(|tab| tab.id.clone());
    }
    let mut open: Option<usize> = None;
    let mut close = None;
    // 持ち主の添え書き: 開いた場所（`@reviewer`）と、終わっていれば「終了」。
    let owners: Vec<Option<String>> = tabs
        .iter()
        .map(|tab| match (&tab.tag, tab.exit_code.is_some()) {
            (Some(tag), true) => Some(format!("{tag} · {}", texts.exited)),
            (Some(tag), false) => Some(tag.clone()),
            (None, true) => Some(texts.exited.clone()),
            (None, false) => None,
        })
        .collect();
    let items: Vec<crate::list::Tab<'_>> = tabs
        .iter()
        .zip(&owners)
        .map(|(tab, owner)| {
            let mut item =
                crate::list::Tab::new(crate::list::TabLead::Icon(Icon::Terminal), &tab.title);
            item.owner = owner.as_deref();
            item.done = match tab.exit_code {
                None => crate::list::TabDone::Running,
                Some(0) => crate::list::TabDone::Exited,
                Some(_) => crate::list::TabDone::Failed,
            };
            if tab.bell {
                item.mark = crate::list::TabMark::Changed(theme::WARN);
                item.mark_tip = Some(&texts.bell);
            }
            item
        })
        .collect();
    let selected = tabs
        .iter()
        .position(|tab| active.as_deref() == Some(tab.id.as_str()));
    // 選んでいる文（前のフレームまでに選んだもの。送るボタンを押せるかに使う）。
    let chosen_text = active
        .as_deref()
        .and_then(|id| selected_text(ui.ctx(), terminals, id));
    let mut send = None;
    let picked = crate::list::tab_bar(
        ui,
        egui::Id::unique("terminal_tabs"),
        &items,
        selected,
        &texts.close,
        |ui| {
            // 開ける場所が 1 つなら押してすぐ開き、いくつかあればどこで開くかを選ばせる。
            if places.len() > 1 {
                let add = crate::icons::opener_button(
                    ui,
                    Icon::Add,
                    ButtonStyle::Ghost,
                    &texts.add_tab,
                    true,
                );
                crate::overlay::menu(&add, |ui| {
                    for (index, place) in places.iter().enumerate() {
                        if crate::overlay::MenuRow::new(Icon::Terminal, &place.label)
                            .show(ui)
                            .clicked()
                        {
                            open = Some(index);
                        }
                    }
                });
            } else if icon_button(ui, Icon::Add, ButtonStyle::Ghost, &texts.add_tab, true).clicked()
            {
                open = Some(0);
            }
            // 選んだ文をエージェントに送る（tanacode と同じ。選んでいなければ押せない）。
            if icon_button(
                ui,
                Icon::Send,
                ButtonStyle::Ghost,
                &texts.send_selection,
                chosen_text.is_some(),
            )
            .clicked()
            {
                send = chosen_text.clone();
            }
        },
    );
    if let Some(index) = picked.closed {
        close = Some(tabs[index].id.clone());
    } else if let Some(index) = picked.selected {
        *active = Some(tabs[index].id.clone());
    }
    if let Some(id) = close {
        terminals.close(&id);
        // 閉じたターミナルの選んでいた所を片付ける。
        ui.data_mut(|data| {
            data.remove::<Selection>(selection_id(&id));
            data.remove::<Pointer>(pointer_id(&id));
        });
        if active.as_deref() == Some(id.as_str()) {
            *active = None;
        }
    }
    if let Some(place) = open.and_then(|index| places.get(index)) {
        match terminals.open_tagged(
            owner,
            &place.cwd,
            place.tag.as_deref(),
            crate::terminal::NEW_ROWS,
            crate::terminal::NEW_COLS,
        ) {
            Ok(id) => *active = Some(id),
            Err(error) => {
                ui.label(RichText::new(error).color(theme::DANGER));
            }
        }
    }
    let Some(id) = active.clone() else {
        let clicked = crate::status_ui::EmptyState::new(Icon::Terminal, &texts.empty)
            .place(crate::status_ui::EmptyPlace::Center)
            .action(Icon::Add, &texts.new_terminal, ButtonTone::Normal)
            .show(ui)
            .is_some();
        if clicked && let Some(place) = places.first() {
            match terminals.open_tagged(
                owner,
                &place.cwd,
                place.tag.as_deref(),
                crate::terminal::NEW_ROWS,
                crate::terminal::NEW_COLS,
            ) {
                Ok(id) => *active = Some(id),
                Err(error) => {
                    ui.label(RichText::new(error).color(theme::DANGER));
                }
            }
        }
        return None;
    };
    let action = Frame::new()
        .fill(theme::BG_PANEL)
        .inner_margin(tokens::pad(tokens::SP_8, tokens::SP_8))
        .show(ui, |ui| screen(ui, terminals, &id, texts))
        .inner;
    let copied = terminals.take_copied(&id).map(|text| {
        ui.ctx().copy_text(text);
        Action::Copied
    });
    send.map(Action::SendSelection).or(action).or(copied)
}

/// ベルの音を鳴らし、見ているターミナルのベルの印を消します（ほかのタブと、アプリの外にいるときは印を残す）。
fn ring(ui: &Ui, terminals: &Terminals, tabs: &[crate::terminal::TabParts], active: Option<&str>) {
    let rang = tabs
        .iter()
        .filter(|tab| terminals.take_ring(&tab.id))
        .count()
        > 0;
    let (now, focused) = ui.input(|input| (input.time, input.focused));
    if focused && let Some(tab) = tabs.iter().find(|tab| tab.bell && active == Some(&*tab.id)) {
        terminals.see_bell(&tab.id);
    }
    // 続けて鳴らすプログラムがあっても、1 秒に 1 回まで
    let key = egui::Id::unique("terminal_bell");
    let last = ui.data(|data| data.get_temp::<f64>(key));
    if rang && last.is_none_or(|last| now - last >= 1.0) {
        ui.data_mut(|data| data.insert_temp(key, now));
        beep();
    }
}

/// Mac の警告音を鳴らします（音と音量は、Mac の「サウンド」の設定のまま）。
fn beep() {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "AppKit", kind = "framework")]
        unsafe extern "C" {
            fn NSBeep();
        }
        // SAFETY: 引数も戻り値も無い AppKit の関数で、どこから呼んでもよい
        unsafe { NSBeep() };
    }
}

/// 選んでいる範囲（今の画面のます目。始めた所と今の所）と、選んだときの画面の様子。
/// 画面の様子が変わったら外します（`current_selection`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    anchor: (u16, u16),
    head: (u16, u16),
    /// 単語や行をまとめて選んだか（1 字の単語でも、選んだとみなす）。
    whole: bool,
    at: ScreenAt,
}

/// 画面の様子: 上へ送った行の数・大きさ（行と桁）・出力で流れた・消した数。どれかが変わると、ます目と中身がずれる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenAt {
    scroll: usize,
    size: (u16, u16),
    moves: u64,
}

impl ScreenAt {
    fn of(terminal: &mut crate::terminal::Terminal) -> Self {
        let screen = terminal.parser.screen();
        Self {
            scroll: screen.scrollback(),
            size: crate::terminal::screen_size(screen),
            moves: terminal.moves,
        }
    }
}

impl Selection {
    /// 始めと終わり（画面の上から読む順）。
    fn ordered(&self) -> ((u16, u16), (u16, u16)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// 選んだときと画面の様子が同じか（違えば、ます目と中身がずれているので使わない）。
    fn fits(&self, now: Option<ScreenAt>) -> bool {
        now == Some(self.at)
    }

    /// 1 つのます目の中だけなら、選んでいない（押しただけ）とみなす。
    fn is_empty(&self) -> bool {
        !self.whole && self.anchor == self.head
    }

    /// 塗る所（行・始めの桁・終わりの桁（含まない））。行をまたぐときは、始めの行は右端まで、間の行は全部、
    /// 終わりの行は頭から（ふつうのターミナルの選び方）。
    fn rows(&self, cols: u16) -> Vec<(u16, u16, u16)> {
        let ((top, left), (bottom, right)) = self.ordered();
        (top..=bottom)
            .map(|row| {
                let start = if row == top { left } else { 0 };
                let end = if row == bottom { right + 1 } else { cols };
                (row, start, end.min(cols))
            })
            .collect()
    }

    /// 選んだ文（折り返した行はつなぎ、終わりの空白は除く）。
    fn text(&self, screen: &vt100::Screen) -> String {
        let ((top, left), (bottom, right)) = self.ordered();
        let text = screen.contents_between(top, left, bottom, right + 1);
        // 行ごとに終わりの空白を除く（画面の右の空きを、コピーした文に入れない）。
        text.split('\n')
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_owned()
    }
}

/// ターミナルごとの選んでいる範囲を置く所。
fn selection_id(id: &str) -> egui::Id {
    egui::Id::unique("terminal_selection").with(id)
}

/// そのターミナルで選んでいる文（選んでいない・空なら `None`）。
fn selected_text(ctx: &egui::Context, terminals: &Terminals, id: &str) -> Option<String> {
    let selection = current_selection(ctx, terminals, id)?;
    if selection.is_empty() {
        return None;
    }
    terminals
        .with(id, |terminal| selection.text(terminal.parser.screen()))
        .filter(|text| !text.is_empty())
}

/// 今も使える、選んでいる範囲。選んだときと画面の様子（上へ送る位置・大きさ・流れた数）が違えば外して `None`。
fn current_selection(ctx: &egui::Context, terminals: &Terminals, id: &str) -> Option<Selection> {
    let key = selection_id(id);
    let selection = ctx.data(|data| data.get_temp::<Selection>(key))?;
    let now = terminals.with(id, ScreenAt::of);
    if selection.fits(now) {
        return Some(selection);
    }
    ctx.data_mut(|data| data.remove::<Selection>(key));
    None
}

/// ます目が全角の字の右半分なら、その字（左半分）に寄せます。
fn wide_start(screen: &vt100::Screen, (row, col): (u16, u16)) -> (u16, u16) {
    let right_half = col > 0
        && screen
            .cell(row, col)
            .is_some_and(vt100::Cell::is_wide_continuation);
    (row, if right_half { col - 1 } else { col })
}

/// Ctrl+C のバイト（シェルに送ると、動いているプログラムを止める）。
const CTRL_C: u8 = 0x03;

/// Copy を受けたときにすること。
#[derive(Debug, PartialEq, Eq)]
enum CopyAction {
    /// 選んだ文をコピーする（⌘C）。
    Copy(String),
    /// シェルに Ctrl+C を送る（macOS 以外の Ctrl+C）。
    Interrupt,
    /// 何もしない（選んでいない ⌘C）。
    Nothing,
}

/// Copy を受けたときの分かれ道。macOS では Copy は必ず ⌘C なので、選んだ文をコピーします（選んでいなければ何もしない）。
/// macOS 以外では、egui-winit が Ctrl+C を Copy だけにしてキーを出さないので、Ctrl+C をシェルに送ります。
/// フレームの修飾キーは見ません（⌘ を離す動きが同じフレームに入っても、macOS で 0x03 を送らないように）。
/// `macos` には `cfg!(target_os = "macos")` を渡します。
fn copy_action(macos: bool, selected: impl FnOnce() -> Option<String>) -> CopyAction {
    if !macos {
        return CopyAction::Interrupt;
    }
    selected().map_or(CopyAction::Nothing, CopyAction::Copy)
}

/// 画面の点が乗るます目（画面の外は端に寄せる）。
fn cell_at(pos: egui::Pos2, rect: Rect, cell: Vec2, (rows, cols): (u16, u16)) -> (u16, u16) {
    let at = pos - rect.min;
    let clamp = |value: f32, size: f32, count: u16| {
        ((value / size).floor().max(0.0) as u16).min(count.saturating_sub(1))
    };
    (clamp(at.y, cell.y, rows), clamp(at.x, cell.x, cols))
}

/// 裏の作業の一覧の文言。
pub(crate) struct JobTexts {
    pub title: String,
    pub running: String,
    pub stopped: String,
    pub stop: String,
    pub remove: String,
    pub exit_code: String,
    pub signal: String,
    pub no_output: String,
}

/// 裏で動かしているコマンドの出力を、開いたときに見せる行数（終わりから）。
const JOB_OUTPUT_LINES: usize = 200;

/// エージェントが裏で動かしているコマンド。ターミナルの上に並べ、止めたり片付けたりできます。
/// `who` は、チャンネルのターミナルに並べるときの、動かしたエージェントの名前（`@reviewer`）。
pub(crate) fn jobs(
    ui: &mut Ui,
    background: &crate::background::Background,
    agent: &str,
    who: &str,
    texts: &JobTexts,
) {
    use crate::background::JobState;
    // 見出しの行には出力が要らないので、軽い写し（最後の 1 行だけ）にする。出力は、開いた作業の分だけ
    // 下で終わりの行を写す（毎フレーム、作業ごとに出力の全部を写さない）。
    let jobs = background.brief(agent);
    if jobs.is_empty() {
        return;
    }
    Frame::new()
        .fill(theme::BG_CHROME)
        .inner_margin(tokens::pad(tokens::SP_12, tokens::SP_8))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("{} · {who}", texts.title))
                    .size(tokens::TextRole::Caption.size())
                    .color(theme::TEXT_SECONDARY),
            );
            egui::ScrollArea::vertical()
                .id_salt(("background_jobs", agent))
                .max_height(220.0)
                .show(ui, |ui| {
                    for job in jobs.iter().rev() {
                        let (state, color) = match &job.state {
                            JobState::Running => (texts.running.clone(), theme::OK),
                            JobState::Exited(Some(code)) => (
                                texts.exit_code.replace("{code}", &code.to_string()),
                                if *code == 0 {
                                    theme::TEXT_SECONDARY
                                } else {
                                    theme::DANGER
                                },
                            ),
                            JobState::Exited(None) => (texts.signal.clone(), theme::DANGER),
                            JobState::Stopped => (texts.stopped.clone(), theme::TEXT_SECONDARY),
                            JobState::Failed(error) => (error.clone(), theme::DANGER),
                        };
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&job.id)
                                    .font(tokens::TextRole::MonoSmall.font())
                                    .color(theme::TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new(state)
                                    .size(tokens::TextRole::Caption.size())
                                    .color(color),
                            );
                            ui.label(
                                RichText::new(format!("{}s", job.elapsed.as_secs()))
                                    .size(tokens::TextRole::Caption.size())
                                    .color(theme::TEXT_SECONDARY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if job.state.running() {
                                        if icon_button(
                                            ui,
                                            Icon::Stop,
                                            ButtonStyle::SmallDanger,
                                            &texts.stop,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            background.stop(&job.id);
                                        }
                                    } else if icon_button(
                                        ui,
                                        Icon::Trash,
                                        ButtonStyle::SmallDanger,
                                        &texts.remove,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        background.remove(&job.id);
                                    }
                                },
                            );
                        });
                        let title = job
                            .description
                            .clone()
                            .unwrap_or_else(|| job.command.clone());
                        egui::CollapsingHeader::new(
                            RichText::new(title).font(tokens::TextRole::Mono.font()),
                        )
                        .id_salt(("background_job", &job.id))
                        .show(ui, |ui| {
                            if job.description.is_some() {
                                ui.label(
                                    RichText::new(&job.command)
                                        .font(tokens::TextRole::MonoSmall.font())
                                        .color(theme::TEXT_SECONDARY),
                                );
                            }
                            let text = background
                                .output_text_tail(&job.id, JOB_OUTPUT_LINES)
                                .unwrap_or_default();
                            if text.trim().is_empty() {
                                ui.label(
                                    RichText::new(&texts.no_output)
                                        .size(tokens::TextRole::Caption.size())
                                        .color(theme::TEXT_SECONDARY),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt(("background_output", &job.id))
                                    .max_height(160.0)
                                    .stick_to_bottom(true)
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(text)
                                                .font(tokens::TextRole::MonoSmall.font())
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                    });
                            }
                        });
                    }
                });
        });
}

/// ターミナルごとに、マウスでしている操作の途中を置く所。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Pointer {
    /// プログラムに送った、まだ離していないボタン。押している間は、文字の選択に使わない。
    held: Option<u8>,
    /// 最後に送ったます目（同じます目の中で動かしても送らない）。
    cell: Option<(u16, u16)>,
    /// 1 行に満たないホイールの動き。
    wheel: f32,
}

/// ターミナルの画面と、打鍵の受け取り。
fn screen(ui: &mut Ui, terminals: &Terminals, id: &str, texts: &Texts) -> Option<Action> {
    let font = FontId::monospace(FONT_SIZE);
    let (cell_width, row_height) = ui.fonts_mut(|fonts| {
        (
            fonts.glyph_width(&font, 'M').max(1.0),
            fonts.row_height(&font).max(1.0),
        )
    });
    let size = ui.available_size();
    let cols = ((size.x / cell_width).floor() as u16).max(10);
    let rows = ((size.y / row_height).floor() as u16).max(2);
    // 枠の境目をドラッグしている間は変えず、放したときに 1 回だけ変える（流れた行をすべて折り返し直すので、1 桁ごとに
    // 変えると引っかかる）
    if !ui.input(|input| input.pointer.any_down()) {
        terminals.resize(id, rows, cols);
    }
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let focus_id = response.id;
    if response.clicked() {
        response.request_focus();
    }
    let focused = track_focus(ui.ctx(), &response);
    if focused {
        // Tab や矢印や Esc で、画面のほかの部品へ移らないようにする。
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                focus_id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
    }
    let cell = Vec2::new(cell_width, row_height);
    let (mode, running, grid) = terminals.with(id, |terminal| {
        let screen = terminal.parser.screen();
        (
            InputMode::of(screen),
            terminal.running(),
            crate::terminal::screen_size(screen),
        )
    })?;
    // ⌘K で画面を消す（macOS のターミナルと tanacode と同じ）。シェルには送らない。macOS の ⌘ だけを見るので、
    // ほかの OS の Ctrl+K はシェルに渡る。
    if focused && ui.input_mut(take_clear_key) {
        terminals.clear(id);
    }
    // マウス。プログラムが頼んでいればプログラムに送り、そうでなければ流れた行を読むのと、文字を選ぶのに使う。
    let pointer_key = pointer_id(id);
    let before = ui.data(|data| data.get_temp::<Pointer>(pointer_key).unwrap_or_default());
    let mut pointer = before;
    let taken = pointer.held.is_some();
    if running {
        let bytes = mouse_events(ui, &response, mode, &mut pointer, |pos| {
            cell_at(pos, rect, cell, grid)
        });
        if !bytes.is_empty() {
            terminals.write(id, &bytes);
        }
    } else {
        pointer.held = None;
    }
    let taken = taken || pointer.held.is_some();
    if response.hovered() {
        let (scroll, modifiers) = ui.input(|input| (input.smooth_scroll_delta.y, input.modifiers));
        // 細かい量は貯めて、一行ぶんになったら流す。
        pointer.wheel += scroll;
        let lines = (pointer.wheel / row_height).trunc() as isize;
        if lines != 0 {
            pointer.wheel -= lines as f32 * row_height;
            let at = response
                .hover_pos()
                .map_or((0, 0), |pos| cell_at(pos, rect, cell, grid));
            match wheel_bytes(mode, lines, at, modifiers).filter(|_| running) {
                Some(bytes) => terminals.write(id, &bytes),
                None => terminals.scroll(id, lines),
            }
        }
    }
    if pointer != before {
        ui.data_mut(|data| data.insert_temp(pointer_key, pointer));
    }
    // ドラッグで文を選ぶ。2 回押せば単語、3 回押せば行。押しただけなら外す。上へ送る位置・枠の大きさが変わった・
    // 出力で画面が流れた・消したら外す（選んだ所が中身とずれるため。`current_selection`）。
    let selection_key = selection_id(id);
    let at = terminals.with(id, ScreenAt::of)?;
    let grid = at.size;
    let mut selection = current_selection(ui.ctx(), terminals, id);
    if !taken
        && response.drag_started()
        && let Some(origin) = ui.input(|input| input.pointer.press_origin())
    {
        // ドラッグで選んでも ⌘C が効くよう、フォーカスを取る。
        response.request_focus();
        let start = cell_at(origin, rect, cell, grid);
        // 全角の字の右半分から選び始めたら、その字に寄せる。
        let start = terminals
            .with(id, |terminal| wide_start(terminal.parser.screen(), start))
            .unwrap_or(start);
        selection = Some(Selection {
            anchor: start,
            head: start,
            whole: false,
            at,
        });
    }
    if !taken
        && response.dragged()
        && let (Some(pos), Some(selection)) = (response.interact_pointer_pos(), selection.as_mut())
    {
        selection.head = cell_at(pos, rect, cell, grid);
    }
    if response.clicked() {
        selection = None;
        if !taken && let Some(pos) = response.interact_pointer_pos() {
            let on = cell_at(pos, rect, cell, grid);
            let range = if response.triple_clicked() {
                terminals.with(id, |terminal| Some(line_at(terminal.parser.screen(), on.0)))
            } else if response.double_clicked() {
                terminals.with(id, |terminal| word_at(terminal.parser.screen(), on))
            } else {
                None
            };
            selection = range.flatten().map(|(anchor, head)| Selection {
                anchor,
                head,
                whole: true,
                at,
            });
        }
    }
    ui.data_mut(|data| match selection {
        Some(selection) => {
            data.insert_temp(selection_key, selection);
        }
        None => data.remove::<Selection>(selection_key),
    });
    // 乗せているます目（行・桁）。URL に乗せたかを見る。
    let hovered_cell = response
        .hover_pos()
        .map(|pos| cell_at(pos, rect, cell, grid));
    let preedit_key = focus_id.with("preedit");
    let mut preedit = ui
        .data(|data| data.get_temp::<Preedit>(preedit_key))
        .filter(|_| focused && running)
        .unwrap_or_default();
    if focused {
        let events = ui.input(|input| input.events.clone());
        let mut bytes = Vec::new();
        // Copy は、macOS では ⌘C なので選んだ文をコピーする（選んでいなければ何もしない）。egui-winit は macOS 以外で
        // Ctrl+C を Copy だけにしてキーを出さないので、そこでは Ctrl+C としてシェルに送る（ほかのターミナルと同じく
        // 止められるように）。フレームの修飾キーは見ない（`copy_action`）。
        for event in events {
            match &event {
                egui::Event::Copy => match copy_action(cfg!(target_os = "macos"), || {
                    selected_text(ui.ctx(), terminals, id)
                }) {
                    CopyAction::Copy(text) => ui.ctx().copy_text(text),
                    CopyAction::Interrupt => bytes.push(CTRL_C),
                    CopyAction::Nothing => {}
                },
                egui::Event::Ime(ime) => {
                    preedit = Preedit::of(ime).unwrap_or(preedit);
                    if !preedit.text.is_empty() {
                        terminals.scroll(id, isize::MIN);
                    }
                    input_bytes(&event, mode, &mut bytes);
                }
                // 変換しているときのキー（文節を選ぶ矢印や、確定の Enter など）は、シェルに送らない
                egui::Event::Key { .. } | egui::Event::Text(_) if !preedit.text.is_empty() => {}
                // Shift+PageUp と Shift+PageDown は、流れた行を読む
                egui::Event::Key {
                    key: key @ (egui::Key::PageUp | egui::Key::PageDown),
                    pressed,
                    modifiers,
                    ..
                } if modifiers.shift_only() && !mode.alternate => {
                    if *pressed {
                        let page = isize::from(i16::try_from(grid.0).unwrap_or(i16::MAX)) - 1;
                        let up = *key == egui::Key::PageUp;
                        terminals.scroll(id, if up { page } else { -page });
                    }
                }
                _ => input_bytes(&event, mode, &mut bytes),
            }
        }
        if !bytes.is_empty() {
            terminals.write(id, &bytes);
        }
    }
    ui.data_mut(|data| {
        if preedit.text.is_empty() {
            data.remove::<Preedit>(preedit_key);
        } else {
            data.insert_temp(preedit_key, preedit.clone());
        }
    });
    let painter = ui.painter_at(rect);
    let hovered_link = terminals.with(id, |terminal| {
        let screen = terminal.parser.screen();
        let (rows, cols) = crate::terminal::screen_size(screen);
        for row in 0..rows {
            let top = rect.min + Vec2::new(0.0, f32::from(row) * row_height);
            paint_row(ui, &painter, screen, row, cols, top, cell, &font);
        }
        // 選んでいる所を、字の上から紫で薄く塗る（選んだときと画面の様子が違えば `current_selection` で外している）。
        if let Some(selection) = selection.filter(|selection| !selection.is_empty()) {
            for (row, start, end) in selection.rows(cols) {
                let min = rect.min
                    + Vec2::new(f32::from(start) * cell_width, f32::from(row) * row_height);
                let size = Vec2::new(f32::from(end - start) * cell_width, row_height);
                painter.rect_filled(Rect::from_min_size(min, size), 0.0, tokens::IDE_A40);
            }
        }
        let live = screen.scrollback() == 0;
        // 流れた行を読んでいるときも変換を始められるよう、いつも伝える（始めたら今の画面に戻す）
        // 日本語などを変換できるようにし、変換の候補を出す位置を伝える。変換中の字は、カーソルの所に出す
        // （カーソルを隠しているプログラムでも、カーソルのある所）。
        if focused && running {
            let area = paint_preedit(ui, &painter, screen, &preedit, rect, cell, &font);
            let to_global = ui
                .ctx()
                .layer_transform_to_global(ui.layer_id())
                .unwrap_or_default();
            ui.output_mut(|output| {
                output.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Terminal,
                    rect: to_global * rect,
                    cursor_rect: to_global * area,
                    should_interrupt_composition: false,
                });
            });
        }
        // カーソル。流れた行を読んでいる間は出さない。ます目はスマホの画面と同じ `cursor_cell`（右端と全角の字に寄せる。
        // 全角の字なら 2 桁の幅で塗る）
        if live
            && preedit.text.is_empty()
            && let Some((row, col)) = crate::terminal::cursor_cell(screen)
        {
            let wide = screen.cell(row, col).is_some_and(vt100::Cell::is_wide);
            let width = if wide { 2.0 } else { 1.0 } * cell_width;
            let at = rect.min + Vec2::new(col as f32 * cell_width, row as f32 * row_height);
            let cursor = Rect::from_min_size(at, Vec2::new(width, row_height));
            if focused {
                painter.rect_filled(
                    cursor,
                    0.0,
                    theme::TEXT_PRIMARY.gamma_multiply(crate::terminal::CURSOR_ALPHA),
                );
            } else {
                painter.rect_stroke(
                    cursor,
                    0.0,
                    Stroke::new(1.0, theme::TEXT_SECONDARY),
                    egui::StrokeKind::Inside,
                );
            }
        }
        // URL に乗せているか（折り返した URL は 2 行以上）。乗せている間だけ画面の URL を探す。
        hovered_cell.and_then(|(row, col)| {
            crate::terminal::screen_links(&mut terminal.parser)
                .into_iter()
                .find(|link| link.contains(row, col))
        })
    })?;
    // URL に乗せている間は下線と指の形、開く先と開き方を出す（tanacode と同じく、確かめずに開くので先を見せる。
    // 文字に付いたリンクは、書いてある字と行き先が違うことがあるので、いつも実際の行き先を出す）。
    let link = hovered_link?;
    for &(row, start, end) in &link.cells {
        let y = rect.min.y + (f32::from(row) + 1.0) * row_height - LINK_UNDERLINE_RAISE;
        painter.hline(
            (rect.min.x + f32::from(start) * cell_width)
                ..=(rect.min.x + f32::from(end) * cell_width),
            y,
            Stroke::new(1.0, theme::BLUE),
        );
    }
    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    let response = response.tip(texts.link_tip.replace("{url}", &link.url));
    let modifiers = ui.input(|input| input.modifiers);
    if response.clicked() {
        return link_action(&link.url, modifiers);
    }
    None
}

/// ターミナルごとの、マウスでしている操作の途中を置く所。
fn pointer_id(id: &str) -> egui::Id {
    egui::Id::unique("terminal_pointer").with(id)
}

/// このフレームのマウスの操作のうち、プログラムに送る分（ホイールは別に扱う）。
fn mouse_events(
    ui: &Ui,
    response: &egui::Response,
    mode: InputMode,
    pointer: &mut Pointer,
    cell: impl Fn(egui::Pos2) -> (u16, u16),
) -> Vec<u8> {
    if mode.mouse == vt100::MouseProtocolMode::None {
        pointer.held = None;
        return Vec::new();
    }
    let over = response.contains_pointer();
    let (events, modifiers) = ui.input(|input| (input.events.clone(), input.modifiers));
    let mut bytes = Vec::new();
    for event in events {
        match event {
            egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } => {
                let Some(button) = crate::terminal_input::button(button) else {
                    continue;
                };
                let mouse = if pressed && over && mode.takes_mouse(modifiers) {
                    pointer.held = Some(button);
                    Mouse::Press(button)
                } else if !pressed && pointer.held == Some(button) {
                    pointer.held = None;
                    Mouse::Release(button)
                } else {
                    continue;
                };
                pointer.cell = Some(cell(pos));
                bytes.extend(mouse_bytes(mode, mouse, cell(pos), modifiers.ctrl));
            }
            egui::Event::PointerMoved(pos) => {
                let at = cell(pos);
                let moving = pointer.held.is_some() || (over && mode.takes_mouse(modifiers));
                if moving && pointer.cell != Some(at) {
                    pointer.cell = Some(at);
                    bytes.extend(mouse_bytes(
                        mode,
                        Mouse::Move(pointer.held),
                        at,
                        modifiers.ctrl,
                    ));
                }
            }
            _ => {}
        }
    }
    bytes
}

/// 変換している途中の字と、そのうち変換している文節（字の番号）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Preedit {
    text: String,
    active: std::ops::Range<usize>,
}

impl Preedit {
    /// 変換の様子を変える出来事なら、変えたあとの様子。
    fn of(event: &egui::ImeEvent) -> Option<Self> {
        match event {
            egui::ImeEvent::Preedit {
                text,
                active_range_chars,
            } => Some(Self {
                // 改行などは、カーソルの所に出すときに崩れるので除く
                text: text.chars().filter(|ch| !ch.is_control()).collect(),
                active: active_range_chars.clone().unwrap_or_default(),
            }),
            egui::ImeEvent::Commit(_) => Some(Self::default()),
            _ => None,
        }
    }
}

/// 変換している途中の字を、カーソルの所に下線を付けて出します（行の終わりで折り返す）。返すのは、変換の候補を出す位置。
fn paint_preedit(
    ui: &Ui,
    painter: &egui::Painter,
    screen: &vt100::Screen,
    preedit: &Preedit,
    rect: Rect,
    cell: Vec2,
    font: &FontId,
) -> Rect {
    let (rows, cols) = crate::terminal::screen_size(screen);
    let (row, col) = screen.cursor_position();
    let place =
        |row: u16, col: u16| rect.min + Vec2::new(f32::from(col) * cell.x, f32::from(row) * cell.y);
    let col = col.min(cols - 1);
    let mut area = Rect::from_min_size(place(row, col), cell);
    if preedit.text.is_empty() {
        return area;
    }
    // 字の幅と折り返しは、画面と同じ数え方にする
    let mut shown = crate::terminal::new_parser(rows, cols, 0);
    shown.process(format!("\x1b[1;{}H{}", col + 1, preedit.text).as_bytes());
    let shown = shown.screen();
    let used = shown.cursor_position().0;
    // 下の端からはみ出すなら、上にずらす
    let first = row.min(rows - 1 - used.min(rows - 1));
    let mut seen = 0;
    let mut found = false;
    for line in 0..=used {
        let mut from = None;
        let mut to = 0;
        for at in 0..cols {
            let Some(shown) = shown.cell(line, at).filter(|cell| cell.has_contents()) else {
                continue;
            };
            let width = if shown.is_wide() { 2 } else { 1 };
            let min = place(first + line, at);
            let size = Vec2::new(cell.x * f32::from(width), cell.y);
            let active = preedit.active.contains(&seen);
            if !found && (active || preedit.active.is_empty()) {
                area = Rect::from_min_size(min, cell);
                found = true;
            }
            painter.rect_filled(Rect::from_min_size(min, size), 0.0, theme::BG_PANEL);
            if active {
                // 変換している文節は、下線を太くする
                painter.rect_filled(
                    Rect::from_min_max(
                        min + Vec2::new(0.0, cell.y - LINK_UNDERLINE_RAISE),
                        min + size,
                    ),
                    0.0,
                    theme::TEXT_PRIMARY,
                );
            }
            seen += shown.contents().chars().count();
            from.get_or_insert(at);
            to = at + width;
        }
        let top = place(first + line, 0);
        paint_row(ui, painter, shown, line, cols, top, cell, font);
        if let Some(from) = from {
            painter.hline(
                place(0, from).x..=place(0, to).x,
                top.y + cell.y - LINK_UNDERLINE_RAISE / 2.0,
                Stroke::new(1.0, theme::TEXT_PRIMARY),
            );
        }
    }
    area
}

/// 画面の 1 行を描きます。字の幅がます目と合わない字（漢字・絵文字・丸付きの数字など、ほかの書体から補う字）は、1 字ずつ
/// ます目の真ん中に置きます（続けて並べると、後ろの字の列がずれる）。地の色と下線は、ます目の幅で引きます。
#[expect(
    clippy::too_many_arguments,
    reason = "描く先と画面の両方を受け取るため"
)]
fn paint_row(
    ui: &Ui,
    painter: &egui::Painter,
    screen: &vt100::Screen,
    row: u16,
    cols: u16,
    top: egui::Pos2,
    cell: Vec2,
    font: &FontId,
) {
    let x = |col: u16| top.x + f32::from(col) * cell.x;
    // 地の色を先に塗る（隣のます目の字に重ならないように）
    let mut cells = Vec::new();
    let mut ground: Option<(u16, u16, Color32)> = None;
    let fill = |ground: Option<(u16, u16, Color32)>| {
        if let Some((from, to, color)) = ground {
            let area = Rect::from_min_max(
                egui::pos2(x(from), top.y),
                egui::pos2(x(to), top.y + cell.y),
            );
            painter.rect_filled(area, 0.0, color);
        }
    };
    for col in 0..cols {
        let Some(shown) = screen.cell(row, col) else {
            break;
        };
        if shown.is_wide_continuation() {
            continue;
        }
        let end = col + if shown.is_wide() { 2 } else { 1 };
        let style = crate::terminal::CellStyle::of(shown);
        let (fg, bg) = cell_colors(&style);
        match &mut ground {
            Some((_, to, color)) if *to == col && *color == bg => *to = end,
            _ => fill(ground.replace((col, end, bg)).filter(|at| at.2.a() > 0)),
        }
        cells.push((col, end, shown, style, fg));
    }
    fill(ground.filter(|at| at.2.a() > 0));
    // 続けて並べられる字を貯めて、まとめて描く
    let mut line = LayoutJob::default();
    let mut start = 0;
    let flush = |line: &mut LayoutJob, start: u16| {
        if !line.text.trim().is_empty() {
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(std::mem::take(line)));
            painter.galley(egui::pos2(x(start), top.y), galley, theme::TEXT_PRIMARY);
        }
        *line = LayoutJob::default();
    };
    for (col, end, shown, style, fg) in cells {
        let text = shown.contents();
        let format = |size: f32| TextFormat {
            font_id: FontId::new(size, font.family.clone()),
            color: fg,
            italics: style.italic,
            ..Default::default()
        };
        if style.underline {
            painter.hline(
                x(col)..=x(end),
                top.y + cell.y - LINK_UNDERLINE_RAISE / 2.0,
                Stroke::new(1.0, fg),
            );
        }
        let room = f32::from(end - col) * cell.x;
        let mut chars = text.chars();
        let fits = match (chars.next(), chars.next()) {
            (None, _) => true,
            (Some(ch), None) => {
                ch.is_ascii()
                    || ui.fonts_mut(|fonts| (fonts.glyph_width(font, ch) - room).abs() < 0.01)
            }
            _ => false,
        };
        if fits {
            if line.text.is_empty() {
                start = col;
            }
            line.append(
                if text.is_empty() { " " } else { text },
                0.0,
                format(font.size),
            );
            continue;
        }
        flush(&mut line, start);
        let lay = |size| {
            let mut job = LayoutJob::default();
            job.append(text, 0.0, format(size));
            ui.fonts_mut(|fonts| fonts.layout_job(job))
        };
        let mut galley = lay(font.size);
        if galley.size().x > room {
            // ます目からはみ出す字は、収まる大きさにする
            galley = lay(font.size * room / galley.size().x);
        }
        let gap = (Vec2::new(room, cell.y) - galley.size()) / 2.0;
        painter.galley(egui::pos2(x(col), top.y) + gap, galley, theme::TEXT_PRIMARY);
    }
    flush(&mut line, start);
}

/// ます目の字（空なら空白）。
fn cell_char(screen: &vt100::Screen, (row, col): (u16, u16)) -> char {
    screen
        .cell(row, col)
        .and_then(|cell| cell.contents().chars().next())
        .unwrap_or(' ')
}

/// 単語の区切りの字（tanacode のターミナル（xterm.js）と同じ）。
const WORD_BREAKS: &str = " ()[]{}',\"`";

/// ます目にある単語の、始めと終わり（終わりのます目を含む）。折り返した行の続きも同じ単語とみなす。空白なら `None`、
/// 区切りの字ならその 1 字。
fn word_at(screen: &vt100::Screen, at: (u16, u16)) -> Option<((u16, u16), (u16, u16))> {
    let (rows, cols) = crate::terminal::screen_size(screen);
    let continued = |at: (u16, u16)| {
        screen
            .cell(at.0, at.1)
            .is_some_and(vt100::Cell::is_wide_continuation)
    };
    let previous = |(row, col): (u16, u16)| {
        if col > 0 {
            Some((row, col - 1))
        } else {
            (row > 0 && screen.row_wrapped(row - 1)).then(|| (row - 1, cols - 1))
        }
    };
    let next = |(row, col): (u16, u16)| {
        if col + 1 < cols {
            Some((row, col + 1))
        } else {
            (row + 1 < rows && screen.row_wrapped(row)).then_some((row + 1, 0))
        }
    };
    let in_word = |at: (u16, u16)| continued(at) || !WORD_BREAKS.contains(cell_char(screen, at));
    let at = wide_start(screen, at);
    if cell_char(screen, at) == ' ' {
        return None;
    }
    let (mut start, mut end) = (at, at);
    if in_word(at) {
        while let Some(before) = previous(start).filter(|&at| in_word(at)) {
            start = before;
        }
        while let Some(after) = next(end).filter(|&at| in_word(at)) {
            end = after;
        }
    }
    Some((start, end))
}

/// `row` の行の、始めと終わり（折り返した行はつなぐ）。
fn line_at(screen: &vt100::Screen, row: u16) -> ((u16, u16), (u16, u16)) {
    let (rows, cols) = crate::terminal::screen_size(screen);
    let (mut top, mut bottom) = (row, row);
    while top > 0 && screen.row_wrapped(top - 1) {
        top -= 1;
    }
    while bottom + 1 < rows && screen.row_wrapped(bottom) {
        bottom += 1;
    }
    ((top, 0), (bottom, cols - 1))
}

/// ます目の字と地の色。見た目の決め（色の表・太字の明るい色）はスマホの画面と同じ `CellStyle`。反転は Mac の既定の色と
/// 入れ替える（太字の基本の色を反転すると、地が明るい色になる。xterm.js（tanacode）と同じ）。薄い字は字の色だけを
/// `terminal::DIM_ALPHA` にする（スマホの画面も同じ値）。
fn cell_colors(style: &crate::terminal::CellStyle) -> (Color32, Color32) {
    let mut fg = color(style.fg, theme::TEXT_PRIMARY);
    let mut bg = color(style.bg, Color32::TRANSPARENT);
    if style.inverse {
        let fg_was = fg;
        fg = if bg == Color32::TRANSPARENT {
            theme::BG_PANEL
        } else {
            bg
        };
        bg = fg_was;
    }
    if style.dim {
        fg = fg.gamma_multiply(crate::terminal::DIM_ALPHA);
    }
    (fg, bg)
}

/// ます目の色（`terminal::CellStyle` の色。既定の色なら `default`）。
fn color(color: Option<crate::terminal::Rgb>, default: Color32) -> Color32 {
    color.map_or(default, |(red, green, blue)| {
        Color32::from_rgb(red, green, blue)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_は_コマンドを押したときだけ開き_シフトも押せばふだんのブラウザ() {
        let url = "https://example.com";
        let with = |command: bool, shift: bool| {
            link_action(
                url,
                egui::Modifiers {
                    mac_cmd: command,
                    command,
                    shift,
                    ..Default::default()
                },
            )
        };
        assert_eq!(with(false, false), None);
        assert_eq!(with(false, true), None);
        assert_eq!(
            with(true, false),
            Some(Action::OpenLink {
                url: url.to_owned(),
                external: false
            })
        );
        assert_eq!(
            with(true, true),
            Some(Action::OpenLink {
                url: url.to_owned(),
                external: true
            })
        );
    }

    /// テストで選んだときの画面の様子（4 行・10 桁）。
    const AT: ScreenAt = ScreenAt {
        scroll: 0,
        size: (4, 10),
        moves: 0,
    };

    #[test]
    fn 選んだときと画面の様子が違えば_選んだ所を外す() {
        let selection = Selection {
            anchor: (0, 0),
            head: (1, 3),
            whole: false,
            at: AT,
        };
        assert!(selection.fits(Some(AT)));
        // 枠の大きさが変わった（列の数が減って、古います目は画面の外になりうる）
        assert!(!selection.fits(Some(ScreenAt { size: (4, 6), ..AT })));
        // 出力で画面が流れた・⌘K で消した
        assert!(!selection.fits(Some(ScreenAt { moves: 1, ..AT })));
        // 上へ送る位置が変わった・ターミナルが無くなった
        assert!(!selection.fits(Some(ScreenAt { scroll: 2, ..AT })));
        assert!(!selection.fits(None));
    }

    #[test]
    fn copy_を受けたら_macos_ではコピーし_ほかの_os_では_ctrl_c_をシェルに送る() {
        let text = || Some("選んだ文".to_owned());
        assert_eq!(
            copy_action(true, text),
            CopyAction::Copy("選んだ文".to_owned())
        );
        // 選んでいない ⌘C は何もしない
        assert_eq!(copy_action(true, || None), CopyAction::Nothing);
        // macOS 以外の Ctrl+C（egui は Copy だけにする）は、選んでいてもシェルを止める
        assert_eq!(copy_action(false, text), CopyAction::Interrupt);
        assert_eq!(copy_action(false, || None), CopyAction::Interrupt);
    }

    #[test]
    fn 全角の字の右半分から選び始めたら_その字に寄せる() {
        let mut parser = crate::terminal::new_parser(1, 10, 0);
        parser.process("a漢b".as_bytes());
        assert_eq!(wide_start(parser.screen(), (0, 2)), (0, 1));
        assert_eq!(wide_start(parser.screen(), (0, 1)), (0, 1));
        assert_eq!(wide_start(parser.screen(), (0, 3)), (0, 3));
    }

    #[test]
    fn 選んだ所は_行をまたぐと始めの行は右端まで_終わりの行は頭から塗る() {
        let selection = Selection {
            anchor: (2, 3),
            head: (0, 5),
            whole: false,
            at: AT,
        };
        assert_eq!(selection.ordered(), ((0, 5), (2, 3)));
        assert_eq!(selection.rows(10), vec![(0, 5, 10), (1, 0, 10), (2, 0, 4)]);
        // 1 行の中なら、その間だけ。押しただけ（同じます目）は選んでいない
        let one = Selection {
            anchor: (1, 2),
            head: (1, 6),
            whole: false,
            at: AT,
        };
        assert_eq!(one.rows(10), vec![(1, 2, 7)]);
        assert!(!one.is_empty());
        assert!(
            Selection {
                anchor: (1, 2),
                head: (1, 2),
                whole: false,
                at: AT,
            }
            .is_empty()
        );
    }

    #[test]
    fn 選んだ文は_折り返した行をつなぎ_終わりの空白を除く() {
        let mut parser = crate::terminal::new_parser(4, 10, 0);
        // 1 行目は 10 桁で折り返す。3 行目は短い行
        parser.process(b"$ echo abcdefgh\r\nok   \r\nnext");
        let text = |anchor, head| {
            Selection {
                anchor,
                head,
                whole: false,
                at: AT,
            }
            .text(parser.screen())
        };
        assert_eq!(text((0, 2), (1, 4)), "echo abcdefgh");
        assert_eq!(text((0, 0), (2, 9)), "$ echo abcdefgh\nok");
        assert_eq!(text((3, 0), (3, 3)), "next");
        // 行ごとに終わりの空白を除く（「ok   」の後ろの空白も、画面の右の空きも入れない）
        assert_eq!(text((2, 0), (3, 9)), "ok\nnext");
    }

    #[test]
    fn 画面の外の点は端のます目に寄せる() {
        let rect = Rect::from_min_size(egui::pos2(10.0, 20.0), Vec2::new(100.0, 40.0));
        let cell = Vec2::new(10.0, 20.0);
        assert_eq!(cell_at(egui::pos2(35.0, 45.0), rect, cell, (2, 10)), (1, 2));
        assert_eq!(cell_at(egui::pos2(0.0, 0.0), rect, cell, (2, 10)), (0, 0));
        assert_eq!(
            cell_at(egui::pos2(500.0, 500.0), rect, cell, (2, 10)),
            (1, 9)
        );
    }

    #[test]
    fn ほかの_os_の_ctrl_はコマンドとみなさず_url_を開かない() {
        // Modifiers::COMMAND はほかの OS では Ctrl。mac_cmd が無ければ開かない
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        assert_eq!(link_action("https://example.com", ctrl), None);
    }

    #[test]
    fn 画面がキーを持てば覚え_離れれば持っていないことにする() {
        use std::cell::Cell;
        use std::rc::Rc;
        let focus = Rc::new(Cell::new(true));
        let seen = Rc::new(Cell::new(None));
        let (focus_in, seen_in) = (focus.clone(), seen.clone());
        let mut harness = egui_kittest::Harness::builder().build_ui(move |ui| {
            let (_, response) =
                ui.allocate_exact_size(egui::vec2(100.0, 40.0), egui::Sense::click());
            if focus_in.get() {
                response.request_focus();
            } else {
                response.surrender_focus();
            }
            seen_in.set(Some(track_focus(ui.ctx(), &response)));
        });
        harness.run_steps(3);
        assert_eq!(seen.get(), Some(true));
        assert!(has_focus(&harness.ctx));
        focus.set(false);
        harness.run_steps(3);
        assert_eq!(seen.get(), Some(false));
        assert!(!has_focus(&harness.ctx));
    }

    #[test]
    fn コマンド_k_は修飾キーがちょうど一致するときだけ受け取り_ほかはシェルに渡す() {
        let key = |modifiers: egui::Modifiers, pressed: bool| egui::Event::Key {
            key: egui::Key::K,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        let cmd = egui::Modifiers {
            mac_cmd: true,
            command: true,
            ..Default::default()
        };
        let take = |events: Vec<egui::Event>| {
            let ctx = egui::Context::default();
            let mut taken = (false, 0);
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let pressed = ui.input_mut(take_clear_key);
                    taken = (pressed, ui.input(|input| input.events.len()));
                },
            );
            output.textures_delta.clear();
            taken
        };
        // ⌘K は受け取り、押したときと離したときの両方を取り除く
        assert_eq!(take(vec![key(cmd, true), key(cmd, false)]), (true, 0));
        // ⌘⇧K・⌘⌥K・ほかの OS の Ctrl+K は受け取らない（Ctrl+K はシェルに渡る）
        for other in [
            egui::Modifiers { shift: true, ..cmd },
            egui::Modifiers { alt: true, ..cmd },
            egui::Modifiers {
                ctrl: true,
                command: true,
                ..Default::default()
            },
        ] {
            assert_eq!(take(vec![key(other, true)]), (false, 1));
        }
    }

    #[test]
    fn 太字の基本の色を反転すると地が明るい色になり_薄い字は字の色だけを薄くする() {
        let mut parser = crate::terminal::new_parser(1, 10, 0);
        parser.process(b"\x1b[1;7;32mA\x1b[0m\x1b[2;48;5;196mB\x1b[0m\x1b[7mC");
        let colors = |col| {
            cell_colors(&crate::terminal::CellStyle::of(
                parser.screen().cell(0, col).unwrap(),
            ))
        };
        let rgb = |(red, green, blue)| Color32::from_rgb(red, green, blue);
        // 太字の緑（2）は明るい緑（10）にしてから入れ替える（xterm.js と同じ。前は入れ替えたあとに字を明るくしていた）
        assert_eq!(
            colors(0),
            (theme::BG_PANEL, rgb(crate::terminal::palette(10)))
        );
        // 薄い字は字の色だけ薄く、地は元の色のまま
        assert_eq!(
            colors(1),
            (
                theme::TEXT_PRIMARY.gamma_multiply(crate::terminal::DIM_ALPHA),
                rgb(crate::terminal::palette(196))
            )
        );
        // 既定の色の反転は、Mac の既定の字と地を入れ替える
        assert_eq!(colors(2), (theme::BG_PANEL, theme::TEXT_PRIMARY));
    }

    /// 本物のシェル 1 つと、その画面だけを出す枠（800×400）。
    #[cfg(unix)]
    struct Shown {
        harness: egui_kittest::Harness<'static>,
        terminals: Terminals,
        id: String,
        _dir: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl Shown {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let terminals = Terminals::default();
            let id = terminals.open("ch", dir.path(), 24, 80).unwrap();
            let texts = Texts {
                new_terminal: String::new(),
                add_tab: String::new(),
                close: String::new(),
                empty: String::new(),
                exited: String::new(),
                link_tip: "{url}".into(),
                send_selection: String::new(),
                bell: String::new(),
            };
            let (shared, shown) = (terminals.clone(), id.clone());
            let mut installed = false;
            let mut harness = egui_kittest::Harness::builder()
                .with_size(egui::vec2(800.0, 400.0))
                .with_step_dt(1.0 / 60.0)
                .build_ui(move |ui| {
                    if !installed {
                        crate::fonts::install(ui.ctx());
                        installed = true;
                        return;
                    }
                    screen(ui, &shared, &shown, &texts);
                });
            harness.run_steps(3);
            let mut shown = Self {
                harness,
                terminals,
                id,
                _dir: dir,
            };
            // 制御文字も見える形で書き戻すプログラムを動かし、画面を空にする
            shown.terminals.write(&shown.id, b"stty -echo; cat -v\r");
            std::thread::sleep(std::time::Duration::from_millis(400));
            shown.output("\x1b[H\x1b[2J");
            shown.click(egui::pos2(300.0, 300.0), 1);
            shown
        }

        fn output(&mut self, text: &str) {
            self.terminals.received(&self.id, text.as_bytes());
            self.harness.run_steps(2);
        }

        fn send(&mut self, event: egui::Event) {
            self.harness.event(event);
            self.harness.run_steps(1);
        }

        fn button(&mut self, pos: egui::Pos2, pressed: bool) {
            self.send(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }

        fn click(&mut self, pos: egui::Pos2, times: usize) {
            self.send(egui::Event::PointerMoved(pos));
            for _ in 0..times {
                self.button(pos, true);
                self.button(pos, false);
            }
        }

        /// ます目の真ん中の位置。
        fn at(&self, row: u16, col: u16) -> egui::Pos2 {
            let font = FontId::monospace(FONT_SIZE);
            let cell = self.harness.ctx.fonts_mut(|fonts| {
                Vec2::new(fonts.glyph_width(&font, 'M'), fonts.row_height(&font))
            });
            // 枠の内側の余白の分を足す
            let origin = egui::pos2(8.0, 8.0);
            origin
                + Vec2::new(
                    (f32::from(col) + 0.5) * cell.x,
                    (f32::from(row) + 0.5) * cell.y,
                )
        }

        fn key(&mut self, key: egui::Key) {
            self.send(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }

        /// `cat` が書き戻した物に `text` が出るまで待つ。
        fn wait(&mut self, text: &str) {
            for _ in 0..100 {
                if self.contents().contains(text) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("{text:?} が出ない: {:?}", self.contents());
        }

        fn contents(&self) -> String {
            self.terminals
                .with(&self.id, |terminal| terminal.parser.screen().contents())
                .unwrap()
        }

        fn selected(&self) -> Option<String> {
            selected_text(&self.harness.ctx, &self.terminals, &self.id)
        }
    }

    #[cfg(unix)]
    #[test]
    fn 日本語を変換でき_決まった文だけをシェルに送る() {
        let mut shown = Shown::new();
        let ime = |shown: &Shown| shown.harness.output().platform_output.ime;
        let before = ime(&shown).expect("変換できると伝える");
        assert_eq!(before.purpose, egui::IMEPurpose::Terminal);
        shown.output("\x1b[3;5H");
        // 変換の候補を出す位置は、カーソルについていく
        let after = ime(&shown).unwrap().cursor_rect;
        assert!(after.min.y > before.cursor_rect.min.y && after.min.x > before.cursor_rect.min.x);
        shown.send(egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "にほん".into(),
            active_range_chars: Some(0..3),
        }));
        // 変換中の Enter と矢印は、シェルに送らない
        shown.key(egui::Key::ArrowDown);
        shown.key(egui::Key::Enter);
        shown.send(egui::Event::Ime(egui::ImeEvent::Preedit {
            text: String::new(),
            active_range_chars: None,
        }));
        shown.send(egui::Event::Ime(egui::ImeEvent::Commit("abc日本".into())));
        shown.key(egui::Key::Enter);
        // `cat -v` は ASCII のほかの字を `M-…` と書くので、ASCII の所だけを見る
        shown.wait("abcM-");
        assert!(!shown.contents().contains("^["));
        shown.terminals.close(&shown.id);
    }

    #[cfg(unix)]
    #[test]
    fn 二回押すと単語を_三回押すと行を選ぶ() {
        let mut shown = Shown::new();
        shown.output("open src/main.rs (日本語 x)\r\n");
        // フォーカスを取るために押した分を、続けて押した数に入れない
        shown.harness.run_steps(60);
        let pos = shown.at(0, 8);
        shown.click(pos, 2);
        assert_eq!(shown.selected().as_deref(), Some("src/main.rs"));
        shown.button(pos, true);
        shown.button(pos, false);
        assert_eq!(
            shown.selected().as_deref(),
            Some("open src/main.rs (日本語 x)")
        );
        shown.harness.run_steps(60);
        shown.click(shown.at(5, 3), 1);
        assert_eq!(shown.selected(), None);
        shown.terminals.close(&shown.id);
    }

    #[cfg(unix)]
    #[test]
    fn マウスを使うプログラムには_押した所とホイールを送る() {
        let mut shown = Shown::new();
        shown.output("\x1b[?1002h\x1b[?1006h");
        let (from, to) = (shown.at(1, 2), shown.at(1, 5));
        shown.send(egui::Event::PointerMoved(from));
        shown.button(from, true);
        shown.send(egui::Event::PointerMoved(to));
        shown.button(to, false);
        // 選択はしない
        assert_eq!(shown.selected(), None);
        shown.send(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
        shown.harness.run_steps(20);
        shown.key(egui::Key::Enter);
        shown.wait("^[[<0;3;2M^[[<32;6;2M^[[<0;6;2m^[[<65;6;2M");
        shown.terminals.close(&shown.id);
    }

    #[cfg(unix)]
    #[test]
    fn 別の画面では_ホイールで矢印を送る() {
        let mut shown = Shown::new();
        shown.output("\x1b[?1049h");
        shown.send(egui::Event::PointerMoved(shown.at(3, 3)));
        shown.send(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        });
        shown.harness.run_steps(20);
        shown.key(egui::Key::Enter);
        shown.wait("^[[B");
        shown.terminals.close(&shown.id);
    }

    #[test]
    fn 単語は折り返しをまたいで選び_区切りの字と空白で止める() {
        let mut parser = crate::terminal::new_parser(3, 10, 0);
        parser.process("ab --long-option=x \"漢字\"".as_bytes());
        let screen = parser.screen();
        assert_eq!(word_at(screen, (0, 5)), Some(((0, 3), (1, 7))));
        assert_eq!(word_at(screen, (1, 0)), Some(((0, 3), (1, 7))));
        assert_eq!(word_at(screen, (0, 2)), None);
        // 全角の字は右半分まで選ぶ（区切りの字は、その 1 字）
        assert_eq!(word_at(screen, (2, 1)), Some(((2, 0), (2, 3))));
        assert_eq!(word_at(screen, (1, 9)), Some(((1, 9), (1, 9))));
        assert_eq!(line_at(screen, 1), ((0, 0), (2, 9)));
    }

    /// 見た目を目で確かめるための絵（`TERMINAL_SHOT` にファイルの名前を入れたときだけ書く）。
    #[cfg(unix)]
    #[test]
    #[ignore = "目で確かめるための絵を書く"]
    fn 絵を書く() {
        let Ok(path) = std::env::var("TERMINAL_SHOT") else {
            return;
        };
        let mut shown = Shown::new();
        shown.output(
            "\x1b[H|0123456789012345678901234567|\r\n|日本語の列が、ずれないぞ!?ok|\r\n|①②→✓★…※×\x1b[4m下線\x1b[0m\x1b[41m背景\x1b[42mab\x1b[0m       |\r\n┌────────┬─────────┐\r\n│日本語  │\x1b[7m反転\x1b[0m     │\r\n└────────┴─────────┘\r\n$ ",
        );
        shown.send(egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "日本語を変換している".into(),
            active_range_chars: Some(0..4),
        }));
        shown.harness.render().unwrap().save(path).unwrap();
    }
}
