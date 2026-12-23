//! いま画面で選んでいる字の控え（一部だけの引用）。`app` の子のモジュールです。
//!
//! egui は、字を選び終えたときに `OutputCommand::TextSelectionSettled` で選んだ字を知らせます（クリップボードには触らない。
//! X11 と Wayland の中クリックの貼り付けのための口で、macOS では OS に何も書かない）。知らせに来るのは字だけなので、どの行の
//! 字かは、選び始めたときと終えたときにポインタの下にあった行で決めます。
//!
//! - 引用に使うのは、選び始めた行と終えた行が同じで、その行を引用したときだけです。短い字は多くの行に含まれるので、字を含むか
//!   だけでは決めません。訳文の上は、行とは別の物とみなします（訳文にも原文にもある字を、原文の字と取り違えない）。
//! - 入力欄の中を選んだときも、同じ知らせが来ます。欄にキーを置いたまま投稿の字を選べるので、キーの場所ではなく、知らせを
//!   出した部品で分けます（[`Settled`]）。
//! - 1 回押しただけのように選択の長さが 0 でも、egui は押した段落の全部を知らせます。選んだ色が描かれたかを見て外します。
//! - 選択は、引用のボタンを押し込んだ瞬間に消えます。右クリックでも、選んだ字の色は消えます。押してから離すまで
//!   （と、押して開いたその行のメニューが出ている間）は控えを残し、終わったら捨てます。Esc・よそを押す・画面から外れるなど、
//!   ほかのわけで選択が消えたら、控えも捨てます。

use super::*;
use egui::text_selection::LabelSelectionState;

/// 字を選べる行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    /// チャンネルかスレッドの列の投稿。
    Post(PostSpot),
    /// 1 対 1 の会話の行（エージェントの画面の番号・行の位置・書いた時刻）。
    Entry(u64, usize, u64),
    /// 訳文の上。どの行の物でもないので、全体の引用になる。
    Translated,
}

/// 選び終えた字を受け取る口。
///
/// 知らせは、入力欄なら欄を描くときに、描いた字（投稿・返事）ならフレームの終わりの `LabelSelectionState` の処理で出ます。
/// その処理のすぐ前に動く `on_end_pass` の口で、それまでに出た知らせの数を控え、あとに出た物だけを使います。
#[derive(Default)]
struct Settled {
    /// 描いた字の選択を知らせる前までに出ていた、知らせの数。
    before: usize,
    /// 描いた字の選択の知らせ（色が描かれたかは、まだ見ていない）。
    reported: Option<String>,
    /// 選び終えた字。選択の長さが 0 なら中が `None`。
    text: Option<Option<String>>,
}

impl Settled {
    fn install(ctx: &egui::Context) {
        if ctx.plugin_opt::<Self>().is_some() {
            return;
        }
        ctx.add_plugin(Self::default());
        let mark = |ui: &mut Ui| {
            let count = ui.output(|output| output.commands.len());
            ui.plugin::<Self>().lock().before = count;
        };
        ctx.on_end_pass("settled_selection_mark", std::sync::Arc::new(mark));
    }
}

impl egui::Plugin for Settled {
    fn debug_name(&self) -> &'static str {
        "settled_selection"
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let reported = ui.output(|output| {
            let commands = output.commands.iter().skip(self.before);
            commands.rev().find_map(|command| match command {
                egui::OutputCommand::TextSelectionSettled(text) => Some(text.clone()),
                _ => None,
            })
        });
        if reported.is_some() {
            self.reported = reported;
        }
    }

    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        let Some(text) = self.reported.take() else {
            return;
        };
        let row = ctx
            .data(|data| data.get_temp::<Trail>(trail_id()))
            .and_then(|trail| trail.row);
        let color = ctx.global_style().visuals.selection.bg_fill;
        let lit = row.is_some_and(|row| {
            let mut shapes = output.shapes.iter();
            shapes.any(|clipped| selection_in(&clipped.shape, row, color))
        });
        self.text = Some(lit.then_some(text));
    }
}

/// `shape` の字のうち、`row` の中に、選んだ色 `color` の地が描かれているか。
fn selection_in(shape: &egui::Shape, row: Rect, color: Color32) -> bool {
    match shape {
        egui::Shape::Vec(shapes) => shapes.iter().any(|shape| selection_in(shape, row, color)),
        egui::Shape::Text(text) => text.galley.rows.iter().any(|placed| {
            let origin = text.pos + placed.pos.to_vec2();
            let mut vertices = placed.row.visuals.mesh.vertices.iter();
            vertices
                .any(|vertex| vertex.color == color && row.contains(origin + vertex.pos.to_vec2()))
        }),
        _ => false,
    }
}

/// 主ボタンを押してから離すまでに、ポインタの下にあった行。
#[derive(Clone, Default)]
struct Trail {
    first: Option<Owner>,
    last: Option<Owner>,
    /// `last` の行の枠。
    row: Option<Rect>,
}

fn trail_id() -> egui::Id {
    egui::Id::unique("picked_trail")
}

/// ポインタが訳文の上にあったフレーム（`cumulative_pass_nr`）。
fn translated_id() -> egui::Id {
    egui::Id::unique("picked_translated")
}

