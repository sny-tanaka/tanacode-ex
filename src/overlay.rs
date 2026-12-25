//! 浮く面の部品。正本は `docs/design/system/components/` の Menu・Popover・Suggestions・Tooltip です。
//!
//! 面はどれも `BG_SURFACE`・`BORDER_STRONG`・`SHADOW_FLOAT` で、角はメニュー・ポップオーバー・補完が
//! `R_MD`、ツールチップが `R_SM` です。メニューの行はアイコン・名前・右の印で作り、文字だけの行は作りません。
//! 乗せた行とキーボードで選んでいる行は紫（`BG_SELECTED_IDE`）にします。

use crate::fx;
use crate::icons::{Icon, IconSize};
use crate::prose::{self, ProseUi};
use crate::theme;
use crate::tokens::{self, TextRole};
use eframe::egui::{
    self, Color32, Frame, Id, InnerResponse, Margin, Pos2, Rect, Response, RichText, Role, Sense,
    Stroke, Style, Ui, Vec2, WidgetInfo, emath::TSTransform,
};

/// メニューの面の幅の下限と上限。
const MENU_MIN_WIDTH: f32 = 200.0;
const MENU_MAX_WIDTH: f32 = 320.0;
/// ポップオーバーの面の幅の下限と上限。
pub(crate) const POPOVER_MIN_WIDTH: f32 = 280.0;
pub(crate) const POPOVER_MAX_WIDTH: f32 = 360.0;
/// メニューの見出しの行の高さ。
const MENU_HEADING_HEIGHT: f32 = 24.0;
/// 補完の見出しの行の高さと、一度に見せる行の数。
const SUGGESTION_HEADER_HEIGHT: f32 = 24.0;
pub(crate) const SUGGESTION_VISIBLE_ROWS: usize = 8;
/// 補完を入力欄から離す間。
const SUGGESTION_GAP: f32 = 4.0;
/// メニュー・ポップオーバー・補完が出るときに下から上がる長さ。
const FLOAT_RISE: f32 = 4.0;
/// くわしいツールチップの幅。
const TIP_DETAIL_WIDTH: f32 = 260.0;
/// 補完の見出しのキーの枠の高さ（と幅の下限）。
const KEY_BOX: f32 = 16.0;
/// ツールチップの幅の上限（超えたら折り返す）。
pub(crate) const TIP_MAX_WIDTH: f32 = 240.0;

// ---- egui より手前にあるビューと、長く残る面 ----

/// 閉じるまで残る面（右下の通知）の、このフレームと前のフレームの場所。
#[derive(Clone, Default)]
struct Lasting {
    now: Vec<Rect>,
    before: Vec<Rect>,
}

fn lasting_id() -> Id {
    Id::unique("lasting_overlays")
}

/// 閉じるまで残る面を `rect` に描いたことを知らせます。
pub(crate) fn report_lasting(ctx: &egui::Context, rect: Rect) {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Lasting>(lasting_id())
            .now
            .push(rect);
    });
}

/// 画面を全部描いたあとに呼びます。残る面の場所が変わっていれば、内蔵ブラウザのビューを置き直すために描き直しを頼みます。
pub(crate) fn settle_lasting(ctx: &egui::Context) {
    let moved = ctx.data_mut(|data| {
        let lasting = data.get_temp_mut_or_default::<Lasting>(lasting_id());
        let now = std::mem::take(&mut lasting.now);
        let moved = now != lasting.before;
        lasting.before = now;
        moved
    });
    if moved {
        ctx.request_repaint();
    }
}

/// `area` のうち、残る面と重ならない一番広い所。
///
/// 内蔵ブラウザと PDF のビューは egui の絵より手前にあり、上に何かを描くとビュー全体を隠すことになります
/// （`cef_host::end_frame`）。すぐ閉じるメニューやダイアログはそれでよいものの、残る面では閉じるまでページが見えなくなるので、
/// ビューの方を縮めます。
fn clear_of_lasting(ctx: &egui::Context, area: Rect) -> Rect {
    let lasting = ctx
        .data(|data| data.get_temp::<Lasting>(lasting_id()))
        .unwrap_or_default();
    lasting.before.iter().fold(area, |area, cover| {
        let cover = cover.expand(tokens::SP_8);
        if !area.intersects(cover) {
            return area;
        }
        [
            area.with_max_y(cover.top()),
            area.with_min_y(cover.bottom()),
            area.with_max_x(cover.left()),
            area.with_min_x(cover.right()),
        ]
        .into_iter()
        .filter(Rect::is_positive)
        .max_by(|a, b| a.area().total_cmp(&b.area()))
        .unwrap_or(area)
    })
}

