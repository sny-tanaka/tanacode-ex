//! グラデーションと動き。tanacode の `global.css` の決まりを、そのまま写したものです。
//!
//! グラデーションは「エージェントが動いている場所」と「いま選んでいる場所」だけに使います
//! （入力欄の枠・実行中のツールカードの枠・エディタの選択中タブの上辺・チャットの見出しの印・
//! ぐるぐる・進行中の文字）。それ以外の場所は単色です。例外は左下の利用枠の輪（`RingHue`）だけで、
//! 動いている印と取り違えないよう、橙を使わず、流しません。

use crate::{theme, tokens};
use eframe::egui::{
    self, Color32, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2,
    epaint::{Mesh, PathShape, PathStroke},
    text::{LayoutJob, TextFormat},
};
use std::f32::consts::TAU;
use std::time::Duration;

// tanacode の --grad の 3 色（--claude → --ide → --blue）。
const GRAD_A: Color32 = theme::AGENT;
const GRAD_B: Color32 = theme::IDE;
const GRAD_C: Color32 = theme::BLUE;

/// 進行中の文字と、実行中のツールカードの枠が 1 周する秒数（`grad-flow 3s`）。
pub(crate) const FLOW_SECS: f32 = 3.0;
/// 入力欄の枠が 1 周する秒数（`grad-flow-border 6s`）。
pub(crate) const INPUT_FLOW_SECS: f32 = 6.0;
/// チャットの見出しの印が 1 周する秒数（`grad-flow 2.4s`）。
const MARK_FLOW_SECS: f32 = 2.4;
/// ぐるぐるが 1 回転する秒数（`spin 0.9s`）。
const SPIN_SECS: f32 = 0.9;

fn mix(from: Color32, to: Color32, t: f32) -> Color32 {
    from.lerp_to_gamma(to, t.clamp(0.0, 1.0))
}

/// `--grad`: 左から右へ、#d4835c → #9083cf（55%）→ #6d9ccf。
pub(crate) fn grad(t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.55 {
        mix(GRAD_A, GRAD_B, t / 0.55)
    } else {
        mix(GRAD_B, GRAD_C, (t - 0.55) / 0.45)
    }
}

/// `--grad-short`: #d4835c → #6d9ccf。
pub(crate) fn grad_short(t: f32) -> Color32 {
    mix(GRAD_A, GRAD_C, t)
}

/// 利用枠の輪の色の組。`stops` は満ちた所の始まり・真ん中・終わりの色、`text` は輪の中の割合の字の色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RingHue {
    stops: [Color32; 3],
    pub(crate) text: Color32,
}

// 色はロゴ（`assets/logo-text.svg`・`assets/icon.svg`）の青緑・青・紫・桃。手前の黄（`WARN`）と達した赤（`DANGER`）に
// 紛れる橙と赤は使いません。
const LOGO_TEAL: Color32 = Color32::from_rgb(0x6b, 0xe8, 0xe9);
const LOGO_BLUE: Color32 = Color32::from_rgb(0x55, 0xaa, 0xf3);
const LOGO_PERIWINKLE: Color32 = Color32::from_rgb(0x8f, 0xa2, 0xee);
const LOGO_PURPLE: Color32 = Color32::from_rgb(0xb7, 0x8d, 0xf5);
const LOGO_PINK: Color32 = Color32::from_rgb(0xe5, 0x6f, 0xcc);

impl RingHue {
    /// Claude Code: 青緑 → 青 → 紫。
    pub(crate) const CLAUDE: Self = Self {
        stops: [LOGO_TEAL, LOGO_BLUE, LOGO_PURPLE],
        text: LOGO_TEAL,
    };
    /// Codex: 青 → 紫 → 桃。
    pub(crate) const CODEX: Self = Self {
        stops: [LOGO_PERIWINKLE, LOGO_PURPLE, LOGO_PINK],
        text: LOGO_PURPLE,
    };
    /// そのほかの接続: 青緑 → 青 → 青紫（いまは利用枠の届く接続が無い）。
    pub(crate) const OTHER: Self = Self {
        stops: [LOGO_TEAL, LOGO_BLUE, LOGO_PERIWINKLE],
        text: LOGO_BLUE,
    };

