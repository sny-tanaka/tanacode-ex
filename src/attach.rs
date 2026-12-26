//! 人が添えるファイル: 入力欄で持つ形・添える道（選ぶ窓・ドラッグ・貼り付け）・送るときの置き方・カード。
//!
//! - 小さな画像（`attachment::fits`）は中身をメモリに持ち、今までどおり依頼に添えてモデルに見せます。
//! - ほかの物（どんな種類も、大きな画像も）は、添えたときに置き場へ写し（`post_file`）、エージェントには場所を文で
//!   渡します。種類でも大きさでも断りません。断るのは、読めない物と、1 回に添える数（[`MAX_FILES`]）を超えた分だけです。
//! - フォルダは写さず、パスを入力欄の文に入れます（tanacode の入力欄にフォルダを落としたときと同じ）。
//!
//! `app` の子のモジュールで、添える道の決まりはここだけに置きます。

use super::composer::ComposerKey;
use super::*;
use crate::attachment::Image;
use crate::channel::Attached;
pub(super) use crate::post_file::Shown;
use crate::post_file::{self, Copying, State};
use crate::remote_app::{PhoneFile, SendOutcome};

/// 1 つの依頼・投稿に添えられる数。
pub(super) const MAX_FILES: usize = crate::attachment::MAX_IMAGES;

/// 順番を待つ依頼に添えた画像の写しの頭（始めたら消す）。
const QUEUE_HEAD: &str = "queued";

/// 受け箱に積み直した `/名前` の依頼の画像の写しの頭（始めたら消す）。
pub(super) const SKILL_HEAD: &str = "skill";

/// 置き場にある、受け箱の依頼の画像の写し（`queued-`・`skill-`）のうち、どこからも指されない物を消します（起動したときの
/// 片付け）。使っているか（`used`）を 1 つでも確かめられなければ、何も消しません。許しを待って始め直す `/名前` の依頼
/// （`WaitingSkill`）は、画像の中身をメモリに持つだけなので、写しを指しません。
pub(super) fn remove_unused_queued(dir: &Path, used: impl Fn(&str) -> rusqlite::Result<bool>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let heads = [QUEUE_HEAD, SKILL_HEAD].map(|head| format!("{head}-"));
    let mut unused = Vec::new();
    for name in entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| heads.iter().any(|head| name.starts_with(head)))
    {
        match used(&name) {
            Ok(true) => {}
            Ok(false) => unused.push(name),
            Err(_) => return,
        }
    }
    crate::post_image::remove(dir, &unused);
}

/// 入力欄に添えた物。
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Attachment {
    /// 依頼に中身を添えられる画像。
    Image(Image),
    /// 置き場に写したファイル（写している途中の物も）。
    File(Copying),
}

impl From<Image> for Attachment {
    fn from(image: Image) -> Self {
        Self::Image(image)
    }
}

impl Attachment {
    /// 下書きの印に使う、名前・大きさ・写し終えたか。
    pub(super) fn signature(&self) -> (&str, u64, bool) {
        match self {
            Self::Image(image) => (&image.name, image.data.len() as u64, true),
            Self::File(file) => (
                file.stored_name(),
                file.info().map_or(0, |info| info.size),
                file.state() == State::Ready,
            ),
        }
    }

    /// 画像の中身（テストで確かめる）。
    #[cfg(test)]
    pub(super) fn image(&self) -> Option<&Image> {
        match self {
            Self::Image(image) => Some(image),
            Self::File(_) => None,
        }
    }

    #[cfg(test)]
    pub(super) fn file(&self) -> Option<&Copying> {
        match self {
            Self::Image(_) => None,
            Self::File(file) => Some(file),
        }
    }
}

/// これから添える物。
enum Incoming {
    Path(PathBuf),
    /// もう中身を読んだ画像（貼り付け・ブラウザの切り出し）か、読めなかったわけ。
    Image(Result<Image, String>),
}

/// 裏の糸が送る「保存」の結果（保存した名前か、わけ）。
pub(super) type SaveResult = Result<String, String>;

/// 会話を描く所に渡す、置き場の名前から画面に出す中身を引く口。
pub(super) type Look<'a> = &'a dyn Fn(&str) -> Shown;

/// 送るために置き場に置いた物。始められなかったら、[`TanacodeApp::take_back`] で元に戻せます。
#[derive(Default)]
pub(super) struct Placed {
    /// 置き場の名前（添えた順）。
    pub names: Vec<String>,
    /// 名前を変えたファイルの、前の名前（画像は `None`）。`names` と同じ並び。
    before: Vec<Option<String>>,
}

/// エージェントに送る形にした依頼（[`TanacodeApp::outgoing`]）。
pub(super) struct Outgoing {
    /// 一言を足す前の文（受け箱に積むときに持たせ、取り消したら入力欄に戻す）。
    pub text: String,
    /// 会話に出す文（添えた画像の名前の一言を足した物。ファイルはすぐ後ろの行に記録する）。
    pub shown: String,
    /// モデルに渡す文（ファイルの場所の案内を足した物）。
    pub prompt: String,
    /// 会話の題のもと。
    pub title: String,
    /// `text` を、書いた人ごとに分けた物（送る側が決める。決めなければ分けられない文）。
    pub parts: crate::judge::UserText,
    pub request: Request,
    pub placed: Placed,
}

