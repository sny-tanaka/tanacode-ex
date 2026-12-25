//! 入力欄（Composer）と、その上に積むもの（ComposerTray）。
//!
//! チャンネル・スレッド・エージェントの 3 か所が同じ骨格（地 `BG_INPUT`・角丸 8・本文・下の段）を使い、
//! 出す道具だけを出し入れします（`docs/design/system/components/Composer`）。
//! - チャンネルとスレッド: 添付・予約・`@` メンバーの補完
//! - エージェント: 添付・予約・`/` コマンドと `@` ファイルの補完・追加フォルダ・中断
//!
//! 入力欄は押されたことを `ComposerEvents` で返すだけで、送る・予約する・添えるのは呼んだ側が決めます。

use super::attach::Attachment;
use super::*;
use crate::attachment::Image;
use crate::post_file::{Copying, State};

/// 入力欄ごとの下書き（添えたファイル）の持ち主。チャンネルとスレッドは場所ごとに持ち、
/// ほかのチャンネルを開いたときに、前のチャンネルのファイルを添えて投稿しないようにします。
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(super) enum ComposerKey {
    /// エージェント（エージェントの key）。
    Agent(String),
    /// チャンネル直下（チャンネルの ID）。
    Channel(String),
    /// スレッド（根の投稿の ID）。
    Thread(String),
}

/// 入力欄の置き場所。本文の最小の行数と、出す道具が決まります。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Place {
    Channel,
    Thread,
    Agent,
}

impl Place {
    /// 本文の最小の行数（スレッドは狭いので 1 行から）。
    fn min_rows(self) -> usize {
        match self {
            Place::Thread => 1,
            Place::Channel | Place::Agent => 2,
        }
    }
}

/// エージェントの入力欄だけが持つ道具。
pub(super) struct AgentTools<'a> {
    /// 追加フォルダ（Folder のメニュー）。
    pub folders: &'a [PathBuf],
    /// 作業中なら枠を流れるグラデーションにして中断を出す（Esc の行き先は `escape` で決まる）。
    pub busy: bool,
    /// Esc を中断として受けてよいか。
    pub escape: EscapeOwner,
    /// 中断すると、続けて始まる依頼が待っているか（中断のツールチップに書く）。
    pub next_waits: bool,
}

/// 補完の一覧（`@` メンバー・`@` ファイル・`/` コマンド）。
pub(super) struct Completion<'a> {
    pub kind: overlay::SuggestionKind,
    pub title: &'a str,
    pub items: &'a [Suggestion],
    /// メンバーのアバターを描く（ファイルとコマンドでは何もしない）。
    pub avatar: &'a dyn Fn(&Ui, Rect, &Member),
}

/// 入力欄の中身と出す道具。
pub(super) struct Composer<'a> {
    pub id: egui::Id,
    pub place: Place,
    pub hint: &'a str,
    pub can_send: bool,
    pub can_schedule: bool,
    /// 添える物（入力欄の中に、画像は 56×56 のサムネイル、ほかは名前つきのチップで並べる）。
    pub attachments: &'a [Attachment],
    /// 貼り付けた長い文（本文に入れずにチップで並べる。送るときに `with_pastes` で本文に戻す）。
    pub pastes: &'a [String],
    /// エージェントの入力欄なら Some。
    pub agent: Option<AgentTools<'a>>,
    pub completion: Option<Completion<'a>>,
    /// 落としたファイルを受け取る範囲。`None` なら、どこに落としても受け取る。
    /// チャンネルとスレッドを並べたとき、落とした側の入力欄だけが受け取るよう、それぞれの列を渡します。
    pub drop_area: Option<Rect>,
    /// 引用した投稿の札（本文と添付のチップの上に出す）。
    pub quote: Option<quote::Strip<'a>>,
}

/// このフレームの Esc を受け取る相手。中断に使うのは、ほかに Esc を使う物が無いときだけです。
///
/// フレームの始めに決めます。描いている途中で調べると、同じ Esc で既に閉じたメニューや、egui が Esc で外したフォーカスを
/// 見落とすためです。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EscapeOwner {
    /// ダイアログ・メニュー・日本語入力の変換が使う。
    Taken,
    /// 前のフレームの終わりにフォーカスがあった部品が使う（この入力欄か、フォーカスが無ければ中断）。
    Focused(Option<egui::Id>),
}

impl EscapeOwner {
    /// `focused` は前のフレームの終わりにフォーカスがあった部品です。`composing` は、このフレームの始めか終わりに
    /// 日本語入力の変換中だったかです。何も描かないうちに呼びます。
    pub(super) fn of(ctx: &egui::Context, focused: Option<egui::Id>, composing: bool) -> Self {
        let covered = ctx.memory(|memory| memory.top_modal_layer().is_some())
            || egui::Popup::is_any_open(ctx);
        if covered || composing {
            Self::Taken
        } else {
            Self::Focused(focused)
        }
    }

    /// 入力欄 `input` の横の「中断」として受けてよいか。
    pub(super) fn stops(self, input: egui::Id) -> bool {
        match self {
            Self::Taken => false,
            Self::Focused(focused) => focused.is_none_or(|focused| focused == input),
        }
    }
}

/// 中断の押し方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StopPress {
    /// 新しく押した（ボタン・Esc）。
    Fresh,
    /// キーを押し続けて、OS がくり返し送ってきた。
    Held,
}

impl StopPress {
    /// このフレームで中断を押したキーから見分ける（Esc と、中断のボタンにいるときの Enter・Space）。
    fn of(ui: &Ui) -> Self {
        ui.input(|input| {
            let mut held = false;
            for event in &input.events {
                if let egui::Event::Key {
                    key: egui::Key::Escape | egui::Key::Enter | egui::Key::Space,
                    pressed: true,
                    repeat,
                    ..
                } = event
                {
                    if !repeat {
                        return Self::Fresh;
                    }
                    held = true;
                }
            }
            if held && !input.pointer.any_released() {
                Self::Held
            } else {
                Self::Fresh
            }
        })
    }
}

