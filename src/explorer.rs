//! エクスプローラー。ワークスペースのフォルダを、開いたところだけ読んでツリーで出します。
//!
//! 見た目は ListRow のツリー（1 行 28px・字下げは深さごとに 12px・開閉の矢印・アイコン 18）です。
//! 右クリックのメニューで、ファイルとフォルダを作る・名前を変える・ゴミ箱に入れる・パスをコピーする・Finder で見る、ができます。
//! 行に乗せると、右に「Finder で見る」のボタンが出ます。
//! ツリーの下には、エージェントが作業フォルダの外を読み書きしようとしたリポジトリとファイル（`outside_reads`）を
//! 2 段に分けて並べ、そのあとに Claude Code が読み込む設定ファイル（`claude_settings`）を「Claude の設定ファイル」として
//! 並べます。

use crate::{
    claude_settings::SettingsFile,
    context_view::Knowledge,
    git::ChangeKind,
    git_marks::{FileMark, GitMarks, change_color},
    icons::{ButtonStyle, Icon, icon_button},
    list::{DOT_SMALL, Lead, ListRow, Mark, ROW_TREE, RowKind},
    outside_reads::{Access, Entry as OutsideEntry, Unit},
    overlay::Tip,
    prose::ProseUi,
    theme, tokens,
};
use eframe::egui::{self, Ui, Vec2};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// 1 行の高さ（ListRow のツリー）。
const ROW_HEIGHT: f32 = ROW_TREE;
/// 1 つのフォルダで出す数の上限（とても多いフォルダで画面が固まらないように）。
const MAX_ENTRIES: usize = 2_000;

/// フォルダの中の 1 つ（エクスプローラーのツリーの行と、遠隔操作のファイルの木で使う）。
#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) is_dir: bool,
}

struct Row {
    depth: usize,
    entry: Entry,
    open: bool,
}

#[derive(Default)]
pub(crate) struct Explorer {
    root: Option<PathBuf>,
    /// 開いているフォルダ。
    expanded: HashSet<PathBuf>,
    /// ほかの作業フォルダを見ている間、開いていたフォルダを覚えておく（作業フォルダごと）。
    kept: HashMap<PathBuf, HashSet<PathBuf>>,
    /// 読んだフォルダの中身。
    listing: HashMap<PathBuf, Vec<Entry>>,
    /// 名前を書いているところ（作る・名前を変える）。
    editing: Option<Edit>,
}

/// 名前を書いているところ。
struct Edit {
    kind: EditKind,
    text: String,
    /// 欄に字を入れる位置を移す（開いた直後）。
    focus: bool,
    error: Option<String>,
}

#[derive(Clone)]
enum EditKind {
    NewFile(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
}

/// エクスプローラーでの操作。画面の外（エディタ・確認）に関わるものを返します。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    /// ファイルを開く。
    Open(PathBuf),
    /// ファイルを作った（開く）。
    Created(PathBuf),
    /// 名前を変えた（元・先）。
    Renamed(PathBuf, PathBuf),
    /// ゴミ箱に入れてよいか聞く。
    Trash(PathBuf),
    /// 「フォルダの外」の一覧の行での操作。
    Outside(OutsideAction),
}

/// 「フォルダの外」の一覧（`outside_reads`）の行での操作（tanacode の Explorer.tsx の読んだフォルダ・ファイルと同じ）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OutsideAction {
    /// ファイルを開く（絶対パス）。
    Open(PathBuf),
    /// 一覧から消す（また読み書きしようとすると、もう一度出る）。
    Dismiss(PathBuf),
    /// リポジトリのフォルダを、追加フォルダにする。
    AddFolder(PathBuf),
}

/// 「フォルダの外」の段の文言。
pub(crate) struct OutsideTexts {
    /// 見出しと、乗せたときの説明（フォルダの段・ファイルの段）。
    pub folders: String,
    pub folders_tip: String,
    pub files: String,
    pub files_tip: String,
    /// 行の右の印（断った）に乗せたときの言葉と、読み上げに足す言葉。
    pub refused: String,
    /// 書こうとした・読もうとした（読み書きできなかったことがある行の、乗せたときの説明の頭）。
    pub tried_write: String,
    pub tried_read: String,
    /// 書いた・読んだ（通した物だけの行の、乗せたときの説明の頭）。
    pub did_write: String,
    pub did_read: String,
    /// 行の操作。
    pub add_folder: String,
    pub add_folder_tip: String,
    pub dismiss: String,
    pub dismiss_tip: String,
}

/// エクスプローラーの文言。
pub(crate) struct Texts {
    pub new_file: String,
    pub new_folder: String,
    pub rename: String,
    pub trash: String,
    pub copy_path: String,
    pub copy_relative_path: String,
    pub reveal: String,
    pub name_placeholder: String,
    pub cancel: String,
    /// ツリーの点に乗せたときの言葉（「@coder が読んだ」「@coder が書いた」）。
    pub read_mark: String,
    pub edited_mark: String,
    /// git の印に乗せたときの言葉（ブランチで足した・変えたファイル、中に変更のあるフォルダ）。
    pub branch_added: String,
    pub branch_modified: String,
    pub changes_inside: String,
    /// ファイル名の色の意味（`FileMark::ALL` の順。乗せたときに出す）。
    pub git_states: [String; FileMark::ALL.len()],
    /// 作れなかった・名前を変えられなかった理由（`{name}` に名前を入れる）。
    pub no_name: String,
    pub bad_name: String,
    pub exists: String,
    /// 末尾の「Claude の設定ファイル」の見出しと、乗せたときの説明。
    pub claude_settings: String,
    pub claude_settings_tip: String,
    /// 設定ファイルの段の名前（`claude_settings::Scope::ALL` の順）。
    pub settings_scopes: [String; crate::claude_settings::Scope::ALL.len()],
    pub outside: OutsideTexts,
}

/// ツリーの下に足す行（「フォルダの外」の 2 段と、Claude の設定ファイルの段）。
enum Tail<'a> {
    Header(&'a str, &'a str),
    /// 外のリポジトリのフォルダ（開いているか）。
    OutsideFolder(&'a OutsideEntry, bool),
    /// 開いた外のフォルダの中身。
    OutsideChild(Row),
    OutsideFile(&'a OutsideEntry),
    Settings(&'a SettingsFile),
}

/// ファイルやフォルダを作れなかった・名前を変えられなかった理由（Mac の画面は文で出し、遠隔操作は種類で見分ける）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EntryError {
    /// 名前が空。
    NoName,
    /// 区切りを含む・`.`／`..` など、名前に使えない。
    BadName(String),
    /// 同じ名前のものがもうある。
    Exists(String),
    /// 作る・変えるのに失敗した（OS の理由）。
    Io(String),
}

impl EntryError {
    /// Mac の画面に出す文（ロケールの文に名前を入れる）。
    pub(crate) fn message(&self, texts: &Texts) -> String {
        match self {
            Self::NoName => texts.no_name.clone(),
            Self::BadName(name) => texts.bad_name.replace("{name}", name),
            Self::Exists(name) => texts.exists.replace("{name}", name),
            Self::Io(error) => error.clone(),
        }
    }
}

/// 2 つのパスが同じ実体か（リンクは解かず、装置と inode で見る。tanacode の `renameEntry` と同じ）。
fn same_entry(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// 新しい名前を確かめます。空・区切りを含む・`.`/`..` は受け付けません。
fn check_name(name: &str) -> Result<&str, EntryError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(EntryError::NoName);
    }
    if name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(EntryError::BadName(name.to_owned()));
    }
    Ok(name)
}

