//! スマホで再生する動画。
//!
//! 開く・閉じるは WebSocket の頼み（`media_open`・`media_close`・`media_touch`）で受け、中身は HTTP（`GET /media/<ID>`）の Range で
//! 少しずつ送ります。
//!
//! - ID は、束縛の鍵で認証した WebSocket からしか発行しません。中身を読むには、同じセッションの Cookie も必要です。Cookie だけ・ID
//!   だけでは読めません。URL にパスは入れません。
//! - 開ける場所は、ファイルを読む頼みと同じ決め（`remote_contents::watch_target`）です。開いたファイルを持ち続け、パスは二度と開きません。
//!   途中で書き換えられた・消されたら送るのをやめます（[`Opened::read`]）。
//! - 種類は拡張子でなく中身で決め、[`Format`] の 3 つだけを送ります。変換はしません。
//! - 動画の読み込みと再生の経過では、セッションの使わない時間を数え直しません（置いたままの端末のログインを延ばさないため）。

use crate::post_file::{self, Kind};
use crate::remote_contents::{Failure, Workspace, watch_target};
use base64::Engine as _;
use ring::rand::SecureRandom as _;
use serde_json::{Value, json};
use std::fs::File;
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// 1 回に読んで送る量。前の分を渡し終えるまで次を読まないので、使うメモリは動画の大きさによらない。
pub(crate) const CHUNK_BYTES: u64 = 256 * 1024;
/// 1 つのセッションで開いておける動画の数。超えたら古い物から閉じる。
const MAX_OPEN: usize = 4;
/// 同時に送る数の上限（1 つのセッションと全体）。シークでは、前の読み込みが切れる前に次が届く。
const MAX_SENDING_EACH: usize = 8;
const MAX_SENDING: usize = 16;
/// 送る物が 1 回分（[`CHUNK_BYTES`]）も受け取られないまま、この時間が過ぎたら、送るのをやめる。一時停止したままの動画や電波の
/// 届かない端末が、同時に送る数を占め続けないようにするため。動画は開いたままなので、再生を始めれば続きから読める。
const STALL: Duration = Duration::from_secs(60);
/// 期限で切れたセッションの動画を閉じるために、見直す間隔。
const LOOK: Duration = Duration::from_secs(10);
/// 長さを調べるときにたどる見出しの数の上限（壊れたファイルで回り続けないため）。
const MAX_BOXES: usize = 256;

/// 頼みの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaCall {
    Open,
    Close,
    /// 再生・一時停止・シークをした。頼みを受けた所で、セッションの使わない時間が数え直される。
    Touch,
}

impl MediaCall {
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "media_open" => Some(Self::Open),
            "media_close" => Some(Self::Close),
            "media_touch" => Some(Self::Touch),
            _ => None,
        }
    }
}

/// 再生できる入れ物の形式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Mp4,
    Mov,
    WebM,
}

impl Format {
    pub(crate) fn mime(self) -> &'static str {
        match self {
            Self::Mp4 => "video/mp4",
            Self::Mov => "video/quicktime",
            Self::WebM => "video/webm",
        }
    }

    /// 中身の頭から決めます。`kind` は `post_file` が見分けた種類です。
    fn of(kind: Kind, head: &[u8]) -> Option<Self> {
        if kind != Kind::Video {
            return None;
        }
        if head.get(4..8) == Some(b"ftyp") {
            return Some(if head.get(8..12) == Some(b"qt  ") {
                Self::Mov
            } else {
                Self::Mp4
            });
        }
        // EBML の DocType（0x4282）。WebM と MKV は入れ物が同じで、ここだけが違う
        let head = &head[..head.len().min(256)];
        let at = head.windows(2).position(|pair| pair == [0x42, 0x82])?;
        let size = usize::from(head.get(at + 2)?.checked_sub(0x80)?);
        (head.get(at + 3..at + 3 + size)? == b"webm").then_some(Self::WebM)
    }
}

/// 再生できる動画の様子。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Video {
    pub format: Format,
    pub size: u64,
    /// 長さ（秒）。分からなければ `None`（WebM など）。
    pub seconds: Option<u64>,
}

impl Video {
    /// 再生できる動画なら、その様子を返します。
    pub(crate) fn look(path: &Path) -> Option<Self> {
        let (file, size) = post_file::open_file(path).ok()?;
        Self::of(&file, size)
    }