/// ファイルのカードで押されたこと。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileClick {
    /// 開く（開けない物は Finder で見せる）。
    Open,
    /// 選んだ場所に保存する。
    Save,
}

/// 種類と大きさの 1 行（「PDF · 1.2 MB」）。
pub(super) fn info_line(l: &L10n, info: &post_file::Info) -> String {
    format!(
        "{} · {}",
        l.t(info.kind.label_key()),
        crate::image_view::file_size_text(info.size)
    )
}

/// カードの名前の下の 1 行。まだ確かめていなければ空です。
fn card_line(l: &L10n, shown: &Shown) -> String {
    match shown.info {
        Some(info) => info_line(l, &info),
        None if shown.checking => String::new(),
        None => l.t("attached_missing"),
    }
}

/// ファイルのカード（幅 `FILE_CARD_W` まで・高さ 56・地 `BG_SURFACE`・枠 `BORDER_STRONG`・`R_MD`）: 種類のアイコン 20・
/// 名前（真ん中を省いて拡張子を残す）・種類と大きさ・右に保存（Download）。どこを押しても開きます。元の場所にあるファイルには
/// 保存を出さず、乗せると場所を出します。
pub(super) fn file_card(
    ui: &mut Ui,
    l: &L10n,
    item: &Attached,
    shown: &Shown,
) -> Option<FileClick> {
    let name = &*item.name();
    let place = match item {
        Attached::Stored(_) => None,
        Attached::Linked(path) => Some(path.display().to_string()),
    };
    let width = ui.available_width().min(tokens::FILE_CARD_W);
    let sense = if shown.info.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, tokens::CHIP_THUMB), sense);
    let radius = tokens::radius(tokens::R_MD);
    ui.painter().rect_filled(rect, radius, theme::BG_SURFACE);
    let border = if shown.info.is_some() && response.hovered() {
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
    let icon = shown.info.map_or(Icon::File, |info| info.kind.icon());
    let icon_size = IconSize::Large;
    let icon_center = Pos2::new(
        rect.left() + tokens::SP_12 + icon_size.px() / 2.0,
        rect.center().y,
    );
    icon.paint(ui, icon_center, icon_size, theme::TEXT_SECONDARY);
    let save = Rect::from_center_size(
        Pos2::new(
            rect.right() - tokens::SP_8 - tokens::CTL_MD / 2.0,
            rect.center().y,
        ),
        Vec2::splat(tokens::CTL_MD),
    );
    let left = icon_center.x + icon_size.px() / 2.0 + tokens::SP_12;
    let right = if place.is_none() {
        save.left() - tokens::SP_8
    } else {
        rect.right() - tokens::SP_12
    };
    let room = right - left;
    let line = card_line(l, shown);
    paint_two_lines(ui, (left, rect.center().y), room, name, &line);
    let label = match shown.info {
        Some(_) => l.t("attached_open").replace("{name}", name),
        None if shown.checking => name.to_owned(),
        None => l.t("attached_missing_name").replace("{name}", name),
    };
    response.widget_info(|| WidgetInfo::labeled(Role::Button, shown.info.is_some(), &label));
    let mut click = None;
    if shown.info.is_some() && place.is_none() {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(save));
        if icon_button(
            &mut child,
            Icon::Download,
            ButtonStyle::Ghost,
            &l.t("attached_save").replace("{name}", name),
            true,
        )
        .clicked()
        {
            click = Some(FileClick::Save);
        }
    }
    let response = if shown.info.is_some() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    let clicked = response.clicked();
    response.tip(place.as_ref().unwrap_or(&label));
    click.or(clicked.then_some(FileClick::Open))
}

/// 名前（`Body`）と、その下の補足（`Caption`）を、上下の真ん中を `center` にそろえて描きます。
fn paint_two_lines(ui: &Ui, (left, center): (f32, f32), width: f32, name: &str, line: &str) {
    let font = tokens::TextRole::Body.font();
    let name = list::middle_ellipsis(ui, name, &font, width.max(0.0));
    let name = composer::one_line(ui, &name, font, width);
    let line = composer::one_line(ui, line, tokens::TextRole::Caption.font(), width);
    let top = center - (name.size().y + tokens::SP_2 + line.size().y) / 2.0;
    let below = top + name.size().y + tokens::SP_2;
    ui.painter()
        .galley(Pos2::new(left, top), name, theme::TEXT_PRIMARY);
    ui.painter()
        .galley(Pos2::new(left, below), line, theme::TEXT_SECONDARY);
}

