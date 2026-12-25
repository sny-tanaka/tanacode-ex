//! 一覧と移動の部品。正本は `docs/design/system/components/` の ListRow・ListHeader・Tabs・ActivityBar・Header です。
//!
//! - `ListRow`: 一覧の行。左（アイコンかアバター）・中（題と副題）・右（印 → 乗せると操作）の 3 つの場所で組みます。
//! - `list_header`: 一覧の見出し（13/600 `TEXT_SECONDARY`・開閉の矢印・右の ＋）。
//! - `tab_bar`: エディタ・ターミナル・ブラウザのタブの帯（1 つの型）。
//! - `activity_button` など: 右ペインの左端の縦のアイコンバー。
//! - `header_bar`・`panel_header`・`section_header`・`HeaderActions`: 見出しの 4 段（項目のラベルは `widgets::form_label`）。

use crate::fx;
use crate::icons::{ButtonStyle, Icon, IconSize, icon_button};
use crate::overlay::{self, MenuRow, Tip};
use crate::theme;
use crate::tokens::{self, TextRole};
use eframe::egui::{
    self, Color32, FontId, Layout, Pos2, Rect, Response, Role, Sense, Stroke, Ui, Vec2, WidgetInfo,
    text::{LayoutJob, TextFormat, TextWrapping},
};
use std::sync::Arc;

/// 左に顔やアイコンを自分で描く関数（描く場所を受け取る）。
pub(crate) type Paint<'a> = &'a dyn Fn(&Ui, Rect);

// ---- 一覧の行（ListRow） ----

/// ツリーの行の高さ（ROW_SM より低い、エクスプローラーだけの段）。
pub(crate) const ROW_TREE: f32 = tokens::ROW_TREE;
/// ツリーの深さ 1 つ分の字下げ。
pub(crate) const TREE_INDENT: f32 = 12.0;
/// 行と行の間。
const ROW_GAP: f32 = 1.0;
/// 線の太さ（線と枠はすべて 1px）。
const LINE: f32 = 1.0;
/// 2 段の行の題の行の高さ（題 15 を 20 の行に置き、その下に副題 12）。
const DOUBLE_TITLE_LINE: f32 = TextRole::Body.line_height() - 2.0;
/// 行の右の場所（印と、乗せたときの操作）の最小の幅。
const TRAIL_MIN: f32 = 20.0;
/// 乗せたときに出す操作の数の上限。
const MAX_ACTIONS: usize = 2;
/// 一覧の見出しと区切りの見出しの文字（13/600）。`TextRole` に無い組なので、ここで作る。
fn header_font() -> FontId {
    FontId::new(TextRole::Label.size(), crate::fonts::bold())
}

/// 行の型。高さと、左に置くものの大きさが決まります。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RowKind {
    /// 1 段（`ROW_SM` 28）。アイコン 18 かアバター 20・題 15。チャンネル・テンプレ・メンバー・設定のナビ。
    Single,
    /// 1 段・ゆったり（`ROW_MD` 36）。アイコン 18 かアバター 24・題 15＋右に補足 13。補完・コンテキスト・⌘P・ソース管理。
    Relaxed,
    /// 2 段（`ROW_LG` 48）。アバター 24・題 15＋副題 12。エージェント・自分。
    Double,
    /// 3 段（`ROW_XL` 68）。アバター 24・題 15＋副題 13＋補助（`foot`）12。スレッドの一覧。
    Triple,
    /// ツリー（28）。開閉の矢印 14＋アイコン 18・名前 15。`depth` ごとに 12 字下げ。
    Tree {
        depth: usize,
        /// フォルダの開閉（ファイルは `None`）。
        open: Option<bool>,
    },
}

impl RowKind {
    pub(crate) fn height(self) -> f32 {
        match self {
            Self::Single => tokens::ROW_SM,
            Self::Relaxed => tokens::ROW_MD,
            Self::Double => tokens::ROW_LG,
            Self::Triple => tokens::ROW_XL,
            Self::Tree { .. } => ROW_TREE,
        }
    }

    /// アバターの大きさ。
    fn avatar(self) -> f32 {
        match self {
            Self::Single | Self::Tree { .. } => tokens::AV_20,
            Self::Relaxed | Self::Double | Self::Triple => tokens::AV_24,
        }
    }
}

/// 行の左に置くもの。
pub(crate) enum Lead<'a> {
    None,
    /// アイコン 18。選んでいると `IDE`。
    Icon(Icon),
    /// 色を決めたアイコン 18（ソース管理の変更の種類など）。選んでいても色を変えない。
    IconColored(Icon, Color32),
    /// アバター（大きさは型で決まる）。
    Avatar(Paint<'a>),
    /// 種類を表す色を決めたアイコン 18 と、そのあとにアバター（受信箱の行。種類と書いた人の両方を印で出す）。
    KindAvatar(Icon, Color32, Paint<'a>),
}

/// 2 段の行の副題。作業中と確認待ちは、頭に状態の言葉を付けます。
#[derive(Clone, Copy)]
pub(crate) enum Sub<'a> {
    None,
    Text(&'a str),
    /// 「確認待ち · …」。言葉は `WARN`。
    Waiting(&'a str, &'a str),
    /// 「作業中 · …」「バックグラウンド処理 1 件を待機中 · …」。`TEXT_SECONDARY` で、動かしません（作業中の動きは右のスピナーだけ）。
    Note(&'a str, &'a str),
}

/// 読み上げの名前で、題と補足、補足どうしを区切る字（行・見出しの読み上げはみなこれでつなぐ）。
pub(crate) const SPEAK_SEPARATOR: &str = " · ";

/// 読み上げの補足をつなぎます（無い物は飛ばし、どれも無ければ `None`）。
pub(crate) fn speak_join(parts: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| parts.join(SPEAK_SEPARATOR))
}

/// 行の右の印。重なるときは呼ぶ側で 1 つ選びます（`Mark::pick`）。
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Mark {
    None,
    /// 未読の点（8・`BLUE`）など、色の付いた点。`size` は 8 か 6。
    Dot(Color32, f32),
    /// 数の印。
    Count(usize, CountTone),
    /// 作業中のぐるぐる 18。
    Spinner,
    /// 確認待ちの脈打つ点。
    Pulse,
    /// 右に寄せた短い文字（等幅 12）。トークンの数・変更の種類の記号など。
    Text(String, Color32),
    /// 時刻を待っている印（時計のアイコン 14 `WARN` と、等幅 12 の時刻）。利用枠からの再開を待つエージェントなど。
    Clock(String),
    /// 意味を表すアイコン 18（ブラウザでの操作待ちの Globe `WARN`・裏のコマンドの終わり待ちの Terminal など）。
    Icon(Icon, Color32),
    /// アイコン 18 と数の印を並べる（数を右端、アイコンをその左。チャンネルの行の下書きの鉛筆と未読のメンションの数）。
    IconCount(Icon, Color32, usize, CountTone),
}

/// 行の主（エージェント）の様子。どれにするかは `Activity::of` だけが決めます（上ほど優先）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Activity {
    /// 人が止めて、止まるのを待っている（CLI がターンを終えるまで。もう一度止めると、すぐ止める）。
    Stopping,
    /// 人の確認待ち（許可・質問・MCP の質問）。
    Waiting,
    /// ブラウザで人の操作を待っている（`browser_ask_user_to_act`）。
    Browser,
    /// 作業中。
    Working,
    /// 手は空いているが、裏のコマンド（数）の終わりを待っている（終わると次の依頼に添えて知らせる）。
    Background(usize),
    /// 何もしていない。
    Idle,
    /// 何もしていず、CLI を閉じている（オフライン）。メンションや依頼が来たら起こして続きから答える。
    Offline,
    /// 人が手でオンラインにして、CLI を起こしている途中（つないでいます）。
    Connecting,
}

/// 行の主の様子を決める旗（呼ぶ側は事実だけを渡し、どれを出すかは `Activity::of` が決める）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Signals {
    /// 人が止めて、止まるのを待っている。
    pub stopping: bool,
    /// 許可・質問・MCP の質問の答えを待っている。
    pub reply: bool,
    /// ブラウザで人の操作を待っている。
    pub browser: bool,
    /// 依頼を動かしている。
    pub working: bool,
    /// 動いている裏のコマンドの数。
    pub background: usize,
    /// CLI を立ち上げたままにできる接続で、いまは閉じている。
    pub offline: bool,
    /// 人が手でオンラインにして、CLI を起こしている途中。
    pub connecting: bool,
}

impl Activity {
    /// 旗から様子を 1 つ選びます。右の印の順（止めている ＞ 確認待ち ＞ ブラウザ待ち ＞ 作業中 ＞ 裏の作業待ち ＞ 未読の数 ＞
    /// 未読の点 ＞ 再開待ちの時計）の正本で、未読と時計は `Mark::pick` が `Idle` のときに選びます。
    /// 止めている間は、出ている確認のカードにも答えなくてよいので、止めているのを先に出します。
    pub(crate) fn of(signals: Signals) -> Self {
        if signals.stopping {
            Self::Stopping
        } else if signals.reply {
            Self::Waiting
        } else if signals.browser {
            Self::Browser
        } else if signals.working {
            Self::Working
        } else if signals.background > 0 {
            Self::Background(signals.background)
        } else if signals.connecting {
            Self::Connecting
        } else if signals.offline {
            Self::Offline
        } else {
            Self::Idle
        }
    }
}

impl Mark {
    /// 様子（`Activity::of` で選んだもの）から右の印を 1 つ選びます。`Idle` のときだけ、未読の数 ＞ 未読の点 ＞
    /// 再開待ちの時計 の順に見ます。`clock` は利用枠からの再開を待つ時刻の文字（待っていなければ `None`）。
    pub(crate) fn pick(
        activity: Activity,
        mentions: usize,
        unread: bool,
        clock: Option<String>,
    ) -> Self {
        match activity {
            // 止まるのを待っている。色だけで分けないよう、止めるのアイコンを出す。
            Activity::Stopping => Self::Icon(Icon::Stop, theme::WARN),
            Activity::Waiting => Self::Pulse,
            Activity::Browser => Self::Icon(Icon::Globe, theme::WARN),
            // つないでいる間も、動いている印（文字は「つないでいます…」で分ける）。
            Activity::Working | Activity::Connecting => Self::Spinner,
            // 人を待たず、長く続くこともあるので、動かない印にする（描き直しを増やさない）。
            Activity::Background(_) => Self::Icon(Icon::Terminal, theme::TEXT_SECONDARY),
            Activity::Idle | Activity::Offline if mentions > 0 => {
                Self::Count(mentions, MENTION_TONE)
            }
            Activity::Idle | Activity::Offline if unread => Self::Dot(theme::BLUE, DOT),
            // オフラインは使わない間の普通の状態なので、行の文字だけで伝え、印は出さない。
            Activity::Idle | Activity::Offline => clock.map_or(Self::None, Self::Clock),
        }
    }
}

