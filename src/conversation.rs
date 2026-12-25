//! 会話の部品（デザインシステムの Card・AwaitCard・MasterLogCard・ToolCard・Post・EventRow・AgentTurn）。
//!
//! 正本は `docs/design/system/api/components/` の同じ名前の文書です。会話の中のカードは 1 つの骨格
//! （`card`）にし、種類の違いは見出しのアイコンと色、枠の色だけで出します。色の印の意味は
//! 「人の対応待ち = `WARN`・エージェントの作業 = 流れるグラデーション・情報 = `BORDER_STRONG`」で、答えたあとや止まっている物に枠は付けません。
//! 状態は見出しのアイコンの色で出します。画面の数字は `tokens` の段、色は `theme` と `tokens` の定数だけを使います。
//!
//! `app` の子のモジュールで、会話の型（`ToolRow`・`PostsView` など）はそのまま使います。

use super::*;
use crate::aside::{Aside, AsideKind};
use crate::channel::Attached;
use crate::status_ui::{self, SpinnerSize};
use crate::tokens::TextRole;
use crate::workflow::{AgentRun, RunState};
use eframe::egui::Rangef;

// ==================== 共通 ====================

/// 役割の字で 1 行のラベルを作ります（選べない字）。
fn text(role: TextRole, value: impl Into<String>, color: Color32) -> egui::Label {
    egui::Label::new(RichText::new(value).font(role.font()).color(color)).selectable(false)
}

/// 経過の時計（「0:12」「12:05」「1:02:03」）。実行中のツールの状態の文に使います。
pub(super) fn clock_text(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// 脈打つ点（確認待ち）を 8 の箱に描きます。
fn pulse_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(tokens::SP_8), Sense::hover());
    if ui.is_rect_visible(rect) {
        fx::paint_pulse(ui, rect.center(), tokens::SP_8, color);
    }
}

/// ぐるぐる 18（Indicator のぐるぐる）。
fn spinner_14(ui: &mut Ui) {
    status_ui::spinner(ui, SpinnerSize::Medium);
}

// ==================== Card ====================

/// カードの色の印。完了・失敗は答えたあとの畳んだ行（`answered_card`）、エージェントの作業は `tool_card` が受け持ちます。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CardMark {
    /// 人の対応待ち（許可・計画・質問・MCP・ブラウザの頼み）。枠 `WARN`、右に脈打つ点と「確認待ち」。
    Await,
    /// 情報（メンションで届いた依頼）。枠 `BORDER_STRONG`、見出しのアイコンは `TEXT_SECONDARY`。
    Info,
    /// `Info` と同じ見た目で、見出しを押すと元の場所を開ける（右端に山形）。
    Link,
}

/// カードの見出しの行。
pub(super) struct CardHead<'a> {
    /// 種類のアイコン（色は印で決まる）。
    pub icon: Icon,
    pub title: &'a str,
    /// 誰から・どこで（`@名前 · 接続 · モデル`）。
    pub from: Option<&'a str>,
    /// 題が入りきらないとき、切り詰めずに 2 行まで折り返す（題に数を含み、狭い列でも数を見せたいもの）。
    pub wrap_title: bool,
}

/// 折り返す題の行数の上限（`CardHead::wrap_title`）。
const TITLE_WRAP_ROWS: usize = 2;

/// 会話の中のカードの骨格: 枠 1px・`R_MD`・地 `BG_SURFACE`。見出しの行（最小 40・内側 8×12）の下に本文
/// （内側 左右 12・下 12・間 8）。下の操作は本文の終わりに `card_footer` で置きます。
pub(super) fn card<R>(
    ui: &mut Ui,
    l: &L10n,
    mark: CardMark,
    head: CardHead,
    body: impl FnOnce(&mut Ui) -> R,
) -> R {
    let (border, icon_color) = match mark {
        CardMark::Await => (theme::WARN, theme::WARN),
        CardMark::Info | CardMark::Link => (theme::BORDER_STRONG, theme::TEXT_SECONDARY),
    };
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(tokens::radius(tokens::R_MD))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            card_head(ui, l, mark, &head, icon_color);
            Frame::new()
                .inner_margin(Margin {
                    left: tokens::SP_12 as i8,
                    right: tokens::SP_12 as i8,
                    top: 0,
                    bottom: tokens::SP_12 as i8,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
                    body(ui)
                })
                .inner
        })
        .inner
}

/// 見出しの行: [アイコン 18] 題 15 太字・誰から 13 …… 右に状態。
/// 狭くて題と状態が 1 行に入らないときは、状態を題の下の行に回し、題は 2 行まで折り返す（何の確認かを読めるように）。
fn card_head(ui: &mut Ui, l: &L10n, mark: CardMark, head: &CardHead, icon_color: Color32) {
    Frame::new()
        .inner_margin(Margin {
            left: tokens::SP_12 as i8,
            right: tokens::SP_12 as i8,
            top: tokens::SP_8 as i8,
            bottom: tokens::SP_8 as i8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // 押せないカード（停止している間など）は回答を待っていないので、「確認待ち」を出さない。
            let waiting =
                (mark == CardMark::Await && ui.is_enabled()).then(|| l.t("agent_waiting"));
            // 題と状態（点 8・間 6・文）が 1 行に入るか。
            let title_width = text_width(ui, head.title, TextRole::Title);
            let waiting_width = waiting.as_deref().map_or(0.0, |waiting| {
                tokens::SP_8 + tokens::SP_8 + text_width(ui, waiting, TextRole::Label)
            });
            let lead = IconSize::Medium.px() + tokens::SP_8;
            let wraps = waiting.is_some()
                && lead + title_width + tokens::SP_8 + waiting_width > ui.available_width();
            ui.spacing_mut().item_spacing.y = tokens::SP_4;
            ui.horizontal(|ui| {
                // 見出しの行は最小 40（内側 8 を上下に足す）。
                ui.set_min_height(tokens::ROW_LG - tokens::SP_8 - tokens::SP_16);
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                head.icon.show(ui, IconSize::Medium, icon_color);
                if head.wrap_title || wraps {
                    let mut job = egui::text::LayoutJob::single_section(
                        head.title.to_owned(),
                        egui::TextFormat::simple(TextRole::Title.font(), theme::TEXT_HEADING),
                    );
                    job.wrap.max_rows = TITLE_WRAP_ROWS;
                    job.wrap.overflow_character = Some('…');
                    ui.add(Prose::new(job).selectable(false));
                } else if mark == CardMark::Link {
                    // 山形の場所を先に取り、長い題は山形の手前で切る。
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Icon::ChevronRight.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(
                                text(TextRole::Title, head.title, theme::TEXT_HEADING).truncate(),
                            );
                        });
                    });
                } else {
                    ui.add(text(TextRole::Title, head.title, theme::TEXT_HEADING).truncate());
                }
                // 右に置く物が無ければ、並びを作らない（空の並びでも間の分だけ行が広がり、カードが列をはみ出す）。
                // 「…」しか入らないほど狭ければ、誰からかも出さない。
                let status = waiting.as_deref().filter(|_| !wraps);
                let from_fits = |ui: &Ui| ui.available_width() >= tokens::SP_32;
                if status.is_some() || (head.from.is_some() && from_fits(ui)) {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                        if let Some(waiting) = status {
                            ui.add(text(TextRole::Label, waiting, theme::WARN));
                            pulse_dot(ui, theme::WARN);
                        }
                        if let Some(from) = head.from.filter(|_| from_fits(ui)) {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    text(TextRole::Label, from, theme::TEXT_SECONDARY).truncate(),
                                );
                            });
                        }
                    });
                }
            });
            if wraps && let Some(waiting) = &waiting {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // 点の左端を題のアイコンの左端に（絵は箱の 2 内側から始まる）、字を題の頭にそろえる。
                    // それで入らないほど狭ければ、字を点のすぐ右に置く。
                    ui.add_space(tokens::SP_2);
                    pulse_dot(ui, theme::WARN);
                    let dot = tokens::SP_2 + tokens::SP_8;
                    let label = waiting_width - 2.0 * tokens::SP_8;
                    let aligned = lead - dot;
                    let fits = aligned + label <= ui.available_width();
                    ui.add_space(if fits { aligned } else { tokens::SP_8 });
                    ui.add(text(TextRole::Label, waiting, theme::WARN).truncate());
                });
            }
        });
}

/// 会話の中のボタン（中の大きさの Button）。置き場所の幅（`max_rect`）より長い文字は、ボタンの中で折り返します。
/// 許可の範囲などが読めないまま選ぶことにならないよう、「…」で切りません。
fn text_button(ui: &mut Ui, icon: Icon, label: &str, tone: ButtonTone) -> egui::Response {
    let max = ui.max_rect().width();
    Button::new(icon, label, tone).wrap_width(max).show(ui)
}

/// 1 行で描いたときの文の幅。
fn text_width(ui: &Ui, value: &str, role: TextRole) -> f32 {
    ui.painter()
        .layout_no_wrap(value.to_owned(), role.font(), Color32::PLACEHOLDER)
        .size()
        .x
}

/// カードの下の操作の左の欄（理由・補足）。欄の幅を受け取って描きます。
pub(super) type FooterField<'a> = &'a mut dyn FnMut(&mut Ui, f32);

/// カードの下の操作。理由・補足の欄（あれば）を左に、ボタンを右に寄せます（決定がいちばん右）。
/// `buttons` は右から左へ置くので、決定から先に足します。狭いときは欄が 1 行を取り、ボタンは次の行の右に寄せます。
/// ボタンが 1 行に入らなければ、右に寄せて縦に積みます（決定がいちばん下。左へはみ出してカードを広げない）。
/// 入るかどうかは毎フレーム、見えない所でボタンを並べて測って決めます（言語を変えて字が変わっても古い幅を使わない）。
/// `field` には欄の幅が渡ります。
pub(super) fn card_footer(
    ui: &mut Ui,
    field: Option<FooterField>,
    mut buttons: impl FnMut(&mut Ui),
) {
    let width = ui.available_width();
    let row_width = footer_probe(
        ui,
        "row",
        Layout::right_to_left(Align::Center),
        &mut buttons,
    )
    .x;
    let stacked = row_width > width;
    let narrow = width < tokens::COL_CHAT_MIN || stacked;
    let mut field = field;
    if narrow && let Some(field) = field.as_mut() {
        field(ui, ui.available_width());
    }
    if stacked {
        let height = footer_probe(ui, "stack", Layout::top_down(Align::Max), &mut buttons).y;
        let row = ui.allocate_ui_with_layout(
            Vec2::new(width, height),
            Layout::bottom_up(Align::Max),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
                buttons(ui);
            },
        );
        crate::jump_latest::keep_out(ui, row.response.rect);
    } else {
        let row = ui.allocate_ui_with_layout(
            Vec2::new(width, tokens::CTL_MD),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                buttons(ui);
                if !narrow && let Some(field) = field.as_mut() {
                    let width = ui.available_width() - tokens::SP_8;
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| field(ui, width));
                }
            },
        );
        crate::jump_latest::keep_out(ui, row.response.rect);
    }
}

/// カードの下のボタンを、見えない（押せない・場所を取らない）所に並べて大きさを測ります。
/// `row` は 1 行に並べた幅（字を切らないよう広い所に置く）、`stack` は今の幅で縦に積んだ高さを測るのに使います。
fn footer_probe(
    ui: &mut Ui,
    salt: &str,
    layout: Layout,
    buttons: &mut impl FnMut(&mut Ui),
) -> Vec2 {
    let wide = layout.main_dir.is_horizontal();
    let width = if wide {
        tokens::DLG_XL * 4.0
    } else {
        ui.available_width()
    };
    let rect = Rect::from_min_size(ui.cursor().min, Vec2::new(width, tokens::CTL_MD));
    let mut probe = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("card_footer_probe", salt))
            .max_rect(rect)
            .layout(layout)
            .sizing_pass()
            .invisible(),
    );
    probe.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
    buttons(&mut probe);
    probe.min_rect().size()
}

/// 答えたカードの題に残したい最小の幅（漢字とかなで 5 文字ほど）。
const ANSWERED_TITLE_MIN: f32 = 80.0;

/// 答えたあとのカード（畳んだ 1 行）の中身。
pub(super) struct Answered<'a> {
    /// 左の印（`answered_parts`）。
    pub mark: (Icon, Color32),
    /// 種類のアイコン（何のカードだったかは、文字ではなくこれで表す）。
    pub kind: Icon,
    /// カードの題（読み上げとツールチップに出す）。
    pub title: &'a str,
    /// 主に出す中身（選んだ答え・許可したコマンドやパス）。
    pub summary: &'a str,
    /// 主の後ろの補足（拒否した理由など。無ければ空）。
    pub note: &'a str,
    /// 右の「17:09 · あなた」。
    pub right: &'a str,
}

/// 答えたカードを 1 行（高さ 36・枠の線は無し）に畳んで出します。押すと開いて、元の中身（操作は無し）を `body` で出します。
pub(super) fn answered_card(
    ui: &mut Ui,
    id: egui::Id,
    answered: &Answered,
    body: impl FnOnce(&mut Ui),
) {
    let open_id = id.with("open");
    let open = ui.data(|data| data.get_temp::<bool>(open_id).unwrap_or(false));
    Frame::new()
        .fill(theme::BG_SURFACE)
        .corner_radius(tokens::radius(tokens::R_MD))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (rect, response) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), tokens::ROW_MD),
                Sense::click(),
            );
            let label = [answered.title, answered.summary, answered.note]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            // 種類の名前はどのカードも同じなので、答えやコマンドのほうを主にする。
            let main = match first_line(answered.summary) {
                "" => answered.title,
                summary => summary,
            };
            response.widget_info(|| WidgetInfo::selected(Role::Button, true, open, &label));
            let half = IconSize::Small.px() / 2.0;
            let right = ui.painter().layout_no_wrap(
                answered.right.to_owned(),
                TextRole::Caption.font(),
                theme::TEXT_SECONDARY,
            );
            let mark_left = rect.left() + tokens::SP_12 + IconSize::Medium.px() + tokens::SP_8;
            let title_left = mark_left + IconSize::Medium.px() + tokens::SP_8;
            let chevron = Pos2::new(rect.right() - tokens::SP_8 - half, rect.center().y);
            let right_end = chevron.x - half - tokens::SP_8;
            // 題が読めないほど狭い列では、右の「時刻 · 答えた人」を省いてツールチップに回す。
            let title_min = text_width(ui, main, TextRole::Body).min(ANSWERED_TITLE_MIN);
            let right_fits = right_end - right.size().x - tokens::SP_8 - title_left >= title_min;
            if ui.is_rect_visible(rect) {
                if response.hovered() {
                    ui.painter()
                        .rect_filled(rect, tokens::radius(tokens::R_MD), tokens::WHITE_A04);
                }
                let (icon, color) = answered.mark;
                let mut x = title_left;
                for (left, icon, color) in [
                    (rect.left() + tokens::SP_12, icon, color),
                    (mark_left, answered.kind, theme::TEXT_SECONDARY),
                ] {
                    icon.paint(
                        ui,
                        Pos2::new(left + IconSize::Medium.px() / 2.0, rect.center().y),
                        IconSize::Medium,
                        color,
                    );
                }
                // 右から: 開閉の山形 → 「17:09 · あなた」。
                fx::paint_disclosure(ui, chevron, open_id, open, theme::TEXT_SECONDARY);
                let right_left = if right_fits {
                    let left = right_end - right.size().x;
                    ui.painter().galley(
                        Pos2::new(left, rect.center().y - right.size().y / 2.0),
                        right,
                        theme::TEXT_SECONDARY,
                    );
                    left
                } else {
                    right_end + tokens::SP_8
                };
                let title = truncated(
                    ui,
                    main,
                    TextRole::Body.font(),
                    theme::TEXT_PRIMARY,
                    right_left - tokens::SP_8 - x,
                );
                let title_width = title.size().x;
                ui.painter().galley(
                    Pos2::new(x, rect.center().y - title.size().y / 2.0),
                    title,
                    theme::TEXT_PRIMARY,
                );
                x += title_width + tokens::SP_8;
                if !answered.note.is_empty() && x < right_left - tokens::SP_8 {
                    let summary = truncated(
                        ui,
                        first_line(answered.note),
                        TextRole::Label.font(),
                        theme::TEXT_SECONDARY,
                        right_left - tokens::SP_8 - x,
                    );
                    ui.painter().galley(
                        Pos2::new(x, rect.center().y - summary.size().y / 2.0),
                        summary,
                        theme::TEXT_SECONDARY,
                    );
                }
            }
            let response = if right_fits {
                response.tip(answered.title)
            } else {
                response.tip(format!("{}\n{}", answered.title, answered.right))
            };
            if response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                ui.data_mut(|data| data.insert_temp(open_id, !open));
                crate::jump_latest::toggled(ui, rect);
            }
            if open {
                let line = ui.cursor().top();
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    line,
                    Stroke::new(1.0, theme::BORDER_STRONG),
                );
                Frame::new()
                    .inner_margin(Margin::same(tokens::SP_12 as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
                        body(ui);
                    });
            }
        });
}

/// `mention_card` で押された物。
pub(super) enum MentionClick {
    /// 本文の中のメンション。
    Body(markdown::Click),
    /// 見出し（依頼した投稿のスレッドを開く）。
    Place,
}

/// メンションで届いた依頼（Card の情報）。`header` はどこで誰から届いたか。`opens` が真なら見出しを押せます。
pub(super) fn mention_card(
    ui: &mut Ui,
    l: &L10n,
    header: &str,
    body: &str,
    mention: Option<markdown::MentionOf>,
    opens: bool,
) -> Option<MentionClick> {
    let mut clicked = None;
    let top = ui.cursor().min;
    let width = ui.available_width();
    let mark = if opens {
        CardMark::Link
    } else {
        CardMark::Info
    };
    let head = CardHead {
        icon: Icon::At,
        title: header,
        from: None,
        wrap_title: false,
    };
    card(ui, l, mark, head, |ui| {
        clicked = markdown::plain_view(
            ui,
            RichText::new(body)
                .font(TextRole::Chat.font())
                .color(theme::TEXT_PRIMARY),
            mention,
        )
        .map(MentionClick::Body);
    });
    if opens {
        let rect = Rect::from_min_size(top, Vec2::new(width, tokens::ROW_LG));
        let tip = l.t("mention_open_thread");
        let response = ui
            .interact(
                rect,
                ui.next_auto_id().with("mention_place"),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .tip(&tip);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{header} {tip}")));
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, tokens::radius(tokens::R_MD), tokens::WHITE_A04);
        }
        fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_MD));
        if response.clicked() {
            clicked = Some(MentionClick::Place);
        }
    }
    clicked
}

// ==================== 届いたファイルのカード ====================

/// エージェントが `send_file` で渡したファイルのカード（tanacode の SentFilesCard）。見出し（`Paperclip` と
/// 「@名前 から届いたファイル」）・断ったときの「送れませんでした」（`ErrorCircle` `DANGER` と言葉）・添え書き・
/// ファイルごとの名前とフォルダの行。画像は絵（`images` で読む。読んでいる間は「画像を読み込み中…」、読めなければ
/// 「画像（読み込めません）」）を上に出し、絵か行を押すと、その絶対パスを返します（エディタで開く）。
pub(super) fn sent_files_card(
    ui: &mut Ui,
    l: &L10n,
    name: &str,
    sent: &crate::store::SentFiles,
    images: &SentImages,
) -> Option<std::path::PathBuf> {
    let title = l.t("sent_files_title").replace("{name}", name);
    let head = CardHead {
        icon: Icon::Paperclip,
        title: &title,
        from: None,
        wrap_title: false,
    };
    let mut opened = None;
    card(ui, l, CardMark::Info, head, |ui| {
        ui.spacing_mut().item_spacing.y = tokens::SP_8;
        if let Some(refusal) = sent.refusal {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                Icon::ErrorCircle.show(ui, IconSize::Medium, theme::DANGER);
                ui.label(
                    RichText::new(l.t(refusal.label_key()))
                        .font(TextRole::Body.font())
                        .color(theme::DANGER),
                );
            });
        }
        if let Some(caption) = &sent.caption {
            ui.add(Prose::new(
                RichText::new(caption)
                    .font(TextRole::Chat.font())
                    .color(theme::TEXT_PRIMARY),
            ));
        }
        let (top, mut waiting) = (ui.cursor().top(), false);
        for path in &sent.paths {
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            let folder = path
                .parent()
                .map(|parent| parent.to_string_lossy().into_owned())
                .unwrap_or_default();
            let tip = l
                .t("sent_files_open_tip")
                .replace("{path}", &path.to_string_lossy());
            let is_image = crate::image_view::is_image(path);
            // 断ったカードは絵を出さず、名前の行だけ（tanacode と同じ）。
            if is_image && sent.refusal.is_none() {
                let mut images = images.borrow_mut();
                // 高さを測るだけの行では、まだ読んでいない画像を読み始めない。
                let image = if ui.is_visible() {
                    Some(images.entry(path.clone()).or_insert_with(|| {
                        crate::image_view::ImageFile::open_limited(tokens::SENT_IMAGE_DECODE_SIDE)
                    }))
                } else {
                    images.get_mut(path)
                };
                let note = |ui: &mut Ui, key: &str| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                        Icon::Image.show(ui, IconSize::Medium, theme::TEXT_SECONDARY);
                        ui.label(
                            RichText::new(l.t(key))
                                .font(TextRole::Label.font())
                                .color(theme::TEXT_SECONDARY),
                        );
                    });
                };
                let now = ui.input(|input| input.time);
                let shown = image.map_or(crate::image_view::Thumbnail::Loading(None), |image| {
                    image.thumbnail(ui.ctx(), path, now)
                });
                waiting |= matches!(shown, crate::image_view::Thumbnail::Loading(None));
                match shown {
                    crate::image_view::Thumbnail::Ready(texture) => {
                        let size = fit_size(texture.resolution_vec2());
                        let response = ui
                            .add(egui::Image::new((texture.id(), size)).sense(Sense::click()))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .tip(&tip);
                        response.widget_info(|| {
                            WidgetInfo::labeled(egui::accesskit::Role::Button, true, &file_name)
                        });
                        if response.clicked() {
                            opened = Some(path.clone());
                        }
                    }
                    // 読み終わったときに高さが跳ねないよう、絵の場所を先に取っておく（縦横がまだ分からなければ仮の大きさ）。
                    crate::image_view::Thumbnail::Loading(source) => {
                        let size = source.map_or(Vec2::splat(IMAGE_ROW_HEIGHT), |source| {
                            fit_size(decoded_size(source))
                        });
                        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                        if ui.is_rect_visible(rect) {
                            ui.painter().rect_filled(
                                rect,
                                tokens::radius(tokens::R_SM),
                                theme::BG_INPUT,
                            );
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                l.t("sent_files_image_loading"),
                                TextRole::Label.font(),
                                theme::TEXT_SECONDARY,
                            );
                        }
                    }
                    crate::image_view::Thumbnail::Failed => note(ui, "sent_files_image_missing"),
                }
            }
            // 行のアイコン: フォルダを指して断った行はフォルダ、画像は画像、ほかはファイル。フォルダかを見るのは、
            // フォルダで断ったカードの行だけ（ディスクを見るのを減らす）。
            let lead = if sent.refusal == Some(crate::store::SendRefusal::Folder) && path.is_dir() {
                Icon::Folder
            } else if is_image {
                Icon::Image
            } else {
                Icon::File
            };
            let row = crate::list::ListRow::new(crate::list::RowKind::Double, &file_name)
                .lead(crate::list::Lead::Icon(lead))
                .sub(crate::list::Sub::Text(&folder))
                .on(crate::list::RowOn::Surface)
                .flush()
                .key(ui.scope_id().with(("sent_file", path)))
                .show(ui);
            let response = row.response.tip(&tip);
            if response.clicked() {
                opened = Some(path.clone());
            }
        }
        keep_reading_place(ui, ui.scope_id().with("sent_files_height"), top, waiting);
    });
    opened
}

/// 縦横の分からなかった画像の場所（頭は `top`、終わりは今のカーソル）の高さが、分かって変わったとき、見えている所より上なら、
/// 変わった分だけスクロールして、読んでいる所を動かしません。`waiting` は、まだ分からない画像があるかです。
fn keep_reading_place(ui: &Ui, id: egui::Id, top: f32, waiting: bool) {
    let height = ui.cursor().top() - top;
    let before: Option<(f32, bool)> = ui.data(|data| data.get_temp(id));
    ui.data_mut(|data| data.insert_temp(id, (height, waiting)));
    // 待っていなかった場所の高さは、画像でなく列の幅などで変わる（一覧の側が合わせる）。
    if let Some((before, true)) = before
        && before != height
        && ui.is_visible()
        && top < ui.clip_rect().top()
    {
        crate::jump_latest::grew_above(ui, height - before);
    }
}

/// 届いた画像の絵（絶対パスごと）。読み込みは画像の正本 `image_view::ImageFile`（大きさの上限・裏のスレッドでの
/// デコード・縮小・落ちても止まらない・ディスクで変わったら読み直す）に任せます。
pub(crate) type SentImages =
    std::cell::RefCell<HashMap<std::path::PathBuf, crate::image_view::ImageFile>>;

/// 元の縦横の絵を、デコードで縮める大きさ（一辺 `SENT_IMAGE_DECODE_SIDE` まで。比は保ち、拡大はしない）にします。
/// 読み終わる前に、読み終わったときと同じ大きさの場所を取るのに使います。
fn decoded_size((width, height): (u32, u32)) -> Vec2 {
    let size = Vec2::new(width.max(1) as f32, height.max(1) as f32);
    let side = tokens::SENT_IMAGE_DECODE_SIDE as f32;
    size * (side / size.x.max(size.y)).min(1.0)
}

/// 絵を `SENT_IMAGE_MAX_W`×`SENT_IMAGE_MAX_H` に収まる大きさにします（縦横の比は保ち、拡大はしない）。
fn fit_size(size: Vec2) -> Vec2 {
    let scale = (tokens::SENT_IMAGE_MAX_W / size.x)
        .min(tokens::SENT_IMAGE_MAX_H / size.y)
        .min(1.0);
    size * scale
}

// ==================== AwaitCard ====================

/// 許可の確認の題のアイコン（種類ごと）。
fn permission_icon(detail: &PermissionDetail) -> Icon {
    match detail {
        PermissionDetail::Command { .. } | PermissionDetail::LanguageServer { .. } => {
            Icon::Terminal
        }
        PermissionDetail::Write { .. } | PermissionDetail::Edit { .. } => Icon::Edit,
        // 外の機微な場所・ネットワークの場所を見る（読む・探す）。
        PermissionDetail::ReadOutside { .. } => Icon::Eye,
        PermissionDetail::Delegate { .. } => Icon::Users,
        PermissionDetail::Workflow { .. } => Icon::Flow,
        PermissionDetail::McpServer { .. }
        | PermissionDetail::McpTool { .. }
        | PermissionDetail::McpResource { .. }
        | PermissionDetail::McpSetup { .. } => Icon::Mcp,
        PermissionDetail::Terminal { .. } => Icon::Terminal,
        PermissionDetail::PostComment { .. } => Icon::Chat,
        PermissionDetail::Browser { .. }
        | PermissionDetail::BrowserScript { .. }
        | PermissionDetail::BrowserUpload { .. }
        | PermissionDetail::BrowserLeave { .. }
        | PermissionDetail::WebFetch { .. } => Icon::Globe,
        // スキルが確認なしに通すツールを足す（鍵を開ける）。
        PermissionDetail::Skill { .. } => Icon::Unlock,
        PermissionDetail::Setting { .. } => Icon::Settings,
    }
}

/// 何の許可か（答えたあとの 1 行に出す、確認の中身の短い名前）。
fn permission_subject(detail: &PermissionDetail) -> &str {
    match detail {
        PermissionDetail::Command { command, .. } => command,
        PermissionDetail::Write { path, .. }
        | PermissionDetail::Edit { path, .. }
        | PermissionDetail::ReadOutside { path, .. } => path,
        PermissionDetail::Delegate { task, .. } => task,
        PermissionDetail::Workflow { name, .. }
        | PermissionDetail::McpServer { name, .. }
        | PermissionDetail::Skill { name, .. }
        | PermissionDetail::LanguageServer { name, .. } => name,
        PermissionDetail::McpTool { tool, .. } => tool,
        PermissionDetail::McpResource { uri, .. } => uri,
        PermissionDetail::Terminal { typed, .. } => typed,
        PermissionDetail::PostComment { target, .. } => target,
        PermissionDetail::Browser { url, .. }
        | PermissionDetail::BrowserLeave { url }
        | PermissionDetail::BrowserScript { url, .. }
        | PermissionDetail::BrowserUpload { url, .. }
        | PermissionDetail::WebFetch { url, .. } => url,
        PermissionDetail::Setting { change, .. } => change,
        // 追加するサーバーの名前は変更の中にあるので、題のほうを出す。
        PermissionDetail::McpSetup { .. } => "",
    }
}

/// ツールのまとまりの数（「6 件の操作」）。
fn operations_text(l: &L10n, count: usize) -> String {
    if count == 1 {
        l.t("operations_one")
    } else {
        l.tn("operations", count)
    }
}

/// 質問のカードで押されたもの。
pub(super) enum QuestionReply {
    Send(Vec<question::Answer>),
    /// 答えずに取り下げる。
    Cancel,
}

