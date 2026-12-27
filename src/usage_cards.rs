//! 左下の利用枠のカード（デザインシステムの Gauge の輪）。`app` の子のモジュールです。
//!
//! 接続（アカウント）ごとに 1 枚のカードを出し、その接続に届いている枠を全部、輪で並べます。
//! 届いていない枠は出しません（空の輪や「なし」も出さない）。輪の下に、何の枠かの短い名前と、戻る日時を添えます。
//! くわしい説明はツールチップ、押すと設定の「接続」です。
//!
//! 並びは、字の幅を測って決めます（`arrange`）。横に入るカードは同じ段に並べ、1 枚で列より広いカードは、
//! 中の輪を折り返します。輪の大きさは変えません（割合の字が輪の中に入る、いちばん小さい大きさのため）。

use super::*;
use crate::tokens::TextRole;
use crate::usage_limit::{Limit, Limits};

/// カードの列の左右の余白・カードとカードの間・カードの内側・輪と輪の間。
const OUTER: f32 = tokens::SP_8;
const CARD_GAP: f32 = tokens::SP_8;
const PAD: f32 = tokens::SP_8;
const CELL_GAP: f32 = tokens::SP_4;
/// 輪 1 つの下の名前の幅の上限（長い名前は「…」で切り、全文はツールチップ）。
const LABEL_MAX: f32 = tokens::SP_48 + tokens::SP_24;
/// 見出し（接続の名前）と輪の間・輪と名前の間。
const HEAD_GAP: f32 = tokens::SP_8;
const LABEL_GAP: f32 = tokens::SP_4;
/// カードの地と枠。左の列（`BG_PANEL`）とほぼ同じ暗さにして、輪を目立たせる。
const CARD_FILL: Color32 = theme::BG_HOVER;
const CARD_BORDER: Color32 = theme::BORDER_SUBTLE;
/// カードの列が使ってよい高さ（左の列の高さに対する割合）。超えたら、カードの列の中を送る。
const MAX_SHARE: f32 = 0.4;

/// 見出し（接続の名前）の行の高さ。
const HEAD: f32 = TextRole::Label.line_height();

/// 輪の下の字の行の高さ。
fn line() -> f32 {
    TextRole::Caption.line_height()
}

/// 輪 1 つ（輪・名前・戻る日時）の高さ。
fn cell_height() -> f32 {
    status_ui::GAUGE_RING + LABEL_GAP + 2.0 * line()
}

/// 1 つのアカウントの、左下に出すもの。
pub(super) struct UsageAccount {
    pub name: String,
    pub kind: ProviderKind,
    /// 接続の色の点（Claude の接続が 2 つ以上のときだけ）。
    pub dot: Option<Color32>,
    pub limits: Option<Limits>,
}

/// 並べる前のカードの大きさ。`head` は見出しの幅、`cells` は輪ごとの幅。
struct Need {
    head: f32,
    cells: Vec<f32>,
}

impl Need {
    /// 輪を 1 段に並べたときのカードの幅。
    fn width(&self) -> f32 {
        let gaps = CELL_GAP * self.cells.len().saturating_sub(1) as f32;
        (self.cells.iter().sum::<f32>() + gaps).max(self.head) + 2.0 * PAD
    }
}

/// 並べたカードの場所（左上を 0 とする）と、中の輪 1 つずつの場所。
#[derive(Debug, PartialEq)]
struct Placed {
    rect: Rect,
    cells: Vec<Rect>,
}

/// カードを幅 `width` に並べます。隣と合わせて入るカードは同じ段に置き、余った幅は同じ段のカードで分けます。
fn arrange(needs: &[Need], width: f32) -> Vec<Placed> {
    let mut rows: Vec<Vec<&Need>> = Vec::new();
    let mut used = 0.0;
    for need in needs {
        let wide = need.width();
        match rows.last_mut() {
            Some(row) if used + CARD_GAP + wide <= width => {
                used += CARD_GAP + wide;
                row.push(need);
            }
            _ => {
                used = wide;
                rows.push(vec![need]);
            }
        }
    }
    let mut placed = Vec::with_capacity(needs.len());
    let mut top = 0.0;
    for row in rows {
        let total: f32 =
            row.iter().map(|need| need.width()).sum::<f32>() + CARD_GAP * (row.len() - 1) as f32;
        let spare = ((width - total) / row.len() as f32).max(0.0);
        let mut left = 0.0;
        let mut bottom: f32 = top;
        for need in row {
            let wide = (need.width() + spare).min(width);
            let card = place(need, Pos2::new(left, top), wide);
            bottom = bottom.max(card.rect.bottom());
            left += wide + CARD_GAP;
            placed.push(card);
        }
        top = bottom + CARD_GAP;
    }
    placed
}