/// 未読のメンションの数の色の正本（`Mark::pick` の数と、下書きの鉛筆と並べる数・受信箱の数で同じにする）。
pub(crate) const MENTION_TONE: CountTone = CountTone::Blue;

use crate::status_ui::{COUNT_HEIGHT, count_text, count_width, paint_count};
pub(crate) use crate::status_ui::{CountTone, DOT, DOT_SMALL};

/// 行の地を描く面。`BG_SURFACE` の上（カードの中など）では乗せた色を `WHITE_A04` にします。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowOn {
    Panel,
    Surface,
}

/// 押された行と、乗せたときの操作。
pub(crate) struct RowResponse {
    pub(crate) response: Response,
    /// 押された操作の番号（`actions` の位置）。
    pub(crate) action: Option<usize>,
}

impl RowResponse {
    /// 行そのものが押されたか（操作のボタンは別に数える）。
    pub(crate) fn clicked(&self) -> bool {
        self.response.clicked()
    }
}

/// 一覧の行（ListRow）。
pub(crate) struct ListRow<'a> {
    kind: RowKind,
    lead: Lead<'a>,
    title: &'a str,
    title_job: Option<LayoutJob>,
    sub: Sub<'a>,
    foot: &'a str,
    detail: &'a str,
    mark: Mark,
    selected: bool,
    unread: bool,
    muted: bool,
    strike: bool,
    title_color: Option<Color32>,
    indent: f32,
    inset: bool,
    on: RowOn,
    actions: &'a [(Icon, &'a str)],
    /// 押せない操作（`actions` の位置）。押せない理由はその操作のツールチップに書きます。
    disabled_actions: &'a [usize],
    sense: Sense,
    id: Option<egui::Id>,
    key: Option<egui::Id>,
    gap: bool,
    speak: Option<&'a str>,
    speak_note: Option<&'a str>,
}

impl<'a> ListRow<'a> {
    pub(crate) fn new(kind: RowKind, title: &'a str) -> Self {
        Self {
            kind,
            lead: Lead::None,
            title,
            title_job: None,
            sub: Sub::None,
            foot: "",
            detail: "",
            mark: Mark::None,
            selected: false,
            unread: false,
            muted: false,
            strike: false,
            title_color: None,
            indent: 0.0,
            inset: true,
            on: RowOn::Panel,
            actions: &[],
            disabled_actions: &[],
            sense: Sense::click(),
            id: None,
            key: None,
            gap: true,
            speak: None,
            speak_note: None,
        }
    }

    /// 読み上げの名前を題と変える（チャンネルの行は「# general」。印をアイコンで描く所の文字を補う）。
    pub(crate) fn speak(mut self, speak: &'a str) -> Self {
        self.speak = Some(speak);
        self
    }

    /// 読み上げの名前に「 · 」で添える補足（チャンネルの行の「メンション 2 件」「未読あり」）。添えるときは、
    /// 補足が数を言うので、数の印の数は足しません。
    pub(crate) fn speak_note(mut self, note: Option<&'a str>) -> Self {
        self.speak_note = note;
        self
    }

    /// 行の間の 1 を取らない（浮く面の補完・⌘P など、高さを行の数で決める一覧）。
    pub(crate) fn no_gap(mut self) -> Self {
        self.gap = false;
        self
    }

    /// 行そのものの ID（出している物の ID やパスから作る。一覧の中で重ならないこと）。決めないと、上から何行目かで
    /// 決まるので、右クリックのメニューを開いている間や、押してから離すまでの間に並びが変わると、別の行の物に
    /// 効きます。並びが変わる一覧では必ず決めます。
    pub(crate) fn id(mut self, id: egui::Id) -> Self {
        self.id = Some(id);
        self
    }

    /// 行の動き（ツリーの矢印の回転）を覚える鍵。並びが変わっても同じものを指すよう、パスなどから作る。
    pub(crate) fn key(mut self, key: egui::Id) -> Self {
        self.key = Some(key);
        self
    }

    pub(crate) fn lead(mut self, lead: Lead<'a>) -> Self {
        self.lead = lead;
        self
    }

    /// 題を色分けした文で描く（検索の結果の行など）。`title` は読み上げに使います。
    pub(crate) fn title_job(mut self, job: LayoutJob) -> Self {
        self.title_job = Some(job);
        self
    }

    /// 2 段の行の副題。
    pub(crate) fn sub(mut self, sub: Sub<'a>) -> Self {
        self.sub = sub;
        self
    }

    /// 3 段の行の、いちばん下の補助の字（12 `TEXT_SECONDARY`）。
    pub(crate) fn foot(mut self, foot: &'a str) -> Self {
        self.foot = foot;
        self
    }

    /// 題の右の補足（13 `TEXT_SECONDARY`。ゆったりの行のフォルダ名など）。
    pub(crate) fn detail(mut self, detail: &'a str) -> Self {
        self.detail = detail;
        self
    }

    pub(crate) fn mark(mut self, mark: Mark) -> Self {
        self.mark = mark;
        self
    }

    pub(crate) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// 未読（題を 600 `TEXT_HEADING`）。点は `mark` で置きます。
    pub(crate) fn unread(mut self, unread: bool) -> Self {
        self.unread = unread;
        self
    }

    /// 控えめな行（題とアイコンを `TEXT_SECONDARY`）。アーカイブしたチャンネルの行など。
    pub(crate) fn muted(mut self) -> Self {
        self.muted = true;
        self
    }

    /// 題の色を変える（エクスプローラーのファイル名の git の色）。選んでいても、この色のままにします。
    pub(crate) fn title_color(mut self, color: Option<Color32>) -> Self {
        self.title_color = color;
        self
    }

    /// 消したファイルなど、題に打ち消し線を引く。
    pub(crate) fn strike(mut self, strike: bool) -> Self {
        self.strike = strike;
        self
    }

    /// 左の字下げ（エージェントの行はチャンネルの下に 16）。
    pub(crate) fn indent(mut self, indent: f32) -> Self {
        self.indent = indent;
        self
    }

    /// 一覧の左右の 8 の余白を取らない（ダイアログ・カードの中など、まわりに余白があるとき）。
    pub(crate) fn flush(mut self) -> Self {
        self.inset = false;
        self
    }

    pub(crate) fn on(mut self, on: RowOn) -> Self {
        self.on = on;
        self
    }

    /// 押せない操作（`actions` の位置）を決めます。押せない理由は、その操作のツールチップの文にします。
    pub(crate) fn disabled_actions(mut self, positions: &'a [usize]) -> Self {
        self.disabled_actions = positions;
        self
    }