/// このフレームで置いたビューの場所。
#[derive(Clone, Default)]
struct Views {
    pass: u64,
    rects: Vec<Rect>,
}

fn views_id() -> Id {
    Id::unique("embedded_view_rects")
}

/// 内蔵ブラウザか PDF のビューを、残りの場所に置きます。残る面とは重ねません。`fit` は使える範囲からビューの範囲を決めます。
pub(crate) fn put_view(ui: &mut Ui, id: Id, fit: impl FnOnce(Rect) -> Rect) {
    let rect = fit(clear_of_lasting(ui.ctx(), ui.available_rect_before_wrap()));
    ui.put(rect, egui::EmbeddedView::new(id).above());
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|data| {
        let views = data.get_temp_mut_or_default::<Views>(views_id());
        if views.pass != pass {
            *views = Views {
                pass,
                rects: Vec::new(),
            };
        }
        views.rects.push(rect);
    });
}

/// `area` のうち、このフレームで置いたビューの左か右の広い方。
///
/// 数秒で消えるトーストのためにビューを縮めると、ページのレイアウトが 2 回変わります。トーストの方をビューの横へ
/// ずらすために使います。幅 `need` が入らなければ `area` のまま返します。
pub(crate) fn beside_views(ctx: &egui::Context, area: Rect, need: f32) -> Rect {
    let pass = ctx.cumulative_pass_nr();
    let views = ctx
        .data(|data| data.get_temp::<Views>(views_id()))
        .filter(|views| views.pass == pass)
        .unwrap_or_default();
    let beside = views.rects.iter().fold(area, |area, view| {
        if !area.intersects(*view) {
            return area;
        }
        let left = area.with_max_x(view.left());
        let right = area.with_min_x(view.right());
        if left.width() >= right.width() {
            left
        } else {
            right
        }
    });
    if beside.width() >= need { beside } else { area }
}

// ---- 面 ----

/// メニュー・補完の面（内側 `SP_4`）。
pub(crate) fn menu_frame() -> Frame {
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
        .corner_radius(tokens::radius(tokens::R_MD))
        .shadow(tokens::SHADOW_FLOAT)
        .inner_margin(Margin::same(tokens::SP_4 as i8))
}

/// ポップオーバーの面（内側 `SP_12`）。
pub(crate) fn popover_frame() -> Frame {
    menu_frame().inner_margin(Margin::same(tokens::SP_12 as i8))
}

/// メニューの中の決まり（入れ子のメニューの面も、この決まりから egui が作る）。
fn menu_style(style: &mut Style) {
    style.visuals.menu_corner_radius = tokens::radius(tokens::R_MD);
    style.spacing.menu_margin = Margin::same(tokens::SP_4 as i8);
    style.spacing.item_spacing = Vec2::ZERO;
}

/// 開いてからの割合（0〜1）。前のフレームに出ていなければ、いま開いたとみなして数え直します。
/// 面を出すあいだ毎フレーム呼びます。
pub(crate) fn appear(ctx: &egui::Context, id: Id, duration: f32) -> f32 {
    let now = ctx.input(|input| input.time);
    let frame = ctx.cumulative_frame_nr();
    let key = id.with("appear");
    let (start, last) = ctx
        .data(|data| data.get_temp::<(f64, u64)>(key))
        .unwrap_or((now, frame));
    let start = if last + 1 < frame { now } else { start };
    ctx.data_mut(|data| data.insert_temp(key, (start, frame)));
    let t = ((now - start) as f32 / duration).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    t
}

/// 浮いた面を、透明度と少し下からの動きで出します（`DUR_BASE`・`ease-out`）。面の中身を描く前に呼びます。
fn rise_in(ui: &mut Ui) {
    let layer = ui.layer_id();
    let t = fx::ease_out(appear(ui.ctx(), layer.id, tokens::DUR_BASE));
    ui.multiply_opacity(t);
    ui.ctx().set_transform_layer(
        layer,
        TSTransform::from_translation(Vec2::new(0.0, FLOAT_RISE * (1.0 - t))),
    );
}