/// 1 枚のカードの中に輪を並べます。1 段に入らなければ、どの段もなるべく同じ数になるよう折り返します。
fn place(need: &Need, min: Pos2, width: f32) -> Placed {
    let inner = width - 2.0 * PAD;
    let count = need.cells.len();
    let top = min.y + PAD + HEAD + HEAD_GAP;
    let mut cells = Vec::with_capacity(count);
    let gaps = |n: usize| CELL_GAP * n.saturating_sub(1) as f32;
    let sum = need.cells.iter().sum::<f32>() + gaps(count);
    let mut rows = 1;
    if sum <= inner {
        let spare = (inner - sum) / count.max(1) as f32;
        let mut x = min.x + PAD;
        for cell in &need.cells {
            let size = Vec2::new(cell + spare, cell_height());
            cells.push(Rect::from_min_size(Pos2::new(x, top), size));
            x += size.x + CELL_GAP;
        }
    } else {
        let widest = need.cells.iter().copied().fold(0.0, f32::max);
        let fit = (((inner + CELL_GAP) / (widest + CELL_GAP)) as usize).max(1);
        rows = count.div_ceil(fit);
        let columns = count.div_ceil(rows);
        let wide = (inner - gaps(columns)) / columns as f32;
        for index in 0..count {
            let (row, column) = (index / columns, index % columns);
            // 最後の段が短ければ、真ん中に寄せる。
            let here = (count - row * columns).min(columns);
            let indent = (columns - here) as f32 * (wide + CELL_GAP) / 2.0;
            cells.push(Rect::from_min_size(
                Pos2::new(
                    min.x + PAD + indent + column as f32 * (wide + CELL_GAP),
                    top + row as f32 * (cell_height() + HEAD_GAP),
                ),
                Vec2::new(wide, cell_height()),
            ));
        }
    }
    let body = rows as f32 * cell_height() + (rows - 1) as f32 * HEAD_GAP;
    let height = PAD + HEAD + HEAD_GAP + body + PAD;
    Placed {
        rect: Rect::from_min_size(min, Vec2::new(width, height)),
        cells,
    }
}

/// 輪の下の、枠が戻る日時（今日なら時刻だけ）。いつまでも同じ字で済むよう、「あと n 分」はツールチップにだけ出す。
/// 先の日時しか出さず、いちばん長い枠でも 1 年より短いので、年は書かない。
pub(super) fn ring_time(l: &L10n, limit: &Limit, now: u64) -> String {
    let Some(at) = limit.resets_at else {
        return String::new();
    };
    if at <= now {
        return l.t("usage_reset_done");
    }
    let (year, month, day, hour, minute) = local_parts(at);
    let (this_year, this_month, today, ..) = local_parts(now);
    if (year, month, day) == (this_year, this_month, today) {
        format!("{hour}:{minute:02}")
    } else {
        format!("{month}/{day} {hour}:{minute:02}")
    }
}

/// 80% 以上と使い切ったときの印。色が見分けにくくても気づけるよう、枠の名前の左に置く。
fn level_icon(level: status_ui::GaugeLevel) -> Option<Icon> {
    match level {
        status_ui::GaugeLevel::Normal => None,
        status_ui::GaugeLevel::Near => Some(Icon::Warning),
        status_ui::GaugeLevel::Full => Some(Icon::ErrorCircle),
    }
}

/// 接続の種類ごとの輪の色の組。
pub(super) fn ring_hue(kind: ProviderKind) -> fx::RingHue {
    match kind {
        ProviderKind::Claude => fx::RingHue::CLAUDE,
        ProviderKind::Codex => fx::RingHue::CODEX,
        ProviderKind::Ollama
        | ProviderKind::OpenAI
        | ProviderKind::Gemini
        | ProviderKind::Compatible => fx::RingHue::OTHER,
    }
}

/// 輪の中の割合の文字の色。ふつうは輪の色、手前と達したときは黄と赤。
fn percent_color(level: status_ui::GaugeLevel, hue: fx::RingHue) -> Color32 {
    match level {
        status_ui::GaugeLevel::Normal => hue.text,
        other => other.text(),
    }
}

