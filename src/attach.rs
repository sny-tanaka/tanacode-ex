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
pub(super) use crate::core::Attachment;
use crate::core::QUEUE_HEAD;
use crate::core::SCHEDULED_HEAD;
use crate::core::SKILL_HEAD;
use crate::core::card_line;
pub(super) use crate::post_file::Shown;
use crate::post_file::{self, Copying, State};

/// 保存先の添付 1 つを、送る前の形で開きます。
fn reopen(dir: &Path, name: &str) -> Option<Attachment> {
    if post_file::is_file(name) {
        let renamed = post_file::rename(dir, name, post_file::DRAFT_HEAD).ok()?;
        return Copying::stored(dir, &renamed).map(Attachment::File);
    }
    let image = crate::post_image::load_saved(dir, &[name.to_owned()]).pop()?;
    Some(Attachment::Image(image))
}

/// 1 つの依頼・投稿に添えられる数。
pub(super) const MAX_FILES: usize = crate::attachment::MAX_IMAGES;

/// 保存先にある、受け箱の依頼の画像のコピー（`queued-`・`skill-`）と予約した投稿の添付（`scheduled-`）のうち、どこからも
/// 指されない物を削除します（起動したときの片付け）。使っているか（`used`）を 1 つでも確かめられなければ、何も削除しません。
/// 許可を待って始め直す `/名前` の依頼（`WaitingSkill`）は、画像の中身をメモリに持つだけなので、コピーを指しません。
pub(super) fn remove_unused_copies(dir: &Path, used: impl Fn(&str) -> rusqlite::Result<bool>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let heads = [QUEUE_HEAD, SKILL_HEAD].map(|head| format!("{head}-"));
    let mut unused = Vec::new();
    for name in entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| heads.iter().any(|head| name.starts_with(head)) || is_scheduled_name(name))
    {
        match used(&name) {
            Ok(true) => {}
            Ok(false) => unused.push(name),
            Err(_) => return,
        }
    }
    crate::post_image::remove(dir, &unused);
}

/// 予約した投稿の添付として保存した名前か。ファイルは `scheduled-<uuid>~<元の名前>`、画像は
/// `scheduled-<uuid>-<番号>-<番号>.<拡張子>` です。
fn is_scheduled_name(name: &str) -> bool {
    let Some((id, rest)) = name
        .strip_prefix(SCHEDULED_HEAD)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.split_at_checked(uuid::fmt::Hyphenated::LENGTH))
    else {
        return false;
    };
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let image = || {
        rest.strip_prefix('-')
            .and_then(|rest| rest.split_once('.'))
            .and_then(|(numbers, _)| numbers.split_once('-'))
            .is_some_and(|(first, second)| digits(first) && digits(second))
    };
    uuid::Uuid::try_parse(id).is_ok() && (rest.starts_with(post_file::SEPARATOR) || image())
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

/// ファイルのカードで押されたこと。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileClick {
    /// 開く（開けない物は Finder で見せる）。
    Open,
    /// 選んだ場所に保存する。
    Save,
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

/// テストから、スマホからの操作を直接行う。
#[cfg(test)]
impl TanacodeApp {
    /// `Core::send_from_phone_quoting` を、全部を人が打った文で呼びます。
    pub(super) fn send_from_phone(
        &mut self,
        index: usize,
        quoted: (&str, Option<PostQuote>),
        files: &[crate::remote_app::PhoneFile],
        now: f64,
    ) -> crate::remote_app::SendOutcome {
        let shown = self.shown_at(now);
        self.on_core(|core| core.send_from_phone_quoting(index, quoted, Some(&[]), files, &shown))
    }