/// メニューの幅を前のフレームの行の幅から決め、このフレームの行の幅を集め始めます。
fn begin_menu_width(ui: &mut Ui) {
    let key = menu_width_id(ui);
    let width = ui
        .data(|data| data.get_temp::<f32>(key))
        .unwrap_or(MENU_MIN_WIDTH);
    ui.set_width(width);
    ui.data_mut(|data| data.insert_temp(key.with("next"), MENU_MIN_WIDTH));
}

/// 集めた行の幅を次のフレームの幅にします。変わったら描き直します。
fn end_menu_width(ui: &Ui) {
    let key = menu_width_id(ui);
    let next = ui
        .data(|data| data.get_temp::<f32>(key.with("next")))
        .unwrap_or(MENU_MIN_WIDTH)
        .clamp(MENU_MIN_WIDTH, MENU_MAX_WIDTH);
    let width = ui.data(|data| data.get_temp::<f32>(key));
    if width != Some(next) {
        ui.data_mut(|data| data.insert_temp(key, next));
        ui.ctx().request_repaint();
    }
}

fn menu_width_id(ui: &Ui) -> Id {
    ui.layer_id().id.with("menu_width")
}

/// 行が要る幅を、メニューの幅の候補に足します。
fn want_width(ui: &Ui, width: f32) {
    let key = menu_width_id(ui).with("next");
    ui.data_mut(|data| {
        let current = data.get_temp::<f32>(key).unwrap_or(MENU_MIN_WIDTH);
        data.insert_temp(key, current.max(width));
    });
}

/// メニューの中身を描く前後の決まり（幅・動き・間）。
fn menu_body<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    menu_style(ui.style_mut());
    rise_in(ui);
    begin_menu_width(ui);
    let inner = content(ui);
    end_menu_width(ui);
    inner
}

/// ボタン（`response`）を押すと開くメニュー。行は `MenuRow`、区切りは `menu_separator` で描きます。
pub(crate) fn menu<R>(
    response: &Response,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    egui::Popup::menu(response)
        .frame(menu_frame())
        .style(menu_style)
        .show(|ui| menu_body(ui, content))
}

/// 右クリックで開くメニュー。
pub(crate) fn context_menu<R>(
    response: &Response,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    egui::Popup::context_menu(response)
        .frame(menu_frame())
        .style(menu_style)
        .show(|ui| menu_body(ui, content))
}

/// `context_menu` と同じメニューを、部品を持たない面（中に押せる物が並ぶ投稿の行など）に出します。右クリックしたかは呼ぶ側が
/// 決めます（`open`。面に押す部品を重ねると、中のリンクや字の選びが受けられなくなるため）。
pub(crate) fn context_menu_by_id<R>(
    ui: &Ui,
    id: Id,
    open: bool,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    let anchor = egui::PopupAnchor::PointerFixed;
    egui::Popup::new(id, ui.ctx().clone(), anchor, ui.layer_id())
        .kind(egui::PopupKind::Menu)
        .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
        .frame(menu_frame())
        .style(menu_style)
        .show(|ui| menu_body(ui, content))
}

/// ボタンから開き、中に部品（ボタン・入力欄・格子）を置く面。外を押すか Esc で閉じます（× は置かない）。
/// `width` は 280〜360 に収めます。
pub(crate) fn popover<R>(
    response: &Response,
    width: f32,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    show_popover(egui::Popup::menu(response), width, content)
}

/// `popover` と同じ面を、ボタン（`response`）の下に、決めた ID（`id`）で出します。ボタンを押しても開かず、
/// メニューの行などから `egui::Popup::open_id(ctx, id)` で開きます（開くとほかのメニューは閉じる）。
pub(crate) fn popover_by_id<R>(
    response: &Response,
    id: Id,
    width: f32,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    let popup = egui::Popup::from_response(response)
        .id(id)
        .open_memory(None)
        .kind(egui::PopupKind::Menu);
    show_popover(popup, width, content)
}

/// ポップオーバーの面（枠・外を押すと閉じる・幅 280〜360・中の間隔）の正本。`popover`・`popover_by_id` が使う。
fn show_popover<R>(
    popup: egui::Popup<'_>,
    width: f32,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<InnerResponse<R>> {
    popup
        .frame(popover_frame())
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            rise_in(ui);
            ui.set_width(width.clamp(POPOVER_MIN_WIDTH, POPOVER_MAX_WIDTH));
            ui.spacing_mut().item_spacing = Vec2::new(tokens::SP_8, tokens::SP_12);
            content(ui)
        })
}