    fn of(file: &File, size: u64) -> Option<Self> {
        let mut head = vec![0; usize::try_from(size.min(HEAD_BYTES)).ok()?];
        file.read_exact_at(&mut head, 0).ok()?;
        let format = Format::of(post_file::kind_of(&head, "").0, &head)?;
        let seconds = match format {
            Format::Mp4 | Format::Mov => movie_seconds(file, size),
            Format::WebM => None,
        };
        Some(Self {
            format,
            size,
            seconds,
        })
    }

    /// 大きさと長さ（`12.0 MB · 1:05`）。
    pub(crate) fn note(&self) -> String {
        let size = crate::image_view::file_size_text(self.size);
        self.seconds
            .map_or_else(|| size.clone(), |s| format!("{size} · {}", length_text(s)))
    }
}

/// 名前が再生できる動画のものか。会話を出すたびにディスクを見ない所で使います（開くときは中身で決める）。
pub(crate) fn named_like_video(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        ["mp4", "m4v", "mov", "webm"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// 種類を見分けるために読む頭の長さ。
const HEAD_BYTES: u64 = 4 * 1024;

/// 長さの書き方（`1:05`・`1:02:03`）。
pub(crate) fn length_text(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// MP4 と MOV の長さ。`moov` の中の `mvhd` だけを読み、動画の本体は読みません。
fn movie_seconds(file: &File, size: u64) -> Option<u64> {
    let (from, to) = find_box(file, 0, size, b"moov")?;
    let (from, to) = find_box(file, from, to, b"mvhd")?;
    let mut body = [0; 32];
    let length = usize::try_from((to - from).min(32)).ok()?;
    file.read_exact_at(&mut body[..length], from).ok()?;
    let four = |at: usize| u32::from_be_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]]);
    let (scale, duration, needs) = if body[0] == 1 {
        let duration = (u64::from(four(24)) << 32) | u64::from(four(28));
        (four(20), duration, 32)
    } else {
        (four(12), u64::from(four(16)), 20)
    };
    // 長さが 0 か、すべてのビットが立っている物は「分からない」
    let unknown = duration == 0 || duration == u64::MAX || duration == u64::from(u32::MAX);
    if length < needs || scale == 0 || unknown {
        return None;
    }
    let scale = u64::from(scale);
    Some(duration.saturating_add(scale / 2) / scale)
}

/// `from` から `to` までに並ぶ箱から `name` を探し、中身の範囲を返します。
fn find_box(file: &File, mut from: u64, to: u64, name: &[u8; 4]) -> Option<(u64, u64)> {
    for _ in 0..MAX_BOXES {
        if to.checked_sub(from)? < 8 {
            return None;
        }
        let mut head = [0; 8];
        file.read_exact_at(&mut head, from).ok()?;
        let (mut length, mut skip) = (u64::from(u32::from_be_bytes(head[..4].try_into().ok()?)), 8);
        if length == 1 {
            let mut long = [0; 8];
            file.read_exact_at(&mut long, from + 8).ok()?;
            (length, skip) = (u64::from_be_bytes(long), 16);
        } else if length == 0 {
            length = to - from;
        }
        let end = from.checked_add(length)?;
        if length < skip || end > to {
            return None;
        }
        if head[4..] == *name {
            return Some((from + skip, end));
        }
        from = end;
    }
    None
}

/// 開いた動画。
pub(crate) struct Opened {
    pub id: String,
    session: String,
    file: File,
    stamp: String,
    pub size: u64,
    pub format: Format,
    closed: watch::Sender<bool>,
}

impl Opened {
    /// `from` から `length` バイトを読みます（止まって待つ）。閉じた・元のファイルが変わった・消えたなら `None` です。
    pub(crate) fn read(&self, from: u64, length: u64) -> Option<Vec<u8>> {
        let mut data = vec![0; usize::try_from(length).ok()?];
        self.file.read_exact_at(&mut data, from).ok()?;
        self.fresh().then_some(data)
    }

    fn fresh(&self) -> bool {
        !*self.closed.borrow()
            && self.file.metadata().is_ok_and(|meta| {
                meta.nlink() > 0 && crate::remote_files::stamp(&meta) == self.stamp
            })
    }
}

/// 送っている間だけ持つ許可。落とすと、同時に送る数から外れます。
pub(crate) struct Sending {
    media: Arc<Media>,
    session: String,
}

impl Drop for Sending {
    fn drop(&mut self) {
        let mut shelf = self.media.shelf();
        if let Some(at) = shelf.sending.iter().position(|one| *one == self.session) {
            shelf.sending.swap_remove(at);
        }
    }
}