/// 入力欄で起きたこと（呼んだ側が処理する）。
#[derive(Default)]
pub(super) struct ComposerEvents {
    /// 引用の札で押されたこと。
    pub quote: Option<quote::StripClick>,
    /// 送る（⌘/Ctrl + Enter か送信のボタン）。
    pub submit: bool,
    /// 中断（中断のボタンか Esc）。
    pub stop: Option<StopPress>,
    /// 予約のメニューで選んだ時刻。
    pub schedule_at: Option<u64>,
    /// クリップのボタンで選んだファイル。
    pub picked_files: Vec<PathBuf>,
    /// 入力欄の列に落としたファイル。
    pub dropped_files: Vec<PathBuf>,
    /// 貼ったファイル（Finder でコピーした物）。
    pub pasted_files: Vec<PathBuf>,
    /// 貼った画像（PNG にしたもの。PNG にできないものは理由）。
    pub pasted: Vec<Result<Image, String>>,
    /// × を押した添付の位置。
    pub remove_attachment: Option<usize>,
    /// 貼り付けた長い文（チップにするもの。貼った順）。
    pub pasted_text: Vec<String>,
    /// × を押した貼り付けのチップの位置。
    pub remove_paste: Option<usize>,
    pub folder: Option<FolderAction>,
    /// 補った候補の位置（呼んだ側が文に入れ、`focus_input_end` でカーソルを終わりへ置く）。
    pub chosen: Option<usize>,
}

/// 下の段の高さ（中のボタン 32 と、上下の余白）。
const TOOLBAR_HEIGHT: f32 = tokens::CTL_MD + tokens::SP_12;
/// サムネイルの × を、角から離す幅。
const THUMB_CLOSE_INSET: f32 = tokens::SP_2;
/// サムネイルの絵を見分けるのに使う、画像の頭と終わりのバイト数（中身すべてを毎フレーム読まないため）。
const THUMB_SAMPLE_BYTES: usize = 4096;
/// 入力欄の上に積む所（ComposerTray）の高さの上限（画面の高さに対する割合）。
const TRAY_MAX_SHARE: f32 = 0.6;
/// 入力欄が高くて場所が残らないときも、積む所に残す高さ（送って読める 1 行ぶん）。
const TRAY_MIN: f32 = tokens::ROW_LG;
/// これより多くの文字を貼り付けると、本文に入れずにチップにする（tanacode・Claude Code の CLI と同じ境目）。
const PASTE_CHIP_CHARS: usize = 800;
/// 貼り付けがこの行数以上なら、チップにする（tanacode・Claude Code の CLI と同じ境目）。
const PASTE_CHIP_LINES: usize = 4;
/// チップに出す冒頭の文字数（はみ出す分は省く）。
const PASTE_HEAD_CHARS: usize = 60;
/// チップに乗せたときに出す、中身の頭の行数。
const PASTE_TIP_LINES: usize = 12;
/// 送るとき、本文と貼り付けた文の間に挟むもの（空行 1 つ）。
const PASTE_SEPARATOR: &str = "\n\n";
/// ⌘⇧V（文字のまま貼る）を押したフレームの番号を置く所。続いて届く貼り付けをチップにしない印。
fn plain_paste_id() -> egui::Id {
    egui::Id::unique("composer_plain_paste")
}
/// ⌘⇧V の印を、押してから何フレームまで生かすか（窓の貼り付けは次のフレームに届く。届かなければ捨てる）。
const PLAIN_PASTE_FRAMES: u64 = 3;

