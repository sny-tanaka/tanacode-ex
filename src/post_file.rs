//! 添えたファイル（画像の小さな物のほかの、どんな種類・大きさのファイルも）の置き場と、種類の見分け。
//!
//! - 置き場は投稿の画像と同じフォルダ（`post_image::dir_in`）で、投稿・予約・下書き・受け箱には、画像と同じく置き場の
//!   ファイルの名前だけを持たせます。消すとき・片付けるときも画像と同じ道を通ります。
//! - 名前は `<頭>-<uuid>~<元の名前>`。元の名前（置けない字を除いた物）を名前に持たせるので、別の表は要りません。
//!   `~` が入る名前は、この仕組みで写したファイルです（[`is_file`]。前の版の画像の名前には入りません）。
//! - 添えたとき、裏の糸で中身を見分けて、`draft-` の頭の名前に写します（[`Copying`]）。書きかけは [`PART_SUFFIX`] を付けた
//!   名前に置き、写し終えてから名前を変えるので、置き場に名前があれば中身はそろっています。送るときも名前を変えるだけ
//!   なので、大きくても待たせません（[`rename`]）。送らなかった物は、下書きの画像と同じく起動したときに片付きます。
//! - 写した物は読むだけにします（エディタで直して中身が変わったり、実行ファイルとして動いたりしない）。
//! - 種類は中身の頭から見分けます（[`inspect`]。ここが正本）。名前は、中身だけでは分けられないとき（zip の形の
//!   Word・Excel、文字のコードと表）に、その中の呼び方を選ぶためだけに使います。

use crate::attachment;
use std::{
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};

/// 置き場の名前で、頭と元の名前を分ける字。
pub(crate) const SEPARATOR: char = '~';
/// 送る前のファイルの頭（下書きの画像と同じ。起動したときの片付けが、この頭の物だけを見る）。
pub(crate) const DRAFT_HEAD: &str = "draft";
/// エージェントとの 1 対 1 の会話で送ったファイルの頭。
pub(crate) const CHAT_HEAD: &str = "chat";
/// 置き場の名前に持たせる元の名前の長さの上限（バイト。1 つの名前は 255 までで、頭の分を残す）。
const MAX_NAME_BYTES: usize = 180;
/// 長い名前を切るとき、残す拡張子の長さの上限（バイト）。
const MAX_EXTENSION_BYTES: usize = 24;
/// 種類を見分けるのに読む、頭のバイト数。
const HEAD_BYTES: usize = 8 * 1024;
/// 書きかけの写しの名前の終わり（写し終えたら外す）。
const PART_SUFFIX: &str = ".part";
/// 中身が文字のとき、「コード」と呼ぶ拡張子（ほかは「テキスト」）。
const CODE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "mjs", "cjs", "jsx", "ts", "tsx", "vue", "svelte", "go", "java", "kt",
    "swift", "m", "mm", "c", "h", "cc", "cpp", "hpp", "cs", "rb", "php", "pl", "lua", "r", "jl",
    "scala", "dart", "sh", "bash", "zsh", "fish", "ps1", "sql", "html", "htm", "css", "scss",
    "less", "json", "jsonl", "yaml", "yml", "toml", "ini", "conf", "xml", "plist", "graphql",
    "proto", "gradle", "cmake", "mk", "diff", "patch",
];
/// 一度に写す量。
const CHUNK_BYTES: usize = 1024 * 1024;

/// ファイルの種類（アイコンと呼び方を選ぶ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 絵で出せる画像（PNG・JPEG・GIF・WebP）。
    Image,
    /// 絵で出せない画像（HEIC・TIFF・SVG など）。
    Picture,
    Pdf,
    /// 文書（Word・Pages など）。
    Document,
    /// 表（Excel・Numbers・CSV など）。
    Table,
    /// 発表の資料（PowerPoint・Keynote など）。
    Slides,
    Notebook,
    /// プログラムのコード・設定。
    Code,
    Text,
    Archive,
    Audio,
    Video,
    /// 動かせる物（実行ファイル・スクリプト）。押しても動かさない。
    Program,
    Other,
}

impl Kind {
    /// すべての種類（どれにも名前の文言があるかを、テストで確かめる）。
    #[cfg(test)]
    const ALL: [Self; 14] = [
        Self::Image,
        Self::Picture,
        Self::Pdf,
        Self::Document,
        Self::Table,
        Self::Slides,
        Self::Notebook,
        Self::Code,
        Self::Text,
        Self::Archive,
        Self::Audio,
        Self::Video,
        Self::Program,
        Self::Other,
    ];

    /// エージェントに渡す種類の名前。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Picture => "picture",
            Self::Pdf => "pdf",
            Self::Document => "document",
            Self::Table => "table",
            Self::Slides => "slides",
            Self::Notebook => "notebook",
            Self::Code => "code",
            Self::Text => "text",
            Self::Archive => "archive",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Program => "program",
            Self::Other => "binary",
        }
    }

    /// 画面に出す種類の名前の、文言の鍵。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Image | Self::Picture => "file_kind_image",
            Self::Pdf => "file_kind_pdf",
            Self::Document => "file_kind_document",
            Self::Table => "file_kind_table",
            Self::Slides => "file_kind_slides",
            Self::Notebook => "file_kind_notebook",
            Self::Code => "file_kind_code",
            Self::Text => "file_kind_text",
            Self::Archive => "file_kind_archive",
            Self::Audio => "file_kind_audio",
            Self::Video => "file_kind_video",
            Self::Program => "file_kind_program",
            Self::Other => "file_kind_other",
        }
    }

    pub(crate) fn icon(self) -> crate::icons::Icon {
        use crate::icons::Icon;
        match self {
            Self::Image | Self::Picture => Icon::Image,
            Self::Table => Icon::Columns,
            Self::Code | Self::Notebook => Icon::Code,
            Self::Archive => Icon::Archive,
            Self::Audio | Self::Video => Icon::Play,
            Self::Program => Icon::Terminal,
            Self::Pdf | Self::Document | Self::Slides | Self::Text | Self::Other => Icon::File,
        }
    }
}

/// 見分けた中身。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Info {
    pub kind: Kind,
    /// 大きさ（バイト）。
    pub size: u64,
    /// 文字（UTF-8）として読めそうか（エディタで開けるか）。
    pub text: bool,
}

/// ファイルの、画面に出す中身。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    /// 画像として見せるか（偽ならカード）。
    pub picture: bool,
    /// 種類と大きさ。読めない（無くなった）か、まだ確かめていなければ `None`。
    pub info: Option<Info>,
    /// スマホで再生できる動画なら、その様子。
    pub video: Option<crate::remote_media::Video>,
    /// まだ確かめていない（`info` が無くても「見つかりません」とは出さない）。
    pub checking: bool,
    /// 中身が変わると変わる値（スマホが、覚えた画像を読み直すかを決める）。
    pub version: Option<u64>,
}