    /// 乗せたときだけ右に出す操作（小のアイコンボタン 24。最大 2 つ）。
    pub(crate) fn actions(mut self, actions: &'a [(Icon, &'a str)]) -> Self {
        self.actions = actions;
        self
    }

    /// 押せない行（コンテキストの一覧など、乗せるだけの行）。
    pub(crate) fn hover_only(mut self) -> Self {
        self.sense = Sense::hover();
        self
    }

    pub(crate) fn show(self, ui: &mut Ui) -> RowResponse {
        let height = self.kind.height();
        let size = Vec2::new(ui.available_width(), height);
        let (outer, response) = match self.id {
            Some(id) => {
                let (outer, _) = ui.allocate_exact_size(size, Sense::hover());
                (outer, ui.interact(outer, id, self.sense))
            }
            None => ui.allocate_exact_size(size, self.sense),
        };
        let role = if self.sense.senses_click() {
            Role::Button
        } else {
            Role::ListItem
        };
        // 右の数の印も、読み上げの名前に入れる（「アーカイブしたチャンネル  2」）。
        let count = match self.mark {
            Mark::Count(count, _) | Mark::IconCount(_, _, count, _) => Some(count),
            _ => None,
        };
        let name = self.speak.unwrap_or(self.title);
        let speak = match self.speak_note {
            Some(note) => format!("{name}{SPEAK_SEPARATOR}{note}"),
            None => with_count(name, count),
        };
        response.widget_info(|| WidgetInfo::selected(role, true, self.selected, &speak));
        if self.gap && ui.layout().main_dir().is_vertical() {
            ui.add_space(ROW_GAP);
        }
        let mut rect = if self.inset {
            outer.shrink2(Vec2::new(tokens::SP_8, 0.0))
        } else {
            outer
        };
        rect.min.x += self.indent;
        // 行の上に重ねた操作のボタンに乗せている間も、行を乗せた色のままにする。
        let hovered = response.hovered() || ui.rect_contains_pointer(outer);
        let mut action = None;
        if ui.is_rect_visible(outer) {
            let show_actions = hovered && !self.actions.is_empty();
            self.paint(ui, rect, hovered, show_actions);
            if show_actions {
                action = row_actions(
                    ui,
                    rect,
                    self.id,
                    &self.actions[..self.actions.len().min(MAX_ACTIONS)],
                    self.disabled_actions,
                );
            }
            if response.has_focus() {
                ui.painter().rect_stroke(
                    rect,
                    tokens::R_SM,
                    Stroke::new(tokens::FOCUS_RING_WIDTH, tokens::FOCUS_RING),
                    egui::StrokeKind::Inside,
                );
            }
        }
        let response = if self.sense.senses_click() {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        };
        RowResponse { response, action }
    }

    fn paint(&self, ui: &Ui, rect: Rect, hovered: bool, show_actions: bool) {
        let painter = ui.painter();
        if self.selected {
            painter.rect_filled(rect, tokens::R_SM, theme::BG_SELECTED_IDE);
        } else if hovered && self.sense.senses_click() || hovered && !self.actions.is_empty() {
            let fill = match self.on {
                RowOn::Panel => theme::BG_HOVER,
                RowOn::Surface => tokens::WHITE_A04,
            };
            painter.rect_filled(rect, tokens::R_SM, fill);
        }
        // 左 8・右 4。
        let mut left = rect.left() + tokens::SP_8;
        let mut right = rect.right() - tokens::SP_4;
        let center_y = rect.center().y;
        // ---- 右: 印（乗せて操作を出すときは隠す） ----
        let trail = if show_actions {
            action_strip_width(self.actions.len().min(MAX_ACTIONS))
        } else {
            mark_width(ui, &self.mark)
        };
        if !show_actions {
            paint_mark(ui, &self.mark, Pos2::new(right, center_y));
        }
        if trail > 0.0 {
            right -= trail.max(TRAIL_MIN) + tokens::SP_4;
        }
        // ---- 左: ツリーの矢印・アイコン・アバター ----
        if let RowKind::Tree { depth, open } = self.kind {
            left += depth as f32 * TREE_INDENT;
            let size = IconSize::Small.px();
            if let Some(open) = open {
                fx::paint_disclosure(
                    ui,
                    Pos2::new(left + size / 2.0, center_y),
                    self.key
                        .unwrap_or_else(|| ui.scope_id().with(("tree_row", self.title, depth))),
                    open,
                    theme::TEXT_TERTIARY,
                );
            }
            left += size + tokens::SP_4;
        }
        let icon_color = if self.selected {
            theme::IDE
        } else if self.muted || !hovered {
            theme::TEXT_SECONDARY
        } else {
            theme::TEXT_PRIMARY
        };
        match &self.lead {
            Lead::None => {}
            Lead::Icon(icon) => {
                let size = IconSize::Medium;
                icon.paint(
                    ui,
                    Pos2::new(left + size.px() / 2.0, center_y),
                    size,
                    icon_color,
                );
                left += size.px() + tokens::SP_8;
            }
            Lead::IconColored(icon, color) => {
                let size = IconSize::Medium;
                icon.paint(
                    ui,
                    Pos2::new(left + size.px() / 2.0, center_y),
                    size,
                    *color,
                );
                left += size.px() + tokens::SP_8;
            }
            Lead::Avatar(paint) => {
                let size = self.kind.avatar();
                paint(
                    ui,
                    Rect::from_min_size(Pos2::new(left, center_y - size / 2.0), Vec2::splat(size)),
                );
                left += size + tokens::SP_8;
            }
            Lead::KindAvatar(icon, color, paint) => {
                let icon_size = IconSize::Medium;
                icon.paint(
                    ui,
                    Pos2::new(left + icon_size.px() / 2.0, center_y),
                    icon_size,
                    *color,
                );
                left += icon_size.px() + tokens::SP_8;
                let size = self.kind.avatar();
                paint(
                    ui,
                    Rect::from_min_size(Pos2::new(left, center_y - size / 2.0), Vec2::splat(size)),
                );
                left += size + tokens::SP_8;
            }
        }
        // ---- 中: 題（と副題・補足） ----
        let width = (right - left).max(0.0);
        let strong = self.unread;
        let color = if self.selected || self.unread {
            theme::TEXT_HEADING
        } else if self.muted {
            if hovered {
                theme::TEXT_PRIMARY
            } else {
                theme::TEXT_SECONDARY
            }
        } else {
            theme::TEXT_PRIMARY
        };
        let color = self.title_color.unwrap_or(color);
        let font = if strong {
            TextRole::BodyStrong.font()
        } else {
            TextRole::Body.font()
        };
        let mut job = self.title_job.clone().unwrap_or_else(|| {
            let mut format = TextFormat::simple(font, color);
            if self.strike {
                format.strikethrough = Stroke::new(LINE, color);
            }
            let mut job = LayoutJob::default();
            job.append(self.title, 0.0, format);
            job
        });
        job.wrap = TextWrapping::truncate_at_width(width);
        let title = ui.painter().layout_job(job);
        if self.kind == RowKind::Triple {
            // 題 15（行 20）＋副題 13＋補助 12。3 つを行の真ん中に寄せる。
            let line = |text: &str, role: TextRole| {
                let mut job = LayoutJob::simple_singleline(
                    text.to_owned(),
                    role.font(),
                    theme::TEXT_SECONDARY,
                );
                job.wrap = TextWrapping::truncate_at_width(width);
                ui.painter().layout_job(job)
            };
            let sub = match self.sub {
                Sub::Text(text) => line(text, TextRole::Label),
                sub => sub_galley(ui, sub, width),
            };
            let foot = line(self.foot, TextRole::Caption);
            let (sub_line, foot_line) = (
                TextRole::Label.line_height(),
                TextRole::Caption.line_height(),
            );
            let mut top = center_y - (DOUBLE_TITLE_LINE + sub_line + foot_line) / 2.0;
            for (galley, height, color) in [
                (title, DOUBLE_TITLE_LINE, color),
                (sub, sub_line, theme::TEXT_SECONDARY),
                (foot, foot_line, theme::TEXT_SECONDARY),
            ] {
                let pos = Pos2::new(left, top + (height - galley.size().y) / 2.0);
                painter.galley(pos, galley, color);
                top += height;
            }
            return;
        }
        let two_lines = self.kind == RowKind::Double && !matches!(self.sub, Sub::None);
        if two_lines {
            // 題 15（行 20）＋副題 12。2 つを行の真ん中に寄せる。
            let sub = sub_galley(ui, self.sub, width);
            let total = DOUBLE_TITLE_LINE + sub.size().y;
            let top = center_y - total / 2.0;
            painter.galley(
                Pos2::new(left, top + (DOUBLE_TITLE_LINE - title.size().y) / 2.0),
                title,
                color,
            );
            painter.galley(
                Pos2::new(left, top + DOUBLE_TITLE_LINE),
                sub,
                theme::TEXT_SECONDARY,
            );
            return;
        }
        let title_right = left + title.size().x;
        painter.galley(
            Pos2::new(left, center_y - title.size().y / 2.0),
            title,
            color,
        );
        let detail_left = title_right + tokens::SP_8;
        if !self.detail.is_empty() && right - detail_left > tokens::SP_24 {
            let mut job = LayoutJob::simple_singleline(
                self.detail.to_owned(),
                TextRole::Label.font(),
                theme::TEXT_SECONDARY,
            );
            job.wrap = TextWrapping::truncate_at_width(right - detail_left);
            let galley = ui.painter().layout_job(job);
            painter.galley(
                Pos2::new(detail_left, center_y - galley.size().y / 2.0),
                galley,
                theme::TEXT_SECONDARY,
            );
        }
    }
}

/// 題の中の `terms`（検索した語）を太字と `TEXT_HEADING` で強調した文（投稿の検索の行。色だけで分けない）。
pub(crate) fn highlighted(text: &str, terms: &[String]) -> LayoutJob {
    let plain = TextFormat::simple(TextRole::Body.font(), theme::TEXT_PRIMARY);
    let strong = TextFormat::simple(TextRole::BodyStrong.font(), theme::TEXT_HEADING);
    let mut job = LayoutJob::default();
    for (part, hit) in highlight_parts(text, terms) {
        let format = if hit { strong.clone() } else { plain.clone() };
        job.append(part, 0.0, format);
    }
    job
}

/// 2 段の行の副題を組みます。
fn sub_galley(ui: &Ui, sub: Sub<'_>, width: f32) -> Arc<egui::Galley> {
    let font = TextRole::Caption.font();
    let plain = TextFormat::simple(font.clone(), theme::TEXT_SECONDARY);
    let (mut job, rest) = match sub {
        Sub::None => (LayoutJob::default(), ""),
        Sub::Text(text) => (LayoutJob::default(), text),
        Sub::Note(label, rest) => (
            LayoutJob::simple_singleline(label.to_owned(), font.clone(), theme::TEXT_SECONDARY),
            rest,
        ),
        Sub::Waiting(label, rest) => (
            LayoutJob::simple_singleline(label.to_owned(), font.clone(), theme::WARN),
            rest,
        ),
    };
    if !rest.is_empty() {
        let text = if job.is_empty() {
            rest.to_owned()
        } else {
            format!(" · {rest}")
        };
        job.append(&text, 0.0, plain);
    }
    job.wrap = TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}

/// `text` を、`terms` のどれかに当たる所（大文字と小文字は区別しない）とそれ以外に分けます（並びの順、当たりは真）。
/// 当たりが重なるときは、先に始まる方（同じなら長い方）を取ります。
pub(crate) fn highlight_parts<'t>(text: &'t str, terms: &[String]) -> Vec<(&'t str, bool)> {
    let (folded, origins) = fold_case(text);
    let terms: Vec<String> = terms
        .iter()
        .map(|term| fold_case(term).0)
        .filter(|term| !term.is_empty())
        .collect();
    let mut parts = Vec::new();
    // `at` は `text` の中、`from` は `folded` の中の、まだ分けていない所の頭。
    let mut at = 0;
    let mut from = 0;
    while at < text.len() {
        let found = terms
            .iter()
            .filter_map(|term| {
                folded[from..]
                    .find(term.as_str())
                    .map(|start| (from + start, term.len()))
            })
            .min_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let Some((start, len)) = found else {
            parts.push((&text[at..], false));
            break;
        };
        let hit = origins[start].start..origins[start + len - 1].end;
        if hit.start > at {
            parts.push((&text[at..hit.start], false));
        }
        parts.push((&text[hit.clone()], true));
        at = hit.end;
        // 1 文字が 2 文字に変わるとき、その途中からは探さない。
        from = start + len;
        while origins.get(from).is_some_and(|origin| origin.start < at) {
            from += 1;
        }
    }
    parts
}

/// 大文字と小文字の区別を無くした文字列と、その各バイトの元になった文字の `text` の中の範囲。
/// 小文字にするとバイト数が変わる文字（İ・Ω など）があるので、位置は必ずこの範囲で元に戻します。
fn fold_case(text: &str) -> (String, Vec<std::ops::Range<usize>>) {
    let mut folded = String::with_capacity(text.len());
    let mut origins = Vec::with_capacity(text.len());
    for (start, c) in text.char_indices() {
        for lower in c.to_lowercase() {
            // ギリシャ文字の語末の ς は、大文字にすると σ と同じ Σ になる。
            folded.push(if lower == 'ς' { 'σ' } else { lower });
        }
        origins.resize(folded.len(), start..start + c.len_utf8());
    }
    (folded, origins)
}