impl Composer<'_> {
    pub(super) fn show(
        self,
        ui: &mut Ui,
        text: &mut String,
        l: &L10n,
        schedule_custom: &mut String,
    ) -> ComposerEvents {
        let mut events = ComposerEvents::default();
        let input_id = self.id;
        if take_focus_request(ui) {
            ui.memory_mut(|memory| memory.request_focus(input_id));
        }
        let busy = self.agent.as_ref().is_some_and(|agent| agent.busy);
        let focused = ui.memory(|memory| memory.has_focus(input_id));
        events.dropped_files = dropped_files(ui, self.drop_area);
        if focused {
            // Finder でコピーしたファイルは、名前の文やアイコンの絵としてでなく、ファイルとして添える。
            events.pasted_files = take_pasted_files(ui);
            events.pasted = pasted_images(ui);
            // 長い貼り付けは本文に入れる前に抜き取ってチップにする（⌘⇧V で頼んだものは本文にそのまま入れる）。
            events.pasted_text = take_long_pastes(ui);
        }
        let keys = self
            .completion
            .as_ref()
            .map_or_else(SuggestionKeys::default, |completion| {
                suggestion_keys(ui, input_id, text, completion.items)
            });
        let border = if busy || focused {
            theme::BG_INPUT
        } else {
            theme::BORDER_STRONG
        };
        let frame = Frame::new()
            .fill(theme::BG_INPUT)
            .stroke(Stroke::new(1.0, border))
            .corner_radius(tokens::radius(tokens::R_MD))
            .inner_margin(Margin {
                left: tokens::SP_12 as i8,
                right: tokens::SP_8 as i8,
                top: tokens::SP_8 as i8,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if let Some(strip) = &self.quote {
                    events.quote = quote::quote_strip(ui, l, strip);
                    ui.add_space(tokens::SP_8);
                }
                if !self.attachments.is_empty() || !self.pastes.is_empty() {
                    (events.remove_attachment, events.remove_paste) =
                        chips(ui, l, self.attachments, self.pastes);
                    ui.add_space(tokens::SP_8);
                }
                let edit = egui::TextEdit::multiline(text)
                    .id(input_id)
                    .lock_focus(keys.open)
                    .hint_text(
                        RichText::new(self.hint)
                            .line_height(Some(tokens::TextRole::Chat.line_height()))
                            .color(theme::TEXT_SECONDARY),
                    )
                    .font(tokens::TextRole::Chat.font())
                    .frame(Frame::new())
                    .margin(Margin {
                        left: 0,
                        right: tokens::SP_4 as i8,
                        top: 0,
                        bottom: 0,
                    })
                    .desired_rows(self.place.min_rows())
                    .desired_width(ui.available_width());
                // 下書きが長いときは欄の中でスクロールさせ、上に積んだカードと下の道具を押し出さない。
                let above = ui.cursor().top() - ui.max_rect().top() + tokens::SP_8;
                let room = ui
                    .data(|data| data.get_temp::<f32>(room_id(input_id)))
                    .map_or(f32::INFINITY, |room| room - above - TOOLBAR_HEIGHT);
                let limit = draft_height(room, self.place.min_rows());
                let response = egui::ScrollArea::vertical()
                    .id_salt(input_id.with("draft"))
                    .max_height(limit)
                    .min_scrolled_height(limit)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        prose::with_line_spacing(ui, tokens::TextRole::Chat, |ui| ui.add(edit))
                    })
                    .inner;
                hold_suggestion_keys(ui, input_id, keys.open);
                if response.has_focus() {
                    remember_focus(ui.ctx(), input_id);
                }
                if response.has_focus()
                    && ui.input(|input| {
                        input.key_pressed(egui::Key::Enter) && input.modifiers.command
                    })
                {
                    events.submit = true;
                }
                self.toolbar(ui, l, schedule_custom, &mut events);
            });
        let rect = frame.response.rect;
        let before = ui.data_mut(|data| {
            let before: Option<f32> = data.get_temp(height_id(input_id));
            data.insert_temp(height_id(input_id), rect.height());
            before
        });
        // 上に積む所の上限は、次のフレームでこの高さに合わせる。
        if before != Some(rect.height()) {
            ui.ctx().request_repaint();
        }
        // 入力欄と送るボタンの上にトーストを重ねない。
        crate::toast::keep_out(ui.ctx(), rect);
        if busy {
            fx::gradient_border(
                ui,
                rect,
                f32::from(tokens::R_MD),
                fx::Border::Flowing(fx::INPUT_FLOW_SECS),
                1.0,
            );
        } else if focused {
            fx::gradient_border(ui, rect, f32::from(tokens::R_MD), fx::Border::Still, 1.0);
        } else if ui.rect_contains_pointer(rect) {
            ui.painter().rect_stroke(
                rect,
                tokens::radius(tokens::R_MD),
                Stroke::new(1.0, theme::BORDER_FOCUS),
                egui::StrokeKind::Inside,
            );
        }
        if let Some(completion) = &self.completion {
            let clicked = if keys.open {
                suggestion_popup(
                    ui,
                    l,
                    input_id,
                    rect,
                    completion.kind,
                    completion.title,
                    completion.items,
                    keys,
                    completion.avatar,
                )
            } else {
                None
            };
            events.chosen = keys.chosen.or(clicked);
        }
        if self
            .agent
            .as_ref()
            .is_some_and(|agent| agent.busy && agent.escape.stops(input_id))
            && ui.input(|input| input.key_pressed(egui::Key::Escape))
        {
            events.stop = Some(StopPress::of(ui));
        }
        events
    }

    /// 下の段: 左から「添付 → 追加フォルダ」、右は「予約 → 中断（作業中だけ） → 送信」。無い道具は詰める。送信は、作業中に
    /// 送る物が無くても右端に残して押せない形にする（送って欄が空になったところへ中断が来ると、ダブルクリックの 2 回目で
    /// 作業が止まるため）。
    fn toolbar(
        &self,
        ui: &mut Ui,
        l: &L10n,
        schedule_custom: &mut String,
        events: &mut ComposerEvents,
    ) {
        // 下の段の内側は左右 8（本文の左 12 より 4 外。ボタンの箱は 32 でもアイコンは 18 なので、本文の頭の近くにそろう）。
        let (row, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), TOOLBAR_HEIGHT),
            Sense::hover(),
        );
        let row = Rect::from_min_max(row.min - Vec2::new(tokens::SP_4, 0.0), row.max);
        // 子の Ui にして、4 はみ出した分で欄の枠まで広げない。
        let ui = &mut ui.new_child(
            egui::UiBuilder::new()
                .max_rect(row)
                .layout(Layout::left_to_right(Align::Center)),
        );
        ui.spacing_mut().item_spacing.x = tokens::SP_4;
        // 添付（どこでも）。
        if icon_button(
            ui,
            Icon::Paperclip,
            ButtonStyle::Ghost,
            &l.t("attach_button"),
            true,
        )
        .clicked()
            && let Some(paths) = rfd::FileDialog::new().pick_files()
        {
            events.picked_files.extend(paths);
        }
        if let Some(agent) = &self.agent {
            let tip = if agent.folders.is_empty() {
                l.t("added_folders_tip")
            } else {
                l.t("added_folders_count")
                    .replace("{n}", &agent.folders.len().to_string())
            };
            // ボタンの形を状態の表示に使わない。追加のフォルダがあることは、右上の点で示す。
            let response = opener_button(ui, Icon::Folder, ButtonStyle::Ghost, &tip, true);
            if !agent.folders.is_empty() {
                let half = status_ui::DOT_SMALL / 2.0;
                let center = response.rect.right_top() + Vec2::new(-half, half);
                status_ui::paint_small_dot(ui, center, theme::IDE, theme::BG_INPUT);
            }
            events.folder = added_folders_menu(&response, l, agent.folders);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = tokens::SP_4;
            let working = self.agent.as_ref().filter(|agent| agent.busy);
            // 右から並べるので、送信を先に置く。
            let tip = if working.is_some() {
                "send_queue_tip"
            } else {
                "send_tip"
            };
            events.submit |= icon_button(
                ui,
                Icon::Send,
                // 隣のボタンと同じ控えめの形にする（紫の主のボタンは、ダイアログとカードの決定だけ）。
                ButtonStyle::Ghost,
                &l.t(tip),
                self.can_send,
            )
            .clicked();
            if let Some(agent) = working {
                let tip = if agent.next_waits {
                    "cancel_then_next"
                } else {
                    "cancel"
                };
                if icon_button(ui, Icon::Stop, ButtonStyle::Stop, &l.t(tip), true).clicked() {
                    events.stop = Some(StopPress::of(ui));
                }
            }
            let response = opener_button(
                ui,
                Icon::Schedule,
                ButtonStyle::Ghost,
                &l.t("schedule_send"),
                self.can_schedule,
            );
            if let Some(at) = schedule_menu(&response, l, schedule_custom) {
                events.schedule_at = Some(at);
            }
        });
    }
}

/// このフレームの貼り付けがファイル（Finder でコピーした物）なら、本文に入れる前に抜き取って返します。⌘⇧V（文字のまま
/// 貼る）で頼んだ貼り付けは抜き取らず、名前の文のまま入れます。
fn take_pasted_files(ui: &Ui) -> Vec<PathBuf> {
    let pasted =
        |event: &egui::Event| matches!(event, egui::Event::Paste(_) | egui::Event::PasteImage(_));
    if !ui.input(|input| input.events.iter().any(pasted)) || plain_paste_requested(ui.ctx()) {
        return Vec::new();
    }
    let files = crate::file_drop::clipboard_files();
    if !files.is_empty() {
        ui.input_mut(|input| input.events.retain(|event| !pasted(event)));
    }
    files
}

/// 画面に落としたファイル。`area` があれば、その中に落としたものだけ。
/// エディタの枠に落としたものはエディタが開くので受けません（`file_drop`）。
fn dropped_files(ui: &Ui, area: Option<Rect>) -> Vec<PathBuf> {
    crate::file_drop::for_composer(ui.ctx(), area)
}

/// 貼った画像（文字の無い画像だけをクリップボードに持っているとき、egui が渡す）を、PNG にして返します。
/// PNG にできないものは理由を返します（大きさは、添える側 `attach_loaded` が見る）。
fn pasted_images(ui: &Ui) -> Vec<Result<Image, String>> {
    let images: Vec<Arc<egui::ColorImage>> = ui.input(|input| {
        input
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::PasteImage(image) => Some(image.clone()),
                _ => None,
            })
            .collect()
    });
    images
        .iter()
        .enumerate()
        .map(|(index, image)| encode_png(image, index))
        .collect()
}

