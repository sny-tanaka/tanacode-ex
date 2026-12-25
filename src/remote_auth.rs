//! 遠隔操作（スマホの画面）の本人確認。tanacode の `remote-auth.ts`（main 側）と、遠隔サーバーが
//! 受け持っていたパスキー（WebAuthn）の検証を、1 つにまとめたものです。
//!
//! - 登録: Mac の「端末を追加」で 8 桁の登録のコードを作る（10 分）→ スマホがコードを打つ（`pair_begin`）→
//!   スマホがパスキーを作り、束縛の鍵（ブラウザが作る、取り出せない P-256 の鍵）の署名と一緒に送る（`pair_finish`）→
//!   こちらが、自分の乱数と公開鍵から確認の数字（6 桁）を作ってスマホに出させる → 持ち主が Mac でその数字を打って
//!   承認する（`approve`）→ 登録の一覧（データベース）に書く。
//! - ログイン: 乱数（`challenge`）に、パスキー（Face ID など）と束縛の鍵の両方で署名させる。両方が正しければ
//!   セッションを作り、Cookie に入れる秘密を返す（こちらは秘密の SHA-256 だけを控える）。
//! - つなぐとき: Cookie のセッションの登録の束縛の鍵で、もう一度乱数に署名させてから、WebSocket の券を出す
//!   （Cookie だけを盗んだ相手は、つなげない）。
//!
//! パスキーは ES256（P-256）だけを受けます。証明（attestation）は確かめません（どの機器で作ったかは問わず、
//! Mac での承認で本人を確かめるため）。

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SecureRandom as _;
use ring::{digest, hmac, signature};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// 登録の受付の長さ。
pub(crate) const PAIRING_MS: i64 = 10 * 60 * 1000;
/// 間違った登録のコードを試せる回数（`PAIRING_ATTEMPT_WINDOW_MS` あたり）。超えたら、その間は正しいコードも受けない。
pub(crate) const PAIRING_ATTEMPTS: usize = 5;
pub(crate) const PAIRING_ATTEMPT_WINDOW_MS: i64 = 60 * 1000;
/// 署名させる乱数の期限。
pub(crate) const CHALLENGE_MS: i64 = 60 * 1000;
/// セッションの長い方の期限と、使わない時間の期限。
pub(crate) const SESSION_MS: i64 = 12 * 60 * 60 * 1000;
pub(crate) const IDLE_MS: i64 = 30 * 60 * 1000;
/// WebSocket の券の期限と、1 つのセッションが同時に持てる券の数（古いものから捨てる）。
pub(crate) const TICKET_MS: i64 = 30 * 1000;
pub(crate) const TICKETS_PER_SESSION: usize = 4;
/// つなぐときの束縛の鍵の署名が、この長さの間にこの回数だけ続けて違ったら、Mac に知らせる。
pub(crate) const TICKET_FAILURES_BEFORE_NOTICE: usize = 3;
pub(crate) const TICKET_FAILURE_WINDOW_MS: i64 = 10 * 60 * 1000;
/// パスキーでのログインに続けて失敗したら待たせる（回数と、待つ長さの最初と上限）。
pub(crate) const LOGIN_FAILURES_BEFORE_WAIT: u32 = 5;
const LOGIN_WAIT_MS: i64 = 60 * 1000;
const LOGIN_WAIT_MAX_MS: i64 = 15 * 60 * 1000;

/// 登録した端末の表。
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS remote_devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER,
    -- パスキーの ID（base64url）と公開鍵（P-256 の圧縮しない点、65 バイト）と数え
    credential_id TEXT NOT NULL UNIQUE,
    public_key BLOB NOT NULL,
    counter INTEGER NOT NULL DEFAULT 0,
    -- 束縛の鍵の公開鍵（P-256 の圧縮しない点、65 バイト）
    binding_key BLOB NOT NULL,
    -- プッシュ通知の購読（`PushSubscription.toJSON()` の形の JSON）。受け取らない端末は NULL
    push_subscription TEXT
);
CREATE TABLE IF NOT EXISTS remote_log (
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    name TEXT
);
";

/// 登録した端末（Mac の一覧に出すもの。鍵は出さない）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Device {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) created_at: i64,
    pub(crate) last_used_at: Option<i64>,
}

#[derive(Clone)]
struct Stored {
    device: Device,
    credential_id: String,
    public_key: Vec<u8>,
    counter: u32,
    binding_key: Vec<u8>,
}

/// Mac に知らせ、記録に残すこと。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Notice {
    Login(String),
    LoginFailures(String),
    TicketFailures(String),
    PairingApproved(String),
    PairingRejected(String),
    /// 登録のコードが 2 回使われた（盗み見られたかもしれない）ので、受付を取りやめた。
    PairingHijack,
    DeviceRemoved(String),
    DisconnectAll,
}

impl Notice {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Notice::Login(_) => "login",
            Notice::LoginFailures(_) => "login-failures",
            Notice::TicketFailures(_) => "ticket-failures",
            Notice::PairingApproved(_) => "pairing-approved",
            Notice::PairingRejected(_) => "pairing-rejected",
            Notice::PairingHijack => "pairing-hijack",
            Notice::DeviceRemoved(_) => "device-removed",
            Notice::DisconnectAll => "disconnect-all",
        }
    }

    pub(crate) fn name(&self) -> Option<&str> {
        match self {
            Notice::Login(n)
            | Notice::LoginFailures(n)
            | Notice::TicketFailures(n)
            | Notice::PairingApproved(n)
            | Notice::PairingRejected(n)
            | Notice::DeviceRemoved(n) => Some(n),
            Notice::PairingHijack | Notice::DisconnectAll => None,
        }
    }
}

/// 遠隔操作の記録（Mac の一覧に新しいものから出す）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LogEntry {
    pub(crate) at: i64,
    pub(crate) kind: String,
    pub(crate) name: Option<String>,
}

/// 承認を待っている登録の頼み（Mac に出す。確認の数字は出さない。スマホに出た数字を人が打つ）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingPairing {
    pub(crate) request_id: String,
    pub(crate) name: String,
}

/// 登録の受付の様子（Mac に出す）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PairingView {
    pub(crate) code: String,
    pub(crate) until: i64,
    pub(crate) pending: Vec<PendingPairing>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PairState {
    Pending,
    Approved,
    Rejected,
}

impl PairState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PairState::Pending => "pending",
            PairState::Approved => "approved",
            PairState::Rejected => "rejected",
        }
    }
}

struct Pending {
    name: String,
    number: String,
    credential_id: String,
    public_key: Vec<u8>,
    counter: u32,
    binding_key: Vec<u8>,
    state: PairState,
}

struct Pairing {
    pairing_id: String,
    code: String,
    until: i64,
    closed: bool,
    failures: Vec<i64>,
    secret: [u8; 32],
    user_id: String,
    /// パスキーを作るときの乱数と、束縛の鍵に署名させる乱数（`pair_begin` で作る）。
    challenge: Option<String>,
    pending: Vec<(String, Pending)>,
}

/// スマホに返す、登録を始めるのに要るもの。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PairBegin {
    pub(crate) pairing_id: String,
    pub(crate) user_id: String,
    /// パスキーの challenge（base64url の元の文字列）と、束縛の鍵に署名させる文字列を兼ねる。
    pub(crate) challenge: String,
}

/// スマホから届く、作ったパスキーと束縛の鍵。
pub(crate) struct PairFinish<'a> {
    pub(crate) pairing_id: &'a str,
    /// パスキーを作ったときの clientDataJSON と attestationObject（どちらも base64url）。
    pub(crate) client_data: &'a str,
    pub(crate) attestation: &'a str,
    /// 束縛の鍵の公開鍵（JWK の x と y。base64url）と、`challenge` への署名（r||s。base64url）。
    pub(crate) binding_x: &'a str,
    pub(crate) binding_y: &'a str,
    pub(crate) binding_signature: &'a str,
    pub(crate) name: &'a str,
}

/// スマホから届く、ログインの署名。
pub(crate) struct LoginProof<'a> {
    pub(crate) challenge: &'a str,
    /// パスキーの ID と、clientDataJSON・authenticatorData・署名（どれも base64url）。
    pub(crate) credential_id: &'a str,
    pub(crate) client_data: &'a str,
    pub(crate) authenticator_data: &'a str,
    pub(crate) signature: &'a str,
    pub(crate) binding_signature: &'a str,
}

/// ログインしてできたもの。`token` は Cookie に入れる秘密。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoggedIn {
    pub(crate) token: String,
    pub(crate) max_age_seconds: i64,
}

struct Session {
    token_hash: [u8; 32],
    device_id: String,
    expires_at: i64,
    last_active: i64,
}

