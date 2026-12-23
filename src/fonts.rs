//! 文字の書体。UI は Slack と同じ組み合わせ（英数字は Lato、日本語は Noto Sans JP）、等幅は JetBrains Mono です。
//!
//! どれもアプリに同梱するので（SIL Open Font License。許諾の文は `assets/fonts/*-OFL.txt`）、OS の言語や入っている
//! 書体で見た目が変わりません。並びは前にあるものほど優先します。
//!
//! - UI: Lato → Noto Sans JP。Noto Sans JP にも英数字があるので、Lato を必ず前に置きます。
//! - 太字: 同じ並びの太さ 700（[`bold`]）。
//! - 等幅: JetBrains Mono。日本語は後ろに置いた Noto Sans JP が描きます。
//! - どれにも無い字（ハングル・簡体字・☐ など）は、OS の書体から補います（eframe の `system_font_fallback`）。

use eframe::egui::{
    self, FontData, FontDefinitions, FontFamily,
    epaint::text::{FontTweak, VariationCoords},
};
use std::sync::Arc;

const MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
pub(crate) const LATO: &[u8] = include_bytes!("../assets/fonts/Lato-Regular.ttf");
pub(crate) const LATO_BOLD: &[u8] = include_bytes!("../assets/fonts/Lato-Bold.ttf");
/// 太さの軸（`wght` 100〜900）を持つ 1 つのファイル。普通と太字の両方をここから描きます。
const NOTO_SANS_JP: &[u8] = include_bytes!("../assets/fonts/NotoSansJP-Variable.ttf");

/// 普通と太字の太さ（Slack の `font-weight` と同じ）。
const REGULAR_WEIGHT: f32 = 400.0;
const BOLD_WEIGHT: f32 = 700.0;

/// 太字の書体の並びの名前。
pub(crate) fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// 同梱の書体を入れます。
pub(crate) fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
}

fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    for (name, data) in [
        ("jetbrains-mono", FontData::from_static(MONO)),
        ("lato", FontData::from_static(LATO)),
        ("lato-bold", FontData::from_static(LATO_BOLD)),
        ("noto-sans-jp", noto_sans_jp(REGULAR_WEIGHT)),
        ("noto-sans-jp-bold", noto_sans_jp(BOLD_WEIGHT)),
    ] {
        fonts.font_data.insert(name.to_owned(), Arc::new(data));
    }

    // 後ろに残す egui の既定の書体は、絵文字などの補いに使います。
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    mono.insert(0, "jetbrains-mono".to_owned());
    mono.push("noto-sans-jp".to_owned());

    let ui = fonts.families.entry(FontFamily::Proportional).or_default();
    let with_defaults = |names: [&str; 2]| -> Vec<String> {
        names
            .into_iter()
            .map(str::to_owned)
            .chain(ui.iter().cloned())
            .collect()
    };
    let bold_ui = with_defaults(["lato-bold", "noto-sans-jp-bold"]);
    *ui = with_defaults(["lato", "noto-sans-jp"]);
    fonts.families.insert(bold(), bold_ui);
    fonts
}

/// 太さ `weight` の Noto Sans JP。
fn noto_sans_jp(weight: f32) -> FontData {
    let mut coords = VariationCoords::default();
    coords.push(*b"wght", weight);
    FontData::from_static(NOTO_SANS_JP).tweak(FontTweak {
        coords,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::FontId;

    #[test]
    fn 英数字は_lato_日本語は_noto_sans_jp_が描く() {
        let fonts = definitions();
        let head = |family: &FontFamily| fonts.families[family][..2].to_vec();
        assert_eq!(head(&FontFamily::Proportional), ["lato", "noto-sans-jp"]);
        assert_eq!(head(&bold()), ["lato-bold", "noto-sans-jp-bold"]);
        let mono = &fonts.families[&FontFamily::Monospace];
        assert_eq!(mono.first().unwrap(), "jetbrains-mono");
        assert_eq!(mono.last().unwrap(), "noto-sans-jp");
    }

    #[test]
    fn 日本語はどの並びにもある() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for family in [FontFamily::Proportional, FontFamily::Monospace, bold()] {
                let id = FontId::new(15.0, family.clone());
                assert!(
                    ui.fonts_mut(|fonts| fonts.has_glyphs(&id, "Agあア漢字、。「」（）＋")),
                    "{family:?}"
                );
            }
        });
        output.textures_delta.clear();
    }
}
