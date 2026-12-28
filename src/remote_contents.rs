//! 遠隔操作のスマホの画面から頼まれた中身（ファイル）を作る係。
//!
//! スマホは `{"type":"call","id":数,"kind":"…",…}` で頼み、待ち受けは `{"type":"reply","id":数,"ok":…}` で返します
//! （tanacode の頼みと返事と同じ形）。決めたこと:
//! - 本人確認を通ったスマホは、Mac の前にいる本人と同じに扱う（tanacode と同じ）。ファイルの扱いは Mac の
//!   エクスプローラーとエディタと同じ決め（`.git` を出さない・2,000 件まで・文字は 2 MB まで・保存の前に衝突を見る）で、
//!   スマホのための新しい線は引かない
//! - パスは、開いている会話のエージェントの作業フォルダからの相対パスか、絶対パス。相対パスで `..` をたどって作業フォルダの
//!   外に出るものだけを断り、絶対パスはそのまま通す（tanacode の `workspace.ts` の `resolve` と同じ。リンクは解かない）
//! - ファイルやフォルダを作る・名前を変える・ゴミ箱に入れるのは、tanacode の `createEntry`・`renameEntry`・`trashEntry` と
//!   同じく、作業フォルダの中（リンクを解いた場所で確かめる）だけ。名前の決めと上書きしないことは Mac のエクスプローラーと同じ。
//!   ゴミ箱は本当には消さず、OS のゴミ箱に入れる（Mac と同じ `trash`）
//! - 画像は、tanacode と同じく 10 MB まで、data URL にする中身（base64）で返す。どれを画像とみなすかと MIME は
//!   `image_view::IMAGE_TYPES`（Mac の画像のタブと同じ一覧）
//! - 開いているファイルやフォルダが変わったことは、待ち受けが見張って知らせる（`Stamp`。tanacode の WatchOpenFiles に当たる）
//! - 中身は Mac の画面のループを通さず、待ち受けの糸から作る（ファイルを読むのを画面が待たない）
//! - 失敗の理由は id で返し、スマホの画面がロケールの文に直す

use crate::{editor, explorer, image_view, pdf_view};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

/// 頼みで受けるパスの長さの上限（バイト）。
const MAX_PATH: usize = 4_096;
/// 中身の版（衝突を見る印）にする、SHA-256 の先頭のバイト数。
const VERSION_BYTES: usize = 16;
/// スマホに送る画像の大きさの上限（tanacode の `MAX_IMAGE_BYTES` と同じ）。base64 にすると 4/3 倍になる。
pub(crate) const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// 頼みの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallKind {
    /// フォルダの中身。
    ListDir,
    /// ファイルを読む。
    ReadFile,
    /// ファイルを書く。
    WriteFile,
    /// フォルダの中にファイルかフォルダを作る。
    CreateEntry,
    /// 名前を変える（同じフォルダの中で）。
    RenameEntry,
    /// ゴミ箱に入れる。
    TrashEntry,
}

impl CallKind {
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "list_dir" => Some(Self::ListDir),
            "read_file" => Some(Self::ReadFile),
            "write_file" => Some(Self::WriteFile),
            "create_entry" => Some(Self::CreateEntry),
            "rename_entry" => Some(Self::RenameEntry),
            "trash_entry" => Some(Self::TrashEntry),
            _ => None,
        }
    }
}

/// 理由の種類と id と一覧（`ALL`）を、1 つの並びから作ります（種類を足すと一覧にも入り、スマホの文言のテストが見る）。
macro_rules! failures {
    ($($(#[doc = $doc:literal])* $name:ident => $id:literal,)*) => {
        /// 頼みに応えられなかった理由。
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Failure {
            $($(#[doc = $doc])* $name,)*
        }

        impl Failure {
            /// どの理由も（スマホの画面の文言がそろっているかを、テストで確かめるのに使う）。
            #[cfg(test)]
            pub(crate) const ALL: &'static [Self] = &[$(Self::$name,)*];

            pub(crate) fn id(self) -> &'static str {
                match self {
                    $(Self::$name => $id,)*
                }
            }
        }
    };
}

failures! {
    /// 頼みの形が違う。
    BadRequest => "bad_request",
    /// その会話に作業フォルダが無い（会話が無い・アーカイブした、を含む）。
    NoWorkspace => "no_workspace",
    /// 相対パスで作業フォルダの外に出た。
    Outside => "outside",
    /// 無い。
    NotFound => "not_found",
    /// フォルダを頼んだのにファイル、またはその逆。
    WrongKind => "wrong_kind",
    /// 書く中身が大きすぎる。
    TooLarge => "too_large",
    /// 名前が空か、区切りを含むなど名前に使えない。
    BadName => "bad_name",
    /// 同じ名前のものがもうある。
    Exists => "exists",
    /// 開いたあとに、ディスクのほうが変わっていた。
    Conflict => "conflict",
    /// 読み書きに失敗した。
    Failed => "failed",
    /// git が失敗した（返事の `detail` に git の文か、Mac の画面と同じ理由の文を入れる）。
    Git => "git",
    /// 同時に動いている頼みが多すぎる（少し待ってから頼み直す）。
    Busy => "busy",
}

impl Failure {
    fn of_io(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::NotFound,
            _ => Self::Failed,
        }
    }
}

/// 文字のファイルの改行の形。スマホの画面の欄（textarea）は、どの改行（CRLF・CR だけ）も LF に直すので、
/// 読んだときに多い方の形を返事に入れ、書くときにその形にそろえます（形が混ざったファイルは、多い方の 1 つの形になる。
/// エディタの Monaco も 1 つの形にそろえるのと近い）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LineEnding {
    #[default]
    Lf,
    Crlf,
    /// CR だけ（古い Mac の形）。
    Cr,
}

impl LineEnding {
    fn id(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::Crlf => "crlf",
            Self::Cr => "cr",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "lf" => Some(Self::Lf),
            "crlf" => Some(Self::Crlf),
            "cr" => Some(Self::Cr),
            _ => None,
        }
    }

    /// 中身の改行の形。いちばん多い形で、同じ数なら LF、次に CRLF を選びます（改行が無ければ LF）。
    fn of(text: &str) -> Self {
        let crlf = text.matches("\r\n").count();
        let lf = text.matches('\n').count() - crlf;
        let cr = text.matches('\r').count() - crlf;
        if lf >= crlf && lf >= cr {
            Self::Lf
        } else if crlf >= cr {
            Self::Crlf
        } else {
            Self::Cr
        }
    }

    /// 書く中身のどの改行も、この形にそろえます。
    fn apply(self, text: &str) -> String {
        let lf = text.replace("\r\n", "\n").replace('\r', "\n");
        match self {
            Self::Lf => lf,
            Self::Crlf => lf.replace('\n', "\r\n"),
            Self::Cr => lf.replace('\n', "\r"),
        }
    }
}

