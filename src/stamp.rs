//! 投稿に付けるスタンプ（リアクション）。
//!
//! スタンプには「意味」があり、エージェントの投稿に付けると、その意味を添えて投稿したエージェントに届き、
//! エージェントはそれを受けて動き始めます（例: LGTM は承認、No は却下）。気持ちを示すだけのスタンプは持ちません。
//! スタンプが持つのは「見た目」「名前」「意味」の 3 つだけで、同梱のものも自作のものも同じ形です。
//! 同梱のスタンプの見た目は、作者が用意した画像（`assets/stamps/`）をアプリに埋め込んだものです。
//! 利用者は画像・名前・意味で自作のスタンプを足せます。自作のスタンプの名前と意味はデータベースの
//! `stamps` に、その画像はデータ領域の `stamps/` に置きます（データベースには `stamps/…` のパスだけ）。

use crate::{app::L10n, avatar::Textures, theme, tokens::TextRole};
use eframe::egui::{self, Align2, CornerRadius, FontId, Rect, Ui};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 既読のスタンプの名前。人の投稿がエージェントの依頼に入ったとき、アプリがそのエージェントの名前で付けます。
/// エージェントが付けた既読は、知らせず、受信箱にも並べません（`channel::Reaction::news_from`）。
pub(crate) const SEEN: &str = "見ました";

/// 同梱のスタンプ（名前、意味）。
pub(crate) const BUILTIN: [(&str, &str); 10] = [
    ("LGTM", "承認。この内容で進めてよい"),
    ("No", "却下。この案はやめる"),
    ("続けて", "この方針のまま先へ進めて"),
    ("待って", "いったん手を止めて"),
    ("やり直し", "別のやり方でもう一度"),
    ("？", "よく分からないので説明して"),
    ("短く", "もっと短く・要点だけに"),
    ("テストして", "動作を確認して"),
    ("PR にして", "ここまでをプルリクエストにまとめて"),
    (SEEN, "見ました・受け取りました"),
];

/// スタンプの名前の長さの上限（字）。
pub(crate) const MAX_NAME: usize = 16;

/// スタンプの見た目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// 同梱の図形（`BUILTIN` と同じ並び）。
    Builtin(usize),
    /// 取り込んだ画像（`stamps/` の中のファイル名）。
    Image(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub look: Look,
    pub name: String,
    /// エージェントに名前と一緒に届ける意味。
    pub meaning: String,
}

impl Stamp {
    pub(crate) fn builtin(&self) -> bool {
        matches!(self.look, Look::Builtin(_))
    }

    /// 画面に出す名前。同梱のスタンプの `name` は投稿に保存する識別子なので、画面の言語の名前に置き換えます。
    pub(crate) fn label(&self, l: &L10n) -> String {
        match self.look {
            Look::Builtin(index) => l.t(&format!("stamp_label_{}", IMAGES[index].0)),
            Look::Image(_) => self.name.clone(),
        }
    }

    /// 画面に出す意味。エージェントには `meaning` をそのまま届けます。
    pub(crate) fn shown_meaning(&self, l: &L10n) -> String {
        match self.look {
            Look::Builtin(index) => l.t(&format!("stamp_means_{}", IMAGES[index].0)),
            Look::Image(_) => self.meaning.clone(),
        }
    }
}

/// 投稿に保存したスタンプの名前から、画面に出す名前を作ります（自作のスタンプは保存した名前のまま）。
pub(crate) fn label(name: &str, l: &L10n) -> String {
    match BUILTIN.iter().position(|(builtin, _)| *builtin == name) {
        Some(index) => l.t(&format!("stamp_label_{}", IMAGES[index].0)),
        None => name.to_owned(),
    }
}

/// 自作のスタンプの名前を使えない理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NameError {
    Empty,
    TooLong,
    BadCharacter,
    /// 同じ名前（入力した名前）が既にある。
    Taken(String),
}