impl TanacodeApp {
    /// ファイルを、入力欄（`key`）の次の依頼・投稿に添えます。フォルダはパスを文に入れます。読めないものは理由を
    /// 知らせます。大きなファイルは裏で写すので、画面を待たせません。
    pub(super) fn attach_files(&mut self, key: ComposerKey, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let mut folders = Vec::new();
        let mut files = Vec::new();
        for path in paths {
            // フォルダかは、リンクをたどって見る（読めない物は、下で開くときにわけを出す）。
            if path.is_dir() {
                folders.push(path.display().to_string());
            } else {
                files.push(Incoming::Path(path.clone()));
            }
        }
        if !folders.is_empty() {
            let text = folders.join("\n");
            self.append_input(
                &key,
                &text,
                Some(vec![crate::judge::TextPart::quote(&text)]),
            );
        }
        self.attach_each(key, files);
    }

    /// 読んだ（貼った）画像を、入力欄（`key`）に添えます。依頼に中身を添えられない大きさの物は、ファイルとして写します。
    pub(super) fn attach_loaded(&mut self, key: ComposerKey, images: Vec<Result<Image, String>>) {
        self.attach_each(key, images.into_iter().map(Incoming::Image).collect());
    }

    /// 1 つずつ足します（見分けて写すのは裏の糸。読めなかった物は `settle_attachments` が知らせる）。数の上限を超えた分は
    /// 足さず、わけを 1 回で知らせます。
    fn attach_each(&mut self, key: ComposerKey, items: Vec<Incoming>) {
        if items.is_empty() {
            return;
        }
        let mut held = self.attachments.get(&key).map_or(0, Vec::len);
        let (mut added, mut errors) = (Vec::new(), Vec::new());
        for item in items {
            if held >= MAX_FILES {
                errors.push(
                    self.core
                        .l
                        .t("attach_too_many")
                        .replace("{n}", &MAX_FILES.to_string()),
                );
                break;
            }
            let opened = match item {
                Incoming::Path(path) => {
                    let name = post_file::file_name(&path);
                    self.start_copy(&name, post_file::Source::Path(path))
                }
                Incoming::Image(image) => image.and_then(|image| self.keep_image(image)),
            };
            match opened {
                Ok(attachment) => {
                    added.push(attachment);
                    held += 1;
                }
                Err(error) => errors.push(error),
            }
        }
        self.attachments.entry(key).or_default().extend(added);
        if !errors.is_empty() {
            self.notify_failure("attach_failed", errors.join(" / "));
        }
    }

    fn keep_image(&self, image: Image) -> Result<Attachment, String> {
        if crate::attachment::fits(image.data.len() as u64) {
            return Ok(Attachment::Image(image));
        }
        self.start_copy(&image.name, post_file::Source::Bytes(image.data))
    }

    fn start_copy(&self, name: &str, source: post_file::Source) -> Result<Attachment, String> {
        let ctx = self.ctx.clone();
        let dir = self.core.post_images_dir.as_deref();
        Copying::start(dir, name, source, move || ctx.request_repaint())
            .map(Attachment::File)
            .map_err(|error| format!("{name}: {error}"))
    }

    /// 入力欄（`key`）の文。
    pub(super) fn composer_text(&mut self, key: &ComposerKey) -> Option<&mut String> {
        match key {
            ComposerKey::Agent(key) => {
                let index = self.agent_index(key)?;
                Some(&mut self.agent_view_mut(index).input)
            }
            ComposerKey::Channel(_) => Some(&mut self.channel_input),
            ComposerKey::Thread(_) => Some(&mut self.thread_input),
        }
    }

    /// 入力欄（`key`）に添えた物を 1 つ外します（写しも消す）。
    pub(super) fn remove_attachment(&mut self, key: &ComposerKey, index: usize) {
        if let Some(list) = self.attachments.get_mut(key)
            && index < list.len()
        {
            let removed = list.remove(index);
            forget(&self.ctx, &[removed]);
        }
    }

    /// 入力欄（`key`）の添付・貼り付けのチップ・引用を片付けます（送った・予約した・捨てた）。サムネイルの絵も忘れ、
    /// 送らなかった写しは消します（送った物は、もう別の名前になっているので消えない）。
    pub(super) fn clear_attachments(&mut self, key: &ComposerKey) {
        if let Some(list) = self.attachments.remove(key) {
            forget(&self.ctx, &list);
        }
        self.pastes.remove(key);
        self.quotes.remove(key);
        self.inserted_text.remove(key);
    }

    /// 裏の糸が終えた物を片付けます。依頼に中身を添えられる画像だった物は画像にし、読めなかった・写せなかった物は入力欄から
    /// 外して、わけを知らせます（あれば真を返す）。「保存」の結果も知らせます（フレームごと。どれも、裏の糸が終わったときに
    /// 描き直しを頼む）。
    pub(super) fn settle_attachments(&mut self) -> bool {
        let failed = |item: &Attachment| matches!(item, Attachment::File(file) if file.state() == State::Failed);
        let mut errors = Vec::new();
        for list in self.attachments.values_mut() {
            for item in list.iter_mut() {
                if let Attachment::File(file) = item
                    && file.state() == State::Ready
                    && let Some(image) = file.take_image()
                {
                    *item = Attachment::Image(image);
                }
            }
            if !list.iter().any(failed) {
                continue;
            }
            for item in list.iter().filter(|item| failed(item)) {
                if let Attachment::File(file) = item {
                    errors.push(format!("{}: {}", file.name(), file.error()));
                }
            }
            list.retain(|item| !failed(item));
        }
        let dropped = !errors.is_empty();
        if dropped {
            self.notify_failure("attach_failed", errors.join(" / "));
        }
        while let Ok(saved) = self.attached_saves.1.try_recv() {
            match saved {
                Ok(name) => {
                    // 作業フォルダの中に保存したかもしれない。
                    self.post_files.get_mut().refresh();
                    self.notify_ok(self.core.l.t("attached_saved").replace("{name}", &name));
                }
                Err(error) => self.notify_failure("attached_save_failed", error),
            }
        }
        dropped
    }