/// 割合を `center` の真ん中に太字で書く。値が変わっても字が左右に動かないよう、どの数字も同じ幅の枠に置く。
fn paint_percent(ui: &Ui, center: Pos2, percent: f32, color: Color32) {
    let font = TextRole::CaptionStrong.font();
    let (digit, sign) = ui.fonts_mut(|fonts| {
        let widest = ('0'..='9')
            .map(|c| fonts.glyph_width(&font, c))
            .fold(0.0, f32::max);
        (widest, fonts.glyph_width(&font, '%'))
    });
    let text = format!("{}%", percent.round() as u32);
    let width = |c: char| if c == '%' { sign } else { digit };
    let mut x = center.x - text.chars().map(width).sum::<f32>() / 2.0;
    for c in text.chars() {
        ui.painter().text(
            Pos2::new(x + width(c) / 2.0, center.y),
            egui::Align2::CENTER_CENTER,
            c,
            font.clone(),
            color,
        );
        x += width(c);
    }
}

/// 字を並べ終えた輪 1 つ。
struct Cell {
    hue: fx::RingHue,
    percent: f32,
    level: status_ui::GaugeLevel,
    label: Arc<egui::Galley>,
    time: Arc<egui::Galley>,
}

impl Cell {
    fn new(ui: &Ui, l: &L10n, kind: ProviderKind, limit: &Limit, now: u64) -> Self {
        let percent = limit.percent_at(now);
        let font = TextRole::Caption.font();
        Self {
            hue: ring_hue(kind),
            percent,
            level: usage_level(percent),
            label: truncated(
                ui,
                &usage_short_label(l, &limit.window),
                font.clone(),
                theme::TEXT_PRIMARY,
                LABEL_MAX,
            ),
            time: ui.painter().layout_no_wrap(
                ring_time(l, limit, now),
                font,
                theme::TEXT_SECONDARY,
            ),
        }
    }

    fn label_width(&self) -> f32 {
        let icon = level_icon(self.level).map_or(0.0, |_| IconSize::Small.px() + tokens::SP_2);
        icon + self.label.size().x
    }

    fn width(&self) -> f32 {
        status_ui::GAUGE_RING
            .max(self.label_width())
            .max(self.time.size().x)
            .ceil()
    }

    fn paint(&self, ui: &Ui, rect: Rect) {
        let painter = ui.painter();
        let middle = rect.center().x;
        let ring = Pos2::new(middle, rect.top() + status_ui::GAUGE_RING / 2.0);
        status_ui::paint_gauge_ring(ui, ring, self.percent / 100.0, self.level, self.hue);
        paint_percent(ui, ring, self.percent, percent_color(self.level, self.hue));
        let label_y = rect.top() + status_ui::GAUGE_RING + LABEL_GAP + line() / 2.0;
        let mut x = middle - self.label_width() / 2.0;
        if let Some(icon) = level_icon(self.level) {
            let size = IconSize::Small;
            icon.paint(
                ui,
                Pos2::new(x + size.px() / 2.0, label_y),
                size,
                self.level.fill(),
            );
            x += size.px() + tokens::SP_2;
        }
        painter.galley(
            Pos2::new(x, label_y - self.label.size().y / 2.0),
            self.label.clone(),
            theme::TEXT_PRIMARY,
        );
        painter.galley(
            Pos2::new(
                middle - self.time.size().x / 2.0,
                label_y + line() - self.time.size().y / 2.0,
            ),
            self.time.clone(),
            theme::TEXT_SECONDARY,
        );
    }
}

/// 並べ終えた、左下のカードの全部。
pub(super) struct UsageLayout {
    now: u64,
    accounts: Vec<(UsageAccount, Limits)>,
    cells: Vec<Vec<Cell>>,
    placed: Vec<Placed>,
    /// 並べたカードの全部の高さ。
    height: f32,
    /// 画面に出す高さ（列の高さから決めた上限まで。超えた分は、カードの列の中を送って見る）。
    pub shown: f32,
}

/// 見出しの、名前より左（あれば色の点）の幅。接続の種類のアイコンは、Claude Code と Codex が同じ絵柄なので置かない。
fn head_lead(account: &UsageAccount) -> f32 {
    account
        .dot
        .map_or(0.0, |_| tokens::PROFILE_DOT + tokens::SP_8)
}