impl NameError {
    /// 画面に出す文。
    pub(crate) fn text(&self, l: &L10n) -> String {
        match self {
            Self::Empty => l.t("stamp_name_empty"),
            Self::TooLong => l
                .t("stamp_name_too_long")
                .replace("{max}", &MAX_NAME.to_string()),
            Self::BadCharacter => l.t("stamp_name_bad_character"),
            Self::Taken(name) => l.t("stamp_name_taken").replace("{name}", name),
        }
    }
}

/// 同梱と自作を合わせたスタンプの一覧（同梱が先）。
pub(crate) fn all(custom: &[Stamp]) -> Vec<Stamp> {
    BUILTIN
        .iter()
        .enumerate()
        .map(|(index, (name, meaning))| Stamp {
            look: Look::Builtin(index),
            name: (*name).to_owned(),
            meaning: (*meaning).to_owned(),
        })
        .chain(custom.iter().cloned())
        .collect()
}

/// 名前でスタンプを探します。前後の空白と `:`、英字の大小は区別しません。
pub(crate) fn find(custom: &[Stamp], name: &str) -> Option<Stamp> {
    let key = normalize(name);
    all(custom)
        .into_iter()
        .find(|stamp| normalize(&stamp.name) == key)
}

fn normalize(name: &str) -> String {
    name.trim().trim_matches(':').trim().to_lowercase()
}

/// 新しく作るスタンプの名前を確かめます。使えないときは、その理由を返します。
///
/// 同梱のスタンプの表示名とも比べます。画面の言語をあとで変えても同じ名前が 2 つ並ばないように、両方の言語で見ます。
pub(crate) fn check_new_name(custom: &[Stamp], name: &str) -> Result<(), NameError> {
    check_name(custom, name, None)?;
    let shown = IMAGES.iter().any(|(key, _)| {
        [true, false].into_iter().any(|japanese| {
            let label = crate::locale::text_in(japanese, &format!("stamp_label_{key}"));
            normalize(&label) == normalize(name)
        })
    });
    if shown {
        return Err(NameError::Taken(name.trim().to_owned()));
    }
    Ok(())
}

/// 自作のスタンプの名前を確かめます。使えないときは、その理由を返します。以前に保存した名前を読むときにも使うので、
/// 同梱のスタンプの表示名とは比べません（比べるとスタンプが消える）。
fn check_name(custom: &[Stamp], name: &str, except: Option<&str>) -> Result<(), NameError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name.chars().count() > MAX_NAME {
        return Err(NameError::TooLong);
    }
    if name.contains(':') || name.contains('\n') {
        return Err(NameError::BadCharacter);
    }
    let taken = all(custom).iter().any(|stamp| {
        normalize(&stamp.name) == normalize(name)
            && except.is_none_or(|except| normalize(except) != normalize(name))
    });
    if taken {
        return Err(NameError::Taken(name.to_owned()));
    }
    Ok(())
}

