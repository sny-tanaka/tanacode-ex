//! ダイアログの枠。正本は `docs/design/system/components/` の Dialog と DialogConfirm です。
//!
//! ダイアログはすべてモーダルにし、後ろに `SCRIM` を敷きます。幅は 4 段（小 360・中 440・大 560・特大 760）だけです。
//! 見出し（高さ 48）と下の帯（決定はいちばん右）は止め、本文が長いときは本文だけスクロールします。
//! 閉じるだけのキャンセルは置かず、右上の ×（Esc）で閉じます。外を押して閉じるのは、入力が変わっていないときだけです。

use crate::fx;
use crate::icons::{
    ButtonStyle, DialogButton, DialogChoice, DialogFooter, Icon, IconSize, icon_button,
};
use crate::overlay::appear;
use crate::prose::Prose;
use crate::theme;
use crate::tokens::{self, TextRole};
use eframe::egui::{
    self, Align2, Frame, Id, Key, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui,
    UiBuilder, Vec2,
};

/// 見出しの下と、下の帯の上に引く線の太さ。
const LINE: f32 = 1.0;
/// 見出しの帯の高さ（下の線を除く）。
const HEADER_HEIGHT: f32 = tokens::BAR_HEADER;
/// 下の帯の高さ（上の線と内側 12×2 とボタン 32）。本文の高さの上限を決めるのに使う。
const FOOTER_HEIGHT: f32 = LINE + tokens::SP_12 * 2.0 + tokens::CTL_MD;
/// ダイアログの高さの上限（窓の高さに対する割合）。
const MAX_HEIGHT_RATIO: f32 = 0.8;
/// 出るときに下から上がる長さ。
const RISE: f32 = 8.0;
/// 段の印の 1 本の大きさ。
const STEP_BAR: Vec2 = Vec2::new(16.0, 3.0);

/// ダイアログの幅の段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogSize {
    /// 確認（360）。
    Small,
    /// フォーム（440）。
    Medium,
    /// 段のあるフォーム・一覧から選ぶ・メンバー・スタンプ・⌘P（560）。
    Large,
    /// 設定の窓（760×560）。
    ExtraLarge,
}

impl DialogSize {
    pub(crate) fn width(self) -> f32 {
        match self {
            Self::Small => tokens::DLG_SM,
            Self::Medium => tokens::DLG_MD,
            Self::Large => tokens::DLG_LG,
            Self::ExtraLarge => tokens::DLG_XL,
        }
    }

    /// 本文の内側の左右と上下。
    fn body_margin(self) -> f32 {
        match self {
            Self::ExtraLarge => tokens::SP_24,
            _ => tokens::SP_16,
        }
    }
}

/// ダイアログを閉じる理由があったか（× ・Esc・外を押した）。
pub(crate) struct DialogResponse<R> {
    pub(crate) inner: R,
    pub(crate) close: bool,
    /// Esc で閉じた（押し間違えやすいので、書きかけのあるダイアログは次に開いたときに戻す）。
    pub(crate) escaped: bool,
}

/// 同じ描画の中で、入力欄からダイアログへ伝えること。描画の番号を持たせ、前の描画の物は使わない。
#[derive(Clone, Copy)]
enum FieldNote {
    /// 開いた直後なので、最初の入力欄がフォーカスを受け取る。
    WantsFocus,
    /// 複数行の欄がある（Enter は改行）。
    Multiline,
    /// 検索・その場の名前の欄が Enter を使った。
    EnterUsed,
}

fn note_id(note: FieldNote) -> Id {
    Id::unique(("dialog_field", note as u8))
}

fn set_note(ctx: &egui::Context, note: FieldNote) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.insert_temp(note_id(note), pass));
}

fn take_note(ctx: &egui::Context, note: FieldNote) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.remove_temp::<u64>(note_id(note))) == Some(pass)
}

/// 入力欄（`widgets::TextField`）を描いたら呼びます。`own_enter` は、Enter を自分で使う欄か。
pub(crate) fn field_drawn(response: &egui::Response, multiline: bool, own_enter: bool) {
    let ctx = &response.ctx;
    if response.enabled() && take_note(ctx, FieldNote::WantsFocus) {
        response.request_focus();
    }
    if multiline {
        set_note(ctx, FieldNote::Multiline);
    }
    if own_enter && response.lost_focus() {
        set_note(ctx, FieldNote::EnterUsed);
    }
}