fn paint_head(ui: &Ui, account: &UsageAccount, rect: Rect) {
    let lead = head_lead(account);
    let name = truncated(
        ui,
        &account.name,
        TextRole::Label.font(),
        theme::TEXT_PRIMARY,
        rect.width() - lead,
    );
    let y = rect.center().y;
    let left = rect.center().x - (lead + name.size().x) / 2.0;
    if let Some(color) = account.dot {
        let radius = tokens::PROFILE_DOT / 2.0;
        ui.painter()
            .circle_filled(Pos2::new(left + radius, y), radius, color);
    }
    ui.painter().galley(
        Pos2::new(left + lead, y - name.size().y / 2.0),
        name,
        theme::TEXT_PRIMARY,
    );
}

impl TanacodeApp {
    /// 利用枠のある接続（Claude Code・Codex）と、その利用枠。同じアカウントの接続は、最初の 1 つにまとめます。
    pub(super) fn usage_accounts(&self) -> Vec<UsageAccount> {
        let mut seen = HashSet::new();
        self.core
            .settings
            .connections
            .iter()
            .filter_map(|profile| {
                let key = crate::provider::usage_key(profile)?;
                seen.insert(key.clone()).then(|| UsageAccount {
                    name: profile.name.clone(),
                    kind: profile.kind,
                    dot: self.profile_dot(profile).map(|(color, _)| color),
                    limits: crate::usage_limit::get(&key),
                })
            })
            .collect()
    }

    /// 左下の利用枠のカードを、描く前に並べます（出す物が無ければ `None`）。`ui` は左の列で、`column` はその高さです。
    pub(super) fn usage_layout(&self, ui: &Ui, column: f32) -> Option<UsageLayout> {
        let now = store::now_secs();
        let accounts: Vec<(UsageAccount, Limits)> = self
            .usage_accounts()
            .into_iter()
            .filter_map(|mut account| Some((account.limits.take()?, account)))
            .filter(|(limits, _)| !limits.limits.is_empty())
            .map(|(limits, account)| (account, limits))
            .collect();
        if accounts.is_empty() {
            return None;
        }
        let width = ui.available_width() - 2.0 * OUTER;
        let cells: Vec<Vec<Cell>> = accounts
            .iter()
            .map(|(account, limits)| {
                let rings = limits.limits.iter();
                rings
                    .map(|limit| Cell::new(ui, &self.core.l, account.kind, limit, now))
                    .collect()
            })
            .collect();
        let needs: Vec<Need> = accounts
            .iter()
            .zip(&cells)
            .map(|((account, _), cells)| {
                let name = ui.painter().layout_no_wrap(
                    account.name.clone(),
                    TextRole::Label.font(),
                    theme::TEXT_PRIMARY,
                );
                Need {
                    head: (head_lead(account) + name.size().x).ceil(),
                    cells: cells.iter().map(Cell::width).collect(),
                }
            })
            .collect();
        let placed = arrange(&needs, width);
        let height = placed
            .iter()
            .map(|card| card.rect.bottom())
            .fold(0.0, f32::max)
            + CARD_GAP;
        Some(UsageLayout {
            now,
            accounts,
            cells,
            placed,
            height,
            shown: height.min((column * MAX_SHARE).floor()),
        })
    }

    /// 並べ終えた利用枠のカードを、高さ `layout.shown` で描きます。どれかが押されたら `true`。
    pub(super) fn usage_cards(&self, ui: &mut Ui, layout: &UsageLayout) -> bool {
        let mut clicked = false;
        let mut show = |ui: &mut Ui| {
            let size = Vec2::new(ui.available_width(), layout.height);
            let (area, _) = ui.allocate_exact_size(size, Sense::hover());
            let origin = area.min.to_vec2() + Vec2::new(OUTER, 0.0);
            let cards = layout.accounts.iter().zip(&layout.cells);
            for (((account, limits), cells), card) in cards.zip(&layout.placed) {
                clicked |= self.usage_card(ui, account, limits, cells, card, origin, layout.now);
            }
        };
        if layout.height > layout.shown {
            egui::ScrollArea::vertical()
                .id_salt("usage_cards")
                .max_height(layout.shown)
                .auto_shrink(false)
                .show(ui, show);
        } else {
            show(ui);
        }
        clicked
    }