/// 右の印の幅（印が無ければ 0）。
fn mark_width(ui: &Ui, mark: &Mark) -> f32 {
    match mark {
        Mark::None => 0.0,
        Mark::Dot(..) | Mark::Pulse => DOT,
        Mark::Spinner => crate::status_ui::SpinnerSize::Medium.px(),
        Mark::Icon(..) => MARK_ICON.px(),
        Mark::Count(count, _) => count_width(ui, *count),
        Mark::IconCount(_, _, count, _) => {
            MARK_ICON.px() + CLOCK_GAP + count_width(ui, *count).max(TRAIL_MIN)
        }
        Mark::Clock(text) => {
            CLOCK_SIZE.px()
                + CLOCK_GAP
                + mark_width(ui, &Mark::Text(text.clone(), Color32::PLACEHOLDER))
        }
        Mark::Text(text, _) => {
            ui.painter()
                .layout_no_wrap(
                    text.clone(),
                    TextRole::MonoSmall.font(),
                    Color32::PLACEHOLDER,
                )
                .size()
                .x
        }
    }
}

/// 右の印を、`right_center` を右端の真ん中として描きます。
fn paint_mark(ui: &Ui, mark: &Mark, right_center: Pos2) {
    // 印は幅 20 の場所の真ん中に置き、数と文字だけ右に寄せる。
    let slot = Pos2::new(right_center.x - TRAIL_MIN / 2.0, right_center.y);
    match mark {
        Mark::None => {}
        Mark::Dot(color, size) => {
            ui.painter().circle_filled(slot, size / 2.0, *color);
        }
        Mark::Spinner => {
            crate::status_ui::paint_spinner(ui, slot, crate::status_ui::SpinnerSize::Medium)
        }
        Mark::Pulse => fx::paint_pulse(ui, slot, DOT, theme::WARN),
        Mark::Icon(icon, color) => icon.paint(ui, slot, MARK_ICON, *color),
        Mark::Count(count, tone) => {
            let width = count_width(ui, *count);
            let rect = Rect::from_min_size(
                Pos2::new(
                    right_center.x - width.max(TRAIL_MIN) / 2.0 - width / 2.0,
                    slot.y - COUNT_HEIGHT / 2.0,
                ),
                Vec2::new(width, COUNT_HEIGHT),
            );
            paint_count(ui, rect, *count, *tone);
        }
        Mark::IconCount(icon, color, count, tone) => {
            // 数は `Count` と同じ所に置き、アイコンはその左に間を空けて置く。
            paint_mark(ui, &Mark::Count(*count, *tone), right_center);
            let left = right_center.x - count_width(ui, *count).max(TRAIL_MIN);
            let center = Pos2::new(left - CLOCK_GAP - MARK_ICON.px() / 2.0, right_center.y);
            icon.paint(ui, center, MARK_ICON, *color);
        }
        Mark::Text(text, color) => {
            ui.painter().text(
                right_center,
                egui::Align2::RIGHT_CENTER,
                text,
                TextRole::MonoSmall.font(),
                *color,
            );
        }
        Mark::Clock(text) => {
            let drawn = ui.painter().text(
                right_center,
                egui::Align2::RIGHT_CENTER,
                text,
                TextRole::MonoSmall.font(),
                theme::TEXT_SECONDARY,
            );
            let center = Pos2::new(
                drawn.left() - CLOCK_GAP - CLOCK_SIZE.px() / 2.0,
                right_center.y,
            );
            Icon::Schedule.paint(ui, center, CLOCK_SIZE, theme::WARN);
        }
    }
}

/// 右の印のアイコンの大きさ（ぐるぐると同じ 18）。
const MARK_ICON: IconSize = IconSize::Medium;

/// 時刻を待っている印のアイコンの大きさと、時刻との間。
const CLOCK_SIZE: IconSize = IconSize::Small;
const CLOCK_GAP: f32 = 4.0;

/// 乗せたときの操作の並びの幅。
fn action_strip_width(count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    count as f32 * tokens::CTL_SM + (count - 1) as f32 * tokens::SP_2
}

/// 行の右端に、小のアイコンボタン（20）を並べます。押されたボタンの番号を返します。
/// `disabled` の位置のボタンは押せない形（`fx::disabled`）にします。
fn row_actions(
    ui: &mut Ui,
    rect: Rect,
    row: Option<egui::Id>,
    actions: &[(Icon, &str)],
    disabled: &[usize],
) -> Option<usize> {
    let width = action_strip_width(actions.len());
    let right = rect.right() - tokens::SP_4;
    let mut clicked = None;
    for (position, (icon, label)) in actions.iter().enumerate() {
        let left = right - width + position as f32 * (tokens::CTL_SM + tokens::SP_2);
        let button = Rect::from_min_size(
            Pos2::new(left, rect.center().y - tokens::CTL_SM / 2.0),
            Vec2::splat(tokens::CTL_SM),
        );
        let mut builder = egui::UiBuilder::new().max_rect(button);
        // 行の ID が決まっていれば、操作の ID にも混ぜる。ID は何行目かでも変わるので、押してから離すまでに行がずれると
        // その押しは効かない。行の ID が入っているので、同じ所に来た別の行の操作に効くことも無い。
        if let Some(row) = row {
            builder = builder.id_salt((row, position));
        }
        let mut child = ui.new_child(builder);
        // ゴミ箱（消す・外す）だけは、乗せると赤くなる小のボタンにする。
        let style = if *icon == Icon::Trash {
            ButtonStyle::SmallDanger
        } else {
            ButtonStyle::Small
        };
        let enabled = !disabled.contains(&position);
        if icon_button(&mut child, *icon, style, label, enabled).clicked() {
            clicked = Some(position);
        }
    }
    clicked
}

// ---- 数の印 ----

/// 見出しの読み上げの名前（数があれば「題  数」）。
pub(crate) fn with_count(title: &str, count: Option<usize>) -> String {
    match count {
        Some(count) => format!("{title}  {}", count_text(count)),
        None => title.to_owned(),
    }
}

// ---- 一覧の見出し（ListHeader） ----

/// 一覧の見出しで押されたもの。
#[derive(Default)]
pub(crate) struct ListHeaderResponse {
    /// 右の ＋ が押された。
    pub(crate) add: bool,
    /// ＋ の左の絞り込みの切り替え（`filter` を渡したとき）が押され、この値になった。
    pub(crate) filter: Option<bool>,
}

/// 一覧の見出しの右の操作。
#[derive(Clone, Copy, Default)]
pub(crate) struct ListHeaderActions<'a> {
    /// ＋ のツールチップと読み上げの名前（無ければ ＋ を置かない）。
    pub(crate) add: Option<&'a str>,
    /// ＋ の左の絞り込みの切り替え（ツールチップと、いま入か）。無ければ置かない。
    pub(crate) filter: Option<(&'a str, bool)>,
}

/// 一覧の見出し（高さ 28・13/600 `TEXT_SECONDARY`）。左に開閉の矢印、畳んでいるときは数、右に ＋（とその左に
/// 絞り込みの切り替え）。開閉は egui の記憶に残し（保存されるデータの形は変えない）、開いているかを `open` で返します。
pub(crate) fn list_header(
    ui: &mut Ui,
    id: egui::Id,
    title: &str,
    count: usize,
    waiting: Option<&str>,
    actions: ListHeaderActions<'_>,
    out: &mut ListHeaderResponse,
) -> bool {
    let ListHeaderActions { add, filter } = actions;
    ui.add_space(tokens::SP_8);
    let mut open = ui.data_mut(|data| *data.get_persisted_mut_or(id, true));
    let (outer, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Sense::click(),
    );
    // 畳んでいるときは、見えている数と確認待ちも読み上げの名前に入れる。
    let mut speak = with_count(title, (!open && count > 0).then_some(count));
    let waiting = waiting.filter(|_| !open);
    if let Some(waiting) = waiting {
        speak = format!("{speak}{SPEAK_SEPARATOR}{waiting}");
    }
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, open, &speak));
    let rect = outer.shrink2(Vec2::new(tokens::SP_8, 0.0));
    let hovered = ui.rect_contains_pointer(outer);
    let mut add_rect = None;
    let mut filter_rect = None;
    if ui.is_rect_visible(outer) {
        let center_y = rect.center().y;
        let mut left = rect.left() + tokens::SP_8;
        let size = IconSize::Small;
        let turned = ui
            .ctx()
            .animate_bool_with_time(id.with("turn"), open, tokens::DUR_BASE);
        Icon::ChevronRight
            .image(size, theme::TEXT_TERTIARY)
            .rotate(turned * std::f32::consts::TAU / 4.0, Vec2::splat(0.5))
            .paint_at(
                ui,
                Rect::from_center_size(
                    Pos2::new(left + size.px() / 2.0, center_y),
                    Vec2::splat(size.px()),
                ),
            );
        left += size.px() + tokens::SP_4;
        let right = rect.right() - tokens::SP_4;
        if add.is_some() {
            add_rect = Some(Rect::from_min_size(
                Pos2::new(right - tokens::CTL_SM, center_y - tokens::CTL_SM / 2.0),
                Vec2::splat(tokens::CTL_SM),
            ));
        }
        if filter.is_some() {
            // 絞り込みの切り替え（欄の中の大きさ 24）は ＋ の左に置く。
            let right = add_rect.map_or(right, |rect| rect.left() - tokens::SP_2);
            filter_rect = Some(Rect::from_min_size(
                Pos2::new(right - tokens::CTL_SM, center_y - tokens::CTL_SM / 2.0),
                Vec2::splat(tokens::CTL_SM),
            ));
        }
        let text_right = filter_rect
            .or(add_rect)
            .map_or(right, |rect| rect.left() - tokens::SP_4);
        let color = if hovered {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        };
        let mut job = LayoutJob::simple_singleline(title.to_owned(), header_font(), color);
        job.wrap = TextWrapping::truncate_at_width((text_right - left).max(0.0));
        let galley = ui.painter().layout_job(job);
        let title_right = left + galley.size().x;
        ui.painter().galley(
            Pos2::new(left, center_y - galley.size().y / 2.0),
            galley,
            color,
        );
        let mut after = title_right;
        if !open && count > 0 {
            let width = count_width(ui, count);
            let badge = Rect::from_min_size(
                Pos2::new(after + tokens::SP_8, center_y - COUNT_HEIGHT / 2.0),
                Vec2::new(width, COUNT_HEIGHT),
            );
            if badge.right() <= text_right {
                paint_count(ui, badge, count, CountTone::Outline);
                after = badge.right();
            }
        }
        // 畳んだ中に確認待ちがいれば、脈打つ点（`WARN`）で知らせる。
        if waiting.is_some() {
            let center = Pos2::new(after + tokens::SP_8 + DOT / 2.0, center_y);
            if center.x + DOT / 2.0 <= text_right {
                fx::paint_pulse(ui, center, DOT, theme::WARN);
            }
        }
        fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_SM));
    }
    // 絞り込みの切り替えも、乗せていなくても常に出す（入のときは紫）。
    if let (Some((label, on)), Some(rect)) = (filter, filter_rect) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        let mut value = on;
        crate::icons::toggle_button(
            &mut child,
            Icon::Filter,
            crate::icons::ToggleSize::Field,
            &mut value,
            label,
        );
        if value != on {
            out.filter = Some(value);
        }
    }
    // ＋ は乗せていなくても常に出す。
    if let (Some(label), Some(rect)) = (add, add_rect) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        if icon_button(&mut child, Icon::Add, ButtonStyle::Small, label, true).clicked() {
            out.add = true;
        }
    }
    if response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        open = !open;
        ui.data_mut(|data| data.insert_persisted(id, open));
    }
    open
}