/// 貼った画像を PNG にします（名前は「貼り付け-n.png」ではなく、言語によらない名前にする）。
fn encode_png(image: &egui::ColorImage, index: usize) -> Result<Image, String> {
    let name = format!("pasted-{}.png", index + 1);
    let [width, height] = image.resolution();
    let rgba: Vec<u8> = image
        .pixels()
        .iter()
        .flat_map(|pixel| pixel.to_srgba_unmultiplied())
        .collect();
    let buffer =
        image::RgbaImage::from_raw(width as u32, height as u32, rgba).ok_or_else(|| {
            format!(
                "{name}: {}",
                crate::locale::text("attach_problem_unreadable_image")
            )
        })?;
    let mut data = Vec::new();
    buffer
        .write_to(
            &mut std::io::Cursor::new(&mut data),
            image::ImageFormat::Png,
        )
        .map_err(|error| format!("{name}: {error}"))?;
    Ok(Image {
        name,
        media_type: "image/png",
        data,
    })
}

/// 入力欄の中のチップの並び: 添付（画像はサムネイル 56×56、ほかは名前つきのチップ 200×56）に続けて、貼り付けのチップ
/// （200×56）を折り返して並べます。右上の × を押した（添付の位置, 貼り付けの位置）を返します。
fn chips(
    ui: &mut Ui,
    l: &L10n,
    attachments: &[Attachment],
    pastes: &[String],
) -> (Option<usize>, Option<usize>) {
    let mut remove_image = None;
    let mut remove_paste = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
        for (index, attachment) in attachments.iter().enumerate() {
            let removed = match attachment {
                Attachment::Image(image) => thumbnail(ui, l, image),
                Attachment::File(file) => file_chip(ui, l, file),
            };
            if removed {
                remove_image = Some(index);
            }
        }
        for (index, text) in pastes.iter().enumerate() {
            if paste_chip(ui, l, text) {
                remove_paste = Some(index);
            }
        }
    });
    (remove_image, remove_paste)
}

/// チップの枠（角丸 `R_MD`・枠 `BORDER_STRONG`）。
fn chip_border(ui: &Ui, rect: Rect) {
    ui.painter().rect_stroke(
        rect,
        tokens::radius(tokens::R_MD),
        Stroke::new(1.0, theme::BORDER_STRONG),
        egui::StrokeKind::Inside,
    );
}

/// チップの右上に重ねる ×（キーでもたどれるよう、乗せていなくても出す。地を敷いて絵の上でも見えるようにする）。
/// 押されたら `true`。
fn chip_close(ui: &mut Ui, l: &L10n, rect: Rect, label_key: &str) -> bool {
    let close = Rect::from_min_size(
        rect.right_top() + Vec2::new(-tokens::CTL_SM - THUMB_CLOSE_INSET, THUMB_CLOSE_INSET),
        Vec2::splat(tokens::CTL_SM),
    );
    ui.painter()
        .rect_filled(close, tokens::radius(tokens::R_XS), theme::BG_PANEL);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(close));
    icon_button(
        &mut child,
        Icon::Close,
        ButtonStyle::Small,
        &l.t(label_key),
        true,
    )
    .clicked()
}

/// 添付のサムネイル（56×56）。× が押されたら `true`。
fn thumbnail(ui: &mut Ui, l: &L10n, image: &Image) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(tokens::CHIP_THUMB), Sense::hover());
    let radius = tokens::radius(tokens::R_MD);
    match thumbnail_texture(ui.ctx(), image) {
        Some(texture) => {
            egui::Image::from_texture((texture.id(), Vec2::splat(tokens::CHIP_THUMB)))
                .corner_radius(radius)
                .paint_at(ui, rect);
        }
        None => {
            ui.painter().rect_filled(rect, radius, theme::BG_SURFACE);
            Icon::File.paint(ui, rect.center(), IconSize::Large, theme::TEXT_SECONDARY);
        }
    }
    chip_border(ui, rect);
    let label = l.t("attach_image").replace("{name}", &image.name);
    response.widget_info(|| WidgetInfo::labeled(Role::Image, true, &label));
    response.tip(&image.name);
    chip_close(ui, l, rect, "attach_remove")
}

/// 添えたファイルのチップ: 上の段に名前、下の段に種類のアイコン 14＋種類と大きさ（コピー中は「コピー中 n%」と下の辺の
/// 棒）。並びは投稿のファイルのカードとそろえます。× が押されたら `true`。
fn file_chip(ui: &mut Ui, l: &L10n, file: &Copying) -> bool {
    let copying = file.state() == State::Copying;
    // 見分けるのも裏の糸なので、添えた直後はまだ種類が分からない。
    let info = file.info();
    let caption = if copying {
        let percent = (file.share() * 100.0).floor() as u32;
        l.t("attach_copying").replace("{n}", &percent.to_string())
    } else {
        info.map(|info| attach::info_line(l, &info))
            .unwrap_or_default()
    };
    let icon = info.map_or(Icon::File, |info| info.kind.icon());
    let (rect, response) = text_chip(ui, icon, &caption, |ui, width| {
        let font = tokens::TextRole::Label.font();
        let name = list::middle_ellipsis(ui, file.name(), &font, width);
        one_line(ui, &name, font, width)
    });
    if copying {
        // 角の丸みの内側に、進んだ分だけ引く。
        let inset = f32::from(tokens::R_MD);
        let from = egui::pos2(rect.left() + inset, rect.bottom() - tokens::SP_2);
        let length = (rect.width() - inset * 2.0) * file.share().clamp(0.0, 1.0);
        ui.painter().line_segment(
            [from, from + Vec2::new(length, 0.0)],
            Stroke::new(tokens::SP_2, theme::TEXT_SECONDARY),
        );
    }
    let label = l.t("attach_file").replace("{name}", file.name());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
    response.tip(format!("{}\n{caption}", file.name()));
    chip_close(ui, l, rect, "attach_remove")
}

/// 貼り付けのチップ: 上の段に冒頭の 1 行、下の段に File 14＋「n 行」。
/// 乗せると中身の頭を出します。× が押されたら `true`。
fn paste_chip(ui: &mut Ui, l: &L10n, text: &str) -> bool {
    let lines = l
        .t("paste_chip_lines")
        .replace("{n}", &line_count(text).to_string());
    let (rect, response) = text_chip(ui, Icon::File, &lines, |ui, width| {
        one_line(ui, &paste_head(text), tokens::TextRole::Label.font(), width)
    });
    let label = l.t("paste_chip").replace("{lines}", &lines);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
    response.tip(paste_tip(text));
    chip_close(ui, l, rect, "paste_chip_remove")
}