/// スマホからの 1 つの頼み。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Call {
    pub kind: CallKind,
    /// 開いている会話のエージェントの鍵（どの作業フォルダかを決める）。
    pub agent: String,
    /// 作業フォルダからの相対パス（空なら作業フォルダそのもの）か、絶対パス。
    pub path: String,
    /// 書く中身（`WriteFile` だけ）。
    pub text: Option<String>,
    /// 読んだときの版（`WriteFile` だけ）。`None` なら、ディスクの中身に関わらず書く（上書き）。
    pub base: Option<String>,
    /// 書くときに戻す改行の形（`WriteFile` だけ。読んだときの返事の `eol`）。
    pub eol: LineEnding,
    /// 作る・変えたあとの名前（`CreateEntry`・`RenameEntry` だけ）。
    pub name: Option<String>,
    /// フォルダを作る（`CreateEntry` だけ。偽ならファイル）。
    pub folder: bool,
}

/// スマホがディスクに起こした変化（Mac のエディタとエクスプローラーに伝える）。パスはどれも絶対パス。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// ファイルを書いた。
    Wrote(PathBuf),
    /// ファイルかフォルダを作った。
    Created(PathBuf),
    /// 名前を変えた。
    Renamed { from: PathBuf, to: PathBuf },
    /// ゴミ箱に入れた。
    Trashed(PathBuf),
    /// git の操作（破棄・プル・ブランチの切り替えなど）で、作業ツリーが変わったかもしれない。
    Git,
}

impl Change {
    /// 変えたファイルかフォルダ。`Git` は、どのフォルダの物か分からないので `None`。
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Wrote(path)
            | Self::Created(path)
            | Self::Renamed { from: path, .. }
            | Self::Trashed(path) => Some(path),
            Self::Git => None,
        }
    }
}

/// 頼みが済んだ結果。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Done {
    pub value: Value,
    /// ディスクを変えたなら、その変化。
    pub change: Option<Change>,
}

impl Done {
    fn read(value: Value) -> Self {
        Self {
            value,
            change: None,
        }
    }
}

/// 頼みの番号（返事に付けて返す）。
pub(crate) fn call_id(message: &Value) -> Option<u64> {
    message["id"].as_u64()
}

/// 伝文を頼みにします。
pub(crate) fn parse_call(message: &Value) -> Result<Call, Failure> {
    let text = |key: &str| message[key].as_str().map(str::to_owned);
    let kind = message["kind"]
        .as_str()
        .and_then(CallKind::from_id)
        .ok_or(Failure::BadRequest)?;
    let agent = text("agent")
        .filter(|agent| !agent.is_empty() && agent.len() <= crate::remote_app::MAX_AGENT_KEY)
        .ok_or(Failure::BadRequest)?;
    let path = text("path")
        .filter(|path| path.len() <= MAX_PATH)
        .ok_or(Failure::BadRequest)?;
    let name = match kind {
        CallKind::CreateEntry | CallKind::RenameEntry => Some(
            text("name")
                .filter(|name| name.len() <= MAX_PATH)
                .ok_or(Failure::BadRequest)?,
        ),
        _ => None,
    };
    let folder = match (kind, &message["dir"]) {
        (CallKind::CreateEntry, Value::Bool(folder)) => *folder,
        (CallKind::CreateEntry, _) => return Err(Failure::BadRequest),
        _ => false,
    };
    let (text, base, eol) = match kind {
        CallKind::WriteFile => {
            let body = text("text").ok_or(Failure::BadRequest)?;
            let base = match &message["base"] {
                Value::Null => None,
                Value::String(base) => Some(base.clone()),
                _ => return Err(Failure::BadRequest),
            };
            let eol = match &message["eol"] {
                Value::Null => LineEnding::default(),
                Value::String(eol) => LineEnding::from_id(eol).ok_or(Failure::BadRequest)?,
                _ => return Err(Failure::BadRequest),
            };
            (Some(body), base, eol)
        }
        _ => (None, None, LineEnding::default()),
    };
    Ok(Call {
        kind,
        agent,
        path,
        text,
        base,
        eol,
        name,
        folder,
    })
}

/// 返事の伝文。
pub(crate) fn reply(id: u64, result: &Result<Done, Failure>) -> String {
    match result {
        Ok(done) => reply_ok(id, &done.value),
        Err(failure) => reply_error(id, *failure, None),
    }
}

/// うまくいった返事の伝文。
pub(crate) fn reply_ok(id: u64, value: &Value) -> String {
    json!({ "type": "reply", "id": id, "ok": true, "value": value }).to_string()
}

/// 断った返事の伝文（`detail` は、スマホにそのまま出す文。git の失敗の文など）。
pub(crate) fn reply_error(id: u64, failure: Failure, detail: Option<&str>) -> String {
    let mut message = json!({ "type": "reply", "id": id, "ok": false, "error": failure.id() });
    if let Some(detail) = detail {
        message["detail"] = json!(detail);
    }
    message.to_string()
}

/// 会話のエージェントの作業フォルダと、追加したフォルダ（`AgentEnv::added_folders`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub root: PathBuf,
    pub added: Vec<PathBuf>,
}

impl Workspace {
    /// 追加したフォルダの無い作業フォルダ（テストで使う）。
    #[cfg(test)]
    pub(crate) fn at(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            added: Vec::new(),
        }
    }
}

/// 頼みの `root`（2 つ目以降の作業フォルダの絶対パス。無ければ null）を基にした作業フォルダにします。追加したフォルダに無い
/// 場所は断ります。
pub(crate) fn rooted(
    workspace: Option<Workspace>,
    root: &Value,
) -> Result<Option<Workspace>, Failure> {
    let wanted = match root {
        Value::Null => return Ok(workspace),
        Value::String(path) => Path::new(path),
        _ => return Err(Failure::BadRequest),
    };
    let mut workspace = workspace.ok_or(Failure::NoWorkspace)?;
    let mut added = workspace.added.iter_mut();
    let found = added.find(|folder| *folder == wanted);
    std::mem::swap(found.ok_or(Failure::Outside)?, &mut workspace.root);
    Ok(Some(workspace))
}

/// 頼みに応えます（`workspace` は会話のエージェントの作業フォルダ）。ファイルを読み書きするので、待ち受けの糸の外で呼びます。
/// ゴミ箱は OS のゴミ箱（Mac の画面と同じ `trash`）。
pub(crate) fn run(workspace: Option<&Workspace>, call: &Call) -> Result<Done, Failure> {
    run_with(workspace, call, &|path| {
        trash::delete(path).map_err(|error| error.to_string())
    })
}

