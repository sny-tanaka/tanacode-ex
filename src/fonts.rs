//! 文字の書体。tanacode の `--font-ui`（OS の UI の書体）と `--font-mono`（JetBrains Mono）に合わせます。
//!
//! - 等幅: JetBrains Mono（OFL）を同梱して使います。
//! - UI: OS の UI の書体（macOS は SF、Windows は Segoe UI など）を探して先頭に置きます。
//!   見つからなければ egui の書体のまま。
//! - 日本語: tanacode と同じく ヒラギノ角ゴシック（Hiragino Sans、なければ ProN）を名前で選び、UI の書体の
//!   すぐ後ろに置きます。普通は W3、太字は W6。等幅の並びの後ろにも普通の太さを置きます。ヒラギノがなければ
//!   OS の書体から補います（eframe の `system_font_fallback`）。日本語の書体は大きいので同梱しません。
//! - 太字: 同じ UI の書体の太さ 600 を [`bold`] の書体の並びに置きます。見つからなければ普通の太さです。
//!
//! OS の書体を探すのは数百ミリ秒かかることがあるので、裏で探し、見つかったら差し込みます。

use eframe::egui::{
    self, FontData, FontDefinitions, FontFamily,
    epaint::text::{FontInsert, FontPriority, FontTweak, InsertFontFamily, VariationCoords},
};
use fontique::{
    Attributes, Collection, CollectionOptions, FallbackKey, FontStyle, FontWeight, FontWidth,
    GenericFamily, QueryFamily, Script, SourceCache, SourceCacheOptions,
};
use std::sync::Arc;

const MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

/// 太字の書体の並びの名前。
pub(crate) fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// 等幅（JetBrains Mono）と太字の並びを入れます。すぐ済みます。
pub(crate) fn install_base(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "jetbrains-mono".to_owned(),
        Arc::new(FontData::from_static(MONO)),
    );
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "jetbrains-mono".to_owned());
    let proportional = fonts.families[&FontFamily::Proportional].clone();
    fonts.families.insert(bold(), proportional);
    ctx.set_fonts(fonts);
    bump(ctx);
}

/// 書体の世代を置く、egui の一時データの鍵。
fn generation_id() -> egui::Id {
    egui::Id::NULL.with("fonts_generation")
}

/// 書体の世代（窓の `Context` ごと。差し込むたびに進む。字の大きさが変わるので、覚えた行の高さを捨てる目印。
/// `virtual_rows`）。アプリ全体の数にしないのは、テストで同時に作るほかの画面の書体と混ぜないため。
pub(crate) fn generation(ctx: &egui::Context) -> u64 {
    ctx.data(|data| data.get_temp::<u64>(generation_id()))
        .unwrap_or(0)
}

/// 書体の世代を進めます。
fn bump(ctx: &egui::Context) {
    ctx.data_mut(|data| *data.get_temp_mut_or_default::<u64>(generation_id()) += 1);
}

/// OS の UI の書体を裏で探し、見つかったら普通と太字の並びの先頭に差し込みます。
/// [`install_base`] のあとに呼びます（`set_fonts` は差し込んだものを消すため）。
pub(crate) fn install_system(ctx: &egui::Context) {
    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("ui-font".to_owned())
        .spawn(move || {
            for insert in system_ui_fonts() {
                ctx.add_font(insert);
            }
            bump(&ctx);
            ctx.request_repaint();
        });
}

/// OS の UI の書体を、今の糸で探して差し込みます（画面の写真を撮るテストで、Mac と同じ書体にするため）。
#[cfg(test)]
pub(crate) fn install_system_blocking(ctx: &egui::Context) {
    for insert in system_ui_fonts() {
        ctx.add_font(insert);
    }
    bump(ctx);
}

/// tanacode の `--font-ui` で日本語を描く書体。前にあるものほど優先します（macOS）。
const JAPANESE_FAMILIES: &[&str] = &["Hiragino Sans", "Hiragino Kaku Gothic ProN"];

/// ヒラギノ角ゴシック ProN。W3 と W6 だけを持つので、その太さを「普通」と「太字」の目安にします。
const JAPANESE_REFERENCE: &str = "Hiragino Kaku Gothic ProN";