struct Ticket {
    value: String,
    session_id: String,
    until: i64,
}

/// 断る理由（スマホに出す。こちらの中身は漏らさない短い言葉）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Refusal {
    NotOpen,
    TooManyAttempts,
    WrongCode,
    Cancelled,
    BadCredential,
    BadSignature,
    UnknownChallenge,
    UnknownDevice,
    /// 端末の登録を読めなかった（登録が無いとは限らない）。
    Unreadable,
    UnknownSession,
    /// 続けて失敗したので待たせている（秒）。
    Wait(i64),
}

/// どこから届いたかを決めるもの（公開する URL から作る）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RelyingParty {
    /// `https://mac.example.ts.net` のような origin（末尾の / なし）。
    pub(crate) origin: String,
    /// パスキーの rpId（origin のホスト名）。
    pub(crate) id: String,
}

impl RelyingParty {
    /// 公開する URL（https）から作る。https でない・ホストが無い・ポートや経路の後ろに余分があるものも、origin だけを取る。
    pub(crate) fn from_url(url: &str) -> Option<Self> {
        let rest = url.trim().strip_prefix("https://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        let host = match authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(']') || host.ends_with(']') => {
                port.parse::<u16>().ok()?;
                host
            }
            _ => authority,
        };
        let host = host.to_ascii_lowercase();
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        {
            return None;
        }
        Some(Self {
            origin: format!("https://{}", authority.to_ascii_lowercase()),
            id: host,
        })
    }
}

/// 遠隔操作の本人確認の全部。待ち受け（HTTP の各リクエスト）と Mac の画面の両方から使うので、`RemoteAuth`
/// （`Arc<Mutex<…>>`）で包んで渡します。
pub(crate) struct AuthState {
    conn: rusqlite::Connection,
    pairing: Option<Pairing>,
    challenge_key: hmac::Key,
    used_challenges: HashMap<String, i64>,
    sessions: HashMap<String, Session>,
    /// 登録を解除した端末のセッション（Cookie の秘密のハッシュと期限）。その端末に、解除されたことを伝えるために残す。
    removed: HashMap<[u8; 32], i64>,
    tickets: Vec<Ticket>,
    ticket_failures: HashMap<String, Vec<i64>>,
    login_failures: HashMap<String, (u32, i64)>,
    notices: Vec<Notice>,
    /// セッションを捨てたことの知らせ（開いている動画を閉じる）。
    dropped: tokio::sync::watch::Sender<()>,
    now: fn() -> i64,
}

/// 共有する本人確認。
#[derive(Clone)]
pub(crate) struct RemoteAuth(Arc<Mutex<AuthState>>);