/// `dir` にファイルかフォルダを作ります。同じ名前があれば作りません。
pub(crate) fn create(dir: &Path, name: &str, folder: bool) -> Result<PathBuf, EntryError> {
    let name = check_name(name)?;
    let path = dir.join(name);
    if path.symlink_metadata().is_ok() {
        return Err(EntryError::Exists(name.to_owned()));
    }
    let result = if folder {
        std::fs::create_dir(&path)
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map(|_| ())
    };
    result
        .map(|()| path)
        .map_err(|error| EntryError::Io(error.to_string()))
}

/// 名前を変えます（同じフォルダの中で）。同じ名前があれば変えません。
pub(crate) fn rename(path: &Path, name: &str) -> Result<PathBuf, EntryError> {
    let name = check_name(name)?;
    let to = path.with_file_name(name);
    if to == path {
        return Ok(to);
    }
    // 大文字と小文字だけを変えるときは、大文字と小文字を区別しないボリュームでは、変えたあとの名前が同じ実体を指す。
    // そのときだけ変え、別の実体が同じ名前であれば上書きしない（字で比べると、区別するボリュームで別のファイルを上書きする）。
    if to.symlink_metadata().is_ok() && !same_entry(path, &to) {
        return Err(EntryError::Exists(name.to_owned()));
    }
    std::fs::rename(path, &to)
        .map(|()| to)
        .map_err(|error| EntryError::Io(error.to_string()))
}

/// Finder でどう見せるか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RevealHow {
    /// そのフォルダを開く（パネルの見出し・作業フォルダの欄）。
    Open,
    /// 親のフォルダを開き、その項目を選んだ状態にする（ツリーの行）。
    Select,
}

/// Finder（macOS）かファイルマネージャーで見せるときに動かすコマンドと引数。
fn reveal_command(path: &Path, how: RevealHow) -> (&'static str, Vec<std::ffi::OsString>) {
    if cfg!(target_os = "macos") {
        let mut args = Vec::new();
        if how == RevealHow::Select {
            args.push("-R".into());
        }
        args.push(path.as_os_str().to_owned());
        ("open", args)
    } else {
        let target = match how {
            RevealHow::Open => path,
            RevealHow::Select => path.parent().unwrap_or(path),
        };
        ("xdg-open", vec![target.as_os_str().to_owned()])
    }
}

#[cfg(test)]
thread_local! {
    /// テストでは本物の Finder を開かず、頼んだ物をここに残します。
    static REVEALED: std::cell::RefCell<Vec<(PathBuf, RevealHow)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// テストで、これまでに頼んだ「Finder で見せる」を取り出します。
#[cfg(test)]
pub(crate) fn take_revealed() -> Vec<(PathBuf, RevealHow)> {
    REVEALED.with(|revealed| std::mem::take(&mut *revealed.borrow_mut()))
}

/// Finder（macOS）かファイルマネージャーで、その場所を見せます。
pub(crate) fn reveal(path: &Path, how: RevealHow) {
    #[cfg(test)]
    {
        REVEALED.with(|revealed| revealed.borrow_mut().push((path.to_path_buf(), how)));
    }
    #[cfg(not(test))]
    {
        let (program, args) = reveal_command(path, how);
        let _ = std::process::Command::new(program).args(args).spawn();
    }
}

#[cfg(test)]
thread_local! {
    /// テストではアプリを起動せず、頼んだ物をここに残します。
    static OPENED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// テストで、これまでに頼んだ「既定のアプリで開く」を取り出します。
#[cfg(test)]
pub(crate) fn take_opened() -> Vec<PathBuf> {
    OPENED.with(|opened| std::mem::take(&mut *opened.borrow_mut()))
}

/// 既定のアプリで開きます。開いてよい物かは、先に `post_file::opens_in_default_app` で確かめます。
pub(crate) fn open_in_default_app(path: &Path) {
    #[cfg(test)]
    OPENED.with(|opened| opened.borrow_mut().push(path.to_path_buf()));
    #[cfg(not(test))]
    {
        // Finder でフォルダを開くときと同じコマンド。ファイルを渡すと、既定のアプリで開く。
        let (program, args) = reveal_command(path, RevealHow::Open);
        let _ = std::process::Command::new(program).args(args).spawn();
    }
}

/// フォルダがあるかを覚えておく長さ（秒）。毎フレームディスクを見に行かないように。
const EXISTS_TTL: f64 = 1.0;

/// フォルダがあるか。`EXISTS_TTL` の間は、前に見た答えを使います。
fn folder_exists(ui: &Ui, folder: &Path) -> bool {
    let id = egui::Id::unique(("reveal_folder_exists", folder));
    let now = ui.input(|input| input.time);
    let cached = ui
        .data(|data| data.get_temp::<(f64, bool)>(id))
        .filter(|(seen, _)| now - seen < EXISTS_TTL);
    if let Some((_, exists)) = cached {
        return exists;
    }
    let exists = folder.is_dir();
    ui.data_mut(|data| data.insert_temp(id, (now, exists)));
    exists
}

/// 「Finder で開く」のボタンの文言。`gone` は消えたときの名前（理由入り）。
pub(crate) struct RevealTexts {
    pub label: String,
    pub gone: String,
}

/// 「Finder で開く」のアイコンボタン（Reveal）。押すとそのフォルダを Finder で開きます。
/// フォルダをまだ決めていなければ出しません（`None` を返す）。決めたフォルダが消えたときは押せなくし、
/// 理由をツールチップと読み上げの名前（`texts.gone`）で出します。
pub(crate) fn reveal_button(
    ui: &mut Ui,
    style: ButtonStyle,
    folder: Option<&Path>,
    texts: &RevealTexts,
) -> Option<egui::Response> {
    let folder = folder?;
    let exists = folder_exists(ui, folder);
    let tip = if exists { &texts.label } else { &texts.gone };
    let response = icon_button(ui, Icon::Reveal, style, tip, exists);
    if response.clicked() && exists {
        reveal(folder, RevealHow::Open);
    }
    Some(response)
}

/// フォルダを先に、名前の順（大文字と小文字は区別しない）で並べます。`.git` の中は出しません。
pub(crate) fn read_entries(dir: &Path) -> Vec<Entry> {
    let Ok(reader) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = reader
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == ".DS_Store" {
                return None;
            }
            let path = entry.path();
            // リンクの先がフォルダなら、フォルダとして開けるようにする。
            let is_dir = path.is_dir();
            Some(Entry { path, name, is_dir })
        })
        .take(MAX_ENTRIES)
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            // 名前の順は、ソース管理のツリーと同じ並べ方（tanacode の localeCompare に寄せる）。
            .then_with(|| crate::scm_tree::compare_names(&a.name, &b.name))
    });
    entries
}

impl Explorer {
    /// 見るフォルダを切り替えます。切り替わったら `true`（同じフォルダなら何もしません）。
    pub(crate) fn set_root(&mut self, root: Option<&Path>) -> bool {
        if self.root.as_deref() == root {
            return false;
        }
        let expanded = std::mem::take(&mut self.expanded);
        if let Some(before) = self.root.take() {
            self.kept.insert(before, expanded);
        }
        self.root = root.map(Path::to_path_buf);
        self.expanded = root
            .and_then(|root| self.kept.remove(root))
            .unwrap_or_default();
        self.listing.clear();
        true
    }