/// エージェントからの質問のカード: 質問ごとに札＋問い・選択肢の行（Choice）・自由に書く欄。
/// 下に 取り下げる（控えめ、`cancelable` のとき）· 答えを送る（主。選ぶまで無効）。
pub(super) fn question_form(
    ui: &mut Ui,
    l: &L10n,
    agent: &str,
    questions: &[question::Question],
    drafts: &mut [question::Draft],
    cancelable: bool,
    note: Option<&str>,
) -> Option<QuestionReply> {
    let direct = questions.len() == 1 && !questions[0].multi_select;
    let mut send = false;
    let mut cancel = false;
    let title = l.t("question_title");
    let head = CardHead {
        icon: Icon::Question,
        title: &title,
        from: Some(agent),
        wrap_title: false,
    };
    card(ui, l, CardMark::Await, head, |ui| {
        // チャンネルマスターに聞いたが人に回ったときは、そのわけを 1 行添える（確認のカードと同じ言葉）。
        if let Some(note) = note {
            ui.add(wrapped(TextRole::Caption, note, theme::TEXT_SECONDARY));
        }
        // 中にスクロールの枠を置かず、選択肢の数だけ縦に伸ばす。投稿の一覧の中では、枠の高さが
        // 「今見えている残り」までに縮み、選択肢が隠れてしまうため。長ければ投稿の一覧ごとスクロールする。
        for (index, (question, draft)) in questions.iter().zip(drafts.iter_mut()).enumerate() {
            if index > 0 {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().hline(
                    rect.x_range(),
                    rect.center().y,
                    Stroke::new(1.0, theme::BORDER_STRONG),
                );
            }
            if question_view(ui, l, index, question, draft) && direct {
                send = true;
            }
        }
        let ready = drafts.iter().all(question::Draft::answered);
        card_footer(ui, None, |ui| {
            if ui
                .add_enabled_ui(ready, |ui| {
                    text_button(ui, Icon::Send, &l.t("question_send"), ButtonTone::Primary)
                })
                .inner
                .clicked()
            {
                send = true;
            }
            if cancelable
                && text_button(ui, Icon::Close, &l.t("question_cancel"), ButtonTone::Quiet)
                    .clicked()
            {
                cancel = true;
            }
        });
    });
    if cancel {
        return Some(QuestionReply::Cancel);
    }
    send.then(|| {
        QuestionReply::Send(
            questions
                .iter()
                .zip(drafts.iter())
                .map(|(question, draft)| draft.answer(question))
                .collect(),
        )
    })
}

/// 質問 1 つ。見出しの札・質問文・選択肢（選ぶと説明の下にプレビュー）・自由に書く欄。
/// 単一選択で選択肢を押したら `true`。
fn question_view(
    ui: &mut Ui,
    l: &L10n,
    index: usize,
    question: &question::Question,
    draft: &mut question::Draft,
) -> bool {
    let mut chosen = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_8;
        if !question.header.is_empty() {
            tag(ui, &question.header);
        }
        ui.add(Prose::new(
            RichText::new(&question.question)
                .font(TextRole::Body.font())
                .color(theme::TEXT_HEADING),
        ));
    });
    if question.multi_select {
        ui.add(wrapped(
            TextRole::Label,
            l.t("question_multi"),
            theme::TEXT_SECONDARY,
        ));
    }
    let kind = if question.multi_select {
        ChoiceKind::Check
    } else {
        ChoiceKind::Radio
    };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = tokens::SP_8;
        for option in &question.options {
            let picked = draft.picked.contains(&option.label);
            let response = widgets::choice_row(
                ui,
                ("question_option", index, &option.label),
                kind,
                picked,
                &option.label,
                &option.description,
                |ui| {
                    if picked && let Some(preview) = &option.preview {
                        ui.add_space(tokens::SP_8);
                        code_block(ui, preview, theme::TEXT_PRIMARY);
                    }
                },
            );
            if response.clicked() {
                draft.pick(question, &option.label);
                chosen = !question.multi_select;
            }
        }
    });
    TextField::multi(&mut draft.text, 1)
        .id_salt(("question_text", index))
        .hint(l.t("question_other_field"))
        .show(ui);
    // 単一選択で書いてから選んだときは、書いた文を補足として一緒に送る。
    chosen
}

/// 質問の短い見出し（「年齢」など）の札（タグ）: 地 `BG_PANEL`・`R_XS`・内側 左右 4・12 `TEXT_SECONDARY`。
pub(super) fn tag(ui: &mut Ui, value: &str) {
    Frame::new()
        .fill(theme::BG_PANEL)
        .corner_radius(tokens::radius(tokens::R_XS))
        .inner_margin(Margin::symmetric(tokens::SP_4 as i8, tokens::SP_2 as i8))
        .show(ui, |ui| {
            ui.add(text(TextRole::Caption, value, theme::TEXT_SECONDARY));
        });
}

/// 許可の確認のカード。中身を見ずに許すことにならないよう、コマンドや変更をそのまま出します。
/// 下に 理由の欄 · 拒否（控えめ）· このセッションで許可（ふつう）· 許可する（主）。押されたら答えを返します。
/// 「このセッションで許可」がカードに出している中身より広く効くときは、ボタンの上に範囲を書きます。
pub(super) fn permission_form(
    ui: &mut Ui,
    l: &L10n,
    agent: &str,
    description: Option<&str>,
    detail: &PermissionDetail,
    deny_reason: &mut String,
) -> Option<PermissionAnswer> {
    let title = l.t(permission_title_key(detail));
    // ボタンは短くし、何を確認しなくなるかはツールチップに全文で出す。
    let remember_tip = permission_remember_key(detail).map(|key| l.t(key));
    let remember_label = l.t("allow_for_session");
    let mut answer = None;
    let head = CardHead {
        icon: permission_icon(detail),
        title: &title,
        from: Some(agent),
        wrap_title: false,
    };
    card(ui, l, CardMark::Await, head, |ui| {
        if let Some(description) = description {
            ui.add(Prose::new(
                RichText::new(description)
                    .font(TextRole::Body.font())
                    .color(theme::TEXT_PRIMARY),
            ));
        }
        // 差分は最大 320（超えたらスクロール）。
        capped_scroll("permission_detail", DIFF_MAX_HEIGHT).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = tokens::SP_8;
            permission_detail(ui, l, detail);
        });
        if remember_tip.is_some()
            && let Some(key) = remember_scope_key(detail)
        {
            ui.add(wrapped(TextRole::Label, l.t(key), theme::TEXT_SECONDARY));
        }
        let mut entered = false;
        let mut field = |ui: &mut Ui, width: f32| {
            let reason = TextField::single(deny_reason)
                .hint(l.t("deny_reason_field"))
                .width(width)
                .show(ui);
            entered = reason.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        };
        let mut deny = false;
        card_footer(ui, Some(&mut field), |ui| {
            if text_button(ui, Icon::Check, &l.t("allow"), ButtonTone::Primary).clicked() {
                answer = Some(PermissionAnswer::Allow);
            }
            if let Some(tip) = &remember_tip
                && text_button(ui, Icon::Unlock, &remember_label, ButtonTone::Normal)
                    .tip(tip)
                    .clicked()
            {
                answer = Some(PermissionAnswer::AllowForSession);
            }
            deny = text_button(ui, Icon::Close, &l.t("deny"), ButtonTone::Quiet).clicked();
        });
        if deny || (entered && !deny_reason.trim().is_empty()) {
            let reason = deny_reason.trim();
            answer = Some(PermissionAnswer::Deny(
                (!reason.is_empty()).then(|| reason.to_owned()),
            ));
        }
    });
    answer
}

/// 「このセッションで許可」が、カードに出している中身より広く効くときの説明の文言のキー（同じ引数・URL でなくても
/// 確認しなくなる物）。コマンドとスキルは、カードに出している物だけに効くので書きません。
fn remember_scope_key(detail: &PermissionDetail) -> Option<&'static str> {
    match detail {
        PermissionDetail::McpTool { .. } => Some("permission_mcp_tool_scope"),
        PermissionDetail::McpResource { .. } => Some("permission_mcp_resource_scope"),
        PermissionDetail::WebFetch { .. } => Some("permission_web_fetch_scope"),
        _ => None,
    }
}

/// MCP サーバーが聞く入力の欄（elicitation）の高さの上限（超えたらスクロール）。
const FORM_MAX_HEIGHT: f32 = 380.0;
/// 差分の高さの上限。
const DIFF_MAX_HEIGHT: f32 = 320.0;
/// ツールの出力の高さの上限。
const OUTPUT_MAX_HEIGHT: f32 = 260.0;

/// 会話や投稿の並びの中に置く、中を送る欄。中身が短ければ全部を見せ、`limit` を超えたら欄の中で送ります。
/// 外の並びもスクロールなので、下の方では使える高さが残っておらず、`max_height` だけだと egui の既定の下限（64）まで
/// 縮みます。下限も `limit` にして、置く場所と窓の高さによらず、上限までは中身の高さを取らせます。
pub(super) fn capped_scroll(id: impl egui::AsIdSalt, limit: f32) -> egui::ScrollArea {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(limit)
        .min_scrolled_height(limit)
}

/// 許可の確認の中身（種類ごと）。
pub(super) fn permission_detail(ui: &mut Ui, l: &L10n, detail: &PermissionDetail) {
    let heading = |ui: &mut Ui, value: &str| {
        ui.add(Prose::new(
            RichText::new(value)
                .font(TextRole::BodyStrong.font())
                .color(theme::TEXT_HEADING),
        ));
    };
    let path = |ui: &mut Ui, value: &str| {
        ui.add(Prose::new(
            RichText::new(value)
                .font(TextRole::Mono.font())
                .color(theme::TEXT_HEADING),
        ));
    };
    let note = |ui: &mut Ui, value: String| {
        ui.add(Prose::new(
            RichText::new(value)
                .font(TextRole::Label.font())
                .color(theme::TEXT_SECONDARY),
        ));
    };
    // 見落とすと困る注意（注意の色で出す）。
    let caution = |ui: &mut Ui, value: String| {
        ui.add(Prose::new(
            RichText::new(value)
                .font(TextRole::Label.font())
                .color(theme::WARN),
        ));
    };
    // 人が見て決める値を、保存で伏せてある（許してももう一度聞く）。
    if detail.needs_another_look() {
        let text = l.t("mcp_values_ask_again");
        caution(ui, text.replace("{hidden}", crate::masking::HIDDEN));
    }
    match detail {
        PermissionDetail::Command {
            command,
            timeout_secs,
            background,
        } => {
            code_block(ui, command, theme::TEXT_HEADING);
            note(
                ui,
                if *background {
                    l.t("run_in_background")
                } else {
                    l.tn("timeout", *timeout_secs as usize)
                },
            );
        }
        PermissionDetail::Write {
            path: file,
            content,
            ..
        } => {
            path(ui, file);
            // 頼みを見分ける値（文字列を組まずに中身をハッシュする）。「ほか n 行」の開いた状態を頼みごとに分ける。
            let request = hash_of((file, content));
            diff_lines(ui, l, content, '+', request);
        }
        PermissionDetail::Edit {
            path: file,
            old,
            new,
            occurrences,
        } => {
            ui.horizontal_wrapped(|ui| {
                path(ui, file);
                if *occurrences > 1 {
                    ui.add(text(
                        TextRole::Caption,
                        l.tn("occurrences", *occurrences),
                        theme::WARN,
                    ));
                }
            });
            // 置き換える前と後の、変わった行だけを前後 3 行と一緒に出す。
            let patch = crate::diff::unified(old, new);
            if patch.lines.is_empty() {
                let request = hash_of((file, old, new));
                diff_lines(ui, l, old, '-', request);
                diff_lines(ui, l, new, '+', request);
            } else {
                patch_view(ui, l, &patch);
            }
        }
        PermissionDetail::ReadOutside { path: file, .. } => {
            path(ui, file);
            note(ui, l.t("permission_read_outside_note"));
        }
        PermissionDetail::Delegate {
            provider,
            model,
            task,
        } => {
            heading(ui, &runtime::agent_label(*provider, model));
            ui.add(Prose::new(
                RichText::new(task)
                    .font(TextRole::Body.font())
                    .color(theme::TEXT_PRIMARY),
            ));
        }
        PermissionDetail::Workflow { name, script } => {
            heading(ui, name);
            note(ui, l.t("workflow_note"));
            code_block(ui, script, theme::TEXT_HEADING);
        }
        PermissionDetail::McpServer {
            name,
            command,
            remote,
            secrets,
            header_variables,
            headers_helper,
            plain_headers,
            written: _,
            judged: _,
            fingerprint: _,
        } => {
            heading(ui, name);
            code_block(ui, command, theme::TEXT_HEADING);
            // AI が直したあとの出し直しでは、そのまま書いたヘッダーの名前と値を見せる（値を見て決められるように）。
            if !plain_headers.is_empty() {
                note(ui, l.t("mcp_server_sends_plain_headers"));
                let lines: Vec<String> = plain_headers
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect();
                code_block(ui, &lines.join("\n"), theme::TEXT_PRIMARY);
            }
            if *headers_helper {
                note(ui, l.t("mcp_server_runs_headers_helper"));
            }
            if !secrets.is_empty() {
                note(
                    ui,
                    l.t("mcp_server_sends_keys")
                        .replace("{names}", &secrets.join(", ")),
                );
            }
            if !header_variables.is_empty() {
                note(
                    ui,
                    l.t("mcp_server_sends_variables")
                        .replace("{names}", &header_variables.join(", ")),
                );
            }
            note(
                ui,
                l.t(if *remote {
                    "mcp_remote_note"
                } else {
                    "mcp_server_note"
                }),
            );
        }
        PermissionDetail::LanguageServer {
            plugin,
            name,
            command,
            args,
            env,
            sent,
            fingerprint: _,
        } => {
            // 動かすコマンドと、足す環境変数はそのまま見せる（中身を見ずに許さないため）。
            heading(ui, name);
            code_block(
                ui,
                &crate::permission::command_line(command, args),
                theme::TEXT_HEADING,
            );
            if !env.is_empty() {
                note(ui, l.t("language_server_env"));
                code_block(ui, &crate::permission::env_lines(env), theme::TEXT_PRIMARY);
            }
            // `settings` などには、サーバーが動かすコマンドも書けるので、そのまま見せる。
            if !sent.is_empty() {
                note(ui, l.t("language_server_sent"));
                code_block(
                    ui,
                    &crate::permission::sent_lines(sent),
                    theme::TEXT_PRIMARY,
                );
            }
            note(ui, l.t("language_server_note").replace("{plugin}", plugin));
        }
        PermissionDetail::McpSetup { change } => {
            // 名前、置き場、つなぐ先、要るキー、出どころ。書く設定はそのまま見せる（中身を見ずに許さないため）。
            heading(ui, &change.server);
            if !detail.needs_another_look() && change.fingerprint.is_some() {
                let text = l.t("mcp_values_hidden");
                note(ui, text.replace("{hidden}", crate::masking::HIDDEN));
            }
            let mut facts = vec![format!(
                "{}: {}",
                l.t("mcp_setup_place"),
                l.t(change.place.label_key())
            )];
            if !change.target.is_empty() {
                facts.push(format!("{}: {}", l.t("mcp_setup_target"), change.target));
            }
            if !change.secrets.is_empty() {
                facts.push(format!(
                    "{}: {}",
                    l.t("mcp_setup_keys"),
                    change.secrets.join(", ")
                ));
            }
            // 参照でない値は、そのまま出す（キーを生で書いていないかを、人が見てから許す）。
            for (field, name, value) in change.plain_values() {
                facts.push(format!(
                    "{}: {field} {name}={value}",
                    l.t("mcp_setup_plain")
                ));
            }
            let mut origin = l.t(change.origin.label_key());
            if let Some(url) = &change.origin_url {
                origin.push_str(&format!(" {url}"));
            }
            facts.push(format!("{}: {origin}", l.t("mcp_setup_origin")));
            if change.forget_credentials {
                facts.push(l.t("mcp_setup_forget"));
            }
            // 注意は、長い設定の JSON の下で隠れないよう、中身の前に出す。
            note(
                ui,
                l.t(match (change.action, change.origin) {
                    (crate::mcp_tools::McpAction::Remove, _) => "mcp_setup_note_remove",
                    (_, crate::mcp_tools::ServerOrigin::Catalog) => "mcp_setup_note",
                    _ => "mcp_setup_note_unknown",
                }),
            );
            // そのまま書く値があれば、キーが入っていたら断るよう一言添える（AI が引数にキーを書いても、人が見て断れる）。
            if !change.plain_values().is_empty() {
                note(ui, l.t("mcp_setup_plain_note"));
            }
            // 直したあとも残って送るキーと値があれば、その名前と新しいつなぐ先のホストを、目立つ注意で出す。
            let sent = change.sent_names();
            if change.action == crate::mcp_tools::McpAction::Update && !sent.is_empty() {
                caution(
                    ui,
                    l.t("mcp_setup_keeps_keys")
                        .replace("{names}", &sent.join(", "))
                        .replace("{host}", &change.host().unwrap_or_default()),
                );
            }
            // 人が書いた headersHelper が残るなら、そのコマンドの出力（トークンなど）を送る先を、目立つ注意で出す。
            if let Some(helper) = change.headers_helper() {
                caution(
                    ui,
                    l.t("mcp_setup_keeps_headers_helper")
                        .replace("{command}", &helper)
                        .replace("{host}", &change.host().unwrap_or_default()),
                );
            }
            code_block(ui, &facts.join("\n"), theme::TEXT_PRIMARY);
            if !change.entry.is_empty() {
                code_block(ui, &change.entry, theme::TEXT_HEADING);
            }
        }
        PermissionDetail::Setting { change, .. } => {
            // 1 行目は何をするか、あとは「項目: 前 → 後」。
            let mut lines = change.lines();
            if let Some(headline) = lines.next() {
                heading(ui, headline);
            }
            let rest = lines.collect::<Vec<_>>().join("\n");
            if !rest.trim().is_empty() {
                code_block(ui, rest.trim(), theme::TEXT_PRIMARY);
            }
        }
        PermissionDetail::PostComment { target, body } => {
            heading(ui, target);
            code_block(ui, &tools::truncate_chars(body, 8_000), theme::TEXT_PRIMARY);
        }
        PermissionDetail::BrowserScript { url, expression } => {
            heading(ui, url);
            code_block(
                ui,
                &tools::truncate_chars(expression, 8_000),
                theme::TEXT_PRIMARY,
            );
        }
        PermissionDetail::BrowserUpload { url, paths } => {
            heading(ui, url);
            code_block(ui, &paths.join("\n"), theme::TEXT_PRIMARY);
        }
        PermissionDetail::BrowserLeave { url } => heading(ui, url),
        PermissionDetail::Browser { origin, url } => {
            heading(ui, origin);
            code_block(ui, url, theme::TEXT_PRIMARY);
        }
        PermissionDetail::WebFetch { host, url } => {
            heading(ui, host);
            code_block(ui, url, theme::TEXT_PRIMARY);
        }
        PermissionDetail::Skill {
            name,
            allowed_tools,
            disallowed_tools,
            hooks,
        } => {
            heading(ui, &format!("/{name}"));
            let text = crate::permission::skill_text(name, allowed_tools, disallowed_tools, *hooks);
            // 1 行目（名前）は見出しに出したので、項目だけを並べる。
            let items = text.split_once('\n').map_or("", |(_, items)| items);
            code_block(ui, items, theme::TEXT_PRIMARY);
            note(ui, l.t("permission_skill_note"));
        }
        PermissionDetail::Terminal { terminal, typed } => {
            let place = if terminal.is_empty() {
                l.t("terminal_new_tab")
            } else {
                terminal.clone()
            };
            heading(ui, &place);
            code_block(ui, typed, theme::TEXT_HEADING);
        }
        PermissionDetail::McpTool {
            server,
            tool,
            arguments,
        } => {
            path(ui, &format!("{server} · {tool}"));
            code_block(
                ui,
                &tools::truncate_chars(arguments, 4_000),
                theme::TEXT_PRIMARY,
            );
        }
        PermissionDetail::McpResource { server, uri } => {
            heading(ui, server);
            path(ui, uri);
        }
    }
}

/// 「キーを入れてください」のカードで押されたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SecretAction {
    /// 入れたキーをキーチェーンに置く。
    Save,
    /// カードを閉じる（設定の画面からも入れられる）。
    Later,
}

/// MCP サーバーの設定の `${secret:…}` のキーを入れてもらうカード（確認待ちのカードと同じ形）。
/// 入力欄は伏せ字。下の操作は右に寄せて あとで（控えめ）・キーチェーンに置く（主。すべて入れるまで押せない）。
pub(super) fn mcp_secret_card(
    ui: &mut Ui,
    l: &L10n,
    secret: &mut super::SecretCard,
) -> Option<SecretAction> {
    let title = l.t("mcp_secret_card_title");
    let server = secret.server.clone();
    let head = CardHead {
        icon: Icon::Key,
        title: &title,
        from: Some(&server),
        wrap_title: false,
    };
    let mut action = None;
    card(ui, l, CardMark::Await, head, |ui| {
        ui.add(wrapped(
            TextRole::Body,
            l.t("mcp_secret_card_body"),
            theme::TEXT_PRIMARY,
        ));
        let super::SecretCard {
            names,
            inputs,
            error,
            ..
        } = secret;
        for (name, input) in names.iter().zip(inputs.iter_mut()) {
            ui.horizontal(|ui| {
                ui.add(text(TextRole::Mono, name.clone(), theme::TEXT_SECONDARY));
                ui.add(
                    egui::TextEdit::singleline(input)
                        .password(true)
                        .hint_text(l.t("mcp_secret_card_hint"))
                        .id_salt(("mcp_secret", &server, name))
                        .desired_width(240.0),
                );
            });
        }
        if let Some(error) = error {
            ui.add(wrapped(TextRole::Caption, error.clone(), theme::DANGER));
        }
        let filled = inputs.iter().all(|input| !input.trim().is_empty());
        let mut pressed = None;
        // 確認のカードの「断る」「許可する」と同じく、右から 主（キーチェーンに置く）・控えめ（あとで）を 1 行に並べる。
        card_footer(ui, None, |ui| {
            let save = ui.add_enabled_ui(filled, |ui| {
                text_button(
                    ui,
                    Icon::Key,
                    &l.t("mcp_secret_card_save"),
                    ButtonTone::Primary,
                )
            });
            if save.inner.clicked() {
                pressed = Some(SecretAction::Save);
            }
            if text_button(ui, Icon::Close, &l.t("mcp_login_later"), ButtonTone::Quiet).clicked() {
                pressed = Some(SecretAction::Later);
            }
        });
        if pressed.is_some() {
            action = pressed;
        }
    });
    ui.add_space(tokens::SP_8);
    action
}

/// ログインのカードに出すスコープの長さの上限（字）。
const MAX_LOGIN_SCOPE_CHARS: usize = 120;

/// 「ログインしてください」のカードで押されたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LoginAction {
    /// ブラウザでログインする。
    SignIn,
    /// ログインをやめる（受け口を閉じる）。
    Cancel,
    /// カードを閉じる（ログインは設定の画面からもできる）。
    Later,
}

/// MCP サーバーの OAuth の「ログインしてください」のカード（確認待ちのカードと同じ形）。
/// 下の操作は右に寄せて あとで（控えめ）・ブラウザでログイン（主）。ログインの途中は、やめる だけ。
pub(super) fn mcp_login_card(
    ui: &mut Ui,
    l: &L10n,
    server: &str,
    view: &crate::mcp::LoginView,
) -> Option<LoginAction> {
    let title = l.t("mcp_login_card_title");
    let from = format!("{server} · {}", view.origin);
    let head = CardHead {
        icon: Icon::Key,
        title: &title,
        from: Some(&from),
        wrap_title: false,
    };
    let mut action = None;
    card(ui, l, CardMark::Await, head, |ui| {
        let scope = view
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|scope| !scope.is_empty());
        let body = match (view.reason, scope) {
            (crate::mcp::LoginReason::Required, _) => l.t("mcp_login_card_body"),
            // スコープはサーバーが決める文字なので、長ければ切って出す（ブラウザの同意の画面で全部を見られる）。
            (crate::mcp::LoginReason::MoreScope, Some(scope)) => {
                l.t("mcp_login_card_scope").replace(
                    "{scope}",
                    &crate::tools::truncate_chars(scope, MAX_LOGIN_SCOPE_CHARS),
                )
            }
            (crate::mcp::LoginReason::MoreScope, None) => l.t("mcp_login_card_scope_none"),
        };
        ui.add(wrapped(TextRole::Body, body, theme::TEXT_PRIMARY));
        if view.signing_in {
            ui.add(wrapped(
                TextRole::Caption,
                l.t("mcp_signing_in"),
                theme::TEXT_SECONDARY,
            ));
        }
        if let Some(error) = &view.error {
            ui.add(wrapped(
                TextRole::Caption,
                localized_text(l, error),
                theme::DANGER,
            ));
        }
        // 右から 主・控えめ を 1 行に並べる（控えめのボタンを左の欄に置くと、狭い列でそれだけが上の行に残る）。
        card_footer(ui, None, |ui| {
            if view.signing_in {
                if text_button(ui, Icon::Stop, &l.t("mcp_login_cancel"), ButtonTone::Normal)
                    .clicked()
                {
                    action = Some(LoginAction::Cancel);
                }
                return;
            }
            if text_button(ui, Icon::Key, &l.t("mcp_login"), ButtonTone::Primary).clicked() {
                action = Some(LoginAction::SignIn);
            }
            if text_button(ui, Icon::Close, &l.t("mcp_login_later"), ButtonTone::Quiet).clicked() {
                action = Some(LoginAction::Later);
            }
        });
    });
    ui.add_space(tokens::SP_8);
    action
}

/// マーケットプレイスが決めたコマンドを動かして入れるかの確認のカード（どのエージェント・どのフォルダで頼んだ物か
/// を書く）。答えたら `Some(動かすか)`。下の操作は右に寄せて やめる（控えめ）・動かして入れる（主）。`enabled` が偽
/// （そのエージェントでほかの仕事が動いている）の間は押せない。
pub(super) fn plugin_command_card(
    ui: &mut Ui,
    l: &L10n,
    agent: &str,
    pending: &super::plugin_panel::PendingCommand,
    enabled: bool,
) -> Option<bool> {
    let title = l.t("plugin_command_title");
    let from = format!("@{agent} · {}", pending.action.plugin);
    let head = CardHead {
        icon: Icon::Puzzle,
        title: &title,
        from: Some(&from),
        wrap_title: false,
    };
    let mut answer = None;
    let id = (
        "plugin_command",
        &pending.target.agent,
        &pending.action.plugin,
        &pending.shown.sha256,
    );
    ui.push_id(id, |ui| {
        ui.add_enabled_ui(enabled, |ui| {
            card(ui, l, CardMark::Await, head, |ui| {
                let body = l
                    .t("plugin_command_confirm")
                    .replace("{plugin}", &pending.action.plugin);
                ui.add(wrapped(TextRole::Body, body, theme::TEXT_PRIMARY));
                // CLI が動くのは作業フォルダ（追加フォルダは並べない）。
                let place = l
                    .t("plugin_command_place")
                    .replace("{agent}", &format!("@{agent}"))
                    .replace("{folder}", &pending.target.workspace.display().to_string());
                ui.add(wrapped(TextRole::Caption, place, theme::TEXT_SECONDARY));
                for (key, value) in &pending.shown.details {
                    // 知っている欄は文言の見出しにし、知らない欄は名前のまま出す。
                    let heading = match key.as_str() {
                        "command" => l.t("plugin_command_field_command"),
                        "plugin" => l.t("plugin_command_field_plugin"),
                        _ => key.clone(),
                    };
                    ui.add(Prose::new(
                        RichText::new(format!("{heading}: {value}"))
                            .monospace()
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    ));
                }
                card_footer(ui, None, |ui| {
                    if text_button(
                        ui,
                        Icon::Play,
                        &l.t("plugin_command_run"),
                        ButtonTone::Primary,
                    )
                    .clicked()
                    {
                        answer = Some(true);
                    }
                    if text_button(
                        ui,
                        Icon::Close,
                        &l.t("plugin_command_cancel"),
                        ButtonTone::Quiet,
                    )
                    .clicked()
                    {
                        answer = Some(false);
                    }
                });
            });
        });
    });
    ui.add_space(tokens::SP_8);
    answer
}

/// 言語サーバーのおすすめのカードで押されたもの（Claude Code の「LSP plugin recommendation」の 4 つの選び肢）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecommendAction {
    /// 個人（user）に入れる。
    Install,
    /// 今は入れない（次のセッションでまた勧める）。
    NotNow,
    /// このプラグインは勧めない。
    Never,
    /// 全部の言語で勧めない。
    DisableAll,
}

/// 言語サーバーのおすすめのカード。だれも待っていないので情報のカードにします。下の操作は右に寄せて …（今後表示しない・
/// すべて表示しない）・後で（控えめ）・インストール（主）。インストールの途中は、操作を出しません。
pub(super) fn lsp_recommendation_card(
    ui: &mut Ui,
    l: &L10n,
    offer: &crate::plugin_cli::LspOffer,
    path: &std::path::Path,
    installing: bool,
) -> Option<RecommendAction> {
    let title = l.t("lsp_recommend_title");
    let head = CardHead {
        icon: Icon::Puzzle,
        title: &title,
        from: Some(&offer.id),
        wrap_title: false,
    };
    let mut action = None;
    card(ui, l, CardMark::Info, head, |ui| {
        let file = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let body = l
            .t("lsp_recommend_body")
            .replace("{plugin}", &offer.id)
            .replace("{file}", &file)
            .replace("{command}", &offer.commands.join(", "));
        ui.add(wrapped(TextRole::Body, body, theme::TEXT_PRIMARY));
        if let Some(description) = &offer.description {
            ui.add(wrapped(
                TextRole::Caption,
                description.clone(),
                theme::TEXT_SECONDARY,
            ));
        }
        if installing {
            ui.add(wrapped(
                TextRole::Caption,
                l.t("plugin_working"),
                theme::TEXT_SECONDARY,
            ));
            return;
        }
        card_footer(ui, None, |ui| {
            if text_button(
                ui,
                Icon::Download,
                &l.t("lsp_recommend_install"),
                ButtonTone::Primary,
            )
            .clicked()
            {
                action = Some(RecommendAction::Install);
            }
            if text_button(
                ui,
                Icon::Close,
                &l.t("lsp_recommend_not_now"),
                ButtonTone::Quiet,
            )
            .clicked()
            {
                action = Some(RecommendAction::NotNow);
            }
            let more = crate::icons::opener_button(
                ui,
                Icon::More,
                crate::icons::ButtonStyle::Ghost,
                &l.t("lsp_recommend_more"),
                true,
            );
            overlay::menu(&more, |ui| {
                if MenuRow::new(Icon::Close, &l.t("lsp_recommend_never"))
                    .show(ui)
                    .clicked()
                {
                    action = Some(RecommendAction::Never);
                }
                if MenuRow::new(Icon::Puzzle, &l.t("lsp_recommend_disable_all"))
                    .show(ui)
                    .clicked()
                {
                    action = Some(RecommendAction::DisableAll);
                }
            });
        });
    });
    ui.add_space(tokens::SP_8);
    action
}

