//! アイコンとスタンプの絵のデータと、スマホの画面へ出す小さな画像。Mac の画面に描くのは `avatar` と `stamp_view` です。

use crate::{
    avatar_id::{Avatar, TEMPLATES},
    stamp::{BUILTIN, Look, Stamp},
};
use std::path::Path;

/// テンプレートの画像（作者が用意したもので、128px の透過 PNG）。並びは保存した `template:N` の番号です。
pub(crate) const AVATARS: [(&str, &[u8]); TEMPLATES] = [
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

/// 同梱のスタンプの画像（`BUILTIN` と同じ並び。作者が用意したもので、128px の透過 PNG）。
pub(crate) const STAMPS: [&[u8]; BUILTIN.len()] = [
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

/// スマホの画面へ出すアイコンの大きさ（px）。
const AVATAR_SIZE: u32 = 64;

/// スマホの画面へ出すスタンプの大きさ（px）。
const STAMP_SIZE: u32 = 72;

/// スマホの画面へ出す、小さくしたアイコンの data URL。画像が読めないときは、テンプレート `fallback` にします。
pub(crate) fn avatar_url(avatar: &Avatar, fallback: usize, dir: Option<&Path>) -> Option<String> {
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
            image::load_from_memory(AVATARS[index % TEMPLATES].1).ok()?
        }
    };
    small_png(&image, AVATAR_SIZE)
}

/// スマホの画面へ出す、小さくしたスタンプの data URL。画像が読めなければ `None`（スマホは名前の頭の字で出す）。
pub(crate) fn stamp_url(stamp: &Stamp, dir: Option<&Path>) -> Option<String> {
    let image = match &stamp.look {
        Look::Image(file) => image::open(dir?.join(file)).ok()?,
        Look::Builtin(index) => image::load_from_memory(STAMPS[index % BUILTIN.len()]).ok()?,
    };
    small_png(&image, STAMP_SIZE)
}

/// 画像を `size` px 角に縮めた PNG の data URL。
fn small_png(image: &image::DynamicImage, size: u32) -> Option<String> {
    use base64::Engine as _;
    let small = image.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
    let mut png = std::io::Cursor::new(Vec::new());
    small.write_to(&mut png, image::ImageFormat::Png).ok()?;
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    Some(format!("data:image/png;base64,{data}"))
}

/// 取り込んだ画像の大きさ（px）。
pub(crate) const IMAGE_SIZE: u32 = 128;

/// 画像のファイルの中身を取り込みます（スマホから届いた画像。形は `import` と同じ）。
pub(crate) fn import_bytes(bytes: &[u8], dir: &Path) -> Result<String, String> {
    let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    place(&image, dir)
}

pub(crate) fn place(image: &image::DynamicImage, dir: &Path) -> Result<String, String> {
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