    pub(super) fn answer_queue_request(
        &mut self,
        index: usize,
        action: &crate::remote_app::QueueAction,
    ) -> serde_json::Value {
        self.on_core(|core| core.answer_queue_request(index, action))
    }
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
                    self.public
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
        let public = self.snapshot();
        let dir = public.post_images_dir.as_deref();
        Copying::start(dir, name, source, move || ctx.request_repaint())
            .map(Attachment::File)
            .map_err(|error| format!("{name}: {error}"))
    }

    /// 入力欄（`key`）の文。
    pub(super) fn composer_text(&mut self, key: &ComposerKey) -> &mut String {
        match key {
            ComposerKey::Agent(key) => &mut self.agent_views.of_mut(key).input,
            ComposerKey::Channel(_) => &mut self.channel_input,
            ComposerKey::Thread(_) => &mut self.thread_input,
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

    /// 入力欄（`key`）から、送った物 `sent` だけを外します。同時に書き換えた文と、加えた添付、チップ、引用は残します。
    pub(super) fn remove_sent(&mut self, key: &ComposerKey, sent: &Written) {
        let input = self.composer_text(key);
        if *input == sent.body {
            input.clear();
            self.inserted_text.remove(key);
        }
        // 同じ物を後からもう 1 つ加えていることもあるので、送った数だけ外す。
        if let Some(mut list) = self.attachments.remove(key) {
            for item in &sent.items {
                let item = item.settled();
                if let Some(index) = list.iter().position(|kept| kept.settled() == item) {
                    forget(&self.ctx, &[list.remove(index)]);
                }
            }
            if !list.is_empty() {
                self.attachments.insert(key.clone(), list);
            }
        }
        if let Some(mut pastes) = self.pastes.remove(key) {
            for paste in &sent.pastes {
                if let Some(index) = pastes.iter().position(|kept| kept == paste) {
                    pastes.remove(index);
                }
            }
            if !pastes.is_empty() {
                self.pastes.insert(key.clone(), pastes);
            }
        }
        if self.quotes.get(key) == sent.quote.as_ref() {
            self.quotes.remove(key);
        }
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
                    && let Some(image) = file.image()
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
                    self.snapshot().post_files.lock().refresh();
                    self.notify_ok(self.public.l.t("attached_saved").replace("{name}", &name));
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
            self.toasts.info(self.public.l.t("attach_copying_wait"));
        }
        copying
    }

    /// 取り消した予約・受け箱の依頼の添付 `count` 件を入力欄（`key`）に戻すと、1 回に添えられる数を超えるか。超えるなら、
    /// 何も失わないよう取り消さずに、知らせて真を返します。
    pub(super) fn too_many_to_restore(&mut self, key: &ComposerKey, count: usize) -> bool {
        // 入力欄が空なら、数を超えていても全部を戻す（スマホからの依頼は数で断らないので、断ると取り消す道が無くなる）。
        let attached = self.attachments.get(key).map_or(0, Vec::len);
        let over = count > 0 && attached > 0 && attached + count > MAX_FILES;
        if over {
            let text = self
                .public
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
    #[cfg(test)]
    pub(super) fn restore_attachments(
        &mut self,
        key: ComposerKey,
        names: &[String],
        image_names: &[String],
    ) {
        let (items, copies) = self.open_stored(names, image_names);
        self.keep_copies(&key, copies);
        if !items.is_empty() {
            self.attachments.entry(key).or_default().extend(items);
        }
    }

    /// 入力欄（`key`）に戻した画像の写しを、下書きに保存できるまで残します。1 対 1 の会話の欄は下書きに保存しないので、
    /// すぐに消します。
    pub(super) fn keep_copies(&mut self, key: &ComposerKey, copies: Vec<String>) {
        match key {
            ComposerKey::Agent(_) => {
                if let Some(dir) = &self.snapshot().post_images_dir {
                    crate::post_image::remove(dir, &copies);
                }
            }
            ComposerKey::Channel(_) | ComposerKey::Thread(_) => self.returned_images.extend(copies),
        }
    }

    /// 保存先にある添付を開き、ファイルは送る前の名前に戻します。開けなかった物は、名前を知らせます。画像の写しは残し、
    /// その名前を一緒に返します。
    pub(super) fn open_stored(
        &mut self,
        names: &[String],
        image_names: &[String],
    ) -> (Vec<Attachment>, Vec<String>) {
        let (mut items, mut lost) = (Vec::new(), Vec::new());
        let dir = self.snapshot().post_images_dir.clone();
        let mut copies = Vec::new();
        let mut originals = image_names.iter();
        for name in names {
            let original = (!post_file::is_file(name))
                .then(|| originals.next())
                .flatten();
            match dir.as_deref().and_then(|dir| reopen(dir, name)) {
                Some(Attachment::Image(mut image)) => {
                    if let Some(original) = original {
                        image.name.clone_from(original);
                    }
                    items.push(Attachment::Image(image));
                    copies.push(name.clone());
                }
                Some(item) => items.push(item),
                None => lost.push(
                    original
                        .map_or_else(|| post_file::display_name(name), String::as_str)
                        .to_owned(),
                ),
            }
        }
        self.notify_lost("attach_restore_lost", &lost);
        (items, copies)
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
            self.public.post_files.lock().refresh();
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
        let public = self.snapshot();
        let item = Attached::Stored(stored.to_owned());
        let Some(path) = public.attached_path(&item) else {
            return;
        };
        if !self.openable_or_warn(&path) {
            // 覚えた中身も捨てて、カードを「見つかりません」にする。
            public.attached_shown.lock().remove(stored);
            return;
        }
        match click {
            FileClick::Open if opens_in_app(public.attached(&item).info) => {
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

/// 渡した添付のサムネイルの絵を忘れます（写しは消さない）。
pub(super) fn forget_thumbnails(ctx: &egui::Context, items: &[Attachment]) {
    for item in items {
        if let Attachment::Image(image) = item {
            composer::forget_thumbnails(ctx, [image]);
        }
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