/// MCP サーバーからの質問のカードで押されたもの（`elicitation::Reply` のまま）。
/// フォームの中身は今の処理（`elicitation_field`）のまま、骨格と操作だけを AwaitCard にそろえます。
/// 下の操作は 左に 答えずに閉じる（控えめ）、右に 断る（ふつう）· 送る / ページを開く（主）。
/// `who` は頼んだエージェント（`@名前`）。あれば「誰から」を `@名前 · サーバー名` にします。
pub(super) fn elicitation_form(
    ui: &mut Ui,
    l: &L10n,
    pending: &mut PendingElicitation,
    who: Option<&str>,
) -> Option<elicitation::Reply> {
    let mut reply = None;
    let title = l.t("elicitation_title");
    let from = match who {
        Some(who) => format!("{who} · {}", pending.request.server),
        None => pending.request.server.clone(),
    };
    let head = CardHead {
        icon: Icon::Mcp,
        title: &title,
        from: Some(&from),
        wrap_title: false,
    };
    card(ui, l, CardMark::Await, head, |ui| {
        if !pending.request.message.is_empty() {
            ui.add(Prose::new(
                RichText::new(&pending.request.message)
                    .font(TextRole::Body.font())
                    .color(theme::TEXT_PRIMARY),
            ));
        }
        // 主の操作（送る・ページを開く）。押せないときは `None`。
        let mut primary: Option<(Icon, String)> = None;
        match &pending.request.mode {
            elicitation::Mode::Url { url, openable } => {
                ui.add(Prose::new(
                    RichText::new(url)
                        .font(TextRole::Mono.font())
                        .color(theme::TEXT_SECONDARY),
                ));
                if *openable {
                    primary = Some((Icon::ExternalLink, l.t("elicitation_open")));
                } else {
                    ui.add(wrapped(
                        TextRole::Caption,
                        l.t("elicitation_url_unsafe"),
                        theme::DANGER,
                    ));
                }
            }
            elicitation::Mode::Form {
                fields,
                unsupported,
            } => {
                capped_scroll("elicitation_body", FORM_MAX_HEIGHT).show(ui, |ui| {
                    for (index, field) in fields.iter().enumerate() {
                        elicitation_field(
                            ui,
                            l,
                            field,
                            &mut pending.inputs[index],
                            pending.problems[index].as_ref(),
                        );
                    }
                });
                if unsupported.is_empty() {
                    primary = Some((Icon::Send, l.t("elicitation_send")));
                } else {
                    ui.add(Prose::new(
                        RichText::new(
                            l.t("elicitation_unsupported")
                                .replace("{names}", &unsupported.join(", ")),
                        )
                        .font(TextRole::Caption.font())
                        .color(theme::WARN),
                    ));
                }
            }
        }
        let mut cancel = |ui: &mut Ui, _width: f32| {
            if text_button(
                ui,
                Icon::Stop,
                &l.t("elicitation_cancel"),
                ButtonTone::Quiet,
            )
            .clicked()
            {
                reply = Some(elicitation::Reply::Cancel);
            }
        };
        let mut pressed = None;
        card_footer(ui, Some(&mut cancel), |ui| {
            if let Some((icon, label)) = &primary
                && text_button(ui, *icon, label, ButtonTone::Primary).clicked()
            {
                pressed = Some(true);
            }
            if text_button(
                ui,
                Icon::Close,
                &l.t("elicitation_decline"),
                ButtonTone::Normal,
            )
            .clicked()
            {
                pressed = Some(false);
            }
        });
        match (pressed, &pending.request.mode) {
            (Some(false), _) => reply = Some(elicitation::Reply::Decline),
            (Some(true), elicitation::Mode::Url { .. }) => {
                reply = Some(elicitation::Reply::Accept(serde_json::Value::Null));
            }
            (Some(true), elicitation::Mode::Form { fields, .. }) => {
                match elicitation::content(fields, &pending.inputs) {
                    Ok(content) => reply = Some(elicitation::Reply::Accept(content)),
                    Err(problems) => pending.problems = problems,
                }
            }
            (None, _) => {}
        }
    });
    reply
}

/// 答えが「断った」か（実行許可を断った・質問を取り下げた）。畳んだカードの印の色に使います。
pub(super) fn declines(reply: &CardReply) -> bool {
    matches!(
        reply,
        CardReply::Dismiss | CardReply::Permission(PermissionAnswer::Deny(_))
    )
}

/// 畳んだ 1 行の中身。
struct AnsweredParts {
    mark: (Icon, Color32),
    kind: Icon,
    summary: String,
    note: String,
}

/// 答えたカードの畳んだ 1 行に出す物を決めます。
///
/// 主に出す中身は、質問なら選んだ答え、許可なら何の許可か（コマンド・パス・サイトなど）、ほかは答えの文。拒否したときは
/// 人が書いた理由だけを後ろに添えます。依頼したエージェントが既にいなければ、実行されたように見えないよう、届いていない
/// ことを主にして、完了のチェックを使いません。
fn answered_parts(
    l: &L10n,
    card: &crate::card::Card,
    answered: &crate::card::CardAnswer,
) -> AnsweredParts {
    let (kind, summary) = match &card.kind {
        // 届いたかを記録していない以前のバージョンの許可は、実行されたか分からないので、答えの文をそのまま出す。
        crate::card::CardKind::Permission { detail, .. } if answered.delivered.is_none() => {
            (permission_icon(detail), answered.text.clone())
        }
        crate::card::CardKind::Permission { detail, .. } => (
            permission_icon(detail),
            permission_subject(detail).to_owned(),
        ),
        _ if answered.answers.is_empty() => (Icon::Question, answered.text.clone()),
        _ => (
            Icon::Question,
            answered
                .answers
                .iter()
                .map(|item| item.answer.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
        ),
    };
    if answered.delivered == Some(false) {
        return AnsweredParts {
            mark: (Icon::AlertCircle, theme::TEXT_SECONDARY),
            kind,
            summary: l.t("card_agent_gone"),
            note: summary,
        };
    }
    AnsweredParts {
        mark: if answered.declined {
            (Icon::ErrorCircle, theme::DANGER)
        } else {
            (Icon::CheckCircle, theme::OK)
        },
        kind,
        summary,
        note: answered.reason.clone().unwrap_or_default(),
    }
}

/// チャンネルの投稿のカード（答えたあと）: 畳んだ 1 行。開くと、許可なら元の中身、質問なら質問ごとの答え。
pub(super) fn answered_post_card(ui: &mut Ui, l: &L10n, post: &Post, card: &crate::card::Card) {
    // 前の版の計画のカードで、まだ閉じていない物（読み戻して閉じる前）も、閉じた記録として出す。
    let not_closed_yet;
    let answered = match (&card.answered, &card.kind) {
        (Some(answered), _) => answered,
        (None, crate::card::CardKind::PastPlan { .. }) => {
            not_closed_yet = crate::card::CardAnswer {
                at: 0,
                text: l.t("plan_mode_removed"),
                answers: Vec::new(),
                declined: true,
                closed: true,
                delivered: None,
                reason: None,
            };
            &not_closed_yet
        }
        (None, _) => return,
    };
    let title = match &card.kind {
        crate::card::CardKind::Permission { detail, .. } => l.t(permission_title_key(detail)),
        crate::card::CardKind::Question { .. } => l.t("question_title"),
        crate::card::CardKind::PastPlan { .. } => l.t("permission_plan"),
        // この版の知らない種類と記録は、答えたカードではない（`card_view` で別に出す）。
        crate::card::CardKind::Unknown(_) | crate::card::CardKind::MasterLog { .. } => return,
    };
    let questions = match &card.kind {
        crate::card::CardKind::Question { questions } => questions.as_slice(),
        crate::card::CardKind::Permission { .. }
        | crate::card::CardKind::PastPlan { .. }
        | crate::card::CardKind::Unknown(_)
        | crate::card::CardKind::MasterLog { .. } => &[],
    };
    let AnsweredParts {
        mark,
        kind,
        summary,
        note,
    } = answered_parts(l, card, answered);
    // アプリが閉じたカードは、人が答えたのではないので「あなた」と出さない。
    let right = if answered.closed {
        String::new()
    } else {
        l.t("card_answered_by_you")
            .replace("{time}", &post_clock(answered.at, store::now_secs()))
    };
    let row = Answered {
        mark,
        kind,
        title: &title,
        summary: &summary,
        note: &note,
        right: &right,
    };
    answered_card(ui, ui.scope_id().with(("answered", &post.id)), &row, |ui| {
        if let crate::card::CardKind::PastPlan { plan, .. } = &card.kind {
            ui.add(text(TextRole::Label, &card.label, theme::TEXT_SECONDARY));
            let options = markdown::Options {
                copy: Some(&l.t("code_copy")),
                on_surface: true,
                ..markdown::Options::default()
            };
            capped_scroll(("answered_plan", &post.id), DIFF_MAX_HEIGHT).show(ui, |ui| {
                ui.set_width(ui.available_width());
                markdown::show_with(ui, plan, TextRole::Chat.size(), &options);
            });
        }
        if let crate::card::CardKind::Permission {
            description,
            detail,
            ..
        } = &card.kind
        {
            ui.add(text(TextRole::Label, &card.label, theme::TEXT_SECONDARY));
            if let Some(description) = description {
                ui.add(Prose::new(
                    RichText::new(description)
                        .font(TextRole::Body.font())
                        .color(theme::TEXT_PRIMARY),
                ));
            }
            capped_scroll(("answered_detail", &post.id), DIFF_MAX_HEIGHT).show(ui, |ui| {
                ui.set_width(ui.available_width());
                permission_detail(ui, l, detail);
            });
        }
        if answered.answers.is_empty() {
            // 実行許可・取り下げ・前の版の記録は、答えの文をそのまま出す。
            ui.add(Prose::new(
                RichText::new(&answered.text)
                    .font(TextRole::Body.font())
                    .color(theme::TEXT_PRIMARY),
            ));
            return;
        }
        // 質問ごとに、札・質問・答え（と補足）を並べる。
        for item in &answered.answers {
            let header = questions
                .iter()
                .find(|question| question.question == item.question)
                .map(|question| question.header.as_str())
                .filter(|header| !header.is_empty());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                if let Some(header) = header {
                    tag(ui, header);
                }
                ui.add(Prose::new(
                    RichText::new(&item.question)
                        .font(TextRole::Body.font())
                        .color(theme::TEXT_SECONDARY),
                ));
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                Icon::ArrowRight.show(ui, IconSize::Medium, theme::OK);
                ui.add(Prose::new(
                    RichText::new(&item.answer)
                        .font(TextRole::BodyStrong.font())
                        .color(theme::TEXT_PRIMARY),
                ));
            });
            if let Some(notes) = &item.notes {
                ui.add(wrapped(
                    TextRole::Caption,
                    l.t("card_answer_notes").replace("{notes}", notes),
                    theme::TEXT_SECONDARY,
                ));
            }
        }
    });
}

// ==================== MasterLogCard ====================

/// 記録のカードの 1 行（画面が言葉にしたもの）。
pub(super) struct MasterLogRow {
    /// 確認の種類（1 行目の印）。
    pub kind: crate::card::LogKind,
    pub outcome: crate::card::LogOutcome,
    /// 何に（コマンド・パスなどの生の値）。
    pub target: String,
    /// 理由（マスターの言葉か、答えを使えなかったわけ）。
    pub reason: Option<String>,
    /// 時刻（`0:12` など）。
    pub time: String,
}

/// 確認の種類の印（1 行目）。アイコンの意味は確認のカード（`permission_icon`）とそろえる。
fn log_kind_icon(kind: crate::card::LogKind) -> Icon {
    use crate::card::LogKind;
    match kind {
        LogKind::Command | LogKind::Terminal => Icon::Terminal,
        LogKind::File => Icon::Edit,
        LogKind::Agent => Icon::Users,
        LogKind::Workflow => Icon::Flow,
        LogKind::Mcp => Icon::Mcp,
        LogKind::Comment => Icon::Chat,
        LogKind::Browser => Icon::Globe,
        LogKind::Plan => Icon::Checklist,
        LogKind::Setting => Icon::Settings,
        LogKind::Skill => Icon::Unlock,
        LogKind::Question => Icon::Question,
    }
}

/// どう答えたかの小さな印（2 行目の頭）・その行の色・文の鍵。
/// 色は印だけでなく、1 行目の種類の印と 2 行目のどう答えたかの文にも使う（マスターが通した行だけ `WARN`）。
pub(super) fn log_mark(outcome: &crate::card::LogOutcome) -> (Icon, Color32, &'static str) {
    use crate::card::{LogOutcome, SafeClass};
    match outcome {
        // すぐ通した物は、決まりの表のどの種類だったか（SafeKind）の言葉にする。
        LogOutcome::Passed(class) => (
            Icon::Check,
            theme::TEXT_SECONDARY,
            match class.as_ref().and_then(crate::card::PassedClass::known) {
                Some(SafeClass::Edit) => "master_log_safe_edit",
                Some(SafeClass::ReadOnly) => "master_log_safe_read",
                Some(SafeClass::Check) => "master_log_safe_check",
                None => "master_log_passed",
            },
        ),
        // 決まりの表が危ういとした物をマスターが通した。目立たせ、理由を必ず出す。
        LogOutcome::Allowed => (Icon::Warning, theme::WARN, "master_log_allowed"),
        // メンバーの質問に、マスターが利用者の代わりに答えた。通したのと同じく目立たせ、理由を必ず出す。
        LogOutcome::Answered(_) => (Icon::Warning, theme::WARN, "master_log_answered"),
        LogOutcome::Denied => (Icon::Close, theme::TEXT_SECONDARY, "master_log_denied"),
        LogOutcome::AskedHuman | LogOutcome::Fallback(_) => {
            (Icon::User, theme::TEXT_SECONDARY, "master_log_to_you")
        }
    }
}

/// 記録の何に（等幅）を見せる行数の上限（超えた分は「…」で切り、全文はツールチップで読む）。
const LOG_TARGET_ROWS: usize = 2;

/// 記録の理由を見せる行数の上限（超えた分は「…」で切り、全文はツールチップで読む）。
const LOG_REASON_ROWS: usize = 3;

/// 記録の 1 件（2 行）。
/// 1 行目: [確認の種類の印 18] 何に（等幅 13・2 行まで折り返し、超えたら「…」で切り、全文はツールチップ）…… 右に時刻 12。
/// 2 行目（印の幅だけ下げる）: [どう答えたかの印 14] どう答えたか（Label 13。マスターが通した行は `WARN`）＋
/// 理由（`TEXT_SECONDARY`、3 行まで）。
fn master_log_line(ui: &mut Ui, l: &L10n, row: &MasterLogRow) {
    let (mark, color, key) = log_mark(&row.outcome);
    let lead = IconSize::Medium.px() + tokens::SP_8;
    ui.add_space(tokens::SP_8);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_8;
        log_kind_icon(row.kind).show(ui, IconSize::Medium, color);
        // 何にの幅は、時刻の分を残した残り（右から並べる入れ子にすると、狭い列で幅を取りすぎるため）。
        let time_width = text_width(ui, &row.time, TextRole::Caption);
        let target_width = (ui.available_width() - time_width - tokens::SP_8).max(0.0);
        ui.allocate_ui_with_layout(
            Vec2::new(target_width, 0.0),
            Layout::top_down(Align::Min),
            |ui| {
                ui.set_width(target_width);
                // 狭い列でもコマンドの先が読めるよう、LOG_TARGET_ROWS 行まで折り返し、超えたら「…」で切る。
                let mut job = LayoutJob::single_section(
                    row.target.clone(),
                    egui::text::TextFormat {
                        font_id: TextRole::Mono.font(),
                        color: theme::TEXT_PRIMARY,
                        ..Default::default()
                    },
                );
                job.wrap.max_rows = LOG_TARGET_ROWS;
                job.wrap.break_anywhere = true;
                job.wrap.overflow_character = Some('…');
                ui.add(Prose::new(job)).tip(&row.target);
            },
        );
        ui.add(text(TextRole::Caption, &row.time, theme::TEXT_SECONDARY));
    });
    // 横並びの中では文の幅が決まらず列を広げてしまうので、左に印の幅の余白を取った縦の枠の中で折り返す。
    Frame::new()
        .inner_margin(Margin {
            left: lead as i8,
            ..Margin::ZERO
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.x = tokens::SP_4;
            let format = |color| egui::text::TextFormat {
                font_id: TextRole::Label.font(),
                color,
                ..Default::default()
            };
            let mut job = LayoutJob::default();
            // 質問に答えた行は、何と答えたかを言葉に入れる（生の値。言葉は表示するときに組む）。
            let said = match &row.outcome {
                crate::card::LogOutcome::Answered(answer) => l.t(key).replace("{answer}", answer),
                _ => l.t(key),
            };
            job.append(&said, 0.0, format(color));
            if let Some(reason) = &row.reason {
                job.append(reason, tokens::SP_8, format(theme::TEXT_SECONDARY));
            }
            // 幅は Label が今の幅に合わせる。行数の上限と「…」だけ決める。
            job.wrap.max_rows = LOG_REASON_ROWS;
            job.wrap.overflow_character = Some('…');
            ui.horizontal_top(|ui| {
                mark.show(ui, IconSize::Small, color);
                // 残りの幅で折り返す（幅を決めてから置くので、列を広げない）。
                let width = ui.available_width();
                let response = ui
                    .allocate_ui_with_layout(
                        Vec2::new(width, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(width);
                            ui.add(Prose::new(job))
                        },
                    )
                    .inner;
                if let Some(reason) = &row.reason {
                    response.tip(reason);
                }
            });
        });
}

/// チャンネルマスターが確認に答えた記録のカード（Card の情報の枠）。マスターが答えた行（通した行は `WARN`）を並べ、
/// 明らかに安全ですぐ通した行は「すぐ通した N 件」に畳む（押すと開く）。
pub(super) fn master_log_card(
    ui: &mut Ui,
    l: &L10n,
    id: egui::Id,
    member: &str,
    rows: &[MasterLogRow],
) {
    use crate::card::LogOutcome;
    // 見出しは「@メンバー の確認と質問 N 件」と短く 1 つにまとめる（右に分けると、狭い列で名前が切れるため）。
    // 誰が答えたかは投稿の見出し（マスターの顔と名前）で分かる。
    // 英語は 1 件と複数で言い方が変わるので、件数で鍵を分ける（日本語は同じ文）。
    let title_key = if rows.len() == 1 {
        "master_log_title_one"
    } else {
        "master_log_title"
    };
    let title = l
        .t(title_key)
        .replace("{name}", member)
        .replace("{count}", &rows.len().to_string());
    let head = CardHead {
        icon: Icon::Crown,
        title: &title,
        from: None,
        // 見出しは数を含むので、狭い列でも切り詰めずに折り返す。
        wrap_title: true,
    };
    card(ui, l, CardMark::Info, head, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let (passed, answered): (Vec<&MasterLogRow>, Vec<&MasterLogRow>) = rows
            .iter()
            .partition(|row| matches!(row.outcome, LogOutcome::Passed(_)));
        for row in &answered {
            master_log_line(ui, l, row);
        }
        if !passed.is_empty() {
            let open_id = id.with("passed_open");
            let open = ui.data(|data| data.get_temp::<bool>(open_id).unwrap_or(false));
            let chevron = if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let count = l
                .t("master_log_passed_count")
                .replace("{count}", &passed.len().to_string());
            let response = ui
                .scope(|ui| {
                    event_row(
                        ui,
                        &EventRow {
                            mark: EventMark::Icon(chevron, theme::TEXT_SECONDARY),
                            parts: vec![(count, false)],
                            danger: false,
                            time: None,
                            indent: false,
                            fold: None,
                        },
                    );
                })
                .response
                .interact(Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.clicked() {
                ui.data_mut(|data| data.insert_temp(open_id, !open));
                crate::jump_latest::toggled(ui, response.rect);
            }
            if open {
                for row in &passed {
                    master_log_line(ui, l, row);
                }
            }
        }
    });
}

// ==================== コードと差分 ====================

/// コードと差分の面の地。ふつうは `BG_INPUT`（`theme::apply` の `extreme_bg_color`）で、ツールのカードの中だけ
/// `BG_PANEL` にする（カードの地 `BG_HOVER` が `BG_INPUT` とほぼ同じ明るさで、面が見えないため。`tool_card` が替える）。
fn code_fill(ui: &Ui) -> Color32 {
    ui.visuals().extreme_bg_color
}

/// 等幅の字の面（コマンド・出力・プレビュー）: 地 `code_fill`（枠の線は無し）・`R_MD`・内側 8×12・13/20。
pub(super) fn code_block(ui: &mut Ui, value: &str, color: Color32) {
    Frame::new()
        .fill(code_fill(ui))
        .corner_radius(tokens::radius(tokens::R_MD))
        .inner_margin(Margin::symmetric(tokens::SP_12 as i8, tokens::SP_8 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(Prose::new(mono_job(value, color)));
        });
}

/// 等幅 13/20 の字。
fn mono_job(value: &str, color: Color32) -> LayoutJob {
    LayoutJob::single_section(
        value.to_owned(),
        egui::text::TextFormat {
            font_id: TextRole::Mono.font(),
            color,
            line_height: Some(TextRole::Mono.line_height()),
            ..Default::default()
        },
    )
}

use crate::diff::DiffLine;

/// 差分の行を並べます: 等幅 13/20、左に 24 の記号の列（`+` `OK`・`−` `DANGER`）。
/// 足した行は地 `OK_TINT`、消した行は `DANGER_TINT`、ハンクの見出しは地 `BG_CURRENT_LINE`・`TEXT_SECONDARY`。
fn diff_rows<'a>(ui: &mut Ui, lines: impl Iterator<Item = (DiffLine, &'a str)>) {
    Frame::new()
        .fill(code_fill(ui))
        .corner_radius(tokens::radius(tokens::R_MD))
        .inner_margin(Margin::symmetric(0, tokens::SP_4 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for (kind, line) in lines {
                let (sign, sign_color, fill, color) = match kind {
                    DiffLine::Added => ("+", theme::OK, theme::OK_TINT, theme::TEXT_PRIMARY),
                    DiffLine::Removed => {
                        ("−", theme::DANGER, theme::DANGER_TINT, theme::TEXT_PRIMARY)
                    }
                    DiffLine::Hunk => (
                        "",
                        theme::TEXT_SECONDARY,
                        tokens::BG_CURRENT_LINE,
                        theme::TEXT_SECONDARY,
                    ),
                    DiffLine::Context => (
                        "",
                        theme::TEXT_SECONDARY,
                        Color32::TRANSPARENT,
                        theme::TEXT_PRIMARY,
                    ),
                };
                let body = match kind {
                    DiffLine::Added | DiffLine::Removed => {
                        &line[line.char_indices().nth(1).map_or(line.len(), |(at, _)| at)..]
                    }
                    DiffLine::Context => line.strip_prefix(' ').unwrap_or(line),
                    DiffLine::Hunk => line,
                };
                let response = Frame::new()
                    .fill(fill)
                    .inner_margin(Margin {
                        left: (tokens::SP_20 + tokens::SP_4) as i8,
                        right: tokens::SP_12 as i8,
                        top: 0,
                        bottom: 0,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(Prose::new(mono_job(body, color)));
                    })
                    .response;
                if !sign.is_empty() {
                    ui.painter().text(
                        Pos2::new(
                            response.rect.left() + tokens::SP_12,
                            response.rect.top() + TextRole::Mono.line_height() / 2.0,
                        ),
                        egui::Align2::CENTER_CENTER,
                        sign,
                        TextRole::Mono.font(),
                        sign_color,
                    );
                }
            }
        });
}

/// 「ほか n 行」の行（ChevronDown 14＋字 13）。押せるときは押されたら真を返します。
fn more_lines_row(ui: &mut Ui, l: &L10n, count: usize, clickable: bool) -> bool {
    let label = l.tn("more_lines", count);
    let response = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_4;
            Icon::ChevronDown.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
            ui.add(text(TextRole::Label, &label, theme::TEXT_SECONDARY));
        })
        .response;
    if !clickable {
        return false;
    }
    let response = response
        .interact(Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
    response.clicked()
}

/// 行単位の差分（unified 形式）。省いた行があれば「ほか n 行」を最後に置きます。
pub(super) fn patch_view(ui: &mut Ui, l: &L10n, patch: &crate::diff::Patch) {
    diff_rows(
        ui,
        patch
            .lines
            .iter()
            .map(|line| (DiffLine::of(line), line.as_str())),
    );
    if patch.omitted > 0 {
        // 省いた行は記録に残っていないので、開けない。
        more_lines_row(ui, l, patch.omitted, false);
    }
}

/// 差分の 1 かたまり（すべて足す行か、すべて消す行）。長いときは「ほか n 行」を押すと開きます。
/// `request` は頼みを見分ける値（中身から作る）で、開いた状態を頼みごとに分けます（次の頼みは畳んで出す）。
fn diff_lines(ui: &mut Ui, l: &L10n, value: &str, sign: char, request: u64) {
    let kind = if sign == '-' {
        DiffLine::Removed
    } else {
        DiffLine::Added
    };
    let total = value.lines().count();
    let open_id = ui.scope_id().with(("diff_more", request, sign));
    let open = ui.data(|data| data.get_temp::<bool>(open_id).unwrap_or(false));
    let shown = if open {
        total
    } else {
        total.min(MAX_PREVIEW_LINES)
    };
    let lines: Vec<String> = if total == 0 {
        vec![format!("{sign}")]
    } else {
        value
            .lines()
            .take(shown)
            .map(|line| format!("{sign}{line}"))
            .collect()
    };
    diff_rows(ui, lines.iter().map(|line| (kind, line.as_str())));
    if total > shown && more_lines_row(ui, l, total - shown, true) {
        ui.data_mut(|data| data.insert_temp(open_id, true));
    }
}

// ==================== ToolCard ====================

/// ツールの見出しに出す名前（訳語のキー）。知らないツールは名前のまま出します。
fn tool_title_key(name: &str) -> Option<&'static str> {
    Some(match name {
        "list_workspace_files" => "tool_name_list",
        "read_workspace_file" => "tool_name_read",
        "find_workspace_files" => "tool_name_find",
        "search_workspace" => "tool_name_search",
        "write_workspace_file" => "tool_name_write",
        "edit_workspace_file" => "tool_name_edit",
        crate::read_media::NOTEBOOK_EDIT => "tool_name_notebook_edit",
        "run_command" => "tool_name_run",
        tools::DELEGATE_TOOL => "tool_name_delegate",
        crate::provider::WEB_SEARCH => "tool_name_web_search",
        crate::skills::USE_SKILL => "tool_name_use_skill",
        "image_generation" => "tool_name_image",
        _ => return None,
    })
}

/// ツールの見出しに出す短い名前。
pub(super) fn tool_title(l: &L10n, name: &str) -> String {
    tool_title_key(name).map_or_else(|| name.to_owned(), |key| l.t(key))
}

fn kind_label(l: &L10n, kind: ToolKind) -> String {
    l.t(match kind {
        ToolKind::Read => "kind_read",
        ToolKind::Search => "kind_search",
        ToolKind::Edit => "kind_edit",
        ToolKind::Execute => "kind_execute",
        ToolKind::Delegate => "kind_delegate",
        ToolKind::Other => "tool",
    })
}

/// まとまりの読み上げの名前（例: `6件の操作 · 編集 3 · 読込 3`）。
pub(super) fn group_summary(l: &L10n, rows: &[ToolRow]) -> String {
    let count = operations_text(l, rows.len());
    let breakdown = group_breakdown(l, rows);
    if breakdown.is_empty() {
        count
    } else {
        format!("{count} · {breakdown}")
    }
}

/// まとまりの内訳（例: `編集 3 · 読込 3`）。
fn group_breakdown(l: &L10n, rows: &[ToolRow]) -> String {
    [
        ToolKind::Edit,
        ToolKind::Execute,
        ToolKind::Read,
        ToolKind::Search,
        ToolKind::Delegate,
        ToolKind::Other,
    ]
    .into_iter()
    .filter_map(|kind| {
        let count = rows.iter().filter(|row| row.kind == kind).count();
        (count > 0).then(|| format!("{} {count}", kind_label(l, kind)))
    })
    .collect::<Vec<_>>()
    .join(" · ")
}