/// 字のチップの骨組み（200×56・地 `BG_SURFACE`）: 上の段に `head`（使える幅を渡す）、下の段にアイコン 14＋補足。
fn text_chip(
    ui: &mut Ui,
    icon: Icon,
    caption: &str,
    head: impl FnOnce(&Ui, f32) -> Arc<egui::Galley>,
) -> (Rect, egui::Response) {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(tokens::CHIP_PASTE_W, tokens::CHIP_THUMB),
        Sense::hover(),
    );
    ui.painter()
        .rect_filled(rect, tokens::radius(tokens::R_MD), theme::BG_SURFACE);
    chip_border(ui, rect);
    // 中身は部品を置かずに描く（× の子の Ui と id をぶつけない）。× の分は右を空ける。
    let inner = Rect::from_min_max(
        rect.min + Vec2::splat(tokens::SP_8),
        rect.max
            - Vec2::new(
                tokens::CTL_SM + THUMB_CLOSE_INSET + tokens::SP_4,
                tokens::SP_8,
            ),
    );
    let icon_size = IconSize::Small;
    let icon_center = egui::pos2(
        inner.left() + icon_size.px() / 2.0,
        inner.bottom() - icon_size.px() / 2.0,
    );
    icon.paint(ui, icon_center, icon_size, theme::TEXT_SECONDARY);
    let caption = one_line(
        ui,
        caption,
        tokens::TextRole::Caption.font(),
        inner.width() - icon_size.px() - tokens::SP_4,
    );
    ui.painter().galley(
        egui::pos2(
            inner.left() + icon_size.px() + tokens::SP_4,
            icon_center.y - caption.size().y / 2.0,
        ),
        caption,
        theme::TEXT_SECONDARY,
    );
    let head = head(ui, inner.width());
    ui.painter()
        .galley(inner.left_top(), head, theme::TEXT_PRIMARY);
    (rect, response)
}

/// 幅に収まらない分を「…」で省いた 1 行の文。
pub(super) fn one_line(ui: &Ui, text: &str, font: FontId, width: f32) -> Arc<egui::Galley> {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, theme::TEXT_PRIMARY);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

/// 貼り付けた文の行数（終わりの改行は数えない）。
fn line_count(text: &str) -> usize {
    text.lines().count().max(1)
}

/// チップに出す冒頭（最初の空でない行を `PASTE_HEAD_CHARS` 字まで）。
fn paste_head(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    crate::tools::truncate_chars(line.trim(), PASTE_HEAD_CHARS)
}

/// チップに乗せたときに出す中身（頭の `PASTE_TIP_LINES` 行。続きがあれば「…」）。
fn paste_tip(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().take(PASTE_TIP_LINES + 1).collect();
    if lines.len() > PASTE_TIP_LINES {
        lines.truncate(PASTE_TIP_LINES);
        lines.push("…");
    }
    lines.join("\n")
}

/// 長い貼り付け（`PASTE_CHIP_CHARS` 字より多いか、`PASTE_CHIP_LINES` 行以上）か。
pub(super) fn is_long_paste(text: &str) -> bool {
    text.chars().count() > PASTE_CHIP_CHARS || line_count(text) >= PASTE_CHIP_LINES
}

/// このフレームの貼り付けのうち、長いものを本文に入れる前に抜き取って返します（チップにする）。
/// 短いものは残し、今までどおり本文に入ります。⌘⇧V で頼んだ貼り付けは、長くても本文に入れます。
fn take_long_pastes(ui: &Ui) -> Vec<String> {
    let has_paste = ui.input(|input| {
        input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::Paste(_)))
    });
    if !has_paste || take_plain_paste_request(ui.ctx()) {
        return Vec::new();
    }
    ui.input_mut(|input| {
        let mut taken = Vec::new();
        input.events.retain(|event| match event {
            egui::Event::Paste(text) if is_long_paste(text) => {
                taken.push(text.clone());
                false
            }
            _ => true,
        });
        taken
    })
}

/// キーを持っていた入力欄の本文の id を覚える所（入力欄の外での ⌘⇧V を、ほかの欄に残すため）。
fn composer_focus_id() -> egui::Id {
    egui::Id::unique("composer_focus")
}

/// この入力欄の本文にキーがあることを覚えます。
fn remember_focus(ctx: &egui::Context, input_id: egui::Id) {
    ctx.data_mut(|data| data.insert_temp(composer_focus_id(), input_id));
}

/// いま入力欄（Composer の本文）のどれかにキーがあるか。最後にキーを持った入力欄が、今もキーを持っているかで見ます。
pub(super) fn has_focus(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<egui::Id>(composer_focus_id()))
        .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
}

/// ⌘⇧V（文字のまま貼る）: 窓にクリップボードの文を貼るよう頼み、届いた貼り付けをチップにしない印を置きます。
/// 貼り付けは次のフレームに `Event::Paste` で届き、フォーカスのある入力欄がカーソルの所に入れます。
pub(super) fn request_plain_paste(ctx: &egui::Context) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| data.insert_temp(plain_paste_id(), frame));
    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
}

/// ⌘⇧V の印が置いてあるか（テストで、入力欄の外では置かないことを確かめる）。
#[cfg(test)]
pub(super) fn plain_paste_pending(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<u64>(plain_paste_id()).is_some())
}

/// ⌘⇧V の印が生きているか（取らない。ファイルの貼り付けを名前の文のまま入れるかを見る）。
fn plain_paste_requested(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<u64>(plain_paste_id()))
        .is_some_and(|frame| ctx.cumulative_frame_nr().saturating_sub(frame) <= PLAIN_PASTE_FRAMES)
}

/// ⌘⇧V の印を取ります。頼んでから `PLAIN_PASTE_FRAMES` フレームの内なら `true`（古い印は捨てる）。
fn take_plain_paste_request(ctx: &egui::Context) -> bool {
    ctx.data_mut(|data| data.remove_temp::<u64>(plain_paste_id()))
        .is_some_and(|frame| ctx.cumulative_frame_nr().saturating_sub(frame) <= PLAIN_PASTE_FRAMES)
}

/// 送る文: 本文に、貼り付けた文を貼った順に続けます（間は空行 1 つ。エージェントに届く中身を欠かさない）。
/// 本文が空なら貼り付けた文だけ。
pub(super) fn with_pastes(text: &str, pastes: &[String]) -> String {
    std::iter::once(text)
        .chain(pastes.iter().map(String::as_str))
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(PASTE_SEPARATOR)
}