    /// フォルダを開いた状態にします（画面の写真で、中のファイルを見せるため）。
    #[cfg(test)]
    pub(crate) fn expand_for_test(&mut self, dir: &Path) {
        self.expanded.insert(dir.to_path_buf());
    }

    /// 読んだ中身を捨てて、次に描くときに読み直します（開いているフォルダはそのまま）。
    pub(crate) fn refresh(&mut self) {
        self.listing.clear();
    }

    fn entries(&mut self, dir: &Path) -> &[Entry] {
        self.listing
            .entry(dir.to_path_buf())
            .or_insert_with(|| read_entries(dir))
    }

    fn collect(&mut self, dir: &Path, depth: usize, rows: &mut Vec<Row>) {
        for entry in self.entries(dir).to_vec() {
            let open = entry.is_dir && self.expanded.contains(&entry.path);
            let path = entry.path.clone();
            rows.push(Row { depth, entry, open });
            if open {
                self.collect(&path, depth + 1, rows);
            }
        }
    }

    /// ツリーの下に足す行。外のリポジトリの段・外のファイルの段・設定ファイルの段の順で、無い段は見出しも出しません。
    fn tail<'a>(
        &mut self,
        outside: &'a [OutsideEntry],
        settings: &'a [SettingsFile],
        texts: &'a Texts,
    ) -> Vec<Tail<'a>> {
        let mut tail = Vec::new();
        let folders: Vec<&OutsideEntry> = outside
            .iter()
            .filter(|entry| entry.unit == Unit::Folder)
            .collect();
        if !folders.is_empty() {
            tail.push(Tail::Header(
                &texts.outside.folders,
                &texts.outside.folders_tip,
            ));
            for entry in folders {
                let open = self.expanded.contains(&entry.path);
                tail.push(Tail::OutsideFolder(entry, open));
                if open {
                    let mut rows = Vec::new();
                    self.collect(&entry.path, 1, &mut rows);
                    tail.extend(rows.into_iter().map(Tail::OutsideChild));
                }
            }
        }
        let files: Vec<&OutsideEntry> = outside
            .iter()
            .filter(|entry| entry.unit == Unit::File)
            .collect();
        if !files.is_empty() {
            tail.push(Tail::Header(&texts.outside.files, &texts.outside.files_tip));
            tail.extend(files.into_iter().map(Tail::OutsideFile));
        }
        if !settings.is_empty() {
            tail.push(Tail::Header(
                &texts.claude_settings,
                &texts.claude_settings_tip,
            ));
            tail.extend(settings.iter().map(Tail::Settings));
        }
        tail
    }

    /// いま見えている行（開いているフォルダの中身まで）。
    fn rows(&mut self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(root) = self.root.clone() {
            self.collect(&root, 1, &mut rows);
        }
        rows
    }

    /// 作った・名前を変えた・消したあとに、そのフォルダを読み直します。
    fn changed(&mut self, dir: &Path) {
        self.listing.remove(dir);
    }

    /// 右クリックのメニュー。
    fn menu(
        &mut self,
        ui: &mut Ui,
        root: &Path,
        path: &Path,
        is_dir: bool,
        texts: &Texts,
    ) -> Option<Action> {
        use crate::overlay::{MenuRow, menu_separator};
        let mut action = None;
        if is_dir {
            if MenuRow::new(Icon::File, &texts.new_file).show(ui).clicked() {
                self.start(EditKind::NewFile(path.to_path_buf()), String::new());
            }
            if MenuRow::new(Icon::Folder, &texts.new_folder)
                .show(ui)
                .clicked()
            {
                self.start(EditKind::NewFolder(path.to_path_buf()), String::new());
            }
        }
        if path != root && MenuRow::new(Icon::Rename, &texts.rename).show(ui).clicked() {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.start(EditKind::Rename(path.to_path_buf()), name);
        }
        if is_dir || path != root {
            menu_separator(ui);
        }
        if MenuRow::new(Icon::Copy, &texts.copy_path)
            .show(ui)
            .clicked()
        {
            ui.ctx().copy_text(path.to_string_lossy().into_owned());
        }
        if path != root
            && MenuRow::new(Icon::Copy, &texts.copy_relative_path)
                .show(ui)
                .clicked()
        {
            let relative = path.strip_prefix(root).unwrap_or(path);
            ui.ctx().copy_text(relative.to_string_lossy().into_owned());
        }
        if MenuRow::new(Icon::Reveal, &texts.reveal).show(ui).clicked() {
            reveal(path, RevealHow::Select);
        }
        // 危ない行（確認のダイアログを出す）はいちばん下。
        if path != root {
            menu_separator(ui);
            if MenuRow::new(Icon::Trash, &texts.trash)
                .danger()
                .show(ui)
                .clicked()
            {
                action = Some(Action::Trash(path.to_path_buf()));
            }
        }
        action
    }

    fn start(&mut self, kind: EditKind, text: String) {
        if let EditKind::NewFile(dir) | EditKind::NewFolder(dir) = &kind {
            self.expanded.insert(dir.clone());
        }
        self.editing = Some(Edit {
            kind,
            text,
            focus: true,
            error: None,
        });
    }

    /// 名前を書く欄。Enter で決め、Esc でやめます。
    fn edit_bar(&mut self, ui: &mut Ui, root: &Path, texts: &Texts) -> Option<Action> {
        let edit = self.editing.as_mut()?;
        let (title, dir) = match &edit.kind {
            EditKind::NewFile(dir) => (&texts.new_file, dir.clone()),
            EditKind::NewFolder(dir) => (&texts.new_folder, dir.clone()),
            EditKind::Rename(path) => (&texts.rename, path.parent().unwrap_or(root).to_path_buf()),
        };
        let place = dir
            .strip_prefix(root)
            .unwrap_or(&dir)
            .to_string_lossy()
            .into_owned();
        let mut submit = false;
        let mut cancel = false;
        egui::Frame::new()
            .inner_margin(tokens::pad(tokens::SP_12, tokens::SP_8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(tokens::SP_8, tokens::SP_4);
                ui.prose(
                    egui::RichText::new(if place.is_empty() {
                        title.clone()
                    } else {
                        format!("{title} · {place}/")
                    })
                    .size(tokens::TextRole::Label.size())
                    .color(theme::TEXT_SECONDARY),
                );
                ui.horizontal(|ui| {
                    let width = ui.available_width() - tokens::CTL_SM - tokens::SP_8;
                    let response = crate::widgets::TextField::new(
                        &mut edit.text,
                        crate::widgets::FieldKind::Rename,
                    )
                    .hint(texts.name_placeholder.clone())
                    .width(width)
                    .show(ui);
                    if std::mem::take(&mut edit.focus) {
                        response.request_focus();
                    }
                    if response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        submit = true;
                    }
                    if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    cancel |= icon_button(ui, Icon::Close, ButtonStyle::Small, &texts.cancel, true)
                        .clicked();
                });
                if let Some(error) = &edit.error {
                    ui.prose(
                        egui::RichText::new(error)
                            .size(tokens::TextRole::Label.size())
                            .color(theme::DANGER),
                    );
                }
            });
        if cancel {
            self.editing = None;
            return None;
        }
        if !submit {
            return None;
        }
        let kind = edit.kind.clone();
        let text = edit.text.clone();
        let result = match &kind {
            EditKind::NewFile(dir) => create(dir, &text, false).map(Action::Created),
            EditKind::NewFolder(dir) => create(dir, &text, true).map(|_| {
                self.changed(dir);
                Action::Open(PathBuf::new())
            }),
            EditKind::Rename(path) => {
                rename(path, &text).map(|to| Action::Renamed(path.clone(), to))
            }
        };
        match result {
            Ok(action) => {
                self.editing = None;
                self.changed(&dir);
                if let Action::Renamed(from, to) = &action
                    && self.expanded.remove(from)
                {
                    self.expanded.insert(to.clone());
                }
                // フォルダを作っただけなら、外には知らせない。
                (action != Action::Open(PathBuf::new())).then_some(action)
            }
            Err(error) => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.error = Some(error.message(texts));
                    edit.focus = true;
                }
                None
            }
        }
    }

    /// ゴミ箱に入れたあとに、ツリーから外します。
    pub(crate) fn trashed(&mut self, path: &Path) {
        self.expanded.retain(|dir| !dir.starts_with(path));
        if let Some(parent) = path.parent() {
            self.changed(parent);
        }
    }

    /// ツリーを描きます。ファイルを押すか、右クリックのメニューで何かしたら、その操作を返します。
    /// ツリーの下には、作業フォルダの外を読み書きしようとしたリポジトリとファイル（`outside`。見つけた順）と、
    /// Claude Code が読み込む設定ファイル（`settings`。強い順）を、見出しを分けて並べます（無い段は見出しも出さない）。
    #[allow(clippy::too_many_arguments)] // 描く材料（開いているファイル・印・git・外の一覧・設定・文言）を並べて受けるため。
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        active: Option<&Path>,
        marks: &HashMap<PathBuf, Knowledge>,
        git: &GitMarks,
        outside: &[OutsideEntry],
        settings: &[SettingsFile],
        texts: &Texts,
    ) -> Option<Action> {
        let root = self.root.clone()?;
        let mut action = self.edit_bar(ui, &root, texts);
        let root_name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());
        let rows = self.rows();
        let tail = self.tail(outside, settings, texts);
        let mut toggled = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        // ツリーの行（ワークスペースそのものと中身）のあとに、下の段の行を足す。
        let tree_count = rows.len() + 1;
        egui::ScrollArea::vertical()
            .id_salt("explorer_tree")
            .auto_shrink(false)
            .show_rows(ui, ROW_HEIGHT, tree_count + tail.len(), |ui, range| {
                for index in range {
                    if index >= tree_count {
                        let chosen = match &tail[index - tree_count] {
                            Tail::Header(title, tip) => {
                                crate::list::tree_section_header(ui, title, tip);
                                None
                            }
                            Tail::Settings(file) => settings_row(ui, file, active, texts),
                            Tail::OutsideFolder(entry, open) => {
                                let (chosen, clicked) = outside_row(
                                    ui,
                                    entry,
                                    Some(*open),
                                    false,
                                    &texts.outside,
                                    texts,
                                );
                                if clicked {
                                    toggled = Some(entry.path.clone());
                                }
                                chosen
                            }
                            Tail::OutsideFile(entry) => {
                                let selected = active == Some(entry.path.as_path());
                                let (chosen, clicked) =
                                    outside_row(ui, entry, None, selected, &texts.outside, texts);
                                if clicked {
                                    Some(Action::Outside(OutsideAction::Open(entry.path.clone())))
                                } else {
                                    chosen
                                }
                            }
                            Tail::OutsideChild(row) => {
                                let response = tree_row(
                                    ui,
                                    row.depth,
                                    &row.entry.name,
                                    row.entry.is_dir.then_some(row.open),
                                    RowMarks {
                                        active: active == Some(row.entry.path.as_path()),
                                        ..RowMarks::default()
                                    },
                                    &row.entry.path,
                                    texts,
                                );
                                // 外のフォルダは作る・名前を変える・ゴミ箱に入れるを出さない（tanacode と同じ）。
                                outside_child_menu(&response, &row.entry.path, texts);
                                if response.clicked() {
                                    if row.entry.is_dir {
                                        toggled = Some(row.entry.path.clone());
                                        None
                                    } else {
                                        Some(Action::Outside(OutsideAction::Open(
                                            row.entry.path.clone(),
                                        )))
                                    }
                                } else {
                                    None
                                }
                            }
                        };
                        if chosen.is_some() {
                            action = chosen;
                        }
                        continue;
                    }
                    if index == 0 {
                        // いちばん上は、ワークスペースそのもの（開いたまま）。
                        let response = tree_row(
                            ui,
                            0,
                            &root_name,
                            Some(true),
                            RowMarks::default(),
                            &root,
                            texts,
                        );
                        crate::overlay::context_menu(&response, |ui| {
                            if let Some(chosen) = self.menu(ui, &root, &root, true, texts) {
                                action = Some(chosen);
                            }
                        });
                        continue;
                    }
                    let row = &rows[index - 1];
                    let is_active = active == Some(row.entry.path.as_path());
                    let disclosure = row.entry.is_dir.then_some(row.open);
                    let response = tree_row(
                        ui,
                        row.depth,
                        &row.entry.name,
                        disclosure,
                        RowMarks {
                            active: is_active,
                            knowledge: marks.get(&row.entry.path).copied(),
                            git: GitRow::of(git, &row.entry),
                        },
                        &row.entry.path,
                        texts,
                    );
                    if response.clicked() {
                        if row.entry.is_dir {
                            toggled = Some(row.entry.path.clone());
                        } else {
                            action = Some(Action::Open(row.entry.path.clone()));
                        }
                    }
                    crate::overlay::context_menu(&response, |ui| {
                        let path = &row.entry.path;
                        if let Some(chosen) = self.menu(ui, &root, path, row.entry.is_dir, texts) {
                            action = Some(chosen);
                        }
                    });
                }
            });
        if let Some(path) = toggled
            && !self.expanded.remove(&path)
        {
            self.expanded.insert(path);
        }
        action
    }
}

