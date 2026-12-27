//! 画面の配色と文字の大きさ。tanacode の配色（`global.css` のカラートークン）をそのまま使います。
//! 余白・角丸・高さ・文字の段・透明度をかけた色は `tokens.rs`（正本は `docs/design/system/`）にあります。

use crate::tokens;
use eframe::egui::{self, Color32, Stroke, TextStyle};

// 背景。読む場所は BG_PANEL と BG_SURFACE の 2 段だけで組む。
/// タイトルバー・左のカラム・ステータスバー。
pub(crate) const BG_CHROME: Color32 = Color32::from_rgb(0x11, 0x11, 0x11);
/// チャット（読む場所）。
pub(crate) const BG_PANEL: Color32 = Color32::from_rgb(0x15, 0x15, 0x15);
/// カード・選択中の行。
pub(crate) const BG_SURFACE: Color32 = Color32::from_rgb(0x26, 0x26, 0x25);
/// チャットの入力欄。
pub(crate) const BG_INPUT: Color32 = Color32::from_rgb(0x20, 0x20, 0x1f);
pub(crate) const BG_HOVER: Color32 = Color32::from_rgb(0x1e, 0x1e, 0x1d);
/// 選んでいる項目の背景（わずかに紫）。エクスプローラーや設定の左の一覧で使う。
pub(crate) const BG_SELECTED_IDE: Color32 = Color32::from_rgb(0x29, 0x27, 0x2f);

// 線。
pub(crate) const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x2b, 0x2b, 0x2b);
pub(crate) const BORDER_STRONG: Color32 = Color32::from_rgb(0x45, 0x45, 0x44);
pub(crate) const BORDER_FOCUS: Color32 = Color32::from_rgb(0x4c, 0x44, 0x5e);

// 文字。いちばん明るい TEXT_HEADING は、見出し・タイトル・選択中の項目だけ。
pub(crate) const TEXT_HEADING: Color32 = Color32::from_rgb(0xf0, 0xef, 0xec);
pub(crate) const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xc7, 0xc6, 0xc3);
/// 補足・時刻・プレースホルダー。デザインシステムで、カードの地の上でも 4.5:1 を超えるよう #898781 から明るくした。
pub(crate) const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x93, 0x90, 0x89);
pub(crate) const TEXT_TERTIARY: Color32 = Color32::from_rgb(0x6e, 0x6c, 0x66);

// アクセント。
/// エージェントが動いていることを示す場所。
pub(crate) const AGENT: Color32 = Color32::from_rgb(AGENT_RGB[0], AGENT_RGB[1], AGENT_RGB[2]);
/// `AGENT` の値（ページの中の枠など、画面の外で描く所で使う）。
pub(crate) const AGENT_RGB: [u8; 3] = [0xd4, 0x83, 0x5c];
/// IDE 側の操作（選択など）。
pub(crate) const IDE: Color32 = Color32::from_rgb(0x90, 0x83, 0xcf);
/// 色で塗った面（`IDE`・`WARN` などの地）の上の字（tanacode の text-on-fill）。数の印・ページに出す札の字。
pub(crate) const TEXT_ON_FILL: Color32 = BG_CHROME;
pub(crate) const BLUE: Color32 = Color32::from_rgb(0x6d, 0x9c, 0xcf);
/// あなたへのメンション。人の対応待ちの `WARN` と紛れないよう、明るいレモン色にする。
pub(crate) const MENTION: Color32 = Color32::from_rgb(0xf2, 0xe2, 0x6b);
pub(crate) const OK: Color32 = Color32::from_rgb(0x5f, 0xb9, 0x8a);
/// 人の対応待ち。
pub(crate) const WARN: Color32 = Color32::from_rgb(0xd3, 0xae, 0x5e);
pub(crate) const DANGER: Color32 = Color32::from_rgb(0xd9, 0x8a, 0x82);
/// ゲージ（コンテキスト・利用枠）の青。
pub(crate) const GAUGE: Color32 = Color32::from_rgb(0x72, 0xb0, 0xe8);
pub(crate) const OK_TINT: Color32 = Color32::from_rgb(0x1f, 0x2a, 0x23);
pub(crate) const DANGER_TINT: Color32 = Color32::from_rgb(0x2a, 0x22, 0x22);

// 主ボタン（ダイアログとカードの決定。塗りつぶさない紫）。
pub(crate) const SEND_BG: Color32 = Color32::from_rgb(0x2c, 0x28, 0x30);
pub(crate) const SEND_BORDER: Color32 = Color32::from_rgb(0x4c, 0x44, 0x5e);
pub(crate) const SEND_FG: Color32 = Color32::from_rgb(0xc5, 0xb9, 0xe6);

