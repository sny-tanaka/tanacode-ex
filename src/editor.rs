//! エディタのカラム。開いたファイルをタブで並べ、行番号と構文の色を付けて編集・保存します。
//!
//! タブは `list::tab_bar`（ターミナル・ブラウザと同じ型。選んでいるタブの上辺のグラデーション）、その下にパスの帯を置きます。

use crate::diagram::{DiagramTexts, Diagrams};
use crate::diff::{LineChange, LineMarks};
use crate::git_marks::GitMarks;
use crate::image_view::{self, ImageFile, ImageTexts};
use crate::overlay::Tip;
use crate::pdf_view::{self, PageBackend, PdfFile, PdfTexts};
use crate::status_ui::{Banner, BannerAction, BannerMark};
use crate::{
    dialog::{Confirm, ConfirmChoice},
    icons::{ButtonTone, DialogButton, Icon, IconSize, text_button},
    prose::ProseUi,
    review::{self, ReviewComment},
    theme, tokens,
    widgets::Segment,
};
use eframe::egui::{self, FontId, Frame, RichText, Sense, Ui};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// これより大きいファイルは開きません。
pub(crate) const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const TAB_HEIGHT: f32 = crate::tokens::BAR_TAB;
/// パンくずと操作の帯。中のボタン（`CTL_MD`）が、上のタブの線や下の本文に付かないよう、上下に 4 ずつ空ける。
const CRUMB_HEIGHT: f32 = crate::tokens::CTL_MD + 2.0 * crate::tokens::SP_4;
pub(crate) const CODE_SIZE: f32 = crate::tokens::TextRole::Mono.size();

/// 画面に出す文言（言語ごとの文言は呼び出す側が渡します）。
pub(crate) struct EditorTexts {
    /// 空の状態の見出しと、ファイルを探すボタン（作業フォルダが無いときは `None` で、ボタンを出さない）。
    pub empty: String,
    pub find: Option<String>,
    pub binary: String,
    pub too_large: String,
    pub close: String,
    pub save: String,
    pub dont_save: String,
    pub cancel: String,
    pub close_unsaved: String,
    /// 保存していない変更の確認の窓の見出し。
    pub unsaved_title: String,
    pub conflict: String,
    pub reload_from_disk: String,
    pub overwrite: String,
    pub save_failed: String,
    /// 行番号に重ねたときの説明。
    pub comment_tip: String,
    /// `{place}` を入れる。
    pub comment_title: String,
    pub comment_placeholder: String,
    pub comment_add: String,
    /// 「ここを聞く」（すぐエージェントに送る）。
    pub ask: String,
    /// Markdown の見え方（プレビュー・並べる・ソース）。
    pub preview: String,
    pub split: String,
    pub source: String,
    /// SVG として読めないとき。
    pub svg_invalid: String,
    /// 画像のタブの文言。
    pub image: ImageTexts,
    /// PDF のタブの文言。
    pub pdf: PdfTexts,
    /// Markdown のプレビューの mermaid の図の文言。
    pub diagram: DiagramTexts,
    /// タブの右の点の意味（保存していない・ブランチで足した・ブランチで変えた）。
    pub tab_unsaved: String,
    pub tab_branch_added: String,
    pub tab_branch_modified: String,
}

/// Markdown のファイルの見え方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewMode {
    Preview,
    Split,
    Source,
}

/// プレビューを出すファイルか（Markdown と SVG）。
fn has_preview(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdx" | "svg"
            )
        })
}

fn is_svg(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// SVG のプレビューの絵。中身が変わったら描き直します。
struct SvgPreview {
    source: u64,
    image: Result<egui::TextureHandle, ()>,
}

/// 描く絵の長い辺の上限（ピクセル）。
const SVG_MAX_PIXELS: f32 = 2048.0;

/// SVG を絵にします（tanacode の SvgPreview と同じく、外のファイルや URL は読みません。中の data URL の画像は使います）。
/// 読めなければ `Err`。
fn rasterize_svg(text: &str) -> Result<egui::ColorImage, String> {
    use resvg::usvg;
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(text.as_bytes(), &options).map_err(|e| e.to_string())?;
    let size = tree.size();
    // 小さな絵はくっきり見えるよう 2 倍で描き、大きな絵は上限に収めます。
    let scale = (2.0f32).min(SVG_MAX_PIXELS / size.width().max(size.height()).max(1.0));
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height).ok_or("empty")?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(egui::ColorImage::from_rgba_premultiplied(
        [width as usize, height as usize],
        pixmap.data(),
    ))
}

enum Body {
    Text(TextFile),
    /// 画像（PNG・JPEG ほか）。デコードは裏で行います。
    Image(ImageFile),
    /// PDF（内蔵ブラウザの組み込みの PDF ビューアで出す）。
    Pdf(PdfFile),
    Binary,
    TooLarge,
    Failed(String),
    /// まだ読んでいない（作業フォルダを替えて戻したタブ）。見せるときに読む。
    Unread,
}

/// 文字のファイル。`saved` は最後に読んだか保存したときのディスクの中身です。
struct TextFile {
    saved: String,
    text: String,
    /// 開いてからディスクのほうも変わった。どちらを残すか選ぶまで保存しません。
    conflict: bool,
    /// 保存に失敗したときの理由。
    error: Option<String>,
    /// 最後に打った時刻（`egui` の時刻）。行の印は、打ち終わって少し待ってから作り直します。
    edited_at: Option<f64>,
}

impl TextFile {
    fn new(text: String) -> Self {
        Self {
            saved: text.clone(),
            text,
            conflict: false,
            error: None,
            edited_at: None,
        }
    }

    fn dirty(&self) -> bool {
        self.text != self.saved
    }
}

struct OpenFile {
    path: PathBuf,
    /// 開いたときに見ていた作業フォルダ。ほかのフォルダを見ている間に保存しても、このフォルダのタブとして残す。
    home: PathBuf,
    /// ワークスペースからの相対パスを、`/` で区切ったもの。
    parts: Vec<String>,
    name: String,
    body: Body,
    /// 開いたら見せる行（1 から）。
    goto: Option<usize>,
    /// Markdown と SVG の、利用者が選んだ見え方（そのファイルだけ。既定はプレビュー）。
    /// 行を示して開いても書き換えない。画面に出す見え方は `shown_preview` で決める。
    preview: Option<PreviewMode>,
    /// 行を示して開いた（検索・リンク・ウォークスルー）あと、利用者がまだ何もしていない。
    /// この間は、プレビューを選んでいても「並べる」にしてソース側でその行を見せる。
    /// 普通に開き直す・タブを選ぶ・セグメントで選ぶと外れ、選んだ見え方に戻る。
    showing_line: bool,
    /// SVG のプレビューの絵。
    svg: Option<SvgPreview>,
    /// ブランチの基点からの行の印（基点と今の中身が変わったときだけ作り直す）。
    git_lines: Option<GitLines>,
}

/// 行の印と、それを作った基点と中身。
struct GitLines {
    base: Arc<str>,
    text: String,
    marks: LineMarks,
}

impl OpenFile {
    fn dirty(&self) -> bool {
        matches!(&self.body, Body::Text(file) if file.dirty())
    }

    /// 画面に出す見え方。行を示して開いたあとは、プレビューだけだと行が見えないので「並べる」にする。
    fn shown_preview(&self) -> Option<PreviewMode> {
        match self.preview {
            Some(PreviewMode::Preview) if self.showing_line => Some(PreviewMode::Split),
            mode => mode,
        }
    }
}

fn read_body(path: &Path, pdf: PageBackend) -> Body {
    // 画像は文字の上限（2MB）とは別の上限で、画像のタブが見ます。
    if image_view::is_image(path) {
        return Body::Image(ImageFile::open(path));
    }
    // PDF も別の上限（50MB）で、PDF のタブが見ます。名前だけ .pdf のファイルは、下でふつうに読み分ける。
    if pdf_view::is_pdf(path) {
        return Body::Pdf(PdfFile::open(path, pdf));
    }
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_FILE_BYTES => return Body::TooLarge,
        Ok(_) => {}
        Err(error) => return Body::Failed(error.to_string()),
    }
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Body::Text(TextFile::new(text)),
            Err(_) => Body::Binary,
        },
        Err(error) => Body::Failed(error.to_string()),
    }
}

/// ディスクの今の中身（文字として読めるときだけ）。
pub(crate) fn read_text(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

/// 画面での操作の結果。
enum Action {
    Select(usize),
    Close(usize),
}

pub(crate) struct Editor {
    tabs: Vec<OpenFile>,
    active: usize,
    /// 見ている作業フォルダ（`switch_root`）。
    root: Option<PathBuf>,
    /// ほかの作業フォルダを見ている間、開いていたファイルと選んでいたファイルを覚えておく（作業フォルダごと）。
    kept: HashMap<PathBuf, (Vec<PathBuf>, Option<PathBuf>)>,
    /// 保存していない変更があるので、閉じてよいか聞いているタブ。
    confirm_close: Option<usize>,
    /// 書いている途中のレビューコメント。
    draft: Option<Draft>,
    /// ウォークスルーで示している範囲（ファイルと行）。
    pub(crate) highlight: Option<(PathBuf, usize, usize)>,
    /// コメントと質問の場所を、作業フォルダからの相対パスでなくフルパスで書くか（受け手が別のフォルダで働くとき）。
    pub(crate) full_places: bool,
    /// 空の状態の「⌘P で探す」が押された（呼ぶ側が `take_find_request` で受け取る）。
    find_requested: bool,
    /// PDF のビューアのページを開く口（内蔵ブラウザ。テストでは偽物）。
    pdf: PageBackend,
    /// Markdown のプレビューの mermaid の図（図の文ごとに覚える。タブをまたいで使う）。
    diagrams: Diagrams,
}

/// 範囲を選んで「ここを聞く」から、すぐ送る質問。
pub(crate) struct Ask {
    pub location: String,
    pub quote: String,
    pub text: String,
}

/// 書いている途中のレビューコメント。
struct Draft {
    path: PathBuf,
    start: usize,
    end: usize,
    text: String,
    /// 欄に字を入れる位置を移す（開いた直後）。
    focus: bool,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            root: None,
            kept: HashMap::new(),
            confirm_close: None,
            draft: None,
            highlight: None,
            full_places: false,
            find_requested: false,
            pdf: pdf_view::CEF_BACKEND,
            diagrams: Diagrams::default(),
        }
    }
}