/// ダイアログ 1 枚。`show` の中で `DialogUi::body` と `DialogUi::footer` を順に呼びます。
pub(crate) struct Dialog<'a> {
    id: Id,
    size: DialogSize,
    header: Option<(Icon, &'a str)>,
    close_label: &'a str,
    dirty: bool,
    steps: Option<(usize, usize)>,
    focus_close: bool,
    without_close: bool,
}

impl<'a> Dialog<'a> {
    pub(crate) fn new(
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        size: DialogSize,
        icon: Icon,
        title: &'a str,
        close_label: &'a str,
    ) -> Self {
        Self {
            id: Id::unique(("dialog", id_salt)),
            size,
            header: Some((icon, title)),
            close_label,
            dirty: false,
            steps: None,
            focus_close: false,
            without_close: false,
        }
    }

    /// 見出しの無いダイアログ（⌘P。検索欄が頭）。
    pub(crate) fn headless(
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        size: DialogSize,
    ) -> Self {
        Self {
            id: Id::unique(("dialog", id_salt)),
            size,
            header: None,
            close_label: "",
            dirty: false,
            steps: None,
            focus_close: false,
            without_close: false,
        }
    }

    /// 入力が変わっているか。変わっていれば、外を押しても閉じません。
    pub(crate) fn dirty(mut self, dirty: bool) -> Self {
        self.dirty = dirty;
        self
    }

    /// 段のあるフォームの今の段（0 から）と段の数。見出しの右（× の左）に印を出します。
    pub(crate) fn steps(mut self, current: usize, count: usize) -> Self {
        self.steps = Some((current, count));
        self
    }

    /// 開いた直後のフォーカスを × に置きます（危ない決定の確認で、Enter の押し間違いで消さない）。
    pub(crate) fn focus_close(mut self) -> Self {
        self.focus_close = true;
        self
    }

    /// × を出しません（閉じても続けられないとき）。
    pub(crate) fn without_close(mut self) -> Self {
        self.without_close = true;
        self
    }

    pub(crate) fn show<R>(
        self,
        ctx: &egui::Context,
        content: impl FnOnce(&mut DialogUi<'_>) -> R,
    ) -> DialogResponse<R> {
        let opened = appear(ctx, self.id, tokens::DUR_SLOW);
        // `ease_out(0)` は計算の誤差で 0 にならないので、動きを付ける前の値で見る。
        let first = opened == 0.0;
        let t = fx::ease_out(opened);
        let area = egui::Modal::default_area(self.id)
            .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, RISE * (1.0 - t)));
        let frame = Frame::new()
            .fill(theme::BG_SURFACE)
            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
            .corner_radius(tokens::radius(tokens::R_MD))
            .shadow(tokens::SHADOW_DIALOG)
            .inner_margin(Margin::ZERO);
        let max_height = ctx.content_rect().height() * MAX_HEIGHT_RATIO;
        let size = self.size;
        let waits_focus = self.id.with("waits_focus");
        if first {
            ctx.data_mut(|data| data.insert_temp(waits_focus, true));
        }
        let modal = egui::Modal::new(self.id)
            .area(area)
            .backdrop_color(tokens::SCRIM.gamma_multiply(t))
            .frame(frame)
            .show(ctx, |ui| {
                ui.multiply_opacity(t);
                ui.set_width(size.width());
                // 大きさを測るだけの描画では、部品が無効でフォーカスを受け取れない。使える最初の描画まで待つ。
                let opening = ui.is_enabled()
                    && ctx.data_mut(|data| data.remove_temp::<bool>(waits_focus).is_some());
                // 設定のウィンドウは、開いただけで欄に書き込める形にしない。
                if opening
                    && self.header.is_some()
                    && !self.focus_close
                    && size != DialogSize::ExtraLarge
                {
                    set_note(ctx, FieldNote::WantsFocus);
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut closed = false;
                let mut header_height = 0.0;
                let top = ui.cursor().top();
                if let Some((icon, title)) = self.header {
                    closed = header(
                        ui,
                        icon,
                        title,
                        (!self.without_close).then_some(self.close_label),
                        self.steps,
                        self.focus_close && opening,
                    );
                    header_height = HEADER_HEIGHT + LINE;
                }
                let body_max = if size == DialogSize::ExtraLarge {
                    tokens::DLG_XL_HEIGHT - header_height
                } else {
                    (max_height - header_height - FOOTER_HEIGHT).max(120.0)
                };
                let mut parts = DialogUi {
                    ui,
                    size,
                    body_max,
                    below_header: top + header_height,
                    first,
                };
                let inner = content(&mut parts);
                (inner, closed)
            });
        let escape = modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        let outside = modal.backdrop_response.clicked() && !self.dirty;
        let (inner, closed) = modal.inner;
        DialogResponse {
            inner,
            close: closed || escape || outside || modal.response.should_close(),
            escaped: escape,
        }
    }
}