    /// 満ちた所の、始まりから終わりまでの `along`（0〜1）の位置の色。
    pub(crate) fn at(self, along: f32) -> Color32 {
        let [start, middle, end] = self.stops;
        if along < 0.5 {
            mix(start, middle, along * 2.0)
        } else {
            mix(middle, end, along * 2.0 - 1.0)
        }
    }
}

/// 真上から時計回りに `ratio`（0〜1 周）だけ、端の丸い弧を描きます。`color` は弧の始まりから終わりまで（0〜1）の
/// 位置の色。動かしません。
pub(crate) fn paint_arc(
    ui: &Ui,
    center: Pos2,
    radius: f32,
    thickness: f32,
    ratio: f32,
    color: impl Fn(f32) -> Color32 + Copy + Send + Sync + 'static,
) {
    let ratio = ratio.clamp(0.0, 1.0);
    if ratio <= 0.0 {
        return;
    }
    /// 1 周の刻み。
    const STEPS: f32 = 64.0;
    let steps = (STEPS * ratio).ceil().max(1.0) as usize;
    let at = |turn: f32| center + radius * Vec2::angled(TAU * (turn - 0.25));
    let points: Vec<Pos2> = (0..=steps)
        .map(|step| at(ratio * step as f32 / steps as f32))
        .collect();
    let stroke = PathStroke::new_uv(thickness, move |_bounds: Rect, pos: Pos2| {
        let offset = pos - center;
        let turn = (offset.x.atan2(-offset.y) / TAU).rem_euclid(1.0);
        // 線のにじみは弧の端の少し外にも出る。始まりより手前に出た分は、始まりの色にする。
        color(if turn > (1.0 + ratio) / 2.0 {
            0.0
        } else {
            (turn / ratio).min(1.0)
        })
    });
    let painter = ui.painter();
    if ratio >= 1.0 {
        // 閉じた輪に端は無い（最後の点は始まりと同じなので除く）。
        let ring = points[..steps].to_vec();
        painter.add(Shape::Path(PathShape::closed_line(ring, stroke)));
        return;
    }
    painter.add(Shape::Path(PathShape::line(points, stroke)));
    painter.circle_filled(at(0.0), thickness / 2.0, color(0.0));
    painter.circle_filled(at(ratio), thickness / 2.0, color(1.0));
}

/// `--grad-flow`: 端がつながる並び（#d4835c → #9083cf → #6d9ccf → #9083cf → #d4835c）。
pub(crate) fn flow(t: f32) -> Color32 {
    let t = t.rem_euclid(1.0) * 4.0;
    match t as u32 {
        0 => mix(GRAD_A, GRAD_B, t),
        1 => mix(GRAD_B, GRAD_C, t - 1.0),
        2 => mix(GRAD_C, GRAD_B, t - 2.0),
        _ => mix(GRAD_B, GRAD_A, t - 3.0),
    }
}

/// 確認待ちの点の輪を進める間隔（毎秒 15 回）。1.6 秒（`LOOP_PULSE`）かけて広がって消える輪は、これで
/// 足ります。人の答えを何時間も待つことがあるので、毎フレームは描きません。
pub(crate) const PULSE_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 15);

/// 流れるグラデーションを進める間隔（毎秒 20 回）。いちばん速い流れ（進行中の文字・ツールカードの枠の 3 秒、
/// 見出しの印の 2.4 秒で 1 周）でも、1 回に進むのは 1 周の 2% ほどで、色がにじむように動いて見えます（入力欄の枠は 6 秒）。
pub(crate) const FLOW_FRAME: Duration = Duration::from_millis(50);

/// ぐるぐるを進める間隔（毎秒 30 回）。0.9 秒（`SPIN_SECS`）で 1 回転するので、1 回に 12 度ほど回ります。
pub(crate) const SPIN_FRAME: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// 窓に焦点が無いときに動きを進める間隔（毎秒 4 回）。横に並べた窓や別の画面では見えているので止めず、
/// ゆっくり動かして「動いている」を伝えます。
pub(crate) const UNFOCUSED_FRAME: Duration = Duration::from_millis(250);

