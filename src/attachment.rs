//! 依頼に添える画像（tanacode の画像の添付）と、ツールの結果に添えたファイル（スクリーンショット・画像・PDF・
//! PDF のページの画像）。
//!
//! - 依頼に添える画像: PNG・JPEG・GIF・WebP を、送る依頼の間だけモデルに見せます。会話の記録には「画像を添付: 名前」の
//!   一言だけを残し、次の依頼からは送りません（コンテキストを重くしないため。モデルは見たときの返事に、要ることを
//!   書いています）。
//! - ツールの結果に添えたファイル: 直の Claude Code と同じく、そのツールの結果として履歴に残し続け、毎回の頼みで
//!   その場所に入れます（[`files_for`]）。中身は控え、量は圧縮の見積もりに足します（[`Attached::estimated_tokens`]）。

use std::{
    path::Path,
    sync::{Arc, LazyLock, Mutex},
};

use serde_json::{Value, json};

/// 1 枚の上限（Claude の API と同じ 5 MB）。画像は base64 にして頼みに入れるので、base64 にしたあとの大きさで
/// 比べます（[`fits`]。元の大きさでは約 3.75 MB まで）。
pub(crate) const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// base64 にしたあとの大きさ（3 バイトごとに 4 字）。
pub(crate) fn encoded_len(size: u64) -> u64 {
    size.div_ceil(3) * 4
}

/// 元の大きさ `size` の画像が、base64 にしても 1 枚の上限（[`MAX_BYTES`]）に収まるか。
pub(crate) fn fits(size: u64) -> bool {
    encoded_len(size) <= MAX_BYTES
}
/// 1 つの依頼に添えられる枚数。
pub(crate) const MAX_IMAGES: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Image {
    /// ファイルの名前（画面と会話の記録に出します）。
    pub name: String,
    pub media_type: &'static str,
    pub data: Vec<u8>,
}

impl Image {
    pub(crate) fn base64(&self) -> String {
        base64(&self.data)
    }

    pub(crate) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64())
    }
}

/// 中身の頭から、送れる形式の media type を決めます。ほかの形式なら `None`。
pub(crate) fn media_type(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// 中身を添えられなかったわけ（出す文は、画面の言語で `Display` が引く）。
#[derive(Debug)]
pub(crate) enum LoadProblem {
    /// 送る形（base64）にすると、1 枚の上限（[`MAX_BYTES`]）を超える。
    ImageTooLarge,
    /// PDF が上限（[`MAX_PDF_BYTES`]）を超える。
    PdfTooLarge,
    /// 送れる画像の形式でない。
    NotImage,
    /// 読めない（OS の文）。
    Io(std::io::Error),
}

impl std::fmt::Display for LoadProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (key, limit) = match self {
            Self::ImageTooLarge => ("attach_problem_image_too_large", MAX_BYTES),
            Self::PdfTooLarge => ("attach_problem_pdf_too_large", MAX_PDF_BYTES),
            Self::NotImage => ("attach_problem_not_image", 0),
            Self::Io(error) => return error.fmt(f),
        };
        let megabytes = (limit / (1024 * 1024)).to_string();
        f.write_str(&crate::locale::text(key).replace("{n}", &megabytes))
    }
}

/// 読めなかったファイルの名前と、わけ。
#[derive(Debug)]
pub(crate) struct LoadError {
    pub name: String,
    pub problem: LoadProblem,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.name, self.problem)
    }
}

impl Image {
    /// 中身から画像にします（大きすぎる・送れない形式なら、わけを返す）。
    pub(crate) fn from_data(name: String, data: Vec<u8>) -> Result<Self, LoadProblem> {
        if !fits(data.len() as u64) {
            return Err(LoadProblem::ImageTooLarge);
        }
        let media_type = media_type(&data).ok_or(LoadProblem::NotImage)?;
        Ok(Self {
            name,
            media_type,
            data,
        })
    }
}

/// 画像のファイルを読みます。読めない・大きすぎる・送れない形式なら、理由を返します。
pub(crate) fn load(path: &Path) -> Result<Image, LoadError> {
    let name = crate::post_file::file_name(path);
    let read = || {
        let size = std::fs::metadata(path).map_err(LoadProblem::Io)?.len();
        // 大きすぎる物は、読む前に断る。
        if !fits(size) {
            return Err(LoadProblem::ImageTooLarge);
        }
        std::fs::read(path).map_err(LoadProblem::Io)
    };
    read()
        .and_then(|data| Image::from_data(name.clone(), data))
        .map_err(|problem| LoadError { name, problem })
}