impl RemoteAuth {
    /// アプリのデータベースを開きます。表は `Db::open` が作ってあるものとします。
    pub(crate) fn open(path: &std::path::Path) -> rusqlite::Result<Self> {
        let conn = rusqlite::Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self::with_conn(conn, now_ms))
    }

    /// メモリの上だけの置き場（データ領域が無いときと、テスト）。
    pub(crate) fn memory() -> Self {
        Self::memory_at(now_ms)
    }

    pub(crate) fn memory_at(now: fn() -> i64) -> Self {
        let conn =
            rusqlite::Connection::open_in_memory().expect("メモリの上のデータベースは開ける");
        conn.execute_batch(SCHEMA)
            .expect("リモート操作の表は作れる");
        Self::with_conn(conn, now)
    }

    fn with_conn(conn: rusqlite::Connection, now: fn() -> i64) -> Self {
        let mut key = [0u8; 32];
        fill(&mut key);
        Self(Arc::new(Mutex::new(AuthState {
            conn,
            pairing: None,
            challenge_key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            used_challenges: HashMap::new(),
            sessions: HashMap::new(),
            removed: HashMap::new(),
            tickets: Vec::new(),
            ticket_failures: HashMap::new(),
            login_failures: HashMap::new(),
            notices: Vec::new(),
            dropped: tokio::sync::watch::Sender::new(()),
            now,
        })))
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, AuthState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// テストで、ほかの糸が鍵を持っていないかを確かめる（鍵を持つ順のテスト）。
    #[cfg(test)]
    pub(crate) fn is_locked(&self) -> bool {
        matches!(self.0.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    /// テストで、登録した端末の行を足す（購読を置いた端末として）。
    #[cfg(test)]
    pub(crate) fn add_test_device(
        &self,
        id: &str,
        subscription: Option<&crate::remote_push::Subscription>,
    ) {
        self.lock()
            .conn
            .execute(
                "INSERT INTO remote_devices
                 (id, name, created_at, credential_id, public_key, binding_key, push_subscription)
                 VALUES (?1, 'iPhone', 1, ?1, x'04', x'04', ?2)",
                rusqlite::params![id, subscription.map(|s| s.to_json().to_string())],
            )
            .expect("テストの端末を足せる");
    }
}

impl AuthState {
    fn now(&self) -> i64 {
        (self.now)()
    }

    // --- Mac の側 ---

    /// Mac の「端末を追加」。前の受付は捨てる。
    pub(crate) fn start_pairing(&mut self) -> PairingView {
        let mut digits = [0u8; 4];
        fill(&mut digits);
        let code = format!("{:08}", u32::from_be_bytes(digits) % 100_000_000);
        let mut secret = [0u8; 32];
        fill(&mut secret);
        self.pairing = Some(Pairing {
            pairing_id: random_id(16),
            code,
            until: self.now() + PAIRING_MS,
            closed: false,
            failures: Vec::new(),
            secret,
            user_id: random_id(16),
            challenge: None,
            pending: Vec::new(),
        });
        self.pairing_view().expect("始めたばかりの受付はある")
    }

    pub(crate) fn cancel_pairing(&mut self) {
        self.pairing = None;
    }

    pub(crate) fn pairing_view(&mut self) -> Option<PairingView> {
        let p = self.open_pairing()?;
        Some(PairingView {
            code: p.code.clone(),
            until: p.until,
            pending: p
                .pending
                .iter()
                .filter(|(_, x)| x.state == PairState::Pending)
                .map(|(id, x)| PendingPairing {
                    request_id: id.clone(),
                    name: x.name.clone(),
                })
                .collect(),
        })
    }

    /// Mac で、スマホに出た確認の数字を打って承認する。数字が違えば断る（その頼みは取りやめ）。承認したら受付を閉じる。
    pub(crate) fn approve(&mut self, request_id: &str, number: &str) -> bool {
        let now = self.now();
        let Some(p) = self.open_pairing() else {
            return false;
        };
        let Some((_, pending)) = p
            .pending
            .iter_mut()
            .find(|(id, x)| id == request_id && x.state == PairState::Pending)
        else {
            return false;
        };
        if !same_text(&pending.number, number.trim()) {
            pending.state = PairState::Rejected;
            let name = pending.name.clone();
            close_answered(p, now);
            self.notify(Notice::PairingRejected(name));
            return false;
        }
        let stored = Stored {
            device: Device {
                id: random_id(16),
                name: pending.name.clone(),
                created_at: now,
                last_used_at: None,
            },
            credential_id: pending.credential_id.clone(),
            public_key: pending.public_key.clone(),
            counter: pending.counter,
            binding_key: pending.binding_key.clone(),
        };
        let written = self
            .conn
            .execute(
                "INSERT INTO remote_devices (id, name, created_at, last_used_at, credential_id,
                    public_key, counter, binding_key)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    stored.device.id,
                    stored.device.name,
                    stored.device.created_at,
                    stored.credential_id,
                    stored.public_key,
                    stored.counter,
                    stored.binding_key,
                ],
            )
            .is_ok();
        let p = self.pairing.as_mut().expect("上で受付を確かめた");
        let (_, pending) = p
            .pending
            .iter_mut()
            .find(|(id, _)| id == request_id)
            .expect("上で頼みを確かめた");
        // 書けてから承認の印を付ける（書けなければ、スマホには承認と出さない）
        if !written {
            return false;
        }
        pending.state = PairState::Approved;
        let name = pending.name.clone();
        close_answered(p, now);
        self.notify(Notice::PairingApproved(name));
        true
    }

    pub(crate) fn reject(&mut self, request_id: &str) {
        let now = self.now();
        let Some(p) = self.open_pairing() else {
            return;
        };
        let Some((_, pending)) = p
            .pending
            .iter_mut()
            .find(|(id, x)| id == request_id && x.state == PairState::Pending)
        else {
            return;
        };
        pending.state = PairState::Rejected;
        let name = pending.name.clone();
        close_answered(p, now);
        self.notify(Notice::PairingRejected(name));
    }

    /// 登録した端末（新しいものから）。
    pub(crate) fn devices(&self) -> Vec<Device> {
        self.stored()
            .into_iter()
            .map(|stored| stored.device)
            .collect()
    }

    /// 登録を取り消す。その端末のセッションと券も捨てる。
    pub(crate) fn remove_device(&mut self, id: &str) {
        let Some(stored) = self.stored_by(|s| s.device.id == id) else {
            return;
        };
        let _ = self
            .conn
            .execute("DELETE FROM remote_devices WHERE id = ?1", [id]);
        let now = self.now();
        self.removed.retain(|_, until| *until > now);
        self.removed.extend(
            self.sessions
                .values()
                .filter(|session| session.device_id == id)
                .map(|session| (session.token_hash, session.expires_at)),
        );
        self.drop_sessions(|session| session.device_id == id);
        self.notify(Notice::DeviceRemoved(stored.device.name));
    }

    /// Cookie の秘密が、登録を解除した端末のものだったか。
    pub(crate) fn was_removed(&self, token: &str) -> bool {
        let hash = sha256(token.as_bytes());
        self.removed
            .get(&hash)
            .is_some_and(|until| *until > self.now())
    }

    /// Mac の「切断」。セッションと券を全部捨てる（登録は残す）。
    pub(crate) fn disconnect_all(&mut self) {
        self.drop_sessions(|_| true);
        self.notify(Notice::DisconnectAll);
    }

    /// セッションを捨てると起きる知らせ。期限で切れたときは起きないので、待つ側が見直します。
    pub(crate) fn dropped(&self) -> tokio::sync::watch::Receiver<()> {
        self.dropped.subscribe()
    }

    fn drop_sessions(&mut self, which: impl Fn(&Session) -> bool) {
        let dropped: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, session)| which(session))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &dropped {
            self.sessions.remove(id);
        }
        self.tickets
            .retain(|ticket| !dropped.contains(&ticket.session_id));
        self.dropped.send_replace(());
    }

    /// 知らせることを取り出す（Mac の画面が毎回読む）。
    pub(crate) fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// 記録（新しいものから、100 件まで）。
    pub(crate) fn log(&self) -> Vec<LogEntry> {
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT at, kind, name FROM remote_log ORDER BY at DESC, rowid DESC LIMIT 100",
        ) else {
            return Vec::new();
        };
        stmt.query_map([], |row| {
            Ok(LogEntry {
                at: row.get(0)?,
                kind: row.get(1)?,
                name: row.get(2)?,
            })
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    /// いま生きているセッションの数。
    pub(crate) fn session_count(&mut self) -> usize {
        let now = self.now();
        self.sessions.retain(|_, session| alive(session, now));
        self.sessions.len()
    }

    fn notify(&mut self, notice: Notice) {
        let _ = self.conn.execute(
            "INSERT INTO remote_log (at, kind, name) VALUES (?1, ?2, ?3)",
            rusqlite::params![self.now(), notice.kind(), notice.name()],
        );
        // 古い記録は 500 件を超えたら捨てる
        let _ = self.conn.execute(
            "DELETE FROM remote_log WHERE rowid NOT IN
                (SELECT rowid FROM remote_log ORDER BY at DESC, rowid DESC LIMIT 500)",
            [],
        );
        self.notices.push(notice);
        // 画面はこの知らせを毎フレーム取りに来るので、足したらすぐ起こす（次の見回りまで待たせない）。
        crate::wake::wake();
    }

    // --- スマホの側（登録） ---

    /// スマホが打った登録のコードを確かめる。
    pub(crate) fn pair_begin(&mut self, code: &str) -> Result<PairBegin, Refusal> {
        let now = self.now();
        let Some(p) = self.open_pairing() else {
            return Err(Refusal::NotOpen);
        };
        if p.closed {
            return Err(Refusal::NotOpen);
        }
        p.failures.retain(|at| now - at < PAIRING_ATTEMPT_WINDOW_MS);
        if p.failures.len() >= PAIRING_ATTEMPTS {
            return Err(Refusal::TooManyAttempts);
        }
        if !same_text(&p.code, code.trim()) {
            // 間違ったコードは試せる回数に数えるだけ（受付は閉じない。だれでも間違ったコードで登録を潰せないように）
            p.failures.push(now);
            return Err(Refusal::WrongCode);
        }
        if !p.pending.is_empty() {
            // パスキーが届いたあとに正しいコードがまた来た（盗み見られた）。全部を捨てて Mac に知らせる
            self.pairing = None;
            self.notify(Notice::PairingHijack);
            return Err(Refusal::Cancelled);
        }
        // まだ届いていなければ、前の頼みを捨てて入れ替える（Face ID を取りやめて押し直したときなど）
        p.pairing_id = random_id(16);
        let challenge = random_id(32);
        p.challenge = Some(challenge.clone());
        Ok(PairBegin {
            pairing_id: p.pairing_id.clone(),
            user_id: p.user_id.clone(),
            challenge,
        })
    }

    /// 作ったパスキーと束縛の鍵を確かめ、承認待ちにする。確認の数字を返す（スマホに出させる）。
    pub(crate) fn pair_finish(
        &mut self,
        rp: &RelyingParty,
        request: &PairFinish<'_>,
    ) -> Result<(String, String), Refusal> {
        let Some(p) = self.open_pairing() else {
            return Err(Refusal::NotOpen);
        };
        if p.pairing_id != request.pairing_id || !p.pending.is_empty() {
            return Err(Refusal::NotOpen);
        }
        let Some(challenge) = p.challenge.clone() else {
            return Err(Refusal::NotOpen);
        };
        let credential =
            verify_registration(rp, &challenge, request.client_data, request.attestation)
                .ok_or(Refusal::BadCredential)?;
        let binding_key =
            binding_point(request.binding_x, request.binding_y).ok_or(Refusal::BadSignature)?;
        if !verify_binding(&binding_key, &challenge, request.binding_signature) {
            return Err(Refusal::BadSignature);
        }
        p.challenge = None;
        let request_id = random_id(16);
        // 確認の数字は、こちらの乱数と、作られたパスキーと束縛の公開鍵から決める（相手が鍵を選んで望む数字にできないように）
        let key = hmac::Key::new(hmac::HMAC_SHA256, &p.secret);
        let mut ctx = hmac::Context::with_key(&key);
        ctx.update(credential.id.as_bytes());
        ctx.update(b".");
        ctx.update(&binding_key);
        let tag = ctx.sign();
        let bytes = tag.as_ref();
        let number = format!(
            "{:06}",
            u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 1_000_000
        );
        p.pending.push((
            request_id.clone(),
            Pending {
                name: device_name(request.name).unwrap_or_default(),
                number: number.clone(),
                credential_id: credential.id,
                public_key: credential.public_key,
                counter: credential.counter,
                binding_key,
                state: PairState::Pending,
            },
        ));
        Ok((request_id, number))
    }

    /// 承認されたか（スマホが何度か読む）。
    pub(crate) fn pair_status(&mut self, request_id: &str) -> Result<PairState, Refusal> {
        let p = self.open_pairing().ok_or(Refusal::NotOpen)?;
        p.pending
            .iter()
            .find(|(id, _)| id == request_id)
            .map(|(_, x)| x.state)
            .ok_or(Refusal::NotOpen)
    }

    fn open_pairing(&mut self) -> Option<&mut Pairing> {
        let now = self.now();
        if self.pairing.as_ref().is_some_and(|p| p.until <= now) {
            self.pairing = None;
        }
        self.pairing.as_mut()
    }

    // --- スマホの側（ログインと接続） ---

    /// 署名させる乱数。「期限.乱数.HMAC」で、こちらは控えずに届いたものを確かめる。HMAC には用途も混ぜる
    /// （ログイン用を券に、券用をログインに使えないように）。
    pub(crate) fn challenge(&self, purpose: Purpose) -> String {
        let body = format!("{}.{}", self.now() + CHALLENGE_MS, random_id(32));
        let mac = self.challenge_mac(purpose, &body);
        format!("{body}.{mac}")
    }

    fn challenge_mac(&self, purpose: Purpose, body: &str) -> String {
        let tag = hmac::sign(
            &self.challenge_key,
            format!("{}|{body}", purpose.as_str()).as_bytes(),
        );
        URL_SAFE_NO_PAD.encode(tag.as_ref())
    }

    fn valid_challenge(&mut self, challenge: &str, purpose: Purpose) -> bool {
        let now = self.now();
        self.used_challenges.retain(|_, until| *until > now);
        let parts: Vec<&str> = challenge.split('.').collect();
        if parts.len() != 3 || self.used_challenges.contains_key(challenge) {
            return false;
        }
        let Ok(until) = parts[0].parse::<i64>() else {
            return false;
        };
        until > now
            && same_text(
                parts[2],
                &self.challenge_mac(purpose, &format!("{}.{}", parts[0], parts[1])),
            )
    }

    fn use_challenge(&mut self, challenge: &str) {
        let until = challenge
            .split('.')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        self.used_challenges.insert(challenge.to_owned(), until);
    }

    /// パスキーと束縛の鍵の両方の署名を確かめて、セッションを作る。
    pub(crate) fn login(
        &mut self,
        rp: &RelyingParty,
        proof: &LoginProof<'_>,
    ) -> Result<LoggedIn, Refusal> {
        let now = self.now();
        if let Some((count, until)) = self.login_failures.get(proof.credential_id)
            && *count >= LOGIN_FAILURES_BEFORE_WAIT
            && *until > now
        {
            return Err(Refusal::Wait((until - now + 999) / 1000));
        }
        if !self.valid_challenge(proof.challenge, Purpose::Login) {
            return Err(Refusal::UnknownChallenge);
        }
        let (devices, complete) = self.read_devices();
        let found = devices
            .into_iter()
            .find(|s| s.credential_id == proof.credential_id);
        let Some(stored) = found else {
            // `UnknownDevice` を受けたスマホは書きかけを消すので、登録が無いと確かめられたときだけ返す
            return Err(if complete {
                Refusal::UnknownDevice
            } else {
                Refusal::Unreadable
            });
        };
        let counter = verify_assertion(
            rp,
            proof.challenge,
            &stored.public_key,
            stored.counter,
            proof.client_data,
            proof.authenticator_data,
            proof.signature,
        );
        let Some(counter) = counter else {
            self.login_failed(&stored);
            return Err(Refusal::BadSignature);
        };
        if !verify_binding(
            &stored.binding_key,
            proof.challenge,
            proof.binding_signature,
        ) {
            self.login_failed(&stored);
            return Err(Refusal::BadSignature);
        }
        self.login_failures.remove(&stored.credential_id);
        self.use_challenge(proof.challenge);
        let _ = self.conn.execute(
            "UPDATE remote_devices SET counter = ?2, last_used_at = ?3 WHERE id = ?1",
            rusqlite::params![stored.device.id, counter, now],
        );
        let token = random_id(32);
        self.sessions.insert(
            random_id(16),
            Session {
                token_hash: sha256(token.as_bytes()),
                device_id: stored.device.id.clone(),
                expires_at: now + SESSION_MS,
                last_active: now,
            },
        );
        self.notify(Notice::Login(stored.device.name));
        Ok(LoggedIn {
            token,
            max_age_seconds: SESSION_MS / 1000,
        })
    }

    fn login_failed(&mut self, stored: &Stored) {
        let now = self.now();
        let entry = self
            .login_failures
            .entry(stored.credential_id.clone())
            .or_insert((0, now));
        // 長く空いたら数え直す
        if now - entry.1 >= LOGIN_WAIT_MAX_MS && entry.0 >= LOGIN_FAILURES_BEFORE_WAIT {
            *entry = (0, now);
        }
        entry.0 += 1;
        let count = entry.0;
        entry.1 = if count < LOGIN_FAILURES_BEFORE_WAIT {
            now
        } else {
            now + LOGIN_WAIT_MAX_MS
                .min(LOGIN_WAIT_MS << (count - LOGIN_FAILURES_BEFORE_WAIT).min(10))
        };
        if count == LOGIN_FAILURES_BEFORE_WAIT {
            self.notify(Notice::LoginFailures(stored.device.name.clone()));
        }
    }

    /// Cookie の秘密から、生きているセッションを探す（`active` なら使わない時間を数え直す）。
    pub(crate) fn session(&mut self, token: &str, active: bool) -> Option<String> {
        let now = self.now();
        self.sessions.retain(|_, session| alive(session, now));
        let hash = sha256(token.as_bytes());
        let (id, session) = self
            .sessions
            .iter_mut()
            .find(|(_, session)| session.token_hash == hash)?;
        if active {
            session.last_active = now;
        }
        Some(id.clone())
    }

    /// ログアウト。
    pub(crate) fn logout(&mut self, token: &str) {
        if let Some(id) = self.session(token, false) {
            // 端末にはログアウトしたあとも通知の内容が出るので、届けるのをやめる（端末の側の購読は、画面が解除する）
            self.remove_push(&id);
            self.sessions.remove(&id);
            self.dropped.send_replace(());
            self.tickets.retain(|ticket| ticket.session_id != id);
        }
    }

    /// WebSocket の券。そのセッションの登録の束縛の鍵で、券用の乱数に署名してあれば出す。
    pub(crate) fn ticket(
        &mut self,
        token: &str,
        challenge: &str,
        binding_signature: &str,
    ) -> Result<String, Refusal> {
        if !self.valid_challenge(challenge, Purpose::Ticket) {
            return Err(Refusal::UnknownChallenge);
        }
        let session_id = self.session(token, false).ok_or(Refusal::UnknownSession)?;
        let device_id = self.sessions[&session_id].device_id.clone();
        let stored = self
            .stored_by(|s| s.device.id == device_id)
            .ok_or(Refusal::UnknownSession)?;
        if !verify_binding(&stored.binding_key, challenge, binding_signature) {
            self.ticket_failed(&stored.device);
            return Err(Refusal::BadSignature);
        }
        self.ticket_failures.remove(&stored.device.id);
        self.use_challenge(challenge);
        let now = self.now();
        self.tickets.retain(|ticket| ticket.until > now);
        let mine = self
            .tickets
            .iter()
            .filter(|ticket| ticket.session_id == session_id)
            .count();
        if mine >= TICKETS_PER_SESSION
            && let Some(oldest) = self
                .tickets
                .iter()
                .position(|ticket| ticket.session_id == session_id)
        {
            self.tickets.remove(oldest);
        }
        let value = random_id(32);
        self.tickets.push(Ticket {
            value: value.clone(),
            session_id,
            until: now + TICKET_MS,
        });
        Ok(value)
    }

    fn ticket_failed(&mut self, device: &Device) {
        let now = self.now();
        let recent = self.ticket_failures.entry(device.id.clone()).or_default();
        recent.retain(|at| now - at < TICKET_FAILURE_WINDOW_MS);
        recent.push(now);
        if recent.len() >= TICKET_FAILURES_BEFORE_NOTICE {
            // 知らせたら数え直す
            self.ticket_failures.remove(&device.id);
            self.notify(Notice::TicketFailures(device.name.clone()));
        }
    }

    /// 券を使う（1 回だけ）。Cookie のセッションと同じセッションの券なら、そのセッションを返す。
    pub(crate) fn take_ticket(&mut self, ticket: &str, token: &str) -> Option<String> {
        let now = self.now();
        self.tickets.retain(|t| t.until > now);
        let index = self
            .tickets
            .iter()
            .position(|t| same_text(&t.value, ticket))?;
        let taken = self.tickets.remove(index);
        let session_id = self.session(token, false)?;
        (session_id == taken.session_id).then_some(session_id)
    }

    /// そのセッションがまだ生きているか（接続を続けてよいか）。
    pub(crate) fn session_alive(&mut self, session_id: &str) -> bool {
        let now = self.now();
        self.sessions
            .get(session_id)
            .is_some_and(|session| alive(session, now))
    }

    /// 人の操作で使わない時間を数え直す。
    pub(crate) fn touch(&mut self, session_id: &str) {
        let now = self.now();
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.last_active = now;
        }
    }

    fn stored(&self) -> Vec<Stored> {
        self.read_devices().0
    }

    /// 登録した端末と、全部を読めたか。読めない行があっても、ほかの端末は使えるように残りを返します。
    fn read_devices(&self) -> (Vec<Stored>, bool) {
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT id, name, created_at, last_used_at, credential_id, public_key, counter, binding_key
             FROM remote_devices ORDER BY created_at DESC, id",
        ) else {
            return (Vec::new(), false);
        };
        let rows = stmt.query_map([], |row| {
            Ok(Stored {
                device: Device {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    last_used_at: row.get(3)?,
                },
                credential_id: row.get(4)?,
                public_key: row.get(5)?,
                counter: row.get(6)?,
                binding_key: row.get(7)?,
            })
        });
        let Ok(rows) = rows else {
            return (Vec::new(), false);
        };
        let mut complete = true;
        let devices = rows
            .filter_map(|row| {
                complete &= row.is_ok();
                row.ok()
            })
            .collect();
        (devices, complete)
    }

    fn stored_by(&self, which: impl Fn(&Stored) -> bool) -> Option<Stored> {
        self.stored().into_iter().find(which)
    }

    /// そのセッションの端末に、プッシュ通知の購読を置く。どの端末かはセッションから決め、スマホには選ばせない。
    /// セッションが無い・端末の登録が消えていれば `false`。
    pub(crate) fn set_push(
        &mut self,
        session_id: &str,
        subscription: &crate::remote_push::Subscription,
    ) -> bool {
        let Some(device_id) = self.session_device(session_id) else {
            return false;
        };
        self.conn
            .execute(
                "UPDATE remote_devices SET push_subscription = ?2 WHERE id = ?1",
                rusqlite::params![device_id, subscription.to_json().to_string()],
            )
            .is_ok_and(|changed| changed == 1)
    }

    /// そのセッションの端末の購読を外す。外した購読があれば `true`（もともと無ければ `false`）。
    pub(crate) fn remove_push(&mut self, session_id: &str) -> bool {
        let Some(device_id) = self.session_device(session_id) else {
            return false;
        };
        self.conn
            .execute(
                "UPDATE remote_devices SET push_subscription = NULL
                 WHERE id = ?1 AND push_subscription IS NOT NULL",
                [device_id],
            )
            .is_ok_and(|changed| changed == 1)
    }

    /// 生きているセッションの端末。
    pub(crate) fn session_device(&mut self, session_id: &str) -> Option<String> {
        if !self.session_alive(session_id) {
            return None;
        }
        self.sessions
            .get(session_id)
            .map(|session| session.device_id.clone())
    }

    /// 購読のある端末と、その購読。置いた値も、読むときにもう一度確かめる（送り先を変えられていたら使わない）。
    pub(crate) fn push_subscriptions(&self) -> Vec<(String, crate::remote_push::Subscription)> {
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT id, push_subscription FROM remote_devices
             WHERE push_subscription IS NOT NULL ORDER BY created_at DESC, id",
        ) else {
            return Vec::new();
        };
        stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map(|rows| {
            rows.flatten()
                .filter_map(|(id, raw)| {
                    let value = serde_json::from_str(&raw).ok()?;
                    Some((id, crate::remote_push::Subscription::parse(&value)?))
                })
                .collect()
        })
        .unwrap_or_default()
    }

    /// 届かなくなった購読（404・410・受けない送り先）を外す。送っている間にスマホが購読を作り直していたら、
    /// 新しい方は残す（置いた値の送り先が同じときだけ外す。確かめに通らない値でも、送り先で比べる）。
    pub(crate) fn drop_push(&mut self, device_id: &str, endpoint: &str) {
        let _ = self.conn.execute(
            "UPDATE remote_devices SET push_subscription = NULL
             WHERE id = ?1 AND json_valid(push_subscription)
               AND json_extract(push_subscription, '$.endpoint') = ?2",
            [device_id, endpoint],
        );
    }

    /// 全部の端末の購読を外す（送り主の鍵を作り直したとき。前の鍵で作った購読には、もう届かない）。
    pub(crate) fn forget_all_push(&mut self) {
        if let Err(error) = self
            .conn
            .execute("UPDATE remote_devices SET push_subscription = NULL", [])
        {
            eprintln!("プッシュ通知の購読を解除できませんでした: {error}");
        }
    }
}