/// 繰り返す動きを、どの間隔で進めるか。窓が見えていない（最小化している・ほかの窓の後ろに隠れた）・描く場所が
/// 見えていない（スクロールで隠れている・畳んだ中）ときは `None` で、止まった形で描き、描き直しも頼みません。
/// 窓に焦点が無いときは、`frame` と `UNFOCUSED_FRAME` の遅いほうにします。窓が前に戻る・スクロールで見えると、
/// その出来事で描き直されて、また元の間隔で動きます。
///
/// Mac の egui-winit（0.38）は、起動したあとに `viewport.minimized` を更新しません。Mac では、eframe が winit の
/// `Occluded`（最小化したときと、ほかの窓に隠れきったときに来る）で `viewport.occluded` を更新するので、そちらで止まります。
fn animation_frame(ui: &Ui, rect: Rect, frame: Duration) -> Option<Duration> {
    let (focused, hidden) = ui.input(|input| {
        let viewport = input.viewport();
        (
            viewport.focused.unwrap_or(true),
            // 窓がほかの窓の後ろに隠れた（`occluded`）ときも、見えていないので止める（`git_marks` の読み直しと同じ見方）。
            viewport.minimized == Some(true) || viewport.occluded == Some(true),
        )
    });
    if hidden || !ui.is_rect_visible(rect) {
        return None;
    }
    Some(if focused {
        frame
    } else {
        frame.max(UNFOCUSED_FRAME)
    })
}

/// 動きに使う時刻（秒）。進めるときは、決めた間隔（`animation_frame`）のあとにもう一度描くよう頼みます。
/// 止めるときは `None` で、描き直しを頼みません。
fn animated_time(ui: &Ui, rect: Rect, frame: Duration) -> Option<f32> {
    let frame = animation_frame(ui, rect, frame)?;
    ui.ctx().request_repaint_after(frame);
    Some(ui.input(|input| input.time) as f32)
}

/// 流れるグラデーションの、位置 `x`（0〜1）の色。
/// CSS では幅の 2 倍の絵を `period` 秒かけて 1 周分ずらすので、見えているのは半周分です。
fn flowing(x: f32, time: f32, period: f32) -> Color32 {
    flow(x * 0.5 - time / period)
}

fn rounded_rect_points(rect: Rect, radius: f32) -> Vec<Pos2> {
    const STEPS: usize = 8;
    let radius = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let corners = [
        (rect.right_top() + Vec2::new(-radius, radius), -TAU / 4.0),
        (rect.right_bottom() + Vec2::new(-radius, -radius), 0.0),
        (rect.left_bottom() + Vec2::new(radius, -radius), TAU / 4.0),
        (rect.left_top() + Vec2::new(radius, radius), TAU / 2.0),
    ];
    let mut points = Vec::with_capacity(4 * (STEPS + 1));
    for (center, start) in corners {
        for step in 0..=STEPS {
            let angle = start + TAU / 4.0 * step as f32 / STEPS as f32;
            points.push(center + radius * Vec2::angled(angle));
        }
    }
    points
}

/// 枠の描き方。
#[derive(Clone, Copy)]
pub(crate) enum Border {
    /// 止まったグラデーション（`--grad`）。入力欄にフォーカスがあるとき。
    Still,
    /// 流れるグラデーション（`--grad-flow`）。動いている間。値は 1 周の秒数。
    Flowing(f32),
}

/// 角の丸い枠を、グラデーションの 1px の線で描きます。`opacity` は消えていく途中の濃さ。
pub(crate) fn gradient_border(ui: &Ui, rect: Rect, radius: f32, border: Border, opacity: f32) {
    if opacity <= 0.0 || !ui.is_rect_visible(rect) {
        return;
    }
    let time = match border {
        Border::Still => 0.0,
        Border::Flowing(_) => animated_time(ui, rect, FLOW_FRAME).unwrap_or(0.0),
    };
    let stroke = PathStroke::new_uv(1.0, move |bounds: Rect, pos: Pos2| {
        let x = ((pos.x - bounds.left()) / bounds.width().max(1.0)).clamp(0.0, 1.0);
        let color = match border {
            Border::Still => grad(x),
            Border::Flowing(period) => flowing(x, time, period),
        };
        color.gamma_multiply(opacity)
    });
    let points = rounded_rect_points(rect.shrink(0.5), (radius - 0.5).max(0.0));
    ui.painter()
        .add(Shape::Path(PathShape::closed_line(points, stroke)));
}