impl Shown {
    pub(crate) const MISSING: Self = Self {
        picture: false,
        info: None,
        video: None,
        checking: false,
        version: None,
    };
    /// 種類を調べずに画像として見せる物。
    pub(crate) const PICTURE: Self = Self {
        picture: true,
        ..Self::MISSING
    };

    /// 確かめ終わるまでの間に出す中身。確かめたあとに高さがなるべく変わらないよう、画像かどうかは拡張子から選びます。
    pub(crate) fn unchecked(path: &Path) -> Self {
        Self {
            picture: crate::image_view::is_image(path),
            checking: true,
            ..Self::MISSING
        }
    }

    /// ファイルの先頭を読んで決めます。`name` は元の名前。
    pub(crate) fn look(path: &Path, name: &str) -> Self {
        // 先に見る。読んでいる間に変わっても、次に確かめたときに違う値になる。
        let version = std::fs::metadata(path).ok().map(|meta| {
            let mut hasher = std::hash::DefaultHasher::new();
            crate::remote_files::stamp(&meta).hash(&mut hasher);
            hasher.finish()
        });
        let Ok(info) = inspect(path, name) else {
            return Self::MISSING;
        };
        let picture = info.kind == Kind::Image
            && info.size <= crate::image_view::MAX_IMAGE_BYTES
            && image_sides(path).is_some_and(|(width, height)| {
                width.max(height) <= crate::image_view::MAX_IMAGE_SIDE
            });
        let video = (info.kind == Kind::Video)
            .then(|| crate::remote_media::Video::look(path))
            .flatten();
        Self {
            picture,
            info: Some(info),
            video,
            checking: false,
            version,
        }
    }
}

/// 画像の縦横（頭だけを読む。形式は中身で見分ける）。
fn image_sides(path: &Path) -> Option<(u32, u32)> {
    image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// macOS の既定のアプリで開く拡張子。開くだけで動く物（アプリ・スクリプト・インストーラー・ターミナルの設定・ショートカット
/// など）は種類が多く、挙げ切れません。そのため、開いても動かないと分かっている物だけを並べ、ほかは Finder で表示します。
/// マクロを含められる文書（`doc`・`docm`・`odt` など）と、開くと内容を展開する書庫（`zip` など）も入れません。
const DEFAULT_APP_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "webm", "mkv", "avi", "mp3", "m4a", "m4b", "wav", "aif", "aiff", "flac",
    "ogg", "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "avif", "tif", "tiff", "bmp",
    "ico", "psd", "pdf", "docx", "rtf", "pages", "epub", "xlsx", "numbers", "csv", "tsv", "pptx",
    "key", "txt", "log", "md", "json", "jsonl",
];

/// 既定のアプリで開いてよいか。`path` は、シンボリックリンクを解決したパス。
pub(crate) fn opens_in_default_app(path: &Path) -> bool {
    let known = path.extension().is_some_and(|extension| {
        DEFAULT_APP_EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    });
    // 拡張子だけを変えたプログラムも開かない。
    known && inspect(path, &file_name(path)).is_ok_and(|info| info.kind != Kind::Program)
}

/// ファイルを添えられなかったわけ（出す文は、画面の言語で `Display` が引く）。
#[derive(Debug)]
pub(crate) enum Problem {
    /// フォルダ・名前付きパイプなど、ふつうのファイルでない。
    NotFile,
    /// 写している間に短くなった。
    Shortened,
    /// 写している間に外した（知らせない）。
    Removed,
    /// 置き場（データ領域）が無い。
    NoStore,
    /// 画像の中身を添えられない。
    Image(attachment::LoadProblem),
    /// 読み書きに失敗した（OS の文）。
    Io(io::Error),
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = match self {
            Self::NotFile => "attach_problem_not_file",
            Self::Shortened => "attach_problem_shortened",
            Self::Removed => "attach_problem_removed",
            Self::NoStore => "post_images_no_store",
            Self::Image(problem) => return problem.fmt(f),
            Self::Io(error) => return error.fmt(f),
        };
        f.write_str(&crate::locale::text(key))
    }
}

/// ふつうのファイルを読むために開きます。確かめるのは開いたあとの口（確かめてから開くまでに入れ替えられても、違う物を
/// 読まない）。名前付きパイプは、相手を待たずに開いて断ります。
pub(crate) fn open_file(path: &Path) -> Result<(File, u64), Problem> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Problem::NotFile);
    }
    Ok((file, meta.len()))
}

/// ファイルの頭を読んで、種類と大きさを見分けます。`name` は元の名前。ふつうのファイルでなければ断ります。
pub(crate) fn inspect(path: &Path, name: &str) -> Result<Info, Problem> {
    let (file, size) = open_file(path)?;
    read_head(&mut &file, size, name).map(|(info, _)| info)
}

/// 頭を読んで見分け、読んだ頭も返します（続きは、同じ口から読める）。
fn read_head(from: &mut impl Read, size: u64, name: &str) -> Result<(Info, Vec<u8>), Problem> {
    let mut head = Vec::with_capacity(HEAD_BYTES);
    from.take(size.min(HEAD_BYTES as u64))
        .read_to_end(&mut head)?;
    let (kind, text) = kind_of(&head, name);
    Ok((Info { kind, size, text }, head))
}