    /// 入力欄（`key`）に、まだ写している途中の物があるか。
    pub(super) fn attachments_copying(&self, key: &ComposerKey) -> bool {
        self.attachments.get(key).is_some_and(|list| {
            list.iter().any(
                |item| matches!(item, Attachment::File(file) if file.state() == State::Copying),
            )
        })
    }

    /// 写し終えていなければ、待つよう知らせて真を返します（⌘Enter でも、途中の物を落として送らない）。写せなかった物を今
    /// 外したときも真です（欠けたまま送らず、人に見てもらう）。送る物は、このあとで取り出します。
    pub(super) fn waits_for_copies(&mut self, key: &ComposerKey) -> bool {
        if self.settle_attachments() {
            return true;
        }
        let copying = self.attachments_copying(key);
        if copying {
            self.toasts.info(self.core.l.t("attach_copying_wait"));
        }
        copying
    }

    /// 送る・予約する物を、置き場に `<頭>-` の名前で置きます（画像は書き、写したファイルは名前を変えるだけ）。1 つでも
    /// 置けなければ（データ領域が無いときも）、置いた分を元に戻して知らせ、`None`。
    pub(super) fn place_attachments(&mut self, head: &str, items: &[Attachment]) -> Option<Placed> {
        let mut placed = Placed::default();
        if items.is_empty() {
            return Some(placed);
        }
        let Some(dir) = self.core.post_images_dir.clone() else {
            let error = self.core.l.t("post_images_no_store");
            self.notify_failure("post_images_failed", error);
            return None;
        };
        let stem = format!("{head}-{}", uuid::Uuid::new_v4());
        for (index, item) in items.iter().enumerate() {
            let result = match item {
                Attachment::Image(image) => crate::post_image::save(
                    &dir,
                    &format!("{stem}-{index}"),
                    std::slice::from_ref(image),
                )
                .map(|names| (names, None)),
                Attachment::File(file) => post_file::rename(&dir, file.stored_name(), head)
                    .map(|name| (vec![name], Some(file.stored_name().to_owned()))),
            };
            match result {
                Ok((names, before)) => {
                    placed.before.extend(names.iter().map(|_| before.clone()));
                    placed.names.extend(names);
                }
                Err(error) => {
                    self.take_back(&placed);
                    self.notify_failure("post_images_failed", error);
                    return None;
                }
            }
        }
        Some(placed)
    }

    /// 送れなかった物を、送る前の形に戻します（入力欄の添付が、また同じ写しを指す）。
    pub(super) fn take_back(&self, placed: &Placed) {
        let Some(dir) = &self.core.post_images_dir else {
            return;
        };
        for (name, before) in placed.names.iter().zip(&placed.before) {
            match before {
                Some(before) => {
                    let _ = std::fs::rename(dir.join(name), dir.join(before));
                }
                None => crate::post_image::remove(dir, std::slice::from_ref(name)),
            }
        }
    }

    /// 取り消した予約・受け箱の依頼の添付 `count` 件を入力欄（`key`）に戻すと、1 回に添えられる数を超えるか。超えるなら、
    /// 何も失わないよう取り消さずに、知らせて真を返します。
    pub(super) fn too_many_to_restore(&mut self, key: &ComposerKey, count: usize) -> bool {
        // 入力欄が空なら、数を超えていても全部を戻す（スマホからの依頼は数で断らないので、断ると取り消す道が無くなる）。
        let attached = self.attachments.get(key).map_or(0, Vec::len);
        let over = count > 0 && attached > 0 && attached + count > MAX_FILES;
        if over {
            let text = self
                .core
                .l
                .t("attach_restore_too_many")
                .replace("{n}", &MAX_FILES.to_string());
            self.notify_warning(text);
        }
        over
    }

    /// 取り消した予約・受け箱の依頼の添付を、入力欄（`key`）の添付の後ろに戻します。画像の写しは消し、ファイルは送る前の
    /// 名前に戻します。戻せなかった物（消えた・読めない）は、名前を知らせます。`image_names` は、写した画像の元の名前
    /// （`names` のうち画像の並び。控えていなければ空で、置き場の名前のまま戻す）。
    pub(super) fn restore_attachments(
        &mut self,
        key: ComposerKey,
        names: &[String],
        image_names: &[String],
    ) {
        let (mut items, mut lost) = (Vec::new(), Vec::new());
        let mut originals = image_names.iter();
        for name in names {
            let original = (!post_file::is_file(name))
                .then(|| originals.next())
                .flatten();
            match self.reopen(name) {
                Some(Attachment::Image(mut image)) => {
                    if let Some(original) = original {
                        image.name.clone_from(original);
                    }
                    items.push(Attachment::Image(image));
                }
                Some(item) => items.push(item),
                None => lost.push(
                    original
                        .map_or_else(|| post_file::display_name(name), String::as_str)
                        .to_owned(),
                ),
            }
        }
        if !items.is_empty() {
            self.attachments.entry(key).or_default().extend(items);
        }
        self.notify_lost("attach_restore_lost", &lost);
    }