/// 横向きのグラデーションの帯（エディタの選択中タブの上辺など）。
pub(crate) fn gradient_bar(ui: &Ui, rect: Rect, color_at: fn(f32) -> Color32) {
    const STEPS: usize = 12;
    let mut mesh = Mesh::default();
    for step in 0..=STEPS {
        let t = step as f32 / STEPS as f32;
        let x = egui::lerp(rect.left()..=rect.right(), t);
        let color = color_at(t);
        mesh.colored_vertex(Pos2::new(x, rect.top()), color);
        mesh.colored_vertex(Pos2::new(x, rect.bottom()), color);
        if step > 0 {
            let base = (step as u32 - 1) * 2;
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 1, base + 2, base + 3);
        }
    }
    ui.painter().add(Shape::mesh(mesh));
}

/// ぐるぐるの円弧の太さ（Indicator のぐるぐる: 2px）。
const SPINNER_STROKE: f32 = 2.0;

/// ぐるぐる。色の付いた輪が回ります（`conic-gradient` の輪。透明 → #d4835c → #9083cf → #6d9ccf）。
/// `size` は外の直径（12・14・16。`status_ui::SpinnerSize`）で、円弧は 2px。
pub(crate) fn paint_spinner(ui: &Ui, center: Pos2, size: f32) {
    let place = Rect::from_center_size(center, Vec2::splat(size));
    if !ui.is_rect_visible(place) {
        return;
    }
    // 進めないとき（最小化など）は、止まった輪を描く（動いている印の意味は変えない）。
    let time = animated_time(ui, place, SPIN_FRAME).unwrap_or(0.0);
    let turn = (time / SPIN_SECS).fract() * TAU;
    let thickness = SPINNER_STROKE;
    let radius = (size - thickness) / 2.0;
    let points: Vec<Pos2> = (0..48)
        .map(|step| center + radius * Vec2::angled(TAU * step as f32 / 48.0))
        .collect();
    let stroke = PathStroke::new_uv(thickness, move |_bounds: Rect, pos: Pos2| {
        let offset = pos - center;
        // 真上を 0 度として、時計回りに測る。
        let degrees = (offset.x.atan2(-offset.y) - turn)
            .rem_euclid(TAU)
            .to_degrees();
        if degrees < 40.0 {
            Color32::TRANSPARENT
        } else if degrees < 150.0 {
            GRAD_A.gamma_multiply((degrees - 40.0) / 110.0)
        } else if degrees < 250.0 {
            mix(GRAD_A, GRAD_B, (degrees - 150.0) / 100.0)
        } else {
            mix(GRAD_B, GRAD_C, (degrees - 250.0) / 110.0)
        }
    });
    ui.painter()
        .add(Shape::Path(PathShape::closed_line(points, stroke)));
}

/// 進行中の文字。グラデーションをゆっくり流します（ぐるぐると組にします）。
/// 文字を置く場所はまだ決まっていないので、これから置く所（`available_rect_before_wrap`）が見えているかで決めます。
pub(crate) fn flow_job(ui: &Ui, text: &str, font: FontId) -> LayoutJob {
    let time = animated_time(ui, ui.available_rect_before_wrap(), FLOW_FRAME).unwrap_or(0.0);
    let count = text.chars().count().max(1) as f32;
    let mut job = LayoutJob::default();
    let mut buffer = [0u8; 4];
    for (index, ch) in text.chars().enumerate() {
        let x = (index as f32 + 0.5) / count;
        job.append(
            ch.encode_utf8(&mut buffer),
            0.0,
            TextFormat::simple(font.clone(), flowing(x, time, FLOW_SECS)),
        );
    }
    job
}

pub(crate) fn flow_text(ui: &mut Ui, text: &str, size: f32) -> Response {
    let job = flow_job(ui, text, FontId::proportional(size));
    ui.add(egui::Label::new(job).selectable(false))
}