/// 会話の記録に残す一言。
pub(crate) fn note(images: &[Image]) -> String {
    let names: Vec<&str> = images.iter().map(|image| image.name.as_str()).collect();
    note_of(&names)
}

fn note_of(names: &[&str]) -> String {
    crate::locale::text("attached_images_note").replace("{names}", &names.join(", "))
}

/// 会話に出す文 `text` の後ろに、添えた画像の名前の一言を足します（画像が無ければ文のまま）。
pub(crate) fn with_note(text: &str, names: &[&str]) -> String {
    match (names.is_empty(), text.is_empty()) {
        (true, _) => text.to_owned(),
        (false, true) => note_of(names),
        (false, false) => format!("{text}\n\n{}", note_of(names)),
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// base64 を戻します（スクリーンショットなど、ブラウザが返すもの）。読めなければ `None`。
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        if byte == b'=' {
            break;
        }
        let value = ALPHABET.iter().position(|c| *c == byte)? as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

pub(crate) fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bytes = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// ツールの結果に添えたファイルの役目。どの接続にどれを渡すかは、役目で決めます（[`files_for`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// 画像（スクリーンショット・画像のファイル・ノートブックの画像の出力）。どの接続にも渡す。
    Image,
    /// 選んだページだけにした PDF。PDF を受け取れる接続にだけ渡す。
    Pdf,
    /// PDF のページを画像にした物。PDF を受け取れない接続にだけ渡す（[`Role::Pdf`] の代わり）。
    PdfPage,
}

impl Role {
    pub(crate) const ALL: [Self; 3] = [Self::Image, Self::Pdf, Self::PdfPage];

    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::PdfPage => "pdf_page",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.id() == id)
    }
}

/// ツールの結果に添えたファイル（場所と役目）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attached {
    pub path: std::path::PathBuf,
    pub role: Role,
    /// PDF（[`Role::Pdf`]）のページの数（圧縮の見積もりに使う）。ほかの役目は 1。
    pub pages: usize,
}

impl Attached {
    pub(crate) fn new(path: std::path::PathBuf, role: Role) -> Self {
        Self {
            path,
            role,
            pages: 1,
        }
    }

    /// `pages` ページの PDF（[`Role::Pdf`]）。
    pub(crate) fn pdf(path: std::path::PathBuf, pages: usize) -> Self {
        Self {
            path,
            role: Role::Pdf,
            pages: pages.max(1),
        }
    }

    /// モデルに渡すときの、目安のトークンの数（圧縮の見積もりに足す。[`IMAGE_TOKENS`]・[`PDF_PAGE_TOKENS`]）。
    pub(crate) fn estimated_tokens(&self) -> usize {
        match self.role {
            Role::Image | Role::PdfPage => IMAGE_TOKENS,
            Role::Pdf => PDF_PAGE_TOKENS * self.pages,
        }
    }
}

/// 添えた物を頼みに入れるときの大きさ（base64 にしたあと。読めなくなった物は 0）。
pub(crate) fn encoded_size(attachments: &[Attached]) -> u64 {
    attachments
        .iter()
        .filter_map(|attached| std::fs::metadata(&attached.path).ok())
        .map(|meta| encoded_len(meta.len()))
        .sum()
}

/// 画像 1 枚を渡すときの、目安のトークンの数。Claude は画像を（幅 × 高さ / 750）トークンと数え、長い辺 1568 画素・
/// 約 115 万画素に縮めて読むので、多くて約 1,600 です。ほかの接続も同じくらいとみます。
pub(crate) const IMAGE_TOKENS: usize = 1_600;
/// PDF 1 ページを渡すときの、目安のトークンの数。Claude は PDF の 1 ページを、文字（1,500〜3,000）とページの画像の
/// 両方で数えるので、多めに見ます。
pub(crate) const PDF_PAGE_TOKENS: usize = 3_000 + IMAGE_TOKENS;

/// 接続が、ツールの結果の中で受け取れるファイル（Provider の違いなので、各アダプターが自分の物を渡す）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Accepts {
    /// 画像だけ（PDF はページの画像で渡す）。
    Images,
    /// 画像と PDF（PDF はそのまま渡す）。
    ImagesAndPdf,
}