/// 本文の中のコード（`code`）。失敗の `DANGER` とエージェントの `AGENT` から離したオレンジ。
pub(crate) const CODE_INLINE_FG: Color32 = Color32::from_rgb(0xe8, 0x91, 0x2d);
/// 本文の中のコードの地。地が `BG_SURFACE` の面（ウォークスルーの吹き出しなど）では消えるので、
/// `tokens::WHITE_A08` を敷く（`markdown::Options::on_surface`）。
pub(crate) const CODE_INLINE_BG: Color32 = BG_SURFACE;
const EDITOR_SELECTION: Color32 = Color32::from_rgb(0x34, 0x32, 0x3d);

/// アプリ全体に tanacode の配色と文字の大きさを当てます。
pub(crate) fn apply(ctx: &egui::Context) {
    // アイコン（SVG）を描けるようにする。何度呼んでも 1 回だけ入ります。
    egui_extras::install_image_loaders(ctx);
    crate::fonts::install(ctx);
    ctx.set_theme(egui::Theme::Dark);
    let mut visuals = egui::Visuals::dark();
    // egui の暗いテーマは文字の縁を明るく持ち上げるため、同じ大きさでも Slack より線が太くなる。
    // Slack（`-webkit-font-smoothing: antialiased`）と同じ太さにするため、変換を切る。
    visuals.text_options.color_transfer_function = egui::epaint::FontColorTransferFunction::Off;
    visuals.panel_fill = BG_PANEL;
    visuals.window_fill = BG_SURFACE;
    visuals.window_stroke = Stroke::new(1.0, BORDER_STRONG);
    visuals.window_corner_radius = tokens::radius(tokens::R_MD);
    // tanacode のダイアログと同じく、下に大きく落ちる影を付ける。
    visuals.window_shadow = tokens::SHADOW_DIALOG;
    // egui の既定の浮いた面は、ツールチップ（角 `R_SM`・浮いた影）に合わせる。
    // メニュー・ポップオーバー・補完は `overlay.rs` で面を渡して `R_MD` にする。
    visuals.popup_shadow = tokens::SHADOW_FLOAT;
    visuals.menu_corner_radius = tokens::radius(tokens::R_SM);
    visuals.extreme_bg_color = BG_INPUT;
    visuals.text_edit_bg_color = Some(BG_INPUT);
    visuals.faint_bg_color = BG_HOVER;
    visuals.code.bg_color = CODE_INLINE_BG;
    visuals.hyperlink_color = BLUE;
    visuals.warn_fg_color = WARN;
    visuals.error_fg_color = DANGER;
    visuals.selection.bg_fill = EDITOR_SELECTION;
    visuals.selection.stroke = Stroke::new(1.0, IDE);

    let radius = tokens::radius(tokens::R_SM);
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = BG_PANEL;
    widgets.noninteractive.weak_bg_fill = BG_PANEL;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    widgets.noninteractive.corner_radius = radius;

    widgets.inactive.bg_fill = BG_SURFACE;
    widgets.inactive.weak_bg_fill = BG_SURFACE;
    widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    widgets.inactive.corner_radius = radius;

    for state in [&mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
        state.bg_fill = BG_SURFACE;
        state.weak_bg_fill = BG_SURFACE;
        state.bg_stroke = Stroke::new(1.0, BORDER_FOCUS);
        state.fg_stroke = Stroke::new(1.0, TEXT_HEADING);
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, tokens::TextRole::Heading.font()),
            (TextStyle::Body, tokens::TextRole::Body.font()),
            (TextStyle::Button, tokens::TextRole::Label.font()),
            (TextStyle::Small, tokens::TextRole::Caption.font()),
            (TextStyle::Monospace, tokens::TextRole::Mono.font()),
        ]
        .into();
        style.spacing.item_spacing = egui::Vec2::splat(tokens::SP_8);
        style.spacing.button_padding = egui::vec2(tokens::SP_8, tokens::SP_4);
        // ツールチップ（短い）: 内側 4×8・幅は文字なりで最大 240・乗せて 500ms で出す。
        style.spacing.menu_margin = crate::overlay::tip_frame_margin();
        style.spacing.tooltip_width = crate::overlay::TIP_MAX_WIDTH;
        style.interaction.tooltip_delay = tokens::TOOLTIP_DELAY;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 文字の塗りを変換しない() {
        let ctx = egui::Context::default();
        apply(&ctx);
        assert_eq!(
            ctx.global_style()
                .visuals
                .text_options
                .color_transfer_function,
            egui::epaint::FontColorTransferFunction::Off
        );
    }
}