/// チャットの見出しの印。45 度回した 8px の四角で、動いている間はグラデーションが流れます。
pub(crate) fn agent_mark(ui: &mut Ui, working: bool) -> Response {
    const SIDE: f32 = 8.0;
    let half = SIDE * std::f32::consts::FRAC_1_SQRT_2;
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(half * 2.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let center = rect.center();
    // 回す前の四角の左上→右下（135 度のグラデーション）は、回したあとは上→下になる。
    let (top, side, bottom) = if working {
        let time = animated_time(ui, rect, FLOW_FRAME).unwrap_or(0.0);
        let at = |x: f32| flowing(x, time, MARK_FLOW_SECS);
        (at(0.0), at(0.5), at(1.0))
    } else {
        (GRAD_A, mix(GRAD_A, GRAD_C, 0.5), GRAD_C)
    };
    let corners = [
        (center + Vec2::new(0.0, -half), top),
        (center + Vec2::new(half, 0.0), side),
        (center + Vec2::new(0.0, half), bottom),
        (center + Vec2::new(-half, 0.0), side),
    ];
    let mut mesh = Mesh::default();
    for (pos, color) in corners {
        mesh.colored_vertex(pos, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(Shape::mesh(mesh));
    // 斜めの辺がぎざぎざにならないよう、同じ色の細い線でなぞる。
    let top_y = center.y - half;
    let stroke = PathStroke::new_uv(1.0, move |_bounds: Rect, pos: Pos2| {
        let t = ((pos.y - top_y) / (half * 2.0)).clamp(0.0, 1.0);
        if t < 0.5 {
            mix(top, side, t * 2.0)
        } else {
            mix(side, bottom, t * 2.0 - 1.0)
        }
    });
    let outline = corners.iter().map(|(pos, _)| *pos).collect();
    ui.painter()
        .add(Shape::Path(PathShape::closed_line(outline, stroke)));
    response
}

/// 確認待ちの点の輪の、広がり始めの濃さ。
const PULSE_RING_ALPHA: f32 = 0.45;

/// 人の対応を待っている印（Indicator の確認待ちの点）。点はそのままで、`LOOP_PULSE`（1.6 秒）ごとに
/// 同じ色の輪が外へ広がりながら消えます（`loop-pulse`）。輪は `PULSE_FRAME` ごと（窓に焦点が無ければ
/// `UNFOCUSED_FRAME` ごと）に進め、最小化している・点が見えていないときは点だけを描きます（待っている印は点そのもの）。
pub(crate) fn paint_pulse(ui: &Ui, center: Pos2, size: f32, color: Color32) {
    let radius = size / 2.0;
    // 輪は点の大きさから倍まで広がるので、その広さで見えているかを見る。
    let ring = Rect::from_center_size(center, Vec2::splat(size * 2.0));
    if !ui.is_rect_visible(ring) {
        return;
    }
    if let Some(time) = animated_time(ui, ring, PULSE_FRAME) {
        let phase = ease_out((time / tokens::LOOP_PULSE).fract());
        // 輪は点の大きさから倍まで広がり、広がるほど薄くなる。
        ui.painter().circle_filled(
            center,
            radius * (1.0 + phase),
            color.gamma_multiply(PULSE_RING_ALPHA * (1.0 - phase)),
        );
    }
    ui.painter().circle_filled(center, radius, color);
}

/// ふわっと出す動き（`new-session-rise`）の長さ（デザインシステムの `dur-slow`）。
pub(crate) const RISE_SECS: f32 = tokens::DUR_SLOW;
/// ふわっと出す動きで、下から持ち上げる距離（px）。
pub(crate) const RISE_DISTANCE: f32 = 8.0;

/// 出し始めてから `shown` 秒たった時点の、`delay` 秒遅れで始まる動きの進み具合（0〜1）。
pub(crate) fn rise(shown: f32, delay: f32) -> f32 {
    ease_out((shown - delay) / RISE_SECS)
}

/// 中心がいちばん濃く、外へ向かって消える丸い光。
pub(crate) fn glow(ui: &Ui, center: Pos2, radius: f32, color: Color32, alpha: f32) {
    const SEGMENTS: usize = 48;
    const RINGS: usize = 6;
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color.gamma_multiply(alpha));
    for ring in 1..=RINGS {
        let t = ring as f32 / RINGS as f32;
        // なめらかに消えるよう、外側ほどゆっくり薄くする。
        let ring_color = color.gamma_multiply(alpha * (1.0 - t) * (1.0 - t));
        for segment in 0..SEGMENTS {
            let angle = segment as f32 / SEGMENTS as f32 * TAU;
            mesh.colored_vertex(center + radius * t * Vec2::angled(angle), ring_color);
        }
    }
    let ring_start = |ring: usize| 1 + (ring as u32 - 1) * SEGMENTS as u32;
    for segment in 0..SEGMENTS as u32 {
        let next = (segment + 1) % SEGMENTS as u32;
        mesh.add_triangle(0, ring_start(1) + segment, ring_start(1) + next);
        for ring in 1..RINGS {
            let (inner, outer) = (ring_start(ring), ring_start(ring + 1));
            mesh.add_triangle(inner + segment, outer + segment, outer + next);
            mesh.add_triangle(inner + segment, outer + next, inner + next);
        }
    }
    ui.painter().add(Shape::mesh(mesh));
}

/// 3 次ベジェの曲線 `cubic-bezier(x1, y1, x2, y2)` の、時間 `t`（0〜1）での進み具合。
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let at = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    // x(s) = t となる s を二分法で探す（x は s について増えるだけ）。
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let mid = (low + high) / 2.0;
        if at(x1, x2, mid) < t {
            low = mid;
        } else {
            high = mid;
        }
    }
    at(y1, y2, (low + high) / 2.0)
}