/// ツールのまとまり: カードにしない 1 行（高さ 28）。開閉の山形 14 → 「6 件の操作」15 → 内訳 13。
/// 乗せると字の幅に `WHITE_A04`。開くと、中のツールのカードを左に 16 字下げして並べます（間 4）。
pub(super) fn tool_group(
    ui: &mut Ui,
    l: &L10n,
    key: (u64, usize),
    rows: &[ToolRow],
    (open_groups, open_tools): (&mut HashSet<usize>, &mut HashSet<String>),
    workflows: &HashMap<String, WorkflowView>,
    now: f64,
) {
    let open = open_groups.contains(&key.1);
    let count = operations_text(l, rows.len());
    let breakdown = group_breakdown(l, rows);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = tokens::SP_4;
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), tokens::ROW_SM),
            Sense::click(),
        );
        response
            .widget_info(|| WidgetInfo::selected(Role::Button, true, open, group_summary(l, rows)));
        if ui.is_rect_visible(rect) {
            // 乗せたときの面は、字の幅が決まってから敷く（右も左と同じ 8 を空ける）。
            let face = ui.painter().add(egui::Shape::Noop);
            let chevron = Pos2::new(
                rect.left() + tokens::SP_8 + IconSize::Small.px() / 2.0,
                rect.center().y,
            );
            fx::paint_disclosure(
                ui,
                chevron,
                ui.scope_id().with(("tool_group", key)),
                open,
                theme::TEXT_SECONDARY,
            );
            let left = rect.left() + tokens::SP_8 + IconSize::Small.px() + tokens::SP_8;
            let right = rect.right() - tokens::SP_8;
            let count_galley = truncated(
                ui,
                &count,
                TextRole::Body.font(),
                theme::TEXT_PRIMARY,
                right - left,
            );
            let mut text_right = left + count_galley.size().x;
            let after = text_right + tokens::SP_8;
            ui.painter().galley(
                Pos2::new(left, rect.center().y - count_galley.size().y / 2.0),
                count_galley,
                theme::TEXT_PRIMARY,
            );
            if !breakdown.is_empty() && after < right {
                let galley = truncated(
                    ui,
                    &breakdown,
                    TextRole::Label.font(),
                    theme::TEXT_SECONDARY,
                    right - after,
                );
                text_right = after + galley.size().x;
                ui.painter().galley(
                    Pos2::new(after, rect.center().y - galley.size().y / 2.0),
                    galley,
                    theme::TEXT_SECONDARY,
                );
            }
            if response.hovered() {
                let lit = rect.with_max_x((text_right + tokens::SP_8).min(rect.right()));
                ui.painter().set(
                    face,
                    egui::Shape::rect_filled(lit, tokens::radius(tokens::R_SM), tokens::WHITE_A04),
                );
            }
        }
        if response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            crate::jump_latest::toggled(ui, rect);
            if !open_groups.remove(&key.1) {
                open_groups.insert(key.1);
            }
        }
        // 開いているときは全部、畳んでいるときは動いているツールだけをカードで出す。
        let shown: Vec<&ToolRow> = rows
            .iter()
            .filter(|row| open || row.state == ToolState::Running)
            .collect();
        if shown.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(tokens::SP_16);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = tokens::SP_4;
                for row in shown {
                    tool_card(ui, l, row, open_tools, workflows.get(&row.id), now);
                }
            });
        });
    });
}

/// 画面に出す字を `max` 字までにし、切ったら改行のあとに「…（N 文字省略）」を足す（tanacode と同じ。スマホの画面の
/// ツールの行も同じ `tools::clip_shown` と同じ文言 `chars_omitted`）。
fn clipped_text(l: &L10n, text: &str, max: usize) -> String {
    match tools::clip_shown(text, max) {
        (kept, 0) => kept.to_owned(),
        (kept, omitted) => format!(
            "{kept}\n{}",
            l.t("chars_omitted").replace("{n}", &omitted.to_string())
        ),
    }
}

/// ツール 1 件のカード（エージェントの作業の記録）: 地 `BG_HOVER`・`R_MD`・枠なし。
/// 見出しの行 36 に 状態 18 → 名前 15 太字 → 要約（等幅 13）→ 差分の数（等幅 12）→ 状態の文 13 → 開閉の山形 14。
/// 動いている間に動かすのは状態のスピナーだけです（流れるグラデーションは会話の下の「作業中…」の行だけ）。
pub(super) fn tool_card(
    ui: &mut Ui,
    l: &L10n,
    row: &ToolRow,
    open_tools: &mut HashSet<String>,
    workflow: Option<&WorkflowView>,
    now: f64,
) {
    let elapsed = row.finished_at.map(|finished| (now - finished) as f32);
    let patch = row.patch.as_deref();
    let has_detail = !row.output.is_empty() || patch.is_some_and(|patch| !patch.lines.is_empty());
    let open = has_detail && open_tools.contains(&row.id);
    let mut toggle = false;
    let title = tool_title(l, &row.name);
    let frame = Frame::new()
        .fill(theme::BG_HOVER)
        .corner_radius(tokens::radius(tokens::R_MD))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (rect, response) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), tokens::ROW_MD),
                if has_detail {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            let inner = Rect::from_min_max(
                Pos2::new(rect.left() + tokens::SP_12, rect.top()),
                Pos2::new(rect.right() - tokens::SP_8, rect.bottom()),
            );
            let mut head = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            head.spacing_mut().item_spacing.x = tokens::SP_8;
            match row.state {
                ToolState::Running => spinner_14(&mut head),
                ToolState::Done => {
                    fx::check_mark(&mut head, false, elapsed);
                }
                ToolState::Failed => {
                    fx::check_mark(&mut head, true, elapsed);
                }
            }
            // 長い題（MCP のツールの名前）は、右の状態と山形に重ならない所で切る。
            let title_max = head.available_width() - tool_status_width(ui, l, row, has_detail, now);
            if text_width(ui, &title, TextRole::Title) <= title_max {
                head.add(text(TextRole::Title, &title, theme::TEXT_PRIMARY));
            } else {
                head.scope(|ui| {
                    ui.set_max_width(title_max.max(0.0));
                    ui.add(text(TextRole::Title, &title, theme::TEXT_PRIMARY).truncate())
                        .tip(&title);
                });
            }
            head.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                if has_detail {
                    let (slot, _) =
                        ui.allocate_exact_size(Vec2::splat(IconSize::Small.px()), Sense::hover());
                    fx::paint_disclosure(
                        ui,
                        slot.center(),
                        ui.scope_id().with(("tool_detail", &row.id)),
                        open,
                        theme::TEXT_SECONDARY,
                    );
                }
                // 状態の文: 実行中は「実行中 0:12」、失敗は `DANGER`。
                if let Some(status) = tool_status(l, row, now) {
                    let color = match row.state {
                        ToolState::Failed => theme::DANGER,
                        ToolState::Running | ToolState::Done => theme::TEXT_SECONDARY,
                    };
                    ui.add(text(TextRole::Label, status, color));
                }
                // 書いたファイルの、足した行と消した行の数。
                if let Some(patch) = patch {
                    ui.spacing_mut().item_spacing.x = tokens::SP_4;
                    ui.add(text(
                        TextRole::MonoSmall,
                        format!("−{}", patch.removed),
                        theme::DANGER,
                    ));
                    ui.add(text(
                        TextRole::MonoSmall,
                        format!("+{}", patch.added),
                        theme::OK,
                    ));
                    ui.spacing_mut().item_spacing.x = tokens::SP_8;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(text(TextRole::Mono, &row.summary, theme::TEXT_SECONDARY).truncate());
                });
            });
            if has_detail {
                // 見出しのどこを押しても、詳細を開け閉めできる。
                let label = l.t(if open { "close_detail" } else { "open_detail" });
                response.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, format!("{label} {}", row.summary))
                });
                toggle = response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked();
            }
            // 判定役かチャンネルマスターが人の代わりに答えた呼び出しは、見出しの下に小さく理由を添える（閉じていても出す）。
            if !row.judged.is_empty() {
                Frame::new()
                    .inner_margin(Margin {
                        left: tokens::SP_12 as i8,
                        right: tokens::SP_8 as i8,
                        top: 0,
                        bottom: tokens::SP_8 as i8,
                    })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for judged in &row.judged {
                            let line = judged_text(l, judged);
                            ui.add(text(TextRole::Caption, line, theme::TEXT_SECONDARY).truncate());
                        }
                    });
            }
            if workflow.is_none() && !open {
                return;
            }
            // 開いた本文: 上に線 `BORDER_STRONG`。
            ui.painter().hline(
                rect.x_range(),
                rect.bottom(),
                Stroke::new(1.0, theme::BORDER_STRONG),
            );
            Frame::new()
                .inner_margin(Margin::same(tokens::SP_12 as i8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
                    ui.visuals_mut().extreme_bg_color = theme::BG_PANEL;
                    if let Some(view) = workflow {
                        workflow_body(ui, l, row, view, open_tools);
                    }
                    if open && let Some(patch) = patch.filter(|patch| !patch.lines.is_empty()) {
                        ui.add(text(TextRole::Caption, l.t("diff"), theme::TEXT_SECONDARY));
                        capped_scroll(("tool_patch", &row.id), DIFF_MAX_HEIGHT)
                            .show(ui, |ui| patch_view(ui, l, patch));
                    }
                    if open && !row.output.is_empty() {
                        ui.add(text(
                            TextRole::Caption,
                            l.t("output"),
                            theme::TEXT_SECONDARY,
                        ));
                        let color = if row.state == ToolState::Failed {
                            theme::DANGER
                        } else {
                            theme::TEXT_PRIMARY
                        };
                        capped_scroll(("tool_output", &row.id), OUTPUT_MAX_HEIGHT).show(ui, |ui| {
                            code_block(
                                ui,
                                &clipped_text(l, &row.output, tools::MAX_CARD_OUTPUT_CHARS),
                                color,
                            );
                        });
                    }
                });
        });
    if toggle {
        // 見出しはカードの頭にある。
        crate::jump_latest::toggled(ui, frame.response.rect);
        if !open_tools.remove(&row.id) {
            open_tools.insert(row.id.clone());
        }
    }
}

/// ツールの見出しの右に出す状態の文（完了は左のチェックで分かるので出さない）。
fn tool_status(l: &L10n, row: &ToolRow, now: f64) -> Option<String> {
    match row.state {
        ToolState::Running => {
            let label = l.t("tool_running");
            Some(match row.started_at {
                Some(started) => format!("{label} {}", clock_text(now - started)),
                None => label,
            })
        }
        ToolState::Failed => Some(l.t("tool_failed")),
        // 緑のチェックで分かるので、文字は出さない。
        ToolState::Done => None,
    }
}

/// ツールの見出しの右側（差分の数・状態の文・開閉の山形）が取る幅。それぞれの前の間も含みます。
fn tool_status_width(ui: &Ui, l: &L10n, row: &ToolRow, has_detail: bool, now: f64) -> f32 {
    let mut width = 0.0;
    if has_detail {
        width += tokens::SP_8 + IconSize::Small.px();
    }
    if let Some(status) = tool_status(l, row, now) {
        width += tokens::SP_8 + text_width(ui, &status, TextRole::Label);
    }
    if let Some(patch) = &row.patch {
        for count in [format!("−{}", patch.removed), format!("+{}", patch.added)] {
            width += tokens::SP_8 + text_width(ui, &count, TextRole::MonoSmall);
        }
    }
    width
}

/// ツールの行に添える判定役の理由の長さの上限（字。越えたら「…」で切る。決めた値）。
const JUDGE_REASON_MAX_CHARS: usize = 120;

/// ツールの行に添える、人の代わりに答えたことの 1 行（「チャンネルマスターが許可: 理由」）。理由は描くときに 1 行にそろえ（改行・
/// 空白の続きを 1 つの空白に）、[`JUDGE_REASON_MAX_CHARS`] 字で切る（覚えた理由は変えない）。
pub(super) fn judged_text(l: &L10n, judged: &crate::store::Judged) -> String {
    use crate::store::JudgedBy;
    let key = match judged.by {
        JudgedBy::Judge => "judge_allowed_tool",
        JudgedBy::Master => "master_allowed_tool",
        JudgedBy::MasterAnswer => "master_answered_tool",
    };
    let line = judged
        .reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    l.t(key).replace(
        "{reason}",
        &crate::tools::truncate_chars(&line, JUDGE_REASON_MAX_CHARS),
    )
}

/// ワークフローの状態の文言の鍵。
fn flow_key(state: RunState) -> &'static str {
    match state {
        RunState::Running => "workflow_running",
        RunState::Completed => "workflow_completed",
        RunState::Failed => "workflow_failed",
        RunState::Stopped => "workflow_stopped",
    }
}

/// 会話のツールの行から見た、ワークフローの状態（正本は `workflow::RunState::of`）。
pub(super) fn flow_state(view: &WorkflowView, row: &ToolRow) -> RunState {
    RunState::of(&view.status, row.state == ToolState::Running)
}

/// 状態のアイコン（18）: 動いていれば右向きの矢印（動かさない。動きはカードの見出しのスピナーが示す）、終わったら CheckCircle `OK`、失敗は ErrorCircle `DANGER`、
/// 止めた・まだなら空の丸 `TEXT_SECONDARY`。
fn state_mark(ui: &mut Ui, state: AgentRun) {
    match state {
        AgentRun::Running => {
            Icon::ArrowRight.show(ui, IconSize::Medium, theme::TEXT_PRIMARY);
        }
        AgentRun::Done | AgentRun::Cached => {
            Icon::CheckCircle.show(ui, IconSize::Medium, theme::OK);
        }
        AgentRun::Failed => {
            Icon::ErrorCircle.show(ui, IconSize::Medium, theme::DANGER);
        }
        AgentRun::Stopped => {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::splat(IconSize::Medium.px()), Sense::hover());
            ui.painter().circle_stroke(
                rect.center(),
                IconSize::Medium.px() / 2.0 - tokens::SP_2,
                Stroke::new(1.0, theme::TEXT_SECONDARY),
            );
        }
    }
}

/// ワークフローの本文（ToolCard の中）: 状態と「終わったエージェント 3/5」、段階の行（`ROW_MD`: 状態の印・
/// 「段階 1 · 読む」・「2/2」）と、その下の子エージェントの行（押すと結果）、記録の終わりの数行。
fn workflow_body(
    ui: &mut Ui,
    l: &L10n,
    row: &ToolRow,
    view: &WorkflowView,
    open_tools: &mut HashSet<String>,
) {
    let progress = &view.progress;
    let state = flow_state(view, row);
    let finished = progress
        .agents
        .iter()
        .filter(|agent| agent.run(state).finished())
        .count();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_8;
        ui.add(text(TextRole::BodyStrong, &view.name, theme::TEXT_PRIMARY));
        // 動いている間は、すぐ上の見出しに「実行中 5:18」がある。
        let color = match state {
            RunState::Running => None,
            RunState::Completed => Some(theme::OK),
            RunState::Failed => Some(theme::DANGER),
            RunState::Stopped => Some(theme::TEXT_SECONDARY),
        };
        if let Some(color) = color {
            ui.add(text(TextRole::Label, l.t(flow_key(state)), color));
        }
        ui.add(text(
            TextRole::Label,
            l.t("workflow_count")
                .replace("{done}", &finished.to_string())
                .replace("{total}", &progress.agents.len().to_string()),
            theme::TEXT_SECONDARY,
        ));
    });
    if progress.agents.is_empty() {
        ui.add(text(
            TextRole::Label,
            l.t(if state == RunState::Running {
                "workflow_waiting"
            } else {
                "workflow_no_agents"
            }),
            theme::TEXT_SECONDARY,
        ));
    }
    capped_scroll(("workflow_agents", &row.id), DIFF_MAX_HEIGHT).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let groups = workflow_groups(progress);
        for (number, (phase, agents)) in groups.iter().enumerate() {
            if let Some(phase) = phase {
                let (phase_state, done) = progress.phase_state(Some(phase), agents, state);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), tokens::ROW_MD),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                        state_mark(ui, phase_state);
                        ui.add(text(
                            TextRole::Body,
                            l.t("workflow_phase_row")
                                .replace("{n}", &(number + 1).to_string())
                                .replace("{phase}", phase),
                            theme::TEXT_PRIMARY,
                        ));
                        ui.add(text(
                            TextRole::MonoSmall,
                            format!("{done}/{}", agents.len()),
                            theme::TEXT_SECONDARY,
                        ));
                    },
                );
            }
            for &index in agents {
                let indent = if phase.is_some() {
                    IconSize::Medium.px() + tokens::SP_8
                } else {
                    0.0
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(indent);
                    ui.vertical(|ui| {
                        workflow_agent_row(
                            ui,
                            l,
                            &row.id,
                            index,
                            &progress.agents[index],
                            state,
                            open_tools,
                        );
                    });
                });
            }
        }
    });
    if !progress.logs.is_empty() {
        ui.add(text(
            TextRole::Caption,
            l.t("workflow_logs"),
            theme::TEXT_SECONDARY,
        ));
        let start = progress.logs.len().saturating_sub(WORKFLOW_LOG_LINES);
        code_block(
            ui,
            &progress.logs[start..].join("\n"),
            theme::TEXT_SECONDARY,
        );
    }
}

/// 子エージェントの行（`ROW_SM`）: 状態の印・名前・補足。結果があれば押すと開きます。
fn workflow_agent_row(
    ui: &mut Ui,
    l: &L10n,
    tool_id: &str,
    index: usize,
    agent: &crate::workflow::AgentState,
    run: RunState,
    open_tools: &mut HashSet<String>,
) {
    let key = format!("{tool_id}#{index}");
    let agent_run = agent.run(run);
    let open = open_tools.contains(&key);
    let response = ui
        .allocate_ui_with_layout(
            Vec2::new(ui.available_width(), tokens::ROW_SM),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                state_mark(ui, agent_run);
                let note = match agent_run {
                    AgentRun::Cached => Some(l.t("workflow_cached")),
                    AgentRun::Failed => Some(l.t("workflow_agent_failed")),
                    AgentRun::Stopped => Some(l.t("workflow_stopped")),
                    AgentRun::Running | AgentRun::Done => None,
                };
                // 名前は、右に添える状態の分を残した幅で切る。
                let reserved = note.as_deref().map_or(0.0, |note| {
                    tokens::SP_8 + text_width(ui, note, TextRole::Caption)
                });
                ui.scope(|ui| {
                    ui.set_max_width((ui.available_width() - reserved).max(0.0));
                    ui.add(text(TextRole::Body, &agent.label, theme::TEXT_PRIMARY).truncate());
                });
                if let Some(note) = note {
                    ui.add(text(TextRole::Caption, note, theme::TEXT_SECONDARY));
                }
            },
        )
        .response;
    let Some(result) = &agent.result else {
        return;
    };
    let response = ui
        .interact(
            response.rect,
            ui.scope_id().with(("workflow_agent", &key)),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .tip(l.t(if open { "close_detail" } else { "open_detail" }));
    if response.clicked() {
        crate::jump_latest::toggled(ui, response.rect);
        if !open_tools.remove(&key) {
            open_tools.insert(key.clone());
        }
    }
    if open {
        let value = match result {
            serde_json::Value::String(value) => value.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        code_block(
            ui,
            &crate::workflow::cut_middle(&value, WORKFLOW_RESULT_CHARS),
            theme::TEXT_PRIMARY,
        );
    }
}

// ==================== EventRow ====================

/// 出来事の行の印。
pub(super) enum EventMark<'a> {
    /// アイコン 18 と色（システムの知らせ）。
    Icon(Icon, Color32),
    /// ぐるぐる（作業を始めた）。
    Spinner,
    /// アバター 20（人・エージェントの出来事）。
    Avatar(&'a dyn Fn(&Ui, Rect)),
}

/// チャンネルでの出来事とシステムの知らせの 1 行（カードにしない）。
pub(super) struct EventRow<'a> {
    pub mark: EventMark<'a>,
    /// 文の切れ端。名前の切れ端は真で、`TEXT_PRIMARY` で出します。
    pub parts: Vec<(String, bool)>,
    /// 中断・エラー（文も `DANGER`）。
    pub danger: bool,
    /// 文のすぐ後ろの時刻。
    pub time: Option<String>,
    /// チャンネルの投稿の本文の位置（左 64）にそろえるか。エージェントの会話では左にそろえる。
    pub indent: bool,
    /// 押すと中身を開ける行（考え・補足の行）なら、いま開いているか。文の後ろに山形 14 を出す。
    /// 押されたかは呼ぶ側が行の全体で受けます。
    pub fold: Option<bool>,
}

impl EventRow<'_> {
    /// 名前を `{name}` に差し込む文の切れ端（「{name} は投稿せずに終えました」）。
    pub(super) fn named(template: &str, name: &str) -> Vec<(String, bool)> {
        let mut parts = Vec::new();
        let mut rest = template;
        while let Some(at) = rest.find("{name}") {
            if at > 0 {
                parts.push((rest[..at].to_owned(), false));
            }
            parts.push((name.to_owned(), true));
            rest = &rest[at + "{name}".len()..];
        }
        if !rest.is_empty() {
            parts.push((rest.to_owned(), false));
        }
        parts
    }
}

/// チャンネルでの出来事（EventRow の表）。種類から印と文を決めます。
// 外れた・作業を終えた・子エージェントは、起きた時刻をチャンネルに保存していないので、まだ出す所が無い。
// 保存の形（チャンネルの出来事の記録）を足したら出す。
#[allow(dead_code)]
pub(super) enum ChannelEvent<'a> {
    /// 参加した（`master` ならチャンネルマスターとして）。印はアバター 20。
    Joined {
        name: &'a str,
        master: bool,
        avatar: &'a dyn Fn(&Ui, Rect),
    },
    /// 外れた。
    Left { name: &'a str },
    /// 作業を始めた（いま作業している）。
    Started { name: &'a str },
    /// いま作業している（スレッドの入力欄の上の行）。
    Working { name: &'a str },
    /// 人が止めて、止まるのを待っている。
    Stopping { name: &'a str },
    /// 届いた依頼が順番を待っている。
    Queued { name: &'a str },
    /// 作業を終えた。
    Finished { name: &'a str },
    /// 子エージェントを動かした。
    Delegated { name: &'a str },
    /// 投稿せずに終えた。
    Quiet { name: &'a str },
    /// エラーで停止した。
    Failed { name: &'a str },
    /// 利用枠の上限で停止した。`resume` は自動で再開する時刻（表示する形）。
    UsageLimit {
        name: &'a str,
        resume: Option<String>,
    },
    /// チャンネルをアーカイブした。
    Archived,
}

impl<'a> ChannelEvent<'a> {
    /// 出来事の行にします。`time` は文の後ろの時刻。
    pub(super) fn row(&self, l: &L10n, time: Option<String>) -> EventRow<'a> {
        let quiet = |icon: Icon| EventMark::Icon(icon, theme::TEXT_SECONDARY);
        let (mark, key, name) = match *self {
            Self::Joined {
                name,
                master,
                avatar,
            } => (
                EventMark::Avatar(avatar),
                if master {
                    "event_master_joined"
                } else {
                    "event_joined"
                },
                Some(name),
            ),
            Self::Left { name } => (quiet(Icon::Logout), "event_left", Some(name)),
            Self::Started { name } => (EventMark::Spinner, "event_started", Some(name)),
            Self::Working { name } => (EventMark::Spinner, "event_working", Some(name)),
            Self::Stopping { name } => (
                EventMark::Icon(Icon::Stop, theme::WARN),
                "event_stopping",
                Some(name),
            ),
            Self::Queued { name } => (quiet(Icon::ListView), "event_queued", Some(name)),
            Self::Finished { name } => (
                EventMark::Icon(Icon::CheckCircle, theme::OK),
                "event_finished",
                Some(name),
            ),
            Self::Delegated { name } => (quiet(Icon::Flow), "event_delegated", Some(name)),
            Self::Quiet { name } => (quiet(Icon::Chat), "ended_without_post", Some(name)),
            Self::Failed { name } => (
                EventMark::Icon(Icon::ErrorCircle, theme::DANGER),
                "event_failed",
                Some(name),
            ),
            Self::UsageLimit { name, ref resume } => (
                EventMark::Icon(Icon::Warning, theme::WARN),
                if resume.is_some() {
                    "event_usage_limit_resume"
                } else {
                    "event_usage_limit"
                },
                Some(name),
            ),
            Self::Archived => (quiet(Icon::Archive), "event_channel_archived", None),
        };
        let mut template = l.t(key);
        if let Self::UsageLimit {
            resume: Some(time), ..
        } = self
        {
            template = template.replace("{time}", time);
        }
        EventRow {
            mark,
            parts: match name {
                Some(name) => EventRow::named(&template, name),
                None => vec![(template, false)],
            },
            danger: false,
            time,
            indent: true,
            fold: None,
        }
    }
}

/// 投稿の下に出す、作業の終わり方の行。失敗と利用枠の上限には、起きた時刻を付けます。
pub(super) fn work_end_row<'a>(
    l: &L10n,
    name: &'a str,
    end: crate::channel::WorkEnd,
    now: u64,
) -> EventRow<'a> {
    use crate::channel::WorkEnd;
    match end {
        WorkEnd::Quiet => ChannelEvent::Quiet { name }.row(l, None),
        WorkEnd::Failed { at } => ChannelEvent::Failed { name }.row(l, Some(post_clock(at, now))),
        WorkEnd::UsageLimit { at, resume_at } => {
            let resume = resume_at.map(|at| post_clock(at, now));
            ChannelEvent::UsageLimit { name, resume }.row(l, Some(post_clock(at, now)))
        }
    }
}

/// システムの知らせの印と色（EventRow の表）。
pub(super) fn notice_mark(kind: NoticeKind) -> (Icon, Color32, bool) {
    match kind {
        NoticeKind::Error | NoticeKind::Cancelled => (Icon::ErrorCircle, theme::DANGER, true),
        NoticeKind::ScheduleMissed | NoticeKind::Interrupted | NoticeKind::UsageLimit => {
            (Icon::Warning, theme::WARN, false)
        }
        NoticeKind::Compacted => (Icon::Compress, theme::TEXT_SECONDARY, false),
        NoticeKind::UpdatePaused => (Icon::Download, theme::TEXT_SECONDARY, false),
        NoticeKind::PlanApproved => (Icon::Checklist, theme::TEXT_SECONDARY, false),
        NoticeKind::QuestionDismissed => (Icon::Question, theme::TEXT_SECONDARY, false),
        NoticeKind::Info => (Icon::InfoCircle, theme::TEXT_SECONDARY, false),
    }
}

/// 出来事の行（最小 28）。文は 15 `TEXT_SECONDARY`、名前は `TEXT_PRIMARY`、時刻は 12 で文の後ろ。
pub(super) fn event_row(ui: &mut Ui, row: &EventRow) {
    let color = if row.danger {
        theme::DANGER
    } else {
        theme::TEXT_SECONDARY
    };
    let mut job = LayoutJob::default();
    let format = |role: TextRole, color: Color32| egui::text::TextFormat {
        font_id: role.font(),
        color,
        line_height: Some(TextRole::Body.line_height()),
        valign: Align::Center,
        ..Default::default()
    };
    for (part, name) in &row.parts {
        let part_color = if *name && !row.danger {
            theme::TEXT_PRIMARY
        } else {
            color
        };
        job.append(part, 0.0, format(TextRole::Body, part_color));
    }
    // 文の後ろに続ける形と、次の行に置く形。
    let mut below = job.clone();
    if let Some(time) = &row.time {
        let format = format(TextRole::Caption, theme::TEXT_SECONDARY);
        job.append(time, tokens::SP_8, format.clone());
        below.append(&format!("\n{time}"), 0.0, format);
    }
    let (left, slot) = if row.indent {
        // 投稿の行と同じく、アバターの列（36）の真ん中に印を置き、本文の位置（左 64）から字を始める。
        (tokens::SP_16, tokens::AV_36)
    } else {
        (0.0, tokens::AV_20)
    };
    Frame::new()
        .inner_margin(Margin {
            left: left as i8,
            right: left as i8,
            top: 0,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_12;
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(slot, tokens::ROW_SM), Sense::hover());
                let center = rect.center();
                match &row.mark {
                    EventMark::Icon(icon, color) => {
                        icon.paint(ui, center, IconSize::Medium, *color)
                    }
                    EventMark::Spinner => status_ui::paint_spinner(ui, center, SpinnerSize::Medium),
                    EventMark::Avatar(paint) => paint(
                        ui,
                        Rect::from_center_size(center, Vec2::splat(tokens::AV_20)),
                    ),
                }
                ui.vertical(|ui| {
                    ui.add_space(tokens::SP_4);
                    match row.fold {
                        None => {
                            // 後ろの説明が同じ行に入りきらないなら、途中で折り返さず丸ごと次の行に置く。
                            let width = ui.available_width();
                            let one_line = ui.painter().layout_job(job.clone()).size().x;
                            let mut job = if row.time.is_some() && one_line > width {
                                below
                            } else {
                                job
                            };
                            job.wrap.max_width = width;
                            ui.add(Prose::new(job));
                        }
                        Some(open) => {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = tokens::SP_4;
                                let chevron = IconSize::Small.px();
                                job.wrap.max_width = ui.available_width() - chevron - tokens::SP_4;
                                ui.add(Prose::new(job).selectable(false));
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(chevron, TextRole::Body.line_height()),
                                    Sense::hover(),
                                );
                                let icon = if open {
                                    Icon::ChevronDown
                                } else {
                                    Icon::ChevronRight
                                };
                                icon.paint(
                                    ui,
                                    rect.center(),
                                    IconSize::Small,
                                    theme::TEXT_SECONDARY,
                                );
                            });
                        }
                    }
                    ui.add_space(tokens::SP_4);
                });
            });
        });
}

/// `stoppable_event_row` の右端のボタン。
pub(super) enum StopButton<'a> {
    /// 停止する。`tip` はツールチップ。
    Stop { tip: &'a str },
    /// 停止を待たずに、すぐ止める。最初の停止と見分けられるよう文字で出す。
    Force { label: &'a str, tip: &'a str },
}

/// `event_row` の右端に停止のボタンを置いた行。押されたら真を返します。
pub(super) fn stoppable_event_row(ui: &mut Ui, row: &EventRow, stop: &StopButton) -> bool {
    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_8;
        let clicked = match stop {
            StopButton::Stop { tip } => {
                icon_button(ui, Icon::Stop, ButtonStyle::Stop, tip, true).clicked()
            }
            StopButton::Force { label, tip } => Button::new(Icon::Stop, label, ButtonTone::Quiet)
                .small()
                .show(ui)
                .tip(*tip)
                .clicked(),
        };
        ui.vertical(|ui| event_row(ui, row));
        clicked
    })
    .inner
}