/// ポップオーバーの見出し（アイコン 18 ＋ 15/600 `TEXT_HEADING`）。
pub(crate) fn popover_title(ui: &mut Ui, icon: Icon, title: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_8;
        icon.show(ui, IconSize::Medium, theme::TEXT_SECONDARY);
        ui.label(
            RichText::new(title)
                .font(TextRole::Title.font())
                .color(theme::TEXT_HEADING),
        );
    });
}

// ---- Menu の行 ----

/// 行の頭（アイコン、またはアイコンの代わりの印）。
pub(crate) enum Lead<'a> {
    Icon(Icon),
    /// 在席の印のように、中のアイコン（18）の箱に自分で描く。色は行の状態によらない。
    Paint(&'a dyn Fn(&Ui, Rect)),
}

/// 右の印。
enum Trail<'a> {
    None,
    #[allow(dead_code, reason = "MenuRow::shortcut が使われるまで作られない")]
    Shortcut(&'a str),
    Submenu,
    Check,
    /// 押せない理由。
    Reason(&'a str),
}

/// メニューの 1 行（高さ `ROW_SM`）。押すとメニューを閉じます。
pub(crate) struct MenuRow<'a> {
    lead: Lead<'a>,
    label: &'a str,
    trail: Trail<'a>,
    danger: bool,
    enabled: bool,
    hint: Option<&'a str>,
}

impl<'a> MenuRow<'a> {
    pub(crate) fn new(icon: Icon, label: &'a str) -> Self {
        Self::with_lead(Lead::Icon(icon), label)
    }

    pub(crate) fn with_lead(lead: Lead<'a>, label: &'a str) -> Self {
        Self {
            lead,
            label,
            trail: Trail::None,
            danger: false,
            enabled: true,
            hint: None,
        }
    }

    /// 右にショートカット（等幅 12）。「あとで知らせる」の候補の時刻も、ここに出します。
    pub(crate) fn shortcut(mut self, keys: &'a str) -> Self {
        self.trail = Trail::Shortcut(keys);
        self
    }

    /// 選んでいるもの（在席など）。右端に Check を出します。
    pub(crate) fn checked(mut self, checked: bool) -> Self {
        if checked {
            self.trail = Trail::Check;
        }
        self
    }

    /// 危ない行（消す・外す）。メニューのいちばん下に置き、確認が要るものは名前の最後に「…」。
    pub(crate) fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    /// 押せない行。理由を右の印の位置に出します。
    pub(crate) fn disabled(mut self, reason: &'a str) -> Self {
        self.enabled = false;
        self.trail = Trail::Reason(reason);
        self
    }

    /// 乗せたときの説明（短いツールチップ）。入れ子の行にも付けられます。
    pub(crate) fn hint(mut self, text: &'a str) -> Self {
        self.hint = Some(text);
        self
    }

    fn submenu(mut self) -> Self {
        self.trail = Trail::Submenu;
        self
    }

    /// 描いて、押されたらメニューを閉じます。
    pub(crate) fn show(self, ui: &mut Ui) -> Response {
        let submenu = matches!(self.trail, Trail::Submenu);
        let hint = self.hint;
        let mut response = self.paint(ui);
        if let Some(hint) = hint {
            response = response.tip(hint);
        }
        if response.clicked() && !submenu {
            ui.close();
        }
        response
    }