/// 出るとき・開くとき・乗せたときの変化（`ease-out`: cubic-bezier(0.2, 0, 0, 1)）。
pub(crate) fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.2, 0.0, 0.0, 1.0, t)
}

// 消える動き（トースト・ダイアログ）を部品にするときに使う。それまでは使う所が無い。
#[allow(dead_code)]
/// 消えるとき・閉じるとき（`ease-in`: cubic-bezier(0.4, 0, 1, 1)）。時間は `tokens::leaving` で 2 割短くする。
pub(crate) fn ease_in(t: f32) -> f32 {
    cubic_bezier(0.4, 0.0, 1.0, 1.0, t)
}

/// キーボードのフォーカスの輪。部品の外側に 2px 離して、紫（`FOCUS_RING`）の 2px の輪を描きます。
/// `radius` は部品の角丸で、輪の角丸は離した分だけ大きくします。
pub(crate) fn focus_ring(ui: &Ui, rect: Rect, radius: f32) {
    let gap = tokens::FOCUS_RING_OFFSET + tokens::FOCUS_RING_WIDTH / 2.0;
    ui.painter().rect_stroke(
        rect.expand(gap),
        radius + gap,
        Stroke::new(tokens::FOCUS_RING_WIDTH, tokens::FOCUS_RING),
        egui::StrokeKind::Middle,
    );
}

/// 丸い部品（色の丸など）のフォーカスの輪。`rect` の短い辺を直径とする丸の外側に、同じ離れで丸く描きます。
pub(crate) fn focus_ring_round(ui: &Ui, rect: Rect) {
    focus_ring(ui, rect, rect.width().min(rect.height()) / 2.0);
}

/// 部品がキーボードのフォーカスを持っているときだけ、フォーカスの輪を描きます。
pub(crate) fn focus_ring_if_focused(ui: &Ui, response: &Response, radius: f32) {
    if response.has_focus() {
        focus_ring(ui, response.rect, radius);
    }
}

/// 無効の部品の色。文字・アイコン・枠をまとめて `OP_DISABLED` の透明度にします（地は変えない）。
pub(crate) fn disabled(color: Color32) -> Color32 {
    color.gamma_multiply(tokens::OP_DISABLED)
}

/// 完了の印が出てから描き終わるまでの秒数。
pub(crate) const CHECK_SECS: f32 = 0.55;

