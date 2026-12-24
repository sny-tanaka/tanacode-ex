//! エージェントと自分のアイコン。
//!
//! 同梱のテンプレート（10 個）か、取り込んだ画像を使います。テンプレートは作者が用意した動物とロボットの
//! 画像（`assets/avatars/`）をアプリに埋め込んだもので、暗い丸めた四角の地に置いて描きます。
//! 取り込んだ画像は真ん中を正方形に切り抜き、128px の PNG にして、データ領域の `avatars/` に置きます。

use crate::theme;
use eframe::egui::{self, ColorImage, CornerRadius, Rect, TextureHandle, TextureOptions, Ui};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// テンプレートの数。
pub(crate) const TEMPLATES: usize = 10;
/// 取り込んだ画像の大きさ（px）。
const IMAGE_SIZE: u32 = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Avatar {
    /// 同梱のテンプレート（0〜9）。
    Template(usize),
    /// 取り込んだ画像（`avatars/` の中のファイル名）。
    Image(String),
}

impl Avatar {
    /// 保存に使う文字列（`template:3`、`image:….png`）。
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Template(index) => format!("template:{index}"),
            Self::Image(file) => format!("image:{file}"),
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        if let Some(index) = id.strip_prefix("template:") {
            let index: usize = index.parse().ok()?;
            return (index < TEMPLATES).then_some(Self::Template(index));
        }
        let file = id.strip_prefix("image:")?;
        // ほかの場所を指せないよう、ファイル名だけを受け付ける。
        let plain = !file.is_empty()
            && file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
            && !file.starts_with('.');
        plain.then(|| Self::Image(file.to_owned()))
    }

    /// 何も選んでいないときのアイコン。エージェントは ID から決め、同じエージェントはいつも同じになります。
    pub(crate) fn default_for(key: &str) -> Self {
        let sum = key.bytes().fold(0usize, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(byte as usize)
        });
        Self::Template(sum % TEMPLATES)
    }
}

/// テンプレートの画像（作者が用意したもので、128px の透過 PNG）。並びは保存した `template:N` の番号です。
const IMAGES: [(&str, &[u8]); TEMPLATES] = [
    ("robot", include_bytes!("../assets/avatars/01-robot.png")),
    ("owl", include_bytes!("../assets/avatars/02-owl.png")),
    ("fox", include_bytes!("../assets/avatars/03-fox.png")),
    ("cat", include_bytes!("../assets/avatars/04-cat.png")),
    ("bear", include_bytes!("../assets/avatars/05-bear.png")),
    (
        "penguin",
        include_bytes!("../assets/avatars/06-penguin.png"),
    ),
    ("rabbit", include_bytes!("../assets/avatars/07-rabbit.png")),
    (
        "octopus",
        include_bytes!("../assets/avatars/08-octopus.png"),
    ),
    (
        "hedgehog",
        include_bytes!("../assets/avatars/09-hedgehog.png"),
    ),
    ("turtle", include_bytes!("../assets/avatars/10-turtle.png")),
];

/// 取り込んだ画像の貼り付け（読み込んだものを覚えておきます）。
#[derive(Default)]
pub(crate) struct Textures {
    loaded: std::cell::RefCell<HashMap<String, Option<TextureHandle>>>,
}

impl Textures {
    pub(crate) fn get(
        &self,
        ctx: &egui::Context,
        dir: Option<&Path>,
        file: &str,
    ) -> Option<TextureHandle> {
        self.loaded
            .borrow_mut()
            .entry(file.to_owned())
            .or_insert_with(|| {
                let image = image::open(dir?.join(file)).ok()?.to_rgba8();
                let size = [image.width() as usize, image.height() as usize];
                let color = ColorImage::from_rgba_unmultiplied(size, image.as_raw());
                Some(ctx.load_texture(format!("avatar-{file}"), color, TextureOptions::LINEAR))
            })
            .clone()
    }