/// 中身の頭と元の名前から、種類と、文字として読めそうかを決めます。
pub(crate) fn kind_of(head: &[u8], name: &str) -> (Kind, bool) {
    let extension = Path::new(name)
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let named = |list: &[&str]| list.contains(&extension.as_str());
    let at = |offset: usize, magic: &[u8]| {
        head.get(offset..)
            .is_some_and(|rest| rest.starts_with(magic))
    };
    if attachment::media_type(head).is_some() {
        return (Kind::Image, false);
    }
    if crate::pdf_view::has_magic(head, Path::new(name)) {
        return (Kind::Pdf, false);
    }
    // zip と、古い Office の入れ物。中の種類は名前で呼び分ける。
    if at(0, b"PK\x03\x04") || at(0, b"PK\x05\x06") || at(0, b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        let kind = if named(&["doc", "docx", "dotx", "odt", "pages", "epub"]) {
            Kind::Document
        } else if named(&["xls", "xlsx", "xlsm", "xltx", "ods", "numbers"]) {
            Kind::Table
        } else if named(&["ppt", "pptx", "potx", "odp", "key"]) {
            Kind::Slides
        } else if at(0, b"PK") {
            Kind::Archive
        } else {
            Kind::Other
        };
        return (kind, false);
    }
    let archive = at(0, b"\x1f\x8b")
        || at(0, b"BZh")
        || at(0, b"7z\xbc\xaf\x27\x1c")
        || at(0, b"Rar!")
        || at(0, b"\xfd7zXZ\0")
        || at(0, b"\x28\xb5\x2f\xfd")
        || at(257, b"ustar");
    if archive {
        return (Kind::Archive, false);
    }
    if at(4, b"ftyp") {
        let brand = head.get(8..12).unwrap_or_default();
        let kind = match brand {
            b"heic" | b"heix" | b"mif1" | b"msf1" | b"avif" | b"avis" => Kind::Picture,
            b"M4A " | b"M4B " => Kind::Audio,
            _ => Kind::Video,
        };
        return (kind, false);
    }
    if at(0, b"\x1a\x45\xdf\xa3") || (at(0, b"RIFF") && at(8, b"AVI ")) {
        return (Kind::Video, false);
    }
    let audio = at(0, b"ID3")
        || at(0, b"fLaC")
        || at(0, b"OggS")
        || (at(0, b"RIFF") && at(8, b"WAVE"))
        || (at(0, b"FORM") && at(8, b"AIF"))
        || (named(&["mp3"]) && head.len() > 1 && head[0] == 0xff && head[1] & 0xe0 == 0xe0);
    if audio {
        return (Kind::Audio, false);
    }
    let program = at(0, b"\x7fELF")
        || [
            b"\xcf\xfa\xed\xfe",
            b"\xce\xfa\xed\xfe",
            b"\xca\xfe\xba\xbe",
        ]
        .iter()
        .any(|magic| at(0, *magic))
        || (at(0, b"MZ") && head.contains(&0));
    if program {
        return (Kind::Program, false);
    }
    let picture = at(0, b"II*\0")
        || at(0, b"MM\0*")
        || at(0, b"8BPS")
        || at(0, b"\0\0\x01\0")
        || (at(0, b"BM") && head.contains(&0));
    if picture {
        return (Kind::Picture, false);
    }
    if !looks_text(head) {
        return (Kind::Other, false);
    }
    let kind = if at(0, b"#!") {
        Kind::Program
    } else if named(&["ipynb"]) {
        Kind::Notebook
    } else if named(&["csv", "tsv"]) {
        Kind::Table
    } else if named(&["svg"]) {
        Kind::Picture
    } else if named(CODE_EXTENSIONS) {
        Kind::Code
    } else {
        Kind::Text
    };
    (kind, true)
}

/// 頭が UTF-8 の文字として読めるか（読んだ終わりで字が切れているのは許す。NUL があれば文字ではない）。
fn looks_text(head: &[u8]) -> bool {
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // `error_len` が無いのは、終わりで字が切れているとき（読んだ長さの所で切れただけ）。
        Err(error) => error.error_len().is_none() && head.len() == HEAD_BYTES,
    }
}

/// 元の名前から、置き場の名前に持たせられない字（区切り・制御文字・字の向きを変える字・改行になる字）を除きます。
/// 長すぎれば、拡張子を残して切ります。
pub(crate) fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            let hidden = c.is_control()
                || crate::control_chars::is_bidi_control(c)
                || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200b}' | '\u{feff}');
            if hidden || matches!(c, '/' | '\\' | ':') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        return "file".to_owned();
    }
    if cleaned.len() <= MAX_NAME_BYTES {
        return cleaned.to_owned();
    }
    let extension = cleaned
        .rfind('.')
        .map(|at| &cleaned[at..])
        .filter(|extension| extension.len() <= MAX_EXTENSION_BYTES)
        .unwrap_or_default();
    let room = MAX_NAME_BYTES - extension.len() - '…'.len_utf8();
    let mut end = room;
    while !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…{extension}", &cleaned[..end])
}

/// パスの最後の名前（読めない字は置き換える）。
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// 置き場の新しい名前（`<頭>-<uuid>~<元の名前>`。同じ名前のファイルでも重ならない）。
fn stored_name(head: &str, name: &str) -> String {
    format!(
        "{head}-{}{SEPARATOR}{}",
        uuid::Uuid::new_v4(),
        clean_name(name)
    )
}

/// この仕組みで写したファイルの名前か（前の版からの、画像だけの名前と分ける）。
pub(crate) fn is_file(stored: &str) -> bool {
    stored.contains(SEPARATOR)
}

/// 画面とエージェントに出す名前（写したファイルなら元の名前。前からの画像は置き場の名前のまま）。
pub(crate) fn display_name(stored: &str) -> &str {
    stored
        .split_once(SEPARATOR)
        .map_or(stored, |(_, name)| name)
}

/// 置き場の中の写しなら、元の名前（エディタのタブの名前に使う）。ほかの場所のファイルなら `None`。
pub(crate) fn original_name(path: &Path) -> Option<String> {
    let stored = path.file_name()?.to_str()?;
    let in_store = path.parent()?.file_name()? == crate::post_image::DIR;
    (in_store && is_file(stored)).then(|| display_name(stored).to_owned())
}

/// エージェントが置き場の物を読むときの決まり。確かめずに読めるのは、そのエージェントが見られる添付だけで、置き場の
/// ほかの物（ほかのエージェントに渡した物・まだ送っていない物）と、置き場のフォルダを並べる・探すのは判定に回します。
/// 見られるかは、投稿と会話の記録（データベース。`db::agent_sees_attachment`）で決め、名前の一覧は別に持ちません。
#[derive(Clone, Debug)]
pub(crate) struct Access {
    dir: PathBuf,
    db: PathBuf,
    /// 見る人（委任した子は、親の分をそのまま使う）。
    agent: String,
    /// 途中の依頼で渡したばかりで、まだ会話の記録に無いかもしれない添付（置き場での名前）。
    handed: Vec<String>,
}

/// 指した先が、置き場から見てどこか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// 置き場と関わりが無い（ふつうの決まりのまま）。
    Outside,
    /// 置き場の、このエージェントが見られる添付。
    Visible,
    /// 置き場の中のほかの物か、置き場のフォルダ。
    Guarded,
}

impl Access {
    /// データ領域の置き場 `dir`（`post_image::dir_in`）の物を、エージェント `agent` が読む決まり。
    pub(crate) fn of(dir: &Path, agent: &str) -> Self {
        Self {
            dir: dir.to_path_buf(),
            db: crate::db::path_in(dir.parent().unwrap_or(dir)),
            agent: agent.to_owned(),
            handed: Vec::new(),
        }
    }