impl Editor {
    /// PDF のビューアのページを開く口を差し替えます（テストの偽物）。
    #[cfg(test)]
    pub(crate) fn with_pdf_backend(mut self, pdf: PageBackend) -> Self {
        self.pdf = pdf;
        self
    }

    /// タブの文を書き換えます（テストで、保存していない編集を作るため）。
    #[cfg(test)]
    pub(crate) fn replace_text_for_test(&mut self, index: usize, text: &str) {
        if let Body::Text(file) = &mut self.tabs[index].body {
            file.text = text.to_owned();
        }
    }

    /// ファイルを開きます。もう開いていれば、そのタブを選びます（変えていなければ読み直します）。
    pub(crate) fn open(&mut self, root: &Path, path: &Path) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.path == path) {
            self.active = index;
            // 普通に開き直したら、利用者が選んだ見え方に戻す。
            self.tabs[index].showing_line = false;
            self.refresh(index);
            return;
        }
        let body = read_body(path, self.pdf);
        self.add_tab(root, path, body);
        self.active = self.tabs.len() - 1;
    }

    /// タブを後ろに足します（選ぶタブは変えない）。
    fn add_tab(&mut self, root: &Path, path: &Path, body: Body) {
        let relative = path.strip_prefix(root).unwrap_or(path);
        let parts: Vec<String> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        // 添えたファイルの写しは、置き場の名前でなく元の名前で出す。
        let name = crate::post_file::original_name(path)
            .or_else(|| parts.last().cloned())
            .unwrap_or_default();
        self.tabs.push(OpenFile {
            path: path.to_path_buf(),
            home: self.root.clone().unwrap_or_else(|| root.to_path_buf()),
            parts,
            name,
            body,
            goto: None,
            preview: has_preview(path).then_some(PreviewMode::Preview),
            showing_line: false,
            svg: None,
            git_lines: None,
        });
    }

    /// ファイルを開いて、その行を見せます（検索の結果から開くとき）。
    pub(crate) fn open_at(&mut self, root: &Path, path: &Path, line: usize) {
        self.open(root, path);
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.goto = Some(line.max(1));
            tab.showing_line = true;
        }
    }

    /// ディスクの中身と合わせます。変えていなければ読み直し、変えていてディスクも変わっていたら、衝突の印を付けます。
    fn refresh(&mut self, index: usize) {
        let pdf = self.pdf;
        let tab = &mut self.tabs[index];
        match &mut tab.body {
            // まだ見せていないタブは、見せるときに読む（`load`）。
            Body::Unread if index != self.active => {}
            Body::Text(file) if file.dirty() => {
                if read_text(&tab.path).is_some_and(|disk| disk != file.saved) {
                    file.conflict = true;
                }
            }
            // 画像はディスクで変わったときだけ読み直す（デコードし直すと重いため）。
            Body::Image(image) => {
                image.refresh(&tab.path);
            }
            // PDF もディスクで変わったとき（と、前に失敗していたとき）だけ開き直す（ビューアの表示の位置を
            // 残すため）。名前だけ .pdf に作り直された物は、ふつうに読み分ける。
            Body::Pdf(pdf) if pdf_view::is_pdf(&tab.path) => pdf.refresh(&tab.path),
            _ => tab.body = read_body(&tab.path, pdf),
        }
    }

    /// 開いているファイルを読み直します（エージェントが書き換えたあとに呼びます）。
    /// 消えたファイルのタブは閉じます（保存していない変更があるものは残します）。
    pub(crate) fn reload(&mut self) {
        let active_path = self.active_path().map(Path::to_path_buf);
        self.tabs.retain(|tab| tab.path.exists() || tab.dirty());
        for index in 0..self.tabs.len() {
            if self.tabs[index].path.exists() {
                self.refresh(index);
            }
        }
        self.confirm_close = None;
        self.active = active_path
            .and_then(|path| self.tabs.iter().position(|tab| tab.path == path))
            .unwrap_or(0);
    }

    /// 選んでいるタブをまだ読んでいなければ、読みます。
    fn load(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active)
            && matches!(tab.body, Body::Unread)
        {
            tab.body = read_body(&tab.path, self.pdf);
        }
    }

    /// 見る作業フォルダを替えます。前のフォルダのタブは覚えて閉じ、`root` で前に開いていたタブを並べ直します。中身は
    /// 選んでいるタブだけを読みます。保存していない変更があるタブは、どのフォルダを見ている間も残します。
    pub(crate) fn switch_root(&mut self, root: Option<&Path>) {
        let active = self.active_path().map(Path::to_path_buf);
        if let Some(before) = self.root.take() {
            // ほかのフォルダから残っているタブは、元のフォルダの側で覚えてある。
            let paths = self
                .tabs
                .iter()
                .filter(|tab| tab.home == before)
                .map(|tab| tab.path.clone())
                .collect();
            self.kept.insert(before, (paths, active));
        }
        self.close_all();
        self.root = root.map(Path::to_path_buf);
        let Some(root) = root else {
            return;
        };
        let (paths, active) = self.kept.remove(root).unwrap_or_default();
        let mut unsaved = std::mem::take(&mut self.tabs);
        for path in &paths {
            if let Some(at) = unsaved.iter().position(|tab| tab.path == *path) {
                self.tabs.push(unsaved.remove(at));
            } else if path.exists() {
                self.add_tab(root, path, Body::Unread);
            }
        }
        self.tabs.append(&mut unsaved);
        self.active = active
            .and_then(|active| self.tabs.iter().position(|tab| tab.path == active))
            .unwrap_or(0);
        self.load();
    }

    /// タブを閉じます。保存していない変更があるタブは残します。
    pub(crate) fn close_all(&mut self) {
        self.tabs.retain(OpenFile::dirty);
        self.active = 0;
        self.confirm_close = None;
    }

    /// エクスプローラーで名前を変えたファイル（フォルダならその中）のタブを、新しいパスに付け替えます。
    pub(crate) fn renamed(&mut self, root: &Path, from: &Path, to: &Path) {
        for tab in &mut self.tabs {
            if let Ok(rest) = tab.path.strip_prefix(from) {
                tab.path = if rest.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rest)
                };
                let relative = tab.path.strip_prefix(root).unwrap_or(&tab.path);
                tab.parts = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect();
                tab.name = tab.parts.last().cloned().unwrap_or_default();
            }
        }
    }

    /// ゴミ箱に入れたファイル（フォルダならその中）のタブを閉じます。
    pub(crate) fn removed(&mut self, path: &Path) {
        let active_path = self.active_path().map(Path::to_path_buf);
        self.tabs.retain(|tab| !tab.path.starts_with(path));
        self.confirm_close = None;
        self.active = active_path
            .and_then(|active| self.tabs.iter().position(|tab| tab.path == active))
            .unwrap_or(0);
    }

    /// `path`（フォルダならその中）に、保存していない変更があるか。
    pub(crate) fn has_unsaved(&self, path: &Path) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.path.starts_with(path) && tab.dirty())
    }

    /// 毎フレーム呼びます（エディタやプレビューを出していないフレームでも）。mermaid の図を描くページを進め、
    /// 描き終えた・終わらない・出さなくなった物を片付けます。
    pub(crate) fn tick(&mut self, ctx: &egui::Context, now: f64) {
        self.diagrams.pump(ctx, now);
    }

    /// 空の状態の「⌘P で探す」が押されたかを受け取ります（受け取ったら戻します）。
    pub(crate) fn take_find_request(&mut self) -> bool {
        std::mem::take(&mut self.find_requested)
    }

    pub(crate) fn active_path(&self) -> Option<&Path> {
        self.tabs.get(self.active).map(|tab| tab.path.as_path())
    }

    /// 選んでいるタブを開いたときに見ていた作業フォルダ。
    pub(crate) fn active_home(&self) -> Option<&Path> {
        self.tabs.get(self.active).map(|tab| tab.home.as_path())
    }

    /// 選んでいる画像のタブが ⌘＋ と ⌘− を使うか。
    pub(crate) fn image_takes_zoom(&self, ctx: &egui::Context) -> bool {
        matches!(
            self.tabs.get(self.active).map(|tab| &tab.body),
            Some(Body::Image(image)) if image_view::takes_zoom(ctx, image)
        )
    }

    /// ステータスバーに出す、選んでいるファイルの行数。
    pub(crate) fn active_line_count(&self) -> Option<usize> {
        match &self.tabs.get(self.active)?.body {
            Body::Text(file) => Some(file.text.lines().count()),
            _ => None,
        }
    }

    /// 保存していない変更があるファイルの数。
    pub(crate) fn unsaved_count(&self) -> usize {
        self.tabs.iter().filter(|tab| tab.dirty()).count()
    }

    /// 保存していない変更があるファイルと、その内容のハッシュ。
    pub(crate) fn unsaved(&self) -> crate::core::Unsaved {
        let texts = self.tabs.iter().filter_map(|tab| match &tab.body {
            Body::Text(file) if file.dirty() => Some((&tab.path, &file.text)),
            _ => None,
        });
        texts
            .map(|(path, text)| {
                let mut hasher = DefaultHasher::new();
                text.hash(&mut hasher);
                (path.clone(), hasher.finish())
            })
            .collect()
    }

    /// 保存していない変更をすべて保存します。保存できなかったもの（衝突を含む）があれば false。
    pub(crate) fn save_all(&mut self) -> bool {
        let mut all = true;
        for index in 0..self.tabs.len() {
            if self.tabs[index].dirty() && !self.save(index, false) {
                all = false;
            }
        }
        all
    }

    /// 保存します。開いてからディスクのほうも変わっていたら、`force` でなければ書かずに衝突の印を付けます。
    fn save(&mut self, index: usize, force: bool) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        let Body::Text(file) = &mut tab.body else {
            return false;
        };
        if !force {
            let disk = read_text(&tab.path);
            // 消えたファイルは、そのまま書き直してよい。
            if tab.path.exists() && disk.as_deref() != Some(file.saved.as_str()) {
                file.conflict = true;
                return false;
            }
        }
        match std::fs::write(&tab.path, &file.text) {
            Ok(()) => {
                file.saved = file.text.clone();
                file.conflict = false;
                file.error = None;
                true
            }
            Err(error) => {
                file.error = Some(error.to_string());
                false
            }
        }
    }

    /// 衝突したとき、ディスクの中身で置き換えます（このタブの変更は捨てます）。
    fn discard(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.body = read_body(&tab.path, self.pdf);
        }
    }

    /// 選んでいるタブを閉じます（⌘W）。保存していない変更があれば確かめます。
    pub(crate) fn close_active(&mut self) {
        match self.tabs.get(self.active) {
            Some(tab) if tab.dirty() => self.confirm_close = Some(self.active),
            Some(_) => self.close(self.active),
            None => {}
        }
    }

    fn close(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        // ほかのフォルダのタブを閉じたら、そのフォルダに戻っても開き直さない。
        if let Some((paths, _)) = self.kept.get_mut(&tab.home) {
            paths.retain(|path| *path != tab.path);
        }
        if index < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
    }

    #[cfg(test)]
    pub(crate) fn tab_names(&self) -> Vec<&str> {
        self.tabs.iter().map(|tab| tab.name.as_str()).collect()
    }

    /// エディタを出します。行番号を押すと、その行（選んでいる範囲があればその範囲）への
    /// レビューコメントを書き始め、書いたものは `comments` に足します。
    /// `git` からは、ブランチで変えたファイルのタブの点と、行番号の左の行の印を出します。
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        texts: &EditorTexts,
        comments: &mut Vec<ReviewComment>,
        git: &mut GitMarks,
    ) -> Option<Ask> {
        if self.tabs.is_empty() {
            let mut empty = crate::status_ui::EmptyState::new(Icon::File, &texts.empty)
                .place(crate::status_ui::EmptyPlace::Center);
            if let Some(find) = &texts.find {
                empty = empty.action(Icon::Search, find, ButtonTone::Normal);
            }
            self.find_requested |= empty.show(ui).is_some();
            return None;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        // ⌘S（Ctrl+S）で、選んでいるファイルを保存する。
        let save = ui.input_mut(|input| {
            input.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND,
                egui::Key::S,
            ))
        });
        if save {
            self.save(self.active, false);
        }
        if let Some(tab) = self.tabs.get_mut(self.active)
            && let Body::Image(image) = &mut tab.body
        {
            image_view::shortcuts(ui, image);
        }
        egui::Panel::top("editor_tabs")
            .exact_size(TAB_HEIGHT)
            .frame(Frame::new().fill(theme::BG_CHROME))
            .show(ui, |ui| self.tab_bar(ui, texts, git));
        self.confirm_dialog(ui, texts);
        if self.tabs.is_empty() {
            return None;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.load();
        let index = self.active;
        let mut save_now = false;
        let mut overwrite = false;
        let mut discard = false;
        let tab = &mut self.tabs[index];
        let shown_preview = tab.shown_preview();
        egui::Panel::top("editor_crumb")
            .exact_size(CRUMB_HEIGHT)
            .frame(
                Frame::new()
                    .fill(theme::BG_PANEL)
                    .inner_margin(tokens::pad(tokens::SP_16, 0.0)),
            )
            .show(ui, |ui| {
                // 右のボタンを先に置き、残りの幅にパンくずを切り詰めて出す（狭いときに重ならないように）。
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Body::Image(image) = &mut tab.body {
                        image_view::controls(ui, image, &texts.image);
                        ui.add_space(crate::tokens::SP_8);
                    }
                    if let Body::Text(file) = &tab.body {
                        let button = ui
                            .add_enabled_ui(file.dirty() && !file.conflict, |ui| {
                                text_button(ui, Icon::Check, &texts.save, ButtonTone::Primary)
                            })
                            .inner;
                        if button.clicked() {
                            save_now = true;
                        }
                        if let Some(mut mode) = shown_preview {
                            ui.add_space(tokens::SP_4);
                            let response = crate::widgets::segmented(
                                ui,
                                "editor_preview_mode",
                                &mut mode,
                                &[
                                    Segment {
                                        value: PreviewMode::Preview,
                                        icon: Icon::Eye,
                                        label: &texts.preview,
                                    },
                                    Segment {
                                        value: PreviewMode::Split,
                                        icon: Icon::Columns,
                                        label: &texts.split,
                                    },
                                    Segment {
                                        value: PreviewMode::Source,
                                        icon: Icon::Code,
                                        label: &texts.source,
                                    },
                                ],
                                false,
                            );
                            // 利用者が選んだ見え方は、そのまま覚える（行を示して開いた間の「並べる」も外す）。
                            if response.changed() {
                                tab.preview = Some(mode);
                                tab.showing_line = false;
                            }
                        }
                        ui.add_space(tokens::SP_8);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                        breadcrumb(ui, &tab.parts);
                    });
                });
            });
        if let Body::Text(file) = &tab.body
            && (file.conflict || file.error.is_some())
        {
            // ディスクとの衝突は人の対応待ちの帯、保存の失敗は失敗の帯（Banner）。
            egui::Panel::top("editor_conflict")
                .show_separator_line(false)
                .frame(Frame::new())
                .show(ui, |ui| {
                    if file.conflict {
                        let actions = [
                            BannerAction::new(
                                Icon::Reload,
                                &texts.reload_from_disk,
                                ButtonTone::Normal,
                            ),
                            BannerAction::new(Icon::Edit, &texts.overwrite, ButtonTone::Danger),
                        ];
                        match Banner::new(BannerMark::Await(Icon::Warning), &texts.conflict)
                            .show(ui, &actions)
                        {
                            Some(0) => discard = true,
                            Some(_) => overwrite = true,
                            None => {}
                        }
                    } else if let Some(error) = &file.error {
                        Banner::new(BannerMark::Error, &texts.save_failed)
                            .note(error)
                            .show(ui, &[]);
                    }
                });
        }
        let relative = if self.full_places {
            tab.path.to_string_lossy().into_owned()
        } else {
            tab.parts.join("/")
        };
        let mut asked = None;
        if let Some(draft) = &mut self.draft
            && draft.path == tab.path
            && let Body::Text(file) = &tab.body
        {
            let mut add = false;
            let mut cancel = false;
            let mut ask = false;
            egui::Panel::bottom("editor_comment")
                .frame(
                    Frame::new()
                        .fill(theme::BG_SURFACE)
                        .inner_margin(tokens::pad(tokens::SP_16, tokens::SP_8)),
                )
                .show(ui, |ui| {
                    let place = ReviewComment {
                        path: relative.clone(),
                        start: draft.start,
                        end: draft.end,
                        quote: String::new(),
                        text: String::new(),
                    }
                    .place();
                    ui.prose(
                        RichText::new(texts.comment_title.replace("{place}", &place))
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    );
                    let id = ui.scope_id().with("editor_comment_text");
                    let response = crate::widgets::TextField::multi(&mut draft.text, 2)
                        .id(id)
                        .hint(texts.comment_placeholder.clone())
                        .show(ui);
                    if std::mem::take(&mut draft.focus) {
                        response.request_focus();
                    }
                    if response.has_focus()
                        && ui.input(|input| {
                            input.key_pressed(egui::Key::Enter) && input.modifiers.command
                        })
                    {
                        add = true;
                    }
                    if response.has_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Escape))
                    {
                        cancel = true;
                    }
                    ui.horizontal(|ui| {
                        let ready = !draft.text.trim().is_empty();
                        add |= ui
                            .add_enabled_ui(ready, |ui| {
                                text_button(ui, Icon::Add, &texts.comment_add, ButtonTone::Normal)
                            })
                            .inner
                            .tip_keys(&texts.comment_add, "⌘Enter")
                            .clicked();
                        ask |= ui
                            .add_enabled_ui(ready, |ui| {
                                text_button(ui, Icon::Send, &texts.ask, ButtonTone::Primary)
                            })
                            .inner
                            .clicked();
                        cancel |= text_button(ui, Icon::Close, &texts.cancel, ButtonTone::Normal)
                            .clicked();
                    });
                });
            if ask && !draft.text.trim().is_empty() {
                let location = ReviewComment {
                    path: relative.clone(),
                    start: draft.start,
                    end: draft.end,
                    quote: String::new(),
                    text: String::new(),
                }
                .place();
                asked = Some(Ask {
                    location,
                    quote: review::quote(&file.text, draft.start, draft.end),
                    text: draft.text.trim().to_owned(),
                });
                cancel = true;
            }
            if add && !draft.text.trim().is_empty() {
                comments.push(ReviewComment {
                    path: relative.clone(),
                    start: draft.start,
                    end: draft.end,
                    quote: review::quote(&file.text, draft.start, draft.end),
                    text: draft.text.trim().to_owned(),
                });
                cancel = true;
            }
            if cancel {
                self.draft = None;
            }
        }
        if let Body::Image(image) = &tab.body {
            image_view::info_bar(ui, image);
        }
        let marked: Vec<(usize, usize)> = comments
            .iter()
            .filter(|comment| comment.path == relative)
            .map(|comment| (comment.start, comment.end))
            .collect();
        let mut clicked = None;
        let highlight = self
            .highlight
            .as_ref()
            .filter(|(path, ..)| *path == tab.path)
            .map(|(_, start, end)| (*start, *end));
        let now = ui.input(|input| input.time);
        if let Some(wait) = update_git_lines(tab, git.baseline(ui.ctx(), &tab.path), now) {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
        let git_lines = tab.git_lines.as_ref().map(|lines| &lines.marks);
        let diagrams = &mut self.diagrams;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(theme::BG_PANEL))
            .show(ui, |ui| match &mut tab.body {
                Body::Text(file) => match shown_preview {
                    Some(PreviewMode::Preview) => {
                        preview(ui, &tab.path, &file.text, &mut tab.svg, diagrams, texts)
                    }
                    Some(PreviewMode::Split) => {
                        ui.columns(2, |columns| {
                            clicked = code(
                                &mut columns[0],
                                &tab.path,
                                file,
                                tab.goto.take(),
                                &marked,
                                highlight,
                                git_lines,
                                texts,
                            );
                            preview(
                                &mut columns[1],
                                &tab.path,
                                &file.text,
                                &mut tab.svg,
                                diagrams,
                                texts,
                            );
                        });
                    }
                    _ => {
                        clicked = code(
                            ui,
                            &tab.path,
                            file,
                            tab.goto.take(),
                            &marked,
                            highlight,
                            git_lines,
                            texts,
                        );
                    }
                },
                Body::Image(image) => image_view::show(ui, &tab.path, image, &texts.image),
                Body::Pdf(pdf) => pdf_view::show(ui, &tab.path, pdf, &texts.pdf),
                Body::Binary => notice(ui, &texts.binary),
                Body::TooLarge => notice(ui, &texts.too_large),
                Body::Failed(error) => notice(ui, error),
                // 描く前に `load` で読んである。
                Body::Unread => {}
            });
        if let Some(gutter) = clicked {
            let (start, end) = match (&self.draft, gutter.selection) {
                // ⇧ を押しながらなら、書いている範囲を広げる。
                (Some(draft), _) if gutter.shift && draft.path == tab.path => {
                    (draft.start.min(gutter.line), draft.end.max(gutter.line))
                }
                (_, Some((first, last))) if (first..=last).contains(&gutter.line) => (first, last),
                _ => (gutter.line, gutter.line),
            };
            let text = self
                .draft
                .take()
                .filter(|draft| draft.path == tab.path)
                .map(|draft| draft.text)
                .unwrap_or_default();
            self.draft = Some(Draft {
                path: tab.path.clone(),
                start,
                end,
                text,
                focus: true,
            });
        }
        if save_now {
            self.save(index, false);
        }
        if overwrite {
            self.save(index, true);
        }
        if discard {
            self.discard(index);
        }
        asked
    }

    #[cfg(test)]
    pub(crate) fn active_preview(&self) -> Option<PreviewMode> {
        self.tabs.get(self.active)?.shown_preview()
    }

    /// 保存していない変更があるタブを閉じるときの確認。
    fn confirm_dialog(&mut self, ui: &mut Ui, texts: &EditorTexts) {
        let Some(index) = self.confirm_close else {
            return;
        };
        let Some(name) = self.tabs.get(index).map(|tab| tab.name.clone()) else {
            self.confirm_close = None;
            return;
        };
        let message = texts.close_unsaved.replace("{name}", &name);
        // 保存しないは左下に控えめで、保存して閉じるは右下（macOS の保存の確認と同じ並び）。
        let answer = Confirm {
            id_salt: "editor_close_unsaved",
            icon: Icon::Warning,
            title: &texts.unsaved_title,
            message: &message,
            detail: None,
            avatar: None,
            close_label: &texts.cancel,
            confirm: DialogButton::new(Icon::Check, &texts.save, ButtonTone::Primary),
            other: Some(DialogButton::new(
                Icon::Trash,
                &texts.dont_save,
                ButtonTone::Quiet,
            )),
        }
        .show(ui.ctx());
        let choice = match answer {
            Some(ConfirmChoice::Confirm) => Some(true),
            Some(ConfirmChoice::Other) => Some(false),
            Some(ConfirmChoice::Close) => {
                self.confirm_close = None;
                None
            }
            None => None,
        };
        match choice {
            Some(true) => {
                self.confirm_close = None;
                if self.save(index, false) {
                    self.close(index);
                }
            }
            Some(false) => {
                self.confirm_close = None;
                self.close(index);
            }
            None => {}
        }
    }

    fn tab_bar(&mut self, ui: &mut Ui, texts: &EditorTexts, git: &GitMarks) {
        let tabs: Vec<crate::list::Tab<'_>> = self
            .tabs
            .iter()
            .map(|tab| {
                let icon = match tab.body {
                    Body::Image(_) => Icon::Image,
                    // PDF の形のアイコンは無いので、ファイルの形（icons.rs に合う物ができたら差し替える）。
                    Body::Pdf(_) => Icon::File,
                    _ => Icon::File,
                };
                let mut item = crate::list::Tab::new(crate::list::TabLead::Icon(icon), &tab.name);
                if tab.dirty() {
                    item.mark = crate::list::TabMark::Dirty;
                    item.mark_tip = Some(&texts.tab_unsaved);
                } else if let Some(kind) = git.branch_change(&tab.path) {
                    item.mark = crate::list::TabMark::Changed(crate::git_marks::change_color(kind));
                    item.mark_tip = Some(match kind {
                        crate::git::ChangeKind::Added => &texts.tab_branch_added,
                        _ => &texts.tab_branch_modified,
                    });
                }
                item
            })
            .collect();
        let picked = crate::list::tab_bar(
            ui,
            egui::Id::unique("editor_tab_scroll"),
            &tabs,
            Some(self.active),
            &texts.close,
            |_| {},
        );
        let action = match (picked.closed, picked.selected) {
            (Some(index), _) => Some(Action::Close(index)),
            (None, Some(index)) => Some(Action::Select(index)),
            (None, None) => None,
        };
        match action {
            // 今のタブを押しただけなら、見え方は変えない（並べている最中に戻さない）。
            Some(Action::Select(index)) if index == self.active => {}
            Some(Action::Select(index)) => {
                // ほかのタブから選び直したら、利用者が選んだ見え方に戻す。
                self.active = index;
                self.tabs[index].showing_line = false;
            }
            Some(Action::Close(index)) if self.tabs[index].dirty() => {
                self.confirm_close = Some(index);
            }
            Some(Action::Close(index)) => self.close(index),
            None => {}
        }
    }
}