/// 添付の画像の絵（描く大きさに縮めて切り抜き、中身ごとに覚えておく）。読めなければ `None`。
fn thumbnail_texture(ctx: &egui::Context, image: &Image) -> Option<egui::TextureHandle> {
    let key = thumbnail_key(image);
    let data = &image.data;
    if let Some(found) = ctx.data(|memory| memory.get_temp::<Option<egui::TextureHandle>>(key)) {
        return found;
    }
    let pixels = (tokens::CHIP_THUMB * ctx.pixels_per_point()).ceil() as u32;
    let texture = image::load_from_memory(data).ok().map(|decoded| {
        let fitted = decoded
            .resize_to_fill(pixels, pixels, image::imageops::FilterType::Triangle)
            .to_rgba8();
        let size = [fitted.width() as usize, fitted.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, fitted.as_raw());
        ctx.load_texture(
            format!("composer-thumbnail-{}", image.name),
            color,
            egui::TextureOptions::LINEAR,
        )
    });
    ctx.data_mut(|memory| memory.insert_temp(key, texture.clone()));
    texture
}

/// サムネイルの絵を覚えておく所の鍵（名前と中身から）。
fn thumbnail_key(image: &Image) -> egui::Id {
    let data = &image.data;
    let sample = THUMB_SAMPLE_BYTES.min(data.len());
    egui::Id::unique((
        "composer_thumbnail",
        &image.name,
        data.len(),
        &data[..sample],
        &data[data.len() - sample..],
    ))
}

/// 外した・送った添付のサムネイルの絵を忘れます（egui の一時データに残したままにしない）。
pub(super) fn forget_thumbnails<'a>(
    ctx: &egui::Context,
    images: impl IntoIterator<Item = &'a Image>,
) {
    ctx.data_mut(|memory| {
        for image in images {
            memory.remove::<Option<egui::TextureHandle>>(thumbnail_key(image));
        }
    });
}

// ---- ComposerTray ----

/// 入力欄の上に積む所（答えを待つカード → 予約 → 行へのコメント → フォルダのチップ）。
/// 間は `SP_8`。高さは画面の 60% までで、超えたら積んだ所だけをスクロールし、入力欄は動かしません。
/// 何も積まなければ場所を取らず、積んだときだけ入力欄との間を `SP_8` 空けます。
///
/// `column` は会話と入力欄で分け合う高さ、`input_id` は下に続く入力欄の ID です。低いウィンドウで入力欄が下に
/// はみ出さないよう、入力欄の高さ（前のフレームで描いた高さ）を引いた残りも上限にします。
/// 積んだ物の高さを引いた残りは、入力欄が使ってよい高さとして渡します（長い下書きは欄の中でスクロールする）。
pub(super) fn tray<R>(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    input_id: egui::Id,
    column: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let input: f32 = ui
        .data(|data| data.get_temp(height_id(input_id)))
        .unwrap_or(0.0);
    let room = column - input_frame().total_margin().sum().y - input - tokens::SP_8;
    let share = ui.ctx().content_rect().height() * TRAY_MAX_SHARE;
    let limit = share.min(room).max(TRAY_MIN);
    let output = egui::ScrollArea::vertical()
        .id_salt(id)
        // 下の枠の中では使える高さが前のフレームの高さになるので、溢れたときは上限まで取らせて切れないようにする。
        .max_height(limit)
        .min_scrolled_height(limit)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = tokens::SP_8;
            add(ui)
        });
    let mut stacked = output.content_size.y.min(share);
    if stacked > 0.0 {
        ui.add_space(tokens::SP_8);
        stacked += tokens::SP_8;
    }
    let left = column - input_frame().total_margin().sum().y - stacked;
    ui.data_mut(|data| data.insert_temp(room_id(input_id), left));
    output.inner
}

/// 入力欄の高さを覚える所の ID（`tray` が次のフレームで引く）。
fn height_id(input_id: egui::Id) -> egui::Id {
    input_id.with("height")
}

/// 入力欄が使ってよい高さを渡す所の ID（`tray` が書き、同じフレームの入力欄が読む）。
fn room_id(input_id: egui::Id) -> egui::Id {
    input_id.with("room")
}

/// 下書きを見せる高さの上限。`room` に収まる行数ぶんで、最小の行数は必ず見せます。
fn draft_height(room: f32, min_rows: usize) -> f32 {
    let line = tokens::TextRole::Chat.line_height();
    (room / line).floor().max(min_rows as f32) * line
}

/// やることのトレイの見出しで、リストの名前に使ってよい幅の割合（数といまのカードを押し出さないため）。
const TODO_NAME_SHARE: f32 = 0.4;

/// やることのトレイで押されたこと。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TodoAction {
    /// 見出しを押した（カードの一覧を開く・畳む）。
    Toggle,
    /// カードの行を押した（右のメモを開く）。
    OpenMemo,
}