/// `run` の、ゴミ箱に入れるやり方を選べるもの（テストで本物のゴミ箱を使わないため。tanacode も外から渡す）。
pub(crate) fn run_with(
    workspace: Option<&Workspace>,
    call: &Call,
    trash: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Done, Failure> {
    let root = workspace.ok_or(Failure::NoWorkspace)?;
    let target = resolve(&root.root, &call.path)?;
    let name = call.name.as_deref().unwrap_or_default();
    match call.kind {
        CallKind::ListDir => list_dir(&target).map(|done| with_paths(done, root, &target)),
        CallKind::ReadFile => read_file(&target).map(|done| {
            let mut done = with_paths(done, root, &target);
            // 添えたファイルの写しは、元の名前で出し、読むだけ（「編集」を出さない）。
            if let Some(name) = crate::post_file::original_name(&target) {
                done.value["name"] = json!(name);
                done.value["readonly"] = json!(true);
            }
            done
        }),
        CallKind::WriteFile => write_file(
            &target,
            &call.eol.apply(call.text.as_deref().unwrap_or_default()),
            call.base.as_deref(),
        ),
        CallKind::CreateEntry => create_entry(root, &target, &call.path, name, call.folder),
        CallKind::RenameEntry => rename_entry(root, &target, &call.path, name),
        CallKind::TrashEntry => trash_entry(root, &target, trash),
    }
}

/// 開いているファイルやフォルダの様子（変わった時刻と大きさ）。見張っている物のこれが変われば、スマホに知らせます。
/// 無くなったら `None`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

impl Stamp {
    pub(crate) fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        }
    }
}

/// 見張る場所（読み書きと同じパスの決め）。
pub(crate) fn watch_target(workspace: Option<&Workspace>, path: &str) -> Result<PathBuf, Failure> {
    if path.len() > MAX_PATH {
        return Err(Failure::BadRequest);
    }
    resolve(&workspace.ok_or(Failure::NoWorkspace)?.root, path)
}

/// 頼まれたパスを、読み書きする場所に直します（tanacode の `workspace.ts` の `resolve` と同じ）。
/// 絶対パスはそのまま通します。相対パスは作業フォルダにつないで `.` と `..` を字の上で畳み、畳んだ結果が作業フォルダの
/// 外になるものだけを断ります（`../<作業フォルダの名前>/x` のように、いったん出て中に戻るものは通す）。リンクは解きません。
fn resolve(root: &Path, input: &str) -> Result<PathBuf, Failure> {
    if input.contains('\0') {
        return Err(Failure::BadRequest);
    }
    let input = Path::new(input);
    if input.is_absolute() {
        return Ok(input.to_path_buf());
    }
    let root = fold(root);
    let target = fold(&root.join(input));
    if target.starts_with(&root) {
        Ok(target)
    } else {
        Err(Failure::Outside)
    }
}

/// `.` と `..` を字の上で畳みます（根より上へは行かない。Node の `path.resolve` と同じ）。
fn fold(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(folded.components().next_back(), Some(Component::Normal(_))) {
                    folded.pop();
                }
            }
            other => folded.push(other),
        }
    }
    folded
}

/// リンクを解いた場所が、作業フォルダか追加したフォルダ（そのものか、その中）か（tanacode の `dirInside` と同じ）。
/// 確かめたあとも、扱うのは頼まれた形のパスのまま（Mac のエディタのタブと同じパスで知らせるため）。
fn real_inside(workspace: &Workspace, path: &Path) -> Result<(), Failure> {
    let real = std::fs::canonicalize(path).map_err(|error| Failure::of_io(&error))?;
    let inside = std::iter::once(&workspace.root)
        .chain(&workspace.added)
        .filter_map(|folder| std::fs::canonicalize(folder).ok())
        .any(|folder| real.starts_with(folder));
    if inside {
        Ok(())
    } else {
        Err(Failure::Outside)
    }
}

/// 名前を変える・ゴミ箱に入れる物（tanacode の `entryInside` と同じ）。入っているフォルダが作業フォルダかその中で、
/// 作業フォルダそのものは受けません。そのもの（最後の名前）のリンクは解きません（リンクを変えるときに、先を変えないため）。
fn entry_inside(workspace: &Workspace, target: &Path) -> Result<(), Failure> {
    if !matches!(target.components().next_back(), Some(Component::Normal(_))) {
        return Err(Failure::Outside);
    }
    let parent = target.parent().ok_or(Failure::Outside)?;
    real_inside(workspace, parent)?;
    target
        .symlink_metadata()
        .map_err(|error| Failure::of_io(&error))?;
    Ok(())
}

/// Mac のエクスプローラーの理由を、返事の理由にします。
pub(crate) fn of_entry(error: explorer::EntryError) -> Failure {
    match error {
        explorer::EntryError::NoName | explorer::EntryError::BadName(_) => Failure::BadName,
        explorer::EntryError::Exists(_) => Failure::Exists,
        explorer::EntryError::Io(_) => Failure::Failed,
    }
}

/// 頼まれたパスの文字のまま、名前をつなぎます（返事のパスを、スマホが送った形にそろえる。tanacode の `joinPath`）。
fn join_path(dir: &str, name: &str) -> String {
    let dir = dir.trim_end_matches('/');
    if dir.is_empty() || dir == "." {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// 頼まれたパスの文字のまま、親を返します。
fn parent_path(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent)
}

/// フォルダの中にファイル（中身は空）かフォルダを作ります。返すのは、作った物のパス（頼まれた形で）。
fn create_entry(
    workspace: &Workspace,
    dir: &Path,
    dir_path: &str,
    name: &str,
    folder: bool,
) -> Result<Done, Failure> {
    real_inside(workspace, dir)?;
    if !dir.is_dir() {
        return Err(Failure::WrongKind);
    }
    let created = explorer::create(dir, name, folder).map_err(of_entry)?;
    let name = created
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Done {
        value: json!({ "path": join_path(dir_path, &name) }),
        change: Some(Change::Created(created)),
    })
}

/// 名前を変えます（同じフォルダの中で。同じ名前があれば変えない）。返すのは、変えたあとのパス（頼まれた形で）。
fn rename_entry(
    workspace: &Workspace,
    target: &Path,
    path: &str,
    name: &str,
) -> Result<Done, Failure> {
    entry_inside(workspace, target)?;
    let from = target.to_path_buf();
    let to = explorer::rename(&from, name).map_err(of_entry)?;
    let name = to
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Done {
        value: json!({ "path": join_path(parent_path(path), &name) }),
        change: (to != from).then_some(Change::Renamed { from, to }),
    })
}