/// ダイアログの中身を描く所。本文と下の帯を順に描きます。
pub(crate) struct DialogUi<'u> {
    ui: &'u mut Ui,
    size: DialogSize,
    body_max: f32,
    /// 見出しと下の線のすぐ下（見出しが無ければダイアログの上端）。
    below_header: f32,
    /// 開いた最初の描画か（ダイアログを開いた Enter で、そのまま決定しない）。
    first: bool,
}

/// 本文の下端に重ねる、面の色へ薄める帯の高さ。
const BOTTOM_FADE: f32 = tokens::SP_32;
/// 下に隠れた中身がこれより多いときだけ薄める（スクロールの端数の誤差で出さないため）。
const HIDDEN_BELOW_MIN: f32 = 1.0;

/// `view`（本文の見えている所）の下端を、透明から面の色（`BG_SURFACE`）へ縦に薄めます。
fn paint_bottom_fade(ui: &Ui, view: egui::Rect) {
    let rect = egui::Rect::from_min_max(
        egui::pos2(view.left(), view.bottom() - BOTTOM_FADE),
        view.right_bottom(),
    );
    let clear = theme::BG_SURFACE.gamma_multiply(0.0);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), clear);
    mesh.colored_vertex(rect.right_top(), clear);
    mesh.colored_vertex(rect.left_bottom(), theme::BG_SURFACE);
    mesh.colored_vertex(rect.right_bottom(), theme::BG_SURFACE);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    ui.painter().add(egui::Shape::mesh(mesh));
}