// ---- 見出し（Header） ----

/// 見出しの補足を出すのに要る、残りの幅の下限。
const NOTE_MIN_ROOM: f32 = 24.0;

/// 見出しの段。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeaderLevel {
    /// 1. 列の見出し（48・題 18/600・内側 左 16 右 8）。
    Column,
    /// 2. パネルの見出し（48・題 15/600・内側 左 12 右 8）。
    Panel,
}

impl HeaderLevel {
    fn margin(self) -> (f32, f32) {
        match self {
            Self::Column => (tokens::SP_16, tokens::SP_8),
            Self::Panel => (tokens::SP_12, tokens::SP_8),
        }
    }
}

/// 列の見出しとパネルの見出しの帯（高さ `BAR_HEADER` 48・下に `BORDER_SUBTLE` の線）。
/// 横の列と同じ高さにして、下の線を横につなげます。中は左から右に並べます。
pub(crate) fn header_bar<R>(ui: &mut Ui, level: HeaderLevel, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (left, right) = level.margin();
    let (outer, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::BAR_HEADER),
        Sense::hover(),
    );
    ui.painter().hline(
        outer.x_range(),
        outer.bottom() - LINE / 2.0,
        Stroke::new(LINE, theme::BORDER_SUBTLE),
    );
    let inner = Rect::from_min_max(
        Pos2::new(outer.left() + left, outer.top()),
        Pos2::new(outer.right() - right, outer.bottom() - LINE),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(inner.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing = Vec2::new(tokens::SP_8, 0.0);
    add(&mut child)
}

/// 見出しの題（18/600 か 15/600）と、その後ろの補足（`TEXT_SECONDARY`。チャンネル名・会話名・持ち主の添え書き）。
/// あふれたら「…」で切り、補足は残りが `NOTE_MIN_ROOM` に満たなければ出しません。`width` まで使います。
/// 読み上げの名前は「題 · 補足」で、補足は見えていなくても名前に入れます。
pub(crate) fn header_text(
    ui: &mut Ui,
    level: HeaderLevel,
    title: &str,
    note: Option<&str>,
    width: f32,
) -> Response {
    let (title_role, note_role) = match level {
        HeaderLevel::Column => (TextRole::Heading, TextRole::Body),
        HeaderLevel::Panel => (TextRole::Title, TextRole::Label),
    };
    let mut job =
        LayoutJob::simple_singleline(title.to_owned(), title_role.font(), theme::TEXT_HEADING);
    job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
    let title_galley = ui.painter().layout_job(job);
    let room = width - title_galley.size().x - tokens::SP_8;
    let note_galley = note.filter(|_| room > NOTE_MIN_ROOM).map(|note| {
        let mut job =
            LayoutJob::simple_singleline(note.to_owned(), note_role.font(), theme::TEXT_SECONDARY);
        job.wrap = TextWrapping::truncate_at_width(room);
        ui.painter().layout_job(job)
    });
    let note_width = note_galley
        .as_ref()
        .map_or(0.0, |galley| tokens::SP_8 + galley.size().x);
    let height = title_galley.size().y;
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(title_galley.size().x + note_width, height),
        Sense::hover(),
    );
    let speak = match note {
        Some(note) => format!("{title}{SPEAK_SEPARATOR}{note}"),
        None => title.to_owned(),
    };
    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &speak));
    let title_right = rect.left() + title_galley.size().x;
    ui.painter()
        .galley(rect.left_top(), title_galley, theme::TEXT_HEADING);
    if let Some(galley) = note_galley {
        let top = rect.center().y - galley.size().y / 2.0;
        ui.painter().galley(
            Pos2::new(title_right + tokens::SP_8, top),
            galley,
            theme::TEXT_SECONDARY,
        );
    }
    response
}

/// 見出しの右の操作の間の縦の線の高さ。
const DIVIDER_HEIGHT: f32 = 16.0;

/// 見出しの右の操作の間の、種類の違いを分ける縦の線（高さ 16・`BORDER_STRONG`）。
pub(crate) fn header_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(LINE, DIVIDER_HEIGHT), Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        Stroke::new(LINE, theme::BORDER_STRONG),
    );
}

/// 見出しの右に並べる操作の 1 つ。`id` は押されたときに返すもの（画面の字で判定しないため）。
pub(crate) struct HeaderAction<'a, T> {
    pub(crate) id: T,
    pub(crate) icon: Icon,
    pub(crate) label: &'a str,
    pub(crate) enabled: bool,
    /// しまう順（小さいものから「その他」にしまう）。めったに使わないものほど小さくする。
    pub(crate) stash_order: u8,
}

/// 見出しの右に並べる操作の数の上限（ゲージは数えない）。
pub(crate) const HEADER_ACTIONS_MAX: usize = 4;

/// 操作を、並べるもの・「その他」にしまうものに分けます（どちらも `stash_orders` の位置）。
/// 4 つを超えるか、`room` に収まらないときは、しまう順の小さいものからしまいます。
fn split_actions(stash_orders: &[u8], room: f32) -> (Vec<usize>, Vec<usize>) {
    let side = ButtonStyle::Ghost.side();
    let fits = |count: usize| count as f32 * side + count.saturating_sub(1) as f32 * tokens::SP_2;
    let count = stash_orders.len();
    let mut shown = count.min(HEADER_ACTIONS_MAX);
    // しまうものがあるときは、その他のボタンの分も取る。
    while shown > 0 && fits(shown + usize::from(shown < count)) > room {
        shown -= 1;
    }
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(stash_orders[index]));
    let mut stashed = order.split_off(shown);
    order.sort_unstable();
    stashed.sort_unstable();
    (order, stashed)
}

/// 見出しの右に、アイコンボタン 32 を間 2 で並べ、収まらないものは「その他」（More）のメニューにしまいます。
/// 押された操作の `id` を返します。右から左に並べる `Layout` の中で呼びます（並びの右端が `actions` の最後になる）。
pub(crate) fn header_actions<T: Copy>(
    ui: &mut Ui,
    actions: &[HeaderAction<'_, T>],
    room: f32,
    more: &str,
) -> Option<T> {
    let orders: Vec<u8> = actions.iter().map(|action| action.stash_order).collect();
    let (visible, stashed) = split_actions(&orders, room);
    let mut clicked = None;
    ui.spacing_mut().item_spacing.x = tokens::SP_2;
    // 右から左に並ぶので、並びの最後から足す。
    for &index in visible.iter().rev() {
        let action = &actions[index];
        if icon_button(
            ui,
            action.icon,
            ButtonStyle::Ghost,
            action.label,
            action.enabled,
        )
        .clicked()
        {
            clicked = Some(action.id);
        }
    }
    if !stashed.is_empty() {
        let button = crate::icons::opener_button(ui, Icon::More, ButtonStyle::Ghost, more, true);
        overlay::menu(&button, |ui| {
            for &index in &stashed {
                let action = &actions[index];
                let row = MenuRow::new(action.icon, action.label);
                let row = if action.enabled {
                    row
                } else {
                    row.disabled("")
                };
                if row.show(ui).clicked() {
                    clicked = Some(action.id);
                }
            }
        });
    }
    clicked
}

/// パネルの見出し（48）。左にアイコン 18 → 題 → 持ち主の添え書き 13、右に `right` の中身（右から左に並べる）。
pub(crate) fn panel_header<R>(
    ui: &mut Ui,
    icon: Icon,
    title: &str,
    owner: Option<&str>,
    right: impl FnOnce(&mut Ui) -> R,
) -> R {
    header_bar(ui, HeaderLevel::Panel, |ui| {
        let inner = ui.max_rect();
        // 右の操作を先に置いて、残りの幅に題を入れる。
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(egui::Align::Center)),
        );
        right_ui.spacing_mut().item_spacing = Vec2::new(tokens::SP_2, 0.0);
        let result = right(&mut right_ui);
        let used = right_ui.min_rect().width();
        let room = (inner.width() - used - tokens::SP_8).max(0.0);
        let size = IconSize::Medium;
        icon.show(ui, size, theme::TEXT_SECONDARY);
        let room = room - size.px() - tokens::SP_8;
        header_text(ui, HeaderLevel::Panel, title, owner, room);
        result
    })
}