/// 訳文 `rect` を描いたあと、その行の `watch` より前に呼びます。
pub(super) fn watch_translated(ui: &Ui, rect: Rect) {
    if ui.is_visible() && ui.rect_contains_pointer(rect) {
        let pass = ui.cumulative_pass_nr();
        ui.data_mut(|data| data.insert_temp(translated_id(), pass));
    }
}

/// 行 `rect` を描いたあとに呼び、字を選んでいる行を控えます。
pub(super) fn watch(ui: &Ui, rect: Rect, owner: impl FnOnce() -> Owner) {
    let (pressed, held) = ui.input(|input| {
        let pointer = &input.pointer;
        // Shift を押しながら押すと、前の選択を伸ばす。始めた行は変わらない。
        let pressed = pointer.primary_pressed() && !input.modifiers.shift;
        (
            pressed,
            pointer.primary_down() || pointer.primary_released(),
        )
    });
    if !(pressed || held) || !ui.is_visible() || !ui.rect_contains_pointer(rect) {
        return;
    }
    let pass = ui.cumulative_pass_nr();
    let translated = ui.data(|data| data.get_temp::<u64>(translated_id())) == Some(pass);
    let owner = if translated {
        Owner::Translated
    } else {
        owner()
    };
    ui.data_mut(|data| {
        let trail = data.get_temp_mut_or_default::<Trail>(trail_id());
        if pressed {
            trail.first = Some(owner.clone());
        }
        trail.last = Some(owner);
        trail.row = Some(rect);
    });
}

/// 選んでいる字と、その行。
#[derive(Default)]
pub(super) struct Picked {
    now: Option<(Owner, String)>,
    /// ボタンを押したので、選択は終わる（押した物を受けるまで残している）。
    leaving: bool,
}

impl Picked {
    /// フレームの初めに、行を描く前に呼びます。`entry_menu` は、行の右クリックのメニューを出している（次のフレームから出す）
    /// 1 対 1 のエージェントの画面の番号。
    pub(super) fn begin(&mut self, ctx: &egui::Context, entry_menu: Option<u64>) {
        Settled::install(ctx);
        // 右ボタンでも、egui は選んだ字の色を畳む（選択は長さ 0 で残る）ので、どのボタンでも選択の終わりとみなす。
        let (pressed, begins, busy) = ctx.input(|input| {
            let pointer = &input.pointer;
            let begins = pointer.primary_pressed() && !input.modifiers.shift;
            let busy = pointer.any_down() || pointer.any_released();
            (pointer.any_pressed(), begins, busy)
        });
        // 前のフレームで選び終えた分。押し始めの控え（下で消す）より先に見る。
        let settled = ctx.plugin::<Settled>().lock().text.take();
        if let Some(text) = settled {
            let trail = ctx.data(|data| data.get_temp::<Trail>(trail_id()));
            let owner = trail.and_then(|trail| {
                let first = trail.first?;
                (trail.last.as_ref() == Some(&first)).then_some(first)
            });
            self.now = owner.zip(text);
            self.leaving = false;
        }
        if pressed {
            self.leaving = true;
        }
        if begins {
            ctx.data_mut(|data| data.insert_temp(trail_id(), Trail::default()));
            // 前の選択（長さ 0 の物も）が残っていると、選び直しても egui は知らせない。押した所から新しく選ぶので、前の選択は
            // どのみち終わる。Shift で伸ばしたときは消せず、知らせも来ないので、全体の引用になる。
            ctx.plugin::<LabelSelectionState>().lock().clear_selection();
        }
        let gone = if self.leaving {
            !busy && !self.menu_open(ctx, entry_menu)
        } else {
            !ctx.plugin::<LabelSelectionState>().lock().has_selection()
        };
        if gone {
            self.forget();
        }
    }

    /// 選んだ字のある行のメニュー（帯の「…」・右クリック）が開いているか。ほかのメニューを開いたときは残さない。
    fn menu_open(&self, ctx: &egui::Context, entry_menu: Option<u64>) -> bool {
        match &self.now {
            Some((Owner::Post(spot), _)) => {
                let open = ctx.data(|data| data.get_temp::<PostSpot>(open_post_menu_id()));
                egui::Popup::is_any_open(ctx) && open.as_ref() == Some(spot)
            }
            Some((Owner::Entry(agent, ..), _)) => entry_menu == Some(*agent),
            Some((Owner::Translated, _)) | None => false,
        }
    }

    /// 控えを捨てます。
    pub(super) fn forget(&mut self) {
        self.now = None;
        self.leaving = false;
    }

    /// 行 `owner` の中で選んでいる所。`text` は行の元の文、`plain` は Markdown にせずに出す文か。選んでいない・ほかの行の字・
    /// 行の全部・翻訳した文なら `None`（全体の引用にする）。
    pub(super) fn part(&self, owner: &Owner, text: &str, plain: bool) -> Option<Part> {
        let (picked_in, picked) = self.now.as_ref()?;
        if picked_in != owner {
            return None;
        }
        Part::find(&crate::part::shown(text, plain), picked)
    }
}