/// 閉じられるまで待つ。
async fn closing(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

#[derive(Default)]
struct Shelf {
    /// 待ち受けが終わった（もう開かせない）。
    ended: bool,
    /// 開いている動画（開いた順）。
    opened: Vec<Arc<Opened>>,
    /// 送っているセッション（送っている数だけ並ぶ）。
    sending: Vec<String>,
}

/// 開いている動画の一覧。
pub(crate) struct Media {
    shelf: Mutex<Shelf>,
    stall: Duration,
    look: Duration,
}

impl Default for Media {
    fn default() -> Self {
        Self::timed(STALL, LOOK)
    }
}

impl Media {
    /// 待つ時間を決めた一覧（テストで短くする）。
    pub(crate) fn timed(stall: Duration, look: Duration) -> Self {
        Self {
            shelf: Mutex::default(),
            stall,
            look,
        }
    }

    fn shelf(&self) -> MutexGuard<'_, Shelf> {
        self.shelf.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 動画を開き、URL を返します（ファイルを読むので、待ち受けの糸の外で呼ぶ）。
    pub(crate) fn open(
        &self,
        session: &str,
        workspace: Option<&Workspace>,
        message: &Value,
    ) -> Result<Value, Failure> {
        let path = message["path"].as_str().ok_or(Failure::BadRequest)?;
        let path = watch_target(workspace, path)?;
        let (file, size) = post_file::open_file(&path).map_err(|_| {
            if path.exists() {
                Failure::Failed
            } else {
                Failure::NotFound
            }
        })?;
        let video = Video::of(&file, size).ok_or(Failure::WrongKind)?;
        let stamp = crate::remote_files::stamp(&file.metadata().map_err(|_| Failure::Failed)?);
        let mut secret = [0; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| Failure::Failed)?;
        let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);
        let opened = Arc::new(Opened {
            id: id.clone(),
            session: session.to_owned(),
            file,
            stamp,
            size,
            format: video.format,
            closed: watch::Sender::new(false),
        });
        let mine: Vec<String> = self
            .shelf()
            .opened
            .iter()
            .filter(|one| one.session == session)
            .map(|one| one.id.clone())
            .collect();
        if mine.len() >= MAX_OPEN {
            let old = &mine[..=mine.len() - MAX_OPEN];
            self.drop_where(|one| old.contains(&one.id));
        }
        let mut shelf = self.shelf();
        if shelf.ended {
            return Err(Failure::Failed);
        }
        shelf.opened.push(opened);
        drop(shelf);
        Ok(json!({ "id": id, "url": format!("/media/{id}") }))
    }

    /// 閉じます。送っている途中の物も、次に読むところで止まります。
    pub(crate) fn close(&self, session: &str, id: &str) {
        self.drop_where(|one| one.session == session && one.id == id);
    }

    /// 全部を閉じ、もう開かせません（リモート操作をオフにした・待ち受けを始め直した）。
    pub(crate) fn end(&self) {
        self.shelf().ended = true;
        self.drop_where(|_| true);
    }

    /// セッションが捨てられるか期限が切れたら、その動画を閉じます。動画が閉じられるまで続きます。
    pub(crate) async fn watch(
        self: Arc<Self>,
        session: String,
        id: String,
        mut dropped: watch::Receiver<()>,
        alive: impl Fn(&str) -> bool,
    ) {
        // ファイルを持ち続けないよう、閉じた知らせだけを持つ
        let Some(mut closed) = self
            .shelf()
            .opened
            .iter()
            .find(|one| one.id == id)
            .map(|one| one.closed.subscribe())
        else {
            return;
        };
        while alive(&session) {
            tokio::select! {
                () = closing(&mut closed) => return,
                Ok(()) = dropped.changed() => {}
                () = tokio::time::sleep(self.look) => {}
            }
        }
        self.close(&session, &id);
    }

    /// `from` から `length` バイトを、受け取られるのに合わせて少しずつ読んで流します。閉じた・セッションが切れた・元のファイルが
    /// 変わった・受け取りが進まないときは途中で終わり、流れは失敗になります（長さが足りないと相手に分かる）。
    pub(crate) fn stream(
        self: &Arc<Self>,
        opened: Arc<Opened>,
        sending: Sending,
        (mut from, length): (u64, u64),
        alive: impl Fn(&str) -> bool + Send + 'static,
    ) -> impl futures_util::Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static {
        let (give, taken) = mpsc::channel(1);
        let stall = self.stall;
        // 受け取りが止まった接続は、応答の側が呼ばれなくなる。止めどきを見られるよう、読むのは別のタスクで行う
        tokio::spawn(async move {
            let _sending = sending;
            let mut closed = opened.closed.subscribe();
            let mut left = length;
            while left > 0 && alive(&opened.session) {
                let size = left.min(CHUNK_BYTES);
                let file = opened.clone();
                let read = tokio::task::spawn_blocking(move || file.read(from, size)).await;
                let Ok(Some(data)) = read else {
                    return;
                };
                tokio::select! {
                    given = tokio::time::timeout(stall, give.send(data)) => {
                        if !matches!(given, Ok(Ok(()))) {
                            return;
                        }
                    }
                    () = closing(&mut closed) => return,
                }
                from += size;
                left -= size;
            }
        });
        futures_util::stream::try_unfold((taken, length), |(mut taken, left)| async move {
            if left == 0 {
                return Ok(None);
            }
            let data: Vec<u8> = taken
                .recv()
                .await
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::ConnectionAborted))?;
            let left = left - data.len() as u64;
            Ok(Some((data, (taken, left))))
        })
    }

    /// 開いている数と、送っている数。
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let shelf = self.shelf();
        (shelf.opened.len(), shelf.sending.len())
    }

    fn drop_where(&self, gone: impl Fn(&Opened) -> bool) {
        self.shelf().opened.retain(|one| {
            let gone = gone(one);
            if gone {
                one.closed.send_replace(true);
            }
            !gone
        });
    }

    /// そのセッションが開いた動画。ファイルが変わっていれば閉じて `None` です。
    pub(crate) fn get(&self, session: &str, id: &str) -> Option<Arc<Opened>> {
        let found = self
            .shelf()
            .opened
            .iter()
            .find(|one| one.id == id && one.session == session)
            .cloned()?;
        if !found.fresh() {
            self.close(session, id);
            return None;
        }
        Some(found)
    }

    /// 送り始めます。同時に送る数が上限なら `None` です。
    pub(crate) fn send(self: &Arc<Self>, session: &str) -> Option<Sending> {
        let mut shelf = self.shelf();
        let mine = shelf.sending.iter().filter(|one| *one == session).count();
        if mine >= MAX_SENDING_EACH || shelf.sending.len() >= MAX_SENDING {
            return None;
        }
        shelf.sending.push(session.to_owned());
        Some(Sending {
            media: self.clone(),
            session: session.to_owned(),
        })
    }
}