// ==================== 考えと補足の行（EventRow を畳める形に広げたもの） ====================

/// 補足の行の印と色（EventRow の表）。
pub(super) fn aside_mark(kind: AsideKind) -> (Icon, Color32) {
    match kind {
        AsideKind::Warning | AsideKind::Fallback | AsideKind::HookFailed => {
            (Icon::Warning, theme::WARN)
        }
        AsideKind::Retry => (Icon::Reload, theme::TEXT_SECONDARY),
        AsideKind::Hook | AsideKind::HookUnknown | AsideKind::Command => {
            (Icon::Terminal, theme::TEXT_SECONDARY)
        }
        AsideKind::Unknown | AsideKind::SkillDropped => (Icon::InfoCircle, theme::TEXT_SECONDARY),
        AsideKind::Remote => (Icon::Phone, theme::TEXT_SECONDARY),
        AsideKind::Server => (Icon::Power, theme::TEXT_SECONDARY),
    }
}

/// 補足の行の見出し（「警告: …」「hooks: PreToolUse:Bash」など）。
pub(super) fn aside_title(l: &L10n, aside: &Aside) -> String {
    // 名前の無い出来事でも、見出しが「警告: 」で切れないようにする。tanacode-ex が出す行は、文言の鍵を今の言葉で引く
    // （言語を変えても、その言語で出す）。
    let name = if let Some(key) = aside.key {
        l.t(key)
    } else if aside.name.is_empty() {
        l.t("aside_no_name")
    } else {
        aside.name.clone()
    };
    l.t(aside.kind.label_key()).replace("{name}", &name)
}

/// 畳める出来事の行。押されたら真を返します。中身は開いているときだけ `body` で描きます。
fn fold_row(
    ui: &mut Ui,
    l: &L10n,
    (mark, title, open): (EventMark, String, bool),
    body: Option<impl FnOnce(&mut Ui)>,
) -> bool {
    let foldable = body.is_some();
    let row = EventRow {
        mark,
        parts: vec![(title, false)],
        danger: false,
        time: None,
        indent: false,
        fold: foldable.then_some(open),
    };
    let mut clicked = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let response = ui.scope(|ui| event_row(ui, &row)).response;
        if foldable {
            let response = response
                .interact(Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .tip(l.t(if open { "close_detail" } else { "open_detail" }));
            clicked = response.clicked();
            if clicked {
                crate::jump_latest::toggled(ui, response.rect);
            }
        }
        if open && let Some(body) = body {
            // 中身は文の位置（印 20 と間 12 の右）にそろえる。
            Frame::new()
                .inner_margin(Margin {
                    left: (tokens::AV_20 + tokens::SP_12) as i8,
                    right: 0,
                    top: 0,
                    bottom: tokens::SP_4 as i8,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    body(ui);
                });
        }
    });
    clicked
}

/// エージェントの考え（thinking）の行。既定で畳み、押すと考えの全文を開きます。`live` は書いている途中。
/// 押されたら真を返します。
pub(super) fn thinking_row(ui: &mut Ui, l: &L10n, text: &str, open: bool, live: bool) -> bool {
    let title = l.t(if live {
        "thinking_live"
    } else {
        "thinking_done"
    });
    let mark = if live {
        EventMark::Spinner
    } else {
        EventMark::Icon(Icon::Chat, theme::TEXT_SECONDARY)
    };
    let body = (!text.trim().is_empty()).then_some(|ui: &mut Ui| {
        ui.add(Prose::new(
            RichText::new(text.trim())
                .font(TextRole::Body.font())
                .color(theme::TEXT_SECONDARY),
        ));
    });
    fold_row(ui, l, (mark, title, open), body)
}

/// 補足の行（警告・hooks の結果・知らない出来事など）。既定で畳み、中身があれば押すと開きます。
/// 押されたら真を返します。
pub(super) fn aside_row(ui: &mut Ui, l: &L10n, aside: &Aside, open: bool) -> bool {
    let (icon, color) = aside_mark(aside.kind);
    let title = aside_title(l, aside);
    let body = aside.has_detail().then_some(|ui: &mut Ui| {
        code_block(ui, &aside.detail, theme::TEXT_PRIMARY);
    });
    fold_row(ui, l, (EventMark::Icon(icon, color), title, open), body)
}

/// 日付が変わる所の区切り（12`TEXT_SECONDARY`、左右に線 `BORDER_SUBTLE`）。
pub(super) fn day_divider(ui: &mut Ui, label: &str) {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Sense::hover(),
    );
    // 線と文字は絵として描くので、読み上げには文字の役と名前を渡す。
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, label));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        TextRole::Caption.font(),
        theme::TEXT_SECONDARY,
    );
    let half = galley.size().x / 2.0 + tokens::SP_12;
    let center = rect.center();
    let stroke = Stroke::new(1.0, theme::BORDER_SUBTLE);
    let inner = rect.shrink2(Vec2::new(tokens::SP_16, 0.0));
    ui.painter()
        .hline(inner.left()..=(center.x - half), center.y, stroke);
    ui.painter()
        .hline((center.x + half)..=inner.right(), center.y, stroke);
    ui.painter()
        .galley(center - galley.size() / 2.0, galley, theme::TEXT_SECONDARY);
}

/// 「ここから未読」の区切り（高さ 28）。線と文字を `BLUE`（未読の色）にし、文字の左右に線を引きます
/// （日付の区切りと同じ形。色だけでなく文字でも未読と分かる）。置いた所の四角を返します（開いたときに
/// ここまでスクロールするため）。
pub(super) fn unread_divider(ui: &mut Ui, label: &str) -> egui::Rect {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Sense::hover(),
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, label));
    if !ui.is_rect_visible(rect) {
        return rect;
    }
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), TextRole::Caption.font(), theme::BLUE);
    let half = galley.size().x / 2.0 + tokens::SP_12;
    let center = rect.center();
    let stroke = Stroke::new(1.0, theme::BLUE);
    let inner = rect.shrink2(Vec2::new(tokens::SP_16, 0.0));
    ui.painter()
        .hline(inner.left()..=(center.x - half), center.y, stroke);
    ui.painter()
        .hline((center.x + half)..=inner.right(), center.y, stroke);
    ui.painter()
        .galley(center - galley.size() / 2.0, galley, theme::BLUE);
    rect
}

/// 日付の区切りと、投稿の時刻のツールチップに使う日付（「12月3日（水）」・"Wed, Dec 3"）。
/// 今年でなければ年も付けます。
pub(super) fn date_label(l: &L10n, secs: u64, now: u64) -> String {
    let (year, month, day, ..) = local_parts(secs);
    let (this_year, ..) = local_parts(now);
    let weekday = l.t(&format!("weekday_{}", weekday_of(year, month, day)));
    let key = if year == this_year {
        "date_short"
    } else {
        "date_long"
    };
    l.t(key)
        .replace("{y}", &year.to_string())
        .replace("{m}", &month.to_string())
        .replace("{mon}", &l.t(&format!("month_{month}")))
        .replace("{d}", &day.to_string())
        .replace("{w}", &weekday)
}

/// 曜日（0 = 日曜）。日付から数えます（Howard Hinnant の days_from_civil）。
pub(super) fn weekday_of(year: i64, month: u32, day: u32) -> u32 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    // 1970-01-01 は木曜（4）。
    (days + 4).rem_euclid(7) as u32
}

thread_local! {
    /// 時刻ごとの手元の日付（`local_day`）。
    static DAYS: std::cell::RefCell<std::collections::HashMap<u64, (i64, u32, u32)>> =
        Default::default();
    /// 日付を覚えたときの時間帯の目印（`timezone_marker`）。
    static DAYS_ZONE: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// 時間帯（タイムゾーン）が変わっていたら、覚えた日付を捨てます（描くたびに 1 回呼ぶ）。
pub(super) fn forget_days_if_timezone_changed() {
    let zone = timezone_marker();
    if DAYS_ZONE.with(|known| known.replace(Some(zone))) != Some(zone) {
        DAYS.with(|days| days.borrow_mut().clear());
    }
}

/// 手元の日付（年・月・日）。日付の区切りを入れるかの判定に使います。
pub(super) fn local_day(secs: u64) -> (i64, u32, u32) {
    // 一覧は描くたびに全部の投稿の日付を比べるので、時刻ごとに覚える（手元の時刻への直しは 1 回だけ）。
    // 時刻の数は投稿の数ほどなので、増えすぎたら忘れて覚え直す。時間帯が変わったら捨てる
    // （`forget_days_if_timezone_changed`）。
    const LIMIT: usize = 200_000;
    DAYS.with(|days| {
        if let Some(day) = days.borrow().get(&secs) {
            return *day;
        }
        let (year, month, day, ..) = local_parts(secs);
        let mut days = days.borrow_mut();
        if days.len() >= LIMIT {
            days.clear();
        }
        days.insert(secs, (year, month, day));
        (year, month, day)
    })
}

// ==================== AgentTurn ====================

/// 人の発言: 地 `BG_SURFACE`・`R_MD`・内側 8×12・`chat` 15/22。幅いっぱい。`quote` は、文の上に引用の箱を描く口。
pub(super) fn user_turn(
    ui: &mut Ui,
    value: &str,
    mention: Option<markdown::MentionOf>,
    quote: impl FnOnce(&mut Ui),
) -> Option<markdown::Click> {
    Frame::new()
        .fill(theme::BG_SURFACE)
        .corner_radius(tokens::radius(tokens::R_MD))
        .inner_margin(Margin::symmetric(tokens::SP_12 as i8, tokens::SP_8 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                // 右に、引用のボタンの場所をいつも空けておく（出入りで折り返しが変わらない）。
                ui.set_max_width(entry_quote::text_width(ui));
                ui.spacing_mut().item_spacing.y = tokens::SP_8;
                quote(ui);
                markdown::plain_view(ui, chat_job(value, theme::TEXT_PRIMARY), mention)
            })
            .inner
        })
        .inner
}

/// `chat` 15/22 の字。
fn chat_job(value: &str, color: Color32) -> LayoutJob {
    LayoutJob::single_section(
        value.to_owned(),
        egui::text::TextFormat {
            font_id: TextRole::Chat.font(),
            color,
            line_height: Some(TextRole::Chat.line_height()),
            ..Default::default()
        },
    )
}

/// 翻訳の操作の様子（返事の見出しの右・投稿の本文の下に出す）。
pub(super) struct TranslateMark<'a> {
    /// 自動で訳すか（設定）。
    pub auto: bool,
    pub state: Option<&'a crate::translate::State>,
    /// 自動で訳したものを、「原文を見る」で原文に戻しているか。
    pub original: bool,
}

/// 翻訳の操作で押されたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TranslateClick {
    /// ボタンで訳す（訳を開く・閉じる）。
    Toggle,
    /// 自動で訳したものの「原文を見る」「訳を見る」。
    Original,
    /// 訳せなかったものを訳し直す。
    Retry,
}

impl TranslateMark<'_> {
    /// その本文の翻訳の様子。
    pub(super) fn of<'a>(
        translations: &'a crate::translate::Translations,
        text: &str,
    ) -> TranslateMark<'a> {
        TranslateMark {
            auto: translations.auto(),
            state: translations.state(text),
            original: translations.showing_original(text),
        }
    }
}

/// 押された翻訳の操作を、訳文の様子に当てます。
pub(super) fn apply_translate_click(
    translations: &mut crate::translate::Translations,
    text: &str,
    click: TranslateClick,
    ctx: &egui::Context,
) {
    match click {
        TranslateClick::Toggle => translations.toggle(text, ctx),
        TranslateClick::Original => translations.toggle_original(text),
        TranslateClick::Retry => translations.retry(text, ctx),
    }
}

/// 返事の見出し（高さ 24）: エージェントの印（ひし形 8）· 12 `TEXT_SECONDARY` で「Claude Code · モデル」。
/// 右に翻訳の操作（`translate` があるときだけ。`translate_controls`）。押されたらそれを返します。
pub(super) fn reply_head(
    ui: &mut Ui,
    l: &L10n,
    label: &str,
    translate: Option<&TranslateMark>,
) -> Option<TranslateClick> {
    let mut clicked = None;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), tokens::CTL_SM),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_8;
            fx::agent_mark(ui, false);
            ui.add(text(TextRole::Caption, label, theme::TEXT_SECONDARY));
            if let Some(mark) = translate {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    clicked = translate_controls(ui, l, mark);
                });
            }
        },
    );
    clicked
}

/// 翻訳の操作（高さ 20）。
/// - ボタンで訳すとき: 「日本語訳」の控えめのボタン（開いている間は選んでいる色）。
/// - 自動で訳すとき: 訳している間はぐるぐる 14、訳したら Translate の印の付いた「原文を見る」（訳を出している間は
///   選んでいる色）・「訳を見る」、訳せなかったら「訳し直す」（わけはツールチップ）。日本語の文と分かったものには何も出さない。
pub(super) fn translate_controls(
    ui: &mut Ui,
    l: &L10n,
    mark: &TranslateMark,
) -> Option<TranslateClick> {
    use crate::translate::{Error, Outcome, State};
    if !mark.auto {
        return translate_button(ui, l, mark.state).then_some(TranslateClick::Toggle);
    }
    match mark.state {
        None | Some(State::Loading) => {
            ui.allocate_ui_with_layout(
                Vec2::new(IconSize::Small.px(), tokens::CTL_SM),
                Layout::left_to_right(Align::Center),
                |ui| status_ui::spinner(ui, SpinnerSize::Small),
            )
            .inner
            .tip(l.t("translate_loading"));
            None
        }
        Some(State::Open(_)) => {
            let label = if mark.original {
                l.t("translate_show_translation")
            } else {
                l.t("translate_show_original")
            };
            let response = Button::new(Icon::Translate, &label, ButtonTone::Quiet)
                .small()
                .show(ui)
                .tip(l.t("translate_auto_tip"));
            if !mark.original {
                selected_outline(ui, response.rect);
            }
            response.clicked().then_some(TranslateClick::Original)
        }
        Some(State::Failed(Outcome::Failed {
            error: Error::SameLanguage,
            ..
        }))
        | Some(State::Failed(Outcome::Done { .. })) => None,
        Some(State::Failed(outcome)) => {
            let reason = failure_reason(l, outcome).unwrap_or_default();
            let tip = format!("{reason}\n{}", l.t("translate_retry_tip"));
            Button::new(Icon::Translate, &l.t("translate_retry"), ButtonTone::Quiet)
                .small()
                .show(ui)
                .tip(tip)
                .clicked()
                .then_some(TranslateClick::Retry)
        }
    }
}

/// 選んでいる操作の枠（`IDE_A40`。選択状態は紫）。
fn selected_outline(ui: &Ui, rect: Rect) {
    ui.painter().rect_stroke(
        rect,
        tokens::radius(tokens::R_XS),
        Stroke::new(1.0, tokens::IDE_A40),
        egui::StrokeKind::Inside,
    );
}

/// 返事の「日本語訳」の控えめのボタン（高さ 24）。訳している間は押せず、開いている間は選んでいる色。
fn translate_button(ui: &mut Ui, l: &L10n, state: Option<&crate::translate::State>) -> bool {
    use crate::translate::State;
    let loading = matches!(state, Some(State::Loading));
    let open = matches!(state, Some(State::Open(_)));
    let label = l.t("translate_label");
    let response = ui
        .add_enabled_ui(!loading, |ui| {
            Button::new(Icon::Translate, &label, ButtonTone::Quiet)
                .small()
                .show(ui)
        })
        .inner
        .tip(l.t("translate_tip"));
    if open {
        selected_outline(ui, response.rect);
    }
    response.clicked()
}

/// 本文を出します。自動で訳した訳があれば本文の代わりに訳を、ボタンで訳したものは本文の下に訳の欄を出します。
/// `offers` が真（訳す対象・書き終わっている）で自動で訳すときは、画面に出たときに裏で訳し始めます。
/// 本文（か訳）のリンクを押したら、それを返します。
pub(super) fn translatable_body(
    ui: &mut Ui,
    l: &L10n,
    body: &str,
    size: f32,
    options: &markdown::Options,
    (translations, offers): (&std::cell::RefCell<crate::translate::Translations>, bool),
) -> Option<markdown::Click> {
    use crate::translate::Shown;
    let (mut clicked, visible) = {
        let translations = translations.borrow();
        let shown = if offers {
            translations.shown(body)
        } else {
            Shown::Original
        };
        let text = match shown {
            Shown::Translated(translated) => translated,
            Shown::Original => body,
        };
        let top = ui.cursor().top();
        let clicked = markdown::show_with(ui, text, size, options);
        let rect = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
        if matches!(shown, Shown::Translated(_)) {
            picked::watch_translated(ui, rect);
        }
        (clicked, ui.is_rect_visible(rect))
    };
    if !offers {
        return clicked;
    }
    let mut translations = translations.borrow_mut();
    if translations.auto() {
        if visible {
            translations.request(body, ui.ctx());
        }
    } else if let Some(state) = translations.state(body) {
        ui.add_space(tokens::SP_8 - tokens::SP_4);
        let top = ui.cursor().top();
        if let Some(click) = translation_panel(ui, l, state, options) {
            clicked = Some(click);
        }
        let rect = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
        picked::watch_translated(ui, rect);
    }
    clicked
}

/// 訳せなかったわけ（日本語の文だったときは無し）。
pub(super) fn failure_reason(l: &L10n, outcome: &crate::translate::Outcome) -> Option<String> {
    use crate::translate::{Error, Outcome};
    let Outcome::Failed {
        error,
        source,
        message,
    } = outcome
    else {
        return None;
    };
    let language = source.as_deref().map_or_else(
        || l.t("translate_source_language"),
        crate::translate::language_name,
    );
    Some(match error {
        Error::SameLanguage => l.t("translate_same_language"),
        Error::NotInstalled => l
            .t("translate_not_installed")
            .replace("{language}", &language),
        Error::Unsupported if source.is_some() => l
            .t("translate_unsupported")
            .replace("{language}", &language),
        Error::Unsupported => l.t("translate_undetected"),
        Error::Failed => l.t("translate_failed").replace(
            "{reason}",
            &message
                .clone()
                .unwrap_or_else(|| l.t("translate_unknown_reason")),
        ),
    })
}

/// 返事の下の訳: 上に線 `BORDER_STRONG`・上 8。見出し「Translate 14＋日本語訳」12 のあと本文 15。
/// 訳文のリンクを押したら、それを返します。
pub(super) fn translation_panel(
    ui: &mut Ui,
    l: &L10n,
    state: &crate::translate::State,
    options: &markdown::Options,
) -> Option<markdown::Click> {
    use crate::translate::{Error, Outcome, State};
    let mut clicked = None;
    if matches!(state, State::Failed(Outcome::Done { .. })) {
        return None;
    }
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, theme::BORDER_STRONG),
    );
    ui.add_space(tokens::SP_8);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = tokens::SP_4;
        match state {
            State::Open(translated) => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_4;
                    Icon::Translate.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                    ui.add(text(
                        TextRole::Caption,
                        l.t("translate_label"),
                        theme::TEXT_SECONDARY,
                    ));
                });
                clicked = markdown::show_with(ui, translated, TextRole::Body.size(), options);
            }
            State::Loading => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_8;
                    spinner_14(ui);
                    ui.add(text(
                        TextRole::Label,
                        l.t("translate_loading"),
                        theme::TEXT_SECONDARY,
                    ));
                });
            }
            State::Failed(outcome @ Outcome::Failed { error, .. }) => {
                let reason = failure_reason(l, outcome).unwrap_or_default();
                ui.add(Prose::new(
                    RichText::new(reason)
                        .font(TextRole::Label.font())
                        .color(theme::DANGER),
                ));
                if *error == Error::NotInstalled
                    && text_button(
                        ui,
                        Icon::Settings,
                        &l.t("translate_open_settings"),
                        ButtonTone::Normal,
                    )
                    .clicked()
                {
                    crate::translate::open_language_settings();
                }
            }
            State::Failed(Outcome::Done { .. }) => {}
        }
    });
    clicked
}

/// 作業中の行（28）: ぐるぐる 18 → 流れる「作業中…」15 → 等幅 12「モデル · 段階 · トークン · 経過」→ 右に「Esc で中断」。
pub(super) fn working_row(ui: &mut Ui, l: &L10n, detail: &str) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_8;
            spinner_14(ui);
            fx::flow_text(ui, &l.t("working"), TextRole::Body.size());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(text(
                    TextRole::Caption,
                    l.t("working_esc"),
                    theme::TEXT_SECONDARY,
                ));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(text(TextRole::MonoSmall, detail, theme::TEXT_SECONDARY).truncate());
                });
            });
        },
    );
}

/// 止めている行（28）: 止めるのアイコン 18 `WARN` → 「止めています…」`WARN` → 右に「もう一度止めると、すぐ止めます」。
pub(super) fn stopping_row(ui: &mut Ui, l: &L10n) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_8;
            Icon::Stop.show(ui, IconSize::Medium, theme::WARN);
            ui.add(text(TextRole::Body, l.t("agent_stopping"), theme::WARN));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(text(
                    TextRole::Caption,
                    l.t("stopping_hint"),
                    theme::TEXT_SECONDARY,
                ));
            });
        },
    );
}

/// 待機の行（28）: 脈打つ点 → 「ブラウザの操作待ち」`WARN`。
pub(super) fn waiting_row(ui: &mut Ui, label: &str) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), tokens::ROW_SM),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_8;
            let (slot, _) =
                ui.allocate_exact_size(Vec2::splat(IconSize::Medium.px()), Sense::hover());
            fx::paint_pulse(ui, slot.center(), tokens::SP_8, theme::WARN);
            ui.add(text(TextRole::Body, label, theme::WARN));
        },
    );
}

// ==================== Post ====================

/// 投稿の書き手の見分け（名前の右のタグ）。人は名前だけ。
#[derive(Clone, Default)]
pub(super) struct AuthorTag {
    /// チャンネルマスター（`IDE` のタグ「王冠＋マスター」。Indicator のタグ）。
    pub master: bool,
    /// エージェントの接続のアイコンと「Claude Code · モデル」（乗せると出す）。
    pub connection: Option<(Icon, String)>,
    /// 古いアーカイブとして消したエージェントで、同じ名前のエージェントが今いる（「退出」の印で見分ける）。
    pub departed: bool,
}

/// 名前の右のタグ。マスターは `IDE` の枠のタグ「王冠＋マスター」、エージェントは接続のアイコン 14 だけ。
/// `clock` は続けて置く時刻の幅。タグと時刻が入らない狭い列では、マスターは王冠だけにする（説明は乗せると出る）。
fn author_tags(ui: &mut Ui, l: &L10n, tag: &AuthorTag, clock: f32) {
    if tag.master {
        let label = l.t("post_master_tag");
        let icon = IconSize::Small.px();
        let gap = ui.spacing().item_spacing.x;
        let wide =
            icon + tokens::SP_4 * 3.0 + 2.0 + text_width(ui, &label, TextRole::CaptionStrong);
        if wide + gap + icon + gap + clock > ui.available_width() {
            Icon::Crown.show(ui, IconSize::Small, theme::IDE).tip(label);
        } else {
            status_ui::tag(ui, Some(Icon::Crown), &label, status_ui::TagTone::Master);
        }
    }
    if let Some((icon, label)) = &tag.connection {
        icon.show(ui, IconSize::Small, theme::TEXT_SECONDARY)
            .tip(label);
    }
    // 消えたエージェントと同じ名前の新しいエージェントがいるとき、消えた方に「退出」の印（Logout 14）を付ける。
    if tag.departed {
        Icon::Logout
            .show(ui, IconSize::Small, theme::TEXT_TERTIARY)
            .tip(l.t("post_departed_tag"));
    }
}