/// OS の UI の書体（普通と太字）と、日本語の書体（普通と太字）。
///
/// UI の書体はラテン文字を持つ `system-ui` の、太さ 400 と 600 にいちばん近いもの。
///
/// 日本語は tanacode の `--font-ui` と同じく、名前で ヒラギノ角ゴシック（Hiragino Sans、なければ ProN）を選び、
/// UI の書体のすぐ後ろに置きます（ラテン文字は UI の書体が描き、日本語と全角の記号だけこちらで描きます）。
/// OS の言語に任せると、英語の macOS では漢字が中国語の書体になることがあるためです。太さは Chrome の
/// `font-weight: 400` と `600` と同じく W3 と W6 を使います。ヒラギノがない OS では、普通の太さは OS の書体の
/// 補い（eframe の `system_font_fallback`）に任せ、太字だけ日本語の既定の書体から太さ 600 前後を選びます。
fn system_ui_fonts() -> Vec<FontInsert> {
    let mut collection = Collection::new(CollectionOptions {
        shared: false,
        system_fonts: true,
    });
    let mut cache = SourceCache::new(SourceCacheOptions::default());
    let mut found = Vec::new();
    let ui = families(
        &mut collection,
        &mut cache,
        &[GenericFamily::SystemUi, GenericFamily::SansSerif],
        None,
        "Aag",
    );
    // 普通と太字は同じ家族から選びます（太字を持つ家族を優先）。
    let bold_ui = ui.iter().find(|info| has_weight(info, 600.0));
    let regular_ui = bold_ui.or(ui.first());

    let japanese = JAPANESE_FAMILIES
        .iter()
        .find_map(|name| collection.family_by_name(name));
    let (regular_weight, bold_weight) = collection
        .family_by_name(JAPANESE_REFERENCE)
        .and_then(|info| {
            japanese_weights(
                info.fonts()
                    .iter()
                    .filter(|font| font.style() == FontStyle::Normal)
                    .map(|font| font.weight().value()),
            )
        })
        .unwrap_or((400.0, 600.0));

    // `FontPriority::Highest` は先頭に差し込むので、日本語を先に差し込み、UI の書体をその前に置きます。
    if let Some(info) = &japanese {
        let mut families = vec![InsertFontFamily {
            family: FontFamily::Monospace,
            priority: FontPriority::Lowest,
        }];
        families.push(InsertFontFamily {
            family: FontFamily::Proportional,
            priority: if regular_ui.is_some() {
                FontPriority::Highest
            } else {
                FontPriority::Lowest
            },
        });
        found.extend(weighted(
            info,
            &mut cache,
            regular_weight,
            "japanese",
            families,
        ));
    }
    if let Some(info) = regular_ui {
        found.extend(weighted(
            info,
            &mut cache,
            400.0,
            "system-ui",
            vec![InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Highest,
            }],
        ));
    }

    let japanese_bold = japanese
        .filter(|info| has_weight(info, bold_weight))
        .or_else(|| {
            families(
                &mut collection,
                &mut cache,
                &[GenericFamily::SansSerif],
                Some(FallbackKey::from((Script::from_bytes(*b"Hira"), "ja"))),
                "あ漢",
            )
            .into_iter()
            .find(|info| has_weight(info, 600.0))
        });
    if let Some(info) = japanese_bold {
        found.extend(weighted(
            &info,
            &mut cache,
            bold_weight,
            "japanese-bold",
            vec![InsertFontFamily {
                family: bold(),
                priority: if bold_ui.is_some() {
                    FontPriority::Highest
                } else {
                    FontPriority::Lowest
                },
            }],
        ));
    }
    if let Some(info) = bold_ui {
        found.extend(weighted(
            info,
            &mut cache,
            600.0,
            "system-ui-bold",
            vec![InsertFontFamily {
                family: bold(),
                priority: FontPriority::Highest,
            }],
        ));
    }
    found
}