/// ツリーの 1 行の git の印（tanacode の Explorer.tsx の `gitMark`・`gitDirs`・`tree-mark` と同じ）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GitRow {
    /// ファイル名の色にする、作業ツリーの状態（フォルダは名前の色を変えない）。
    file: Option<FileMark>,
    /// ブランチの基点から足した・変えたファイル（右に A・M）。
    branch: Option<ChangeKind>,
    /// 中に作業ツリーの変更があるフォルダ（右に点）。
    changes_inside: bool,
}

impl GitRow {
    fn of(git: &GitMarks, entry: &Entry) -> Self {
        if entry.is_dir {
            Self {
                changes_inside: git.has_changes_inside(&entry.path),
                ..Self::default()
            }
        } else {
            Self {
                file: git.file(&entry.path),
                branch: git.branch_change(&entry.path),
                changes_inside: false,
            }
        }
    }
}

/// ツリーの 1 行に出す印。
#[derive(Clone, Copy, Debug, Default)]
struct RowMarks {
    active: bool,
    /// エージェントがそのファイルを読んだか書いたか。
    knowledge: Option<Knowledge>,
    git: GitRow,
}

/// 行の右の印と、乗せたときの言葉。1 つしか置けないので、エージェントが読んだ・書いた点 ＞
/// ブランチで足した・変えた字 ＞ 中に変更のあるフォルダの点、の順に選びます。
fn right_mark<'a>(marks: &RowMarks, texts: &'a Texts) -> Option<(Mark, &'a str)> {
    if let Some(knowledge) = marks.knowledge {
        let (color, tip) = match knowledge {
            Knowledge::Read => (theme::BLUE, &texts.read_mark),
            Knowledge::Edited => (theme::AGENT, &texts.edited_mark),
        };
        return Some((Mark::Dot(color, DOT_SMALL), tip));
    }
    if let Some(kind) = marks.git.branch {
        let tip = match kind {
            ChangeKind::Added => &texts.branch_added,
            _ => &texts.branch_modified,
        };
        let mark = Mark::Text(kind.code().to_string(), change_color(kind));
        return Some((mark, tip));
    }
    marks.git.changes_inside.then(|| {
        (
            Mark::Dot(FileMark::Modified.color(), DOT_SMALL),
            texts.changes_inside.as_str(),
        )
    })
}

