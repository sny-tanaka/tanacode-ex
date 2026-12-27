//! 投稿に付けるスタンプ（リアクション）。
//!
//! スタンプには「意味」があり、エージェントの投稿に付けると、その意味を添えて投稿したエージェントに届き、
//! エージェントはそれを受けて動き始めます（例: LGTM は承認、No は却下）。気持ちを示すだけのスタンプは持ちません。
//! スタンプが持つのは「見た目」「名前」「意味」の 3 つだけで、同梱のものも自作のものも同じ形です。
//! 同梱のスタンプの見た目は、作者が用意した画像（`assets/stamps/`）をアプリに埋め込んだものです。
//! 利用者は画像・名前・意味で自作のスタンプを足せます。自作のスタンプの名前と意味はデータベースの
//! `stamps` に、その画像はデータ領域の `stamps/` に置きます（データベースには `stamps/…` のパスだけ）。

use crate::l10n::L10n;
use serde_json::Value;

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

/// 同梱のスタンプの、画像と文言の名前（`BUILTIN` と同じ並び）。
pub(crate) const KEYS: [&str; BUILTIN.len()] = [
    "lgtm", "no", "continue", "wait", "redo", "question", "shorter", "test", "make-pr", "seen",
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
            Look::Builtin(index) => l.t(&format!("stamp_label_{}", KEYS[index])),
            Look::Image(_) => self.name.clone(),
        }
    }

    /// 画面に出す意味。エージェントには `meaning` をそのまま届けます。
    pub(crate) fn shown_meaning(&self, l: &L10n) -> String {
        match self.look {
            Look::Builtin(index) => l.t(&format!("stamp_means_{}", KEYS[index])),
            Look::Image(_) => self.meaning.clone(),
        }
    }
}

/// 投稿に保存したスタンプの名前から、画面に出す名前を作ります（自作のスタンプは保存した名前のまま）。
pub(crate) fn label(name: &str, l: &L10n) -> String {
    match BUILTIN.iter().position(|(builtin, _)| *builtin == name) {
        Some(index) => l.t(&format!("stamp_label_{}", KEYS[index])),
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

/// 選べるスタンプ（同梱が先）。`Core::stamps` と `Public::stamps` の中身。`removing` は、削除を待っている自作のスタンプの名前。
pub(crate) fn selectable(custom: &[Stamp], removing: &[String]) -> Vec<Stamp> {
    let mut stamps = all(custom);
    stamps.retain(|stamp| !removing.contains(&stamp.name));
    stamps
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
    let shown = KEYS.iter().any(|key| {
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

#[cfg(test)]
mod tests {
    use super::*;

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