/// 日本語の「普通」と「太字」の太さ。目安の書体（W3 と W6 だけを持つ）の太さから、いちばん細いものと
/// いちばん太いものを選びます。OS によって W3 を 300 とするか 400 とするかが違うため、決め打ちにしません。
fn japanese_weights(weights: impl Iterator<Item = f32>) -> Option<(f32, f32)> {
    weights.fold(None, |range, weight| match range {
        None => Some((weight, weight)),
        Some((min, max)) => Some((f32::min(min, weight), f32::max(max, weight))),
    })
}

/// `families`（と、あれば `fallback` の書体）のうち、`sample` の字をすべて持つ書体の家族を、よい順に。
fn families(
    collection: &mut Collection,
    cache: &mut SourceCache,
    families: &[GenericFamily],
    fallback: Option<FallbackKey>,
    sample: &str,
) -> Vec<fontique::FamilyInfo> {
    let mut ids = Vec::new();
    {
        let mut query = collection.query(cache);
        query.set_families(families.iter().copied().map(QueryFamily::Generic));
        if let Some(key) = fallback {
            query.set_fallbacks(key);
        }
        query.set_attributes(Attributes::new(
            FontWidth::NORMAL,
            FontStyle::Normal,
            FontWeight::NORMAL,
        ));
        query.matches_with(|candidate| {
            let has = candidate
                .charmap()
                .is_some_and(|map| sample.chars().all(|c| map.map(c).is_some()));
            if has && !ids.contains(&candidate.family.0) {
                ids.push(candidate.family.0);
            }
            fontique::QueryStatus::Continue
        });
    }
    ids.into_iter()
        .filter_map(|id| collection.family(id))
        .collect()
}

/// 家族が `weight` の太さを（太さの軸か、近い太さの書体で）持つか。太字を持たない家族を太字に使うと、
/// 普通の字と見分けがつかないためです。
fn has_weight(info: &fontique::FamilyInfo, weight: f32) -> bool {
    info.fonts().iter().any(|font| {
        font.style() == FontStyle::Normal
            && (font.has_weight_axis() && axis_covers(font, weight)
                || (weight - 50.0..=weight + 150.0).contains(&font.weight().value()))
    })
}

fn axis_covers(font: &fontique::FontInfo, weight: f32) -> bool {
    let wght = u32::from_be_bytes(*b"wght");
    font.axes().iter().any(|axis| {
        u32::from_be_bytes(axis.tag.to_be_bytes()) == wght
            && (axis.min..=axis.max).contains(&weight)
    })
}

/// 家族の中で `weight` にいちばん近い書体（太さの軸があれば、軸の値をその太さにする）。
fn weighted(
    info: &fontique::FamilyInfo,
    cache: &mut SourceCache,
    weight: f32,
    name: &str,
    families: Vec<InsertFontFamily>,
) -> Option<FontInsert> {
    let wght = u32::from_be_bytes(*b"wght");
    let gap = |font: &fontique::FontInfo| {
        let axis = font
            .axes()
            .iter()
            .find(|axis| u32::from_be_bytes(axis.tag.to_be_bytes()) == wght);
        match axis {
            Some(axis) if (axis.min..=axis.max).contains(&weight) => 0.0,
            _ => (font.weight().value() - weight).abs(),
        }
    };
    let font = info
        .fonts()
        .iter()
        .filter(|font| font.style() == FontStyle::Normal)
        .min_by(|a, b| gap(a).total_cmp(&gap(b)))?;
    let blob = font.load(Some(cache))?;
    let mut coords = VariationCoords::default();
    if font.has_weight_axis() {
        coords.push(wght, weight);
    }
    let (blob, _) = blob.into_raw_parts();
    Some(FontInsert {
        name: name.to_owned(),
        data: FontData::from_blob(blob, font.index()).tweak(FontTweak {
            coords,
            ..Default::default()
        }),
        families,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 日本語の普通と太字は目安の書体のいちばん細いものと太いもの() {
        assert_eq!(
            japanese_weights([600.0, 300.0].into_iter()),
            Some((300.0, 600.0))
        );
        assert_eq!(
            japanese_weights([400.0, 700.0].into_iter()),
            Some((400.0, 700.0))
        );
        assert_eq!(japanese_weights(std::iter::empty()), None);
    }
}