/// 完了（丸にチェック）・失敗（丸にばつ）の印。`elapsed` は印が出てからの秒数で、
/// 丸を 0.35 秒で描き、0.3 秒後からチェックを 0.25 秒で描き、全体を 0.5 秒で弾ませます。
/// `None` なら描き終わった形で出します。
pub(crate) fn check_mark(ui: &mut Ui, failed: bool, elapsed: Option<f32>) -> Response {
    const SIZE: f32 = 14.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(SIZE), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let elapsed = elapsed.filter(|elapsed| *elapsed < CHECK_SECS);
    if elapsed.is_some() {
        ui.ctx().request_repaint();
    }
    let (pop, circle, tick) = match elapsed {
        Some(elapsed) => {
            let pop_t = (elapsed / 0.5).clamp(0.0, 1.0);
            let pop = if pop_t < 0.6 {
                egui::lerp(0.7..=1.12, ease_out(pop_t / 0.6))
            } else {
                egui::lerp(1.12..=1.0, (pop_t - 0.6) / 0.4)
            };
            (
                pop,
                ease_out(elapsed / 0.35),
                ease_out((elapsed - 0.3) / 0.25),
            )
        }
        None => (1.0, 1.0, 1.0),
    };
    let color = if failed { theme::DANGER } else { theme::OK };
    // 絵は 16×16 の方眼に描いてある。
    let unit = SIZE / 16.0 * pop;
    let center = rect.center();
    let at = |x: f32, y: f32| center + Vec2::new(x - 8.0, y - 8.0) * unit;
    let stroke = Stroke::new(1.5 * SIZE / 16.0, color);
    let painter = ui.painter();
    if circle > 0.0 {
        // SVG の丸は 3 時の位置から時計回りに描かれる。
        let steps = (40.0 * circle).ceil().max(1.0) as usize;
        let points: Vec<Pos2> = (0..=steps)
            .map(|step| {
                let angle = TAU * circle * step as f32 / steps as f32;
                center + 6.5 * unit * Vec2::angled(angle)
            })
            .collect();
        if circle >= 1.0 {
            painter.add(Shape::closed_line(points, stroke));
        } else {
            painter.add(Shape::line(points, stroke));
        }
    }
    if tick > 0.0 {
        let strokes: &[&[(f32, f32)]] = if failed {
            &[&[(5.8, 5.8), (10.2, 10.2)], &[(10.2, 5.8), (5.8, 10.2)]]
        } else {
            &[&[(5.0, 8.3), (7.2, 10.5), (11.0, 6.2)]]
        };
        let total: f32 = strokes
            .iter()
            .flat_map(|line| line.windows(2))
            .map(|pair| (at(pair[1].0, pair[1].1) - at(pair[0].0, pair[0].1)).length())
            .sum();
        let mut left = total * tick;
        for line in strokes {
            let mut points = vec![at(line[0].0, line[0].1)];
            for pair in line.windows(2) {
                let (from, to) = (at(pair[0].0, pair[0].1), at(pair[1].0, pair[1].1));
                let length = (to - from).length();
                if left <= 0.0 {
                    break;
                }
                points.push(from + (to - from) * (left / length).min(1.0));
                left -= length;
            }
            if points.len() > 1 {
                painter.add(Shape::line(points, stroke));
            }
        }
    }
    response
}

/// 開閉の矢印。右向きの矢印を、開いたら 90 度回します（0.12 秒）。
pub(crate) fn paint_disclosure(ui: &Ui, center: Pos2, id: egui::Id, open: bool, color: Color32) {
    use crate::icons::{Icon, IconSize};
    let size = IconSize::Small;
    let turned = ui.ctx().animate_bool_with_time(id, open, tokens::DUR_BASE);
    Icon::ChevronRight
        .image(size, color)
        .rotate(turned * TAU / 4.0, Vec2::splat(0.5))
        .paint_at(ui, Rect::from_center_size(center, Vec2::splat(size.px())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 出入りの曲線は端が_0_と_1_で_出るときは速く立ち上がる() {
        for ease in [ease_out, ease_in] {
            assert!(ease(0.0).abs() < 1e-3);
            assert!((ease(1.0) - 1.0).abs() < 1e-3);
        }
        assert!(ease_out(0.3) > 0.5);
        assert!(ease_in(0.3) < 0.3);
    }

    #[test]
    fn 流れるグラデーションは端がつながる() {
        assert_eq!(flow(0.0), GRAD_A);
        assert_eq!(flow(1.0), GRAD_A);
        assert_eq!(flow(0.25), GRAD_B);
        assert_eq!(flow(0.5), GRAD_C);
        assert_eq!(flow(-0.75), GRAD_B);
    }

    #[test]
    fn 止まったグラデーションは左が橙で右が青() {
        assert_eq!(grad(0.0), GRAD_A);
        assert_eq!(grad(0.55), GRAD_B);
        assert_eq!(grad(1.0), GRAD_C);
        assert_eq!(grad_short(0.0), GRAD_A);
        assert_eq!(grad_short(1.0), GRAD_C);
    }

    #[test]
    fn 角の丸い枠の点は枠の中に収まる() {
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(200.0, 60.0));
        let points = rounded_rect_points(rect, 10.0);
        assert_eq!(points.len(), 36);
        assert!(
            points
                .iter()
                .all(|point| rect.expand(0.01).contains(*point))
        );
    }
}