/// タブの下の、パスの帯（`src › components › MenuCard.tsx`）。
fn breadcrumb(ui: &mut Ui, parts: &[String]) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_4;
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                Icon::ChevronRight.show(ui, IconSize::Small, theme::TEXT_TERTIARY);
            }
            ui.add(
                egui::Label::new(
                    RichText::new(part)
                        .font(tokens::TextRole::Mono.font())
                        .color(theme::TEXT_SECONDARY),
                )
                .selectable(false),
            );
        }
    });
}

fn notice(ui: &mut Ui, text: &str) {
    ui.centered_and_justified(|ui| {
        ui.prose(RichText::new(text).color(theme::TEXT_SECONDARY));
    });
}

/// これより大きいファイルは、色分けせずに出します（打つたびの色分けが重いため）。
const MAX_HIGHLIGHT_BYTES: usize = 256 * 1024;
/// 基点か今の中身がこれより大きいファイルは、行の印を出しません（打つたびに照らし合わせるため）。
const MAX_GIT_LINES_BYTES: usize = 256 * 1024;

/// 打ち終わってから行の印を作り直すまで待つ時間（秒）。打つたびに照らし合わせて打鍵が詰まらないように。
const GIT_LINES_DELAY: f64 = 0.3;

/// ブランチの基点からの行の印を、基点か中身が変わったときだけ作り直します（`base` が無ければ消す）。
/// 打っている間は前の印のまま待ち、最後に打ってから `GIT_LINES_DELAY` 経ったら作り直します。
/// まだ待つときは、作り直すまでの残りの時間を返します（呼ぶ側が描き直しを頼む）。
fn update_git_lines(tab: &mut OpenFile, base: Option<Arc<str>>, now: f64) -> Option<f64> {
    let (Body::Text(file), Some(base)) = (&tab.body, base) else {
        tab.git_lines = None;
        return None;
    };
    if file.text.len() > MAX_GIT_LINES_BYTES || base.len() > MAX_GIT_LINES_BYTES {
        tab.git_lines = None;
        return None;
    }
    let (fresh, same_base) = tab.git_lines.as_ref().map_or((false, false), |lines| {
        (
            lines.base == base && lines.text == file.text,
            lines.base == base,
        )
    });
    if fresh {
        return None;
    }
    // 基点が変わった・初めて作るときはすぐ。打っている途中なら待つ。
    let wait = file
        .edited_at
        .map_or(0.0, |at| GIT_LINES_DELAY - (now - at));
    if same_base && wait > 0.0 {
        return Some(wait);
    }
    tab.git_lines = Some(GitLines {
        marks: crate::diff::line_marks(&base, &file.text),
        base,
        text: file.text.clone(),
    });
    None
}