/// 1 件の投稿を、Slack のような 1 行で描きます。
///
/// 左にアバター（36）、右に「名前・タグ・時刻」（22）と本文（Markdown）、その下に間 8 で 画像 → カード →
/// スタンプのチップ → スレッドのまとめ。あなたへのメンションを含む行は地 `MENTION_A05`。乗せると地 `BG_HOVER` に
/// なり、右上に操作の帯（スタンプを付ける・スレッドで返信・その他）が出ます。投稿せずに終えたエージェントは、
/// 投稿の下に出来事の行で出します。
/// `translations` は投稿の翻訳（日本語でない投稿に翻訳の操作を本文の下に出す。自動で訳すときは訳を本文の代わりに出す）。
pub(super) fn post_row(
    ui: &mut Ui,
    view: &PostsView,
    row: &PostRow,
    translations: &std::cell::RefCell<crate::translate::Translations>,
) -> Option<PostAction> {
    let post = row.post;
    let l = view.l;
    let mut action = None;
    let deleted = post.deleted();
    // 削除済みはアバターと名前を出さず、続きの行と同じ詰め方にする。
    let continued = row.continued || deleted;
    let mentions_me = !deleted && post.mentions.contains(&Member::User);
    let background = ui.painter().add(egui::Shape::Noop);
    let flash = ui.painter().add(egui::Shape::Noop);
    let vertical = if continued {
        tokens::SP_2
    } else {
        tokens::SP_8
    };
    markdown::watch_spots(ui);
    let mut gutter = Rect::NOTHING;
    // スレッドのまとめの所（右クリックは、まとめ自身のメニューが受ける）。
    let mut summary = Rect::NOTHING;
    let inner = ui.push_id(("post", &post.id), |ui| {
        Frame::new()
            .inner_margin(Margin::symmetric(tokens::SP_16 as i8, vertical as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_12;
                    let height = if continued {
                        TextRole::Chat.line_height()
                    } else {
                        tokens::AV_36
                    };
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(tokens::AV_36, height), Sense::hover());
                    gutter = rect;
                    if !continued {
                        (view.avatar)(ui, rect, &post.author);
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = tokens::SP_8;
                        if !continued {
                            post_name_row(ui, view, row);
                            // 名前と本文は 1 つのまとまりなので、間を空けない。
                            ui.add_space(-ui.spacing().item_spacing.y);
                        }
                        // 引用した投稿の箱は、名前と本文の間に置く（本文を直している間も残す）。
                        if !deleted && let Some(quote) = (view.quote)(post) {
                            ui.add_space(tokens::SP_4);
                            if quote::quote_box(ui, l, &quote, view.avatar) {
                                action = post
                                    .quote
                                    .as_ref()
                                    .map(|quote| PostAction::OpenQuoted(quote.post.clone()));
                            }
                            ui.add_space(tokens::SP_4 - ui.spacing().item_spacing.y);
                        }
                        if deleted {
                            ui.allocate_ui_with_layout(
                                Vec2::new(ui.available_width(), TextRole::Chat.line_height()),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = tokens::SP_8;
                                    Icon::Trash.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                                    ui.add(wrapped(
                                        TextRole::Body,
                                        l.t("post_deleted"),
                                        theme::TEXT_SECONDARY,
                                    ));
                                },
                            );
                        } else if view.editing == Some(post.id.as_str()) {
                            if let Some(chosen) = post_editor(ui, view, post) {
                                action = Some(chosen);
                            }
                        } else {
                            let copy = l.t("code_copy");
                            // 自分へのメンションの地は、投稿のメンションの記録（`post.mentions`）に自分が
                            // あるときだけ敷く。本文のどの `@名前` かは、自分の名前と前の名前で探す。
                            let past_me = if mentions_me {
                                past_names_in(post, view.past_me, view.name_of)
                            } else {
                                Vec::new()
                            };
                            let mention = |name: &str, rest: &str| (view.mention)(post, name, rest);
                            let files = (view.files)(post);
                            let options = markdown::Options {
                                files: Some(&files),
                                copy: Some(&copy),
                                mention: Some(&mention),
                                me: mentions_me.then_some(markdown::Me {
                                    name: view.me,
                                    past: &past_me,
                                }),
                                ..markdown::Options::default()
                            };
                            let offers = translations.borrow_mut().offers(&post.text);
                            let top = ui.cursor().top();
                            match translatable_body(
                                ui,
                                l,
                                &post.text,
                                TextRole::Chat.size(),
                                &options,
                                (translations, offers),
                            ) {
                                Some(markdown::Click::Mention(agent)) => {
                                    action = Some(PostAction::OpenAgent(agent));
                                }
                                Some(markdown::Click::File(path, line)) => {
                                    action = Some(PostAction::OpenFile(path, line));
                                }
                                Some(markdown::Click::Run(_)) | None => {}
                            }
                            // 見えている投稿のパスだけを、裏で確かめる（高さを測るだけの行・画面の外の行は頼まない）。
                            let body = Rect::from_x_y_ranges(
                                ui.max_rect().x_range(),
                                top..=ui.cursor().top(),
                            );
                            if ui.is_rect_visible(body) {
                                files.seen(ui.ctx());
                            }
                            if offers {
                                post_translate_row(ui, l, &post.text, translations);
                            }
                            if post.edited_at.is_some() {
                                ui.add(text(
                                    TextRole::Caption,
                                    l.t("post_edited"),
                                    theme::TEXT_SECONDARY,
                                ));
                            }
                            if let Some(chosen) = post_attachments(ui, view, post) {
                                action = Some(chosen);
                            }
                            if post.card.is_some()
                                && let Some(chosen) = (view.card)(ui, post)
                            {
                                action = Some(chosen);
                            }
                            if let Some(chosen) = reaction_chips(ui, view, post) {
                                action = Some(chosen);
                            }
                        }
                        let top = ui.cursor().min;
                        if let Some(thread) = row.thread.as_ref().filter(|thread| thread.count > 0)
                        {
                            if let Some(chosen) = thread_summary(ui, view, &post.id, thread) {
                                action = Some(chosen);
                            }
                            summary = Rect::from_min_max(top, ui.min_rect().max);
                        }
                    });
                });
            })
            .response
    });
    let links = markdown::take_spots(ui);
    let rect = inner.inner.rect;
    picked::watch(ui, rect, || picked::Owner::Post(view.spot(post)));
    // 飛んで来た投稿は、着いてから少しの間、地を紫に光らせる。
    if let Some((_, strength)) = view.flash.filter(|(id, _)| *id == post.id) {
        let color = tokens::IDE_A16.gamma_multiply(strength);
        let shape = egui::Shape::rect_filled(rect, CornerRadius::ZERO, color);
        ui.painter().set(flash, shape);
    }
    // 投稿せずに終えた・失敗した・利用枠の上限で停止した作業は、投稿の下に出来事の行で出す。
    for ((name, end, refused), mark) in row.quiet.iter().zip(&post.quiet) {
        event_row(ui, &work_end_row(l, name, *end, view.now));
        if matches!(end, crate::channel::WorkEnd::Failed { .. }) {
            ui.horizontal(|ui| {
                // 上の行の文の頭にそろえる。
                ui.add_space(tokens::SP_16 + tokens::AV_36 + tokens::SP_12);
                let again = Button::new(Icon::Reload, &l.t("ask_again"), ButtonTone::Quiet)
                    .small()
                    .show(ui);
                if again.clicked() {
                    action = Some(PostAction::AskAgain {
                        post: post.id.clone(),
                        agent: mark.agent.clone(),
                    });
                }
            });
            if let Some(refused) = refused {
                Frame::new()
                    .inner_margin(Margin {
                        left: (tokens::SP_16 + tokens::AV_36 + tokens::SP_12) as i8,
                        right: tokens::SP_16 as i8,
                        ..Margin::ZERO
                    })
                    .show(ui, |ui| {
                        ui.add(Prose::new(
                            RichText::new(refused)
                                .font(TextRole::Label.font())
                                .color(theme::DANGER),
                        ));
                    });
            }
        }
    }
    // Tab で行を選べるようにし、選んでいる間（帯のボタンに移っている間も）は帯を出す。
    let row_id = egui::Id::unique("post_focus").with(view.spot(post));
    let keyboard = if deleted {
        false
    } else {
        let response = ui.interact(rect, row_id, Sense::focusable_noninteractive());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::ListItem, true, format!("@{}", row.author))
        });
        if response.has_focus() {
            ui.painter().rect_stroke(
                rect,
                tokens::R_SM,
                Stroke::new(tokens::FOCUS_RING_WIDTH, tokens::FOCUS_RING),
                egui::StrokeKind::Inside,
            );
            if row.thread.is_some()
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
            {
                action = Some(PostAction::OpenThread(post.id.clone()));
            }
        }
        // キーを渡すフレームでも帯のボタンが受け取れるよう、直前の描画まで選んでいた行も含める。
        let pass = ui.ctx().cumulative_pass_nr();
        let kept = ui
            .data(|data| data.get_temp::<u64>(row_id))
            .is_some_and(|drawn| pass.saturating_sub(drawn) <= 1);
        response.has_focus() || kept
    };
    // 重なっているか: 帯の上なら帯の持ち主、そうでなければ行の上。メニューを開いている間も出し続ける。
    // スレッドの根は 2 つの列に並ぶので、どちらも列と組で覚える。
    // 覚えた帯は、直前のフレーム（か、このフレーム）に出していた物だけを使う（消えたあとの場所で、別の投稿を横取りしない）。
    let pass = ui.ctx().cumulative_pass_nr();
    let hovered: Option<(PostSpot, Rect)> = ui
        .data(|data| data.get_temp::<HoveredBar>(hovered_post_id()))
        .filter(|(_, _, drawn)| pass.saturating_sub(*drawn) <= 1)
        .map(|(spot, bar, _)| (spot, bar));
    let pointer = ui.ctx().pointer_hover_pos();
    let over_bar = hovered
        .as_ref()
        .filter(|(_, bar)| pointer.is_some_and(|pointer| bar.contains(pointer)));
    let menu_open = ui
        .data(|data| data.get_temp::<PostSpot>(open_post_menu_id()))
        .is_some_and(|spot| spot == view.spot(post));
    let pointed = menu_open
        || match over_bar {
            Some((spot, _)) => *spot == view.spot(post),
            None => ui.rect_contains_pointer(rect),
        };
    let editing = view.editing == Some(post.id.as_str());
    if !(pointed || keyboard) || deleted || editing {
        if mentions_me {
            ui.painter().set(
                background,
                egui::Shape::rect_filled(rect, CornerRadius::ZERO, tokens::MENTION_A05),
            );
        }
        // 帯を出したとき（`new_child`）と同じだけ番号を進める。後ろの投稿の部品の ID がずれると、選んだ字が消える。
        ui.skip_ahead_auto_ids(1);
        return action;
    }
    ui.painter().set(
        background,
        egui::Shape::rect_filled(rect, CornerRadius::ZERO, theme::BG_HOVER),
    );
    if row.continued {
        // まとめた投稿は、アバターの列に乗せたときだけ時刻を出す。
        ui.painter().text(
            Pos2::new(gutter.right(), gutter.center().y),
            egui::Align2::RIGHT_CENTER,
            post_clock(post.created_at, view.now),
            TextRole::MonoSmall.font(),
            theme::TEXT_SECONDARY,
        );
    }
    let height = tokens::CTL_SM + tokens::SP_4 + tokens::SP_2;
    // 高さ 30 は、名前の行（上の余白と合わせて 30）にちょうど収まり、本文にも上の投稿にも重ならない。続けて書いた投稿の
    // 1 行は 26 なので、上下に 2 ずつ（となりの投稿の余白の中まで）はみ出させる。
    let natural = if continued {
        rect.top() - tokens::SP_2
    } else {
        rect.top()
    };
    // 長い投稿を途中まで送っていても、見えている所の頭に出す（行の下の端は越えない）。
    let top = natural
        .max(ui.clip_rect().top() + tokens::SP_2)
        .min((rect.bottom() - height).max(natural));
    let band = Rect::from_x_y_ranges(rect.x_range(), top..=top + height);
    // 帯は本文の幅の中だけで動かす（アバターの列に出すと、左から入ったポインタの真下に出る）。
    let room = Rangef::new(gutter.right() + tokens::SP_12, rect.right() - tokens::SP_16);
    let buttons = if row.thread.is_some() { 4 } else { 3 };
    // 狭い列で押せる物を残せないときは、「…」だけにする（ほかのボタンのことは、そのメニューからできる）。
    // 窓を開いている間は、開いたときの形のまま。直前のフレームまで続けて出していた物だけを使う。
    let held = ui
        .data(|data| data.get_temp::<HeldBar>(held_bar_id()))
        .filter(|(spot, _, drawn)| *spot == view.spot(post) && pass.saturating_sub(*drawn) <= 1)
        .map(|(_, folded, _)| folded);
    let taken = pressable_in(ui, band, rect, &links);
    let (left, folded) = bar_place(room, buttons, &taken, held);
    let width = bar_width(if folded { 1 } else { buttons });
    let bar = Rect::from_min_size(Pos2::new(left, top), Vec2::new(width, height));
    let hovered: HoveredBar = (view.spot(post), bar, pass);
    // キーで出した帯は、ポインタの下の投稿の帯の場所を上書きしない。
    if pointed {
        ui.data_mut(|data| data.insert_temp(hovered_post_id(), hovered));
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bar)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let mut opened = false;
    // 浮く面: `BG_SURFACE`・`BORDER_STRONG`・`R_MD`・`SHADOW_FLOAT`・内側 2。
    Frame::new()
        .fill(theme::BG_SURFACE)
        .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
        .corner_radius(tokens::radius(tokens::R_MD))
        .shadow(tokens::SHADOW_FLOAT)
        .inner_margin(Margin::same(tokens::SP_2 as i8))
        .show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_2;
            if !folded {
                let label = l.t("add_reaction");
                let response = opener_button(ui, Icon::AddStamp, ButtonStyle::Bar, &label, true);
                let (chosen, open) = stamp_menu(&response, None, view, post);
                opened |= open;
                if chosen.is_some() {
                    action = chosen;
                }
                let label = quote_label(l, view, row);
                if icon_button(ui, Icon::Quote, ButtonStyle::Bar, &label, true).clicked() {
                    action = Some(PostAction::Quote(post.id.clone()));
                }
            }
            if !folded && row.thread.is_some() {
                let label = l.t("reply_in_thread");
                if icon_button(ui, Icon::Thread, ButtonStyle::Bar, &label, true).clicked() {
                    action = Some(PostAction::OpenThread(post.id.clone()));
                }
            }
            let label = l.t("more_actions");
            let response = opener_button(ui, Icon::More, ButtonStyle::Bar, &label, true);
            // 畳んだ帯のスタンプは、メニューの行から「…」の下に開く。
            let stamps = folded
                .then(|| egui::Id::unique("post_bar_stamps").with((view.column, post.id.as_str())));
            let menu = overlay::menu(&response, |ui| {
                if let Some(chosen) = post_menu_rows(ui, view, row, stamps) {
                    action = Some(chosen);
                }
            });
            opened |= menu.is_some();
            // 同じメニューを、行の上の右クリックでも開く（帯の上と、スレッドのまとめの上は除く）。メニューを開いている間は
            // ポインタがよそにあってもここに来るので、行の上かも見る。
            let asked = ui.rect_contains_pointer(rect)
                && ui.input(|input| {
                    input.pointer.secondary_clicked()
                        && input
                            .pointer
                            .interact_pos()
                            .is_some_and(|at| !bar.contains(at) && !summary.contains(at))
                })
                && over_bar.is_none();
            let id = egui::Id::unique("post_context").with(view.spot(post));
            let menu = overlay::context_menu_by_id(ui, id, asked, |ui| {
                if let Some(chosen) = post_menu_rows(ui, view, row, stamps) {
                    action = Some(chosen);
                }
            });
            opened |= menu.is_some();
            if let Some(id) = stamps {
                let (chosen, open) = stamp_menu(&response, Some(id), view, post);
                if chosen.is_some() {
                    action = chosen;
                }
                opened |= open || egui::Popup::is_id_open(ui.ctx(), id);
            }
            let (chosen, custom_open) = remind_custom(ui, &response, view, &post.id);
            if chosen.is_some() {
                action = chosen;
            }
            let id = remind_custom_id(view.column, &post.id);
            opened |= custom_open || egui::Popup::is_id_open(ui.ctx(), id);
        });
    // 行か帯のボタンにキーがあれば、次の描画でも帯を出しておく。
    let focused = ui.ctx().memory(|memory| memory.focused());
    let inside = focused.is_some_and(|id| {
        id == row_id
            || ui
                .ctx()
                .read_response(id)
                .is_some_and(|response| bar.contains_rect(response.rect))
    });
    if inside {
        ui.data_mut(|data| data.insert_temp(row_id, pass));
    }
    ui.data_mut(|data| {
        if opened {
            data.insert_temp(open_post_menu_id(), view.spot(post));
            let held: HeldBar = (view.spot(post), folded, pass);
            data.insert_temp(held_bar_id(), held);
        } else {
            if menu_open {
                data.remove::<PostSpot>(open_post_menu_id());
            }
            if held.is_some() {
                data.remove::<HeldBar>(held_bar_id());
            }
        }
    });
    action
}

/// 投稿の行 `row` の中で、帯の高さ `band` に掛かる押せる物（ボタン・引用の箱・画像と、本文のリンクとメンション
/// `links`）の横の範囲。
fn pressable_in(ui: &Ui, band: Rect, row: Rect, links: &[Rect]) -> Vec<Rangef> {
    let layer = ui.layer_id();
    let mut found: Vec<Rect> = ui.ctx().viewport(|viewport| {
        let widgets = viewport.this_pass.widgets.get_layer(layer);
        // 選べる字は、押す・引くの両方を受ける。押すだけの物が、ボタンの仲間。
        let buttons = widgets.filter(|widget| {
            widget.enabled && widget.sense.senses_click() && !widget.sense.senses_drag()
        });
        let rects = buttons.map(|widget| widget.interact_rect);
        rects.filter(|rect| row.contains_rect(*rect)).collect()
    });
    found.extend(links);
    // 上下の端が掛かるだけの物（すぐ下の行の字など）は押せるので、重なりに数えない。
    let hit = found
        .iter()
        .filter(|rect| rect.intersect(band).height() > tokens::SP_8);
    hit.map(|rect| rect.x_range()).collect()
}

/// 帯を左へずらしても避けられないとき、帯の外に残っていれば押せると見る幅。
const BAR_LEAVES: f32 = tokens::CTL_MD;

/// ボタンを `buttons` 個並べた帯の幅（間 2・内側 2 と枠 1 を両側に）。
pub(super) fn bar_width(buttons: usize) -> f32 {
    buttons as f32 * (tokens::CTL_SM + tokens::SP_2) + tokens::SP_4
}

/// ボタンが `buttons` 個の帯の左の端と、「…」1 つに畳むか。どこに置いても押せる物 `taken` のどれかの押せる幅を残せない
/// ときだけ畳みます。投稿の中身と幅だけで決まり、ポインタの場所では変わりません。`held` があれば、その形（畳むか）のまま、
/// 置き場所だけを決めます。
pub(super) fn bar_place(
    room: Rangef,
    buttons: usize,
    taken: &[Rangef],
    held: Option<bool>,
) -> (f32, bool) {
    let full = bar_left(room, bar_width(buttons), taken);
    let folded = held.unwrap_or(full.is_err());
    let left = if folded {
        bar_left(room, bar_width(1), taken)
    } else {
        full
    };
    (left.unwrap_or_else(|most| most), folded)
}

/// 幅 `width` の帯の左の端。`room` の右の端に置き、押せる物 `taken` に重なるときだけ、重ならない所まで左へずらします。
/// そういう所が無ければ（列の幅いっぱいの引用の箱や長いパス）、どれも `BAR_LEAVES` は外に残る、いちばん右の所にします。
/// それも無ければ（`BAR_LEAVES` より短い物に掛かるときも）、いちばん多く残る所を `Err` で返します。
fn bar_left(room: Rangef, width: f32, taken: &[Rangef]) -> Result<f32, f32> {
    let usual = (room.max - width).max(room.min);
    let mut spots = vec![usual, room.min];
    for range in taken {
        // その物のすぐ左か、すぐ右か、左右の端を `BAR_LEAVES` だけ残した所。
        spots.push(range.min - tokens::SP_4 - width);
        spots.push(range.max + tokens::SP_4);
        spots.push(range.min + BAR_LEAVES);
        spots.push(range.max - BAR_LEAVES - width);
    }
    spots.retain(|left| (room.min..=usual).contains(left));
    spots.sort_by(|a, b| b.total_cmp(a));
    // 帯の外に、ひと続きで残る幅。
    let left_over = |left: f32, range: &Rangef| {
        if left >= range.max || left + width <= range.min {
            f32::INFINITY
        } else {
            (left - range.min).max(range.max - left - width).max(0.0)
        }
    };
    let least = |left: f32| {
        let kept = taken.iter().map(|range| left_over(left, range));
        kept.fold(f32::INFINITY, f32::min)
    };
    let first = |enough: f32| spots.iter().copied().find(|left| least(*left) >= enough);
    let most = || {
        let spots = spots.iter().copied();
        spots.max_by(|a, b| least(*a).total_cmp(&least(*b)))
    };
    first(f32::INFINITY)
        .or_else(|| first(BAR_LEAVES))
        .ok_or_else(|| most().unwrap_or(usual))
}

/// 「引用して返信」の名前。どこに出るかも書く（スレッドで返信との使い分けが分かるように）。投稿の中の字を選んでいれば、その所
/// だけの引用になることを書く。
fn quote_label(l: &L10n, view: &PostsView, row: &PostRow) -> String {
    l.t(if (view.picked)(row.post) {
        "quote_reply_part"
    } else if row.thread.is_some() {
        "quote_reply"
    } else {
        "quote_reply_thread"
    })
}

/// 投稿のメニューの行（「…」と右クリックで同じ）。`stamps` は、帯を畳んでいるときのスタンプ選びの ID（スタンプの行を足し、
/// 押すとそれを開く）。
fn post_menu_rows(
    ui: &mut Ui,
    view: &PostsView,
    row: &PostRow,
    stamps: Option<egui::Id>,
) -> Option<PostAction> {
    let (l, post) = (view.l, row.post);
    let mut action = None;
    if let Some(id) = stamps
        && MenuRow::new(Icon::AddStamp, &l.t("add_reaction"))
            .show(ui)
            .clicked()
    {
        egui::Popup::open_id(ui.ctx(), id);
    }
    if MenuRow::new(Icon::Quote, &quote_label(l, view, row))
        .show(ui)
        .clicked()
    {
        action = Some(PostAction::Quote(post.id.clone()));
    }
    if row.thread.is_some()
        && MenuRow::new(Icon::Thread, &l.t("reply_in_thread"))
            .show(ui)
            .clicked()
    {
        action = Some(PostAction::OpenThread(post.id.clone()));
    }
    let mine = post.author == Member::User;
    if mine
        && MenuRow::new(Icon::Edit, &l.t("edit_post"))
            .show(ui)
            .clicked()
    {
        action = Some(PostAction::StartEdit(post.id.clone()));
    }
    if MenuRow::new(Icon::Copy, &l.t("copy_text"))
        .show(ui)
        .clicked()
    {
        ui.ctx().copy_text(post.text.clone());
    }
    if MenuRow::new(Icon::Copy, &l.t("copy_post_id"))
        .show(ui)
        .clicked()
    {
        ui.ctx().copy_text(post.id.clone());
    }
    overlay::menu_separator(ui);
    if let Some(chosen) = save_menu_rows(ui, view, &post.id) {
        action = Some(chosen);
    }
    if mine {
        overlay::menu_separator(ui);
        if MenuRow::new(Icon::Trash, &l.t("delete_post_menu"))
            .danger()
            .show(ui)
            .clicked()
        {
            action = Some(PostAction::Delete(post.id.clone()));
        }
    }
    action
}

/// 投稿のメニューの「後で見る」（Bookmark。印があれば「後で見るから外す」）と、入れ子の「あとで知らせる」
/// （Bell。予約と同じ候補 `scheduled::presets` を右に時刻付きで並べ、知らせる時刻があれば「知らせを取り消す」）。
fn save_menu_rows(ui: &mut Ui, view: &PostsView, post: &str) -> Option<PostAction> {
    let l = view.l;
    let mut action = None;
    let saved = view.saved.is_open(post);
    let label = l.t(if saved { "saved_remove" } else { "saved_add" });
    if MenuRow::new(Icon::Bookmark, &label).show(ui).clicked() {
        action = Some(PostAction::Save {
            post: post.to_owned(),
            on: !saved,
        });
    }
    let pending = view
        .saved
        .get(post)
        .and_then(crate::saved::SavedPost::pending_remind);
    let remind = l.t("saved_remind");
    overlay::submenu(ui, MenuRow::new(Icon::Bell, &remind), |ui| {
        for (key, at) in crate::scheduled::presets(view.now) {
            let time = post_clock(at, view.now);
            if MenuRow::new(Icon::Schedule, &l.t(key))
                .shortcut(&time)
                .show(ui)
                .clicked()
            {
                action = Some(PostAction::Remind {
                    post: post.to_owned(),
                    at: Some(at),
                });
            }
        }
        // 候補に無い時刻は、予約と同じ日時の欄で入れる（メニューを閉じて、ボタンの下にポップオーバーを開く）。
        if MenuRow::new(Icon::Schedule, &l.t("saved_remind_custom"))
            .show(ui)
            .clicked()
        {
            egui::Popup::open_id(ui.ctx(), remind_custom_id(view.column, post));
        }
        if let Some(at) = pending {
            overlay::menu_separator(ui);
            let cancel = l
                .t("saved_remind_cancel")
                .replace("{time}", &post_clock(at, view.now));
            if MenuRow::new(Icon::Close, &cancel).show(ui).clicked() {
                action = Some(PostAction::Remind {
                    post: post.to_owned(),
                    at: None,
                });
            }
        }
    });
    action
}

/// 投稿の「あとで知らせる」の「日時を入れる…」で開くポップオーバーの ID（列と投稿ごと）。
pub(super) fn remind_custom_id(column: PostColumn, post: &str) -> egui::Id {
    egui::Id::unique("remind_custom").with((column, post))
}

/// 「日時を入れる…」のポップオーバー（投稿の「…」のボタン `response` の下）。見出しと、予約と同じ日時の欄
/// （`schedule_custom`）。決めたら知らせる時刻の操作と、開いているかを返します。打ちかけの文は、開いている間だけ
/// 覚えます。
fn remind_custom(
    ui: &Ui,
    response: &egui::Response,
    view: &PostsView,
    post: &str,
) -> (Option<PostAction>, bool) {
    let l = view.l;
    let id = remind_custom_id(view.column, post);
    let text_id = id.with("text");
    let mut custom: String = ui.data(|data| data.get_temp(text_id)).unwrap_or_default();
    let mut picked = None;
    let title = l.t("saved_remind_custom_title");
    let set = l.t("saved_remind_custom_set");
    let shown = overlay::popover_by_id(response, id, overlay::POPOVER_MAX_WIDTH, |ui| {
        overlay::popover_title(ui, Icon::Bell, &title);
        picked = schedule_custom(ui, l, &mut custom, (Icon::Bell, &set));
        if picked.is_some() {
            custom.clear();
            ui.close();
        }
    });
    ui.data_mut(|data| {
        if shown.is_some() && picked.is_none() {
            data.insert_temp(text_id, custom);
        } else {
            data.remove::<String>(text_id);
        }
    });
    let action = picked.map(|at| PostAction::Remind {
        post: post.to_owned(),
        at: Some(at),
    });
    (action, shown.is_some())
}

/// 投稿の本文の下の翻訳の操作（高さ 20、左に寄せる）。
fn post_translate_row(
    ui: &mut Ui,
    l: &L10n,
    body: &str,
    translations: &std::cell::RefCell<crate::translate::Translations>,
) {
    let click = {
        let state = translations.borrow();
        let mark = TranslateMark::of(&state, body);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), tokens::CTL_SM),
            Layout::left_to_right(Align::Center),
            |ui| translate_controls(ui, l, &mark),
        )
        .inner
    };
    if let Some(click) = click {
        apply_translate_click(&mut translations.borrow_mut(), body, click, ui.ctx());
    }
}

/// 投稿の中で自分のこととみなす、前に使った名前。同じ名前のエージェントに宛てた投稿（と、そのエージェントが書いた投稿）
/// では、その名前はエージェントのものなので除きます。
fn past_names_in(
    post: &Post,
    past_me: &[String],
    name_of: &dyn Fn(&Member) -> String,
) -> Vec<String> {
    let agents: Vec<String> = post
        .mentions
        .iter()
        .chain([&post.author])
        .filter(|member| **member != Member::User)
        .map(name_of)
        .collect();
    past_me
        .iter()
        .filter(|name| {
            !agents
                .iter()
                .any(|agent| agent.trim_start_matches('@') == name.as_str())
        })
        .cloned()
        .collect()
}

/// 名前の行（22）: 名前 `chat-strong` 15 `TEXT_HEADING` → 印のタグ → 時刻 12（乗せると日付と曜日）。
fn post_name_row(ui: &mut Ui, view: &PostsView, row: &PostRow) {
    let post = row.post;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), TextRole::Chat.line_height()),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_8;
            let clock = post_clock(post.created_at, view.now);
            let clock_width = text_width(ui, &clock, TextRole::Caption);
            // 長い名前は、時刻の分を残した幅で切る（狭い列で時刻が列の外へ出ないように）。
            let name_max = ui.available_width() - tokens::SP_8 - clock_width;
            if text_width(ui, &row.author, TextRole::ChatStrong) <= name_max {
                ui.add(text(TextRole::ChatStrong, &row.author, theme::TEXT_HEADING));
            } else {
                ui.scope(|ui| {
                    ui.set_max_width(name_max.max(0.0));
                    ui.add(text(TextRole::ChatStrong, &row.author, theme::TEXT_HEADING).truncate())
                        .tip(&row.author);
                });
            }
            author_tags(ui, view.l, &(view.tag)(&post.author), clock_width);
            let full = format!("{} {clock}", date_label(view.l, post.created_at, view.now));
            ui.add(text(TextRole::Caption, clock, theme::TEXT_SECONDARY).sense(Sense::hover()))
                .tip(full);
        },
    );
}

/// 自分の投稿を直す欄。本文の場所が入力欄（フォーカス）に替わり、下の段に「Esc でやめる · ⌘Enter で保存」と
/// キャンセル（控えめ）・保存（主）。下書きは egui の一時データに持ち、保存かキャンセルで捨てます。
fn post_editor(ui: &mut Ui, view: &PostsView, post: &Post) -> Option<PostAction> {
    let l = view.l;
    let id = egui::Id::unique(("edit_post", &post.id));
    let stored: Option<String> = ui.data(|data| data.get_temp(id));
    let first = stored.is_none();
    let mut draft = stored.unwrap_or_else(|| post.text.clone());
    let mut action = None;
    let edit = TextField::multi(&mut draft, 2)
        .id_salt(("edit_post_field", &post.id))
        .show(ui);
    if first {
        edit.request_focus();
    }
    let focused = edit.has_focus() || edit.lost_focus();
    if focused && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
        action = Some(PostAction::CancelEdit);
    }
    if edit.has_focus()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
    {
        action = Some(PostAction::SaveEdit {
            post: post.id.clone(),
            text: draft.clone(),
        });
    }
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), tokens::CTL_MD),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_8;
            if text_button(ui, Icon::Check, &l.t("save"), ButtonTone::Primary).clicked() {
                action = Some(PostAction::SaveEdit {
                    post: post.id.clone(),
                    text: draft.clone(),
                });
            }
            if text_button(ui, Icon::Close, &l.t("edit_cancel"), ButtonTone::Quiet).clicked() {
                action = Some(PostAction::CancelEdit);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(
                    text(
                        TextRole::Caption,
                        l.t("edit_post_note"),
                        theme::TEXT_SECONDARY,
                    )
                    .truncate(),
                );
            });
        },
    );
    if action.is_some() {
        ui.data_mut(|data| data.remove::<String>(id));
    } else {
        ui.data_mut(|data| data.insert_temp(id, draft));
    }
    action
}

/// 1 枚の画像の最大の辺（2 枚以上のときは幅の上限）。
const IMAGE_MAX_SIDE: f32 = 240.0;
/// 2 枚以上のときの高さの上限。
const IMAGE_ROW_HEIGHT: f32 = 128.0;

/// 投稿に添えた画像の今の様子（裏の糸で、描く大きさに縮めて読む）。大きさはどれも元の縦横（並べ方は元の縦横で
/// 決め、縮めた絵はその場所に貼る）。
pub(crate) enum PostImage {
    /// 読んでいる（順番を待っているときも）。元の縦横が分かっていれば添える。
    Loading(Option<Vec2>),
    Ready(egui::TextureHandle, Vec2),
    /// 読めない（壊れている・消えた・大きすぎる）。
    Failed,
}

/// 投稿の画像の絵を持っておく数の上限。超えたら、このフレームで描いていない物のうち、いちばん前に描いた物から捨てます
/// （スクロールで戻ったら読み直す）。
const MAX_POST_IMAGES: usize = 64;

/// 投稿の画像の絵（ファイルの名前ごと）。読み込みは画像の正本 `image_view::ImageFile` に任せ（裏の糸でのデコード・
/// 大きさの上限・落ちても止まらない・ディスクで変わったら読み直す）、描く大きさ（`post_image_decode_side`）に縮めて
/// 持ちます。
#[derive(Default)]
pub(crate) struct PostImages {
    /// 絵と、最後に描いたフレーム（`cumulative_pass_nr`）と、縮めたときの画素比。
    files: HashMap<Attached, (crate::image_view::ImageFile, u64, f32)>,
    /// 分かった元の縦横。絵を捨てても残し、読み直す間も同じ高さの場所を取る。
    sizes: HashMap<Attached, Vec2>,
    /// ファイルを開かず、`remember` で教えた縦横だけを使う（縦横が分かるフレームを、テストが決める）。
    #[cfg(test)]
    pub(crate) held: bool,
}

/// 覚えておく元の縦横の数の上限。超えたら全部忘れる。
const MAX_POST_IMAGE_SIZES: usize = 4096;

impl PostImages {
    pub(crate) fn get(&mut self, ui: &Ui, path: &std::path::Path, name: &Attached) -> PostImage {
        let ctx = ui.ctx();
        let pass = ctx.cumulative_pass_nr();
        let pixels_per_point = ctx.pixels_per_point();
        let known = self.sizes.get(name).copied();
        #[cfg(test)]
        if self.held {
            return PostImage::Loading(known);
        }
        // 高さを測るだけの行では、画像を読み始めない。
        if !ui.is_visible() {
            return PostImage::Loading(known);
        }
        // 画素比が変わったら（窓を Retina の画面へ動かした）、その画素比に足りる大きさで読み直す。
        if self
            .files
            .get(name)
            .is_some_and(|(_, _, ppp)| *ppp != pixels_per_point)
        {
            self.files.remove(name);
        }
        if !self.files.contains_key(name) {
            if self.files.len() >= MAX_POST_IMAGES
                && let Some(oldest) = self
                    .files
                    .iter()
                    .filter(|(_, (_, used, _))| *used < pass)
                    .min_by_key(|(_, (_, used, _))| *used)
                    .map(|(name, _)| name.clone())
            {
                self.files.remove(&oldest);
            }
            let file = crate::image_view::ImageFile::open_fitted(move |size| {
                post_image_decode_side(size, pixels_per_point)
            });
            self.files
                .insert(name.clone(), (file, pass, pixels_per_point));
        }
        let Some((file, used, _)) = self.files.get_mut(name) else {
            return PostImage::Failed;
        };
        *used = pass;
        let now = ui.input(|input| input.time);
        let size = |(width, height): (u32, u32)| Vec2::new(width as f32, height as f32);
        let texture = match file.thumbnail(ctx, path, now) {
            crate::image_view::Thumbnail::Loading(source) => {
                let source = source.map(size);
                if let Some(source) = source {
                    self.remember(name, source);
                }
                return PostImage::Loading(source.or(known));
            }
            crate::image_view::Thumbnail::Failed => return PostImage::Failed,
            crate::image_view::Thumbnail::Ready(texture) => texture.clone(),
        };
        let shown = file.size().map_or_else(|| texture.resolution_vec2(), size);
        self.remember(name, shown);
        PostImage::Ready(texture, shown)
    }