/// やることの進み具合の箱（一覧の箱と同じ地・枠・角）。見出しの行 28: 開け閉めの矢印 14 → Checklist 14 →
/// 「リストの名前 2/5」12 `TEXT_SECONDARY` → 畳んでいるときは、いま取り組んでいるカード 12 `TEXT_PRIMARY`。
/// 開いているときは、閉じていないカードを行 28 で並べる（済み CheckCircle `OK`・いま ArrowRight `TEXT_PRIMARY`・
/// まだ 空の丸 `TEXT_TERTIARY`）。いまの行は字 `TEXT_PRIMARY`、ほかは `TEXT_SECONDARY` で、字の明るさで分ける
/// （紫 `IDE` は選択とフォーカスだけの色なので使わない）。印はどれも動かさない（描き直しを続けない）。
/// 行はどこを押してもメモを開く。
pub(super) fn tray_todo(
    ui: &mut Ui,
    l: &L10n,
    progress: &crate::memo::TodoProgress,
    open: bool,
) -> Option<TodoAction> {
    use crate::memo::TodoMark;
    let mut action = None;
    let title = format!("{} {}/{}", progress.name, progress.done, progress.total);
    ui.scope_builder(egui::UiBuilder::new().accessibility_label(&title), |ui| {
        Frame::new()
            .fill(theme::BG_PANEL)
            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
            .corner_radius(tokens::radius(tokens::R_MD))
            .inner_margin(Margin::symmetric(tokens::SP_8 as i8, 0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let width = ui.available_width();
                let head = ui
                    .scope_builder(
                        egui::UiBuilder::new()
                            .id_salt(("todo_head", progress.list))
                            .sense(Sense::click()),
                        |ui| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(width, tokens::ROW_SM),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = tokens::SP_8;
                                    let chevron = if open {
                                        Icon::ChevronDown
                                    } else {
                                        Icon::ChevronRight
                                    };
                                    chevron.show(ui, IconSize::Small, theme::TEXT_TERTIARY);
                                    Icon::Checklist.show(
                                        ui,
                                        IconSize::Small,
                                        theme::TEXT_SECONDARY,
                                    );
                                    // 字は選べないようにして、見出しのどこを押しても開け閉めできるようにする。
                                    // 長いリストの名前は、数といまのカードを押し出さないよう、名前の側を切り詰める。
                                    let name_max = ui.available_width() * TODO_NAME_SHARE;
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(name_max, tokens::ROW_SM),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(first_line(&progress.name))
                                                        .font(tokens::TextRole::Label.font())
                                                        .color(theme::TEXT_SECONDARY),
                                                )
                                                .selectable(false)
                                                .truncate(),
                                            );
                                        },
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{}/{}",
                                                progress.done, progress.total
                                            ))
                                            .font(tokens::TextRole::Label.font())
                                            .color(theme::TEXT_SECONDARY),
                                        )
                                        .selectable(false),
                                    );
                                    if !open && let Some(current) = progress.current() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(first_line(current))
                                                    .font(tokens::TextRole::Label.font())
                                                    .color(theme::TEXT_PRIMARY),
                                            )
                                            .selectable(false)
                                            .truncate(),
                                        );
                                    }
                                },
                            );
                        },
                    )
                    .response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .tip(if open {
                        l.t("todo_tray_fold")
                    } else {
                        l.t("todo_tray_unfold")
                    });
                head.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::Button, true, open, &title)
                });
                if head.clicked() {
                    action = Some(TodoAction::Toggle);
                }
                if !open {
                    return;
                }
                for (card, mark) in &progress.cards {
                    let top = ui.cursor().top();
                    ui.painter().hline(
                        ui.max_rect().x_range(),
                        top,
                        Stroke::new(1.0, theme::BORDER_SUBTLE),
                    );
                    // 行のどこを押してもメモを開けるよう、先に押せる場所を取る。
                    let row = ui
                        .scope_builder(
                            egui::UiBuilder::new()
                                .id_salt(("todo_card", progress.list, card.as_str()))
                                .sense(Sense::click()),
                            |ui| {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(width, tokens::ROW_SM),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                                        // 見出しの矢印の幅だけ下げて、Checklist の下に印をそろえる。
                                        ui.add_space(IconSize::Small.px() + tokens::SP_8);
                                        let text = match mark {
                                            TodoMark::Done => {
                                                Icon::CheckCircle.show(
                                                    ui,
                                                    IconSize::Small,
                                                    theme::OK,
                                                );
                                                theme::TEXT_SECONDARY
                                            }
                                            TodoMark::Current => {
                                                Icon::ArrowRight.show(
                                                    ui,
                                                    IconSize::Small,
                                                    theme::TEXT_PRIMARY,
                                                );
                                                theme::TEXT_PRIMARY
                                            }
                                            TodoMark::Pending => {
                                                let (rect, _) = ui.allocate_exact_size(
                                                    Vec2::splat(IconSize::Small.px()),
                                                    Sense::hover(),
                                                );
                                                ui.painter().circle_stroke(
                                                    rect.center(),
                                                    tokens::PENDING_RING_RADIUS,
                                                    Stroke::new(1.0, theme::TEXT_TERTIARY),
                                                );
                                                theme::TEXT_SECONDARY
                                            }
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(first_line(card))
                                                    .font(tokens::TextRole::Label.font())
                                                    .color(text),
                                            )
                                            .selectable(false)
                                            .truncate(),
                                        );
                                    },
                                );
                            },
                        )
                        .response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .tip(card);
                    row.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, card));
                    if row.clicked() {
                        action = Some(TodoAction::OpenMemo);
                    }
                }
            });
    });
    action
}

/// 一覧の箱の 1 行の右に出す操作。`id` は押されたときに返すもの（画面の字で判定しないため）。
pub(super) struct TrayButton<T> {
    pub id: T,
    pub icon: Icon,
    pub label: String,
    pub enabled: bool,
    /// 押すと予約のメニューを開く（時刻を変える）。
    pub opens_schedule: bool,
    pub danger: bool,
}

/// 一覧の箱の 1 行。
pub(super) struct TrayRow<T> {
    /// 並びに左右されない行の ID。押す間にひとりでに行が減る・並びが変わる一覧で付け、押し始めた行と別の行が押されたことに
    /// しないようにします。
    pub id: Option<egui::Id>,
    /// いちばん左の種類のアイコン 14（`TEXT_SECONDARY`。タスクの種類など）。
    pub icon: Option<Icon>,
    /// 左の時刻など（等幅 `TEXT_SECONDARY`）。
    pub lead: Option<String>,
    /// 逃したもの（`DANGER` の AlertCircle＋「逃した」を左に出す）。
    pub missed: bool,
    /// 送る途中の様子（「手が空くのを待っています」など）。時刻の右に、ぐるぐる 12 と 11 `TEXT_SECONDARY` で出す。
    pub status: Option<String>,
    pub text: String,
    /// 乗せたときに出す全文。
    pub tip: String,
    pub buttons: Vec<TrayButton<T>>,
}

/// 一覧の箱で押されたこと。
pub(super) enum TrayAction<T> {
    /// 行の操作（行の位置と操作の id）。
    Button(usize, T),
    /// 時刻を変えるメニューで選んだ時刻（行の位置と操作の id）。
    Schedule(usize, T, u64),
    /// 行の文を押した（行へのコメントなら、その行を開く）。
    Open(usize),
}

/// 一覧の箱（予約・行へのコメント）: 地 `BG_PANEL`・枠 `BORDER_STRONG`・`R_MD`。見出しの行 28（アイコン 14＋
/// 「予約 2」12 `TEXT_SECONDARY`、右に補足）、行 28（区切り `BORDER_SUBTLE`）、行の右に小さなアイコンボタン。
pub(super) fn tray_list<T: Copy>(
    ui: &mut Ui,
    l: &L10n,
    head: (Icon, &str, Option<&str>),
    rows: &[TrayRow<T>],
    schedule_custom: &mut String,
) -> Option<TrayAction<T>> {
    tray_list_with_start(ui, l, head, None, rows, schedule_custom).0
}