/// 送る範囲。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Span {
    Whole,
    /// 始まりと終わり（終わりも含む）。
    Part(u64, u64),
    /// ファイルの外。
    Outside,
}

impl Span {
    /// `Range` のヘッダーから決めます。複数の範囲と読めない形は、全体を送ります（RFC 9110 の 14.2。Range は無視してよい）。
    pub(crate) fn of(range: Option<&str>, size: u64) -> Self {
        let number = |text: &str| -> Option<u64> {
            let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
            digits.then(|| text.parse().unwrap_or(u64::MAX))
        };
        let Some((unit, asked)) = range.and_then(|range| range.split_once('=')) else {
            return Self::Whole;
        };
        let Some((from, to)) = asked.trim().split_once('-') else {
            return Self::Whole;
        };
        if !unit.trim().eq_ignore_ascii_case("bytes") {
            return Self::Whole;
        }
        let (from, to) = match (number(from), number(to)) {
            (Some(from), Some(to)) if from <= to => (from, to),
            (Some(from), None) if to.is_empty() => (from, u64::MAX),
            (None, Some(last)) if from.is_empty() => {
                if last == 0 {
                    return Self::Outside;
                }
                (size.saturating_sub(last), u64::MAX)
            }
            _ => return Self::Whole,
        };
        if from >= size {
            return Self::Outside;
        }
        Self::Part(from, to.min(size - 1))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend(name);
        out.extend(body);
        out
    }

    /// 小さな MP4（`moov` は本体の後ろ。長さは 65.4 秒、本体は `body`）。
    pub(crate) fn movie(brand: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut head = vec![0; 100];
        head[12..16].copy_from_slice(&1000u32.to_be_bytes());
        head[16..20].copy_from_slice(&65_400u32.to_be_bytes());
        [
            boxed(b"ftyp", &[&brand[..], &[0; 4]].concat()),
            boxed(b"mdat", body),
            boxed(b"moov", &boxed(b"mvhd", &head)),
        ]
        .concat()
    }