    /// 途中の依頼で渡した添付 `names` も、見られる物にします。
    pub(crate) fn with_handed(mut self, names: Vec<String>) -> Self {
        self.handed = names;
        self
    }

    /// 指した先（シンボリックリンクを解いたパス）を見分けます。`walks` は、その下をたどって探すか（置き場より上から
    /// 探しても、置き場の中を読むことになる）。データベースを読むので、裏の糸で呼びます。
    ///
    /// 同じ場所に別の書き方があるので（`/System/Volumes/Data/Users/…`・大文字と小文字）、パスの字でなく実体
    /// （[`entry_id`]）で、親へたどって比べます。まだ無いパスは、ある所までの親で見ます。
    pub(crate) fn reach(&self, real: &Path, walks: bool) -> Reach {
        let Ok(dir) = std::fs::canonicalize(&self.dir) else {
            return Reach::Outside;
        };
        let Some(store) = entry_id(&dir) else {
            return Reach::Outside;
        };
        let is_store = |path: &Path| entry_id(path) == Some(store);
        if !real.ancestors().any(is_store) {
            return if walks && holds(real, &dir) {
                Reach::Guarded
            } else {
                Reach::Outside
            };
        }
        let name = real
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| {
                real.parent().is_some_and(is_store)
                    && real.is_file()
                    && crate::post_image::valid_name(name)
            });
        // 読めなければ、見られない側に倒す。
        match name {
            Some(name)
                if self.handed.iter().any(|handed| handed == name)
                    || crate::db::agent_sees_attachment(&self.db, &self.agent, name)
                        .unwrap_or(false) =>
            {
                Reach::Visible
            }
            _ => Reach::Guarded,
        }
    }
}

/// macOS の、データのボリュームが本当にある場所。`/Users` などは、ここの同じ名前のフォルダへの抜け道（firmlink）で、
/// リンクを解いても字は変わらないが、実体は同じ。
const DATA_VOLUME: &str = "/System/Volumes/Data";

/// ファイルかフォルダの実体（装置と inode）。無い・読めないなら `None`。
fn entry_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = path.metadata().ok()?;
    Some((meta.dev(), meta.ino()))
}

/// `folder` の下をたどると、`dir`（リンクを解いたパス）に着くか。`dir` の親を、ふつうの書き方と、データのボリュームの
/// 書き方の両方でたどります（`/System` から探しても、[`DATA_VOLUME`] の中を通って着く）。
fn holds(folder: &Path, dir: &Path) -> bool {
    let Some(folder) = entry_id(folder) else {
        return false;
    };
    let inside_volume = dir
        .strip_prefix("/")
        .map(|rest| Path::new(DATA_VOLUME).join(rest))
        .ok()
        .filter(|path| entry_id(path) == entry_id(dir));
    std::iter::once(dir)
        .chain(inside_volume.as_deref())
        .flat_map(Path::ancestors)
        .any(|parent| entry_id(parent) == Some(folder))
}

/// 写している様子（裏の糸が進め、画面が読む）。
#[derive(Debug, Default)]
struct Progress {
    copied: AtomicU64,
    state: AtomicU8,
    cancelled: AtomicBool,
    found: Mutex<Found>,
}

/// 裏の糸が見つけた物。
#[derive(Debug, Default)]
struct Found {
    /// 見分けた中身（見分ける前は無い）。
    info: Option<Info>,
    /// 依頼に中身を添えられる画像だった（置き場には写さない）。
    image: Option<attachment::Image>,
    problem: Option<Problem>,
}

impl Progress {
    fn found(&self) -> std::sync::MutexGuard<'_, Found> {
        self.found
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 写し終えたか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Copying,
    Ready,
    Failed,
}

/// 写す元。
pub(crate) enum Source {
    Path(PathBuf),
    /// 貼り付けた画像など、ファイルになっていない中身。
    Bytes(Vec<u8>),
    /// 途中で止められる口（試しで、写している途中の形を作る）。
    #[cfg(test)]
    Reader(Box<dyn Read + Send>, u64),
}

/// 送る前の、添えたファイル（見分けている・写している途中の物も）。複製しても同じ写しを指します。
#[derive(Clone, Debug)]
pub(crate) struct Copying {
    dir: PathBuf,
    /// 置き場の名前。
    stored: String,
    progress: Arc<Progress>,
}

impl PartialEq for Copying {
    fn eq(&self, other: &Self) -> bool {
        self.stored == other.stored
    }
}

impl Eq for Copying {}