/// 乱数の用途。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Purpose {
    Login,
    Ticket,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Purpose::Login => "login",
            Purpose::Ticket => "ticket",
        }
    }
}

fn alive(session: &Session, now: i64) -> bool {
    now < session.expires_at && now - session.last_active < IDLE_MS
}

fn close_answered(p: &mut Pairing, now: i64) {
    // 結果はスマホが読むまで 1 分だけ残し、受付はこれ以上の登録を受けない（やり直すときは Mac で始め直す）
    p.until = p.until.min(now + 60 * 1000);
    p.closed = true;
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn fill(bytes: &mut [u8]) {
    ring::rand::SystemRandom::new()
        .fill(bytes)
        .expect("OS の乱数は取れる");
}

fn random_id(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, data).as_ref());
    out
}

fn same_text(a: &str, b: &str) -> bool {
    // ハッシュどうしを比べる（比べる時間から元の文字列の中身は分からない）
    sha256(a.as_bytes()) == sha256(b.as_bytes())
}

fn b64(value: &str) -> Option<Vec<u8>> {
    if value.len() > 64 * 1024 {
        return None;
    }
    URL_SAFE_NO_PAD.decode(value.trim_end_matches('=')).ok()
}

/// 端末の名前を、記録・画面・通知に出せる形にする（制御文字と向きの文字を除き、40 文字まで。空なら None）。
pub(crate) fn device_name(value: &str) -> Option<String> {
    let name: String = value
        .chars()
        .filter(|&c| {
            // 1 行の名前なので、改行も行と段落の区切りも除く。
            !c.is_control()
                && !crate::control_chars::is_bidi_control(c)
                && !matches!(c, '\u{2028}' | '\u{2029}')
        })
        .collect();
    let name: String = name.trim().chars().take(40).collect();
    (!name.is_empty()).then_some(name)
}