/// 画像のファイル名として受け付けるか（ほかの場所を指せないよう、ファイル名だけ）。
fn plain_file(file: &str) -> bool {
    !file.is_empty()
        && !file.starts_with('.')
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// 前の版の設定（`settings.json`）から自作のスタンプを読みます。画像の無いもの、同梱や先のものと名前が重なるものは捨てます。
pub(crate) fn from_value(value: &Value) -> Vec<Stamp> {
    let mut custom: Vec<Stamp> = Vec::new();
    for item in value.as_array().into_iter().flatten() {
        let name = item["name"].as_str().unwrap_or_default().trim().to_owned();
        let Some(file) = item["image"].as_str().filter(|file| plain_file(file)) else {
            continue;
        };
        if check_name(&custom, &name, None).is_err() {
            continue;
        }
        custom.push(Stamp {
            look: Look::Image(file.to_owned()),
            name,
            meaning: item["meaning"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned(),
        });
    }
    custom
}

/// 自作のスタンプの画像を置く場所。
pub(crate) fn dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join("stamps")
}

/// 同梱のスタンプの画像（`BUILTIN` と同じ並び。作者が用意したもので、128px の透過 PNG）。
const IMAGES: [(&str, &[u8]); BUILTIN.len()] = [
    ("lgtm", include_bytes!("../assets/stamps/lgtm.png")),
    ("no", include_bytes!("../assets/stamps/no.png")),
    ("continue", include_bytes!("../assets/stamps/continue.png")),
    ("wait", include_bytes!("../assets/stamps/wait.png")),
    ("redo", include_bytes!("../assets/stamps/redo.png")),
    ("question", include_bytes!("../assets/stamps/question.png")),
    ("shorter", include_bytes!("../assets/stamps/shorter.png")),
    ("test", include_bytes!("../assets/stamps/test.png")),
    ("make-pr", include_bytes!("../assets/stamps/make-pr.png")),
    ("seen", include_bytes!("../assets/stamps/seen.png")),
];

/// スタンプの見た目を `rect` に描きます。画像が読めないときは、名前の頭の字で代わりに描きます。
pub(crate) fn paint(ui: &Ui, rect: Rect, stamp: &Stamp, textures: &Textures, dir: Option<&Path>) {
    let radius = CornerRadius::same((rect.width() * 0.22).round() as u8);
    let texture = match &stamp.look {
        Look::Image(file) => textures.get(ui.ctx(), dir, file),
        Look::Builtin(index) => {
            let (key, bytes) = IMAGES[index % BUILTIN.len()];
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
        Look::Builtin(index) => image::load_from_memory(IMAGES[index % BUILTIN.len()].1).ok()?,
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
        for (key, bytes) in IMAGES {
            let image = image::load_from_memory(bytes).unwrap().to_rgba8();
            assert_eq!(image.dimensions(), (128, 128), "{key}");
            assert_eq!(image.get_pixel(0, 0).0[3], 0, "{key}");
        }
    }

    fn custom(name: &str) -> Stamp {
        Stamp {
            look: Look::Image(
                format!("{name}.png")
                    .replace("急ぎ", "a")
                    .replace("見て", "b"),
            ),
            name: name.to_owned(),
            meaning: "急いで".to_owned(),
        }
    }

    #[test]
    fn 同梱のスタンプは意味を持ち_名前で探せる() {
        let stamps = all(&[custom("急ぎ")]);
        assert_eq!(stamps.len(), 11);
        assert!(
            stamps
                .iter()
                .all(|stamp| stamp.builtin() || stamp.name == "急ぎ")
        );
        assert!(stamps.iter().all(|stamp| !stamp.meaning.is_empty()));
        assert_eq!(find(&[], " :lgtm: ").unwrap().name, "LGTM");
        assert_eq!(find(&[custom("急ぎ")], "急ぎ").unwrap().meaning, "急いで");
        assert!(find(&[], "なし").is_none());
    }

    #[test]
    fn 自作のスタンプの名前は重ならず_長すぎない() {
        let list = vec![custom("急ぎ")];
        assert!(check_name(&list, "lgtm", None).is_err());
        assert!(check_name(&list, "急ぎ", None).is_err());
        assert!(check_name(&list, "急ぎ", Some("急ぎ")).is_ok());
        assert!(check_name(&list, "  ", None).is_err());
        assert!(check_name(&list, "a:b", None).is_err());
        assert!(check_name(&list, &"あ".repeat(MAX_NAME + 1), None).is_err());
        assert!(check_name(&list, "レビューして", None).is_ok());
    }

    #[test]
    fn 前の版の設定の自作のスタンプを読み_おかしなものは捨てる() {
        let broken = serde_json::json!([
            { "name": "LGTM", "image": "a.png" },
            { "name": "x", "image": "../secret" },
            { "name": "x" },
            { "name": "y", "image": "y.png" },
            "壊れている"
        ]);
        let read = from_value(&broken);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].name, "y");
    }
}