    fn reopen(&self, name: &str) -> Option<Attachment> {
        let dir = self.core.post_images_dir.as_deref()?;
        if post_file::is_file(name) {
            let renamed = post_file::rename(dir, name, post_file::DRAFT_HEAD).ok()?;
            return Copying::stored(dir, &renamed).map(Attachment::File);
        }
        let one = [name.to_owned()];
        let image = crate::post_image::load_saved(dir, &one).pop()?;
        crate::post_image::remove(dir, &one);
        Some(Attachment::Image(image))
    }

    /// 戻せなかった添付の名前を知らせます（無ければ何もしない）。
    pub(super) fn notify_lost(&mut self, key: &str, names: &[String]) {
        if !names.is_empty() {
            let text = self.core.l.t(key).replace("{names}", &names.join(", "));
            self.notify_warning(text);
        }
    }

    /// 1 対 1 の会話の `at` 番目の依頼の文に、すぐ後ろの行に記録した添付（`ChatItem::AttachedFiles`）の名前の一言を足した
    /// 文。会話の画面はカードで出すので、文だけを出す所（ほかのエージェントに見せるやり取り）で使います。
    pub(super) fn asked_text(&self, items: &[ChatItem], at: usize, text: &str) -> String {
        match items.get(at + 1) {
            Some(ChatItem::AttachedFiles(names)) => self.with_files_note(text, names),
            _ => text.to_owned(),
        }
    }

    /// 書き出しに渡す行（依頼の文に、すぐ後ろの行に記録した添付の名前の一言を足す）。
    pub(super) fn entries_with_notes(&self, mut entries: Vec<Entry>) -> Vec<Entry> {
        for at in 1..entries.len() {
            let (before, after) = entries.split_at_mut(at);
            if let (
                Some(Entry::User(text) | Entry::Mention { text, .. }),
                Some(Entry::AttachedFiles(names)),
            ) = (before.last_mut(), after.first())
            {
                *text = self.with_files_note(text, names);
            }
        }
        entries
    }

    /// 文の後ろに、添えたファイルの名前の一言を足します（ファイルが無ければ文のまま）。
    pub(super) fn with_files_note(&self, text: &str, names: &[String]) -> String {
        match (names.is_empty(), text.is_empty()) {
            (true, _) => text.to_owned(),
            (false, true) => self.files_note(names),
            (false, false) => format!("{text}\n\n{}", self.files_note(names)),
        }
    }

    /// エージェントへの依頼に添えた物を入れます。画像はこの依頼の間だけ中身を見せ、ほかのファイルは置き場に残して、場所を
    /// 文で渡します。置き場に置けなければ知らせて `None`（Mac の入力欄とスマホの画面で同じ）。
    pub(super) fn outgoing(
        &mut self,
        text: String,
        mut prompt: String,
        items: Vec<Attachment>,
    ) -> Option<Outgoing> {
        let (mut images, mut files) = (Vec::new(), Vec::new());
        for item in items {
            match item {
                Attachment::Image(image) => images.push(image),
                Attachment::File(_) => files.push(item),
            }
        }
        let placed = self.place_attachments(post_file::CHAT_HEAD, &files)?;
        let names: Vec<&str> = images.iter().map(|image| image.name.as_str()).collect();
        let shown = crate::attachment::with_note(&text, &names);
        // ファイルの名前の一言は、会話の文には入れない（すぐ後ろの行に添付を記録し、画面ではカードで出す。書き出しなどは
        // その記録から一言を足す）。会話の題は打った文から付け、文が無ければ一言にする（案内の文を題にしない）。
        let title = if prompt.trim().is_empty() {
            self.with_files_note(&shown, &placed.names)
        } else {
            prompt.clone()
        };
        prompt.push_str(&self.files_for_agent(&placed.names));
        let request = if images.is_empty() {
            Request::Prompt(prompt.clone())
        } else {
            Request::WithImages {
                prompt: prompt.clone(),
                images,
            }
        };
        Some(Outgoing {
            text,
            shown,
            prompt,
            title,
            parts: Default::default(),
            request,
            placed,
        })
    }

    /// 受け箱に積む依頼の、添えた物の置き場の名前（画像・ファイルの順）と、画像の元の名前。画像はここで置き場に写します。
    /// 写せなければ、ファイルを送る前の形に戻し、知らせて `None`。
    pub(super) fn keep_for_queue(
        &mut self,
        outgoing: &Outgoing,
    ) -> Option<(Vec<String>, Vec<String>)> {
        let images = match &outgoing.request {
            Request::WithImages { images, .. } => images.as_slice(),
            _ => &[],
        };
        let items: Vec<Attachment> = images.iter().cloned().map(Attachment::Image).collect();
        let Some(placed) = self.place_attachments(QUEUE_HEAD, &items) else {
            self.take_back(&outgoing.placed);
            return None;
        };
        let mut names = placed.names;
        names.extend(outgoing.placed.names.iter().cloned());
        let originals = images.iter().map(|image| image.name.clone()).collect();
        Some((names, originals))
    }