/// Claude の設定ファイルの 1 行。名前の右に段（管理者・プロジェクトなど）を出し、乗せると絶対パスが出ます。
/// 押すとエディタで開き、右クリックはパスのコピーと Finder で見るだけ（名前を変える・ゴミ箱に入れるは出さない）。
fn settings_row(
    ui: &mut Ui,
    file: &SettingsFile,
    active: Option<&Path>,
    texts: &Texts,
) -> Option<Action> {
    use crate::overlay::{MenuRow, menu_separator};
    let name = file
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let actions = [(Icon::Reveal, texts.reveal.as_str())];
    let scope = &texts.settings_scopes[file.scope.index()];
    // 読み上げでも、どの段のファイルか分かるようにする（同じ名前の settings.json が段ごとに並ぶ）。
    let speak = format!("{name} · {scope}");
    let row = ListRow::new(
        RowKind::Tree {
            depth: 0,
            open: None,
        },
        &name,
    )
    .lead(Lead::Icon(Icon::File))
    .detail(scope)
    .speak(&speak)
    .selected(active == Some(file.path.as_path()))
    .key(ui.scope_id().with(("claude_settings", &file.path)))
    .id(ui
        .scope_id()
        .with(("claude_settings_row", scope, &file.path)))
    .actions(&actions)
    .no_gap()
    .show(ui);
    if row.action == Some(0) {
        reveal(&file.path, RevealHow::Select);
    }
    let response = row.response.tip(file.path.to_string_lossy());
    crate::overlay::context_menu(&response, |ui| {
        if MenuRow::new(Icon::Copy, &texts.copy_path)
            .show(ui)
            .clicked()
        {
            ui.ctx().copy_text(file.path.to_string_lossy().into_owned());
        }
        menu_separator(ui);
        if MenuRow::new(Icon::Reveal, &texts.reveal).show(ui).clicked() {
            reveal(&file.path, RevealHow::Select);
        }
    });
    response.clicked().then(|| Action::Open(file.path.clone()))
}

/// 「フォルダの外」の一覧の 1 行（外のリポジトリのフォルダか、外のファイル）。名前の右に親のフォルダを出し、読み書き
/// できなかった（判定や人が断った・失敗した）ことがあれば右に鍵の印（`Icon::Lock`）を出します（色だけで分けない）。
/// 乗せると絶対パスと、何をした（しようとして、できなかった）かが出ます。
/// 行に乗せたときのボタンは、フォルダなら「ワークスペースに追加」と「一覧から消す」、ファイルなら「Finder で見る」と
/// 「一覧から消す」。右クリックはパスのコピー・Finder で見る・一覧から消す（フォルダは追加も）。
/// 操作を選んだら返し、行そのものを押したかも返します（フォルダは開閉、ファイルは開く）。
fn outside_row(
    ui: &mut Ui,
    entry: &OutsideEntry,
    disclosure: Option<bool>,
    selected: bool,
    words: &OutsideTexts,
    texts: &Texts,
) -> (Option<Action>, bool) {
    use crate::overlay::{MenuRow, menu_separator};
    let name = entry
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.path.to_string_lossy().into_owned());
    let parent = entry
        .path
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tried = match (entry.access, entry.refused) {
        (Access::Read, true) => &words.tried_read,
        (Access::Write, true) => &words.tried_write,
        (Access::Read, false) => &words.did_read,
        (Access::Write, false) => &words.did_write,
    };
    let is_folder = entry.unit == Unit::Folder;
    let actions: Vec<(Icon, &str)> = if is_folder {
        vec![
            (Icon::Add, words.add_folder.as_str()),
            (Icon::Close, words.dismiss.as_str()),
        ]
    } else {
        vec![
            (Icon::Reveal, texts.reveal.as_str()),
            (Icon::Close, words.dismiss.as_str()),
        ]
    };
    // 読み上げでも、断ったかが分かるようにする。
    let speak = if entry.refused {
        format!("{name} · {tried} · {}", words.refused)
    } else {
        format!("{name} · {tried}")
    };
    let mut row = ListRow::new(
        RowKind::Tree {
            depth: 0,
            open: disclosure,
        },
        &name,
    )
    .lead(Lead::Icon(if is_folder {
        Icon::Folder
    } else {
        Icon::File
    }))
    .detail(&parent)
    .speak(&speak)
    .selected(selected)
    .key(ui.scope_id().with(("outside", &entry.path)))
    .id(ui.scope_id().with(("outside_row", is_folder, &entry.path)))
    .actions(&actions)
    .no_gap();
    if entry.refused {
        row = row.mark(Mark::Icon(Icon::Lock, theme::WARN));
    }
    let row = row.show(ui);
    let dismiss = || Action::Outside(OutsideAction::Dismiss(entry.path.clone()));
    let mut chosen = match (row.action, is_folder) {
        (Some(0), true) => Some(Action::Outside(OutsideAction::AddFolder(
            entry.path.clone(),
        ))),
        (Some(0), false) => {
            reveal(&entry.path, RevealHow::Select);
            None
        }
        (Some(1), _) => Some(dismiss()),
        _ => None,
    };
    let tip = if entry.refused {
        format!("{}\n{tried} · {}", entry.path.display(), words.refused)
    } else {
        format!("{}\n{tried}", entry.path.display())
    };
    let response = row.response.tip(tip);
    crate::overlay::context_menu(&response, |ui| {
        if MenuRow::new(Icon::Copy, &texts.copy_path)
            .show(ui)
            .clicked()
        {
            ui.ctx()
                .copy_text(entry.path.to_string_lossy().into_owned());
        }
        if MenuRow::new(Icon::Reveal, &texts.reveal).show(ui).clicked() {
            reveal(&entry.path, RevealHow::Select);
        }
        menu_separator(ui);
        if is_folder
            && MenuRow::new(Icon::Add, &words.add_folder)
                .show(ui)
                .tip(&words.add_folder_tip)
                .clicked()
        {
            chosen = Some(Action::Outside(OutsideAction::AddFolder(
                entry.path.clone(),
            )));
        }
        if MenuRow::new(Icon::Close, &words.dismiss)
            .show(ui)
            .tip(&words.dismiss_tip)
            .clicked()
        {
            chosen = Some(dismiss());
        }
    });
    (chosen, response.clicked())
}