    #[allow(clippy::too_many_arguments)] // 測り終えた字と場所を、描く 1 か所に渡すだけのため。
    fn usage_card(
        &self,
        ui: &mut Ui,
        account: &UsageAccount,
        limits: &Limits,
        cells: &[Cell],
        card: &Placed,
        origin: Vec2,
        now: u64,
    ) -> bool {
        let rect = card.rect.translate(origin);
        // 同じ名前の接続もあるので、並びの中の場所（列を送っても変わらない）も足して見分ける。
        let place = (card.rect.min.x as i32, card.rect.min.y as i32);
        let id = ui.scope_id().with(("usage_card", &account.name, place));
        let response = ui.interact(rect, id, Sense::click());
        let hint = usage_hint(&self.core.l, &account.name, limits, now);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &hint));
        if ui.is_rect_visible(rect) {
            let border = if response.hovered() {
                theme::BORDER_FOCUS
            } else {
                CARD_BORDER
            };
            ui.painter().rect(
                rect,
                tokens::radius(tokens::R_MD),
                CARD_FILL,
                Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_MD));
            let head = Rect::from_min_size(
                rect.min + Vec2::splat(PAD),
                Vec2::new(rect.width() - 2.0 * PAD, HEAD),
            );
            paint_head(ui, account, head);
            for (cell, place) in cells.iter().zip(&card.cells) {
                cell.paint(ui, place.translate(origin));
            }
        }
        // 輪の下の字は日時なので輪が変わる時刻だけ、乗せてツールチップ（あと n 分）を出す間は分の境も頼む。
        request_usage_repaint(ui.ctx(), limits, now, response.hovered());
        response
            .tip(hint)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 日時（「12/26 23:00」）が付いた輪の、おおよその幅。
    const CELL: f32 = 60.0;
    const COLUMN: f32 = tokens::COL_LEFT - 2.0 * OUTER;
    const NARROW: f32 = tokens::COL_LEFT_MIN - 2.0 * OUTER;

    fn need(head: f32, cells: usize) -> Need {
        Need {
            head,
            cells: vec![CELL; cells],
        }
    }

    /// 段ごとの輪の数。
    fn rows(card: &Placed) -> Vec<usize> {
        let mut rows: Vec<(f32, usize)> = Vec::new();
        for cell in &card.cells {
            match rows.last_mut() {
                Some((top, count)) if *top == cell.top() => *count += 1,
                _ => rows.push((cell.top(), 1)),
            }
        }
        rows.into_iter().map(|(_, count)| count).collect()
    }

    /// カードは列の中に、輪はカードの中に収まり、どれも重ならない。
    fn check(cards: &[Placed], width: f32) {
        let hit = |a: &Rect, b: &Rect| a.shrink(0.01).intersects(b.shrink(0.01));
        for (index, card) in cards.iter().enumerate() {
            assert!(card.rect.left() >= 0.0 && card.rect.right() <= width + 0.01);
            for (n, cell) in card.cells.iter().enumerate() {
                assert!(card.rect.contains_rect(*cell), "{cell:?} {:?}", card.rect);
                assert!(!card.cells[..n].iter().any(|other| hit(cell, other)));
            }
            let before = &cards[..index];
            assert!(!before.iter().any(|other| hit(&card.rect, &other.rect)));
        }
    }

    #[test]
    fn 枠の数と列の幅で_重ならずに並ぶ() {
        for width in [NARROW, COLUMN, tokens::COL_LEFT_MAX - 2.0 * OUTER] {
            for count in 1..=7 {
                for heads in [vec![50.0], vec![50.0, 50.0], vec![50.0, 500.0, 90.0]] {
                    let needs: Vec<Need> = heads.iter().map(|head| need(*head, count)).collect();
                    let cards = arrange(&needs, width);
                    assert_eq!(cards.len(), heads.len());
                    assert!(cards.iter().all(|card| card.cells.len() == count));
                    check(&cards, width);
                }
            }
        }
    }

    #[test]
    fn 輪が_1_つのカードは横に並び_入らない輪は折り返す() {
        // 見本の形: 1 つずつなら、いちばん狭い列でも横に 2 枚。
        let cards = arrange(&[need(50.0, 1), need(50.0, 1)], NARROW);
        assert_eq!(cards[0].rect.top(), cards[1].rect.top());
        assert_eq!(cards[1].rect.right(), NARROW);
        // 既定の幅なら 3 つまで 1 段。4 つは 2 つずつ。
        let split = |count, width| rows(&arrange(&[need(50.0, count)], width)[0]);
        assert_eq!(split(3, COLUMN), [3]);
        assert_eq!(split(4, COLUMN), [2, 2]);
        assert_eq!(split(5, COLUMN), [3, 2]);
        assert_eq!(split(3, NARROW), [2, 1]);
        // 名前が長くて隣と入らないカードは、名前を切らずに次の段へ送る。
        let cards = arrange(&[need(50.0, 1), need(120.0, 1)], NARROW);
        assert!(cards[1].rect.top() >= cards[0].rect.bottom());
    }

    #[test]
    fn 輪の下は日時で_戻る時刻が無ければ何も書かない() {
        let l = L10n::load(true);
        let limit = |resets_at| Limit {
            window: crate::usage_limit::Window::Week,
            percent: 10.0,
            resets_at,
        };
        // 手元の暦で今日の正午を「今」にする。
        let now = crate::scheduled::local_day_at(store::now_secs(), 0, 12);
        assert_eq!(ring_time(&l, &limit(None), now), "");
        assert_eq!(ring_time(&l, &limit(Some(now + 3600)), now), "13:00");
        let later = crate::scheduled::local_day_at(now, 3, 9);
        let (_, month, day, ..) = local_parts(later);
        assert_eq!(
            ring_time(&l, &limit(Some(later)), now),
            format!("{month}/{day} 9:00")
        );
        assert_eq!(
            ring_time(&l, &limit(Some(now)), now),
            l.t("usage_reset_done")
        );
    }

    /// WCAG の明るさの比。
    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |color: Color32| {
            let rgba = egui::Rgba::from(color);
            0.2126 * rgba.r() + 0.7152 * rgba.g() + 0.0722 * rgba.b() + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn カードの字はどれも地との差が_4_5_以上() {
        use status_ui::GaugeLevel;
        // スマホの「残高」のカードの地は `BG_SURFACE`。
        for ground in [CARD_FILL, theme::BG_SURFACE] {
            for kind in ProviderKind::ALL {
                for level in [GaugeLevel::Normal, GaugeLevel::Near, GaugeLevel::Full] {
                    let color = percent_color(level, ring_hue(kind));
                    assert!(contrast(color, ground) >= 4.5, "{kind:?} {level:?}");
                }
            }
        }
        for color in [theme::TEXT_PRIMARY, theme::TEXT_SECONDARY] {
            assert!(contrast(color, CARD_FILL) >= 4.5);
        }
    }

    #[test]
    fn 輪の色は接続の種類で決まり_八割と使い切りでは単色になる() {
        assert_eq!(ring_hue(ProviderKind::Claude), fx::RingHue::CLAUDE);
        assert_eq!(ring_hue(ProviderKind::Codex), fx::RingHue::CODEX);
        for kind in ProviderKind::ALL {
            let hue = ring_hue(kind);
            if !matches!(kind, ProviderKind::Claude | ProviderKind::Codex) {
                assert_eq!(hue, fx::RingHue::OTHER, "{kind:?}");
            }
            let colors = |percent| {
                let level = usage_level(percent);
                let ring = [0.0, 0.5, 1.0].map(|along| status_ui::ring_color(level, hue, along));
                (ring, percent_color(level, hue))
            };
            assert_eq!(colors(79.9), (hue.stops, hue.text));
            for percent in [80.0, 99.9] {
                assert_eq!(colors(percent), ([theme::WARN; 3], theme::WARN));
            }
            assert_eq!(colors(100.0), ([theme::DANGER; 3], theme::DANGER));
            // 輪の色はどの位置でも青の成分が 8 割以上で、`WARN` と `DANGER` は 8 割に届かない。
            for step in 0..=10 {
                let [r, g, b, _] = hue.at(step as f32 / 10.0).to_array();
                assert!(b >= 0xcc && b >= g.min(r), "{r} {g} {b}");
            }
        }
        assert!(theme::WARN.b() < 0xcc && theme::DANGER.b() < 0xcc);
    }

    #[test]
    fn 八割と使い切りは色のほかに印でも分かる() {
        assert_eq!(level_icon(usage_level(79.9)), None);
        assert_eq!(level_icon(usage_level(80.0)), Some(Icon::Warning));
        assert_eq!(level_icon(usage_level(99.9)), Some(Icon::Warning));
        assert_eq!(level_icon(usage_level(100.0)), Some(Icon::ErrorCircle));
    }
}