    /// 順番待ちの依頼の、一覧に出す文（添えた画像とファイルの名前の一言つき。取り消すと一緒に戻る物が分かるように）。
    pub(super) fn queued_text(&self, delivery: &Delivery) -> String {
        let images: Vec<&str> = delivery.typed().map_or_else(Vec::new, |typed| {
            typed.image_names.iter().map(String::as_str).collect()
        });
        let files: Vec<String> = delivery
            .images
            .iter()
            .filter(|name| post_file::is_file(name))
            .cloned()
            .collect();
        let text = crate::attachment::with_note(&delivery.text, &images);
        self.with_files_note(&text, &files)
    }

    /// スマホから届いたファイルを、送る物の形にします（送ったあとに捨てる写しも返す。小さな画像は中身を取り出すので、写しは
    /// 要らなくなる）。1 つでも写しが消えていれば、送らずに断ります。
    pub(super) fn phone_attachments(
        &self,
        files: &[PhoneFile],
    ) -> Result<(Vec<Attachment>, Vec<Copying>), SendOutcome> {
        // 1 つでも消えていれば送らない（黙って減らさない）。どれが消えたかを返し、スマホに中身を送り直してもらう。
        let missing: Vec<String> = files
            .iter()
            .filter(|file| file.opened.is_none())
            .map(|file| file.stored.clone())
            .collect();
        if !missing.is_empty() {
            let names: Vec<&str> = missing
                .iter()
                .map(|name| post_file::display_name(name))
                .collect();
            let reason = self
                .core
                .l
                .t("phone_send_missing")
                .replace("{names}", &names.join(", "));
            return Err(SendOutcome::Refused { reason, missing });
        }
        let (mut items, mut shown_once) = (Vec::new(), Vec::new());
        for file in files.iter().filter_map(|file| file.opened.clone()) {
            match file.take_image() {
                Some(image) => {
                    items.push(Attachment::Image(image));
                    shown_once.push(file);
                }
                None => items.push(Attachment::File(file)),
            }
        }
        Ok((items, shown_once))
    }

    /// [`Self::send_from_phone_quoting`] を、全部を人が打った文で呼びます（テスト用）。
    #[cfg(test)]
    pub(super) fn send_from_phone(
        &mut self,
        index: usize,
        (text, quote): (&str, Option<PostQuote>),
        files: &[PhoneFile],
        now: f64,
    ) -> SendOutcome {
        self.send_from_phone_quoting(index, (text, quote), Some(&[]), files, now)
    }

    /// スマホの画面からの依頼を送り、どうなったかを返します。`inserted` は `text` の中の、人が打っていない部分です
    /// （分けられない文なら `None`）。小さな画像は、Mac の入力欄で添えたときと同じく中身を見せます。
    /// 作業中・アップデートや worktree の用意を待つ間・先に待っている依頼があるときは、Mac の入力欄と同じく受け箱に積みます
    /// （理由は `Hold`）。始められなければ、コピーを送る前の形に戻して理由を返します（スマホは文と添付を入力欄に残し、
    /// そのまま送り直せる）。
    pub(super) fn send_from_phone_quoting(
        &mut self,
        index: usize,
        (text, quote): (&str, Option<PostQuote>),
        inserted: Option<&[crate::judge::TextPart]>,
        files: &[PhoneFile],
        now: f64,
    ) -> SendOutcome {
        // 作業中の `/compact` などは、Mac の入力欄と同じく積まずに断る（スマホは文を入力欄に残す）。
        let command = self.expand_command(index, text);
        if let Some(key) = self.command_refusal(index, command.as_ref()) {
            return SendOutcome::refused(self.core.l.t(key));
        }
        let (items, shown_once) = match self.phone_attachments(files) {
            Ok(found) => found,
            Err(refused) => return refused,
        };
        // 行へのコメントを添える（`/コマンド` には添えず、次の依頼まで残す）。
        let key = self.core.agents[index].key.clone();
        let comments = match &command {
            None => self.review_comments.get(&key).cloned().unwrap_or_default(),
            Some(_) => Vec::new(),
        };
        if text.is_empty() && items.is_empty() && comments.is_empty() {
            return SendOutcome::refused(self.core.l.t("phone_comments_gone"));
        }
        let body = crate::review::compose(text, &comments, &self.core.l.t("review_prompt"));
        let code = comments.iter().map(crate::review::ReviewComment::part);
        let parts = match inserted {
            Some(inserted) => {
                let inserted: Vec<_> = inserted.iter().cloned().chain(code).collect();
                crate::judge::UserText::split(&body, &inserted)
            }
            None => crate::judge::UserText::Unknown,
        };
        let Some(mut out) = self.outgoing(body.clone(), body, items) else {
            return SendOutcome::refused(self.core.l.t("post_images_failed"));
        };
        out.parts = parts;
        // スマホの画面で人が打った文の `@サーバー:URI` も、入力欄と同じく拾って構造で渡す（確認なしで読む）。置けなかった
        // 依頼の物を、別の依頼に残さないよう、置いたあとに拾う。
        let resources = self.typed_resource_mentions(index, text);
        if let Some(hold) = self.hold_of(index) {
            let called = Called {
                resources,
                quote,
                ..Called::default()
            };
            if !self.queue_held(index, hold, out, called) {
                return SendOutcome::refused(self.core.l.t("post_images_failed"));
            }
            self.drop_sent_comments(&key, comments.len());
            // 画像は受け箱の写しに移したので、届いた物はもう使わない。
            shown_once.iter().for_each(Copying::discard);
            let agent = &self.core.agents[index];
            let queued = agent.inbox.back().and_then(|last| last.typed());
            return SendOutcome::Queued {
                id: queued.map(|typed| typed.id.clone()).unwrap_or_default(),
                seq: agent.queue_seq,
            };
        }
        self.open_request(index, &mut out.request, entry_quote::closed(quote.as_ref()));
        self.core.agents[index].mentioned_resources = resources;
        let item = ChatItem::User(out.shown);
        let task = crate::judge::Task::User(out.parts);
        if let Err(key) = self.start_run(index, item, out.request, &out.title, task, now) {
            self.take_back(&out.placed);
            return SendOutcome::refused(self.core.l.t(key));
        }
        self.core.agents[index].latest += 1;
        self.mark_run_quote(index, quote);
        self.show_attached(index, out.placed.names);
        self.drop_sent_comments(&key, comments.len());
        // 中身を渡した画像の写しは、もう使わない。
        shown_once.iter().for_each(Copying::discard);
        SendOutcome::Started
    }