/// ツリーの区切りの見出し（ツリーの行と同じ `ROW_TREE` 28・13/600 `TEXT_SECONDARY`・上に線 `BORDER_SUBTLE`）。
/// 行の高さをそろえて並べるツリー（エクスプローラー）の中で、ツリーの後ろに別のまとまりを置くときに使います。
/// 読み上げは見出しで、乗せると `tip` を出します。
pub(crate) fn tree_section_header(ui: &mut Ui, title: &str, tip: &str) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_TREE), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, title));
    if ui.is_rect_visible(rect) {
        ui.painter().hline(
            rect.x_range(),
            rect.top() + LINE / 2.0,
            Stroke::new(LINE, theme::BORDER_SUBTLE),
        );
        let mut job =
            LayoutJob::simple_singleline(title.to_owned(), header_font(), theme::TEXT_SECONDARY);
        job.wrap = TextWrapping::truncate_at_width((rect.width() - tokens::SP_12 * 2.0).max(0.0));
        let galley = ui.painter().layout_job(job);
        ui.painter().galley(
            Pos2::new(
                rect.left() + tokens::SP_12,
                rect.center().y - galley.size().y / 2.0,
            ),
            galley,
            theme::TEXT_SECONDARY,
        );
    }
    response.tip(tip)
}

/// 区切りの見出し（`ROW_SM` 28・15/600）。左にアイコン 18 → 題 → 数（枠だけの数の印）、右に小のアイコンボタン
/// （ふつうは ＋ の 1 つ。ソース管理の「すべてステージ」など、まとめての操作を並べてもよい）。
/// 押された操作の番号を返します。
pub(crate) fn section_header(
    ui: &mut Ui,
    icon: Option<Icon>,
    title: &str,
    count: Option<usize>,
    actions: &[(Icon, &str)],
) -> Option<usize> {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Sense::hover(),
    );
    // 読み上げの名前に数も入れる（「ステージ済み  1」）。
    let speak = with_count(title, count);
    response.widget_info(|| WidgetInfo::labeled(Role::Heading, true, &speak));
    let center_y = rect.center().y;
    let mut left = rect.left();
    let mut right = rect.right();
    let mut clicked = None;
    for (position, (action, label)) in actions.iter().enumerate().rev() {
        let button = Rect::from_min_size(
            Pos2::new(right - tokens::CTL_SM, center_y - tokens::CTL_SM / 2.0),
            Vec2::splat(tokens::CTL_SM),
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(button));
        if icon_button(
            &mut child,
            *action,
            ButtonStyle::Small,
            label,
            ui.is_enabled(),
        )
        .clicked()
        {
            clicked = Some(position);
        }
        right = button.left() - tokens::SP_2;
    }
    if !actions.is_empty() {
        right -= tokens::SP_2;
    }
    if !ui.is_rect_visible(rect) {
        return clicked;
    }
    if let Some(icon) = icon {
        let size = IconSize::Medium;
        icon.paint(
            ui,
            Pos2::new(left + size.px() / 2.0, center_y),
            size,
            theme::TEXT_SECONDARY,
        );
        left += size.px() + tokens::SP_8;
    }
    let mut job = LayoutJob::simple_singleline(
        title.to_owned(),
        TextRole::Title.font(),
        theme::TEXT_HEADING,
    );
    job.wrap = TextWrapping::truncate_at_width((right - left).max(0.0));
    let galley = ui.painter().layout_job(job);
    let title_right = left + galley.size().x;
    ui.painter().galley(
        Pos2::new(left, center_y - galley.size().y / 2.0),
        galley,
        theme::TEXT_HEADING,
    );
    if let Some(count) = count {
        let width = count_width(ui, count);
        let badge = Rect::from_min_size(
            Pos2::new(title_right + tokens::SP_8, center_y - COUNT_HEIGHT / 2.0),
            Vec2::new(width, COUNT_HEIGHT),
        );
        if badge.right() <= right {
            paint_count(ui, badge, count, CountTone::Outline);
        }
    }
    clicked
}

// ---- タブ（Tabs） ----

/// タブの最大の幅。
const TAB_MAX_WIDTH: f32 = 220.0;

/// タブの左に置くもの。
pub(crate) enum TabLead<'a> {
    Icon(Icon),
    /// アバター 16（ブラウザのタブは開いたメンバーの顔）。
    Avatar(Paint<'a>),
}

/// タブの右の 20 の場所の印。乗せたとき・選んでいるときは × にします。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabMark {
    None,
    /// 保存していない変更の点（8・`TEXT_PRIMARY`）。
    Dirty,
    /// ブランチで足した（`OK`）・変えた（`WARN`）ファイルの点（6）。保存していない点（8・`TEXT_PRIMARY`）と
    /// 色と大きさの両方で見分けます（tanacode は色だけ）。両方あるときは保存していない点を出します。
    Changed(Color32),
    /// 数の印（人に頼んでいるブラウザのタブは `WARN`）。
    Count(usize, CountTone),
}

/// ターミナルのタブの終わった状態。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabDone {
    Running,
    /// 終わった（CheckCircle）。
    Exited,
    /// 失敗で終わった（ErrorCircle）。
    Failed,
}

/// タブ 1 つ。
pub(crate) struct Tab<'a> {
    pub(crate) lead: TabLead<'a>,
    pub(crate) name: &'a str,
    /// 持ち主の添え書き（11 `TEXT_SECONDARY`。「#invoice」「@reviewer · 終了」）。
    pub(crate) owner: Option<&'a str>,
    pub(crate) mark: TabMark,
    /// 右の 20 の印の意味（乗せたときの説明。「保存していない」「ブランチで変えた」）。
    pub(crate) mark_tip: Option<&'a str>,
    pub(crate) done: TabDone,
    /// × を出すか（閉じられないタブは出さない）。
    pub(crate) closable: bool,
}

impl<'a> Tab<'a> {
    pub(crate) fn new(lead: TabLead<'a>, name: &'a str) -> Self {
        Self {
            lead,
            name,
            owner: None,
            mark: TabMark::None,
            mark_tip: None,
            done: TabDone::Running,
            closable: true,
        }
    }
}

/// タブの帯で押されたもの。
#[derive(Default)]
pub(crate) struct TabBarResponse {
    pub(crate) selected: Option<usize>,
    pub(crate) closed: Option<usize>,
}

/// タブの帯（高さ `BAR_TAB` 40・地 `BG_CHROME`・下に `BORDER_SUBTLE`）。帯の右の ＋ などは `trailing` で置きます
/// （右から左に並ぶ）。タブが多いときは横に回します。
pub(crate) fn tab_bar(
    ui: &mut Ui,
    id: egui::Id,
    tabs: &[Tab<'_>],
    active: Option<usize>,
    close_label: &str,
    trailing: impl FnOnce(&mut Ui),
) -> TabBarResponse {
    let mut out = TabBarResponse::default();
    let (outer, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::BAR_TAB),
        Sense::hover(),
    );
    ui.painter().rect_filled(outer, 0.0, theme::BG_CHROME);
    ui.painter().hline(
        outer.x_range(),
        outer.bottom() - LINE / 2.0,
        Stroke::new(LINE, theme::BORDER_SUBTLE),
    );
    // 帯の右（＋）。
    let mut right_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(outer.shrink2(Vec2::new(tokens::SP_8, 0.0)))
            .layout(Layout::right_to_left(egui::Align::Center)),
    );
    right_ui.spacing_mut().item_spacing = Vec2::new(tokens::SP_2, 0.0);
    trailing(&mut right_ui);
    let used = right_ui.min_rect().width();
    let strip = Rect::from_min_max(
        outer.min,
        Pos2::new(
            (outer.right() - used - tokens::SP_8 * 2.0).max(outer.left()),
            outer.bottom(),
        ),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(strip)
            .layout(Layout::left_to_right(egui::Align::Min)),
    );
    child.set_clip_rect(strip.intersect(ui.clip_rect()));
    egui::ScrollArea::horizontal()
        .id_salt(id)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(&mut child, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                for (index, tab) in tabs.iter().enumerate() {
                    let (selected, closed) =
                        tab_button(ui, tab, active == Some(index), close_label);
                    if closed {
                        out.closed = Some(index);
                    } else if selected {
                        out.selected = Some(index);
                    }
                }
            });
        });
    out
}