/// 束縛の鍵（JWK の x と y）を、圧縮しない点にする。
fn binding_point(x: &str, y: &str) -> Option<Vec<u8>> {
    let (x, y) = (b64(x)?, b64(y)?);
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    let mut point = vec![4u8];
    point.extend(x);
    point.extend(y);
    Some(point)
}

/// 束縛の鍵の署名（ECDSA P-256・SHA-256・r||s）を確かめる。
fn verify_binding(point: &[u8], message: &str, signature_b64: &str) -> bool {
    let Some(sig) = b64(signature_b64) else {
        return false;
    };
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
        .verify(message.as_bytes(), &sig)
        .is_ok()
}

// --- WebAuthn ---

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

struct NewCredential {
    id: String,
    public_key: Vec<u8>,
    counter: u32,
}

/// clientDataJSON を確かめる（型・乱数・origin）。
fn check_client_data(rp: &RelyingParty, kind: &str, challenge: &str, raw: &[u8]) -> bool {
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return false;
    };
    let expected = URL_SAFE_NO_PAD.encode(challenge.as_bytes());
    data["type"] == kind
        && data["challenge"].as_str() == Some(expected.as_str())
        && data["origin"].as_str() == Some(rp.origin.as_str())
        && data["crossOrigin"].as_bool() != Some(true)
}

/// authenticatorData の rpIdHash と旗（人がいて、本人を確かめた）を確かめる。数えを返す。
fn check_auth_data(rp: &RelyingParty, data: &[u8]) -> Option<(u8, u32)> {
    if data.len() < 37 || data[..32] != sha256(rp.id.as_bytes()) {
        return None;
    }
    let flags = data[32];
    if flags & FLAG_UP == 0 || flags & FLAG_UV == 0 {
        return None;
    }
    Some((
        flags,
        u32::from_be_bytes([data[33], data[34], data[35], data[36]]),
    ))
}

/// パスキーを作ったときの応答を確かめ、ID・公開鍵・数えを取り出す。
fn verify_registration(
    rp: &RelyingParty,
    challenge: &str,
    client_data_b64: &str,
    attestation_b64: &str,
) -> Option<NewCredential> {
    let client_data = b64(client_data_b64)?;
    if !check_client_data(rp, "webauthn.create", challenge, &client_data) {
        return None;
    }
    let attestation = b64(attestation_b64)?;
    let (object, _) = cbor::read(&attestation, 0)?;
    let auth_data = object.get_text("authData")?.as_bytes()?;
    let (flags, counter) = check_auth_data(rp, auth_data)?;
    if flags & FLAG_AT == 0 || auth_data.len() < 55 {
        return None;
    }
    let id_len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
    let id_end = 55 + id_len;
    if id_len == 0 || id_len > 1023 || auth_data.len() <= id_end {
        return None;
    }
    let id = URL_SAFE_NO_PAD.encode(&auth_data[55..id_end]);
    let (key, _) = cbor::read(auth_data, id_end)?;
    // COSE の鍵: kty 2（EC2）・alg -7（ES256）・crv 1（P-256）・x（-2）・y（-3）
    if key.get_int(1)?.as_int()? != 2
        || key.get_int(3)?.as_int()? != -7
        || key.get_int(-1)?.as_int()? != 1
    {
        return None;
    }
    let (x, y) = (key.get_int(-2)?.as_bytes()?, key.get_int(-3)?.as_bytes()?);
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    let mut public_key = vec![4u8];
    public_key.extend_from_slice(x);
    public_key.extend_from_slice(y);
    // 点が曲線の上にあるかは、ring が検証のときに確かめる
    Some(NewCredential {
        id,
        public_key,
        counter,
    })
}