    /// 送った行へのコメントを、次の依頼に添える一覧から外します。
    fn drop_sent_comments(&mut self, key: &str, count: usize) {
        if let Some(list) = self.review_comments.get_mut(key) {
            list.drain(..count.min(list.len()));
        }
    }

    /// スマホの会話に出す、添えたファイルのカードの中身。
    pub(super) fn files_for_phone(&self, names: &[String]) -> Vec<crate::remote_app::FileShown> {
        let shown = |name: &String| self.file_for_phone(&Attached::Stored(name.clone()));
        names.iter().map(shown).collect()
    }

    /// スマホに出す、付いた物 1 つのカードの中身。
    pub(super) fn file_for_phone(&self, item: &Attached) -> crate::remote_app::FileShown {
        let shown = self.shown(item);
        let mut note = card_line(&self.core.l, &shown);
        if let Some(seconds) = shown.video.and_then(|video| video.seconds) {
            note = format!("{note} · {}", crate::remote_media::length_text(seconds));
        }
        let path = match item {
            Attached::Stored(name) => self
                .core
                .post_images_dir
                .clone()
                .unwrap_or_default()
                .join(name),
            Attached::Linked(path) => path.clone(),
        };
        crate::remote_app::FileShown {
            path: path.display().to_string(),
            name: item.name(),
            note,
            video: shown.video.is_some(),
        }
    }

    /// エージェントに渡す、添えたファイルの案内（前に空行を挟む）。ファイルが無ければ空。
    pub(super) fn files_for_agent(&self, names: &[String]) -> String {
        self.core
            .post_images_dir
            .as_deref()
            .and_then(|dir| post_file::lines_for_agent(dir, names))
            .map(|lines| {
                let count = lines.lines().count().to_string();
                format!(
                    "\n\n[{}]\n{lines}",
                    self.core
                        .l
                        .t("attached_files_for_agent")
                        .replace("{count}", &count)
                        .replace("{tool}", crate::tools::READ_FILE)
                )
            })
            .unwrap_or_default()
    }

    /// エージェントに渡す、エージェントが付けたファイルの案内（前に空行を挟む）。渡すのはパスだけです。無ければ空。
    pub(super) fn linked_for_agent(&self, files: &[PathBuf]) -> String {
        if files.is_empty() {
            return String::new();
        }
        format!(
            "\n\n[{}]\n{}",
            self.core
                .l
                .t("linked_files_for_agent")
                .replace("{count}", &files.len().to_string()),
            post_file::path_lines(files)
        )
    }

    /// 会話に出す依頼の文の一言（添えたファイルの名前）。
    pub(super) fn files_note(&self, names: &[String]) -> String {
        let names: Vec<&str> = names
            .iter()
            .map(|name| post_file::display_name(name))
            .collect();
        self.core
            .l
            .t("attached_files_note")
            .replace("{names}", &names.join(", "))
    }

    /// 置き場のファイルの、画面に出す中身。
    pub(super) fn attached(&self, stored: &str) -> Shown {
        shown_in(
            self.core.post_images_dir.as_deref(),
            &self.attached_shown,
            stored,
        )
    }

