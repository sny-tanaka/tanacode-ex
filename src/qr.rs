//! 画面に出す QR コード（遠隔操作の「端末を追加」の URL）。
//!
//! 絵は 1 マスを 1 画素で作り、出すときに `TextureOptions::NEAREST` で広げます。1 マスが画面の画素のちょうど何倍かに
//! なる大きさ（`side`）で出すので、マスの幅がそろい、縁もにじみません。画面の配色によらず、白地に黒で描きます
//! （地と字の明るさが逆だと、読めないカメラがあるため）。

use eframe::egui::{Color32, ColorImage};
use qrcode::{Color, QrCode};

/// まわりの空き（マスの数）。QR コードの規格が求める幅で、暗い画面の上でも端を見つけられるようにします。
const QUIET: usize = 4;

/// `text` の QR コード。まわりの空きも入った正方形です。長すぎて QR コードに入らなければ `None`。
pub(crate) fn image(text: &str) -> Option<ColorImage> {
    let code = QrCode::new(text).ok()?;
    let width = code.width();
    let side = width + 2 * QUIET;
    let mut pixels = vec![Color32::WHITE; side * side];
    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == Color::Dark {
                pixels[(y + QUIET) * side + x + QUIET] = Color32::BLACK;
            }
        }
    }
    Some(ColorImage::new([side, side], pixels))
}

/// 一辺 `modules` マスの絵を出す一辺（画面の点）。`points` を超えない中でいちばん大きく、1 マスが画面の画素の整数倍に
/// なる大きさです。
pub(crate) fn side(modules: usize, points: f32, pixels_per_point: f32) -> f32 {
    let modules = modules.max(1) as f32;
    let scale = (points * pixels_per_point / modules).floor().max(1.0);
    scale * modules / pixels_per_point
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://mac.example.ts.net/#pair=48203917";

    #[test]
    fn まわりを白く空けて_3_つの角に目印がある() {
        let image = image(LINK).unwrap();
        let side = image.size[0];
        assert_eq!(image.size[1], side);
        let dark = |x: usize, y: usize| image.pixels[y * side + x] == Color32::BLACK;
        for i in 0..side {
            for edge in 0..QUIET {
                let far = side - 1 - edge;
                assert!(!dark(i, edge) && !dark(i, far) && !dark(edge, i) && !dark(far, i));
            }
        }
        // 目印: 7 マス四方の黒い枠の中に、白い 1 マスをはさんで、3 マス四方の黒。
        let far = side - QUIET - 7;
        for (left, top) in [(QUIET, QUIET), (far, QUIET), (QUIET, far)] {
            for y in 0..7usize {
                for x in 0..7usize {
                    let ring = x.abs_diff(3).max(y.abs_diff(3));
                    assert_eq!(dark(left + x, top + y), ring != 2, "{left} {top} {x} {y}");
                }
            }
        }
    }

    #[test]
    fn コードが違えば絵も違い_長すぎれば出さない() {
        let other = "https://mac.example.ts.net/#pair=48203918";
        assert_ne!(image(LINK).unwrap().pixels, image(other).unwrap().pixels);
        assert!(image(&"a".repeat(5000)).is_none());
    }

    #[test]
    fn 一マスは画面の画素の整数倍で_決めた大きさを超えない() {
        for modules in [29, 37, 41, 57] {
            for pixels_per_point in [1.0, 1.5, 2.0] {
                let side = side(modules, 180.0, pixels_per_point);
                let scale = side * pixels_per_point / modules as f32;
                assert!((scale - scale.round()).abs() < 0.001, "{modules} {scale}");
                assert!(scale >= 2.9 && side <= 180.0, "{modules} {side}");
            }
        }
    }
}