/// `tray_list` の見出しの右端に、止めている一覧を始める操作（Play＋文字 `start`、高さ 20）を出せる形。押したかも返します。
pub(super) fn tray_list_with_start<T: Copy>(
    ui: &mut Ui,
    l: &L10n,
    (icon, title, note): (Icon, &str, Option<&str>),
    start: Option<&str>,
    rows: &[TrayRow<T>],
    schedule_custom: &mut String,
) -> (Option<TrayAction<T>>, bool) {
    let mut action = None;
    let mut started = false;
    // 箱を題の名前の付いた領域にする（読み上げと、テストで箱の中に絞るため）。
    ui.scope_builder(egui::UiBuilder::new().accessibility_label(title), |ui| {
        Frame::new()
            .fill(theme::BG_PANEL)
            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
            .corner_radius(tokens::radius(tokens::R_MD))
            .inner_margin(Margin::symmetric(tokens::SP_8 as i8, 0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let width = ui.available_width();
                ui.allocate_ui_with_layout(
                    Vec2::new(width, tokens::ROW_SM),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                        icon.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                        ui.label(
                            RichText::new(format!("{title} {}", rows.len()))
                                .font(tokens::TextRole::Label.font())
                                .color(theme::TEXT_SECONDARY),
                        );
                        if note.is_some() || start.is_some() {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if let Some(start) = start {
                                    let button = crate::icons::Button::new(
                                        Icon::Play,
                                        start,
                                        ButtonTone::Primary,
                                    );
                                    started = button.small().show(ui).clicked();
                                }
                                let Some(note) = note else {
                                    return;
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(note)
                                            .font(tokens::TextRole::Caption.font())
                                            .color(theme::TEXT_TERTIARY),
                                    )
                                    .truncate(),
                                );
                            });
                        }
                    },
                );
                for (index, row) in rows.iter().enumerate() {
                    let top = ui.cursor().top();
                    ui.painter().hline(
                        ui.max_rect().x_range(),
                        top,
                        Stroke::new(1.0, theme::BORDER_SUBTLE),
                    );
                    let mut draw = |ui: &mut Ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(width, tokens::ROW_SM),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                                if let Some(icon) = row.icon {
                                    icon.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                                }
                                if row.missed {
                                    Icon::AlertCircle.show(ui, IconSize::Small, theme::DANGER);
                                    ui.label(
                                        RichText::new(l.t("schedule_missed_short"))
                                            .font(tokens::TextRole::Caption.font())
                                            .color(theme::DANGER),
                                    );
                                }
                                if let Some(lead) = &row.lead {
                                    ui.label(
                                        RichText::new(lead)
                                            .font(tokens::TextRole::MonoSmall.font())
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                }
                                if let Some(status) = &row.status {
                                    // 送る途中（時刻が来て、送るのを待っている）。ぐるぐる 12 と字で出す。
                                    crate::status_ui::spinner(
                                        ui,
                                        crate::status_ui::SpinnerSize::Small,
                                    );
                                    ui.label(
                                        RichText::new(status)
                                            .font(tokens::TextRole::Caption.font())
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = tokens::SP_2;
                                    // 右から並べるので、逆の順に置く。
                                    for button in row.buttons.iter().rev() {
                                        let style = if button.danger {
                                            ButtonStyle::SmallDanger
                                        } else {
                                            ButtonStyle::Small
                                        };
                                        if button.opens_schedule {
                                            let response = opener_button(
                                                ui,
                                                button.icon,
                                                style,
                                                &button.label,
                                                button.enabled,
                                            );
                                            if let Some(at) =
                                                schedule_menu(&response, l, schedule_custom)
                                            {
                                                action = Some(TrayAction::Schedule(
                                                    index, button.id, at,
                                                ));
                                            }
                                        } else if icon_button(
                                            ui,
                                            button.icon,
                                            style,
                                            &button.label,
                                            button.enabled,
                                        )
                                        .clicked()
                                        {
                                            action = Some(TrayAction::Button(index, button.id));
                                        }
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        let label = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(first_line(&row.text))
                                                        .font(tokens::TextRole::Label.font())
                                                        .color(theme::TEXT_PRIMARY),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                            .tip(&row.tip);
                                        if label.clicked() {
                                            action = Some(TrayAction::Open(index));
                                        }
                                    });
                                });
                            },
                        );
                    };
                    match row.id {
                        Some(id) => {
                            ui.scope_builder(egui::UiBuilder::new().scope_id(id), draw);
                        }
                        None => draw(ui),
                    }
                }
            });
    });
    (action, started)
}

/// 予約の一覧の行の操作。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ScheduleButton {
    /// 今すぐ送る（Send）。
    SendNow,
    /// 時刻を変える（Schedule。予約のメニューを開く）。
    Move,
    /// 取り消す（Close）。
    Cancel,
}

/// 予約の行の右に並べる操作（今すぐ送る・時刻を変える・取り消す）。`movable` が偽なら、送る途中なので前の 2 つを押せない。
pub(super) fn schedule_buttons(l: &L10n, movable: bool) -> Vec<TrayButton<ScheduleButton>> {
    vec![
        TrayButton {
            id: ScheduleButton::SendNow,
            icon: Icon::Send,
            label: l.t("schedule_send_now"),
            enabled: movable,
            opens_schedule: false,
            danger: false,
        },
        TrayButton {
            id: ScheduleButton::Move,
            icon: Icon::Schedule,
            label: l.t("schedule_move"),
            enabled: movable,
            opens_schedule: true,
            danger: false,
        },
        TrayButton {
            id: ScheduleButton::Cancel,
            icon: Icon::Close,
            label: l.t("schedule_cancel"),
            enabled: true,
            opens_schedule: false,
            danger: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 長い貼り付けの境目は_800字より多いか4行以上() {
        assert!(!is_long_paste("一行"));
        assert!(!is_long_paste("1\n2\n3"));
        assert!(is_long_paste("1\n2\n3\n4"));
        assert!(!is_long_paste(&"x".repeat(PASTE_CHIP_CHARS)));
        assert!(is_long_paste(&"x".repeat(PASTE_CHIP_CHARS + 1)));
        // 字の数で数える（日本語でもバイトで数えない）。
        assert!(!is_long_paste(&"あ".repeat(PASTE_CHIP_CHARS)));
    }

    #[test]
    fn 送る文は本文に貼った順に続け_空のものは挟まない() {
        let pastes = ["A\nB".to_owned(), "C".to_owned()];
        assert_eq!(with_pastes("見て", &pastes), "見て\n\nA\nB\n\nC");
        assert_eq!(with_pastes("", &pastes), "A\nB\n\nC");
        assert_eq!(with_pastes("見て", &[]), "見て");
        assert_eq!(with_pastes("  ", &["  ".to_owned()]), "");
    }

    #[test]
    fn チップの冒頭と乗せたときの中身() {
        assert_eq!(paste_head("\n  \n  一行目  \n二行目"), "一行目");
        let long: String = (1..=20).map(|n| format!("{n}\n")).collect();
        let tip = paste_tip(&long);
        assert_eq!(tip.lines().count(), PASTE_TIP_LINES + 1);
        assert!(tip.ends_with('…'));
        assert_eq!(line_count(&long), 20);
    }
}