/// パスキーでの署名（ログイン）を確かめる。新しい数えを返す。
fn verify_assertion(
    rp: &RelyingParty,
    challenge: &str,
    public_key: &[u8],
    stored_counter: u32,
    client_data_b64: &str,
    authenticator_data_b64: &str,
    signature_b64: &str,
) -> Option<u32> {
    let client_data = b64(client_data_b64)?;
    if !check_client_data(rp, "webauthn.get", challenge, &client_data) {
        return None;
    }
    let auth_data = b64(authenticator_data_b64)?;
    let (_, counter) = check_auth_data(rp, &auth_data)?;
    // 数えを持つ認証器なら、前より大きくなければ写された鍵かもしれないので断る
    if (counter != 0 || stored_counter != 0) && counter <= stored_counter {
        return None;
    }
    let sig = b64(signature_b64)?;
    let mut message = auth_data.clone();
    message.extend_from_slice(&sha256(&client_data));
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, public_key)
        .verify(&message, &sig)
        .ok()?;
    Some(counter)
}

/// パスキーの応答を読むのに要るだけの CBOR。
mod cbor {
    pub(super) enum Value<'a> {
        Int(i64),
        Bytes(&'a [u8]),
        Text(&'a str),
        /// 配列（中身は使わないので、読み飛ばすだけ）。
        Array,
        Map(Vec<(Value<'a>, Value<'a>)>),
        Other,
    }

    impl<'a> Value<'a> {
        pub(super) fn as_int(&self) -> Option<i64> {
            match self {
                Value::Int(n) => Some(*n),
                _ => None,
            }
        }

        pub(super) fn as_bytes(&self) -> Option<&'a [u8]> {
            match self {
                Value::Bytes(b) => Some(b),
                _ => None,
            }
        }

        pub(super) fn get_text(&self, key: &str) -> Option<&Value<'a>> {
            match self {
                Value::Map(entries) => entries
                    .iter()
                    .find(|(k, _)| matches!(k, Value::Text(t) if *t == key))
                    .map(|(_, v)| v),
                _ => None,
            }
        }