/// 行番号の列の左に置く、行の印の場所（幅 `GIT_LINE_MARK_W`・行番号から `GIT_LINE_MARK_GAP` 離す）。
fn git_line_mark(gutter_left: f32, top: f32, bottom: f32) -> egui::Rect {
    let right = gutter_left - tokens::GIT_LINE_MARK_GAP;
    egui::Rect::from_min_max(
        egui::pos2(right - tokens::GIT_LINE_MARK_W, top),
        egui::pos2(right, bottom),
    )
}

/// 行の印の色（足した `OK`・変えた `WARN`。消した所は `DANGER`）。
fn line_change_color(change: LineChange) -> egui::Color32 {
    match change {
        LineChange::Added => theme::OK,
        LineChange::Modified => theme::WARN,
    }
}

/// 行番号を付けて、編集できる本文を出します。構文は拡張子で色分けします。
/// 行番号を押したこと。
struct GutterClick {
    line: usize,
    shift: bool,
    /// そのとき選んでいた行の範囲。
    selection: Option<(usize, usize)>,
}

/// 文字の位置（文字数）が何行目か（1 から）。
fn line_of(text: &str, offset: usize) -> usize {
    text.chars().take(offset).filter(|ch| *ch == '\n').count() + 1
}

/// エディタの本文。コメントの付いた行（`marked`）は行番号の色を変え、行番号を押すと返します。
/// `git_lines` があれば、行番号の左にブランチの基点から変わった行の印を描きます。
#[allow(clippy::too_many_arguments)] // 本文の描き方の材料（コメント・示す範囲・行の印）を、まとめずにそのまま受ける。
fn code(
    ui: &mut Ui,
    path: &Path,
    file: &mut TextFile,
    goto: Option<usize>,
    marked: &[(usize, usize)],
    shown_range: Option<(usize, usize)>,
    git_lines: Option<&LineMarks>,
    texts: &EditorTexts,
) -> Option<GutterClick> {
    let font = FontId::monospace(CODE_SIZE);
    let line_count = file.text.lines().count().max(1) + usize::from(file.text.ends_with('\n'));
    let digits = line_count.to_string().len().max(2);
    let language = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("txt")
        .to_owned();
    let highlight = file.text.len() <= MAX_HIGHLIGHT_BYTES;
    let theme = egui_extras::syntax_highlighting::CodeTheme::dark(CODE_SIZE);
    let mut layouter = |ui: &Ui, buffer: &dyn egui::TextBuffer, wrap_width: f32| {
        let mut job = if highlight {
            egui_extras::syntax_highlighting::highlight(
                ui.ctx(),
                ui.style(),
                &theme,
                buffer.as_str(),
                &language,
            )
        } else {
            egui::text::LayoutJob::simple(
                buffer.as_str().to_owned(),
                font.clone(),
                theme::TEXT_PRIMARY,
                f32::INFINITY,
            )
        };
        job.wrap.max_width = wrap_width;
        ui.fonts_mut(|fonts| fonts.layout_job(job))
    };
    let text_id = ui.make_persistent_id(("editor_text", path));
    // 1 行目を、パスの帯の下の線から離す。
    ui.add_space(tokens::SP_4);
    let scroll = egui::ScrollArea::both()
        .id_salt(("editor_body", path))
        .auto_shrink(false);
    // 見せる行の頭の字の位置。並べる表示などで長い行が折り返すと、行の番号 × 行の高さでは
    // 位置がずれるので、描いた文字の実際の位置へ動かす（下の scroll_to_rect）。
    let mut goto_offset = None;
    if let Some(line) = goto {
        // 行の頭にカーソルを置く。
        let offset: usize = file
            .text
            .split_inclusive('\n')
            .take(line - 1)
            .map(|part| part.chars().count())
            .sum();
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), text_id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(offset),
            )));
        state.store(ui.ctx(), text_id);
        ui.memory_mut(|memory| memory.request_focus(text_id));
        goto_offset = Some(offset);
    }
    let mut clicked = None;
    scroll.show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(tokens::SP_16);
            // 行番号の列。番号は本文を描いたあとで、本文の行（折り返した行の 1 段目）の高さにそろえて描く。
            let gutter_left = ui.cursor().left();
            let gutter_width = ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap("9".repeat(digits), font.clone(), theme::TEXT_TERTIARY)
                    .size()
                    .x
            });
            ui.add_space(gutter_width);
            ui.add_space(tokens::SP_16);
            let output = egui::TextEdit::multiline(&mut file.text)
                .id(text_id)
                .font(font.clone())
                .code_editor()
                .frame(egui::Frame::NONE)
                .desired_width(f32::INFINITY)
                .desired_rows(line_count)
                .lock_focus(true)
                .layouter(&mut layouter)
                .show(ui);
            // 本文の行ごとの位置（何行目か、上と下）。折り返した行は 2 段目からは番号を描かない。
            let origin = output.galley_pos;
            let mut lines: Vec<(usize, f32, f32)> = Vec::new();
            let mut line = 1;
            let mut starts = true;
            for row in &output.galley.rows {
                let rect = row.rect().translate(origin.to_vec2());
                if starts {
                    lines.push((line, rect.top(), rect.bottom()));
                } else if let Some(last) = lines.last_mut() {
                    last.2 = rect.bottom();
                }
                starts = row.ends_with_newline;
                if row.ends_with_newline {
                    line += 1;
                }
            }
            let top = lines.first().map_or(origin.y, |first| first.1);
            let bottom = lines.last().map_or(origin.y, |last| last.2);
            let gutter_rect = egui::Rect::from_min_max(
                egui::pos2(gutter_left, top),
                egui::pos2(gutter_left + gutter_width, bottom),
            );
            let row_height = ui.fonts_mut(|fonts| fonts.row_height(&font));
            let painter = ui.painter();
            // 見えている行だけ描く（大きいファイルでも番号を描く手間が増えないように）。
            let visible = ui.clip_rect().y_range();
            for &(line, top, bottom) in &lines {
                if bottom < visible.min || top > visible.max {
                    continue;
                }
                let commented = marked
                    .iter()
                    .any(|(start, end)| (*start..=*end).contains(&line));
                let shown = shown_range.is_some_and(|(start, end)| (start..=end).contains(&line));
                let (color, background) = if commented {
                    (theme::SEND_FG, Some(theme::SEND_BG))
                } else if shown {
                    (theme::IDE, Some(theme::BG_SELECTED_IDE))
                } else {
                    (theme::TEXT_TERTIARY, None)
                };
                let row = egui::Rect::from_min_max(
                    egui::pos2(gutter_rect.left(), top),
                    egui::pos2(gutter_rect.right(), bottom),
                );
                if let Some(background) = background {
                    painter.rect_filled(row, 0.0, background);
                }
                painter.text(
                    egui::pos2(row.right(), top + row_height / 2.0),
                    egui::Align2::RIGHT_CENTER,
                    line.to_string(),
                    font.clone(),
                    color,
                );
                if let Some(change) =
                    git_lines.and_then(|marks| marks.lines.get(line - 1)?.as_ref())
                {
                    painter.rect_filled(
                        git_line_mark(gutter_left, top, bottom),
                        0.0,
                        line_change_color(*change),
                    );
                }
            }
            // 消した所は、行の境（消した行の下にある行の上の辺）に短い線を描く。
            for &after in git_lines.map_or(&[][..], |marks| marks.removed.as_slice()) {
                let Some(y) = (match after {
                    0 => lines.first().map(|first| first.1),
                    after => lines.get(after - 1).map(|line| line.2),
                }) else {
                    continue;
                };
                if !visible.contains(y) {
                    continue;
                }
                let half = tokens::GIT_LINE_REMOVED_H / 2.0;
                painter.rect_filled(
                    git_line_mark(gutter_left, y - half, y + half),
                    0.0,
                    theme::DANGER,
                );
            }
            let gutter = ui.interact(gutter_rect, text_id.with("gutter"), Sense::click());
            gutter.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, &texts.comment_tip)
            });
            let gutter = gutter
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .tip(&texts.comment_tip);
            if gutter.clicked()
                && let Some(pointer) = gutter.interact_pointer_pos()
            {
                let line = lines
                    .iter()
                    .find(|(_, _, bottom)| pointer.y < *bottom)
                    .or(lines.last())
                    .map_or(1, |(line, _, _)| *line)
                    .clamp(1, line_count);
                let selection = egui::text_edit::TextEditState::load(ui.ctx(), text_id)
                    .and_then(|state| state.cursor.char_range())
                    .filter(|range| !range.is_empty())
                    .map(|range| {
                        let [first, last] = range.sorted_cursors();
                        let (first_index, last_index): (usize, usize) =
                            (first.index.into(), last.index.into());
                        let first = line_of(&file.text, first_index);
                        // 行の頭で終わる選びは、その行を含めない。
                        let mut last_line = line_of(&file.text, last_index);
                        if last_line > first
                            && file.text.chars().nth(last_index.saturating_sub(1)) == Some('\n')
                        {
                            last_line -= 1;
                        }
                        (first, last_line)
                    });
                clicked = Some(GutterClick {
                    line,
                    shift: ui.input(|input| input.modifiers.shift),
                    selection,
                });
            }
            if let Some(offset) = goto_offset {
                // その行を上から少し下（3 行分の余白）に見せる。
                let row = ui.fonts_mut(|fonts| fonts.row_height(&font));
                let at = output
                    .galley
                    .pos_from_cursor(egui::text::CCursor::new(offset))
                    .translate(output.galley_pos.to_vec2());
                let target = egui::Rect::from_min_max(
                    egui::pos2(at.left(), at.top() - 3.0 * row),
                    at.left_bottom(),
                );
                ui.scroll_to_rect(target, Some(egui::Align::TOP));
            }
            if output.response.changed() {
                file.error = None;
                file.edited_at = Some(ui.input(|input| input.time));
            }
        });
    });
    clicked
}