impl Copying {
    /// 見分けて、置き場 `dir` に写し始めます（裏の糸。`wake` は、進んだ割合が変わったときと終わったときに呼ぶ）。
    /// 依頼に中身を添えられる画像なら、写さずに中身を読みます（[`Self::take_image`]。置き場が無くても添えられる）。
    pub(crate) fn start(
        dir: Option<&Path>,
        name: &str,
        source: Source,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let copying = Self {
            dir: dir.map(Path::to_path_buf).unwrap_or_default(),
            stored: stored_name(DRAFT_HEAD, name),
            progress: Arc::new(Progress::default()),
        };
        let has_store = dir.is_some();
        let (path, progress) = (copying.path(), copying.progress.clone());
        let name = name.to_owned();
        std::thread::Builder::new()
            .name("attach-copy".to_owned())
            .spawn(move || {
                let store = has_store.then_some(path.as_path());
                let result = match source {
                    Source::Path(from) => open_file(&from)
                        .and_then(|(from, size)| keep(from, size, &name, store, &progress, &wake)),
                    Source::Bytes(data) => {
                        let size = data.len() as u64;
                        keep(data.as_slice(), size, &name, store, &progress, &wake)
                    }
                    #[cfg(test)]
                    Source::Reader(from, size) => keep(from, size, &name, store, &progress, &wake),
                };
                let state = match result {
                    Ok(()) => State::Ready,
                    Err(problem) => {
                        progress.found().problem = Some(problem);
                        State::Failed
                    }
                };
                progress.state.store(state as u8, Ordering::SeqCst);
                // 写し終える間際に外したら、消すのはこちら（外す側は、写し終えていなければ印を付けるだけ）。
                if progress.cancelled.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&path);
                }
                wake();
            })?;
        Ok(copying)
    }

    /// もう置き場にあるファイル（保存した下書き・取り消した予約）。無ければ `None`。
    pub(crate) fn stored(dir: &Path, stored: &str) -> Option<Self> {
        if !crate::post_image::valid_name(stored) || !is_file(stored) {
            return None;
        }
        let info = inspect(&dir.join(stored), display_name(stored)).ok()?;
        let progress = Progress::default();
        progress.copied.store(info.size, Ordering::SeqCst);
        progress.found().info = Some(info);
        progress.state.store(State::Ready as u8, Ordering::SeqCst);
        Some(Self {
            dir: dir.to_path_buf(),
            stored: stored.to_owned(),
            progress: Arc::new(progress),
        })
    }

    /// もう置き場にある、送る前のファイルを、今添えたときと同じ形で開きます（依頼に中身を添えられる画像なら、中身も読む。
    /// [`Self::take_image`]）。スマホから届いた物に使います。無ければ `None`。中身を読むので、裏の糸で呼びます。
    pub(crate) fn reopened(dir: &Path, stored: &str) -> Option<Self> {
        let file = Self::stored(dir, stored)?;
        let inline = file
            .info()
            .is_some_and(|info| info.kind == Kind::Image && attachment::fits(info.size));
        if inline {
            let data = std::fs::read(file.path()).ok()?;
            let image = attachment::Image::from_data(file.name().to_owned(), data).ok();
            file.progress.found().image = image;
        }
        Some(file)
    }

    /// 写している途中の形（裏の糸は動かさない。画面の写しと試しに使う）。
    #[cfg(test)]
    pub(crate) fn halfway(name: &str, info: Info, copied: u64) -> Self {
        let progress = Progress::default();
        progress.copied.store(copied, Ordering::SeqCst);
        progress.found().info = Some(info);
        Self {
            dir: PathBuf::new(),
            stored: stored_name(DRAFT_HEAD, name),
            progress: Arc::new(progress),
        }
    }

    /// 見分けた中身（まだ見分けていなければ `None`）。
    pub(crate) fn info(&self) -> Option<Info> {
        self.progress.found().info
    }

    /// 依頼に中身を添えられる画像だったなら、その中身を取り出します（1 度だけ）。
    pub(crate) fn take_image(&self) -> Option<attachment::Image> {
        self.progress.found().image.take()
    }

    /// [`Self::take_image`] と同じ中身を、取り出さずに複製します（入力欄とコアが同じ物を持つので、どちらからも使える）。
    pub(crate) fn image(&self) -> Option<attachment::Image> {
        self.progress.found().image.clone()
    }

    pub(crate) fn name(&self) -> &str {
        display_name(&self.stored)
    }

    /// 置き場の名前。
    pub(crate) fn stored_name(&self) -> &str {
        &self.stored
    }

    fn path(&self) -> PathBuf {
        self.dir.join(&self.stored)
    }

    pub(crate) fn state(&self) -> State {
        match self.progress.state.load(Ordering::SeqCst) {
            state if state == State::Ready as u8 => State::Ready,
            state if state == State::Failed as u8 => State::Failed,
            _ => State::Copying,
        }
    }

    /// 写し終えた割合（0〜1）。
    pub(crate) fn share(&self) -> f32 {
        match self.info() {
            None => 0.0,
            Some(info) if info.size == 0 => 1.0,
            Some(info) => {
                (self.progress.copied.load(Ordering::SeqCst) as f64 / info.size as f64) as f32
            }
        }
    }

    /// 写せなかったわけ（画面の言語の文）。
    pub(crate) fn error(&self) -> String {
        self.progress
            .found()
            .problem
            .as_ref()
            .map(Problem::to_string)
            .unwrap_or_default()
    }

    /// 外した・捨てたとき、写しを消します（写している途中なら止める）。送って名前を変えた物は、もう無いので何も起きません。
    pub(crate) fn discard(&self) {
        self.progress.cancelled.store(true, Ordering::SeqCst);
        if self.state() == State::Ready {
            let _ = std::fs::remove_file(self.path());
        }
    }
}

/// 送る前のファイルとして、中身をその場で置き、置き場の名前を返します（スマホから届いた物。待たせてよい糸で呼ぶ）。
pub(crate) fn store_bytes(dir: &Path, name: &str, data: &[u8]) -> Result<String, Problem> {
    let stored = stored_name(DRAFT_HEAD, name);
    let (size, path) = (data.len() as u64, dir.join(&stored));
    write_new(data, size, &path, &Progress::default(), &|| {})?;
    Ok(stored)
}

/// 頭で見分けて、依頼に中身を添えられる画像なら読み、ほかは置き場の `path` に写します（裏の糸）。
fn keep(
    mut from: impl Read,
    size: u64,
    name: &str,
    path: Option<&Path>,
    progress: &Progress,
    wake: &impl Fn(),
) -> Result<(), Problem> {
    let (info, head) = read_head(&mut from, size, name)?;
    progress.found().info = Some(info);
    wake();
    let from = head.as_slice().chain(from);
    if info.kind == Kind::Image && attachment::fits(size) {
        let mut data = Vec::new();
        from.take(size).read_to_end(&mut data)?;
        let image = attachment::Image::from_data(name.to_owned(), data).map_err(Problem::Image)?;
        progress.found().image = Some(image);
        return Ok(());
    }
    write_new(from, size, path.ok_or(Problem::NoStore)?, progress, wake)
}

/// 書きかけの写しの場所。
fn part_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(PART_SUFFIX);
    PathBuf::from(name)
}

/// 新しいファイルに写します。もうある名前（シンボリックリンクも）には書きません。書きかけは別の名前に置き、写し終えたら
/// 名前を変えます。途中で失敗したら、書きかけを消します。
fn write_new(
    mut from: impl Read,
    size: u64,
    path: &Path,
    progress: &Progress,
    wake: &impl Fn(),
) -> Result<(), Problem> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.symlink_metadata().is_ok() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    let part = part_path(path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut to = options.open(&part)?;
    let result = (|| -> Result<(), Problem> {
        let mut buffer = vec![0; CHUNK_BYTES];
        let (mut copied, mut shown) = (0u64, 0u64);
        // 写している間に書き足されるファイル（ログなど）でも終わるよう、始めたときの大きさまで写す。
        while copied < size {
            if progress.cancelled.load(Ordering::SeqCst) {
                return Err(Problem::Removed);
            }
            let want = usize::try_from(size - copied).map_or(CHUNK_BYTES, |n| n.min(CHUNK_BYTES));
            let read = match from.read(&mut buffer[..want]) {
                Ok(0) => return Err(Problem::Shortened),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            to.write_all(&buffer[..read])?;
            copied += read as u64;
            progress.copied.store(copied, Ordering::SeqCst);
            // 描き直しは、割合（%）が変わったときだけ頼む。
            let percent = (u128::from(copied) * 100 / u128::from(size)) as u64;
            if percent != shown {
                shown = percent;
                wake();
            }
        }
        to.flush()?;
        read_only(&part)?;
        std::fs::rename(&part, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// 持ち主が読むだけにします（書けない・動かせない）。
fn read_only(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400))
    }
    #[cfg(not(unix))]
    {
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(path, permissions)
    }
}

/// 送る・予約する・取り消して戻すとき、置き場の名前の頭を `head` に変えます。新しい名前を返します。
pub(crate) fn rename(dir: &Path, stored: &str, head: &str) -> io::Result<String> {
    if !crate::post_image::valid_name(stored) || !is_file(stored) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let renamed = stored_name(head, display_name(stored));
    std::fs::rename(dir.join(stored), dir.join(&renamed))?;
    Ok(renamed)
}

/// 置き場の写し `stored`（受け箱の画像の写しも）を残したまま、送る前のファイル（名前は `name`）としても指せるようにします。中身は
/// 変えない物なので、同じ実体を指します（大きくても待たせない。できない所では写す）。新しい名前を返します。
pub(crate) fn copy_as_draft(dir: &Path, stored: &str, name: &str) -> io::Result<String> {
    if !crate::post_image::valid_name(stored) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let copy = stored_name(DRAFT_HEAD, name);
    let (from, to) = (dir.join(stored), dir.join(&copy));
    std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ()))?;
    Ok(copy)
}