/// ゴミ箱に入れます（本当には消さない）。
fn trash_entry(
    workspace: &Workspace,
    target: &Path,
    trash: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Done, Failure> {
    entry_inside(workspace, target)?;
    trash(target).map_err(|_| Failure::Failed)?;
    Ok(Done {
        value: json!({}),
        change: Some(Change::Trashed(target.to_path_buf())),
    })
}

/// 中身の版（衝突を見る印）。
fn version(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    digest.as_ref()[..VERSION_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 読んだフォルダ・ファイルの返事に、コピーするパス（`paths`）を足します（tanacode のエクスプローラーの「パスをコピー」
/// 「相対パスをコピー」と同じ写し方）。`abs` は作業フォルダにつないだ絶対パス（読み書きと同じ場所）、`rel` は、それを含む
/// フォルダ（作業フォルダか、追加したフォルダ。重なれば深い方。tanacode の `relOf` が、そのツリーのフォルダからの相対に
/// するのと同じ）からの相対パス。そのフォルダそのもの・どのフォルダの外（会話のツールの行から開いた外のファイル）も、相対
/// パスを出さない（null。tanacode も、いちばん上の行とフォルダの外のファイルには出さない）。
fn with_paths(mut done: Done, workspace: &Workspace, target: &Path) -> Done {
    let rel = std::iter::once(&workspace.root)
        .chain(&workspace.added)
        .filter_map(|base| target.strip_prefix(fold(base)).ok())
        .min_by_key(|rel| rel.components().count())
        .filter(|rel| !rel.as_os_str().is_empty())
        .map(|rel| rel.to_string_lossy().into_owned());
    done.value["paths"] = json!({ "abs": target.to_string_lossy(), "rel": rel });
    done
}

/// フォルダの中身（エクスプローラーと同じ並びと上限）。
fn list_dir(dir: &Path) -> Result<Done, Failure> {
    let meta = std::fs::metadata(dir).map_err(|error| Failure::of_io(&error))?;
    if !meta.is_dir() {
        return Err(Failure::WrongKind);
    }
    let entries: Vec<Value> = explorer::read_entries(dir)
        .into_iter()
        .map(|entry| json!({ "name": entry.name, "dir": entry.is_dir }))
        .collect();
    Ok(Done::read(json!({ "entries": entries })))
}

/// 本文の中のパスを調べる頼みの種類。
pub(crate) const FIND_CALL: &str = "find_files";
/// 1 度に調べるパスの数。
const MAX_FIND: usize = 100;

/// 本文の中のパスらしい字の並び（頼みの `paths`）のうち、実在するファイルを返します（Mac の本文のリンクと同じ決まり）。
/// 返す `path` は、作業フォルダの中なら相対パス、ほかは絶対パスです。
pub(crate) fn find_files(workspace: &Workspace, message: &Value) -> Result<Value, Failure> {
    let texts = message["paths"]
        .as_array()
        .filter(|paths| paths.len() <= MAX_FIND)
        .ok_or(Failure::BadRequest)?;
    let resolver = crate::file_links::Resolver::new(
        Some(workspace.root.clone()),
        workspace.added.clone(),
        std::env::var_os("HOME").map(PathBuf::from),
    );
    let found: Vec<Value> = texts
        .iter()
        .filter_map(|text| {
            let text = text.as_str().filter(|text| text.len() <= MAX_PATH)?;
            let (path, line) = crate::file_links::path_of_code(text)?;
            let path = resolver.resolve(&path)?;
            let shown = path.strip_prefix(&workspace.root).unwrap_or(&path);
            Some(json!({ "text": text, "path": shown.to_string_lossy(), "line": line }))
        })
        .collect();
    Ok(json!({ "found": found }))
}

/// ファイルを読みます（エディタと同じ決め。文字は 2 MB まで、UTF-8 でなければ文字でない、画像は画像）。
fn read_file(path: &Path) -> Result<Done, Failure> {
    let meta = std::fs::metadata(path).map_err(|error| Failure::of_io(&error))?;
    if meta.is_dir() {
        return Err(Failure::WrongKind);
    }
    let value = if let Some(mime) = image_view::image_mime(path) {
        read_image(path, mime, meta.len())?
    } else if meta.len() <= pdf_view::MAX_PDF_BYTES && pdf_view::is_pdf(path) {
        // 中身は送らず、ページごとに絵を頼んでもらう（`pdf_page`）。
        json!({ "kind": "pdf", "size": meta.len() })
    } else if let Some(video) = crate::remote_media::Video::look(path) {
        // 中身は送らず、再生するときに頼んでもらう（`media_open`）。
        json!({ "kind": "video", "note": video.note() })
    } else if meta.len() > editor::MAX_FILE_BYTES {
        json!({ "kind": "too_large", "size": meta.len() })
    } else {
        let bytes = std::fs::read(path).map_err(|error| Failure::of_io(&error))?;
        let version = version(&bytes);
        match String::from_utf8(bytes) {
            Ok(text) => {
                let eol = LineEnding::of(&text).id();
                json!({ "kind": "text", "text": text, "version": version, "eol": eol })
            }
            Err(_) => json!({ "kind": "binary", "size": meta.len() }),
        }
    };
    Ok(Done::read(value))
}

/// ファイルを書きます。エディタの保存と同じく、読んだときの版とディスクが違えば書かずに衝突を返します
/// （消えたファイルは、そのまま書き直してよい）。
fn write_file(path: &Path, text: &str, base: Option<&str>) -> Result<Done, Failure> {
    if text.len() as u64 > editor::MAX_FILE_BYTES {
        return Err(Failure::TooLarge);
    }
    if path.is_dir() {
        return Err(Failure::WrongKind);
    }
    if let Some(base) = base
        && path.exists()
    {
        let disk = std::fs::read(path).map_err(|error| Failure::of_io(&error))?;
        if version(&disk) != base {
            return Err(Failure::Conflict);
        }
    }
    std::fs::write(path, text).map_err(|error| Failure::of_io(&error))?;
    Ok(Done {
        value: json!({ "version": version(text.as_bytes()) }),
        change: Some(Change::Wrote(path.to_path_buf())),
    })
}

/// 画像を、data URL にする中身で返します（上限を超えたら、画像の上限を超えたことと大きさだけ）。
fn read_image(path: &Path, mime: &str, size: u64) -> Result<Value, Failure> {
    if size > MAX_IMAGE_BYTES {
        return Ok(json!({ "kind": "image_too_large", "size": size }));
    }
    use base64::Engine as _;
    let bytes = std::fs::read(path).map_err(|error| Failure::of_io(&error))?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!({ "kind": "image", "mime": mime, "data": data, "size": size }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(kind: &str, path: &str) -> Call {
        parse_call(&json!({ "type": "call", "id": 1, "kind": kind, "agent": "a", "path": path }))
            .unwrap()
    }

    fn write(path: &str, text: &str, base: Option<&str>) -> Call {
        parse_call(&json!({
            "type": "call", "id": 1, "kind": "write_file", "agent": "a", "path": path, "text": text, "base": base,
        }))
        .unwrap()
    }

    #[test]
    fn 二つ目以降の作業フォルダを基にでき_追加していない場所は断る() {
        let workspace = Workspace {
            root: PathBuf::from("/back"),
            added: vec![PathBuf::from("/front"), PathBuf::from("/docs")],
        };
        let rooted = |root: Value| rooted(Some(workspace.clone()), &root);
        assert_eq!(rooted(Value::Null), Ok(Some(workspace.clone())));
        let front = rooted(json!("/front")).unwrap().unwrap();
        assert_eq!(front.root, Path::new("/front"));
        assert_eq!(
            front.added,
            [PathBuf::from("/back"), PathBuf::from("/docs")]
        );
        assert_eq!(rooted(json!("/etc")), Err(Failure::Outside));
        assert_eq!(rooted(json!(1)), Err(Failure::BadRequest));
    }

    #[test]
    fn 頼みの形が違えば断る() {
        let bad = |message: Value| parse_call(&message).unwrap_err();
        assert_eq!(
            bad(json!({ "kind": "nope", "agent": "a", "path": "" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "kind": "read_file", "path": "" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "kind": "read_file", "agent": "a" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "kind": "write_file", "agent": "a", "path": "x" })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "kind": "write_file", "agent": "a", "path": "x", "text": "", "base": 1 })),
            Failure::BadRequest
        );
        assert_eq!(
            bad(json!({ "kind": "read_file", "agent": "a", "path": "x".repeat(MAX_PATH + 1) })),
            Failure::BadRequest
        );
        assert_eq!(call_id(&json!({ "id": 7 })), Some(7));
        assert_eq!(call_id(&json!({ "id": "7" })), None);
    }

    #[test]
    fn 作業フォルダが無ければ断り_相対パスで外へ出るものだけを断る() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(run(None, &call("list_dir", "")), Err(Failure::NoWorkspace));
        for path in ["..", "../x", "src/../../x", "./../x"] {
            assert_eq!(
                run(Some(&Workspace::at(dir.path())), &call("read_file", path)),
                Err(Failure::Outside),
                "{path}"
            );
        }
        assert_eq!(
            run(Some(&Workspace::at(dir.path())), &call("read_file", "a\0b")),
            Err(Failure::BadRequest)
        );
        // いったん外に出て中に戻るものも、畳んだ結果が中なら通す（tanacode の `resolve` と同じ）
        let name = dir.path().file_name().unwrap().to_str().unwrap();
        std::fs::write(dir.path().join("b.txt"), "戻った").unwrap();
        let back = run(
            Some(&Workspace::at(dir.path())),
            &call("read_file", &format!("../{name}/b.txt")),
        )
        .unwrap();
        assert_eq!(back.value["text"], "戻った");
        assert_eq!(
            run(
                Some(&Workspace::at(dir.path())),
                &call("read_file", &format!("../{name}x/b.txt"))
            ),
            Err(Failure::Outside)
        );
        // 中に戻る `..` は、畳んで通す（tanacode の `resolve` と同じ）
        std::fs::write(dir.path().join("a.txt"), "中").unwrap();
        let inside = run(
            Some(&Workspace::at(dir.path())),
            &call("read_file", "src/../a.txt"),
        )
        .unwrap();
        assert_eq!(inside.value["text"], "中");
    }

    #[test]
    fn 絶対パスは作業フォルダの外でもそのまま通す() {
        // tanacode と同じ。スマホのための制限は足さない
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("note.txt");
        std::fs::write(&file, "外").unwrap();
        let path = file.to_str().unwrap();
        let read = run(Some(&Workspace::at(dir.path())), &call("read_file", path)).unwrap();
        assert_eq!(read.value["text"], "外");
        let base = read.value["version"].as_str().unwrap();
        run(
            Some(&Workspace::at(dir.path())),
            &write(path, "外で書いた", Some(base)),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "外で書いた");
        let listed = run(
            Some(&Workspace::at(dir.path())),
            &call("list_dir", outside.path().to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(listed.value["entries"][0]["name"], "note.txt");
        // 作業フォルダが無い会話は、絶対パスでも断る（どの会話の頼みかを決められないため）
        assert_eq!(
            run(None, &call("read_file", path)),
            Err(Failure::NoWorkspace)
        );
    }

    #[test]
    fn フォルダの中身はエクスプローラーと同じ並びで_git_を出さない() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("b.txt"), "").unwrap();
        std::fs::write(dir.path().join("A.md"), "").unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        let root = run(Some(&Workspace::at(dir.path())), &call("list_dir", "")).unwrap();
        // コピーするパス: 作業フォルダそのものは絶対パスだけ（相対パスは出さない。tanacode のいちばん上の行と同じ）
        assert_eq!(
            root.value,
            json!({ "entries": [
                { "name": "src", "dir": true },
                { "name": "A.md", "dir": false },
                { "name": "b.txt", "dir": false },
            ], "paths": { "abs": dir.path().to_string_lossy(), "rel": null } })
        );
        let src = run(Some(&Workspace::at(dir.path())), &call("list_dir", "./src")).unwrap();
        assert_eq!(src.value["entries"][0]["name"], "main.rs");
        // 中のフォルダ・ファイルは、作業フォルダにつないだ絶対パスと、作業フォルダからの相対パス（`./` は畳む）
        assert_eq!(
            src.value["paths"],
            json!({ "abs": dir.path().join("src").to_string_lossy(), "rel": "src" })
        );
        let file = run(
            Some(&Workspace::at(dir.path())),
            &call("read_file", "src/main.rs"),
        )
        .unwrap();
        assert_eq!(
            file.value["paths"],
            json!({ "abs": dir.path().join("src/main.rs").to_string_lossy(), "rel": "src/main.rs" })
        );
        // 作業フォルダの外のファイル（会話のツールの行から開いた物）は、絶対パスだけ
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("x.txt"), "").unwrap();
        let far = outside.path().join("x.txt");
        let read = run(
            Some(&Workspace::at(dir.path())),
            &call("read_file", far.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(
            read.value["paths"],
            json!({ "abs": far.to_string_lossy(), "rel": null })
        );
        // 追加したフォルダの中のファイルは、そのフォルダからの相対パス（tanacode の relOf と同じ）。そのフォルダそのものは出さない
        let added = Workspace {
            root: dir.path().to_path_buf(),
            added: vec![outside.path().to_path_buf()],
        };
        let read = run(Some(&added), &call("read_file", far.to_str().unwrap())).unwrap();
        assert_eq!(
            read.value["paths"],
            json!({ "abs": far.to_string_lossy(), "rel": "x.txt" })
        );
        let top = run(
            Some(&added),
            &call("list_dir", outside.path().to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(top.value["paths"]["rel"], Value::Null);
        assert_eq!(
            run(Some(&Workspace::at(dir.path())), &call("list_dir", "b.txt")),
            Err(Failure::WrongKind)
        );
        assert_eq!(
            run(Some(&Workspace::at(dir.path())), &call("list_dir", "nope")),
            Err(Failure::NotFound)
        );
    }

    #[test]
    fn 読むときは文字と版を返し_文字でない物と大きい物と画像は種類だけ() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "こんにちは\n").unwrap();
        std::fs::write(dir.path().join("b.bin"), [0xff, 0xfe, 0x00]).unwrap();
        std::fs::write(dir.path().join("c.png"), [0x89, b'P', b'N', b'G']).unwrap();
        let big = vec![b'a'; editor::MAX_FILE_BYTES as usize + 1];
        std::fs::write(dir.path().join("d.txt"), &big).unwrap();
        let read =
            |path: &str| run(Some(&Workspace::at(dir.path())), &call("read_file", path)).unwrap();
        let text = read("a.txt");
        assert!(text.change.is_none());
        assert_eq!(text.value["kind"], "text");
        assert_eq!(text.value["text"], "こんにちは\n");
        assert_eq!(text.value["version"], version("こんにちは\n".as_bytes()));
        assert_eq!(read("b.bin").value["kind"], "binary");
        assert_eq!(read("c.png").value["kind"], "image");
        assert_eq!(read("d.txt").value["kind"], "too_large");
        assert_eq!(
            run(
                Some(&Workspace::at(dir.path())),
                &call("read_file", "nope.txt")
            ),
            Err(Failure::NotFound)
        );
        assert_eq!(
            run(Some(&Workspace::at(dir.path())), &call("read_file", "")),
            Err(Failure::WrongKind)
        );
    }

    #[test]
    fn 書くときは読んだ版とディスクが違えば衝突を返し_版が無ければ上書きする() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "前").unwrap();
        let base = version("前".as_bytes());
        let done = run(
            Some(&Workspace::at(dir.path())),
            &write("a.txt", "後", Some(&base)),
        )
        .unwrap();
        assert_eq!(done.change, Some(Change::Wrote(file.clone())));
        assert_eq!(done.value["version"], version("後".as_bytes()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "後");
        // 古い版のまま書くと衝突（Mac やエージェントが先に書いた）
        assert_eq!(
            run(
                Some(&Workspace::at(dir.path())),
                &write("a.txt", "古い画面から", Some(&base))
            ),
            Err(Failure::Conflict)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "後");
        // 版を付けなければ上書きする
        run(
            Some(&Workspace::at(dir.path())),
            &write("a.txt", "上書き", None),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "上書き");
        // 消えたファイルは、そのまま書き直してよい（エディタと同じ）
        std::fs::remove_file(&file).unwrap();
        run(
            Some(&Workspace::at(dir.path())),
            &write("a.txt", "戻す", Some(&base)),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "戻す");
    }

    #[test]
    fn 大きすぎる中身とフォルダには書かない() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let big = "a".repeat(editor::MAX_FILE_BYTES as usize + 1);
        assert_eq!(
            run(
                Some(&Workspace::at(dir.path())),
                &write("big.txt", &big, None)
            ),
            Err(Failure::TooLarge)
        );
        assert!(!dir.path().join("big.txt").exists());
        assert_eq!(
            run(Some(&Workspace::at(dir.path())), &write("src", "x", None)),
            Err(Failure::WrongKind)
        );
        assert_eq!(
            run(
                Some(&Workspace::at(dir.path())),
                &write("../x.txt", "x", None)
            ),
            Err(Failure::Outside)
        );
    }

    #[test]
    fn crlf_のファイルは読んだ形を返し_欄で_lf_になった中身を_crlf_に戻して書く() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("win.txt");
        std::fs::write(&file, "一\r\n二\r\n").unwrap();
        let read = run(
            Some(&Workspace::at(dir.path())),
            &call("read_file", "win.txt"),
        )
        .unwrap();
        assert_eq!(read.value["eol"], "crlf");
        let base = read.value["version"].as_str().unwrap();
        // スマホの欄は改行を LF に直して送ってくる
        let edited = parse_call(&json!({
            "type": "call", "id": 1, "kind": "write_file", "agent": "a", "path": "win.txt",
            "text": "一\n二\n三\n", "base": base, "eol": "crlf",
        }))
        .unwrap();
        let done = run(Some(&Workspace::at(dir.path())), &edited).unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            "一\r\n二\r\n三\r\n".as_bytes()
        );
        assert_eq!(
            done.value["version"],
            version("一\r\n二\r\n三\r\n".as_bytes())
        );
        // CRLF のまま届いても、二重にしない
        let again = parse_call(&json!({
            "type": "call", "id": 1, "kind": "write_file", "agent": "a", "path": "win.txt",
            "text": "a\r\nb\n", "base": null, "eol": "crlf",
        }))
        .unwrap();
        run(Some(&Workspace::at(dir.path())), &again).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"a\r\nb\r\n");
        // 知らない形は断り、付けなければ lf
        assert_eq!(
            parse_call(
                &json!({ "kind": "write_file", "agent": "a", "path": "x", "text": "", "eol": "lfcr" })
            ),
            Err(Failure::BadRequest)
        );
        assert_eq!(write("x", "", None).eol, LineEnding::Lf);
    }

    /// ファイルを読み、スマホの欄がするように改行を LF に直して書き戻したあとの中身。
    fn round_trip(before: &str) -> (Value, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mixed.txt");
        std::fs::write(&file, before).unwrap();
        let read = run(
            Some(&Workspace::at(dir.path())),
            &call("read_file", "mixed.txt"),
        )
        .unwrap();
        let text = read.value["text"]
            .as_str()
            .unwrap()
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let edited = parse_call(&json!({
            "type": "call", "id": 1, "kind": "write_file", "agent": "a", "path": "mixed.txt",
            "text": text, "base": read.value["version"], "eol": read.value["eol"],
        }))
        .unwrap();
        run(Some(&Workspace::at(dir.path())), &edited).unwrap();
        (read.value["eol"].clone(), std::fs::read(&file).unwrap())
    }

    #[test]
    fn 改行の形が混ざったファイルは_多い方の形にそろえて書き_同じ数なら_lf() {
        // CRLF が多い
        assert_eq!(
            round_trip("a\r\nb\r\nc\n"),
            (json!("crlf"), b"a\r\nb\r\nc\r\n".to_vec())
        );
        // LF が多い（CR だけの改行も LF になる）
        assert_eq!(
            round_trip("a\nb\nc\r\nd\r"),
            (json!("lf"), b"a\nb\nc\nd\n".to_vec())
        );
        // 同じ数なら LF
        assert_eq!(round_trip("a\r\nb\n"), (json!("lf"), b"a\nb\n".to_vec()));
        // CR だけが多い
        assert_eq!(
            round_trip("a\rb\rc\n"),
            (json!("cr"), b"a\rb\rc\r".to_vec())
        );
        // 改行が無ければ lf で、中身は変わらない
        assert_eq!(round_trip("a"), (json!("lf"), b"a".to_vec()));
    }

    #[test]
    fn 理由の_id_は重ならない() {
        let ids: std::collections::HashSet<&str> =
            Failure::ALL.iter().map(|failure| failure.id()).collect();
        assert_eq!(ids.len(), Failure::ALL.len());
        assert!(Failure::ALL.contains(&Failure::Failed));
    }

    #[test]
    fn 返事は番号と結果か理由の_id_を持つ() {
        let ok = reply(
            3,
            &Ok(Done {
                value: json!({ "a": 1 }),
                change: None,
            }),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&ok).unwrap(),
            json!({ "type": "reply", "id": 3, "ok": true, "value": { "a": 1 } })
        );
        let failed = reply(4, &Err(Failure::Conflict));
        assert_eq!(
            serde_json::from_str::<Value>(&failed).unwrap(),
            json!({ "type": "reply", "id": 4, "ok": false, "error": "conflict" })
        );
    }

    fn entry(kind: &str, path: &str, name: Option<&str>, dir: Option<bool>) -> Call {
        let mut message =
            json!({ "type": "call", "id": 1, "kind": kind, "agent": "a", "path": path });
        if let Some(name) = name {
            message["name"] = json!(name);
        }
        if let Some(dir) = dir {
            message["dir"] = json!(dir);
        }
        parse_call(&message).unwrap()
    }

    /// 本物のゴミ箱の代わりに、別の一時フォルダへ移すゴミ箱。
    fn fake_trash(bin: &Path) -> impl Fn(&Path) -> Result<(), String> + '_ {
        move |path: &Path| {
            std::fs::rename(path, bin.join(path.file_name().unwrap()))
                .map_err(|error| error.to_string())
        }
    }

    #[test]
    fn ファイルとフォルダを作り_同じ名前と使えない名前は理由を返す() {
        let dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let trash = fake_trash(bin.path());
        let run = |call: &Call| run_with(Some(&Workspace::at(dir.path())), call, &trash);
        let made = run(&entry("create_entry", "", Some("a.txt"), Some(false))).unwrap();
        assert_eq!(made.value, json!({ "path": "a.txt" }));
        assert_eq!(made.change, Some(Change::Created(dir.path().join("a.txt"))));
        assert!(dir.path().join("a.txt").is_file());
        run(&entry("create_entry", "", Some("src"), Some(true))).unwrap();
        let nested = run(&entry(
            "create_entry",
            "src",
            Some(" main.rs "),
            Some(false),
        ))
        .unwrap();
        assert_eq!(nested.value, json!({ "path": "src/main.rs" }));
        assert_eq!(
            run(&entry("create_entry", "", Some("a.txt"), Some(false))),
            Err(Failure::Exists)
        );
        for bad in ["", "x/y", ".."] {
            assert_eq!(
                run(&entry("create_entry", "", Some(bad), Some(true))),
                Err(Failure::BadName),
                "{bad}"
            );
        }
        assert_eq!(
            run(&entry("create_entry", "a.txt", Some("b"), Some(false))),
            Err(Failure::WrongKind)
        );
        assert_eq!(
            run(&entry("create_entry", "nope", Some("b"), Some(false))),
            Err(Failure::NotFound)
        );
        // 名前と、作る物の種類が無い頼みは形が違う
        assert_eq!(
            parse_call(&json!({ "kind": "create_entry", "agent": "a", "path": "", "name": "x" })),
            Err(Failure::BadRequest)
        );
        assert_eq!(
            parse_call(&json!({ "kind": "rename_entry", "agent": "a", "path": "x" })),
            Err(Failure::BadRequest)
        );
    }

    #[test]
    fn 作る_名前を変える_ゴミ箱は作業フォルダの中だけ_リンクを解いて確かめる() {
        // tanacode の `dirInside`・`entryInside` と同じ（読み書きと違い、絶対パスでも外は断る）
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let trash = fake_trash(bin.path());
        let run = |call: &Call| run_with(Some(&Workspace::at(dir.path())), call, &trash);
        std::fs::write(outside.path().join("o.txt"), "外").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let abs = outside.path().to_str().unwrap();
        let abs_file = outside.path().join("o.txt");
        let abs_file = abs_file.to_str().unwrap();
        assert_eq!(
            run(&entry("create_entry", abs, Some("x"), Some(false))),
            Err(Failure::Outside)
        );
        assert_eq!(
            run(&entry("create_entry", "link", Some("x"), Some(false))),
            Err(Failure::Outside)
        );
        assert_eq!(
            run(&entry("rename_entry", "link/o.txt", Some("p.txt"), None)),
            Err(Failure::Outside)
        );
        assert_eq!(
            run(&entry("rename_entry", abs_file, Some("p.txt"), None)),
            Err(Failure::Outside)
        );
        assert_eq!(
            run(&entry("trash_entry", abs_file, None, None)),
            Err(Failure::Outside)
        );
        assert!(outside.path().join("o.txt").exists());
        // 作業フォルダそのものは、名前を変えない・ゴミ箱に入れない
        assert_eq!(
            run(&entry("rename_entry", "", Some("x"), None)),
            Err(Failure::Outside)
        );
        assert_eq!(
            run(&entry("trash_entry", ".", None, None)),
            Err(Failure::Outside)
        );
        // リンクそのものは中にあるので、リンクの名前は変えられる（先は変えない）
        let renamed = run(&entry("rename_entry", "link", Some("link2"), None)).unwrap();
        assert_eq!(renamed.value, json!({ "path": "link2" }));
        assert!(outside.path().join("o.txt").exists());
    }

    #[test]
    fn 追加したフォルダの中も作る_名前を変える_ゴミ箱ができる() {
        // tanacode の `dirInside`・`entryInside` と同じく、追加したフォルダ（AgentEnv の added_folders）も中と見る
        let dir = tempfile::tempdir().unwrap();
        let added = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let trash = fake_trash(bin.path());
        let workspace = Workspace {
            root: dir.path().to_path_buf(),
            added: vec![added.path().to_path_buf()],
        };
        let run = |call: &Call| run_with(Some(&workspace), call, &trash);
        let added_path = added.path().to_str().unwrap();
        let made = run(&entry(
            "create_entry",
            added_path,
            Some("n.txt"),
            Some(false),
        ))
        .unwrap();
        assert_eq!(made.value, json!({ "path": format!("{added_path}/n.txt") }));
        let file = format!("{added_path}/n.txt");
        run(&entry("rename_entry", &file, Some("m.txt"), None)).unwrap();
        run(&entry(
            "trash_entry",
            &format!("{added_path}/m.txt"),
            None,
            None,
        ))
        .unwrap();
        assert!(bin.path().join("m.txt").exists());
        // 追加していないフォルダは外
        assert_eq!(
            run(&entry(
                "create_entry",
                other.path().to_str().unwrap(),
                Some("x"),
                Some(false)
            )),
            Err(Failure::Outside)
        );
        // 追加したフォルダそのものは、名前を変えない（入っているフォルダが中ではない）
        assert_eq!(
            run(&entry("rename_entry", added_path, Some("y"), None)),
            Err(Failure::Outside)
        );
    }

    #[test]
    fn 名前を変えると変えたあとのパスを返し_同じ名前なら何も起こさない() {
        let dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let trash = fake_trash(bin.path());
        let run = |call: &Call| run_with(Some(&Workspace::at(dir.path())), call, &trash);
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "").unwrap();
        std::fs::write(dir.path().join("src/b.rs"), "").unwrap();
        let done = run(&entry("rename_entry", "src/a.rs", Some("c.rs"), None)).unwrap();
        assert_eq!(done.value, json!({ "path": "src/c.rs" }));
        assert_eq!(
            done.change,
            Some(Change::Renamed {
                from: dir.path().join("src/a.rs"),
                to: dir.path().join("src/c.rs"),
            })
        );
        assert!(dir.path().join("src/c.rs").exists() && !dir.path().join("src/a.rs").exists());
        assert_eq!(
            run(&entry("rename_entry", "src/c.rs", Some("b.rs"), None)),
            Err(Failure::Exists)
        );
        let same = run(&entry("rename_entry", "src/c.rs", Some("c.rs"), None)).unwrap();
        assert_eq!(same.change, None);
        assert_eq!(
            run(&entry("rename_entry", "src/nope.rs", Some("d.rs"), None)),
            Err(Failure::NotFound)
        );
    }

    #[test]
    fn ゴミ箱は消さずにゴミ箱へ移し_失敗は理由を返す() {
        let dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let trash = fake_trash(bin.path());
        std::fs::create_dir(dir.path().join("old")).unwrap();
        std::fs::write(dir.path().join("old/a.txt"), "残す").unwrap();
        let done = run_with(
            Some(&Workspace::at(dir.path())),
            &entry("trash_entry", "old", None, None),
            &trash,
        )
        .unwrap();
        assert_eq!(done.change, Some(Change::Trashed(dir.path().join("old"))));
        assert!(!dir.path().join("old").exists());
        assert_eq!(
            std::fs::read_to_string(bin.path().join("old/a.txt")).unwrap(),
            "残す"
        );
        std::fs::write(dir.path().join("b.txt"), "").unwrap();
        let broken = |_: &Path| Err("だめ".to_owned());
        assert_eq!(
            run_with(
                Some(&Workspace::at(dir.path())),
                &entry("trash_entry", "b.txt", None, None),
                &broken
            ),
            Err(Failure::Failed)
        );
        assert!(dir.path().join("b.txt").exists());
    }

    #[test]
    fn 画像は_mime_と_base64_で返し_10_mb_を超えたら大きさだけ() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let bytes = [0x89, b'P', b'N', b'G', 0, 1, 2];
        std::fs::write(dir.path().join("a.PNG"), bytes).unwrap();
        std::fs::write(dir.path().join("b.jpg"), [0xff, 0xd8]).unwrap();
        let big = std::fs::File::create(dir.path().join("c.gif")).unwrap();
        big.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        let read = |path: &str| {
            run(Some(&Workspace::at(dir.path())), &call("read_file", path))
                .unwrap()
                .value
        };
        let png = read("a.PNG");
        assert_eq!(png["kind"], "image");
        assert_eq!(png["mime"], "image/png");
        let data = base64::engine::general_purpose::STANDARD
            .decode(png["data"].as_str().unwrap())
            .unwrap();
        assert_eq!(data, bytes);
        assert_eq!(read("b.jpg")["mime"], "image/jpeg");
        assert_eq!(
            read("c.gif"),
            json!({ "kind": "image_too_large", "size": MAX_IMAGE_BYTES + 1, "paths": {
                "abs": dir.path().join("c.gif").to_string_lossy(), "rel": "c.gif",
            } })
        );
        // avif も画像（tanacode と同じ）
        std::fs::write(dir.path().join("d.avif"), [0]).unwrap();
        assert_eq!(read("d.avif")["mime"], "image/avif");
    }

    #[test]
    fn 見張る場所は読み書きと同じ決めで_様子は書くと変わる() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(watch_target(None, "a"), Err(Failure::NoWorkspace));
        assert_eq!(
            watch_target(Some(&Workspace::at(dir.path())), "../a"),
            Err(Failure::Outside)
        );
        let file = watch_target(Some(&Workspace::at(dir.path())), "a.txt").unwrap();
        assert_eq!(file, dir.path().join("a.txt"));
        std::fs::write(&file, "1").unwrap();
        let before = Stamp::of(&std::fs::metadata(&file).unwrap());
        std::fs::write(&file, "22").unwrap();
        let after = Stamp::of(&std::fs::metadata(&file).unwrap());
        assert_ne!(before, after);
    }

    #[test]
    fn 本文のパスは_実在するファイルだけを_作業フォルダからの場所で返す() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/tax.ts"), "x").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let other = outside.path().join("a.md");
        std::fs::write(&other, "x").unwrap();
        let workspace = Workspace::at(dir.path());
        let other = other.to_str().unwrap();
        let asked =
            json!({ "paths": ["src/tax.ts:12", "src/none.ts", "../a.md", "and/or", other] });
        assert_eq!(
            find_files(&workspace, &asked).unwrap()["found"],
            json!([
                { "text": "src/tax.ts:12", "path": "src/tax.ts", "line": 12 },
                { "text": other, "path": other, "line": null },
            ])
        );
        let many = json!({ "paths": vec!["a/b.ts"; MAX_FIND + 1] });
        assert_eq!(find_files(&workspace, &many), Err(Failure::BadRequest));
    }
}