impl DialogUi<'_> {
    /// 本文（内側 16、長いときは本文だけスクロール）。下にまだ中身があるときは、下端を面の色へ薄めて、
    /// スクロールできることを示します（最後の行が半端に切れて見えないように）。
    pub(crate) fn body<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        let margin = self.size.body_margin();
        let output = egui::ScrollArea::vertical()
            .id_salt("dialog_body")
            .max_height(self.body_max)
            .auto_shrink([false, true])
            .show(self.ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::same(margin as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
                        add(ui)
                    })
                    .inner
            });
        let view = output.inner_rect;
        let hidden_below = output.content_size.y - output.state.clamped_offset().y - view.height();
        if hidden_below > HIDDEN_BELOW_MIN {
            paint_bottom_fade(self.ui, view);
        }
        output.inner
    }

    /// 本文の場所をそのまま渡します（設定の窓のように、中で左右に分けてそれぞれスクロールするとき）。
    /// 高さは特大なら 560 から見出しを除いた分、ほかは上限までです。
    pub(crate) fn fixed<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        // 見出しは × を置いた所までしか次の位置を進めないので、線の下まで送る（送らないと、中身が線に重なる）。
        // `body` は内側の余白で重ならず、今の見た目に合わせてあるので、ここだけで送る。
        let gap = self.below_header - self.ui.cursor().top();
        if gap > 0.0 {
            self.ui.add_space(gap);
        }
        let size = Vec2::new(self.ui.available_width(), self.body_max);
        let (rect, _) = self.ui.allocate_exact_size(size, Sense::hover());
        let mut child = self.ui.new_child(UiBuilder::new().max_rect(rect));
        child.set_clip_rect(rect.intersect(self.ui.clip_rect()));
        add(&mut child)
    }

    /// ⌘Enter か、複数行の欄が無いときの Enter が押されたか。ボタンや選択の欄にフォーカスがあれば、その部品に任せます。
    fn enter_pressed(&self) -> bool {
        let ctx = self.ui.ctx();
        let plain = !take_note(ctx, FieldNote::Multiline) & !take_note(ctx, FieldNote::EnterUsed)
            && ctx.memory(|memory| memory.focused()).is_none();
        if self.first
            || egui::Popup::is_any_open(ctx)
            || ctx.memory(|memory| memory.top_modal_layer()) != Some(self.ui.layer_id())
        {
            return false;
        }
        ctx.input(|input| {
            input.events.iter().any(|event| match event {
                egui::Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } => modifiers.command_only() || plain && modifiers.is_none(),
                _ => false,
            })
        })
    }

    /// 下の帯（上に線・内側 12×16・決定はいちばん右）。⌘Enter と、複数行の欄が無ければ Enter でも決定します。
    pub(crate) fn footer(&mut self, footer: DialogFooter<'_>) -> Option<DialogChoice> {
        let entered = self.enter_pressed() && footer.takes_enter();
        let ui = &mut *self.ui;
        let y = ui.cursor().top();
        ui.painter().hline(
            ui.max_rect().x_range(),
            y + 0.5,
            Stroke::new(1.0, theme::BORDER_STRONG),
        );
        ui.add_space(LINE);
        Frame::new()
            .inner_margin(Margin::symmetric(tokens::SP_16 as i8, tokens::SP_12 as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                footer.show_bare(ui)
            })
            .inner
            .or(entered.then_some(DialogChoice::Confirm))
    }
}

/// 見出しの帯（高さ 48・内側 左 16 右 8・アイコン 18 → 題 15/600 → 段の印 → ×）。× が押されたら真。
/// `close_label` が無ければ × を出しません。
fn header(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    close_label: Option<&str>,
    steps: Option<(usize, usize)>,
    focus_close: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), HEADER_HEIGHT),
        Sense::hover(),
    );
    // 題は絵として描くので、読み上げには見出しの帯の名前として渡す。
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Heading, true, title));
    let center_y = rect.center().y;
    let icon_size = IconSize::Medium.px();
    let left = rect.left() + tokens::SP_16;
    icon.paint(
        ui,
        Pos2::new(left + icon_size / 2.0, center_y),
        IconSize::Medium,
        theme::TEXT_SECONDARY,
    );
    let close_side = ButtonStyle::Ghost.side();
    let close_rect = Rect::from_min_size(
        Pos2::new(
            rect.right() - tokens::SP_8 - close_side,
            center_y - close_side / 2.0,
        ),
        Vec2::splat(close_side),
    );
    // 段の印（16×3 の棒を段の数だけ、済んだ段と今の段は紫）と「1/2」。
    let mut right = close_rect.left() - tokens::SP_12;
    if let Some((current, count)) = steps {
        let painter = ui.painter();
        let text = painter.layout_no_wrap(
            format!("{}/{}", current + 1, count),
            TextRole::MonoSmall.font(),
            theme::TEXT_SECONDARY,
        );
        right -= text.size().x;
        painter.galley(
            Pos2::new(right, center_y - text.size().y / 2.0),
            text,
            theme::TEXT_SECONDARY,
        );
        right -= tokens::SP_8;
        for index in (0..count).rev() {
            let bar = Rect::from_min_size(
                Pos2::new(right - STEP_BAR.x, center_y - STEP_BAR.y / 2.0),
                STEP_BAR,
            );
            let color = if index <= current {
                theme::IDE
            } else {
                theme::BORDER_STRONG
            };
            painter.rect_filled(bar, tokens::R_FULL, color);
            right = bar.left() - tokens::SP_4;
        }
        right -= tokens::SP_8;
    }
    let text_left = left + icon_size + tokens::SP_8;
    let mut job = egui::text::LayoutJob::simple_singleline(
        title.to_owned(),
        TextRole::Title.font(),
        theme::TEXT_HEADING,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - text_left).max(0.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        Pos2::new(text_left, center_y - galley.size().y / 2.0),
        galley,
        theme::TEXT_HEADING,
    );
    let close = close_label.map(|label| {
        ui.scope_builder(UiBuilder::new().max_rect(close_rect), |ui| {
            icon_button(ui, Icon::Close, ButtonStyle::Ghost, label, true)
        })
        .inner
    });
    if let Some(close) = &close {
        // 見出しの × にトーストを重ねない（窓が低く、トーストをダイアログの上の端に重ねて出すとき）。
        crate::toast::keep_out(ui.ctx(), close.rect);
        if focus_close {
            close.request_focus();
        }
    }
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() + 0.5,
        Stroke::new(1.0, theme::BORDER_STRONG),
    );
    ui.add_space(LINE);
    close.is_some_and(|close| close.clicked())
}