/// プレビュー。Markdown は会話と同じ読み方で、SVG は絵で出します（書き換えは見えている字のまま、すぐ映ります）。
/// Markdown の mermaid のコードブロックは、図にします（`diagram.rs`。会話では図にしない。tanacode と同じ）。
fn preview(
    ui: &mut Ui,
    path: &Path,
    text: &str,
    svg: &mut Option<SvgPreview>,
    diagrams: &mut Diagrams,
    texts: &EditorTexts,
) {
    if is_svg(path) {
        svg_preview(ui, path, text, svg, texts);
        return;
    }
    let ctx = ui.ctx().clone();
    let now = ui.input(|input| input.time);
    let diagrams = std::cell::RefCell::new(diagrams);
    let diagram = |source: &str| {
        diagrams
            .borrow_mut()
            .view(&ctx, source, now, &texts.diagram)
    };
    egui::ScrollArea::vertical()
        .id_salt(("markdown_preview", path))
        .auto_shrink(false)
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(tokens::pad(tokens::SP_24, tokens::SP_16))
                .show(ui, |ui| {
                    // 読みやすい幅で止めるが、列が狭いときは列の幅に合わせる（`set_max_width` は今の幅より
                    // 広くもできるので、列の幅を超えないようにする。超えると本文が窓の右へはみ出す）。
                    ui.set_max_width(ui.available_width().min(tokens::PREVIEW_TEXT_MAX));
                    let options = crate::markdown::Options {
                        diagram: Some(&diagram),
                        ..Default::default()
                    };
                    let size = crate::tokens::TextRole::Chat.size();
                    crate::markdown::show_with(ui, text, size, &options);
                });
        });
    // 描くのを進めるのは `Editor::tick`（プレビューを出していないフレームでも毎フレーム呼ぶ）。
}