    pub(crate) fn remember(&mut self, name: &Attached, size: Vec2) {
        if self.sizes.get(name) == Some(&size) {
            return;
        }
        if self.sizes.len() >= MAX_POST_IMAGE_SIZES {
            self.sizes.clear();
        }
        self.sizes.insert(name.clone(), size);
    }

    /// 読み終えた絵の大きさ（画素。試しで、縮めた大きさを確かめる）。
    #[cfg(test)]
    pub(crate) fn texture_size(&self, name: &str) -> Option<[usize; 2]> {
        let (file, _, _) = self.files.get(&Attached::Stored(name.to_owned()))?;
        file.texture().map(egui::TextureHandle::resolution)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.files.len()
    }
}

/// 投稿の画像を、描くのに足りる大きさまで縮めて読むときの一辺（画素）。1 枚なら最大の辺 `IMAGE_MAX_SIDE`、2 枚以上
/// なら高さ `IMAGE_ROW_HEIGHT` で真ん中を切り抜いて並べるので、どちらで出しても画素比 `pixels_per_point` の分の画素が
/// 足りる倍率にします（拡大はしない）。拡大の窓では元の画像を読み直します。
pub(crate) fn post_image_decode_side((width, height): (u32, u32), pixels_per_point: f32) -> usize {
    let width = width.max(1) as f32;
    let height = height.max(1) as f32;
    let longest = width.max(height);
    let scale = (IMAGE_MAX_SIDE * pixels_per_point / longest)
        .max(IMAGE_ROW_HEIGHT * pixels_per_point / height)
        .min(1.0);
    (longest * scale).ceil() as usize
}

/// 1 枚の画像を出す倍率（最大の辺 240、幅は `available` まで。小さい画像は引き伸ばさない）。2 枚以上は `image_row` で並べます。
pub(super) fn image_scale(size: Vec2, available: f32) -> f32 {
    (IMAGE_MAX_SIDE / size.x.max(size.y).max(1.0))
        .min(available.max(0.0) / size.x.max(1.0))
        .min(1.0)
}

/// 投稿に並べて出す画像の枚数。これより多いときは、最後の 1 枚に「+n」（並べていない枚数）を重ねて畳みます。
pub(super) const IMAGE_TILES: usize = 3;

/// 2 枚以上の画像の並べ方。どれも同じ高さで 1 段に並べ、幅は 240 まで（横に長い画像は真ん中を切り抜く）。
/// 高さは 128 まで、段が `available` に入らなければ縮め、いちばん低い画像より高くはしない（引き伸ばさない）。
/// 返すのは高さと、画像ごとの（幅、絵の横の切り抜きの範囲 0〜1）。
pub(super) fn image_row(sizes: &[Vec2], available: f32, gap: f32) -> (f32, Vec<(f32, f32, f32)>) {
    let widest = IMAGE_MAX_SIDE / IMAGE_ROW_HEIGHT;
    let aspects: Vec<f32> = sizes
        .iter()
        .map(|size| size.x.max(1.0) / size.y.max(1.0))
        .collect();
    let shown: f32 = aspects.iter().map(|aspect| aspect.min(widest)).sum();
    let gaps = gap * sizes.len().saturating_sub(1) as f32;
    let lowest = sizes
        .iter()
        .map(|size| size.y.max(1.0))
        .fold(f32::INFINITY, f32::min);
    let height = IMAGE_ROW_HEIGHT
        .min((available - gaps).max(0.0) / shown.max(f32::EPSILON))
        .min(lowest);
    let tiles = aspects
        .iter()
        .map(|&aspect| {
            let shown = aspect.min(widest);
            // 横に長い画像は、見せる幅の割合だけ真ん中を切り抜く。
            let keep = shown / aspect;
            (shown * height, (1.0 - keep) / 2.0, (1.0 + keep) / 2.0)
        })
        .collect();
    (height, tiles)
}

/// 投稿に添えた画像。1 枚は最大の辺 240。2 枚以上は同じ高さで 1 段に並べ（`image_row`）、4 枚目からは並べずに
/// 3 枚目に `SCRIM` の地と「+n」を重ねて畳みます。どれも `R_MD`・枠 `BORDER_STRONG`。
/// 押すと、押した画像から拡大の窓を開きます（`PostAction::OpenImage`）。画像でない物は、その下にカードで縦に並べます
/// （`attach::file_card`。画像と混ぜて添えられる）。
fn post_attachments(ui: &mut Ui, view: &PostsView, post: &Post) -> Option<PostAction> {
    let (pictures, files): (Vec<_>, Vec<_>) = post
        .attached()
        .map(|item| {
            let shown = (view.attached)(&item);
            (item, shown)
        })
        .partition(|(_, shown)| shown.picture);
    let top = ui.cursor().top();
    let (mut action, unsized_images) = post_images(ui, view, post, &pictures);
    let waiting = unsized_images || files.iter().any(|(_, shown)| shown.checking);
    if !files.is_empty() {
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = tokens::SP_8;
            for (item, shown) in &files {
                if let Some(click) = attach::file_card(ui, view.l, item, shown) {
                    action = Some(PostAction::File {
                        item: item.clone(),
                        click,
                    });
                }
            }
        });
    }
    let id = egui::Id::unique(("post_attachments", view.column as u8, &post.id));
    keep_reading_place(ui, id, top, waiting);
    action
}

/// 投稿に添えた物のうち、絵で出す物（`images`）。縦横がまだ分からない画像があるかも返します。
fn post_images(
    ui: &mut Ui,
    view: &PostsView,
    post: &Post,
    images: &[(Attached, attach::Shown)],
) -> (Option<PostAction>, bool) {
    if images.is_empty() {
        return (None, false);
    }
    let shown = images.len().min(IMAGE_TILES);
    let rest = images.len() - shown;
    let textures: Vec<PostImage> = images[..shown]
        .iter()
        .map(|(item, shown)| {
            // あるかを確かめ終わるまでは、ファイルを開かない。
            if shown.checking {
                PostImage::Loading(None)
            } else {
                (view.post_image)(ui, item)
            }
        })
        .collect();
    let waiting = textures
        .iter()
        .any(|texture| matches!(texture, PostImage::Loading(None)));
    // 読めない画像（と、縦横の分からないまま読んでいる画像）は、真四角の場所に出す。
    let sizes: Vec<Vec2> = textures
        .iter()
        .map(|texture| match texture {
            PostImage::Ready(_, size) | PostImage::Loading(Some(size)) => *size,
            PostImage::Loading(None) | PostImage::Failed => Vec2::splat(IMAGE_ROW_HEIGHT),
        })
        .collect();
    let tiles: Vec<(Vec2, egui::Rangef)> = if shown == 1 {
        let size = sizes[0] * image_scale(sizes[0], ui.available_width());
        vec![(size, egui::Rangef::new(0.0, 1.0))]
    } else {
        let (height, tiles) = image_row(&sizes, ui.available_width(), tokens::SP_8);
        tiles
            .into_iter()
            .map(|(width, from, to)| (Vec2::new(width, height), egui::Rangef::new(from, to)))
            .collect()
    };
    let mut action = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
        for (index, ((size, crop), texture)) in tiles.iter().zip(&textures).enumerate() {
            let name = &images[index].0.name();
            let folded = (rest > 0 && index == shown - 1).then_some(rest);
            let (rect, response) = ui.allocate_exact_size(*size, Sense::click());
            let radius = tokens::radius(tokens::R_MD);
            match texture {
                PostImage::Ready(texture, _) => {
                    egui::Image::from_texture((texture.id(), *size))
                        .uv(Rect::from_x_y_ranges(*crop, egui::Rangef::new(0.0, 1.0)))
                        .corner_radius(radius)
                        .paint_at(ui, rect);
                }
                // 読み終わるまでは地だけ（読み終われば、裏の糸が描き直しを頼む）。
                PostImage::Loading(_) => {
                    ui.painter().rect_filled(rect, radius, theme::BG_SURFACE);
                }
                PostImage::Failed => {
                    ui.painter().rect_filled(rect, radius, theme::BG_SURFACE);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        view.l.t("post_image_missing"),
                        TextRole::Caption.font(),
                        theme::TEXT_SECONDARY,
                    );
                }
            }
            let label = match folded {
                Some(rest) => view
                    .l
                    .t("post_image_more")
                    .replace("{n}", &rest.to_string()),
                None => view.l.t("post_image_open").replace("{name}", name),
            };
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
            let response = response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .tip(&label);
            if let Some(rest) = folded {
                ui.painter().rect_filled(rect, radius, tokens::SCRIM);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("+{rest}"),
                    TextRole::Heading.font(),
                    theme::TEXT_HEADING,
                );
            }
            let border = if response.hovered() {
                theme::BORDER_FOCUS
            } else {
                theme::BORDER_STRONG
            };
            ui.painter().rect_stroke(
                rect,
                radius,
                Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            if response.clicked() {
                action = Some(PostAction::OpenImage {
                    post: post.id.clone(),
                    image: index,
                });
            }
        }
    });
    (action, waiting)
}

/// スタンプのチップ: 高さ 28・`R_FULL`・内側 左右 8・地 `BG_SURFACE`（枠の線は、自分が付けた物と乗せたときだけ）・
/// スタンプ 20＋数（等幅 12）。
/// 自分が付けたものは地 `IDE_A16`・枠 `IDE_A40`・数 `SEND_FG`。乗せると枠 `BORDER_FOCUS`。
/// 末尾にスタンプを付けるチップ（AddStamp 18 だけ）。
fn reaction_chips(ui: &mut Ui, view: &PostsView, post: &Post) -> Option<PostAction> {
    if post.reactions.is_empty() {
        return None;
    }
    const CHIP: f32 = tokens::CTL_MD - tokens::SP_4;
    let radius = tokens::radius(tokens::R_FULL);
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_4);
        for reaction in &post.reactions {
            let stamp = view
                .stamps
                .iter()
                .find(|stamp| stamp.name == reaction.stamp)
                .cloned()
                .unwrap_or_else(|| Stamp {
                    look: Look::Image(String::new()),
                    name: reaction.stamp.clone(),
                    meaning: String::new(),
                });
            let mine = reaction.by.contains(&Member::User);
            let count = reaction.by.len().to_string();
            let color = if mine {
                theme::SEND_FG
            } else {
                theme::TEXT_SECONDARY
            };
            let galley =
                ui.painter()
                    .layout_no_wrap(count.clone(), TextRole::MonoSmall.font(), color);
            let art = IconSize::Large.px();
            let size = Vec2::new(
                tokens::SP_8 + art + tokens::SP_4 + galley.size().x + tokens::SP_8,
                CHIP,
            );
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let label = format!("{} {count}", stamp.label(view.l));
            response.widget_info(|| WidgetInfo::selected(Role::Button, true, mine, &label));
            let (fill, border) = match (mine, response.hovered()) {
                (true, false) => (tokens::IDE_A16, tokens::IDE_A40),
                (true, true) => (tokens::IDE_A16, theme::BORDER_FOCUS),
                (false, true) => (theme::BG_SURFACE, theme::BORDER_FOCUS),
                // ふだんは薄い地だけ（枠の線は無し）。
                (false, false) => (theme::BG_SURFACE, Color32::TRANSPARENT),
            };
            let painter = ui.painter();
            painter.rect_filled(rect, radius, fill);
            painter.rect_stroke(
                rect,
                radius,
                Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            let look = Rect::from_min_size(
                Pos2::new(rect.left() + tokens::SP_8, rect.center().y - art / 2.0),
                Vec2::splat(art),
            );
            (view.paint_stamp)(ui, look, &stamp);
            ui.painter().galley(
                Pos2::new(
                    look.max.x + tokens::SP_4,
                    rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                color,
            );
            let who: Vec<String> = reaction
                .by
                .iter()
                .map(|member| (view.name_of)(member))
                .collect();
            // くわしい表示: 名前・意味・付けた人。
            if response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .tip_detail(&stamp.label(view.l), |ui| {
                    if !stamp.meaning.is_empty() {
                        widgets::form_help(ui, &stamp.shown_meaning(view.l));
                    }
                    ui.prose(
                        RichText::new(who.join(", "))
                            .font(TextRole::Label.font())
                            .color(theme::TEXT_PRIMARY),
                    );
                })
                .clicked()
            {
                action = Some(PostAction::React {
                    post: post.id.clone(),
                    stamp: reaction.stamp.clone(),
                    on: !mine,
                });
            }
        }
        // 並びの終わりの、スタンプを付けるチップ。
        let label = view.l.t("add_reaction");
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(tokens::SP_8 + IconSize::Medium.px() + tokens::SP_8, CHIP),
            Sense::click(),
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
        let (border, color) = if response.hovered() {
            (theme::BORDER_FOCUS, theme::TEXT_PRIMARY)
        } else {
            (Color32::TRANSPARENT, theme::TEXT_SECONDARY)
        };
        ui.painter().rect_filled(rect, radius, theme::BG_SURFACE);
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        Icon::AddStamp.paint(ui, rect.center(), IconSize::Medium, color);
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .tip(&label);
        let (chosen, open) = stamp_menu(&response, None, view, post);
        if open {
            ui.data_mut(|data| data.insert_temp(open_post_menu_id(), view.spot(post)));
        }
        if chosen.is_some() {
            action = chosen;
        }
    });
    action
}

/// スレッドの中の、根の投稿と返信のあいだの「N 件の返信 ─────」。
pub(super) fn replies_divider(ui: &mut Ui, label: &str) {
    Frame::new()
        .inner_margin(Margin::symmetric(tokens::SP_16 as i8, tokens::SP_8 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                ui.add(text(TextRole::Label, label, theme::TEXT_SECONDARY));
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), tokens::SP_12),
                    Sense::hover(),
                );
                ui.painter().hline(
                    rect.x_range(),
                    rect.center().y,
                    Stroke::new(1.0, theme::BORDER_STRONG),
                );
            });
        });
}

/// スレッドのまとめで、未読の印の字や「最後の返信」を出すのに残っていてほしい幅（字を切っても読める幅）。
const THREAD_SUMMARY_MIN_ROOM: f32 = 48.0;

/// スレッドのまとめに置く未読の印（1 つだけ。あなたへのメンションが先）。
#[derive(Clone, Copy)]
enum Unread {
    /// あなたへのメンション（At）。
    Mention,
    /// 新しい返信（数の印）。
    Replies(usize),
}

impl Unread {
    fn of(thread: &ThreadSummary) -> Option<Self> {
        if thread.mentions > 0 {
            Some(Self::Mention)
        } else {
            (thread.new_replies > 0).then_some(Self::Replies(thread.new_replies))
        }
    }

    /// 印の右に添える字の鍵。
    fn text_key(self) -> &'static str {
        match self {
            Self::Mention => "new_mention",
            Self::Replies(_) => "new_replies",
        }
    }

    /// 印と字の色。
    fn color(self) -> Color32 {
        match self {
            Self::Mention => theme::MENTION,
            Self::Replies(_) => theme::BLUE,
        }
    }
}

/// スレッドの名前の右クリックのメニュー（スレッドの見出しと、チャンネルの中のスレッドの行で同じ）。名前を付ける
/// （付いていれば変える）と、付いていれば消すを並べます。選んだ物を返します（`root` はスレッドの根の投稿の ID）。
pub(super) fn thread_name_menu(
    response: &egui::Response,
    l: &L10n,
    root: &str,
    named: bool,
) -> Option<PostAction> {
    let mut action = None;
    crate::overlay::context_menu(response, |ui| {
        let edit = l.t(thread_name_key(named));
        if crate::overlay::MenuRow::new(Icon::Rename, &edit)
            .show(ui)
            .clicked()
        {
            action = Some(PostAction::NameThread(root.to_owned()));
        }
        if named {
            let remove = l.t("thread_name_remove");
            if crate::overlay::MenuRow::new(Icon::Close, &remove)
                .show(ui)
                .clicked()
            {
                action = Some(PostAction::ClearThreadName(root.to_owned()));
            }
        }
    });
    action
}

/// 名前を付ける操作の文言の鍵（もう付いていれば「変える」）。
pub(super) fn thread_name_key(named: bool) -> &'static str {
    if named {
        "thread_name_change"
    } else {
        "thread_name_set"
    }
}

/// スレッドのまとめの右端に、乗せたときの ChevronRight のために空けておく幅（字との間・アイコン・右の内側）。
/// 乗せていないときも空けておき、乗せたときに字を切り直したり、字に重ねたりしない。
const THREAD_SUMMARY_TAIL: f32 = tokens::SP_8 + IconSize::Small.px() + tokens::SP_8;