    fn look(bytes: &[u8]) -> Option<Video> {
        let dir = tempfile::tempdir().unwrap();
        // 種類は名前で決めない
        let path = dir.path().join("a.txt");
        std::fs::write(&path, bytes).unwrap();
        Video::look(&path)
    }

    #[test]
    fn 動画の形式は中身で決め_mp4_と_mov_は長さも分かる() {
        let seen = look(&movie(b"isom", &[1; 5000])).unwrap();
        assert_eq!((seen.format, seen.seconds), (Format::Mp4, Some(65)));
        assert!(seen.note().ends_with(" · 1:05"), "{}", seen.note());
        assert_eq!(look(&movie(b"qt  ", b"")).unwrap().format, Format::Mov);
        let ebml = |kind: &[u8]| {
            let mut out = b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82".to_vec();
            out.push(0x80 + u8::try_from(kind.len()).unwrap());
            out.extend(kind);
            out
        };
        let webm = look(&ebml(b"webm")).unwrap();
        assert_eq!((webm.format, webm.seconds), (Format::WebM, None));
        assert_eq!(look(&ebml(b"matroska")), None);
        for other in [
            &b"<html><script>alert(1)</script>"[..],
            b"",
            b"RIFF\0\0\0\0AVI LIST",
            b"\0\0\0\x18ftypheic",
            b"\0\0\0\x18ftypM4A ",
        ] {
            assert_eq!(look(other), None);
        }
        assert_eq!(length_text(3723), "1:02:03");
        assert_eq!(length_text(9), "0:09");
    }

    #[test]
    fn 長さの見出しが壊れていても_止まらず長さ無しで開ける() {
        let good = movie(b"isom", b"body");
        for cut in 12..good.len() {
            let _ = look(&good[..cut]);
        }
        let seconds = |tail: &[u8]| {
            let ftyp = boxed(b"ftyp", b"isom\0\0\0\0");
            look(&[&ftyp, tail].concat()).unwrap().seconds
        };
        // 大きさが 0 バイト・ファイルより大きい・桁があふれる・見出しが多すぎる
        assert_eq!(seconds(b"\0\0\0\x04moov"), None);
        assert_eq!(seconds(b"\xff\xff\xff\xffmoov"), None);
        assert_eq!(
            seconds(b"\0\0\0\x01moov\xff\xff\xff\xff\xff\xff\xff\xff"),
            None
        );
        assert_eq!(seconds(&boxed(b"free", b"").repeat(100_000)), None);
        assert_eq!(seconds(&boxed(b"moov", &boxed(b"mvhd", &[0; 100]))), None);
        assert_eq!(seconds(&boxed(b"moov", &boxed(b"mvhd", b"\x01"))), None);
    }

    #[test]
    fn 範囲は_1_つだけ受け_読めない形は全体を送る() {
        let of = |range: &str| Span::of(Some(range), 100);
        assert_eq!(Span::of(None, 100), Span::Whole);
        assert_eq!(of("bytes=0-1"), Span::Part(0, 1));
        assert_eq!(of("Bytes=90-"), Span::Part(90, 99));
        assert_eq!(of("bytes=90-500"), Span::Part(90, 99));
        assert_eq!(of("bytes=-10"), Span::Part(90, 99));
        assert_eq!(of("bytes=-500"), Span::Part(0, 99));
        assert_eq!(of("bytes=0-99999999999999999999999"), Span::Part(0, 99));
        for outside in ["bytes=100-", "bytes=-0", "bytes=99999999999999999999999-"] {
            assert_eq!(of(outside), Span::Outside, "{outside}");
        }
        for whole in [
            "bytes=5-1",
            "bytes=0-1,5-6",
            "bytes=-",
            "bytes=a-b",
            "bytes=+1-2",
            "items=0-1",
            "0-1",
        ] {
            assert_eq!(of(whole), Span::Whole, "{whole}");
        }
        assert_eq!(Span::of(Some("bytes=0-"), 0), Span::Outside);
    }