    /// 投稿に付いた物の、画面に出す中身。元の場所にあるファイルは、描く間はディスクを見ません（`post_files`）。
    pub(super) fn shown(&self, item: &Attached) -> Shown {
        match item {
            Attached::Stored(name) => self.attached(name),
            Attached::Linked(path) => self.post_files.borrow_mut().linked(&self.ctx, path),
        }
    }

    /// 投稿に付いた物の場所。
    pub(super) fn attached_path(&self, item: &Attached) -> Option<PathBuf> {
        match item {
            Attached::Stored(name) => self
                .core
                .post_images_dir
                .as_deref()
                .filter(|_| crate::post_image::valid_name(name))
                .map(|dir| dir.join(name)),
            Attached::Linked(path) => Some(path.clone()),
        }
    }

    /// 投稿に付いた物のカードを押したとき。
    pub(super) fn attachment_click(&mut self, item: &Attached, click: FileClick) {
        match item {
            Attached::Stored(name) => self.attached_click(name, click),
            Attached::Linked(path) => self.open_linked(path),
        }
    }

    /// 元の場所にあるファイルを開きます。アプリで見られる物はエディタか PDF のタブ、ほかは macOS の既定のアプリで開きます。
    /// 開くだけで動くかもしれない物は起動せず Finder で表示します。カードを出したあとに変わっていることがあるので、
    /// 種類は押したときに調べ直します。
    fn open_linked(&mut self, path: &Path) {
        if !self.openable_or_warn(path) {
            self.post_files.get_mut().refresh();
            return;
        }
        // リンクの名前でなく、開かれるファイルそのもので決める。
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if opens_in_app(post_file::inspect(&real, &post_file::file_name(&real)).ok()) {
            self.open_file_link(path, None);
        } else if post_file::opens_in_default_app(&real) {
            crate::explorer::open_in_default_app(&real);
        } else {
            crate::explorer::reveal(path, crate::explorer::RevealHow::Select);
        }
    }

    /// 添えたファイルを押したとき。アプリのエディタ・PDF のタブで見られる物は開き、ほかは Finder で見せます
    /// （ほかのアプリで開いたり、動かしたりはしない）。消えていれば知らせます。
    pub(super) fn attached_click(&mut self, stored: &str, click: FileClick) {
        let Some(path) = self.attached_path(&Attached::Stored(stored.to_owned())) else {
            return;
        };
        if !self.openable_or_warn(&path) {
            // 覚えた中身も捨てて、カードを「見つかりません」にする。
            self.attached_shown.borrow_mut().remove(stored);
            return;
        }
        match click {
            FileClick::Open if opens_in_app(self.attached(stored).info) => {
                self.open_file_link(&path, None);
            }
            FileClick::Open => {
                crate::explorer::reveal(&path, crate::explorer::RevealHow::Select);
            }
            FileClick::Save => {
                self.pick(picker::Purpose::SaveAttached { from: path });
            }
        }
    }

    /// 選んだ場所へ、裏の糸で保存します（結果は `settle_attachments` が知らせる）。
    pub(super) fn save_attached(&self, from: PathBuf, to: PathBuf) {
        let (done, ctx) = (self.attached_saves.0.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = post_file::save_to(&from, &to)
                .map(|()| post_file::file_name(&to))
                .map_err(|error| error.to_string());
            let _ = done.send(result);
            ctx.request_repaint();
        });
    }
}

/// 置き場 `dir` のファイルの、画面に出す中身（1 度読んだら `seen` に覚える。置き場の物は書き換わらない）。
pub(super) fn shown_in(
    dir: Option<&Path>,
    seen: &std::cell::RefCell<HashMap<String, Shown>>,
    stored: &str,
) -> Shown {
    if let Some(shown) = seen.borrow().get(stored) {
        return *shown;
    }
    let shown = match dir {
        Some(dir) if crate::post_image::valid_name(stored) => {
            let path = dir.join(stored);
            // 以前からの画像（内容を添付できる大きさの物）は、読めなくても画像の場所に「読み込めません」と出す。
            if post_file::is_file(stored) {
                Shown::look(&path, post_file::display_name(stored))
            } else {
                Shown::PICTURE
            }
        }
        _ if post_file::is_file(stored) => Shown::MISSING,
        _ => Shown::PICTURE,
    };
    seen.borrow_mut().insert(stored.to_owned(), shown);
    shown
}

/// アプリの中（エディタか PDF のタブ）で見られるか。
fn opens_in_app(info: Option<post_file::Info>) -> bool {
    let Some(info) = info else {
        return false;
    };
    match info.kind {
        // カードの種類とエディタのタブは、同じ見分け（`pdf_view::has_magic`）を使う。
        post_file::Kind::Pdf => info.size <= crate::pdf_view::MAX_PDF_BYTES,
        _ => info.text && info.size <= crate::editor::MAX_FILE_BYTES,
    }
}

/// 入力欄から外した物を片付けます（サムネイルの絵を忘れ、送らなかった写しを消す）。
fn forget(ctx: &egui::Context, items: &[Attachment]) {
    for item in items {
        match item {
            Attachment::Image(image) => composer::forget_thumbnails(ctx, [image]),
            Attachment::File(file) => file.discard(),
        }
    }
}