    fn paint(self, ui: &mut Ui) -> Response {
        let enabled = self.enabled;
        let pad = tokens::SP_8;
        let icon = IconSize::Medium.px();
        let label_galley = ui.painter().layout_no_wrap(
            self.label.to_owned(),
            TextRole::Body.font(),
            Color32::PLACEHOLDER,
        );
        let trail_galley = match self.trail {
            Trail::Shortcut(text) | Trail::Reason(text) => {
                let role = if matches!(self.trail, Trail::Shortcut(_)) {
                    TextRole::MonoSmall
                } else {
                    TextRole::Caption
                };
                Some(ui.painter().layout_no_wrap(
                    text.to_owned(),
                    role.font(),
                    Color32::PLACEHOLDER,
                ))
            }
            _ => None,
        };
        let trail_width = match (&self.trail, &trail_galley) {
            (_, Some(galley)) => galley.size().x,
            (Trail::Submenu, _) => IconSize::Small.px(),
            (Trail::Check, _) => IconSize::Medium.px(),
            _ => 0.0,
        };
        let trail_space = if trail_width > 0.0 {
            tokens::SP_16 + trail_width
        } else {
            0.0
        };
        want_width(
            ui,
            pad + icon + tokens::SP_8 + label_galley.size().x + trail_space + pad,
        );
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), tokens::ROW_SM), sense);
        response.widget_info(|| {
            WidgetInfo::selected(
                Role::MenuItem,
                enabled,
                matches!(self.trail, Trail::Check),
                self.label,
            )
        });
        if ui.is_rect_visible(rect) {
            let active = enabled && (response.hovered() || response.has_focus());
            let (fill, label_color, icon_color) = match (self.danger, active) {
                (true, true) => (Some(theme::DANGER_TINT), theme::DANGER, theme::DANGER),
                (true, false) => (None, theme::DANGER, theme::DANGER),
                (false, true) => (
                    Some(theme::BG_SELECTED_IDE),
                    theme::TEXT_HEADING,
                    theme::IDE,
                ),
                (false, false) => (None, theme::TEXT_PRIMARY, theme::TEXT_SECONDARY),
            };
            let dim = |color: Color32| if enabled { color } else { fx::disabled(color) };
            let painter = ui.painter();
            if let Some(fill) = fill {
                painter.rect_filled(rect, tokens::R_SM, fill);
            }
            let icon_center = Pos2::new(rect.left() + pad + icon / 2.0, rect.center().y);
            match self.lead {
                Lead::Icon(lead) => lead.paint(ui, icon_center, IconSize::Medium, dim(icon_color)),
                Lead::Paint(paint) => {
                    paint(ui, Rect::from_center_size(icon_center, Vec2::splat(icon)));
                }
            }
            let text_left = rect.left() + pad + icon + tokens::SP_8;
            let room = rect.right() - pad - trail_space - text_left;
            let label_galley = if label_galley.size().x > room {
                let mut job = egui::text::LayoutJob::simple_singleline(
                    self.label.to_owned(),
                    TextRole::Body.font(),
                    Color32::PLACEHOLDER,
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(room.max(0.0));
                ui.painter().layout_job(job)
            } else {
                label_galley
            };
            ui.painter().galley(
                Pos2::new(text_left, rect.center().y - label_galley.size().y / 2.0),
                label_galley,
                dim(label_color),
            );
            let right = rect.right() - pad;
            match (&self.trail, trail_galley) {
                (_, Some(galley)) => {
                    ui.painter().galley(
                        Pos2::new(
                            right - galley.size().x,
                            rect.center().y - galley.size().y / 2.0,
                        ),
                        galley,
                        theme::TEXT_SECONDARY,
                    );
                }
                (Trail::Submenu, _) => Icon::ChevronRight.paint(
                    ui,
                    Pos2::new(right - IconSize::Small.px() / 2.0, rect.center().y),
                    IconSize::Small,
                    dim(theme::TEXT_SECONDARY),
                ),
                (Trail::Check, _) => Icon::Check.paint(
                    ui,
                    Pos2::new(right - IconSize::Medium.px() / 2.0, rect.center().y),
                    IconSize::Medium,
                    dim(theme::IDE),
                ),
                _ => {}
            }
        }
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    }
}

/// 入れ子のメニュー。行の右に ChevronRight を出し、乗せると右に開きます。
pub(crate) fn submenu<R>(
    ui: &mut Ui,
    row: MenuRow<'_>,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    let response = row.submenu().show(ui);
    egui::containers::menu::SubMenu::new()
        .config(egui::containers::menu::MenuConfig::new().style(menu_style))
        .show(ui, &response, |ui| menu_body(ui, content))
        .map(|inner| inner.inner)
}

/// メニューの区切り（1px `BORDER_STRONG`、上下 `SP_4`、面の端まで）。
pub(crate) fn menu_separator(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::SP_4 * 2.0 + 1.0),
        Sense::hover(),
    );
    let reach = tokens::SP_4;
    ui.painter().hline(
        (rect.left() - reach)..=(rect.right() + reach),
        rect.center().y,
        Stroke::new(1.0, theme::BORDER_STRONG),
    );
}