    /// アプリに埋め込んだ画像を、`side`（画面の点）で描くのに合う大きさにしたもの。
    ///
    /// 128px の絵を 16〜36 点に縮めて貼ると、そのままではぎざぎざになるので、描く大きさ（画面の画素、
    /// 4 の倍数に切り上げ）まで先にきれいに縮めておき、大きさごとに覚えておきます。
    pub(crate) fn bundled(
        &self,
        ctx: &egui::Context,
        key: &str,
        bytes: &[u8],
        side: f32,
    ) -> Option<TextureHandle> {
        let pixels = (side * ctx.pixels_per_point()).ceil().max(8.0) as u32;
        let pixels = pixels.next_multiple_of(4).min(128);
        self.loaded
            .borrow_mut()
            .entry(format!("bundled:{key}@{pixels}"))
            .or_insert_with(|| {
                let image = image::load_from_memory(bytes).ok()?;
                let image = if image.width() > pixels {
                    image.resize_exact(pixels, pixels, image::imageops::FilterType::Lanczos3)
                } else {
                    image
                }
                .to_rgba8();
                let size = [image.width() as usize, image.height() as usize];
                let color = ColorImage::from_rgba_unmultiplied(size, image.as_raw());
                Some(ctx.load_texture(
                    format!("bundled-{key}@{pixels}"),
                    color,
                    TextureOptions::LINEAR,
                ))
            })
            .clone()
    }
}

/// エージェントの角丸の四角の角丸（辺に対する割合）。
const SQUARE_RADIUS: f32 = 0.25;

/// アバターの形。人は丸、エージェント（とテンプレ）は角丸の四角にして、形で見分けます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// 人（丸）。
    Round,
    /// エージェント（角丸は辺の 25%）。
    Square,
}

impl Shape {
    pub(crate) fn of(member: &crate::channel::Member) -> Self {
        match member {
            crate::channel::Member::User => Self::Round,
            crate::channel::Member::Agent(_) => Self::Square,
        }
    }

    /// `side` の大きさのときの角丸。
    pub(crate) fn radius(self, side: f32) -> CornerRadius {
        match self {
            Self::Round => CornerRadius::same(crate::tokens::R_FULL),
            Self::Square => CornerRadius::same((side * SQUARE_RADIUS).round() as u8),
        }
    }
}

/// アイコンを `rect` に描きます。画像が読めないときは、テンプレートで代わりに描きます。
/// 自作の画像も同梱の絵も、`shape` の形に切り抜きます。
pub(crate) fn paint(
    ui: &Ui,
    rect: Rect,
    (avatar, shape): (&Avatar, Shape),
    fallback: usize,
    textures: &Textures,
    dir: Option<&Path>,
) {
    let radius = shape.radius(rect.width());
    if let Avatar::Image(file) = avatar
        && let Some(texture) = textures.get(ui.ctx(), dir, file)
    {
        egui::Image::new((texture.id(), rect.size()))
            .corner_radius(radius)
            .paint_at(ui, rect);
        return;
    }
    let index = match avatar {
        Avatar::Template(index) => *index,
        Avatar::Image(_) => fallback,
    } % TEMPLATES;
    // 暗い地に、描いたアイコンを少し内側に置く。
    ui.painter().rect_filled(rect, radius, theme::BG_SURFACE);
    let (key, bytes) = IMAGES[index];
    if let Some(texture) = textures.bundled(ui.ctx(), &format!("avatar-{key}"), bytes, rect.width())
    {
        egui::Image::new((texture.id(), rect.size()))
            .corner_radius(radius)
            .paint_at(ui, rect.shrink(rect.width() * 0.06));
    }
}

/// 画像を取り込みます。真ん中を正方形に切り抜いて 128px にし、`dir` に PNG で保存して、そのファイル名を返します。
pub(crate) fn import(source: &Path, dir: &Path) -> Result<String, String> {
    let image = image::open(source).map_err(|error| error.to_string())?;
    place(&image, dir)
}

/// 画像のファイルの中身を取り込みます（スマホから届いた画像。形は `import` と同じ）。
pub(crate) fn import_bytes(bytes: &[u8], dir: &Path) -> Result<String, String> {
    let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    place(&image, dir)
}