/// タブ 1 つ。返すのは（選ばれた・閉じられた）。
fn tab_button(ui: &mut Ui, tab: &Tab<'_>, active: bool, close_label: &str) -> (bool, bool) {
    let name_font = TextRole::Label.font();
    let owner_font = TextRole::Caption.font();
    let lead = match tab.lead {
        TabLead::Icon(_) => IconSize::Medium.px(),
        TabLead::Avatar(_) => tokens::AV_16,
    };
    let owner_width = tab.owner.map_or(0.0, |owner| {
        ui.painter()
            .layout_no_wrap(owner.to_owned(), owner_font.clone(), Color32::PLACEHOLDER)
            .size()
            .x
            + tokens::SP_8
    });
    // 内側 左 12 右 4・アイコン・間 8・名前・添え書き・間 4・右の 20。
    let fixed = tokens::SP_12 + lead + tokens::SP_8 + tokens::SP_4 + TRAIL_MIN + tokens::SP_4;
    let name_full = ui
        .painter()
        .layout_no_wrap(tab.name.to_owned(), name_font.clone(), Color32::PLACEHOLDER)
        .size()
        .x;
    let width = (fixed + name_full + owner_width).min(TAB_MAX_WIDTH);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, tokens::BAR_TAB), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, active, tab.name));
    let hovered = ui.rect_contains_pointer(rect);
    let done = tab.done != TabDone::Running;
    let color = if active {
        theme::TEXT_HEADING
    } else if done {
        theme::TEXT_TERTIARY
    } else if hovered {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_SECONDARY
    };
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if active {
            painter.rect_filled(rect, 0.0, theme::BG_PANEL);
            // 選んでいるタブの上の辺に、2px のグラデーション。
            let edge = Rect::from_min_size(
                rect.left_top(),
                Vec2::new(rect.width(), tokens::FOCUS_RING_WIDTH),
            );
            fx::gradient_bar(ui, edge, fx::grad_short);
        } else if hovered {
            painter.rect_filled(rect, 0.0, theme::BG_HOVER);
        }
        painter.vline(
            rect.right() - LINE / 2.0,
            rect.y_range(),
            Stroke::new(LINE, theme::BORDER_SUBTLE),
        );
        let center_y = rect.center().y;
        let mut x = rect.left() + tokens::SP_12;
        let icon_color = if active { theme::IDE } else { color };
        match &tab.lead {
            TabLead::Icon(icon) => {
                let icon = match tab.done {
                    TabDone::Running => *icon,
                    TabDone::Exited => Icon::CheckCircle,
                    TabDone::Failed => Icon::ErrorCircle,
                };
                icon.paint(
                    ui,
                    Pos2::new(x + lead / 2.0, center_y),
                    IconSize::Medium,
                    icon_color,
                );
            }
            TabLead::Avatar(paint) => paint(
                ui,
                Rect::from_min_size(Pos2::new(x, center_y - lead / 2.0), Vec2::splat(lead)),
            ),
        }
        x += lead + tokens::SP_8;
        let text_right = rect.right() - tokens::SP_4 - TRAIL_MIN - tokens::SP_4;
        let name_room = (text_right - x - owner_width).max(tokens::SP_24);
        let name = middle_ellipsis(ui, tab.name, &name_font, name_room);
        let galley = ui.painter().layout_no_wrap(name, name_font, color);
        let name_right = x + galley.size().x;
        ui.painter().galley(
            Pos2::new(x, center_y - galley.size().y / 2.0),
            galley,
            color,
        );
        if let Some(owner) = tab.owner {
            let left = name_right + tokens::SP_8;
            if text_right - left > tokens::SP_12 {
                let mut job = LayoutJob::simple_singleline(
                    owner.to_owned(),
                    owner_font,
                    theme::TEXT_SECONDARY,
                );
                job.wrap = TextWrapping::truncate_at_width(text_right - left);
                let galley = ui.painter().layout_job(job);
                ui.painter().galley(
                    Pos2::new(left, center_y - galley.size().y / 2.0),
                    galley,
                    theme::TEXT_SECONDARY,
                );
            }
        }
    }
    let slot = Rect::from_center_size(
        Pos2::new(
            rect.right() - tokens::SP_4 - TRAIL_MIN / 2.0,
            rect.center().y,
        ),
        Vec2::splat(tokens::CTL_SM),
    );
    let mut closed = false;
    if shows_close(tab, hovered, active) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot));
        let label = format!("{close_label} {}", tab.name);
        let close = icon_button(
            &mut child,
            Icon::Close,
            ButtonStyle::Small,
            close_label,
            true,
        );
        close.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
        closed = close.clicked();
    } else if ui.is_rect_visible(slot) {
        match tab.mark {
            TabMark::None => {}
            TabMark::Dirty => {
                ui.painter()
                    .circle_filled(slot.center(), DOT / 2.0, theme::TEXT_PRIMARY);
            }
            TabMark::Changed(color) => {
                ui.painter()
                    .circle_filled(slot.center(), DOT_SMALL / 2.0, color);
            }
            TabMark::Count(count, tone) => {
                let width = count_width(ui, count);
                paint_count(
                    ui,
                    Rect::from_center_size(slot.center(), Vec2::new(width, COUNT_HEIGHT)),
                    count,
                    tone,
                );
            }
        }
    }
    let mut response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    // 右の 20 の印は色と大きさだけで分けないよう、乗せたときに意味を言葉で出す（乗せると印は × に替わる）。
    if let Some(tip) = tab.mark_tip {
        response = response.tip(tip);
    }
    (response.clicked(), closed)
}

/// 真ん中を省くときに、拡張子の前の後ろから見せる文字の数。
const ELLIPSIS_BACK: usize = 2;
/// 後ろの文字を見せるのは、頭がこの文字数より長い間だけ。
const ELLIPSIS_HEAD_MIN: usize = 4;

/// タブの右の 20 に × を出すか。乗せたときと、選んでいて印が無いときに出します
/// （保存していない点は、選んでいても乗せるまで残す）。
fn shows_close(tab: &Tab<'_>, hovered: bool, active: bool) -> bool {
    tab.closable && (hovered || active && tab.mark == TabMark::None)
}

/// 長い名前の真ん中を「…」で省きます（拡張子を残す）。
pub(crate) fn middle_ellipsis(ui: &Ui, text: &str, font: &FontId, width: f32) -> String {
    let measure = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER)
            .size()
            .x
    };
    if measure(text) <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    // 拡張子（最後の「.」から後ろ）は残す。
    let tail_len = text
        .rfind('.')
        .filter(|&at| at > 0)
        .map_or(0, |at| text[at..].chars().count())
        .min(chars.len());
    let mut head = chars.len() - tail_len;
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    // 拡張子の前の後ろから `ELLIPSIS_BACK` 文字までを見せる（頭が `ELLIPSIS_HEAD_MIN` 文字より短くなるまで）。
    let mut back = 0;
    loop {
        let candidate = format!(
            "{}…{}{}",
            chars[..head].iter().collect::<String>(),
            chars[chars.len() - tail_len - back..chars.len() - tail_len]
                .iter()
                .collect::<String>(),
            tail
        );
        if measure(&candidate) <= width || head == 0 {
            return candidate;
        }
        head -= 1;
        if back < ELLIPSIS_BACK
            && head > ELLIPSIS_HEAD_MIN
            && chars.len() - tail_len > head + back + 1
        {
            back += 1;
        }
    }
}

// ---- 縦のアイコンバー（ActivityBar） ----

/// アイコンバーのボタンの選択の見せ方。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActivityKind {
    /// サイドに開く項目: アイコン `IDE`＋右の辺に 2px の `IDE` の線（上下 8 空ける）。
    Side,
    /// 中央に開く項目（ブラウザ・ターミナル）: アイコン `IDE`＋内側 32×32 に `BG_SELECTED_IDE` の面。
    Center,
}

/// アイコンバーのボタンの右上の印。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActivityBadge {
    None,
    /// 数の印 18（人に頼んでいる件数は `WARN`、未読のメンションは `BLUE`）。
    Count(usize, CountTone),
}

/// アイコンバーのボタンの数の印の位置（ボタンの上の辺と右の辺から）。
const ACTIVITY_BADGE_TOP: f32 = 5.0;
const ACTIVITY_BADGE_RIGHT: f32 = 6.0;
/// アイコンバーの数の印の周りを地の色で抜く幅。
const ACTIVITY_BADGE_CUT: f32 = 1.0;

/// 低いウィンドウで詰めるときの、ボタンの高さの下限（アイコン 24 と、数の印が重ならない高さ）。
const ACTIVITY_BUTTON_MIN: f32 = 28.0;

/// アイコンバーのボタンの高さ。`room` の高さに、3 つのまとまりの印と間の線と `count` 個のボタンが入れば 40、
/// 入らなければ入る高さまで詰めます。
pub(crate) fn activity_button_height(room: f32, count: usize) -> f32 {
    let owners = 3.0 * ACTIVITY_OWNER_HEIGHT;
    let separators = 2.0 * (LINE + 2.0 * tokens::SP_8);
    ((room - tokens::SP_8 - owners - separators) / count as f32)
        .floor()
        .clamp(ACTIVITY_BUTTON_MIN, tokens::ACTIVITY_BUTTON_HEIGHT)
}

/// 縦のバーのボタン（44×40。低いウィンドウでは `activity_button_height`）。ショートカットはボタンに書かず、ツールチップに出します（`keys`）。
pub(crate) fn activity_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    keys: Option<&str>,
    (on, height): (bool, f32),
    kind: ActivityKind,
    badge: ActivityBadge,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(tokens::COL_ACTIVITY, height), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, on, label));
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let inner = Rect::from_center_size(rect.center(), Vec2::splat(tokens::CTL_MD));
        if on && kind == ActivityKind::Center {
            ui.painter()
                .rect_filled(inner, tokens::R_SM, theme::BG_SELECTED_IDE);
        } else if hovered {
            ui.painter()
                .rect_filled(inner, tokens::R_SM, tokens::WHITE_A04);
        }
        let color = if on {
            theme::IDE
        } else if hovered {
            theme::TEXT_HEADING
        } else {
            theme::TEXT_SECONDARY
        };
        if on && kind == ActivityKind::Side {
            let bar = Rect::from_min_max(
                Pos2::new(
                    rect.right() - tokens::FOCUS_RING_WIDTH,
                    rect.top() + tokens::SP_8,
                ),
                Pos2::new(rect.right(), rect.bottom() - tokens::SP_8),
            );
            ui.painter().rect_filled(bar, 0.0, theme::IDE);
        }
        icon.paint(ui, rect.center(), IconSize::Bar, color);
        // 右上（上 5・右 6）に印。
        let corner = Pos2::new(
            rect.right() - ACTIVITY_BADGE_RIGHT,
            rect.top() + ACTIVITY_BADGE_TOP,
        );
        match badge {
            ActivityBadge::None => {}
            ActivityBadge::Count(count, tone) => {
                let width = count_width(ui, count);
                let badge = Rect::from_min_size(
                    Pos2::new(corner.x - width, corner.y),
                    Vec2::new(width, COUNT_HEIGHT),
                );
                // アイコンの線と重ならないよう、印の下（と周り 1px）を地の色で抜く（枠だけの印も読めるように）。
                ui.painter().rect_filled(
                    badge.expand(ACTIVITY_BADGE_CUT),
                    tokens::R_FULL,
                    theme::BG_CHROME,
                );
                paint_count(ui, badge, count, tone);
            }
        }
        fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_SM));
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let response = match keys {
        Some(keys) => response.tip_keys(label, keys),
        None => response.tip(label),
    };
    response.clicked()
}

/// アイコンバーの持ち主の印の高さ。
const ACTIVITY_OWNER_HEIGHT: f32 = 28.0;
/// 持ち主の印の大きさ（アバター。マスターの王冠の角 14 を足しても顔が見える大きさ）。
pub(crate) const ACTIVITY_OWNER_SIZE: f32 = tokens::AV_24;

/// アイコンバーの、まとまりの頭の持ち主の印（高さ 28・押せない。乗せると誰のものかを出す）。
/// `paint` には `ACTIVITY_OWNER_SIZE` の四角を渡します。
pub(crate) fn activity_owner(ui: &mut Ui, tip: &str, paint: impl FnOnce(&Ui, Rect)) {
    activity_owner_with(ui, tip, Sense::hover(), paint);
}