/// スレッドのまとめ（高さ 28。名前が付いていれば、その上の段に名前 15 太字 `TEXT_HEADING`）:
/// アバター 20 を最大 4 つ重ねる（束。狭い列では返信の数が読めるまで減らす） → 「3 件の返信」13 `BLUE` →
/// 未読のメンションは At 14＋「あなたへのメンション」12 `MENTION`、人が加わっているスレッドの新しい返信は
/// 数の印（`BLUE`）＋「新しい返信」12 `BLUE` → 「最後の返信 16:45」12。
/// 中身の左端は投稿の本文にそろえ、乗せると、内側 左 4 右 8 の面（地 `BG_PANEL`・枠 `BORDER_STRONG`・`R_SM`）を
/// 敷いて、並びの最後に ChevronRight を出します。幅は中身なり。押すとスレッドを開き、右クリックで名前を付けます
/// （`root` は根の投稿の ID）。
fn thread_summary(
    ui: &mut Ui,
    view: &PostsView,
    root: &str,
    thread: &ThreadSummary,
) -> Option<PostAction> {
    let l = view.l;
    let count = l.replies(thread.count);
    let mut clicked = false;
    let face = ui.painter().add(egui::Shape::Noop);
    let room = (ui.available_width() - THREAD_SUMMARY_TAIL).max(0.0);
    // 名前は上の段に置く（同じ段に並べると、狭い列でメンションの印や新しい返信の数が入らなくなる）。
    let name_rect = thread.name.as_ref().map(|name| {
        ui.allocate_ui_with_layout(
            Vec2::new(room, TextRole::BodyStrong.line_height() + tokens::SP_4),
            Layout::left_to_right(Align::Center),
            |ui| ui.add(text(TextRole::BodyStrong, name, theme::TEXT_HEADING).truncate()),
        )
        .response
        .rect
    });
    if name_rect.is_some() {
        // 名前と返信の数は 1 つのまとまりなので、間を空けない。
        ui.add_space(-ui.spacing().item_spacing.y);
    }
    let unread = Unread::of(thread);
    // 未読の印（@ か数）はどんなに狭くても置く。入らないときに省くのは、印の字だけ。
    let mark_width = match unread {
        Some(Unread::Mention) => IconSize::Small.px(),
        Some(Unread::Replies(count)) => status_ui::count_width(ui, count),
        None => 0.0,
    };
    let mark_room = if unread.is_some() {
        mark_width + tokens::SP_8
    } else {
        0.0
    };
    // 顔は、返信の数が切れずに入るまで減らす（1 つは残す）。
    let count_width = text_width(ui, &count, TextRole::Label);
    let mut faces = thread.participants.len().min(status_ui::STACK_MAX);
    while faces > 1 && status_ui::stack_width(faces) + tokens::SP_8 + count_width + mark_room > room
    {
        faces -= 1;
    }
    // 狭くて省いた、未読の印の字。
    let mut omitted = None;
    let line = ui
        .allocate_ui_with_layout(
            Vec2::new(room, tokens::ROW_SM),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                if faces > 0 {
                    // 束（アバター 20 を最大 4 つ、4 ずつ重ねる）。
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(status_ui::stack_width(faces), tokens::AV_20),
                        Sense::hover(),
                    );
                    status_ui::paint_stack(
                        ui,
                        rect,
                        &thread.participants[..faces],
                        theme::BG_PANEL,
                        view.avatar,
                    );
                }
                // 「N 件の返信」は押せる字（読み上げの名前はこの字だけにする）。
                let count_room = ui.available_width() - mark_room;
                clicked = ui
                    .scope(|ui| {
                        ui.set_max_width(count_room.max(0.0));
                        ui.add(
                            text(TextRole::Label, &count, theme::BLUE)
                                .truncate()
                                .sense(Sense::click()),
                        )
                    })
                    .inner
                    .clicked();
                // 狭い列では「最後の返信」を「…」で切り、行が列より広がらないようにする。
                // 「…」だけになるほど狭ければ出さない（切った字でも場所を取り、列を押し広げるため）。
                let room = |ui: &Ui| ui.available_width() >= THREAD_SUMMARY_MIN_ROOM;
                if let Some(unread) = unread {
                    let label = l.t(unread.text_key());
                    let height = status_ui::COUNT_HEIGHT;
                    let (rect, mark) =
                        ui.allocate_exact_size(Vec2::new(mark_width, height), Sense::hover());
                    match unread {
                        Unread::Mention => {
                            Icon::At.paint(ui, rect.center(), IconSize::Small, unread.color());
                        }
                        Unread::Replies(count) => {
                            status_ui::paint_count(ui, rect, count, status_ui::CountTone::Blue);
                        }
                    }
                    if room(ui) {
                        ui.add(text(TextRole::Caption, label, unread.color()).truncate());
                    } else {
                        // 字を省いても、印の意味は読み上げとツールチップで分かるようにする。
                        mark.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
                        omitted = Some(label);
                    }
                }
                if let Some(last) = thread.last_at.filter(|_| room(ui)) {
                    ui.add(
                        text(
                            TextRole::Caption,
                            l.t("last_reply")
                                .replace("{time}", &post_clock(last, view.now)),
                            theme::TEXT_SECONDARY,
                        )
                        .truncate(),
                    );
                }
            },
        )
        .response
        .rect;
    let content = name_rect.map_or(line, |name| name.union(line));
    // 押せる面は、中身から左へ 4 はみ出し（字は本文にそろえたまま）、右に ChevronRight の場所を足した所。
    let rect = Rect::from_min_max(
        Pos2::new(content.left() - tokens::SP_4, content.top()),
        Pos2::new(content.right() + THREAD_SUMMARY_TAIL, content.bottom()),
    );
    let response = ui.interact(rect, ui.scope_id().with("thread_summary"), Sense::click());
    if response.hovered() {
        ui.painter().set(
            face,
            egui::epaint::RectShape::new(
                rect,
                tokens::radius(tokens::R_SM),
                theme::BG_PANEL,
                Stroke::new(1.0, theme::BORDER_STRONG),
                egui::StrokeKind::Inside,
            ),
        );
        Icon::ChevronRight.paint(
            ui,
            Pos2::new(
                rect.right() - tokens::SP_8 - IconSize::Small.px() / 2.0,
                rect.center().y,
            ),
            IconSize::Small,
            theme::TEXT_SECONDARY,
        );
    }
    let named = thread_name_menu(&response, l, root, thread.name.is_some());
    let response = match omitted {
        Some(label) => response.tip(label),
        None => response,
    };
    let clicked_row = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked();
    named.or_else(|| (clicked || clicked_row).then(|| PostAction::OpenThread(root.to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 判定役の理由は_1_行にそろえて長ければ切る() {
        let l = L10n::load(true);
        let judged = |by, reason: &str| {
            let reason = reason.to_owned();
            judged_text(&l, &crate::store::Judged { by, reason })
        };
        use crate::store::JudgedBy;
        let shown = judged(JudgedBy::Judge, "頼まれた push で\n\n  取り消せる\tから");
        assert_eq!(shown, "AI の判定で許可: 頼まれた push で 取り消せる から");
        let long = "あ".repeat(JUDGE_REASON_MAX_CHARS * 2);
        assert_eq!(
            judged(JudgedBy::Master, "README だけ"),
            "チャンネルマスターが許可: README だけ"
        );
        assert_eq!(
            judged(JudgedBy::MasterAnswer, "今の画面と同じ"),
            "チャンネルマスターが回答: 今の画面と同じ"
        );
        let shown = judged(JudgedBy::Judge, &long);
        let reason = shown.strip_prefix("AI の判定で許可: ").unwrap();
        assert_eq!(reason.chars().count(), JUDGE_REASON_MAX_CHARS);
        assert!(reason.ends_with('…'));
    }

    #[test]
    fn 前の名前の色は_同じ名前のエージェントに宛てた投稿では付けない() {
        let past = ["user".to_owned(), "taro".to_owned()];
        let name_of = |member: &Member| match member {
            Member::User => "@hanako".to_owned(),
            Member::Agent(key) => format!("@{key}"),
        };
        let agent = |name: &str| Member::Agent(name.to_owned());
        let shown = |author: Member, mentions: Vec<Member>| {
            let mut channel = crate::channel::Channel::new("general".to_owned(), "m".to_owned());
            let id = channel.post(author, "@user @taro".to_owned(), None, mentions);
            let post = channel.posts.iter().find(|post| post.id == id).unwrap();
            past_names_in(post, &past, &name_of)
        };
        assert_eq!(shown(agent("coder"), vec![Member::User]), past);
        // 「user」という名前のエージェントにも宛てた投稿と、そのエージェントが書いた投稿。
        assert_eq!(
            shown(agent("coder"), vec![agent("user"), Member::User]),
            ["taro"]
        );
        assert_eq!(shown(agent("user"), vec![Member::User]), ["taro"]);
    }

    /// 狭い幅（`width`）の画面に `add` を描く。
    fn narrow_harness(
        width: f32,
        add: impl FnMut(&mut Ui) + 'static,
    ) -> egui_kittest::Harness<'static> {
        let mut add = add;
        egui_kittest::Harness::builder()
            .with_size(Vec2::new(width, 700.0))
            .allow_missing_glyphs()
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui(move |ui| add(ui))
    }

    #[test]
    fn 狭いカードは状態を題の下に回し_注を欄で隠さず_ボタンは縦に積んで決定を右下に置く() {
        use egui_kittest::kittest::Queryable;
        let l = L10n::load(false);
        // スレッドを開いたときのチャンネルの列のカードの幅（190 ほど）。広い所から狭めたときに崩れないかを見る。
        let width = 190.0;
        let mut reason = String::new();
        let card_l = l.clone();
        // チャンネルの投稿の並びと同じく、下に付けてスクロールする中に置く。
        let mut harness = narrow_harness(480.0, move |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    // カードを外のスクロールの下の方に置く（使える高さが残りの分しかない所）。
                    ui.add_space(560.0);
                    permission_form(
                        ui,
                        &card_l,
                        "@coder · Claude Code · claude-sonnet-5-5",
                        Some("Run the tests"),
                        &PermissionDetail::Command {
                            command: "npm test -- src/tax.test.ts".to_owned(),
                            timeout_secs: 120,
                            background: false,
                        },
                        &mut reason,
                    );
                });
        });
        harness.run_steps(4);
        harness.set_size(Vec2::new(width, 700.0));
        harness.run_steps(4);
        let title = harness.get_by_label(&l.t("permission_command")).rect();
        let waiting = harness.get_by_label(&l.t("agent_waiting")).rect();
        assert!(!title.intersects(waiting), "{title:?} {waiting:?}");
        assert!(waiting.top() >= title.bottom() - 1.0);
        let note = harness.get_by_label(&l.tn("timeout", 120)).rect();
        let field = harness.get_by_role(egui::accesskit::Role::TextInput).rect();
        // 欄の枠（字の場所の上下 4 の外）が注に重ならない。
        assert!(
            note.bottom() <= field.top() - tokens::SP_4,
            "{note:?} {field:?}"
        );
        let buttons: Vec<egui::Rect> = [l.t("allow"), l.t("allow_for_session"), l.t("deny")]
            .iter()
            .map(|label| {
                harness
                    .get_by_role_and_label(egui::accesskit::Role::Button, label)
                    .rect()
            })
            .collect();
        for (index, rect) in buttons.iter().enumerate() {
            assert!(
                rect.left() >= 0.0 && rect.right() <= width,
                "{index}: {rect:?}"
            );
            for other in &buttons[index + 1..] {
                assert!(!rect.intersects(*other), "{rect:?} {other:?}");
            }
        }
        // 長いボタンは文字を切らずに折り返す（ほかのボタンより高い）。
        assert!(
            buttons[1].height() > buttons[0].height() + 1.0,
            "{buttons:?}"
        );
        // 決定（許可する）がいちばん下で、右に寄せる。
        let allow = buttons[0];
        assert!(buttons[1..].iter().all(|rect| rect.bottom() <= allow.top()));
        assert!(
            buttons
                .iter()
                .all(|rect| (rect.right() - allow.right()).abs() < 1.0)
        );
    }

    #[test]
    fn 確認のカードのボタンは_会話の列の既定の幅では_日本語でも英語でも_1_行に並ぶ() {
        use egui_kittest::kittest::Queryable;
        // チャンネルの投稿のカードの幅: 列から、左右の余白・アバターとその右の余白を引いた残り。
        let width =
            super::super::CHAT_WIDTH.0 - 2.0 * tokens::SP_16 - tokens::AV_36 - tokens::SP_12;
        for is_ja in [true, false] {
            let l = L10n::load(is_ja);
            let card_l = l.clone();
            let mut reason = String::new();
            let mut harness = narrow_harness(600.0, move |ui| {
                ui.set_max_width(width);
                permission_form(
                    ui,
                    &card_l,
                    "@coder · Claude Code · claude-sonnet-5-5",
                    None,
                    &PermissionDetail::WebFetch {
                        host: "example.com".to_owned(),
                        url: "https://example.com/a".to_owned(),
                    },
                    &mut reason,
                );
            });
            harness.run_steps(3);
            let rects: Vec<Rect> = ["deny", "allow_for_session", "allow"]
                .iter()
                .map(|key| {
                    harness
                        .get_by_role_and_label(egui::accesskit::Role::Button, &l.t(key))
                        .rect()
                })
                .collect();
            for pair in rects.windows(2) {
                assert_eq!(pair[0].center().y, pair[1].center().y, "{is_ja} {rects:?}");
                assert!(pair[0].right() < pair[1].left(), "{is_ja} {rects:?}");
            }
            // 出している URL より広く許可することは、カードの中に書いてある。
            harness.get_by_label(&l.t("permission_web_fetch_scope"));
        }
    }

    /// 開いたカードを置く、外の会話の形。カードは、窓より長い話の下（使える高さが残っていない所）に置く。
    const ABOVE: f32 = 900.0;

    /// 会話と同じく下に張り付いてスクロールする中で、`above` だけ下に `add` を描き、描いた高さと、そのすぐ下に置いた
    /// 目印（`END`）の画面での位置を見られるようにした画面。
    fn card_in_conversation(
        window: f32,
        above: f32,
        add: impl Fn(&mut Ui) + 'static,
    ) -> (
        egui_kittest::Harness<'static>,
        std::rc::Rc<std::cell::Cell<f32>>,
    ) {
        let height = std::rc::Rc::new(std::cell::Cell::new(0.0));
        let drawn = height.clone();
        let mut harness = narrow_harness(480.0, move |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    ui.add_space(above);
                    let card = ui.scope(|ui| add(ui)).response.rect;
                    drawn.set(card.height());
                    ui.label("END");
                });
        });
        harness.set_size(Vec2::new(480.0, window));
        harness.run_steps(6);
        (harness, height)
    }

    /// `lines` 行の差分と出力を持つ、終わったツールの行。
    fn finished_tool(patch_lines: usize, output_lines: usize) -> ToolRow {
        let lines = |count: usize| (0..count).map(|line| format!("+line {line}"));
        ToolRow {
            id: "tool".to_owned(),
            name: "write_workspace_file".to_owned(),
            kind: ToolKind::Edit,
            summary: "src/tax.ts".to_owned(),
            state: ToolState::Done,
            output: lines(output_lines).collect::<Vec<_>>().join("\n").into(),
            patch: (patch_lines > 0).then(|| {
                std::sync::Arc::new(crate::diff::Patch {
                    lines: lines(patch_lines).collect(),
                    added: patch_lines,
                    removed: 0,
                    omitted: 0,
                })
            }),
            file: None,
            arguments: Default::default(),
            started_at: None,
            finished_at: None,
            judged: Vec::new(),
        }
    }

    fn open_tool(row: ToolRow, workflow: Option<WorkflowView>) -> impl Fn(&mut Ui) + 'static {
        let l = L10n::load(false);
        move |ui| {
            let mut open = HashSet::from([row.id.clone()]);
            tool_card(ui, &l, &row, &mut open, workflow.as_ref(), 100.0);
        }
    }

    /// 答えたあとのカードを、開いた形で描く。
    fn open_answered(kind: crate::card::CardKind) -> impl Fn(&mut Ui) + 'static {
        let l = L10n::load(false);
        let mut channel = crate::channel::Channel::new("general".to_owned(), "m".to_owned());
        channel.post(Member::User, String::new(), None, vec![]);
        let post = channel.posts.iter().next().unwrap().clone();
        let card = crate::card::Card {
            agent: "a".to_owned(),
            label: "Claude Code".to_owned(),
            origin: None,
            kind,
            answered: Some(crate::card::CardAnswer {
                at: 0,
                text: "Allowed".to_owned(),
                answers: Vec::new(),
                declined: false,
                closed: false,
                delivered: None,
                reason: None,
            }),
        };
        move |ui| {
            let id = ui.scope_id().with(("answered", &post.id)).with("open");
            ui.data_mut(|data| data.insert_temp(id, true));
            answered_post_card(ui, &l, &post, &card);
        }
    }

    #[test]
    fn 答えた許可の行は_届いていなければそう書いてチェックを使わず_拒否には理由だけを添える() {
        use egui_kittest::kittest::Queryable;
        let mut channel = crate::channel::Channel::new("general".to_owned(), "m".to_owned());
        channel.post(Member::User, String::new(), None, vec![]);
        let post = channel.posts.iter().next().unwrap().clone();
        for is_ja in [true, false] {
            let l = L10n::load(is_ja);
            let card =
                |declined: bool, delivered: Option<bool>, reason: Option<&str>| crate::card::Card {
                    agent: "a".to_owned(),
                    label: "Claude Code".to_owned(),
                    origin: None,
                    kind: crate::card::CardKind::Permission {
                        description: None,
                        detail: PermissionDetail::Command {
                            command: "npm test".to_owned(),
                            timeout_secs: 60,
                            background: false,
                        },
                        skill_call: None,
                    },
                    answered: Some(crate::card::CardAnswer {
                        at: 0,
                        text: "TEXT npm test".to_owned(),
                        answers: Vec::new(),
                        declined,
                        closed: false,
                        delivered,
                        reason: reason.map(str::to_owned),
                    }),
                };
            let parts = |card: &crate::card::Card| {
                let parts = answered_parts(&l, card, card.answered.as_ref().unwrap());
                (parts.mark, parts.summary, parts.note)
            };
            let done = (Icon::CheckCircle, theme::OK);
            let command = "npm test".to_owned();
            let allowed = card(false, Some(true), None);
            assert_eq!(parts(&allowed), (done, command.clone(), String::new()));
            // エージェントが既にいない: 届いていないことを主にし、チェックと緑を使わない。
            let gone = card(false, Some(false), None);
            let (mark, summary, note) = parts(&gone);
            assert!(mark.0 != done.0 && mark.1 != done.1);
            assert_eq!((summary, note), (l.t("card_agent_gone"), command.clone()));
            // 拒否: 後ろは理由だけ（コマンドを繰り返さない）。
            let denied = card(true, Some(true), Some("too early"));
            let danger = (Icon::ErrorCircle, theme::DANGER);
            assert_eq!(parts(&denied), (danger, command, "too early".to_owned()));
            // 以前のバージョンの記録は、答えの文をそのまま出す。
            assert_eq!(parts(&card(false, None, None)).1, "TEXT npm test");
            // 画面の行（読み上げの名前）にも、届いていないことが出る。
            let (post, row_l) = (post.clone(), l.clone());
            let mut harness = narrow_harness(480.0, move |ui| {
                answered_post_card(ui, &row_l, &post, &gone);
            });
            harness.run_steps(2);
            harness.get_by_label_contains(&l.t("card_agent_gone"));
        }
    }

    /// 欄が `count` 個ある、MCP の入力のカード。
    fn elicitation(count: usize) -> impl Fn(&mut Ui) + 'static {
        let l = L10n::load(false);
        let properties: serde_json::Map<String, serde_json::Value> = (0..count)
            .map(|index| {
                (
                    format!("field{index}"),
                    serde_json::json!({"type": "string"}),
                )
            })
            .collect();
        let (message, mode) = elicitation::parse(&serde_json::json!({
            "message": "Fill in",
            "requestedSchema": {"type": "object", "properties": properties},
        }));
        let (answer, _) = tokio::sync::oneshot::channel();
        let pending = PendingElicitation::new(elicitation::ElicitationRequest {
            server: "server".to_owned(),
            message,
            mode,
            answer,
        });
        let pending = std::cell::RefCell::new(pending);
        move |ui| {
            elicitation_form(ui, &l, &mut pending.borrow_mut(), None);
        }
    }

    #[test]
    fn 開いたカードの中の欄は_会話のどこにあっても_窓が低くても_同じ高さで出る() {
        fn text(count: usize) -> String {
            let lines: Vec<String> = (0..count).map(|line| format!("line {line}")).collect();
            lines.join("\n\n")
        }
        let workflow = |agents: usize| WorkflowView {
            name: "review".to_owned(),
            status: "completed".to_owned(),
            progress: crate::workflow::Progress {
                agents: (0..agents)
                    .map(|index| crate::workflow::AgentState {
                        label: format!("agent {index}"),
                        phase: None,
                        state: "done",
                        key: index.to_string(),
                        result: None,
                    })
                    .collect(),
                ..Default::default()
            },
        };
        let plan = |count: usize| crate::card::CardKind::PastPlan {
            plan: text(count),
            raw: serde_json::Value::Null,
        };
        let command = |count: usize| crate::card::CardKind::Permission {
            description: None,
            detail: PermissionDetail::Command {
                command: text(count),
                timeout_secs: 120,
                background: false,
            },
            skill_call: None,
        };
        // `count` 件の中身のカードを描く物。
        type Make = Box<dyn Fn(usize) -> Box<dyn Fn(&mut Ui)>>;
        let cases: [(&str, f32, Make); 6] = [
            (
                "MCP の入力",
                FORM_MAX_HEIGHT,
                // 1 つの欄が 2 行ぶんより高いので、半分の数にする。
                Box::new(|count| Box::new(elicitation(count / 2))),
            ),
            (
                "差分",
                DIFF_MAX_HEIGHT,
                Box::new(|count| Box::new(open_tool(finished_tool(count, 0), None))),
            ),
            (
                "出力",
                OUTPUT_MAX_HEIGHT,
                Box::new(|count| Box::new(open_tool(finished_tool(0, count), None))),
            ),
            (
                "ワークフロー",
                DIFF_MAX_HEIGHT,
                Box::new(move |count| {
                    Box::new(open_tool(finished_tool(0, 0), Some(workflow(count))))
                }),
            ),
            (
                "計画",
                DIFF_MAX_HEIGHT,
                Box::new(move |count| Box::new(open_answered(plan(count)))),
            ),
            (
                "許可",
                DIFF_MAX_HEIGHT,
                Box::new(move |count| Box::new(open_answered(command(count)))),
            ),
        ];
        let mut wrong = Vec::new();
        for (name, limit, make) in cases {
            for (count, long) in [(4, false), (200, true)] {
                // 高い窓の頭に置いた（使える高さが足りている）ときの高さを、正しい高さとする。
                let (_, expected) = card_in_conversation(2000.0, 0.0, make(count));
                let (_, shown) = card_in_conversation(300.0, ABOVE, make(count));
                let (expected, shown) = (expected.get(), shown.get());
                assert_eq!(expected > limit, long, "{name} {count} 件: {expected}");
                if (expected - shown).abs() > 1.0 {
                    wrong.push(format!("{name} {count} 件: {expected} のはずが {shown}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn 開いたツールの欄は_中を送り終えてから外の会話を送り_開いてある会話は下に張り付いて出る() {
        use egui_kittest::kittest::Queryable;
        let window = 500.0;
        let (mut harness, _) =
            card_in_conversation(window, ABOVE, open_tool(finished_tool(0, 60), None));
        let end = |harness: &egui_kittest::Harness<'static>| harness.get_by_label("END").rect();
        // 下に張り付いている（目印は窓の中のいちばん下）。
        let start = end(&harness);
        assert!(
            start.bottom() <= window && start.bottom() > window - tokens::SP_32,
            "{start:?}"
        );
        let wheel = |harness: &mut egui_kittest::Harness<'static>, delta: f32, times: usize| {
            for _ in 0..times {
                harness.event(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0.0, delta),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                });
                harness.step();
            }
            harness.run_steps(20);
        };
        // 出力の欄の中へ乗せる。
        harness.event(egui::Event::PointerMoved(Pos2::new(
            240.0,
            start.top() - 100.0,
        )));
        harness.step();
        // 下へ送ると、欄の中だけが動く。
        wheel(&mut harness, -50.0, 4);
        assert!((end(&harness).top() - start.top()).abs() < 1.0);
        // 上へ戻すと、まず欄の中が頭まで戻り、続きで外の会話が送られる。
        wheel(&mut harness, 50.0, 2);
        assert!((end(&harness).top() - start.top()).abs() < 1.0);
        wheel(&mut harness, 50.0, 10);
        assert!(end(&harness).top() > start.top() + 100.0);
    }

    /// スレッドのまとめだけを描く、中身の無い投稿の見え方。
    fn with_view(l: &L10n, draw: impl FnOnce(&PostsView)) {
        let paint_stamp = |_: &Ui, _: Rect, _: &Stamp| {};
        let avatar = |_: &Ui, _: Rect, _: &Member| {};
        let name_of = |_: &Member| String::new();
        let post_image = |_: &Ui, _: &Attached| PostImage::Failed;
        let attached = |_: &Attached| attach::Shown::PICTURE;
        let card = |_: &mut Ui, _: &Post| None;
        let tag = |_: &Member| AuthorTag::default();
        let mention = |_: &Post, _: &str, _: &str| None;
        let store = Default::default();
        let files = |_: &Post| {
            crate::post_files::PostFiles::new(&store, Default::default(), Default::default())
        };
        draw(&PostsView {
            column: PostColumn::Channel,
            picked: &|_| false,
            quote: &|_| None,
            flash: None,
            l,
            stamps: &[],
            paint_stamp: &paint_stamp,
            avatar: &avatar,
            name_of: &name_of,
            post_image: &post_image,
            attached: &attached,
            now: 0,
            editing: None,
            card: &card,
            me: "me",
            past_me: &[],
            mention: &mention,
            files: &files,
            tag: &tag,
            saved: &crate::saved::Saved::default(),
        });
    }

    #[test]
    fn 狭い列のスレッドのまとめは_未読の印を必ず残す() {
        use egui_kittest::kittest::Queryable;
        // スレッドを開いた 260 の列の、投稿の本文の幅（左右の余白 16・アバター 36・間 12 を引いた残り）。
        let body = 260.0 - 2.0 * tokens::SP_16 - tokens::AV_36 - tokens::SP_12;
        for is_ja in [true, false] {
            let l = L10n::load(is_ja);
            for people in [3, 4] {
                for (mentions, new_replies) in [(1, 0), (0, 2), (0, 120)] {
                    for count in [3, 120] {
                        // kittest は外側に 8 の余白を取る。
                        let width = body + 16.0;
                        let view_l = l.clone();
                        let mut harness = egui_kittest::Harness::builder()
                            .with_size(Vec2::new(width, 100.0))
                            .with_accessibility_check(false)
                            .allow_missing_glyphs()
                            .with_context_setup(theme::apply)
                            .build_ui(move |ui| {
                                let thread = ThreadSummary {
                                    count,
                                    mentions,
                                    new_replies,
                                    participants: vec![Member::User; people],
                                    last_at: Some(0),
                                    name: None,
                                };
                                with_view(&view_l, |view| {
                                    thread_summary(ui, view, "p", &thread);
                                });
                            });
                        harness.run_steps(2);
                        let key = if mentions > 0 {
                            "new_mention"
                        } else {
                            "new_replies"
                        };
                        let case = format!("{is_ja} {people} 人 {key} {new_replies} {count}");
                        // 行の全体にも同じ字のツールチップが付くので、行より細い物（印か、印の字）を見る。
                        let mark = harness
                            .query_all_by_label(&l.t(key))
                            .map(|node| node.rect())
                            .find(|rect| rect.width() < body)
                            .unwrap_or_else(|| panic!("印が無い: {case}"));
                        assert!(mark.width() >= IconSize::Small.px(), "{case}: {mark:?}");
                        assert!(mark.right() <= width - 8.0 + 0.1, "{case}: {mark:?}");
                        let replies = harness.get_by_label(&l.replies(count)).rect();
                        assert!(
                            replies.right() <= mark.left(),
                            "{case}: {replies:?} {mark:?}"
                        );
                        assert!(replies.width() > tokens::SP_24, "{case}: {replies:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn 狭い列のスレッドのまとめは最後の返信を切って列からはみ出さない() {
        use egui_kittest::kittest::Queryable;
        let l = L10n::load(false);
        let width = 200.0;
        let view_l = l.clone();
        let mut harness = narrow_harness(width, move |ui| {
            let mut thread = ThreadSummary {
                count: 3,
                mentions: 1,
                new_replies: 0,
                participants: vec![Member::User; 3],
                last_at: Some(0),
                name: None,
            };
            with_view(&view_l, |view| {
                thread_summary(ui, view, "p", &thread);
                // 長い名前が付いていても、名前を切って列に収める。
                thread.name = Some("a very long name of this thread".to_owned());
                thread.count = 4;
                ui.push_id("named", |ui| thread_summary(ui, view, "q", &thread));
            });
        });
        harness.run_steps(2);
        // kittest は外側に 8 の余白を取るので、列の右の端は幅から 8 を引いた所。
        let right = width - 8.0;
        let count = harness.get_by_label(&l.replies(3)).rect();
        assert!(count.right() <= right);
        // 「最後の返信」は列の右の端で切る（全部は入らない幅）。
        // 字の付いたもの（返信の数・メンションの印・最後の返信）は、どれも列の右の端を越えない。
        let texts: Vec<(String, egui::Rect)> = harness
            .query_all(
                egui_kittest::kittest::By::new()
                    .predicate(|node| node.label().or_else(|| node.value()).is_some()),
            )
            .map(|node| {
                use egui_kittest::kittest::NodeT;
                let inner = node.accesskit_node();
                let text = inner.label().or_else(|| inner.value()).unwrap_or_default();
                (text, node.rect())
            })
            .collect();
        assert!(!texts.is_empty());
        for (text, rect) in &texts {
            assert!(rect.right() <= right, "{text}: {rect:?}");
        }
        // 「最後の返信」を出していれば、返信の数と重ならない（頭の字は文字で切り出す）。
        let lead: String = l
            .t("last_reply")
            .split("{time}")
            .next()
            .unwrap_or_default()
            .chars()
            .take(4)
            .collect();
        for (_, rect) in texts.iter().filter(|(text, _)| text.starts_with(&lead)) {
            assert!(!rect.intersects(count), "{rect:?} {count:?}");
        }
    }

    #[test]
    fn 返信の行に乗せると_枠は字から余白を空け_山形は字に重ならない() {
        /// 描いた形を、入れ子もほどいて並べる。
        fn flat<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| flat(shape, out)),
                shape => out.push(shape),
            }
        }
        let column = tokens::SP_8;
        for is_ja in [true, false] {
            for width in [180.0, 260.0, 640.0] {
                for (name, mentions, new_replies, people) in [
                    (None, 0, 0, 1),
                    (None, 1, 0, 4),
                    (None, 0, 12, 3),
                    (Some("とても長い名前を付けたスレッドの呼び名"), 0, 0, 2),
                ] {
                    let case = format!("{is_ja} {width} {name:?} {mentions} {new_replies}");
                    let l = L10n::load(is_ja);
                    let mut harness = narrow_harness(width, move |ui| {
                        let thread = ThreadSummary {
                            count: 14,
                            mentions,
                            new_replies,
                            participants: vec![Member::User; people],
                            last_at: Some(0),
                            name: name.map(str::to_owned),
                        };
                        with_view(&l, |view| {
                            thread_summary(ui, view, "p", &thread);
                        });
                    });
                    harness.run_steps(2);
                    harness.event(egui::Event::PointerMoved(Pos2::new(
                        column + tokens::SP_12,
                        column + tokens::SP_12,
                    )));
                    harness.run_steps(6);
                    let mut shapes = Vec::new();
                    for clipped in &harness.output().shapes {
                        flat(&clipped.shape, &mut shapes);
                    }
                    let frame = shapes
                        .iter()
                        .find_map(|shape| match shape {
                            egui::Shape::Rect(rect)
                                if rect.stroke.color == theme::BORDER_STRONG =>
                            {
                                Some(rect.rect)
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("枠が無い: {case}"));
                    let texts: Vec<Rect> = shapes
                        .iter()
                        .filter_map(|shape| match shape {
                            egui::Shape::Text(text) => Some(text.visual_bounding_rect()),
                            _ => None,
                        })
                        .filter(|rect| rect.is_positive() && frame.intersects(*rect))
                        .collect();
                    assert!(!texts.is_empty(), "{case}");
                    // 山形（絵の四角）。枠の右から 8 の所の 14。
                    let chevron = shapes
                        .iter()
                        .find_map(|shape| match shape {
                            egui::Shape::Rect(rect)
                                if rect.brush.is_some()
                                    && (frame.right() - tokens::SP_8 - rect.rect.right()).abs()
                                        < 1.0 =>
                            {
                                Some(rect.rect)
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("山形が無い: {case}"));
                    for text in &texts {
                        assert!(
                            text.left() >= frame.left() + tokens::SP_4 - 1.0,
                            "{case}: {text:?} {frame:?}"
                        );
                        assert!(
                            text.right() <= chevron.left() - tokens::SP_4,
                            "{case}: {text:?} {chevron:?}"
                        );
                    }
                    // 枠は、kittest の外側の余白 8 を除いた列からはみ出さない（左は本文から 4 だけ）。
                    assert!(frame.right() <= width - column + 0.5, "{case}: {frame:?}");
                }
            }
        }
    }

    #[test]
    fn 曜日は日付から数える() {
        // 1970-01-01 は木曜、2000-02-29 は火曜、2026-12-15 は火曜、2024-03-01 は金曜。
        assert_eq!(weekday_of(1970, 1, 1), 4);
        assert_eq!(weekday_of(2000, 2, 29), 2);
        assert_eq!(weekday_of(2026, 12, 15), 2);
        assert_eq!(weekday_of(2024, 3, 1), 5);
        // 1 月と 2 月は前の年の続きとして数える。
        assert_eq!(weekday_of(2025, 1, 1), 3);
        assert_eq!(weekday_of(1969, 12, 31), 3);
    }

    #[test]
    fn 経過の時計は分と秒_1時間からは時も出す() {
        assert_eq!(clock_text(0.0), "0:00");
        assert_eq!(clock_text(12.9), "0:12");
        assert_eq!(clock_text(725.0), "12:05");
        assert_eq!(clock_text(3723.0), "1:02:03");
        // 時計がずれて負になっても 0 にする。
        assert_eq!(clock_text(-3.0), "0:00");
    }

    #[test]
    fn 名前を差し込んだ文は名前の切れ端だけ名前の印を持つ() {
        assert_eq!(
            EventRow::named("{name} は投稿せずに終えました", "@coder"),
            vec![
                ("@coder".to_owned(), true),
                (" は投稿せずに終えました".to_owned(), false),
            ]
        );
        assert_eq!(
            EventRow::named("{name} finished", "@a"),
            vec![("@a".to_owned(), true), (" finished".to_owned(), false)]
        );
        // 名前が無い文はそのまま、2 か所あれば両方に差し込む。
        assert_eq!(
            EventRow::named("アーカイブしました", "@a"),
            vec![("アーカイブしました".to_owned(), false)]
        );
        assert_eq!(
            EventRow::named("{name} と {name}", "@a"),
            vec![
                ("@a".to_owned(), true),
                (" と ".to_owned(), false),
                ("@a".to_owned(), true),
            ]
        );
    }

    #[test]
    fn 断ったかは答えの種類で決める() {
        assert!(declines(&CardReply::Dismiss));
        assert!(declines(&CardReply::Permission(PermissionAnswer::Deny(
            None
        ))));
        assert!(declines(&CardReply::Permission(PermissionAnswer::Deny(
            Some("理由".to_owned())
        ))));
        assert!(!declines(&CardReply::Permission(PermissionAnswer::Allow)));
        assert!(!declines(&CardReply::Permission(
            PermissionAnswer::AllowForSession
        )));
        assert!(!declines(&CardReply::Question(Vec::new())));
    }

    #[test]
    fn 知らせの印と色は種類で決める() {
        for kind in [NoticeKind::Error, NoticeKind::Cancelled] {
            assert!(matches!(
                notice_mark(kind),
                (Icon::ErrorCircle, theme::DANGER, true)
            ));
        }
        for kind in [NoticeKind::ScheduleMissed, NoticeKind::Interrupted] {
            assert!(matches!(
                notice_mark(kind),
                (Icon::Warning, theme::WARN, false)
            ));
        }
        assert!(matches!(
            notice_mark(NoticeKind::Compacted),
            (Icon::Compress, theme::TEXT_SECONDARY, false)
        ));
        assert!(matches!(
            notice_mark(NoticeKind::PlanApproved),
            (Icon::Checklist, theme::TEXT_SECONDARY, false)
        ));
    }

    #[test]
    fn 二枚以上の画像は同じ高さで一段に並べ_入らなければ縮める() {
        let gap = 6.0;
        // 広い列: 高さ 128。真四角は 128、横に長い画像は幅 240 にして真ん中を切り抜く。
        let (height, tiles) = image_row(
            &[Vec2::new(400.0, 400.0), Vec2::new(1280.0, 400.0)],
            1000.0,
            gap,
        );
        assert_eq!(height, 128.0);
        assert_eq!(tiles[0], (128.0, 0.0, 1.0));
        assert_eq!(tiles[1].0, 240.0);
        assert!((tiles[1].1 - 0.207_031).abs() < 1e-4 && (tiles[1].2 - 0.792_969).abs() < 1e-4);
        // 狭い列: 3 枚が 1 段に入るよう高さを縮める（間を除いた幅を分ける）。
        let squares = [Vec2::splat(400.0); 3];
        let (height, tiles) = image_row(&squares, 312.0, gap);
        assert_eq!(height, 100.0);
        assert!(tiles.iter().all(|tile| tile.0 == 100.0));
        // いちばん低い画像より高くしない。
        let (height, _) = image_row(&[Vec2::splat(400.0), Vec2::splat(64.0)], 1000.0, gap);
        assert_eq!(height, 64.0);
    }

    #[test]
    fn 投稿の画像は描くのに足りる大きさまで縮めて読み_小さい画像はそのまま() {
        // 写真は 1 枚で出す最大の辺 240 × 画素比まで。
        assert_eq!(post_image_decode_side((4000, 3000), 2.0), 480);
        assert_eq!(post_image_decode_side((4000, 3000), 1.0), 240);
        // 横に長い画像は、並べたときの高さ 128 × 画素比が足りるまで（真ん中を切り抜いて貼るので）。
        assert_eq!(post_image_decode_side((4000, 300), 2.0), 3414);
        // 縦に長い画像は、最大の辺で決まる。
        assert_eq!(post_image_decode_side((300, 4000), 2.0), 480);
        // 足りている画像は縮めない（拡大もしない）。
        assert_eq!(post_image_decode_side((200, 100), 2.0), 200);
        // 縮めた絵を並べても、高さと最大の辺は元の画像と同じ画素比で描ける。
        for size in [(4000, 3000), (4000, 300), (300, 4000), (1280, 400)] {
            for ppp in [1.0_f32, 2.0] {
                let side = post_image_decode_side(size, ppp) as f32;
                let scale = side / size.0.max(size.1) as f32;
                assert!(size.1 as f32 * scale + 1.0 >= (IMAGE_ROW_HEIGHT * ppp).min(size.1 as f32));
                assert!(side + 1.0 >= (IMAGE_MAX_SIDE * ppp).min(size.0.max(size.1) as f32));
            }
        }
    }

    #[test]
    fn 画像は上限まで縮め_小さい画像は引き伸ばさない() {
        // 1 枚: 最大の辺 240。
        assert_eq!(image_scale(Vec2::new(480.0, 240.0), 600.0), 0.5);
        assert_eq!(image_scale(Vec2::new(100.0, 50.0), 600.0), 1.0);
        // 狭い列では、列の幅に収める。
        assert_eq!(image_scale(Vec2::new(480.0, 240.0), 120.0), 0.25);
    }

    #[test]
    fn 差分の行の種類は頭の字で決める() {
        assert!(DiffLine::of("@@ -1,2 +1,2 @@") == DiffLine::Hunk);
        assert!(DiffLine::of("+足した") == DiffLine::Added);
        assert!(DiffLine::of("-消した") == DiffLine::Removed);
        assert!(DiffLine::of(" そのまま") == DiffLine::Context);
    }

    #[test]
    fn ツールの名前は訳語にし_知らないツールは名前のまま() {
        let ja = L10n::load(true);
        let en = L10n::load(false);
        assert_eq!(tool_title(&ja, "run_command"), "実行");
        assert_eq!(tool_title(&en, "run_command"), "Run");
        assert_eq!(
            tool_title(&en, "mcp__github__search"),
            "mcp__github__search"
        );
        // 訳語のキーは、どれも ja と en の両方にある。
        for name in [
            "list_workspace_files",
            "read_workspace_file",
            "find_workspace_files",
            "search_workspace",
            "write_workspace_file",
            "edit_workspace_file",
            crate::read_media::NOTEBOOK_EDIT,
            "run_command",
            tools::DELEGATE_TOOL,
            crate::provider::WEB_SEARCH,
            "image_generation",
        ] {
            let key = tool_title_key(name).unwrap();
            assert_ne!(ja.t(key), key);
            assert_ne!(en.t(key), key);
        }
    }

    #[test]
    fn 出来事の行の説明は_同じ行に入らなければ丸ごと次の行に置く() {
        use egui_kittest::{Harness, kittest::Queryable};
        for (width, gap) in [(200.0, "\n"), (600.0, "")] {
            let harness = Harness::builder()
                .with_size(Vec2::new(width, 120.0))
                .with_context_setup(theme::apply)
                .build_ui(|ui| {
                    let l = L10n::load(true);
                    let note = Some("現在の作業の切れ目で届きます".to_owned());
                    let mut row = ChannelEvent::Queued { name: "@coder" }.row(&l, note);
                    row.indent = false;
                    event_row(ui, &row);
                });
            harness.get_by_label_contains(&format!("待ちです{gap}現在の作業の切れ目で届きます"));
        }
    }
}
