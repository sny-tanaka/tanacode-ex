//! スタンプの絵。名前や意味などのデータは `stamp` にあります。

use crate::{
    avatar::Textures,
    stamp::{BUILTIN, KEYS, Look, Stamp},
    theme,
    tokens::TextRole,
};
use eframe::egui::{self, Align2, CornerRadius, FontId, Rect, Ui};
use std::path::Path;

/// 同梱のスタンプの画像（`BUILTIN` と同じ並び。作者が用意したもので、128px の透過 PNG）。
const IMAGES: [&[u8]; BUILTIN.len()] = [
    include_bytes!("../assets/stamps/lgtm.png"),
    include_bytes!("../assets/stamps/no.png"),
    include_bytes!("../assets/stamps/continue.png"),
    include_bytes!("../assets/stamps/wait.png"),
    include_bytes!("../assets/stamps/redo.png"),
    include_bytes!("../assets/stamps/question.png"),
    include_bytes!("../assets/stamps/shorter.png"),
    include_bytes!("../assets/stamps/test.png"),
    include_bytes!("../assets/stamps/make-pr.png"),
    include_bytes!("../assets/stamps/seen.png"),
];

/// スタンプの見た目を `rect` に描きます。画像が読めないときは、名前の頭の字で代わりに描きます。
pub(crate) fn paint(ui: &Ui, rect: Rect, stamp: &Stamp, textures: &Textures, dir: Option<&Path>) {
    let radius = CornerRadius::same((rect.width() * 0.22).round() as u8);
    let texture = match &stamp.look {
        Look::Image(file) => textures.get(ui.ctx(), dir, file),
        Look::Builtin(index) => {
            let at = index % BUILTIN.len();
            let (key, bytes) = (KEYS[at], IMAGES[at]);
            textures.bundled(ui.ctx(), &format!("stamp-{key}"), bytes, rect.width())
        }
    };
    if let Some(texture) = texture {
        let image = egui::Image::new((texture.id(), rect.size()));
        let image = if stamp.builtin() {
            image
        } else {
            image.corner_radius(radius)
        };
        image.paint_at(ui, rect);
        return;
    }
    let painter = ui.painter();
    painter.rect_filled(rect, radius, theme::BG_SURFACE);
    let head: String = stamp.name.chars().take(1).collect();
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        head,
        initial_font(rect.height()),
        theme::TEXT_PRIMARY,
    );
}

/// 絵の無いスタンプの頭文字の書体。大きさは、描く場所の高さの 6 割に収まる、いちばん大きい段にします
/// （収まる段が無ければ、いちばん小さい段）。文ではなく絵の代わりなので、見出しの段でも太字にしません。
fn initial_font(height: f32) -> FontId {
    let role = [
        TextRole::Display,
        TextRole::Heading,
        TextRole::Body,
        TextRole::Label,
    ]
    .into_iter()
    .find(|role| role.size() <= height * 0.6)
    .unwrap_or(TextRole::Caption);
    FontId::proportional(role.size())
}

/// スマホの画面へ出すスタンプの大きさ（px）。
const REMOTE_SIZE: u32 = 72;

/// スマホの画面へ出す、小さくしたスタンプの data URL。画像が読めなければ `None`（スマホは名前の頭の字で出す）。
pub(crate) fn data_url(stamp: &Stamp, dir: Option<&Path>) -> Option<String> {
    let image = match &stamp.look {
        Look::Image(file) => image::open(dir?.join(file)).ok()?,
        Look::Builtin(index) => image::load_from_memory(IMAGES[index % BUILTIN.len()]).ok()?,
    };
    crate::avatar::small_png(&image, REMOTE_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 頭文字は場所の高さに合う段で描く() {
        for (height, size) in [
            (40.0, 22.0),
            (32.0, 18.0),
            (28.0, 15.0),
            (24.0, 13.0),
            (16.0, 12.0),
        ] {
            assert_eq!(initial_font(height), FontId::proportional(size), "{height}");
        }
    }

    #[test]
    fn 同梱のスタンプの画像はどれも読め_128px_の透過画像() {
        for (key, bytes) in KEYS.into_iter().zip(IMAGES) {
            let image = image::load_from_memory(bytes).unwrap().to_rgba8();
            assert_eq!(image.dimensions(), (128, 128), "{key}");
            assert_eq!(image.get_pixel(0, 0).0[3], 0, "{key}");
        }
    }
}