impl Accepts {
    /// その役目のファイルを受け取るか。`with_pdf` は、同じ結果に PDF（[`Role::Pdf`]）も添えてあるか。PDF を読める接続も、
    /// PDF が無い（選んだページだけの PDF を作れなかった）ときは、ページの画像を受け取ります。
    fn takes(self, role: Role, with_pdf: bool) -> bool {
        match (self, role) {
            (_, Role::Image) | (Self::Images, Role::PdfPage) | (Self::ImagesAndPdf, Role::Pdf) => {
                true
            }
            (Self::ImagesAndPdf, Role::PdfPage) => !with_pdf,
            (Self::Images, Role::Pdf) => false,
        }
    }
}

/// ツールの結果に添えたファイル（画像か PDF）。中身は base64 にして控えた物（[`Loaded`]）を指します。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToolFile {
    Image(Arc<Loaded>),
    /// `read_workspace_file` が読んだ PDF（PDF を受け取れる接続に、そのまま渡す）。
    Pdf(Arc<Loaded>),
}

/// 読んで base64 にした、添えたファイルの中身。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Loaded {
    /// ファイルの名前。
    pub name: String,
    pub media_type: &'static str,
    encoded: String,
}

impl Loaded {
    fn new(name: String, media_type: &'static str, data: &[u8]) -> Self {
        Self {
            name,
            media_type,
            encoded: base64(data),
        }
    }

    pub(crate) fn base64(&self) -> &str {
        &self.encoded
    }

    pub(crate) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.encoded)
    }
}

/// PDF の media type。
pub(crate) const PDF_MEDIA_TYPE: &str = "application/pdf";
/// 結果に添える PDF（選んだページだけにした物）の大きさの上限。PDF は base64 にして頼みに入れるので、送る大きさは
/// 4/3 倍になります。Gemini の API の、中身ごと入れる頼みの大きさの上限（20 MB）に収まるよう、base64 にしても
/// 約 18.7 MB（14 MiB × 4/3）になる 14 MiB にします（ほかの会話の分の余りを残す）。OpenAI の `input_file` の
/// 上限（1 つ 32 MB）にも収まります。超えたら添えず、ページの画像と文字だけで渡します。
pub(crate) const MAX_PDF_BYTES: u64 = 14 * 1024 * 1024;

/// 添えたファイルの中身（base64 にした物）を、メモリに控えておく量の上限（バイト）。添えた物は履歴に残し続け、毎回の
/// 頼みで渡すので、同じファイルを読み直して base64 にし直さないよう控えます。超えたら、長く使っていない物から捨てます。
pub(crate) const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;

/// 控えの 1 つ（ファイルの場所・大きさ・書いた時刻で見分ける。書き換わったら読み直す）。
struct Cached {
    key: CacheKey,
    file: ToolFile,
    bytes: usize,
    /// 最後に使った順の番号。
    used: u64,
}

type CacheKey = (std::path::PathBuf, Role, u64, Option<std::time::SystemTime>);

#[derive(Default)]
struct Cache {
    entries: Vec<Cached>,
    clock: u64,
}

impl Cache {
    fn get(&mut self, key: &CacheKey) -> Option<ToolFile> {
        self.clock += 1;
        let clock = self.clock;
        let entry = self.entries.iter_mut().find(|entry| &entry.key == key)?;
        entry.used = clock;
        Some(entry.file.clone())
    }