fn place(image: &image::DynamicImage, dir: &Path) -> Result<String, String> {
    let side = image.width().min(image.height());
    if side == 0 {
        return Err("画像が空です".to_owned());
    }
    let x = (image.width() - side) / 2;
    let y = (image.height() - side) / 2;
    let square = image.crop_imm(x, y, side, side).resize_exact(
        IMAGE_SIZE,
        IMAGE_SIZE,
        image::imageops::FilterType::Lanczos3,
    );
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let file = format!("{}.png", uuid::Uuid::new_v4());
    square
        .save_with_format(dir.join(&file), image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok(file)
}

/// スマホの画面へ出すアイコンの大きさ（px）。
const REMOTE_SIZE: u32 = 64;

/// スマホの画面へ出す、小さくしたアイコンの data URL。画像が読めないときは、テンプレート `fallback` にします。
pub(crate) fn data_url(avatar: &Avatar, fallback: usize, dir: Option<&Path>) -> Option<String> {
    let imported = match avatar {
        Avatar::Image(file) => dir.and_then(|dir| image::open(dir.join(file)).ok()),
        Avatar::Template(_) => None,
    };
    let image = match imported {
        Some(image) => image,
        None => {
            let index = match avatar {
                Avatar::Template(index) => *index,
                Avatar::Image(_) => fallback,
            };
            image::load_from_memory(IMAGES[index % TEMPLATES].1).ok()?
        }
    };
    small_png(&image, REMOTE_SIZE)
}

/// 画像を `size` px 角に縮めた PNG の data URL。
pub(crate) fn small_png(image: &image::DynamicImage, size: u32) -> Option<String> {
    use base64::Engine as _;
    let small = image.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
    let mut png = std::io::Cursor::new(Vec::new());
    small.write_to(&mut png, image::ImageFormat::Png).ok()?;
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    Some(format!("data:image/png;base64,{data}"))
}

/// 取り込める画像の拡張子。
pub(crate) const EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

/// データ領域の中の、取り込んだ画像の置き場。
pub(crate) fn dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join("avatars")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn テンプレートの画像はどれも読め_128px_の透過画像() {
        for (key, bytes) in IMAGES {
            let image = image::load_from_memory(bytes).unwrap().to_rgba8();
            assert_eq!(image.dimensions(), (128, 128), "{key}");
            assert_eq!(image.get_pixel(0, 0).0[3], 0, "{key}");
        }
    }

    #[test]
    fn 保存の文字列は往復でき_おかしなものは読まない() {
        for avatar in [
            Avatar::Template(0),
            Avatar::Template(9),
            Avatar::Image("a-1.png".to_owned()),
        ] {
            assert_eq!(Avatar::from_id(&avatar.id()), Some(avatar));
        }
        for bad in [
            "template:10",
            "template:x",
            "image:../a.png",
            "image:",
            "image:.x",
            "other",
        ] {
            assert_eq!(Avatar::from_id(bad), None, "{bad}");
        }
        assert_eq!(Avatar::default_for("abc"), Avatar::default_for("abc"));
    }

    #[test]
    fn 取り込んだ画像は真ん中を正方形にして_128px_にする() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("wide.png");
        let mut wide = image::RgbaImage::from_pixel(300, 100, image::Rgba([255, 0, 0, 255]));
        // 真ん中だけ青にして、切り抜く場所を確かめる。
        for x in 100..200 {
            for y in 0..100 {
                wide.put_pixel(x, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        wide.save(&source).unwrap();
        let file = import(&source, &dir_in(dir.path())).unwrap();
        let saved = image::open(dir_in(dir.path()).join(&file))
            .unwrap()
            .to_rgba8();
        assert_eq!(saved.dimensions(), (128, 128));
        assert_eq!(saved.get_pixel(64, 64).0, [0, 0, 255, 255]);
        assert!(import(&dir.path().join("none.png"), dir.path()).is_err());
    }
}