    #[test]
    fn 開いた動画は同じセッションだけが読め_古い物は閉じ_終わったら開かせない() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(dir.path().join("a.mp4"), movie(b"isom", b"body")).unwrap();
        std::fs::write(dir.path().join("page.mp4"), "<html></html>").unwrap();
        let media = Arc::new(Media::default());
        let open = |session: &str, path: &str| {
            media
                .open(session, Some(&workspace), &json!({ "path": path }))
                .map(|value| value["id"].as_str().unwrap().to_owned())
        };
        let first = open("s1", "a.mp4").unwrap();
        assert!(media.get("s1", &first).is_some());
        assert!(media.get("s2", &first).is_none());
        // 開ける場所は、ファイルを読む頼みと同じ
        assert_eq!(open("s1", "../a.mp4"), Err(Failure::Outside));
        assert_eq!(open("s1", "none.mp4"), Err(Failure::NotFound));
        assert_eq!(open("s1", "page.mp4"), Err(Failure::WrongKind));
        assert_eq!(
            media.open("s1", None, &json!({ "path": "a.mp4" })),
            Err(Failure::NoWorkspace)
        );
        // ほかのセッションからは閉じられない
        media.close("s2", &first);
        assert!(media.get("s1", &first).is_some());
        let held = media.get("s1", &first).unwrap();
        let more: Vec<String> = (0..MAX_OPEN)
            .map(|_| open("s1", "a.mp4").unwrap())
            .collect();
        assert!(media.get("s1", &first).is_none());
        assert_eq!(held.read(0, 4), None, "閉じたら、送っている途中でも止まる");
        assert!(more.iter().all(|id| media.get("s1", id).is_some()));

        // 同時に送る数は、セッションごとと全体で限り、終われば戻る
        let sending: Vec<_> = (0..MAX_SENDING_EACH)
            .map(|_| media.send("s1").unwrap())
            .collect();
        assert!(media.send("s1").is_none());
        let others: Vec<_> = (0..MAX_SENDING - MAX_SENDING_EACH)
            .map(|_| media.send("s2").unwrap())
            .collect();
        assert!(media.send("s3").is_none());
        drop((sending, others));
        assert!(media.send("s1").is_some());
        media.end();
        assert_eq!(media.counts().0, 0);
        assert_eq!(open("s1", "a.mp4"), Err(Failure::Failed));
    }

    #[test]
    fn リンクは先の動画を開き_あとで指す先を替えても混ざらず_名前付きパイプは待たずに断る() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let first = outside.path().join("first.mp4");
        std::fs::write(&first, movie(b"isom", b"1111")).unwrap();
        std::fs::write(outside.path().join("next.mp4"), movie(b"isom", b"2222")).unwrap();
        let link = dir.path().join("link.mp4");
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let media = Media::default();
        let open = |path: &str| media.open("s", Some(&workspace), &json!({ "path": path }));
        let made = open("link.mp4").unwrap();
        let held = media.get("s", made["id"].as_str().unwrap()).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(outside.path().join("next.mp4"), &link).unwrap();
        // ftyp（16 バイト）と mdat の見出し（8 バイト）の後ろが本体
        assert_eq!(held.read(24, 4).unwrap(), b"1111");
        // 先が無いリンクと、ファイルでない物
        std::os::unix::fs::symlink("none", dir.path().join("broken.mp4")).unwrap();
        assert_eq!(open("broken.mp4"), Err(Failure::NotFound));
        assert_eq!(open("."), Err(Failure::Failed));
        let pipe = dir.path().join("pipe.mp4");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        assert_eq!(open("pipe.mp4"), Err(Failure::Failed));
    }

    #[test]
    fn 開いたあとに書き換えた_消した_入れ替えた動画は読ませない() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let path = dir.path().join("a.mp4");
        type Change = fn(&Path);
        let changes: [Change; 3] = [
            |path| {
                use std::io::Write as _;
                let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                file.write_all(b"more").unwrap();
            },
            |path| std::fs::remove_file(path).unwrap(),
            |path| {
                let other = path.with_extension("new");
                std::fs::write(&other, "ほかの中身").unwrap();
                std::fs::rename(other, path).unwrap();
            },
        ];
        for change in changes {
            std::fs::write(&path, movie(b"isom", b"body")).unwrap();
            let media = Media::default();
            let made = media
                .open("s", Some(&workspace), &json!({ "path": "a.mp4" }))
                .unwrap();
            let id = made["id"].as_str().unwrap();
            let held = media.get("s", id).unwrap();
            assert!(held.read(0, 4).is_some());
            change(&path);
            assert_eq!(held.read(0, 4), None);
            assert!(media.get("s", id).is_none());
        }
    }
}