/// SVG のプレビュー。幅に収まるように縮め、元の大きさより大きくはしません。
fn svg_preview(
    ui: &mut Ui,
    path: &Path,
    text: &str,
    svg: &mut Option<SvgPreview>,
    texts: &EditorTexts,
) {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let source = hasher.finish();
    if svg.as_ref().is_none_or(|svg| svg.source != source) {
        let image = rasterize_svg(text)
            .map(|image| {
                ui.ctx().load_texture(
                    format!("svg_preview:{}", path.display()),
                    image,
                    egui::TextureOptions::LINEAR,
                )
            })
            .map_err(|_| ());
        *svg = Some(SvgPreview { source, image });
    }
    egui::ScrollArea::both()
        .id_salt(("svg_preview", path))
        .auto_shrink(false)
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(tokens::pad(tokens::SP_16, tokens::SP_16))
                .show(ui, |ui| {
                    match svg.as_ref().map(|svg| &svg.image) {
                        Some(Ok(texture)) => {
                            // 2 倍で描いたので、元の大きさは半分。
                            let natural = texture.resolution_vec2() / 2.0;
                            let width = natural.x.min(ui.available_width()).max(1.0);
                            let size = natural * (width / natural.x.max(1.0));
                            ui.add(egui::Image::new((texture.id(), size)));
                        }
                        _ => {
                            ui.prose(
                                egui::RichText::new(&texts.svg_invalid)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        }
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 作業フォルダを替えて戻ると_開いていたタブも戻る() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = |dir: &Path, name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "x").unwrap();
            path
        };
        let (a, b, gone) = (
            file(first.path(), "a.txt"),
            file(first.path(), "b.txt"),
            file(first.path(), "gone.txt"),
        );
        let mut editor = Editor::default();
        editor.switch_root(Some(first.path()));
        for path in [&a, &gone, &b] {
            editor.open(first.path(), path);
        }
        editor.open(first.path(), &a);
        editor.switch_root(Some(second.path()));
        assert!(editor.tab_names().is_empty());
        editor.open(second.path(), &file(second.path(), "c.txt"));
        std::fs::remove_file(&gone).unwrap();
        editor.switch_root(Some(first.path()));
        assert_eq!(editor.tab_names(), ["a.txt", "b.txt"]);
        assert_eq!(editor.active_path(), Some(a.as_path()));
        editor.switch_root(Some(second.path()));
        assert_eq!(editor.tab_names(), ["c.txt"]);
    }

    #[test]
    fn 別のフォルダを見ている間に保存したタブも_元のフォルダに残る() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let [a, b, c] = [
            (first.path(), "a.txt"),
            (first.path(), "b.txt"),
            (second.path(), "c.txt"),
        ]
        .map(|(dir, name)| {
            std::fs::write(dir.join(name), "x").unwrap();
            dir.join(name)
        });
        let mut editor = Editor::default();
        editor.switch_root(Some(first.path()));
        editor.open(first.path(), &a);
        editor.open(first.path(), &b);
        editor.replace_text_for_test(0, "y");
        editor.switch_root(Some(second.path()));
        editor.open(second.path(), &c);
        assert_eq!(editor.tab_names(), ["a.txt", "c.txt"]);
        assert!(editor.save_all());
        editor.switch_root(Some(first.path()));
        assert_eq!(editor.tab_names(), ["a.txt", "b.txt"]);
        editor.switch_root(Some(second.path()));
        assert_eq!(editor.tab_names(), ["c.txt"]);
        // 別のフォルダを見ている間に閉じたタブは、戻っても開き直さない。
        editor.switch_root(Some(first.path()));
        editor.open(first.path(), &a);
        editor.replace_text_for_test(0, "z");
        editor.switch_root(Some(second.path()));
        let at = editor.tabs.iter().position(|tab| tab.path == a).unwrap();
        editor.close(at);
        editor.switch_root(Some(first.path()));
        assert_eq!(editor.tab_names(), ["b.txt"]);
    }

    #[test]
    fn フォルダを戻したら_見えているタブだけを読む() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut editor = Editor::default();
        editor.switch_root(Some(first.path()));
        for name in ["a.txt", "b.txt"] {
            std::fs::write(first.path().join(name), name).unwrap();
            editor.open(first.path(), &first.path().join(name));
        }
        editor.switch_root(Some(second.path()));
        editor.switch_root(Some(first.path()));
        let unread = |editor: &Editor| {
            let tabs = editor.tabs.iter();
            tabs.map(|tab| matches!(tab.body, Body::Unread))
                .collect::<Vec<_>>()
        };
        assert_eq!(unread(&editor), [true, false]);
        editor.reload();
        assert_eq!(unread(&editor), [true, false]);
        // 選んだら読む。
        editor.open(first.path(), &first.path().join("a.txt"));
        assert_eq!(unread(&editor), [false, false]);
        assert_eq!(editor.active_line_count(), Some(1));
    }

    #[test]
    fn svgを絵にし_外のファイルは読まない() {
        let image = rasterize_svg(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#f00"/></svg>"##,
        )
        .unwrap();
        assert_eq!(image.resolution(), [20, 40]);
        assert_eq!(image.pixels()[0], egui::Color32::from_rgb(255, 0, 0));
        assert!(rasterize_svg("<svg").is_err());
        // 外のファイルを指す画像は読まない（読めても描かない）。
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        std::fs::write(&png, b"not really").unwrap();
        let text = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4"><image href="{}" width="4" height="4"/></svg>"#,
            png.display()
        );
        let image = rasterize_svg(&text).unwrap();
        assert!(image.pixels().iter().all(|pixel| pixel.a() == 0));
        assert!(has_preview(Path::new("logo.SVG")));
    }

    fn texts() -> EditorTexts {
        EditorTexts {
            empty: String::new(),
            find: None,
            binary: String::new(),
            too_large: String::new(),
            close: String::new(),
            save: String::new(),
            dont_save: String::new(),
            cancel: String::new(),
            close_unsaved: String::new(),
            unsaved_title: String::new(),
            conflict: String::new(),
            reload_from_disk: String::new(),
            overwrite: String::new(),
            save_failed: String::new(),
            comment_tip: String::new(),
            comment_title: String::new(),
            comment_placeholder: String::new(),
            comment_add: String::new(),
            ask: String::new(),
            preview: String::new(),
            split: String::new(),
            source: String::new(),
            svg_invalid: String::new(),
            tab_unsaved: "Unsaved changes".into(),
            tab_branch_added: "Added in this branch".into(),
            tab_branch_modified: "Modified in this branch".into(),
            image: ImageTexts {
                fit: String::new(),
                actual: String::new(),
                zoom_in: String::new(),
                zoom_out: String::new(),
                loading: String::new(),
                too_large: String::new(),
                invalid: String::new(),
                crashed: String::new(),
                too_large_bytes: String::new(),
                too_large_pixels: String::new(),
            },
            pdf: PdfTexts {
                loading: String::new(),
                too_large: String::new(),
                too_large_bytes: String::new(),
                failed: String::new(),
                not_ready: String::new(),
                viewer_closed: String::new(),
                crashed: String::new(),
            },
            diagram: DiagramTexts {
                failed: String::new(),
                not_ready: String::new(),
                timed_out: String::new(),
                viewer_closed: String::new(),
                too_large: String::new(),
                image_failed: String::new(),
                unreadable: String::new(),
            },
        }
    }

    #[test]
    fn 行の印は打っている間は待ち_打ち終わってから作り直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, "a\nb\n").unwrap();
        let mut editor = Editor::default();
        editor.open(dir.path(), &path);
        let tab = &mut editor.tabs[0];
        let base: Arc<str> = Arc::from("a\n");
        // 初めてはすぐ作る
        assert_eq!(update_git_lines(tab, Some(base.clone()), 10.0), None);
        let marks = |tab: &OpenFile| tab.git_lines.as_ref().unwrap().marks.lines.clone();
        assert_eq!(marks(tab), vec![None, Some(LineChange::Added)]);
        // 打った直後は前の印のまま、残りの時間を返す
        if let Body::Text(file) = &mut tab.body {
            file.text = "a\nb\nc\n".into();
            file.edited_at = Some(10.0);
        }
        let wait = update_git_lines(tab, Some(base.clone()), 10.1).unwrap();
        assert!((wait - (GIT_LINES_DELAY - 0.1)).abs() < 1e-9);
        assert_eq!(marks(tab).len(), 2);
        // 待ち終えたら作り直す
        assert_eq!(
            update_git_lines(tab, Some(base.clone()), 10.0 + GIT_LINES_DELAY),
            None
        );
        assert_eq!(marks(tab).len(), 3);
        // 基点が無くなったら消す
        update_git_lines(tab, None, 11.0);
        assert!(tab.git_lines.is_none());
    }

    /// 1 コマ描く（行を示して開いたときの切り替えは、描くときに決まる）。
    fn draw(editor: &mut Editor) {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut comments = Vec::new();
            editor.show(ui, &texts(), &mut comments, &mut GitMarks::default());
        });
        output.textures_delta.clear();
    }

    /// セグメントとタブを押せるように、名前を付けた文言で描く。
    fn harness(editor: Editor) -> egui_kittest::Harness<'static, Editor> {
        let mut labeled = texts();
        labeled.preview = "Preview".into();
        labeled.split = "Split".into();
        labeled.source = "Source".into();
        labeled.close = "Close".into();
        // 本文の欄には名前が無い（エディタの作りの話で、この点検の対象ではない）ので、名前の点検は外す。
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1200.0, 600.0))
            .with_context_setup(crate::theme::apply)
            .with_accessibility_check(false)
            .build_ui_state(
                move |ui, editor: &mut Editor| {
                    let mut comments = Vec::new();
                    editor.show(ui, &labeled, &mut comments, &mut GitMarks::default());
                },
                editor,
            );
        harness.run_steps(2);
        harness
    }

    #[test]
    fn プレビューの本文は_読む幅より狭い列でも列の右の端を超えない() {
        use egui_kittest::kittest::{By, Queryable};
        // 読む幅の上限（PREVIEW_TEXT_MAX）より狭い列
        const COLUMN: f32 = 400.0;
        const PARAGRAPH: &str =
            "請求書を作る小さな Web アプリです。税率ごとの小計と合計を出し、PDF に書き出します。";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("README.md");
        std::fs::write(
            &path,
            format!("# 見出し\n\n{PARAGRAPH}{PARAGRAPH}{PARAGRAPH}\n\n```sh\nnpm run build -- --mode production --out-dir dist/very/long/path\n```\n"),
        )
        .unwrap();
        let mut editor = Editor::default();
        editor.open(dir.path(), &path);
        let texts = texts();
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(COLUMN, 600.0))
            .with_context_setup(crate::theme::apply)
            .with_accessibility_check(false)
            // テストには OS の書体の補いが無いので、欠けた字は許す（字の形ではなく、置いた場所を見る）。
            .allow_missing_glyphs()
            .build_ui_state(
                move |ui, editor: &mut Editor| {
                    let mut comments = Vec::new();
                    editor.show(ui, &texts, &mut comments, &mut GitMarks::default());
                },
                editor,
            );
        harness.run_steps(2);
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Preview));
        // 長い文は列の幅で折り返す（字の並びの右の端が列の中）
        let paragraph = harness.get(By::new().label_contains(PARAGRAPH)).rect();
        assert!(
            paragraph.right() <= COLUMN,
            "文の右の端 {} が列の幅 {COLUMN} を超えています",
            paragraph.right()
        );
        // コードブロックの枠（地 `BG_INPUT` の四角）は、切り取る前の大きさでも列の中に収まる。コードの字は
        // 枠の中で横に送るので、字そのもの（と、その下の選べる所の四角）は枠より長くてよい
        let mut frames = 0;
        for clipped in &harness.output().shapes {
            if let egui::Shape::Rect(rect) = &clipped.shape
                && rect.fill == theme::BG_INPUT
            {
                frames += 1;
                assert!(
                    rect.rect.right() <= COLUMN,
                    "コードの枠の右の端 {} が列の幅 {COLUMN} を超えています",
                    rect.rect.right()
                );
            }
        }
        assert!(frames > 0, "コードの枠が描かれていません");
    }

    fn click_segment(harness: &mut egui_kittest::Harness<'static, Editor>, label: &str) {
        use egui_kittest::kittest::Queryable;
        harness
            .get_by_role_and_label(egui::accesskit::Role::RadioButton, label)
            .click();
        harness.run_steps(2);
    }

    fn click_tab(harness: &mut egui_kittest::Harness<'static, Editor>, name: &str) {
        use egui_kittest::kittest::Queryable;
        harness
            .get_by_role_and_label(egui::accesskit::Role::Tab, name)
            .click();
        harness.run_steps(2);
    }

    #[test]
    fn markdown_はプレビューで開き_行を見せるときは並べてソース側に出す() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("README.md"), "# 見出し\n").unwrap();
        std::fs::write(root.join("a.rs"), "").unwrap();
        let mut editor = Editor::default();
        editor.open(root, &root.join("a.rs"));
        assert_eq!(editor.active_preview(), None);
        editor.open(root, &root.join("README.md"));
        assert_eq!(editor.active_preview(), Some(PreviewMode::Preview));
        editor.open_at(root, &root.join("README.md"), 1);
        draw(&mut editor);
        assert_eq!(editor.active_preview(), Some(PreviewMode::Split));
        // ソース側が行を受け取った（使い終えた）。
        assert_eq!(editor.tabs[1].goto, None);
        // 利用者が選んだ見え方（プレビュー）は書き換えない。
        assert_eq!(editor.tabs[1].preview, Some(PreviewMode::Preview));
    }

    /// 検索・リンク・ウォークスルーで行を示して開いたあと、普通に開き直してもプレビューに戻らなかった。
    #[test]
    fn 行を示して開いたあと_普通に開き直すとプレビューに戻る() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# 見出し\n\n本文\n").unwrap();
        std::fs::write(root.join("a.rs"), "").unwrap();
        let mut editor = Editor::default();
        // 検索の結果・ファイルのリンク・ウォークスルーは、どれも open_at で開く。
        editor.open_at(root, &readme, 3);
        draw(&mut editor);
        // ほかのファイルへ移り、エクスプローラー・⌘P から普通に開き直す。
        editor.open(root, &root.join("a.rs"));
        draw(&mut editor);
        editor.open(root, &readme);
        draw(&mut editor);
        assert_eq!(editor.active_preview(), Some(PreviewMode::Preview));
    }

    /// ウォークスルーが Markdown の行を示している間、プレビューを選んでも毎コマ ソースに戻されていた。
    /// アプリと同じく、手順を open_at で開き、示している範囲（highlight）を置いたまま、セグメントでプレビューを選ぶ。
    #[test]
    fn ウォークスルー中に選んだプレビューを保ち_次の手順ではまた並べる() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# Title\n\nbody\n\nmore\n").unwrap();
        let mut editor = Editor::default();
        editor.open_at(root, &readme, 3);
        editor.highlight = Some((readme.clone(), 3, 3));
        let mut harness = harness(editor);
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Split));
        click_segment(&mut harness, "Preview");
        harness.run_steps(3);
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Preview));
        // 次の手順へ進むと、また並べてその行を見せる。
        harness.state_mut().open_at(root, &readme, 5);
        harness.state_mut().highlight = Some((readme.clone(), 5, 5));
        harness.run_steps(2);
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Split));
        // セグメントで選んだソースは覚え、次の手順でもそのまま。
        click_segment(&mut harness, "Source");
        harness.state_mut().open_at(root, &readme, 1);
        harness.run_steps(2);
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Source));
        assert_eq!(harness.state().tabs[0].preview, Some(PreviewMode::Source));
    }

    /// ほかのタブから選び直したら選んだ見え方に戻り、今のタブを押しただけなら変えない。
    #[test]
    fn タブを選び直すと選んだ見え方に戻り_今のタブを押しても変えない() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# Title\n\nbody\n").unwrap();
        std::fs::write(root.join("a.rs"), "").unwrap();
        let mut editor = Editor::default();
        editor.open(root, &root.join("a.rs"));
        editor.open_at(root, &readme, 3);
        let mut harness = harness(editor);
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Split));
        // 今のタブを押しても、並べたまま。
        click_tab(&mut harness, "README.md");
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Split));
        // ほかのタブへ移ってから選び直すと、プレビューに戻る。
        click_tab(&mut harness, "a.rs");
        assert_eq!(
            harness.state().active_path(),
            Some(root.join("a.rs").as_path())
        );
        click_tab(&mut harness, "README.md");
        assert_eq!(harness.state().active_path(), Some(readme.as_path()));
        assert_eq!(harness.state().active_preview(), Some(PreviewMode::Preview));
    }

    /// 利用者がソースを選んでいたら、行を示して開いてもソースのまま。開き直してもソースのまま。
    #[test]
    fn 利用者が選んだソースは_行を示して開いても変えない() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let readme = root.join("README.md");
        std::fs::write(&readme, "# 見出し\n").unwrap();
        let mut editor = Editor::default();
        editor.open(root, &readme);
        editor.tabs[0].preview = Some(PreviewMode::Source);
        editor.open_at(root, &readme, 1);
        draw(&mut editor);
        assert_eq!(editor.active_preview(), Some(PreviewMode::Source));
        editor.open(root, &readme);
        assert_eq!(editor.active_preview(), Some(PreviewMode::Source));
    }

    /// 長い行が折り返しても、示した行が見える位置まで動かす（行の番号 × 行の高さでは足りない）。
    #[test]
    fn 長い行が折り返しても_示した行まで動かす() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("long.md");
        let mut text = String::new();
        for _ in 0..20 {
            text.push_str(&"word ".repeat(200));
            text.push('\n');
        }
        text.push_str("TARGET\n");
        std::fs::write(&path, &text).unwrap();
        let mut editor = Editor::default();
        editor.open(root, &path);
        editor.tabs[0].preview = Some(PreviewMode::Source);
        editor.open_at(root, &path, 21);
        let mut harness = harness(editor);
        harness.run_steps(4);
        // カーソルを置いた示した行が、画面（高さ 600）の中に見えている。
        let cursor = harness
            .output()
            .platform_output
            .ime
            .as_ref()
            .expect("示した行にカーソルがありません")
            .cursor_rect;
        assert!(
            (0.0..600.0).contains(&cursor.top()),
            "示した行が画面の外です: {cursor:?}"
        );
    }

    #[test]
    fn 名前を変えたらタブを付け替え_ゴミ箱に入れたら閉じる() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "a").unwrap();
        std::fs::write(root.join("b.rs"), "b").unwrap();
        let mut editor = Editor::default();
        editor.open(root, &root.join("src/a.rs"));
        editor.open(root, &root.join("b.rs"));
        editor.renamed(root, &root.join("src"), &root.join("lib"));
        assert_eq!(editor.tab_names(), ["a.rs", "b.rs"]);
        assert_eq!(editor.tabs[0].path, root.join("lib/a.rs"));
        assert_eq!(editor.tabs[0].parts, ["lib", "a.rs"]);
        assert!(!editor.has_unsaved(&root.join("lib")));
        editor.removed(&root.join("lib"));
        assert_eq!(editor.tab_names(), ["b.rs"]);
        assert_eq!(editor.active_path(), Some(root.join("b.rs").as_path()));
    }

    #[test]
    fn 開く_選び直す_読み直す_閉じる() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let main = dir.path().join("src/main.rs");
        let readme = dir.path().join("README.md");
        std::fs::write(&main, "fn main() {\n\tprintln!(\"hi\");\n}\n").unwrap();
        std::fs::write(&readme, "# 題\n").unwrap();
        std::fs::write(dir.path().join("icon.bin"), [0xff, 0xfe, 0x00]).unwrap();

        let mut editor = Editor::default();
        editor.open(dir.path(), &main);
        editor.open(dir.path(), &readme);
        assert_eq!(editor.tab_names(), ["main.rs", "README.md"]);
        assert_eq!(editor.active_path(), Some(readme.as_path()));
        assert_eq!(editor.tabs[0].parts, ["src", "main.rs"]);
        let Body::Text(file) = &editor.tabs[0].body else {
            panic!("文字として読めていません");
        };
        assert_eq!(file.text.lines().nth(1), Some("\tprintln!(\"hi\");"));

        // もう開いているファイルは、タブを増やさずに選び直す。
        editor.open(dir.path(), &main);
        assert_eq!(editor.tab_names().len(), 2);
        assert_eq!(editor.active_line_count(), Some(3));

        editor.open(dir.path(), &dir.path().join("icon.bin"));
        assert!(matches!(editor.tabs[2].body, Body::Binary));
        assert_eq!(editor.active_line_count(), None);

        // 書き換えられたファイルは読み直し、消えたファイルのタブは閉じる。
        std::fs::write(&main, "fn main() {}\n").unwrap();
        std::fs::remove_file(&readme).unwrap();
        editor.open(dir.path(), &main);
        editor.reload();
        assert_eq!(editor.tab_names(), ["main.rs", "icon.bin"]);
        assert_eq!(editor.active_line_count(), Some(1));

        editor.close_all();
        assert!(editor.active_path().is_none());
    }

    #[test]
    fn 画像は画像のタブで開き_変わったときだけ読み直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logo.png");
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let mut editor = Editor::default();
        editor.open(dir.path(), &path);
        let Body::Image(image) = &mut editor.tabs[0].body else {
            panic!("画像として開いていません");
        };
        image.zoom = image_view::Zoom::Scale(2.0);
        assert_eq!(editor.active_line_count(), None);
        // ディスクで変わっていなければ、倍率も含めてそのまま。
        editor.reload();
        let Body::Image(image) = &editor.tabs[0].body else {
            panic!();
        };
        assert_eq!(image.zoom, image_view::Zoom::Scale(2.0));
        assert_eq!(image.generation, 0);
        // ディスクで変わったら読み直す（世代が進む）。倍率は残す。
        std::fs::write(&path, [&bytes[..], b"\0"].concat()).unwrap();
        editor.reload();
        let Body::Image(image) = &editor.tabs[0].body else {
            panic!();
        };
        assert_eq!(image.generation, 1);
        assert_eq!(image.zoom, image_view::Zoom::Scale(2.0));
        // 消えたら、文字のファイルと同じくタブを閉じる。
        std::fs::remove_file(&path).unwrap();
        editor.reload();
        assert!(editor.tab_names().is_empty());
    }

    #[test]
    fn pdf_はタブごとにビューアのページを持ち_閉じる_消える_作り直すと片付ける() {
        use crate::pdf_view::tests as fake;
        fake::reset();
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        let named = dir.path().join("named.pdf");
        std::fs::write(&a, b"%PDF-1.7 a").unwrap();
        std::fs::write(&b, b"%PDF-1.7 b").unwrap();
        // 名前だけ .pdf のファイルは、今までどおり文字として開く
        std::fs::write(&named, "hello").unwrap();
        let mut editor = Editor::default().with_pdf_backend(fake::FAKE);
        editor.open(dir.path(), &named);
        assert!(matches!(editor.tabs[0].body, Body::Text(_)));
        editor.open(dir.path(), &a);
        editor.open(dir.path(), &b);
        assert!(matches!(editor.tabs[1].body, Body::Pdf(_)));
        assert_eq!(editor.active_line_count(), None);
        // ページは、タブを出して、裏で読み終えてから開く（出していないタブは読みも開きもしない）
        assert!(fake::opened().is_empty());
        show_pdf(&mut editor);
        assert_eq!(fake::opened().len(), 1);
        editor.active = 1;
        show_pdf(&mut editor);
        draw(&mut editor);
        let opened = fake::opened();
        assert_eq!(opened.len(), 2);
        // b.pdf を閉じると、そのページだけを閉じる
        editor.active = 2;
        editor.close_active();
        assert_eq!(fake::closed(), vec![opened[0]]);
        // a.pdf をディスクで作り直すと、古いページを閉じて新しい番号で開き直す
        std::fs::write(&a, b"%PDF-1.7 a, again").unwrap();
        editor.reload();
        assert_eq!(fake::closed(), vec![opened[0], opened[1]]);
        editor.active = 1;
        show_pdf(&mut editor);
        let reopened = *fake::opened().last().unwrap();
        assert!(!opened.contains(&reopened));
        // 消えたら、タブもページも閉じる
        std::fs::remove_file(&a).unwrap();
        editor.reload();
        assert_eq!(fake::closed(), vec![opened[0], opened[1], reopened]);
        assert_eq!(editor.tab_names(), vec!["named.pdf"]);
    }

    /// 選んでいる PDF のタブを出し、裏で読み終えるのを待ってから、もう一度出す（ページを開く）。
    fn show_pdf(editor: &mut Editor) {
        draw(editor);
        let tab = &mut editor.tabs[editor.active];
        if let Body::Pdf(pdf) = &mut tab.body {
            pdf.wait_read(&egui::Context::default(), &tab.path);
        }
        draw(editor);
    }

    fn edit(editor: &mut Editor, index: usize, text: &str) {
        let Body::Text(file) = &mut editor.tabs[index].body else {
            panic!("文字として読めていません");
        };
        file.text = text.to_owned();
    }

    fn conflict(editor: &Editor, index: usize) -> bool {
        matches!(&editor.tabs[index].body, Body::Text(file) if file.conflict)
    }

    #[test]
    fn 書き換えて保存し_ディスクとぶつかったら上書きしない() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "one\n").unwrap();
        let mut editor = Editor::default();
        editor.open(dir.path(), &path);
        edit(&mut editor, 0, "two\n");
        assert_eq!(editor.unsaved_count(), 1);
        assert!(editor.save(0, false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        assert_eq!(editor.unsaved_count(), 0);

        // 変えている間に、エージェントがディスクを書き換えた。
        edit(&mut editor, 0, "mine\n");
        std::fs::write(&path, "agent\n").unwrap();
        editor.reload();
        assert!(conflict(&editor, 0));
        assert!(!editor.save(0, false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "agent\n");
        // 選べば上書きできる。
        assert!(editor.save(0, true));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\n");

        // 変えていなければ、ディスクの変更をそのまま読み直す。
        std::fs::write(&path, "agent again\n").unwrap();
        editor.reload();
        assert!(!conflict(&editor, 0));
        let Body::Text(file) = &editor.tabs[0].body else {
            panic!();
        };
        assert_eq!(file.text, "agent again\n");

        // ワークスペースを替えても、保存していないタブは残す。
        edit(&mut editor, 0, "unsaved\n");
        editor.close_all();
        assert_eq!(editor.tab_names(), ["a.txt"]);
    }
}