/// メニューの見出し（高さ 24・12/600 `TEXT_SECONDARY`）。
pub(crate) fn menu_heading(ui: &mut Ui, text: &str) {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        TextRole::CaptionStrong.font(),
        theme::TEXT_SECONDARY,
    );
    want_width(ui, tokens::SP_8 * 2.0 + galley.size().x);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), MENU_HEADING_HEIGHT),
        Sense::hover(),
    );
    ui.painter().galley(
        Pos2::new(
            rect.left() + tokens::SP_8,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        theme::TEXT_SECONDARY,
    );
}

// ---- Suggestions ----

/// 補完の種類。見出しのアイコンを決めます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuggestionKind {
    Members,
    Files,
    /// ファイルと MCP の resources が混じった `@` の候補（どちらも依頼に添える物なので、見出しは「添付する」の Paperclip。
    /// ファイルの File・MCP の Mcp と取り違えない。行の頭は、ファイルは File、resource は Mcp）。
    FilesAndResources,
    Commands,
}

impl SuggestionKind {
    pub(crate) fn icon(self) -> Icon {
        match self {
            Self::Members => Icon::At,
            Self::Files => Icon::File,
            Self::FilesAndResources => Icon::Paperclip,
            Self::Commands => Icon::Code,
        }
    }
}

/// 補完の行の頭。
pub(crate) enum SuggestionLead<'a> {
    /// アバター 24 を描く。
    Avatar(&'a dyn Fn(&Ui, Rect)),
    /// アイコン 14（ファイル・コマンド）。
    Icon(Icon),
}

/// 補完の面を入力欄（`anchor`）の真上に 4 離して、入力欄と同じ幅で浮かせます。
pub(crate) fn suggestions<R>(
    ctx: &egui::Context,
    id: Id,
    anchor: Rect,
    content: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Area::new(id)
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::LEFT_BOTTOM)
        .fixed_pos(anchor.left_top() - Vec2::new(0.0, SUGGESTION_GAP))
        .show(ctx, |ui| {
            rise_in(ui);
            menu_frame()
                .show(ui, |ui| {
                    ui.set_width(anchor.width() - tokens::SP_4 * 2.0 - 2.0);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    content(ui)
                })
                .inner
        })
        .inner
}

/// 補完の見出しの行（左にアイコン 14 と題、右にキーの案内）。`keys` は（キー, 意味）の並び。
pub(crate) fn suggestions_header(
    ui: &mut Ui,
    kind: SuggestionKind,
    title: &str,
    keys: &[(&str, String)],
) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), SUGGESTION_HEADER_HEIGHT),
        Sense::hover(),
    );
    let painter = ui.painter();
    let mut x = rect.left() + tokens::SP_8;
    kind.icon().paint(
        ui,
        Pos2::new(x + IconSize::Small.px() / 2.0, rect.center().y),
        IconSize::Small,
        theme::TEXT_SECONDARY,
    );
    x += IconSize::Small.px() + tokens::SP_4;
    // キーの案内は右から並べる。
    let mut right = rect.right() - tokens::SP_8;
    for (key, meaning) in keys.iter().rev() {
        let text = painter.layout_no_wrap(
            meaning.clone(),
            TextRole::Caption.font(),
            theme::TEXT_SECONDARY,
        );
        right -= text.size().x;
        painter.galley(
            Pos2::new(right, rect.center().y - text.size().y / 2.0),
            text,
            theme::TEXT_SECONDARY,
        );
        right -= tokens::SP_4;
        let key_text = painter.layout_no_wrap(
            (*key).to_owned(),
            TextRole::MonoSmall.font(),
            theme::TEXT_SECONDARY,
        );
        let box_width = (key_text.size().x + tokens::SP_8).max(KEY_BOX);
        let key_rect = Rect::from_min_size(
            Pos2::new(right - box_width, rect.center().y - KEY_BOX / 2.0),
            Vec2::new(box_width, KEY_BOX),
        );
        painter.rect_stroke(
            key_rect,
            tokens::R_XS,
            Stroke::new(1.0, theme::BORDER_STRONG),
            egui::StrokeKind::Inside,
        );
        painter.galley(
            key_rect.center() - key_text.size() / 2.0,
            key_text,
            theme::TEXT_SECONDARY,
        );
        right = key_rect.left() - tokens::SP_12;
    }
    // 題は、キーの案内に重ならない所で「…」に切る。
    let mut job = egui::text::LayoutJob::simple_singleline(
        title.to_owned(),
        TextRole::CaptionStrong.font(),
        theme::TEXT_SECONDARY,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - x).max(0.0));
    let title = painter.layout_job(job);
    painter.galley(
        Pos2::new(x, rect.center().y - title.size().y / 2.0),
        title,
        theme::TEXT_SECONDARY,
    );
}