/// 開いた外のフォルダの中の行の右クリック（パスのコピーと Finder で見るだけ）。
fn outside_child_menu(response: &egui::Response, path: &Path, texts: &Texts) {
    use crate::overlay::{MenuRow, menu_separator};
    crate::overlay::context_menu(response, |ui| {
        if MenuRow::new(Icon::Copy, &texts.copy_path)
            .show(ui)
            .clicked()
        {
            ui.ctx().copy_text(path.to_string_lossy().into_owned());
        }
        menu_separator(ui);
        if MenuRow::new(Icon::Reveal, &texts.reveal).show(ui).clicked() {
            reveal(path, RevealHow::Select);
        }
    });
}

/// ツリーの 1 行（ListRow のツリー）。`disclosure` はフォルダの開閉（ファイルは `None`）。
/// 右の印は `right_mark` で選び、ファイル名は作業ツリーの git の状態で色を変えます
/// （変えた `WARN`・足した／追跡していない `OK`・消した／ぶつかった `DANGER`）。
fn tree_row(
    ui: &mut Ui,
    depth: usize,
    name: &str,
    disclosure: Option<bool>,
    marks: RowMarks,
    path: &Path,
    texts: &Texts,
) -> egui::Response {
    let icon = if disclosure.is_some() {
        Icon::Folder
    } else {
        Icon::File
    };
    let active = marks.active;
    let right = right_mark(&marks, texts);
    let (mark, tip) = match right {
        Some((mark, tip)) => (mark, Some(tip)),
        None => (Mark::None, None),
    };
    let actions = [(Icon::Reveal, texts.reveal.as_str())];
    let row = ListRow::new(
        RowKind::Tree {
            depth,
            open: disclosure,
        },
        name,
    )
    .lead(Lead::Icon(icon))
    .selected(active)
    .title_color(marks.git.file.map(FileMark::color))
    .mark(mark)
    .key(ui.scope_id().with(("tree", path)))
    // 裏でファイルが増減して行がずれても、開いたメニュー（名前を変える・ゴミ箱）が別のファイルに効かないように。
    // 深さも入れるのは、外のフォルダを入れ子で 2 つ開くと、同じファイルが違う深さで 2 度出るため。
    .id(ui.scope_id().with(("tree_row", depth, path)))
    .actions(&actions)
    .no_gap()
    .show(ui);
    // 乗せたときの操作は「Finder で見る」だけ（その項目を選んだ状態で開く）。
    if row.action == Some(0) {
        reveal(path, RevealHow::Select);
    }
    let response = row.response;
    // 名前の色も色だけにしないよう、乗せたときに状態の言葉を出す（右の印の言葉と並べる）。
    let state = marks
        .git
        .file
        .map(|mark| texts.git_states[mark.index()].as_str());
    match (tip, state) {
        (Some(tip), Some(state)) => response.tip(format!("{state} · {tip}")),
        (Some(text), None) | (None, Some(text)) => response.tip(text),
        (None, None) => response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ファイルとフォルダを作り_名前を変える() {
        let dir = tempfile::tempdir().unwrap();
        let file = create(dir.path(), " a.txt ", false).unwrap();
        assert_eq!(file, dir.path().join("a.txt"));
        assert_eq!(
            create(dir.path(), "a.txt", false),
            Err(EntryError::Exists("a.txt".into()))
        );
        assert_eq!(
            create(dir.path(), "x/y", false),
            Err(EntryError::BadName("x/y".into()))
        );
        assert_eq!(
            create(dir.path(), "..", true),
            Err(EntryError::BadName("..".into()))
        );
        assert_eq!(create(dir.path(), "  ", true), Err(EntryError::NoName));
        // Mac の画面に出す文は、ロケールの文に名前を入れたもの
        assert_eq!(
            EntryError::Exists("a".into()).message(&texts()),
            "“a” already exists"
        );
        assert_eq!(EntryError::NoName.message(&texts()), "Enter a name");
        let folder = create(dir.path(), "src", true).unwrap();
        assert!(folder.is_dir());
        let moved = rename(&file, "b.txt").unwrap();
        assert!(moved.is_file() && !file.exists());
        assert_eq!(rename(&moved, "src"), Err(EntryError::Exists("src".into())));
        assert_eq!(rename(&moved, "b.txt").unwrap(), moved);
    }

    #[test]
    fn 大文字と小文字だけを変えられ_別の実体の同じ名前は上書きしない() {
        let dir = tempfile::tempdir().unwrap();
        let upper = dir.path().join("A.txt");
        std::fs::write(&upper, "中身").unwrap();
        let lower = rename(&upper, "a.txt").unwrap();
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.txt".to_owned()]);
        assert_eq!(std::fs::read_to_string(&lower).unwrap(), "中身");
        // 同じ実体かは、字ではなく装置と inode で見る（大文字と小文字を区別するボリュームでも上書きしない）
        let other = dir.path().join("b.txt");
        std::fs::write(&other, "別").unwrap();
        let link = dir.path().join("hard.txt");
        std::fs::hard_link(&lower, &link).unwrap();
        let soft = dir.path().join("soft.txt");
        std::os::unix::fs::symlink(&lower, &soft).unwrap();
        assert!(same_entry(&lower, &link));
        assert!(!same_entry(&lower, &other));
        assert!(!same_entry(&lower, &soft));
        assert!(!same_entry(&lower, &dir.path().join("none.txt")));
        assert_eq!(
            rename(&lower, "b.txt"),
            Err(EntryError::Exists("b.txt".into()))
        );
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "別");
    }

    #[test]
    fn フォルダを先に名前の順で並べ_開いた所だけ読む() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("README.md"), "# x").unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();

        let mut explorer = Explorer::default();
        explorer.set_root(Some(dir.path()));
        let names = |explorer: &mut Explorer| -> Vec<(usize, String)> {
            explorer
                .rows()
                .into_iter()
                .map(|row| (row.depth, row.entry.name))
                .collect()
        };
        assert_eq!(
            names(&mut explorer),
            [
                (1, "src".to_owned()),
                (1, "Cargo.toml".to_owned()),
                (1, "README.md".to_owned())
            ]
        );
        assert!(!explorer.listing.contains_key(&dir.path().join("src")));

        explorer.expanded.insert(dir.path().join("src"));
        assert_eq!(
            names(&mut explorer),
            [
                (1, "src".to_owned()),
                (2, "nested".to_owned()),
                (2, "main.rs".to_owned()),
                (1, "Cargo.toml".to_owned()),
                (1, "README.md".to_owned())
            ]
        );

        // あとから増えたファイルは、読み直すと出る。
        std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        assert_eq!(names(&mut explorer).len(), 5);
        explorer.refresh();
        assert_eq!(names(&mut explorer).len(), 6);

        // 別のフォルダに切り替えると、開いていた所は閉じる。
        let other = tempfile::tempdir().unwrap();
        explorer.set_root(Some(other.path()));
        assert!(explorer.rows().is_empty() && explorer.expanded.is_empty());
    }

    #[test]
    fn 右の印は_エージェントの点_ブランチの字_中の変更の点の順に選ぶ() {
        let texts = texts();
        let pick =
            |marks: RowMarks| right_mark(&marks, &texts).map(|(mark, tip)| (mark, tip.to_owned()));
        let branch = GitRow {
            file: Some(FileMark::Modified),
            branch: Some(ChangeKind::Added),
            changes_inside: false,
        };
        // エージェントが書いた点が先
        assert_eq!(
            pick(RowMarks {
                knowledge: Some(Knowledge::Edited),
                git: branch,
                ..RowMarks::default()
            }),
            Some((Mark::Dot(theme::AGENT, DOT_SMALL), "edited".to_owned()))
        );
        // 次にブランチで足した字（`OK`）
        assert_eq!(
            pick(RowMarks {
                git: branch,
                ..RowMarks::default()
            }),
            Some((
                Mark::Text("A".into(), theme::OK),
                "Added in this branch".to_owned()
            ))
        );
        // フォルダは、中に変更があれば点
        assert_eq!(
            pick(RowMarks {
                git: GitRow {
                    changes_inside: true,
                    ..GitRow::default()
                },
                ..RowMarks::default()
            }),
            Some((
                Mark::Dot(theme::WARN, DOT_SMALL),
                "Has changes inside".to_owned()
            ))
        );
        assert_eq!(pick(RowMarks::default()), None);
    }

    fn texts() -> Texts {
        let text = |text: &str| text.to_owned();
        Texts {
            new_file: text("New File"),
            new_folder: text("New Folder"),
            rename: text("Rename"),
            trash: text("Move to Trash"),
            copy_path: text("Copy Path"),
            copy_relative_path: text("Copy Relative Path"),
            reveal: text("Reveal in Finder"),
            name_placeholder: text("Name"),
            cancel: text("Cancel"),
            read_mark: text("read"),
            edited_mark: text("edited"),
            branch_added: text("Added in this branch"),
            branch_modified: text("Modified in this branch"),
            changes_inside: text("Has changes inside"),
            git_states: FileMark::ALL.map(|mark| format!("{mark:?}")),
            no_name: text("Enter a name"),
            bad_name: text("“{name}” can't be used as a name"),
            exists: text("“{name}” already exists"),
            claude_settings: text("Claude settings files"),
            claude_settings_tip: text("tip"),
            // 段の名前は、読み上げで確かめやすい enum の名前（Local・User など）にする。
            settings_scopes: crate::claude_settings::Scope::ALL.map(|scope| format!("{scope:?}")),
            outside: OutsideTexts {
                folders: text("Outside repositories"),
                folders_tip: text("tip"),
                files: text("Outside files"),
                files_tip: text("tip"),
                refused: text("Refused"),
                tried_write: text("Tried to write"),
                tried_read: text("Tried to read"),
                did_write: text("Wrote"),
                did_read: text("Read"),
                add_folder: text("Add to Workspace"),
                add_folder_tip: text("tip"),
                dismiss: text("Remove from List"),
                dismiss_tip: text("tip"),
            },
        }
    }

    #[test]
    fn finder_で見せるコマンドは_開くと選ぶで分ける() {
        let path = Path::new("/tmp/work/src");
        let (program, args) = reveal_command(path, RevealHow::Open);
        if cfg!(target_os = "macos") {
            assert_eq!(program, "open");
            assert_eq!(args, [path.as_os_str()]);
            let (_, args) = reveal_command(path, RevealHow::Select);
            assert_eq!(args, [std::ffi::OsStr::new("-R"), path.as_os_str()]);
        } else {
            assert_eq!(
                (program, args.as_slice()),
                ("xdg-open", [path.as_os_str().to_owned()].as_slice())
            );
            let (_, args) = reveal_command(path, RevealHow::Select);
            assert_eq!(args, [Path::new("/tmp/work").as_os_str()]);
        }
    }

    #[test]
    fn finder_で開くボタンは_消えたフォルダなら押せず理由を出し_未設定なら出さない() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path().to_path_buf();
        let gone = dir.path().join("gone");
        take_revealed();
        let mut harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                let texts = RevealTexts {
                    label: "Open in Finder".to_owned(),
                    gone: "Open in Finder (folder not found)".to_owned(),
                };
                assert!(reveal_button(ui, ButtonStyle::Boxed, Some(&there), &texts).is_some());
                assert!(reveal_button(ui, ButtonStyle::Boxed, Some(&gone), &texts).is_some());
                // まだ決めていなければ、ボタンを出さない。
                assert!(reveal_button(ui, ButtonStyle::Boxed, None, &texts).is_none());
            });
        harness.run_steps(2);
        harness.get_by_label("Open in Finder").click();
        harness.run_steps(2);
        assert_eq!(
            take_revealed(),
            [(dir.path().to_path_buf(), RevealHow::Open)]
        );
        // 消えたフォルダは押せず、理由が名前に入る。
        harness
            .get_by_label("Open in Finder (folder not found)")
            .click();
        harness.run_steps(2);
        assert!(take_revealed().is_empty());
    }

    #[test]
    fn ツリーの行に乗せると_finder_で見るが出る() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "# x").unwrap();
        let mut explorer = Explorer::default();
        explorer.set_root(Some(dir.path()));
        let texts = texts();
        take_revealed();
        let mut harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                explorer.show(
                    ui,
                    None,
                    &HashMap::new(),
                    &GitMarks::default(),
                    &[],
                    &[],
                    &texts,
                );
            });
        harness.run_steps(2);
        assert!(harness.query_by_label("Reveal in Finder").is_none());
        harness.get_by_label("README.md").hover();
        harness.run_steps(2);
        harness.get_by_label("Reveal in Finder").click();
        harness.run_steps(2);
        assert_eq!(
            take_revealed(),
            [(dir.path().join("README.md"), RevealHow::Select)]
        );
    }

    #[test]
    fn ツリーの下に設定ファイルを段と並べ_押すと絶対パスで開く() {
        use crate::claude_settings::{Scope, SettingsFile};
        use egui_kittest::kittest::{NodeT, Queryable};
        use std::{cell::RefCell, rc::Rc};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "# x").unwrap();
        let mut explorer = Explorer::default();
        explorer.set_root(Some(dir.path()));
        let texts = texts();
        let user = dir.path().join("home/.claude/settings.json");
        let settings = vec![
            SettingsFile {
                path: dir.path().join(".claude/settings.local.json"),
                scope: Scope::Local,
            },
            SettingsFile {
                path: user.clone(),
                scope: Scope::User,
            },
        ];
        let chosen = Rc::new(RefCell::new(None));
        let sink = chosen.clone();
        let mut harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                let action = explorer.show(
                    ui,
                    None,
                    &HashMap::new(),
                    &GitMarks::default(),
                    &[],
                    &settings,
                    &texts,
                );
                if action.is_some() {
                    *sink.borrow_mut() = action;
                }
            });
        harness.run_steps(2);
        // 見出し（読み上げは見出し）と、2 つのファイルの行（読み上げに段の名前が入る）
        let heading = harness.get_by_label("Claude settings files");
        assert_eq!(
            heading.accesskit_node().role(),
            egui::accesskit::Role::Heading
        );
        harness.get_by_label("settings.local.json · Local");
        harness.get_by_label("settings.json · User").click();
        harness.run_steps(2);
        assert_eq!(*chosen.borrow(), Some(Action::Open(user)));
    }

    /// 設定ファイルの行を 1 つ並べたエクスプローラー（開いているファイルは `active`）。
    fn settings_harness(
        dir: &Path,
        active: Option<PathBuf>,
    ) -> (egui_kittest::Harness<'static>, PathBuf) {
        use crate::claude_settings::{Scope, SettingsFile};
        let mut explorer = Explorer::default();
        explorer.set_root(Some(dir));
        let texts = texts();
        let path = dir.join(".claude/settings.json");
        let settings = vec![SettingsFile {
            path: path.clone(),
            scope: Scope::Project,
        }];
        let harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                explorer.show(
                    ui,
                    active.as_deref(),
                    &HashMap::new(),
                    &GitMarks::default(),
                    &[],
                    &settings,
                    &texts,
                );
            });
        (harness, path)
    }

    #[test]
    fn 開いている設定ファイルの行は選択中になる() {
        use egui_kittest::kittest::{NodeT, Queryable};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude/settings.json");
        let (mut harness, _) = settings_harness(dir.path(), Some(path));
        harness.run_steps(2);
        // ListRow は選んでいる状態を読み上げの「入」（toggled）で出す。
        use egui::accesskit::Toggled;
        let row = harness.get_by_label("settings.json · Project");
        assert_eq!(row.accesskit_node().toggled(), Some(Toggled::True));
        let (mut harness, _) = settings_harness(dir.path(), None);
        harness.run_steps(2);
        let row = harness.get_by_label("settings.json · Project");
        assert_eq!(row.accesskit_node().toggled(), Some(Toggled::False));
    }

    #[test]
    fn メニューを開いている間にファイルが増えて行がずれても_開いた行のファイルをゴミ箱に入れる() {
        use egui_kittest::kittest::Queryable;
        use std::{cell::RefCell, rc::Rc};
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.txt", "c.txt"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let explorer = Rc::new(RefCell::new(Explorer::default()));
        explorer.borrow_mut().set_root(Some(dir.path()));
        let chosen: Rc<RefCell<Option<Action>>> = Rc::default();
        let (shown, result) = (explorer.clone(), chosen.clone());
        let texts = texts();
        let trash = texts.trash.clone();
        let mut harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                let action = shown.borrow_mut().show(
                    ui,
                    None,
                    &HashMap::new(),
                    &GitMarks::default(),
                    &[],
                    &[],
                    &texts,
                );
                if action.is_some() {
                    *result.borrow_mut() = action;
                }
            });
        harness.run_steps(2);
        harness.get_by_label("c.txt").click_secondary();
        harness.run_steps(3);
        // エージェントが上にファイルを作り、行が 1 つ下へずれる
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        explorer.borrow_mut().refresh();
        harness.run_steps(3);
        harness.get_by_label("a.txt");
        harness.get_by_label(&trash).click();
        harness.run_steps(2);
        assert_eq!(
            *chosen.borrow(),
            Some(Action::Trash(dir.path().join("c.txt")))
        );
    }

    #[test]
    fn 設定ファイルの右クリックはパスのコピーとfinderだけ() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        let (mut harness, _) = settings_harness(dir.path(), None);
        harness.run_steps(2);
        harness
            .get_by_label("settings.json · Project")
            .click_secondary();
        harness.run_steps(3);
        harness.get_by_label("Copy Path");
        assert!(harness.query_all_by_label("Reveal in Finder").count() >= 1);
        for hidden in ["Rename", "New File", "New Folder", "Copy Relative Path"] {
            assert!(harness.query_by_label(hidden).is_none(), "{hidden}");
        }
        assert!(harness.query_by_label_contains("Trash").is_none());
    }

    #[test]
    fn 設定ファイルが無ければ見出しも出さない() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        let mut explorer = Explorer::default();
        explorer.set_root(Some(dir.path()));
        let texts = texts();
        let mut harness = egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                explorer.show(
                    ui,
                    None,
                    &HashMap::new(),
                    &GitMarks::default(),
                    &[],
                    &[],
                    &texts,
                );
            });
        harness.run_steps(2);
        assert!(harness.query_by_label("Claude settings files").is_none());
        // 外の一覧が空なら、外の段の見出しも出さない
        assert!(harness.query_by_label("Outside repositories").is_none());
        assert!(harness.query_by_label("Outside files").is_none());
    }

    /// 外のリポジトリ 1 つと、外のファイル 1 つ（断った）を並べたエクスプローラー。選んだ操作を `sink` に入れる。
    fn outside_harness(
        dir: &Path,
        sink: std::rc::Rc<std::cell::RefCell<Option<Action>>>,
    ) -> egui_kittest::Harness<'static> {
        let mut explorer = Explorer::default();
        explorer.set_root(Some(&dir.join("work")));
        let texts = texts();
        let outside = vec![
            OutsideEntry {
                path: dir.join("lib"),
                unit: Unit::Folder,
                access: Access::Read,
                refused: true,
            },
            OutsideEntry {
                path: dir.join("notes.txt"),
                unit: Unit::File,
                access: Access::Write,
                refused: true,
            },
        ];
        egui_kittest::Harness::builder()
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                let action = explorer.show(
                    ui,
                    None,
                    &HashMap::new(),
                    &GitMarks::default(),
                    &outside,
                    &[],
                    &texts,
                );
                if action.is_some() {
                    *sink.borrow_mut() = action;
                }
            })
    }

    #[test]
    fn フォルダの外の一覧は2段に分け_断ったことを読み上げに入れ_押すと開く() {
        use egui_kittest::kittest::{NodeT, Queryable};
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        std::fs::create_dir_all(dir.path().join("lib/src")).unwrap();
        let chosen = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut harness = outside_harness(dir.path(), chosen.clone());
        harness.run_steps(2);
        for heading in ["Outside repositories", "Outside files"] {
            assert_eq!(
                harness.get_by_label(heading).accesskit_node().role(),
                egui::accesskit::Role::Heading
            );
        }
        // 断ったことと、何をしようとしたかが読み上げに入る（色だけで分けない）
        harness.get_by_label("lib · Tried to read · Refused");
        harness
            .get_by_label("notes.txt · Tried to write · Refused")
            .click();
        harness.run_steps(2);
        assert_eq!(
            *chosen.borrow(),
            Some(Action::Outside(OutsideAction::Open(
                dir.path().join("notes.txt")
            )))
        );
        // リポジトリの行を押すと開き、中身が出る
        harness
            .get_by_label("lib · Tried to read · Refused")
            .click();
        harness.run_steps(2);
        harness.get_by_label("src");
    }

    #[test]
    fn フォルダの外の行のボタンで_ワークスペースに追加と一覧から消すを選べる() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        let chosen = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut harness = outside_harness(dir.path(), chosen.clone());
        harness.run_steps(2);
        harness
            .get_by_label("lib · Tried to read · Refused")
            .hover();
        harness.run_steps(2);
        harness.get_by_label("Add to Workspace").click();
        harness.run_steps(2);
        assert_eq!(
            *chosen.borrow(),
            Some(Action::Outside(OutsideAction::AddFolder(
                dir.path().join("lib")
            )))
        );
        // ファイルの行は、追加は出さず、右クリックでパスのコピー・Finder・一覧から消すを出す
        harness
            .get_by_label("notes.txt · Tried to write · Refused")
            .click_secondary();
        harness.run_steps(3);
        harness.get_by_label("Copy Path");
        assert!(harness.query_by_label("Rename").is_none());
        assert!(harness.query_by_label_contains("Trash").is_none());
        harness.get_by_label("Remove from List").click();
        harness.run_steps(2);
        assert_eq!(
            *chosen.borrow(),
            Some(Action::Outside(OutsideAction::Dismiss(
                dir.path().join("notes.txt")
            )))
        );
    }
}