    fn put(&mut self, key: CacheKey, file: ToolFile, limit: usize) {
        let bytes = match &file {
            ToolFile::Image(loaded) | ToolFile::Pdf(loaded) => loaded.encoded.len(),
        };
        if bytes > limit {
            return;
        }
        self.entries.retain(|entry| entry.key.0 != key.0);
        while self.total() + bytes > limit {
            let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(index, _)| index)
            else {
                break;
            };
            self.entries.swap_remove(oldest);
        }
        self.clock += 1;
        self.entries.push(Cached {
            key,
            file,
            bytes,
            used: self.clock,
        });
    }

    fn total(&self) -> usize {
        self.entries.iter().map(|entry| entry.bytes).sum()
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

/// 添えたファイルを、控えがあれば控えから、無ければ読んで控えて返します（ファイルが書き換わっていたら読み直す）。
fn load_cached(attached: &Attached) -> Result<ToolFile, LoadError> {
    let meta = std::fs::metadata(&attached.path).map_err(|error| LoadError {
        name: crate::post_file::file_name(&attached.path),
        problem: LoadProblem::Io(error),
    })?;
    let key = (
        attached.path.clone(),
        attached.role,
        meta.len(),
        meta.modified().ok(),
    );
    let cache = || {
        CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    if let Some(file) = cache().get(&key) {
        return Ok(file);
    }
    // 読むのと base64 にするのは、控えの鍵を放してから（ほかの頼みを待たせない）。
    let file = load_attached(attached)?;
    cache().put(key, file.clone(), MAX_CACHED_BYTES);
    Ok(file)
}

/// 添えたファイルを、役目のとおりに読みます。読めない・大きすぎる・送れない形式なら、理由を返します。
pub(crate) fn load_attached(attached: &Attached) -> Result<ToolFile, LoadError> {
    let path = attached.path.as_path();
    match attached.role {
        Role::Image | Role::PdfPage => load(path).map(|image| {
            ToolFile::Image(Arc::new(Loaded::new(
                image.name,
                image.media_type,
                &image.data,
            )))
        }),
        Role::Pdf => {
            let name = crate::post_file::file_name(path);
            let read = || {
                let size = std::fs::metadata(path).map_err(LoadProblem::Io)?.len();
                if size > MAX_PDF_BYTES {
                    return Err(LoadProblem::PdfTooLarge);
                }
                std::fs::read(path).map_err(LoadProblem::Io)
            };
            match read() {
                Ok(data) => Ok(ToolFile::Pdf(Arc::new(Loaded::new(
                    name,
                    PDF_MEDIA_TYPE,
                    &data,
                )))),
                Err(problem) => Err(LoadError { name, problem }),
            }
        }
    }
}

/// 1 つのツールの結果に添えたファイルのうち、その接続が受け取れる物の中身。
///
/// 直の Claude Code と同じく、読んだ PDF・ページの画像・添えた画像は、そのツールの結果として会話の
/// 履歴に残し続けます。アダプターは毎回の頼みで、履歴の中のどのツールの結果にも、その場所でこれを添えます（文脈の
/// 大きさは圧縮の仕組みに任せ、圧縮の見積もりに添えた物の量を足す: [`Attached::estimated_tokens`]）。読めなくなった物
/// （消えたファイルなど）は添えません。中身は控え（[`MAX_CACHED_BYTES`] まで）から返し、毎回は読み直しません。
pub(crate) fn files_for(attachments: &[Attached], accepts: Accepts) -> Vec<ToolFile> {
    let with_pdf = attachments
        .iter()
        .any(|attached| attached.role == Role::Pdf);
    attachments
        .iter()
        .filter(|attached| accepts.takes(attached.role, with_pdf))
        .filter_map(|attached| load_cached(attached).ok())
        .collect()
}

/// MCP の結果に添える画像（`accepts` は、MCP でつなぐ接続が受け取れる物。PDF は MCP では渡さない）。読めない物は捨てます。
pub(crate) fn images_for_mcp(attachments: &[Attached], accepts: Accepts) -> Vec<Arc<Loaded>> {
    files_for(attachments, accepts)
        .into_iter()
        .filter_map(|file| match file {
            ToolFile::Image(image) => Some(image),
            ToolFile::Pdf(_) => None,
        })
        .collect()
}

/// 依頼に添えた画像と、その依頼が会話（`Message` の列）のどこにあるか。始めた依頼と、途中で届いた依頼の分を持ちます。
///
/// 依頼の後ろには、作った画像の保存先の知らせや途中で届いた依頼など、別の user の発言が続くことがあるので、
/// 「最後の user の発言」ではなく位置で決めます。
#[derive(Default)]
pub(crate) struct RequestImages(Vec<(usize, Vec<Image>)>);

impl RequestImages {
    pub(crate) fn new(at: usize, images: Vec<Image>) -> Self {
        let mut all = Self::default();
        all.add(at, images);
        all
    }

    /// 会話の位置 `at` の依頼に添えた画像を足します。
    pub(crate) fn add(&mut self, at: usize, images: Vec<Image>) {
        if !images.is_empty() {
            self.0.push((at, images));
        }
    }

    /// 会話が `len` 件までに戻ったので、その後ろにあった依頼の画像を外します。外したかを返します。
    pub(crate) fn trim(&mut self, len: usize) -> bool {
        let before = self.0.len();
        self.0.retain(|(at, _)| *at < len);
        self.0.len() != before
    }

    /// 会話を作り直して依頼が `at` の 1 つの発言になったので、画像もそこにまとめます。
    pub(crate) fn gather(&mut self, at: usize) {
        let images = self.0.drain(..).flat_map(|(_, images)| images).collect();
        self.add(at, images);
    }

    /// 1 つの依頼で渡す接続（CLI）に添える画像の全部。
    pub(crate) fn merged(&mut self) -> &[Image] {
        if self.0.len() > 1 {
            self.gather(self.0[self.0.len() - 1].0);
        }
        self.0.first().map_or(&[], |(_, images)| images)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Image> {
        self.0.iter().flat_map(|(_, images)| images)
    }

    /// 依頼ごとの画像と、接続の形に直した会話の中で依頼の発言がある位置。`count` は、会話の頭から依頼までを直したときの
    /// 発言の数（依頼は、その最後の発言に入っている）。
    pub(crate) fn placed(
        &self,
        history: &[crate::runtime::Message],
        count: impl Fn(&[crate::runtime::Message]) -> usize,
    ) -> Vec<(usize, &[Image])> {
        self.0
            .iter()
            .filter(|(at, _)| *at < history.len())
            .filter_map(|(at, images)| {
                Some((count(&history[..=*at]).checked_sub(1)?, images.as_slice()))
            })
            .collect()
    }
}

/// OpenAI の Responses API の input の、`at` の依頼に画像を添えます。
pub(crate) fn attach_openai_responses(input: &mut [Value], at: Option<usize>, images: &[Image]) {
    if images.is_empty() {
        return;
    }
    if let Some(index) = at.filter(|at| *at < input.len()) {
        let text = input[index]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut content = vec![json!({"type": "input_text", "text": text})];
        content.extend(
            images
                .iter()
                .map(|image| json!({"type": "input_image", "image_url": image.data_url()})),
        );
        input[index]["content"] = Value::Array(content);
    }
}

/// Chat Completions の messages の、`at` の依頼に画像を添えます。
pub(crate) fn attach_chat(messages: &mut [Value], at: Option<usize>, images: &[Image]) {
    if images.is_empty() {
        return;
    }
    if let Some(index) = at.filter(|at| *at < messages.len()) {
        // ツールの結果の画像と 1 つにまとめた発言なら、もう部分の並びになっている。
        let mut content = match messages[index]["content"].take() {
            Value::Array(parts) => parts,
            text => vec![json!({"type": "text", "text": text.as_str().unwrap_or_default()})],
        };
        content.extend(
            images
                .iter()
                .map(|image| json!({"type": "image_url", "image_url": {"url": image.data_url()}})),
        );
        messages[index]["content"] = Value::Array(content);
    }
}

/// Ollama の messages の、`at` の依頼に画像を添えます。
pub(crate) fn attach_ollama(messages: &mut [Value], at: Option<usize>, images: &[Image]) {
    if images.is_empty() {
        return;
    }
    if let Some(index) = at.filter(|at| *at < messages.len()) {
        messages[index]["images"] = images.iter().map(Image::base64).collect();
    }
}

/// Gemini の contents の、`at` の依頼に画像を添えます。
pub(crate) fn attach_gemini(contents: &mut [Value], at: Option<usize>, images: &[Image]) {
    if images.is_empty() {
        return;
    }
    if let Some(index) = at
        && let Some(parts) = contents
            .get_mut(index)
            .and_then(|content| content["parts"].as_array_mut())
    {
        parts.extend(images.iter().map(
            |image| json!({"inline_data": {"mime_type": image.media_type, "data": image.base64()}}),
        ));
    }
}

/// Claude Code CLI の `--input-format stream-json` に渡す、依頼の 1 行。
pub(crate) fn claude_code_input(prompt: &str, images: &[Image], uuid: Option<&str>) -> String {
    let content = claude_code_content(prompt, images);
    let mut line = json!({"type": "user", "message": {"role": "user", "content": content}});
    // 写し（`--replay-user-messages`）でこの依頼を見分けるための印。印を付けるのは立ち上げたままの CLI だけで、その
    // CLI はスマホ・claude.ai から来たターンを進めている途中かもしれない。印の無い発言は、作業中なら今のターンに
    // 取り込まれる（人の依頼の答えを、スマホの依頼の答えと取り違える）ので、今のターンが終わってから別のターンに
    // する印（`priority: later`。tanacode と同じ形）を付ける。手が空いている CLI は、すぐそのターンを始める。
    if let Some(uuid) = uuid {
        line["uuid"] = json!(uuid);
        line["priority"] = json!(LATER_PRIORITY);
    }
    format!("{line}\n")
}

/// Claude Code の発言の中身（文と画像）。
fn claude_code_content(prompt: &str, images: &[Image]) -> Vec<Value> {
    let mut content = vec![json!({"type": "text", "text": prompt})];
    content.extend(images.iter().map(|image| {
        json!({"type": "image", "source": {"type": "base64", "media_type": image.media_type, "data": image.base64()}})
    }));
    content
}

/// 作業の途中で書く依頼の 1 行。今のターンのツールの切れ目で読ませます。`origin` は、スマホから来た発言と見分けるため付けません。
pub(crate) fn claude_code_steer(prompt: &str, images: &[Image], uuid: &str) -> String {
    let line = json!({
        "type": "user",
        "message": {"role": "user", "content": claude_code_content(prompt, images)},
        "uuid": uuid,
        "priority": "next",
    });
    format!("{line}\n")
}

/// 今のターンが終わってから別のターンにする発言の印（Claude Code の `priority`）。
pub(crate) const LATER_PRIORITY: &str = "later";

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Image {
        Image {
            name: "a.png".to_owned(),
            media_type: "image/png",
            data: b"\x89PNG\r\n\x1a\nxx".to_vec(),
        }
    }

    #[test]
    fn ツールの結果の画像は_どの結果のも残し続けて渡し_消えたファイルは渡さない() {
        use crate::runtime::Message;
        let dir = tempfile::tempdir().unwrap();
        let shot = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, &png().data).unwrap();
            path
        };
        let tool = |id: &str, attachment: Option<std::path::PathBuf>| Message::Tool {
            id: id.to_owned(),
            name: "browser_screenshot".to_owned(),
            content: "撮りました".to_owned(),
            is_error: false,
            attachments: attachment
                .map(|path| Attached::new(path, Role::Image))
                .into_iter()
                .collect(),
        };
        let names = |message: &Message| -> Vec<String> {
            let Message::Tool { attachments, .. } = message else {
                return Vec::new();
            };
            files_for(attachments, Accepts::Images)
                .into_iter()
                .map(|file| match file {
                    ToolFile::Image(loaded) | ToolFile::Pdf(loaded) => loaded.name.clone(),
                })
                .collect()
        };
        let history = [
            tool("1", Some(shot("old.png"))),
            tool("2", Some(shot("a.png"))),
            tool("3", None),
        ];
        // 古い結果の画像も、その結果の場所で毎回渡す（履歴に残し続ける）。
        assert_eq!(names(&history[0]), vec!["old.png".to_owned()]);
        assert_eq!(names(&history[1]), vec!["a.png".to_owned()]);
        assert!(names(&history[2]).is_empty());
        // ファイルが消えていたら、渡さない。
        std::fs::remove_file(dir.path().join("old.png")).unwrap();
        assert!(names(&history[0]).is_empty());
    }

    #[test]
    fn pdf_は読める接続に_ページの画像は読めない接続と_pdf_の無い結果にだけ渡す() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, data: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, data).unwrap();
            path
        };
        let pdf = b"%PDF-1.4\n%%EOF\n";
        let both = vec![
            Attached::new(write("pages.pdf", pdf), Role::Pdf),
            Attached::new(write("p1.png", &png().data), Role::PdfPage),
        ];
        assert_eq!(
            files_for(&both, Accepts::ImagesAndPdf),
            vec![ToolFile::Pdf(Arc::new(Loaded::new(
                "pages.pdf".to_owned(),
                PDF_MEDIA_TYPE,
                pdf
            )))]
        );
        let images = files_for(&both, Accepts::Images);
        assert!(matches!(images.as_slice(), [ToolFile::Image(image)] if image.name == "p1.png"));
        // 選んだページだけの PDF を作れなかった結果（ページの画像だけ）は、PDF を読める接続にもページの画像を渡す。
        let pages_only = vec![Attached::new(write("p2.png", &png().data), Role::PdfPage)];
        let images = files_for(&pages_only, Accepts::ImagesAndPdf);
        assert!(matches!(images.as_slice(), [ToolFile::Image(image)] if image.name == "p2.png"));
        // MCP（Claude Code・Codex）には、接続が受け取れる画像だけを渡す。
        let mcp = images_for_mcp(&both, Accepts::Images);
        assert_eq!(mcp.len(), 1);
        assert_eq!(mcp[0].name, "p1.png");
        assert!(images_for_mcp(&both, Accepts::ImagesAndPdf).is_empty());
        assert!(
            Loaded::new("doc.pdf".to_owned(), PDF_MEDIA_TYPE, pdf)
                .data_url()
                .starts_with("data:application/pdf;base64,")
        );
    }

    #[test]
    fn 添えたファイルの中身は控えから返し_書き換わったら読み直し_上限を超えたら古い物から捨てる() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.png");
        std::fs::write(&path, &png().data).unwrap();
        let attached = Attached::new(path.clone(), Role::Image);
        let first = load_cached(&attached).unwrap();
        let second = load_cached(&attached).unwrap();
        // 同じファイルは、読み直さずに同じ控えを返す。
        let (ToolFile::Image(a), ToolFile::Image(b)) = (&first, &second) else {
            panic!("画像のはず");
        };
        assert!(Arc::ptr_eq(a, b));
        assert_eq!(a.base64(), png().base64());
        // 書き換わったら（大きさが変わったら）、読み直す。
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nchanged").unwrap();
        let ToolFile::Image(c) = load_cached(&attached).unwrap() else {
            panic!("画像のはず");
        };
        assert!(!Arc::ptr_eq(a, &c));
        assert_eq!(c.base64(), base64(b"\x89PNG\r\n\x1a\nchanged"));

        // 控えの量の上限: 超えたら、長く使っていない物から捨てる。上限より大きな物は控えない。
        let mut cache = Cache::default();
        let file = |name: &str, data: &[u8]| {
            ToolFile::Image(Arc::new(Loaded::new(name.to_owned(), "image/png", data)))
        };
        let key = |name: &str| (dir.path().join(name), Role::Image, 0, None);
        cache.put(key("a"), file("a", b"aaa"), 8);
        cache.put(key("b"), file("b", b"bbb"), 8);
        assert!(cache.get(&key("a")).is_some());
        cache.put(key("c"), file("c", b"ccc"), 8);
        assert!(cache.get(&key("b")).is_none());
        assert!(cache.get(&key("a")).is_some() && cache.get(&key("c")).is_some());
        cache.put(key("big"), file("big", &[0; 30]), 8);
        assert!(cache.get(&key("big")).is_none());
        assert!(cache.total() <= 8);
    }

    #[test]
    fn 添えた物の目安のトークンは_画像は_1_枚ごと_pdf_はページごと() {
        let path = std::path::PathBuf::from("/x");
        assert_eq!(
            Attached::new(path.clone(), Role::Image).estimated_tokens(),
            IMAGE_TOKENS
        );
        assert_eq!(
            Attached::new(path.clone(), Role::PdfPage).estimated_tokens(),
            IMAGE_TOKENS
        );
        assert_eq!(
            Attached::pdf(path.clone(), 3).estimated_tokens(),
            3 * PDF_PAGE_TOKENS
        );
        assert_eq!(Attached::pdf(path, 0).pages, 1);
    }

    #[test]
    fn base64と形式の見分け() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        for data in [&b""[..], b"f", b"fo", b"foo", b"\x89PNG\r\n\x1a\n\xff"] {
            assert_eq!(decode_base64(&base64(data)).as_deref(), Some(data));
        }
        assert!(decode_base64("@@").is_none());
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(media_type(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(media_type(b"GIF89a.."), Some("image/gif"));
        assert_eq!(media_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(media_type(b"<svg"), None);
    }

    #[test]
    fn ファイルを読み_送れないものは理由を返す() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("a.png");
        std::fs::write(&ok, &png().data).unwrap();
        assert_eq!(load(&ok).unwrap(), png());
        let text = dir.path().join("b.txt");
        std::fs::write(&text, "hello").unwrap();
        assert!(load(&text).unwrap_err().to_string().contains("b.txt"));
        assert!(load(&dir.path().join("none.png")).is_err());
        let template = crate::locale::text("attached_images_note");
        assert!(template.contains("{names}"), "{template}");
        assert_eq!(
            note(&[png(), png()]),
            template.replace("{names}", "a.png, a.png")
        );
        // わけの文は ja と en の両方にある（無ければ鍵がそのまま出る）
        for problem in [
            LoadProblem::ImageTooLarge,
            LoadProblem::PdfTooLarge,
            LoadProblem::NotImage,
        ] {
            let text = problem.to_string();
            assert!(!text.contains('_') && !text.contains('{'), "{text}");
        }
    }

    #[test]
    fn 依頼ごとの画像は位置で分けて持ち_戻した依頼の分だけ外し_作り直した会話ではまとめる() {
        use crate::runtime::Message;
        let named = |name: &str| Image {
            name: name.to_owned(),
            ..png()
        };
        let names = |sets: Vec<(usize, &[Image])>| -> Vec<(usize, Vec<String>)> {
            sets.into_iter()
                .map(|(at, images)| (at, images.iter().map(|i| i.name.clone()).collect()))
                .collect()
        };
        let history = vec![Message::User(String::new()); 3];
        let mut images = RequestImages::new(0, vec![named("a")]);
        images.add(1, Vec::new());
        images.add(2, vec![named("b")]);
        // 頭に system が付く接続。
        let placed = names(images.placed(&history, |upto| upto.len() + 1));
        assert_eq!(placed, [(1, vec!["a".into()]), (3, vec!["b".into()])]);
        images.gather(0);
        let placed = names(images.placed(&history, <[Message]>::len));
        assert_eq!(placed, [(0, vec!["a".into(), "b".into()])]);
        images.add(2, vec![named("c")]);
        assert!(images.trim(2) && !images.trim(2));
        assert_eq!(images.iter().count(), 2);
        assert_eq!(images.merged().len(), 2);
    }

    #[test]
    fn 最後の依頼にだけ画像を添える() {
        let images = [png()];
        let mut chat = vec![
            json!({"role": "system", "content": "s"}),
            json!({"role": "user", "content": "前"}),
            json!({"role": "assistant", "content": "a"}),
            json!({"role": "user", "content": "今"}),
            json!({"role": "tool", "content": "t"}),
            json!({"role": "user", "content": "途中の追加"}),
        ];
        attach_chat(&mut chat, Some(3), &images);
        assert_eq!(chat[1]["content"], "前");
        assert_eq!(chat[3]["content"][0]["text"], "今");
        assert_eq!(chat[5]["content"], "途中の追加");
        assert!(
            chat[3]["content"][1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
        let mut responses = vec![
            json!({"role": "user", "content": "今"}),
            json!({"role": "user", "content": "途中の追加"}),
        ];
        attach_openai_responses(&mut responses, Some(0), &images);
        assert_eq!(responses[0]["content"][1]["type"], "input_image");
        assert_eq!(responses[1]["content"], "途中の追加");
        let mut ollama = vec![
            json!({"role": "user", "content": "今"}),
            json!({"role": "user", "content": "途中の追加"}),
        ];
        attach_ollama(&mut ollama, Some(0), &images);
        assert_eq!(ollama[0]["images"][0], png().base64());
        assert!(ollama[1].get("images").is_none());
        let mut gemini = vec![
            json!({"role": "user", "parts": [{"text": "今"}]}),
            json!({"role": "model", "parts": [{"functionCall": {}}]}),
            json!({"role": "user", "parts": [{"functionResponse": {}}]}),
            json!({"role": "user", "parts": [{"text": "途中の追加"}]}),
        ];
        attach_gemini(&mut gemini, Some(0), &images);
        assert_eq!(
            gemini[0]["parts"][1]["inline_data"]["mime_type"],
            "image/png"
        );
        assert_eq!(gemini[2]["parts"].as_array().unwrap().len(), 1);
        assert_eq!(gemini[3]["parts"].as_array().unwrap().len(), 1);
        let line = claude_code_input("見て", &images, None);
        let value: Value = serde_json::from_str(line.trim()).unwrap();
        assert!(value.get("uuid").is_none() && value.get("priority").is_none());
        // 立ち上げたままの CLI への依頼（印つき）は、今のターンに取り込ませない印も付ける。
        let marked: Value =
            serde_json::from_str(claude_code_input("見て", &[], Some("u-1")).trim()).unwrap();
        assert_eq!(marked["uuid"], "u-1");
        assert_eq!(marked["priority"], LATER_PRIORITY);
        assert_eq!(
            value["message"]["content"][1]["source"]["media_type"],
            "image/png"
        );
        // 画像が無ければ変えない。
        let mut plain = vec![json!({"role": "user", "content": "今"})];
        attach_chat(&mut plain, Some(0), &[]);
        assert_eq!(plain[0]["content"], "今");
    }
}