/// `activity_owner` を、押せる形にもできる物（`sense` がクリックなら、乗せたときと開いている間は面を敷く）。
pub(crate) fn activity_owner_with(
    ui: &mut Ui,
    tip: &str,
    sense: Sense,
    paint: impl FnOnce(&Ui, Rect),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(tokens::COL_ACTIVITY, ACTIVITY_OWNER_HEIGHT),
        sense,
    );
    if sense.senses_click() {
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, tip));
    }
    if ui.is_rect_visible(rect) {
        if sense.senses_click() && (response.hovered() || response.has_focus()) {
            let face = Rect::from_center_size(rect.center(), Vec2::splat(ACTIVITY_OWNER_HEIGHT));
            ui.painter()
                .rect_filled(face, tokens::R_SM, theme::BG_HOVER);
        }
        paint(
            ui,
            Rect::from_center_size(rect.center(), Vec2::splat(ACTIVITY_OWNER_SIZE)),
        );
    }
    response.clone().tip(tip);
    response
}

/// アイコンバーの、まとまりの間の線（幅 20・`BORDER_STRONG`・上下 8）。
pub(crate) fn activity_separator(ui: &mut Ui) {
    let height = LINE + 2.0 * tokens::SP_8;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(tokens::COL_ACTIVITY, height), Sense::hover());
    ui.painter().hline(
        rect.center().x - tokens::SP_20 / 2.0..=rect.center().x + tokens::SP_20 / 2.0,
        rect.center().y,
        Stroke::new(LINE, theme::BORDER_STRONG),
    );
}

// ---- 列 ----

/// 列（パネル）の中身を、いまの幅に止めて描きます。egui のパネルは中身の幅に合わせて広がるので、
/// 長い行（検索の結果など）があっても列が広がらないよう、中身が取った幅ではなく列の幅だけを親に返します。
/// はみ出した分は切り取られるので、長い行は中で「…」にするか横に回します。
pub(crate) fn pinned_width<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let rect = ui.max_rect();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(*ui.layout()));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let result = add(&mut child);
    ui.advance_cursor_after_rect(rect);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 探した語に当たる所を_大文字小文字を区別せず_重ならないように分ける() {
        let terms =
            |words: &[&str]| -> Vec<String> { words.iter().map(|w| (*w).to_owned()).collect() };
        assert_eq!(
            highlight_parts(
                "税率の設定は Settings に置く",
                &terms(&["税率", "settings"])
            ),
            [
                ("税率", true),
                ("の設定は ", false),
                ("Settings", true),
                (" に置く", false),
            ]
        );
        // 当たりが重なるときは、先に始まる長い方
        assert_eq!(
            highlight_parts("abcd", &terms(&["bc", "abc"])),
            [("abc", true), ("d", false)]
        );
        assert_eq!(highlight_parts("無し", &terms(&["税"])), [("無し", false)]);
        assert_eq!(
            highlight_parts("", &terms(&["税"])),
            Vec::<(&str, bool)>::new()
        );
    }

    #[test]
    fn 小文字にするとバイト数が変わる文字があっても_正しい所を強調する() {
        let parts = |text: &'static str, term: &str| highlight_parts(text, &[term.to_owned()]);
        // İ は 2 → 3 バイト、オームの記号は 3 → 2 バイトになり、合計は変わらない。
        assert_eq!(
            parts("İ日本語\u{2126}", "日本"),
            [("İ", false), ("日本", true), ("語\u{2126}", false)]
        );
        assert_eq!(
            parts("İstanbul 5 \u{2126}", "stanbul"),
            [("İ", false), ("stanbul", true), (" 5 \u{2126}", false)]
        );
        assert_eq!(parts("aİİ", "i"), [("a", false), ("İ", true), ("İ", true)]);
        assert_eq!(parts("ΟΔΟΣ", "οδος"), [("ΟΔΟΣ", true)]);
    }

    #[test]
    fn 右の印は確認待ちを先に_1_つだけ選ぶ() {
        let clock = || Some("11:34".to_owned());
        assert_eq!(Mark::pick(Activity::Waiting, 3, true, clock()), Mark::Pulse);
        assert_eq!(
            Mark::pick(Activity::Browser, 3, true, clock()),
            Mark::Icon(Icon::Globe, theme::WARN)
        );
        assert_eq!(
            Mark::pick(Activity::Working, 3, true, clock()),
            Mark::Spinner
        );
        // 裏の作業待ちは、未読より先（終わるまで手が空いていないのと同じに扱う）。
        assert_eq!(
            Mark::pick(Activity::Background(1), 3, true, clock()),
            Mark::Icon(Icon::Terminal, theme::TEXT_SECONDARY)
        );
        assert_eq!(
            Mark::pick(Activity::Idle, 3, true, clock()),
            Mark::Count(3, CountTone::Blue)
        );
        assert_eq!(
            Mark::pick(Activity::Idle, 0, true, clock()),
            Mark::Dot(theme::BLUE, DOT)
        );
        // 再開待ちの時計は、読んだあと（ほかの印が無いとき）だけ出す。
        assert_eq!(
            Mark::pick(Activity::Idle, 0, false, clock()),
            Mark::Clock("11:34".to_owned())
        );
        assert_eq!(Mark::pick(Activity::Idle, 0, false, None), Mark::None);
    }

    #[test]
    fn 様子は旗から確認待ち_ブラウザ待ち_作業中_裏の作業待ちの順に_1_つ選ぶ() {
        let all = Signals {
            stopping: false,
            reply: true,
            browser: true,
            working: true,
            background: 2,
            offline: true,
            connecting: true,
        };
        assert_eq!(Activity::of(all), Activity::Waiting);
        // 止めている間は、ほかの旗より先に「止めています」を出す（印は止めるのアイコン）。
        let stopping = Activity::of(Signals {
            stopping: true,
            ..all
        });
        assert_eq!(stopping, Activity::Stopping);
        assert_eq!(
            Mark::pick(stopping, 3, true, None),
            Mark::Icon(Icon::Stop, theme::WARN)
        );
        // 許可を待っている間にブラウザの頼みも来たら、確認待ちのまま。
        assert_eq!(
            Activity::of(Signals {
                reply: false,
                ..all
            }),
            Activity::Browser
        );
        assert_eq!(
            Activity::of(Signals {
                reply: false,
                browser: false,
                ..all
            }),
            Activity::Working
        );
        assert_eq!(
            Activity::of(Signals {
                background: 2,
                ..Signals::default()
            }),
            Activity::Background(2)
        );
        assert_eq!(Activity::of(Signals::default()), Activity::Idle);
        // オフラインは、何もしていないときだけ出す（文字だけで伝え、印は出さない。メンションの数・未読・時計は出す）。
        let offline = Activity::of(Signals {
            offline: true,
            ..Signals::default()
        });
        assert_eq!(offline, Activity::Offline);
        // つないでいる途中は、オフラインより先に出す（印は動いている印）。
        let connecting = Activity::of(Signals {
            offline: true,
            connecting: true,
            ..Signals::default()
        });
        assert_eq!(connecting, Activity::Connecting);
        assert_eq!(Mark::pick(connecting, 0, false, None), Mark::Spinner);
        assert_eq!(Mark::pick(offline, 0, false, None), Mark::None);
        assert_eq!(
            Mark::pick(offline, 2, false, None),
            Mark::Count(2, CountTone::Blue)
        );
        assert_eq!(
            Mark::pick(offline, 0, true, None),
            Mark::Dot(theme::BLUE, DOT)
        );
    }

    #[test]
    fn 見出しの操作は_4_つまで並べ_狭いとしまう順にしまう() {
        // しまう順: アーカイブ 0・名前を変える 1・書き出す 2・圧縮 3。
        let orders = [1, 3, 2, 0];
        let wide = 1_000.0;
        assert_eq!(split_actions(&orders, wide), (vec![0, 1, 2, 3], vec![]));
        // 5 つ目は「その他」へ。
        assert_eq!(split_actions(&[1, 3, 2, 0, 4], wide).1, vec![3]);
        // 4 つがちょうど入る幅なら、しまわない。
        let side = ButtonStyle::Ghost.side();
        let four = 4.0 * side + 3.0 * tokens::SP_2;
        assert_eq!(split_actions(&orders, four).1, Vec::<usize>::new());
        // 1 つでも足りなければ「その他」の分も要るので、アーカイブと名前を変えるをしまう。
        assert_eq!(split_actions(&orders, four - 1.0), (vec![1, 2], vec![0, 3]));
        // さらに狭ければ、次は書き出す。
        let two = 2.0 * side + tokens::SP_2;
        assert_eq!(split_actions(&orders, two + side), (vec![1], vec![0, 2, 3]));
    }

    #[test]
    fn 選んでいるタブでも_保存していない点は乗せるまで残す() {
        let mut tab = Tab::new(TabLead::Icon(Icon::File), "main.rs");
        assert!(shows_close(&tab, false, true));
        tab.mark = TabMark::Dirty;
        assert!(!shows_close(&tab, false, true));
        assert!(shows_close(&tab, true, true));
        assert!(!shows_close(&tab, false, false));
        tab.closable = false;
        assert!(!shows_close(&tab, true, true));
    }

    #[test]
    fn 畳んだ一覧の見出しには数と確認待ちを出す() {
        use egui_kittest::kittest::Queryable;
        // アプリと同じく、アイコン（SVG）を読む仕組みと書体を入れる。
        let mut harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(|ui| {
                let mut out = ListHeaderResponse::default();
                list_header(
                    ui,
                    egui::Id::unique("test_list_header"),
                    "Channels",
                    3,
                    Some("Waiting"),
                    ListHeaderActions {
                        add: Some("Create a channel"),
                        filter: None,
                    },
                    &mut out,
                );
            });
        harness.run_steps(2);
        // 開いているときは、数も確認待ちも出さない。
        harness.get_by_label("Channels").click();
        harness.run_steps(2);
        harness.get_by_label("Channels  3 · Waiting");
    }

    #[test]
    fn 数の印は_99_を超えたら_99_プラス() {
        assert_eq!(count_text(7), "7");
        assert_eq!(count_text(99), "99");
        assert_eq!(count_text(100), "99+");
    }

    #[test]
    fn 行の高さはデザインの段() {
        assert_eq!(RowKind::Single.height(), 28.0);
        assert_eq!(RowKind::Relaxed.height(), 36.0);
        assert_eq!(RowKind::Double.height(), 48.0);
        assert_eq!(RowKind::Triple.height(), 68.0);
        assert_eq!(
            RowKind::Tree {
                depth: 2,
                open: None
            }
            .height(),
            28.0
        );
    }
}