        pub(super) fn get_int(&self, key: i64) -> Option<&Value<'a>> {
            match self {
                Value::Map(entries) => entries
                    .iter()
                    .find(|(k, _)| matches!(k, Value::Int(n) if *n == key))
                    .map(|(_, v)| v),
                _ => None,
            }
        }
    }

    /// `at` から 1 つ読み、値と次の位置を返す。入れ子は 8 段まで。
    pub(super) fn read(data: &[u8], at: usize) -> Option<(Value<'_>, usize)> {
        read_depth(data, at, 0)
    }

    fn read_depth(data: &[u8], at: usize, depth: usize) -> Option<(Value<'_>, usize)> {
        if depth > 8 {
            return None;
        }
        let head = *data.get(at)?;
        let (major, info) = (head >> 5, head & 0x1f);
        let (arg, mut pos) = match info {
            0..=23 => (info as u64, at + 1),
            24 => (*data.get(at + 1)? as u64, at + 2),
            25 => (
                u16::from_be_bytes(data.get(at + 1..at + 3)?.try_into().ok()?) as u64,
                at + 3,
            ),
            26 => (
                u32::from_be_bytes(data.get(at + 1..at + 5)?.try_into().ok()?) as u64,
                at + 5,
            ),
            27 => (
                u64::from_be_bytes(data.get(at + 1..at + 9)?.try_into().ok()?),
                at + 9,
            ),
            _ => return None,
        };
        let len = usize::try_from(arg).ok();
        let value = match major {
            0 => Value::Int(i64::try_from(arg).ok()?),
            1 => Value::Int(-1 - i64::try_from(arg).ok()?),
            2 => {
                let end = pos.checked_add(len?)?;
                let bytes = data.get(pos..end)?;
                pos = end;
                Value::Bytes(bytes)
            }
            3 => {
                let end = pos.checked_add(len?)?;
                let text = std::str::from_utf8(data.get(pos..end)?).ok()?;
                pos = end;
                Value::Text(text)
            }
            4 => {
                if len? > 64 {
                    return None;
                }
                for _ in 0..len? {
                    let (_, next) = read_depth(data, pos, depth + 1)?;
                    pos = next;
                }
                Value::Array
            }
            5 => {
                if len? > 64 {
                    return None;
                }
                let mut entries = Vec::new();
                for _ in 0..len? {
                    let (k, next) = read_depth(data, pos, depth + 1)?;
                    let (v, next) = read_depth(data, next, depth + 1)?;
                    entries.push((k, v));
                    pos = next;
                }
                Value::Map(entries)
            }
            7 => Value::Other,
            _ => return None,
        };
        Some((value, pos))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair as _};
    use std::cell::Cell;

    // テストはそれぞれ自分のスレッドで動くので、時計もスレッドごとに持つ。
    thread_local! {
        static NOW: Cell<i64> = const { Cell::new(1_000_000) };
    }

    fn now() -> i64 {
        NOW.with(Cell::get)
    }

    fn advance(ms: i64) {
        NOW.with(|now| now.set(now.get() + ms));
    }

    /// テストのスマホ（パスキーと束縛の鍵を持つ）。
    pub(crate) struct Phone {
        passkey: EcdsaKeyPair,
        binding: EcdsaKeyPair,
        credential_id: Vec<u8>,
        counter: u32,
    }

    fn key(alg: &'static signature::EcdsaSigningAlgorithm) -> EcdsaKeyPair {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap()
    }

    fn cbor_head(out: &mut Vec<u8>, major: u8, n: u64) {
        if n < 24 {
            out.push(major << 5 | n as u8);
        } else if n < 256 {
            out.push(major << 5 | 24);
            out.push(n as u8);
        } else {
            out.push(major << 5 | 25);
            out.extend((n as u16).to_be_bytes());
        }
    }

    fn cbor_int(out: &mut Vec<u8>, n: i64) {
        if n >= 0 {
            cbor_head(out, 0, n as u64);
        } else {
            cbor_head(out, 1, (-1 - n) as u64);
        }
    }

    fn cbor_bytes(out: &mut Vec<u8>, b: &[u8]) {
        cbor_head(out, 2, b.len() as u64);
        out.extend_from_slice(b);
    }

    fn cbor_text(out: &mut Vec<u8>, t: &str) {
        cbor_head(out, 3, t.len() as u64);
        out.extend_from_slice(t.as_bytes());
    }

    impl Phone {
        pub(crate) fn new() -> Self {
            Self {
                passkey: key(&signature::ECDSA_P256_SHA256_ASN1_SIGNING),
                binding: key(&signature::ECDSA_P256_SHA256_FIXED_SIGNING),
                credential_id: random_id(12).into_bytes(),
                counter: 0,
            }
        }

        fn client_data(rp: &RelyingParty, kind: &str, challenge: &str) -> Vec<u8> {
            serde_json::json!({
                "type": kind,
                "challenge": URL_SAFE_NO_PAD.encode(challenge.as_bytes()),
                "origin": rp.origin,
            })
            .to_string()
            .into_bytes()
        }

        fn auth_data(rp: &RelyingParty, flags: u8, counter: u32) -> Vec<u8> {
            let mut data = sha256(rp.id.as_bytes()).to_vec();
            data.push(flags);
            data.extend(counter.to_be_bytes());
            data
        }

        pub(crate) fn binding_sign(&self, message: &str) -> String {
            let rng = ring::rand::SystemRandom::new();
            URL_SAFE_NO_PAD.encode(self.binding.sign(&rng, message.as_bytes()).unwrap())
        }

        /// パスキーを作った応答（clientDataJSON, attestationObject）と、束縛の鍵の x・y。
        pub(crate) fn create(
            &self,
            rp: &RelyingParty,
            challenge: &str,
        ) -> (String, String, String, String) {
            let client = Self::client_data(rp, "webauthn.create", challenge);
            let mut auth = Self::auth_data(rp, FLAG_UP | FLAG_UV | FLAG_AT, 0);
            auth.extend([0u8; 16]);
            auth.extend((self.credential_id.len() as u16).to_be_bytes());
            auth.extend(&self.credential_id);
            let point = self.passkey.public_key().as_ref();
            let mut cose = Vec::new();
            cbor_head(&mut cose, 5, 5);
            cbor_int(&mut cose, 1);
            cbor_int(&mut cose, 2);
            cbor_int(&mut cose, 3);
            cbor_int(&mut cose, -7);
            cbor_int(&mut cose, -1);
            cbor_int(&mut cose, 1);
            cbor_int(&mut cose, -2);
            cbor_bytes(&mut cose, &point[1..33]);
            cbor_int(&mut cose, -3);
            cbor_bytes(&mut cose, &point[33..65]);
            auth.extend(cose);
            let mut att = Vec::new();
            cbor_head(&mut att, 5, 3);
            cbor_text(&mut att, "fmt");
            cbor_text(&mut att, "none");
            cbor_text(&mut att, "attStmt");
            cbor_head(&mut att, 5, 0);
            cbor_text(&mut att, "authData");
            cbor_bytes(&mut att, &auth);
            let b = self.binding.public_key().as_ref();
            (
                URL_SAFE_NO_PAD.encode(client),
                URL_SAFE_NO_PAD.encode(att),
                URL_SAFE_NO_PAD.encode(&b[1..33]),
                URL_SAFE_NO_PAD.encode(&b[33..65]),
            )
        }

        /// パスキーでの署名（clientDataJSON, authenticatorData, signature）。
        pub(crate) fn get(
            &mut self,
            rp: &RelyingParty,
            challenge: &str,
        ) -> (String, String, String) {
            self.counter += 1;
            let client = Self::client_data(rp, "webauthn.get", challenge);
            let auth = Self::auth_data(rp, FLAG_UP | FLAG_UV, self.counter);
            let mut message = auth.clone();
            message.extend(sha256(&client));
            let rng = ring::rand::SystemRandom::new();
            let sig = self.passkey.sign(&rng, &message).unwrap();
            (
                URL_SAFE_NO_PAD.encode(client),
                URL_SAFE_NO_PAD.encode(auth),
                URL_SAFE_NO_PAD.encode(sig),
            )
        }

        pub(crate) fn credential_id(&self) -> String {
            URL_SAFE_NO_PAD.encode(&self.credential_id)
        }

        /// 登録して承認まで済ませる。
        pub(crate) fn pair(&self, auth: &RemoteAuth, rp: &RelyingParty) {
            let mut state = auth.lock();
            let code = state.start_pairing().code;
            let begin = state.pair_begin(&code).unwrap();
            let (client, att, x, y) = self.create(rp, &begin.challenge);
            let sig = self.binding_sign(&begin.challenge);
            let (request_id, number) = state
                .pair_finish(
                    rp,
                    &PairFinish {
                        pairing_id: &begin.pairing_id,
                        client_data: &client,
                        attestation: &att,
                        binding_x: &x,
                        binding_y: &y,
                        binding_signature: &sig,
                        name: "iPhone",
                    },
                )
                .unwrap();
            assert!(state.approve(&request_id, &number));
        }

        /// ログインして Cookie の秘密を返す。
        pub(crate) fn login(
            &mut self,
            auth: &RemoteAuth,
            rp: &RelyingParty,
        ) -> Result<LoggedIn, Refusal> {
            let challenge = auth.lock().challenge(Purpose::Login);
            let (client, data, sig) = self.get(rp, &challenge);
            let binding = self.binding_sign(&challenge);
            let id = self.credential_id();
            auth.lock().login(
                rp,
                &LoginProof {
                    challenge: &challenge,
                    credential_id: &id,
                    client_data: &client,
                    authenticator_data: &data,
                    signature: &sig,
                    binding_signature: &binding,
                },
            )
        }
    }

    pub(crate) fn rp() -> RelyingParty {
        RelyingParty::from_url("https://mac.example.ts.net").unwrap()
    }

    #[test]
    fn 公開する_url_から_origin_と_rp_id_を取る() {
        let rp = RelyingParty::from_url("https://Mac.Example.ts.net:8443/app?x=1").unwrap();
        assert_eq!(rp.origin, "https://mac.example.ts.net:8443");
        assert_eq!(rp.id, "mac.example.ts.net");
        assert!(RelyingParty::from_url("http://mac.example.ts.net").is_none());
        assert!(RelyingParty::from_url("https://user@mac").is_none());
        assert!(RelyingParty::from_url("https://").is_none());
    }

    #[test]
    fn 登録してログインし_券でつなげる() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let devices = auth.lock().devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "iPhone");
        let logged = phone.login(&auth, &rp).unwrap();
        assert_eq!(auth.lock().session_count(), 1);
        assert!(auth.lock().devices()[0].last_used_at.is_some());
        // 券
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let sig = phone.binding_sign(&challenge);
        let ticket = auth.lock().ticket(&logged.token, &challenge, &sig).unwrap();
        // 同じ乱数は 2 度使えない
        assert_eq!(
            auth.lock().ticket(&logged.token, &challenge, &sig),
            Err(Refusal::UnknownChallenge)
        );
        assert!(auth.lock().take_ticket(&ticket, &logged.token).is_some());
        // 券は 1 回だけ
        assert!(auth.lock().take_ticket(&ticket, &logged.token).is_none());
        let notices = auth.lock().take_notices();
        assert_eq!(
            notices,
            vec![
                Notice::PairingApproved("iPhone".to_owned()),
                Notice::Login("iPhone".to_owned())
            ]
        );
        assert_eq!(auth.lock().log().len(), 2);
    }

    #[test]
    fn 束縛の鍵が違えばログインも券も断る() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let other = Phone::new();
        // パスキーは本物でも、束縛の鍵の署名が別の鍵なら断る
        let challenge = auth.lock().challenge(Purpose::Login);
        let (client, data, sig) = phone.get(&rp, &challenge);
        let id = phone.credential_id();
        let bad = other.binding_sign(&challenge);
        assert_eq!(
            auth.lock()
                .login(
                    &rp,
                    &LoginProof {
                        challenge: &challenge,
                        credential_id: &id,
                        client_data: &client,
                        authenticator_data: &data,
                        signature: &sig,
                        binding_signature: &bad,
                    },
                )
                .unwrap_err(),
            Refusal::BadSignature
        );
        let logged = phone.login(&auth, &rp).unwrap();
        // Cookie だけを持つ相手は券を取れない。3 回続けば Mac に知らせる
        for _ in 0..TICKET_FAILURES_BEFORE_NOTICE {
            let challenge = auth.lock().challenge(Purpose::Ticket);
            let sig = other.binding_sign(&challenge);
            assert_eq!(
                auth.lock().ticket(&logged.token, &challenge, &sig),
                Err(Refusal::BadSignature)
            );
        }
        assert!(
            auth.lock()
                .take_notices()
                .contains(&Notice::TicketFailures("iPhone".to_owned()))
        );
        // ログイン用の乱数は券に使えない
        let challenge = auth.lock().challenge(Purpose::Login);
        let sig = phone.binding_sign(&challenge);
        assert_eq!(
            auth.lock().ticket(&logged.token, &challenge, &sig),
            Err(Refusal::UnknownChallenge)
        );
    }

    #[test]
    fn 別の_origin_や古い数えのパスキーは断る() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let evil = RelyingParty::from_url("https://evil.example").unwrap();
        let challenge = auth.lock().challenge(Purpose::Login);
        let (client, data, sig) = phone.get(&evil, &challenge);
        let id = phone.credential_id();
        let binding = phone.binding_sign(&challenge);
        let proof = LoginProof {
            challenge: &challenge,
            credential_id: &id,
            client_data: &client,
            authenticator_data: &data,
            signature: &sig,
            binding_signature: &binding,
        };
        assert_eq!(auth.lock().login(&rp, &proof), Err(Refusal::BadSignature));
        phone.login(&auth, &rp).unwrap();
        // 数えを戻した（写した鍵）署名は断る
        phone.counter = 0;
        assert_eq!(phone.login(&auth, &rp), Err(Refusal::BadSignature));
    }

    #[test]
    fn ログインに続けて失敗すると待たせて_mac_に知らせる() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let other = Phone::new();
        for _ in 0..LOGIN_FAILURES_BEFORE_WAIT {
            let challenge = auth.lock().challenge(Purpose::Login);
            let (client, data, sig) = phone.get(&rp, &challenge);
            let id = phone.credential_id();
            let bad = other.binding_sign(&challenge);
            let _ = auth.lock().login(
                &rp,
                &LoginProof {
                    challenge: &challenge,
                    credential_id: &id,
                    client_data: &client,
                    authenticator_data: &data,
                    signature: &sig,
                    binding_signature: &bad,
                },
            );
        }
        assert!(matches!(phone.login(&auth, &rp), Err(Refusal::Wait(_))));
        assert!(
            auth.lock()
                .take_notices()
                .contains(&Notice::LoginFailures("iPhone".to_owned()))
        );
        advance(LOGIN_WAIT_MS + 1);
        assert!(phone.login(&auth, &rp).is_ok());
    }

    #[test]
    fn 登録のコードの打ち間違いは数え_盗み見は取りやめる() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut state = auth.lock();
        let code = state.start_pairing().code;
        for _ in 0..PAIRING_ATTEMPTS {
            assert_eq!(state.pair_begin("00000000x"), Err(Refusal::WrongCode));
        }
        // 回数を超えたら、正しいコードも待たせる
        assert_eq!(state.pair_begin(&code), Err(Refusal::TooManyAttempts));
        drop(state);
        advance(PAIRING_ATTEMPT_WINDOW_MS);
        let mut state = auth.lock();
        let begin = state.pair_begin(&code).unwrap();
        let phone = Phone::new();
        let (client, att, x, y) = phone.create(&rp, &begin.challenge);
        let sig = phone.binding_sign(&begin.challenge);
        state
            .pair_finish(
                &rp,
                &PairFinish {
                    pairing_id: &begin.pairing_id,
                    client_data: &client,
                    attestation: &att,
                    binding_x: &x,
                    binding_y: &y,
                    binding_signature: &sig,
                    name: "iPhone\u{202e}",
                },
            )
            .unwrap();
        assert_eq!(state.pairing_view().unwrap().pending[0].name, "iPhone");
        // パスキーが届いたあとに同じコードが来たら、全部を取りやめる
        assert_eq!(state.pair_begin(&code), Err(Refusal::Cancelled));
        assert!(state.pairing_view().is_none());
        assert_eq!(state.take_notices(), vec![Notice::PairingHijack]);
    }

    #[test]
    fn 確認の数字が違えば承認しない() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut state = auth.lock();
        let code = state.start_pairing().code;
        let begin = state.pair_begin(&code).unwrap();
        let phone = Phone::new();
        let (client, att, x, y) = phone.create(&rp, &begin.challenge);
        let sig = phone.binding_sign(&begin.challenge);
        let (request_id, number) = state
            .pair_finish(
                &rp,
                &PairFinish {
                    pairing_id: &begin.pairing_id,
                    client_data: &client,
                    attestation: &att,
                    binding_x: &x,
                    binding_y: &y,
                    binding_signature: &sig,
                    name: "iPhone",
                },
            )
            .unwrap();
        let wrong = format!("{:06}", (number.parse::<u32>().unwrap() + 1) % 1_000_000);
        assert!(!state.approve(&request_id, &wrong));
        assert_eq!(state.pair_status(&request_id), Ok(PairState::Rejected));
        assert!(state.devices().is_empty());
    }

    #[test]
    fn 使わない時間と取り消しでセッションが切れる() {
        let auth = RemoteAuth::memory_at(now);
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let logged = phone.login(&auth, &rp).unwrap();
        let id = auth.lock().session(&logged.token, false).unwrap();
        advance(IDLE_MS - 1000);
        auth.lock().touch(&id);
        advance(IDLE_MS - 1000);
        assert!(auth.lock().session_alive(&id));
        advance(2000);
        assert!(!auth.lock().session_alive(&id));
        let logged = phone.login(&auth, &rp).unwrap();
        let device = auth.lock().devices()[0].id.clone();
        auth.lock().remove_device(&device);
        assert!(auth.lock().session(&logged.token, false).is_none());
        assert!(auth.lock().devices().is_empty());
    }

    /// テスト用の購読（Apple の送り先と、P-256 の点の受け手の鍵）。
    fn push_subscription(endpoint: &str) -> crate::remote_push::Subscription {
        crate::remote_push::test_subscription(endpoint)
    }

    #[test]
    fn プッシュ通知の購読はセッションの端末に置き_外せて_端末を消すと一緒に消える() {
        let auth = RemoteAuth::memory();
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let logged = phone.login(&auth, &rp).unwrap();
        let session = auth.lock().session(&logged.token, false).unwrap();
        let device = auth.lock().devices()[0].id.clone();
        let first = push_subscription("https://web.push.apple.com/a");
        assert!(auth.lock().set_push(&session, &first));
        assert_eq!(
            auth.lock().push_subscriptions(),
            vec![(device.clone(), first.clone())]
        );
        // 送っている間に作り直した購読は、古い送り先の「届かない」で外さない
        let second = push_subscription("https://web.push.apple.com/b");
        assert!(auth.lock().set_push(&session, &second));
        auth.lock().drop_push(&device, &first.endpoint);
        assert_eq!(
            auth.lock().push_subscriptions(),
            vec![(device.clone(), second.clone())]
        );
        auth.lock().drop_push(&device, &second.endpoint);
        assert!(auth.lock().push_subscriptions().is_empty());
        // スマホのベルで外す
        assert!(auth.lock().set_push(&session, &first));
        assert!(auth.lock().remove_push(&session));
        // もともと無ければ、外した物は無い
        assert!(!auth.lock().remove_push(&session));
        assert!(auth.lock().push_subscriptions().is_empty());
        // 端末を消すと購読も消え、消えたセッションでは置けない
        assert!(auth.lock().set_push(&session, &first));
        auth.lock().remove_device(&device);
        assert!(auth.lock().push_subscriptions().is_empty());
        assert!(!auth.lock().set_push(&session, &first));
        assert!(!auth.lock().set_push("no-such-session", &first));
    }

    #[test]
    fn 置いた購読の送り先が変えられていたら使わない() {
        let auth = RemoteAuth::memory();
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let logged = phone.login(&auth, &rp).unwrap();
        let session = auth.lock().session(&logged.token, false).unwrap();
        assert!(
            auth.lock()
                .set_push(&session, &push_subscription("https://web.push.apple.com/a"))
        );
        let _ = auth.lock().conn.execute(
            "UPDATE remote_devices SET push_subscription =
               replace(push_subscription, 'web.push.apple.com', 'example.com')",
            [],
        );
        assert!(auth.lock().push_subscriptions().is_empty());
        // 確かめに通らない値でも、送り先で比べて外す
        let device = auth.lock().devices()[0].id.clone();
        auth.lock()
            .drop_push(&device, "https://web.push.apple.com/a");
        assert!(stored_push(&auth, &device).is_some());
        auth.lock().drop_push(&device, "https://example.com/a");
        assert_eq!(stored_push(&auth, &device), None);
    }

    fn stored_push(auth: &RemoteAuth, device: &str) -> Option<String> {
        auth.lock()
            .conn
            .query_row(
                "SELECT push_subscription FROM remote_devices WHERE id = ?1",
                [device],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn 端末の登録を読めないときは_登録が無いとは返さない() {
        let auth = RemoteAuth::memory();
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let run = |sql: &str| auth.lock().conn.execute(sql, []).unwrap();
        // 表を読めない
        run("ALTER TABLE remote_devices RENAME TO hidden");
        assert_eq!(phone.login(&auth, &rp).err(), Some(Refusal::Unreadable));
        run("ALTER TABLE hidden RENAME TO remote_devices");
        assert!(phone.login(&auth, &rp).is_ok());
        // その端末の行だけを読めない
        run("UPDATE remote_devices SET public_key = 5");
        assert_eq!(phone.login(&auth, &rp).err(), Some(Refusal::Unreadable));
        // 登録が無いとわかった
        run("DELETE FROM remote_devices");
        assert_eq!(phone.login(&auth, &rp).err(), Some(Refusal::UnknownDevice));
    }

    #[test]
    fn ログアウトすると_その端末へのプッシュ通知を止める() {
        let auth = RemoteAuth::memory();
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let subscribe = |phone: &mut Phone| {
            let token = phone.login(&auth, &rp).unwrap().token;
            let session = auth.lock().session(&token, false).unwrap();
            let subscription = push_subscription("https://web.push.apple.com/a");
            assert!(auth.lock().set_push(&session, &subscription));
            token
        };
        let token = subscribe(&mut phone);
        auth.lock().logout(&token);
        assert!(auth.lock().push_subscriptions().is_empty());
        // Mac からの切断とセッション切れでは止めない
        subscribe(&mut phone);
        auth.lock().disconnect_all();
        assert_eq!(auth.lock().push_subscriptions().len(), 1);
    }

    #[test]
    fn 送り主の鍵を作り直したら全部の端末の購読を外す() {
        let auth = RemoteAuth::memory();
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let logged = phone.login(&auth, &rp).unwrap();
        let session = auth.lock().session(&logged.token, false).unwrap();
        let subscription = push_subscription("https://web.push.apple.com/a");
        assert!(auth.lock().set_push(&session, &subscription));
        // もう 1 台（購読を置いた端末の行を、そのまま足す）
        auth.lock()
            .conn
            .execute(
                "INSERT INTO remote_devices
                 (id, name, created_at, credential_id, public_key, binding_key, push_subscription)
                 VALUES ('d-2', 'iPad', 1, 'c-2', x'04', x'04', ?1)",
                [push_subscription("https://web.push.apple.com/b")
                    .to_json()
                    .to_string()],
            )
            .unwrap();
        assert_eq!(auth.lock().push_subscriptions().len(), 2);
        // 鍵を作り直したとき（`remote_push::vapid_key` の `forget_subscriptions`）に呼ぶ
        auth.lock().forget_all_push();
        assert!(auth.lock().push_subscriptions().is_empty());
        assert_eq!(auth.lock().devices().len(), 2);
    }
}