/// 決まった四角に絵（アバターなど）を描く関数。
pub(crate) type PaintRect<'a> = &'a dyn Fn(&Ui, Rect);

/// 確認ダイアログで選ばれたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmChoice {
    /// 決定（右下）。
    Confirm,
    /// 左下の別の選び方（「保存せずに終了」など）。
    Other,
    /// × ・Esc・外を押した。
    Close,
}

/// 確認ダイアログ（幅 360）。戻せない操作だけに出します。
/// 1 文目で「何を・どこから」、2 文目（13 `TEXT_SECONDARY`）で「何が消えるか・戻せるか」を書きます。
pub(crate) struct Confirm<'a> {
    pub(crate) id_salt: &'a str,
    /// 操作のアイコン（Logout・Trash）。警告は Warning。
    pub(crate) icon: Icon,
    pub(crate) title: &'a str,
    pub(crate) message: &'a str,
    pub(crate) detail: Option<&'a str>,
    /// 対象が人なら、左にアバター 36 を描く。
    pub(crate) avatar: Option<PaintRect<'a>>,
    pub(crate) close_label: &'a str,
    /// 決定。危ない決定（`ButtonTone::Danger`）なら、開いた直後のフォーカスを × に置きます。
    pub(crate) confirm: DialogButton<'a>,
    /// 左下の別の選び方。
    pub(crate) other: Option<DialogButton<'a>>,
}

impl Confirm<'_> {
    /// 描いて、選ばれたものを返します（何もしていなければ `None`）。
    pub(crate) fn show(self, ctx: &egui::Context) -> Option<ConfirmChoice> {
        let mut dialog = Dialog::new(
            self.id_salt,
            DialogSize::Small,
            self.icon,
            self.title,
            self.close_label,
        );
        if self.confirm.is_danger() {
            dialog = dialog.focus_close();
        }
        let message = self.message;
        let detail = self.detail;
        let avatar = self.avatar;
        let confirm = self.confirm;
        let other = self.other;
        let response = dialog.show(ctx, |parts| {
            parts.body(|ui| {
                let text = |ui: &mut Ui| {
                    ui.add(
                        Prose::new(
                            RichText::new(message)
                                .font(TextRole::Body.font())
                                .color(theme::TEXT_PRIMARY),
                        )
                        .no_orphan(),
                    );
                    if let Some(detail) = detail {
                        ui.add(
                            Prose::new(
                                RichText::new(detail)
                                    .font(TextRole::Label.font())
                                    .color(theme::TEXT_SECONDARY),
                            )
                            .no_orphan(),
                        );
                    }
                };
                match avatar {
                    Some(paint) => {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = tokens::SP_12;
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(tokens::AV_36), Sense::hover());
                            paint(ui, rect);
                            ui.vertical(text);
                        });
                    }
                    None => text(ui),
                }
            });
            let mut footer = DialogFooter::new();
            if let Some(other) = other {
                footer = footer.leading(other);
            }
            parts.footer(footer.confirm(confirm))
        });
        match response.inner {
            Some(DialogChoice::Confirm) => Some(ConfirmChoice::Confirm),
            Some(DialogChoice::Leading(_)) => Some(ConfirmChoice::Other),
            _ if response.close => Some(ConfirmChoice::Close),
            _ => None,
        }
    }
}