/// 補完と ⌘P の一覧の 1 行（高さ `ROW_MD`）。選んでいる行は紫の地にします。
pub(crate) fn suggestion_row(
    ui: &mut Ui,
    lead: SuggestionLead<'_>,
    label: &str,
    detail: &str,
    selected: bool,
) -> Response {
    // 一覧の行（ListRow のゆったり）と同じ形にする。浮く面の中なので、行の間と左右の余白は取らない。
    let lead = match lead {
        SuggestionLead::Avatar(paint) => crate::list::Lead::Avatar(paint),
        SuggestionLead::Icon(icon) => crate::list::Lead::Icon(icon),
    };
    crate::list::ListRow::new(crate::list::RowKind::Relaxed, label)
        .lead(lead)
        .detail(detail)
        .selected(selected)
        .on(crate::list::RowOn::Surface)
        .flush()
        .no_gap()
        .show(ui)
        .response
}

// ---- Tooltip ----

/// ツールチップ。短い（1 行・`label` 13）と、くわしい（見出し 15/600 ＋行 13・幅 260）の 2 種。
/// 面・角・内側・出るまでの待ちは `theme::apply` で egui の既定に当ててあります。
pub(crate) trait Tip: Sized {
    /// 短いツールチップ。アイコンだけのボタンには必ず付けます。
    fn tip(self, text: impl Into<String>) -> Self;
    /// 短いツールチップの後ろに、ショートカット（等幅 12 `TEXT_SECONDARY`）を添えます。
    fn tip_keys(self, text: &str, keys: &str) -> Self;
    /// くわしいツールチップ（見出しと数行）。押せるものは入れません。
    fn tip_detail(self, title: &str, add: impl FnOnce(&mut Ui)) -> Self;
}

impl Tip for Response {
    fn tip(self, text: impl Into<String>) -> Self {
        self.on_hover_text(
            RichText::new(text.into())
                .font(TextRole::Label.font())
                .line_height(Some(TextRole::Label.line_height()))
                .color(theme::TEXT_PRIMARY),
        )
    }

    fn tip_keys(self, text: &str, keys: &str) -> Self {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            text,
            0.0,
            egui::TextFormat::simple(TextRole::Label.font(), theme::TEXT_PRIMARY),
        );
        job.append(
            keys,
            tokens::SP_8,
            egui::TextFormat::simple(TextRole::MonoSmall.font(), theme::TEXT_SECONDARY),
        );
        prose::space_lines(&mut job);
        self.on_hover_text(job)
    }

    fn tip_detail(self, title: &str, add: impl FnOnce(&mut Ui)) -> Self {
        let mut tooltip = egui::containers::Tooltip::for_enabled(&self);
        tooltip.popup = tooltip
            .popup
            .frame(detail_tip_frame())
            .width(TIP_DETAIL_WIDTH);
        tooltip.show(|ui| {
            ui.set_width(TIP_DETAIL_WIDTH - tokens::SP_12 * 2.0);
            ui.spacing_mut().item_spacing.y = tokens::SP_4;
            ui.prose(
                RichText::new(title)
                    .font(TextRole::Title.font())
                    .color(theme::TEXT_HEADING),
            );
            add(ui);
        });
        self
    }
}

/// 短いツールチップの面（`theme::apply` で egui の既定にもする）。
pub(crate) fn tip_frame_margin() -> Margin {
    Margin::symmetric(tokens::SP_8 as i8, tokens::SP_4 as i8)
}

/// くわしいツールチップの面（内側 8×12）。
fn detail_tip_frame() -> Frame {
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
        .corner_radius(tokens::radius(tokens::R_SM))
        .shadow(tokens::SHADOW_FLOAT)
        .inner_margin(Margin::symmetric(tokens::SP_12 as i8, tokens::SP_8 as i8))
}