/// 中身を持っている画像を、エージェントとの会話の添付として置き場に書きます。返すのは置き場の名前と、書けたか（書けなくても
/// 名前は返す。無い名前として扱える）。
pub(crate) fn keep_image(
    dir: Option<&Path>,
    image: &attachment::Image,
) -> (String, Result<(), Problem>) {
    let name = stored_name(CHAT_HEAD, &image.name);
    let written = dir.ok_or(Problem::NoStore).and_then(|dir| {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(&name);
        std::fs::write(&path, &image.data)?;
        Ok(read_only(&path)?)
    });
    (name, written)
}

/// 選んだ場所へ書き出します（「保存」）。隣に書いてから入れ替えるので、途中で失敗しても前のファイルが残ります。
pub(crate) fn save_to(from: &Path, to: &Path) -> io::Result<()> {
    let folder = to
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let part = folder.join(format!(".{}.tanacode-part", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut source = File::open(from)?;
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        io::copy(&mut source, &mut target)?;
        std::fs::rename(&part, to)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// エージェントに渡す、投稿に付いたファイルのパスの行（JSON の文字列。名前の中の改行で行が分かれない）。
pub(crate) fn path_lines(paths: &[PathBuf]) -> String {
    let lines: Vec<String> = paths
        .iter()
        .map(|path| serde_json::json!({ "path": path.to_string_lossy() }).to_string())
        .collect();
    lines.join("\n")
}

/// エージェントに渡す、添えたファイルの文の行（`path`・`name`・`type`・`size` を JSON で。名前の中の `"` などで行の形が
/// 崩れない）。`names` のうち、この仕組みで写したファイルだけ。無ければ `None`。
pub(crate) fn lines_for_agent(dir: &Path, names: &[String]) -> Option<String> {
    let lines: Vec<String> = names
        .iter()
        .filter(|name| is_file(name))
        .map(|name| line_for_agent(dir, name))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// 置き場の物 1 つの、エージェントに渡す行（`lines_for_agent`。依頼に中身を添え切れなかった画像も、この形で場所を渡す）。
pub(crate) fn line_for_agent(dir: &Path, name: &str) -> String {
    // 作業フォルダの外なので、絶対パスで渡す。
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let path = dir.join(name);
    let shown = display_name(name);
    let mut line = serde_json::json!({ "path": path.to_string_lossy(), "name": shown });
    if let Ok(info) = inspect(&path, shown) {
        line["type"] = info.kind.id().into();
        line["size"] = info.size.into();
    }
    line.to_string()
}

/// ファイルの大きさ（画像の帯）。1024 で区切り、KB 以上は小数 1 桁、1 KB 未満は B で。
pub(crate) fn file_size_text(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KB.powi(3) {
        format!("{:.1} GB", value / KB.powi(3))
    } else if value >= KB.powi(2) {
        format!("{:.1} MB", value / KB.powi(2))
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 写し終えるのを待つ上限。裏の糸が止まった・知らせを忘れたときに、終わらない試しにしないため（ふつうは一瞬で終わる。
    /// 重い機械でも届かない長さにする）。
    pub(crate) const COPY_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

    #[test]
    fn 既定のアプリで開くのは_開いても動かないと分かっている物だけ() {
        let dir = tempfile::tempdir().unwrap();
        let mp4: &[u8] = b"\0\0\0\x18ftypmp42rest";
        let cases: &[(&str, &[u8], bool)] = &[
            ("画面.mp4", mp4, true),
            ("音.MP3", b"ID3rest", true),
            ("まとめ.xlsx", b"PK\x03\x04rest", true),
            // 名前だけを変えたプログラム
            ("偽物.mp4", b"#!/bin/sh\ntouch ran\n", false),
            ("偽物.png", b"\xcf\xfa\xed\xferest", false),
            ("run.command", b"touch ran\n", false),
            // 内容が動画でも、開くとターミナルが実行する名前
            ("動画.command", mp4, false),
            ("設定.terminal", b"<plist/>", false),
            ("setup.pkg", b"xar!rest", false),
            ("app.jar", b"PK\x03\x04rest", false),
            ("page.html", b"<html></html>", false),
            // マクロを含められる文書と、開くと内容を展開する書庫
            ("前.doc", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1rest", false),
            ("前.xls", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1rest", false),
            ("前.ppt", b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1rest", false),
            ("表.docm", b"PK\x03\x04rest", false),
            ("表.xlsm", b"PK\x03\x04rest", false),
            ("表.pptm", b"PK\x03\x04rest", false),
            ("表.odt", b"PK\x03\x04rest", false),
            ("表.ods", b"PK\x03\x04rest", false),
            ("まとめ.zip", b"PK\x03\x04rest", false),
            ("まとめ.tar.gz", b"\x1f\x8brest", false),
            ("tool", b"\xcf\xfa\xed\xferest", false),
        ];
        for (name, data, open) in cases {
            let path = dir.path().join(name);
            std::fs::write(&path, data).unwrap();
            assert_eq!(opens_in_default_app(&path), *open, "{name}");
        }
        assert!(!opens_in_default_app(&dir.path().join("無い.mp4")));
        // フォルダ（アプリや書類のパッケージ）は開かない。
        std::fs::create_dir(dir.path().join("本.pages")).unwrap();
        assert!(!opens_in_default_app(&dir.path().join("本.pages")));
    }

    /// 写し終わる（か、失敗する）のを、知らせで待つ。
    fn copy(dir: &Path, name: &str, source: Source) -> Copying {
        let (tx, rx) = std::sync::mpsc::channel();
        let copying = Copying::start(Some(dir), name, source, move || {
            let _ = tx.send(());
        })
        .unwrap();
        settle(&copying, &rx);
        copying
    }

    fn settle(copying: &Copying, woken: &std::sync::mpsc::Receiver<()>) {
        while copying.state() == State::Copying {
            woken
                .recv_timeout(COPY_LIMIT)
                .expect("写し終えた知らせが来ない");
        }
    }

    /// 渡した分だけを返し、次を渡すまで待つ口。
    struct Gate(std::sync::mpsc::Receiver<Vec<u8>>, Vec<u8>);

    impl Read for Gate {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.1.is_empty() {
                self.1 = self.0.recv().unwrap_or_default();
            }
            let count = self.1.len().min(buffer.len());
            buffer[..count].copy_from_slice(&self.1[..count]);
            self.1.drain(..count);
            Ok(count)
        }
    }

    #[test]
    fn 写している途中で外すと_止めて書きかけも残さない() {
        let store = tempfile::tempdir().unwrap();
        let (more, gate) = std::sync::mpsc::channel();
        let (tx, woken) = std::sync::mpsc::channel();
        let size = (HEAD_BYTES + CHUNK_BYTES * 4) as u64;
        let copying = Copying::start(
            Some(store.path()),
            "movie.bin",
            Source::Reader(Box::new(Gate(gate, Vec::new())), size),
            move || {
                let _ = tx.send(());
            },
        )
        .unwrap();
        // 頭と 1 回分を渡し、進んだ知らせを待つ
        more.send(vec![1; HEAD_BYTES]).unwrap();
        more.send(vec![1; CHUNK_BYTES]).unwrap();
        while copying.share() == 0.0 {
            woken
                .recv_timeout(COPY_LIMIT)
                .expect("進んだ知らせが来ない");
        }
        assert_eq!(copying.state(), State::Copying);
        // 途中の物は、写し終えた名前では置き場に無い
        assert!(!copying.path().exists());
        assert!(part_path(&copying.path()).exists());
        assert!(Copying::stored(store.path(), copying.stored_name()).is_none());
        copying.discard();
        // 写す糸が先に止まっていれば受け口はもう無いので、届かなくてもよい
        let _ = more.send(vec![1; CHUNK_BYTES]);
        settle(&copying, &woken);
        assert_eq!(copying.state(), State::Failed);
        assert_eq!(std::fs::read_dir(store.path()).unwrap().count(), 0);
        // 写し終えたあとに外しても、写しは残らない
        let done = copy(store.path(), "a.bin", Source::Bytes(vec![0; 3]));
        assert_eq!(done.state(), State::Ready);
        done.discard();
        assert_eq!(std::fs::read_dir(store.path()).unwrap().count(), 0);
    }

    #[test]
    fn 依頼に中身を添えられる画像は_写さずに中身を読む() {
        let store = tempfile::tempdir().unwrap();
        let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
        let small = copy(store.path(), "a.dat", Source::Bytes(png.clone()));
        let image = small.take_image().unwrap();
        assert_eq!((image.name.as_str(), &image.data), ("a.dat", &png));
        assert_eq!(small.info().unwrap().kind, Kind::Image);
        assert_eq!(std::fs::read_dir(store.path()).unwrap().count(), 0);
        let mut big = png;
        big.resize(attachment::MAX_BYTES as usize, 0);
        let big = copy(store.path(), "a.png", Source::Bytes(big));
        assert!(big.take_image().is_none());
        assert_eq!(std::fs::read_dir(store.path()).unwrap().count(), 1);
    }

    #[test]
    fn 種類は中身で見分け_名前だけでは決めない() {
        let kind = |head: &[u8], name: &str| kind_of(head, name).0;
        assert_eq!(kind(b"\x89PNG\r\n\x1a\nrest", "a.txt"), Kind::Image);
        assert_eq!(kind(b"%PDF-1.7", "a"), Kind::Pdf);
        assert_eq!(kind(b"hello", "a.pdf"), Kind::Text);
        assert_eq!(kind(b"hello", "a.png"), Kind::Text);
        assert_eq!(kind(b"fn main() {}", "a.rs"), Kind::Code);
        assert_eq!(kind(b"PK\x03\x04", "a.xlsx"), Kind::Table);
        assert_eq!(kind(b"PK\x03\x04", "a.zip"), Kind::Archive);
        assert_eq!(kind(b"a,b\n", "a.xlsx"), Kind::Text);
        assert_eq!(kind(b"a,b\n", "a.csv"), Kind::Table);
        assert_eq!(kind(b"#!/bin/sh\n", "a.txt"), Kind::Program);
        assert_eq!(kind(b"\xcf\xfa\xed\xfe\0", "a.txt"), Kind::Program);
        assert_eq!(kind(b"\0\x01\x02", "a.md"), Kind::Other);
        assert_eq!(kind(b"\0\0\0\x18ftypheic", "a.heic"), Kind::Picture);
        assert_eq!(kind(b"\0\0\0\x18ftypisom", "a.mp4"), Kind::Video);
        assert_eq!(kind_of(b"", "empty"), (Kind::Text, true));
        assert_eq!(kind_of("日本語".as_bytes(), "a.md"), (Kind::Text, true));
        // 頭を読んだ長さの所で字が切れても、文字として扱う
        let mut long = "あ".repeat(HEAD_BYTES).into_bytes();
        long.truncate(HEAD_BYTES);
        assert!(kind_of(&long, "a.txt").1);
        assert!(!kind_of(b"\x82\xa0", "sjis.txt").1);
        for kind in Kind::ALL {
            assert!(crate::locale::known_key(kind.label_key()).is_some());
        }
    }

    #[test]
    fn 危ない名前と長い名前は_置き場の中の_1_つの名前になる() {
        for name in [
            "../../etc/passwd",
            "..",
            ".",
            "",
            "a/b\\c",
            "改\n行\r\0.txt",
            "cod\u{202e}gpj.exe",
            "~/.ssh/id_rsa",
            &"あ".repeat(300),
            &format!("{}.csv", "長".repeat(200)),
        ] {
            let stored = stored_name(DRAFT_HEAD, name);
            assert!(crate::post_image::valid_name(&stored), "{name:?}");
            assert!(is_file(&stored));
            assert!(stored.len() <= 255);
            assert_eq!(Path::new(&stored).components().count(), 1);
            assert_eq!(display_name(&stored), clean_name(name));
        }
        assert!(clean_name(&format!("{}.csv", "長".repeat(200))).ends_with("….csv"));
        assert_eq!(clean_name("a~b.txt"), "a~b.txt");
        assert_ne!(stored_name("post", "a.txt"), stored_name("post", "a.txt"));
        assert!(!is_file("post-1-1.png"));
    }

    #[test]
    fn 写したファイルは元を消しても残り_読むだけになり_名前を変えて送れる() {
        let from = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        // 1 回に写す量より大きい中身
        let data = vec![7u8; CHUNK_BYTES + 10];
        let source = from.path().join("tool.sh");
        std::fs::write(&source, &data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let copying = copy(store.path(), "tool.sh", Source::Path(source.clone()));
        assert_eq!(copying.state(), State::Ready, "{}", copying.error());
        assert_eq!(copying.share(), 1.0);
        std::fs::remove_file(source).unwrap();
        let sent = rename(store.path(), copying.stored_name(), "post").unwrap();
        assert!(sent.starts_with("post-") && display_name(&sent) == "tool.sh");
        let path = store.path().join(&sent);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o400);
        }
        // 送ったあとに片付けても、送った物は消えない
        copying.discard();
        assert!(path.exists());
        // 「保存」は、選んだ場所のファイルを入れ替え、書けるファイルにする
        let saved = from.path().join("saved.sh");
        std::fs::write(&saved, "old").unwrap();
        save_to(&path, &saved).unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), data);
        std::fs::write(&saved, "again").unwrap();
        assert_eq!(std::fs::read_dir(from.path()).unwrap().count(), 1);
    }

    #[test]
    fn 読めない元と短くなった元は_わけを持って失敗し_書きかけを残さない() {
        let store = tempfile::tempdir().unwrap();
        let gone = copy(
            store.path(),
            "gone.bin",
            Source::Path(store.path().join("nothing")),
        );
        assert_eq!(gone.state(), State::Failed);
        assert!(!gone.error().is_empty());
        let short = copy(
            store.path(),
            "short.bin",
            Source::Reader(Box::new([1u8; 3].as_slice()), 10),
        );
        assert_eq!(short.state(), State::Failed);
        assert_eq!(
            short.error(),
            crate::locale::text("attach_problem_shortened")
        );
        assert_eq!(std::fs::read_dir(store.path()).unwrap().count(), 0);
        // フォルダはファイルとして見分けない
        assert!(matches!(inspect(store.path(), "x"), Err(Problem::NotFile)));
    }

    #[cfg(unix)]
    #[test]
    fn 名前付きパイプは_相手を待たずに断る() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: 終わりに NUL のあるパスを渡すだけ。
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(matches!(inspect(&pipe, "pipe"), Err(Problem::NotFile)));
    }

    #[test]
    fn わけの文は_ja_と_en_の両方にある() {
        for problem in [
            Problem::NotFile,
            Problem::Shortened,
            Problem::Removed,
            Problem::NoStore,
        ] {
            // 文言が無ければ、鍵がそのまま出る
            assert!(!problem.to_string().contains('_'), "{problem:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn もうある名前やシンボリックリンクには書かない() {
        let store = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        let link = store.path().join("draft-x~a.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // 書きかけの名前が、もう外を指すリンクでも同じ
        let other = store.path().join("draft-y~a.txt");
        std::os::unix::fs::symlink(&target, part_path(&other)).unwrap();
        let progress = Progress::default();
        for path in [&link, &other] {
            assert!(write_new(b"abc".as_slice(), 3, path, &progress, &|| {}).is_err());
        }
        assert!(!target.exists());
    }

    #[test]
    fn 置き場の中は_見られる添付のほかは確かめ_置き場の外は今までどおり() {
        let data = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(data.path()).unwrap();
        let dir = crate::post_image::dir_in(&root);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        // 記録（データベース）が無い: 置き場の物はどれも確かめる
        let access = Access::of(&dir, "a");
        std::fs::write(dir.join("post-1~a.csv"), "x").unwrap();
        assert_eq!(
            access.reach(&dir.join("post-1~a.csv"), false),
            Reach::Guarded
        );
        assert_eq!(access.reach(&dir, false), Reach::Guarded);
        assert_eq!(access.reach(&dir.join("sub"), true), Reach::Guarded);
        assert_eq!(access.reach(&root, false), Reach::Outside);
        // 置き場より上から探すと、置き場の中も読む
        assert_eq!(access.reach(&root, true), Reach::Guarded);
        assert_eq!(access.reach(&root.join("other"), true), Reach::Outside);
        // まだ無いパスは、ある所までの親で見る
        assert_eq!(access.reach(&dir.join("no/such"), false), Reach::Guarded);
        assert_eq!(access.reach(&root.join("no/such"), false), Reach::Outside);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn 置き場は_データのボリュームの書き方で指しても見分ける() {
        let data = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(data.path()).unwrap();
        let dir = crate::post_image::dir_in(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let access = Access::of(&dir, "a");
        let other = |path: &Path| Path::new(DATA_VOLUME).join(path.strip_prefix("/").unwrap());
        // 一時フォルダが別のボリュームにあるなら、この書き方は無い
        if entry_id(&other(&dir)) != entry_id(&dir) {
            return;
        }
        std::fs::write(dir.join("post-1~a.csv"), "x").unwrap();
        for path in [
            other(&dir),
            other(&dir.join("post-1~a.csv")),
            other(&dir.join("none")),
        ] {
            assert_eq!(access.reach(&path, false), Reach::Guarded, "{path:?}");
        }
        // 上から探す: 別の書き方の親も、データのボリュームの親も
        for path in [&other(&root), Path::new(DATA_VOLUME), Path::new("/System")] {
            assert_eq!(access.reach(path, true), Reach::Guarded, "{path:?}");
            assert_eq!(access.reach(path, false), Reach::Outside, "{path:?}");
        }
        assert_eq!(access.reach(&other(&root.join("x")), true), Reach::Outside);
    }

    #[test]
    fn エージェントに渡す行は_名前の字で崩れない() {
        let store = tempfile::tempdir().unwrap();
        let name = "post-1~say \"hi\".csv".to_owned();
        std::fs::write(store.path().join(&name), "a,b\n").unwrap();
        let lines = lines_for_agent(store.path(), &["post-1-1.png".to_owned(), name]).unwrap();
        let value: serde_json::Value = serde_json::from_str(&lines).unwrap();
        assert_eq!(value["name"], "say \"hi\".csv");
        assert_eq!(value["type"], "table");
        assert_eq!(value["size"], 4);
        assert!(Path::new(value["path"].as_str().unwrap()).is_absolute());
        assert_eq!(
            lines_for_agent(store.path(), &["post-1-1.png".to_owned()]),
            None
        );
    }
}
