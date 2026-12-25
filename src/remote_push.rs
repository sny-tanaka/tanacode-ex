//! スマホへのプッシュ通知（Web Push）の暗号と署名。tanacode の `web-push.ts` に当たります。
//!
//! - 本文の暗号化: RFC 8291（aes128gcm。RFC 8188 の形）。受け取る側（スマホのブラウザ）の公開鍵と `auth` で暗号化するので、
//!   通知の中継（Apple）には中身が読めない
//! - 送り主の署名: RFC 8292（VAPID。ES256 の JWT）。鍵は Mac ごとに 1 組作り、OS のキーチェーンに置く（置くのは呼ぶ側）
//! - 送り先は `https://*.push.apple.com` だけを受ける（Mac から任意の URL へ送らせない。SSRF への備え。tanacode と同じ）
//!
//! - 送る係（`spawn_sender`）: Mac の画面が出す知らせ（`Notice`）を受け、購読のある端末へ送る（tanacode の `pushNotify`・`sendPush`）
//!
//! 暗号は `ring` だけで書きます（crate を足さない）。送るのは `reqwest`（リダイレクトを追わない）です。

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::{aead, agreement, hmac, signature};
use serde_json::{Value, json};

/// VAPID の JWT の `sub`（連絡先）。このアプリの URL にし、使う人の個人の情報は入れない。
pub(crate) const VAPID_SUBJECT: &str = "https://github.com/sny-tanaka/tanacode-ex";
/// VAPID の JWT の期限（秒）。RFC 8292 の上限（24 時間）より短くする（tanacode と同じ）。
pub(crate) const VAPID_LIFETIME_SECS: u64 = 12 * 60 * 60;
/// 届けられなければ、プッシュのサービスが捨てるまでの長さ（秒。`TTL` の見出し）。
pub(crate) const PUSH_TTL_SECS: u64 = 24 * 60 * 60;
/// 急ぎの度合い（`Urgency` の見出し）。質問・許可の確認は急ぐ。
pub(crate) const PUSH_URGENCY: &str = "high";
/// 受ける送り先のホスト（これと、これの下だけ）。
pub(crate) const PUSH_HOST: &str = "push.apple.com";
/// 送り先の URL の長さの上限（UTF-8 のバイト）。
pub(crate) const MAX_ENDPOINT_LEN: usize = 2048;
/// 通知の中身（JSON にしたもの）の大きさの上限（バイト）。1 つのレコード（`RECORD_SIZE`）と Apple の上限（4 KB）に、余裕を持って収める。
pub(crate) const PAYLOAD_MAX_BYTES: usize = 3072;
/// 通知のタイトルと本文を、まず切る長さ（UTF-8 のバイト）。
pub(crate) const TITLE_MAX_BYTES: usize = 300;
pub(crate) const BODY_MAX_BYTES: usize = 2700;
/// 切ったときに付ける印。
const ELLIPSIS: &str = "…";

/// aes128gcm のレコードの大きさ（バイト。頭に書く `rs`）。中身は 1 つのレコードに収める。
const RECORD_SIZE: u32 = 4096;
/// 暗号化した本文の全体（頭を含む）の大きさの上限（バイト）。プッシュのサービスが受けると決まっている大きさ（RFC 8291 §4）。
const MAX_MESSAGE_BYTES: usize = 4096;
/// 頭の `rs`（レコードの大きさ、u32）と `idlen`（送り主の公開鍵の長さ、u8）の長さ（バイト）。
const RS_LEN: usize = 4;
const IDLEN_LEN: usize = 1;
/// 頭の中の、`rs`・`idlen`・送り主の公開鍵の始まり（バイト）。
const RS_AT: usize = SALT_LEN;
const IDLEN_AT: usize = RS_AT + RS_LEN;
const KEYID_AT: usize = IDLEN_AT + IDLEN_LEN;
/// 最後のレコードの区切りの長さ（バイト）。
const DELIMITER_LEN: usize = 1;
/// HKDF の展開の 1 回目の数え（RFC 5869 の `T(1)`）。
const HKDF_FIRST_BLOCK: u8 = 0x01;
/// P-256 の公開鍵（非圧縮の点）の長さ（バイト）と、先頭の印。
const P256_POINT_LEN: usize = 65;
const P256_UNCOMPRESSED: u8 = 0x04;
/// 購読の `auth` の長さ（バイト）。
const AUTH_LEN: usize = 16;
/// 暗号化の salt の長さ（バイト）。
const SALT_LEN: usize = 16;
/// AES-GCM の鍵・nonce・認証タグの長さ（バイト）。
const CEK_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
/// HKDF で鍵をまとめた長さ（バイト）。
const IKM_LEN: usize = 32;
/// 最後のレコードの区切り（RFC 8188）。
const LAST_RECORD_DELIMITER: u8 = 0x02;

/// うまくいかなかった理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PushError {
    /// 送り主の鍵が読めない（保存した値が壊れている）。
    BadKey,
    /// 送り先が受けるものでない。
    BadEndpoint,
    /// 暗号化した本文が、プッシュのサービスの受ける大きさ（`MAX_MESSAGE_BYTES`）に収まらない。
    TooLarge,
    /// 暗号の処理に失敗した（乱数が取れない・受け手の公開鍵が P-256 の点でないなど）。
    Crypto,
    /// OS のキーチェーンが使えない（送り主の鍵を読めない・置けない）。
    Keychain,
}

/// 送った結果（送り先が返した状態から決める）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PushResult {
    Ok,
    /// 購読が無くなった（404・410）。登録から外す。
    Gone,
    /// そのほかの失敗。送り直さない（次の知らせでまた試す）。
    Failed,
}

impl PushResult {
    /// 送り先が返した HTTP の状態から決める。リダイレクトは追わないので、3xx も失敗。
    pub(crate) fn from_status(status: u16) -> Self {
        match status {
            200..=299 => Self::Ok,
            404 | 410 => Self::Gone,
            _ => Self::Failed,
        }
    }
}

/// 送る頼みを作れなかったときの結果。受けない送り先は、購読が無くなったのと同じに扱い、登録から外させる（tanacode と同じ）。
impl From<PushError> for PushResult {
    fn from(error: PushError) -> Self {
        match error {
            PushError::BadEndpoint => Self::Gone,
            PushError::BadKey | PushError::TooLarge | PushError::Crypto | PushError::Keychain => {
                Self::Failed
            }
        }
    }
}

/// スマホの画面からのプッシュ通知の頼み（WebSocket の `call` の `kind`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PushCall {
    /// 送り主の公開鍵を返す。
    Key,
    /// 購読をその端末に置く。
    Subscribe,
    /// その端末の購読を外す。
    Unsubscribe,
}

impl PushCall {
    pub(crate) const ALL: [Self; 3] = [Self::Key, Self::Subscribe, Self::Unsubscribe];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Key => "push_key",
            Self::Subscribe => "push_subscribe",
            Self::Unsubscribe => "push_unsubscribe",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }
}

/// キーチェーンを読めなかったあと、読み直すまで待つ長さ。知らせのたびにキーチェーンを読みに行かない。
pub(crate) const KEYCHAIN_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// 送り主の鍵の置き場所。ふだんは OS のキーチェーン、テストではメモリや作り物。
pub(crate) trait KeyStore {
    /// 置いた値。読めなければ（キーチェーンが使えないなど）失敗。
    fn load(&self) -> Result<StoredKey, PushError>;
    fn save(&self, value: &str) -> Result<(), PushError>;
}

/// キーチェーンから読んだもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StoredKey {
    /// 置いていない。
    Missing,
    Value(String),
    /// 置いてあるが、文字として読めない（UTF-8 でない）。壊れた値と同じく作り直す。
    Broken,
}

/// 読んだ送り主の鍵と、読めなかった時刻（`KEYCHAIN_RETRY` の間は読み直さない）。
#[derive(Default)]
pub(crate) struct KeyCache {
    key: Option<std::sync::Arc<VapidKey>>,
    failed_at: Option<std::time::Instant>,
}

/// この Mac の送り主の鍵（Mac ごとに 1 組）。
static VAPID: std::sync::Mutex<KeyCache> = std::sync::Mutex::new(KeyCache {
    key: None,
    failed_at: None,
});

/// 送り主の鍵（`load_vapid_key` を、OS のキーチェーンとこの Mac の控えで呼ぶ）。キーチェーンを読むので、裏の糸から呼ぶ。
/// `forget_subscriptions` は、鍵を新しく作ったときに、全部の端末の購読を外す（呼ぶ間、鍵の控えの鍵を持っているので、
/// 呼ぶ側は `RemoteAuth` の鍵を持ったまま、これを呼ばないこと）。
pub(crate) fn vapid_key(
    forget_subscriptions: impl FnOnce(),
) -> Result<std::sync::Arc<VapidKey>, PushError> {
    // 控えの鍵を持ったまま落ちた糸があっても、控えはいつも正しい形なので、そのまま使って続ける
    let mut cache = VAPID
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    load_vapid_key(
        &keychain::Keychain,
        &mut cache,
        std::time::Instant::now(),
        forget_subscriptions,
    )
}

/// 送り主の鍵を読む。一度読んだら控えを使う。
/// - 無い・壊れた値: 作って置き直し、全部の端末の購読を外す（`forget_subscriptions`）。前の鍵で作った購読には
///   もう届かないので、スマホが開き直したときに新しい鍵で登録し直させる（tanacode と同じ）
/// - 読めない（キーチェーンが使えない）・置けない: 作り直さず、鍵を使わない（置けない鍵で購読させると、次に起動したときに
///   鍵が変わって届かなくなる）。ログに残し、`KEYCHAIN_RETRY` の間は読み直さない
pub(crate) fn load_vapid_key(
    store: &dyn KeyStore,
    cache: &mut KeyCache,
    now: std::time::Instant,
    forget_subscriptions: impl FnOnce(),
) -> Result<std::sync::Arc<VapidKey>, PushError> {
    if let Some(key) = &cache.key {
        return Ok(key.clone());
    }
    if cache
        .failed_at
        .is_some_and(|at| now.duration_since(at) < KEYCHAIN_RETRY)
    {
        return Err(PushError::Keychain);
    }
    let loaded = match store.load() {
        Ok(StoredKey::Value(stored)) => match VapidKey::from_stored(&stored) {
            Ok(key) => Ok(key),
            Err(_) => create_vapid_key(store, forget_subscriptions),
        },
        Ok(StoredKey::Missing | StoredKey::Broken) => create_vapid_key(store, forget_subscriptions),
        Err(error) => Err(error),
    };
    match loaded {
        Ok(key) => {
            let key = std::sync::Arc::new(key);
            cache.key = Some(key.clone());
            cache.failed_at = None;
            Ok(key)
        }
        Err(error) => {
            eprintln!("プッシュ通知の送信元の鍵を準備できませんでした: {error:?}");
            cache.failed_at = Some(now);
            Err(error)
        }
    }
}

fn create_vapid_key(
    store: &dyn KeyStore,
    forget_subscriptions: impl FnOnce(),
) -> Result<VapidKey, PushError> {
    let key = VapidKey::generate()?;
    store.save(&key.to_stored())?;
    forget_subscriptions();
    Ok(key)
}

/// 送り主の鍵の置き場所（OS のキーチェーン）。
#[cfg(not(test))]
mod keychain {
    use super::{KeyStore, PushError, StoredKey};

    /// 送り主の鍵を置く場所（サービスとアカウント）。API キー（`provider.rs`）とはサービスを分ける。
    const KEYCHAIN_SERVICE: &str = "tanacode-ex.remote-push";
    const KEYCHAIN_ACCOUNT: &str = "vapid";

    pub(super) struct Keychain;

    fn entry() -> Result<keyring::Entry, PushError> {
        keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).map_err(|_| PushError::Keychain)
    }

    impl KeyStore for Keychain {
        fn load(&self) -> Result<StoredKey, PushError> {
            match entry()?.get_password() {
                Ok(value) => Ok(StoredKey::Value(value)),
                Err(keyring::Error::NoEntry) => Ok(StoredKey::Missing),
                Err(keyring::Error::BadEncoding(_)) => Ok(StoredKey::Broken),
                Err(_) => Err(PushError::Keychain),
            }
        }

        fn save(&self, value: &str) -> Result<(), PushError> {
            entry()?
                .set_password(value)
                .map_err(|_| PushError::Keychain)
        }
    }
}

// テストでは本物のキーチェーンに触れない（`provider.rs` と同じ。触れると macOS がそのたびにパスワードを聞いてくる）。
// 代わりにメモリに置く。
#[cfg(test)]
mod keychain {
    use super::{KeyStore, PushError, StoredKey};

    pub(super) static STORED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    pub(super) struct Keychain;

    impl KeyStore for Keychain {
        fn load(&self) -> Result<StoredKey, PushError> {
            let stored = STORED.lock().map_err(|_| PushError::Keychain)?.clone();
            Ok(stored.map_or(StoredKey::Missing, StoredKey::Value))
        }

        fn save(&self, value: &str) -> Result<(), PushError> {
            *STORED.lock().map_err(|_| PushError::Keychain)? = Some(value.to_owned());
            Ok(())
        }
    }
}

fn b64url(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

/// base64url を読む。ブラウザによっては末尾に `=` を付けるので、外してから読む。
fn from_b64url(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

/// 送り主の鍵（VAPID。P-256）。PKCS#8 で持ち、置くときは base64url の文字にする。
pub(crate) struct VapidKey {
    pkcs8: Vec<u8>,
    pair: signature::EcdsaKeyPair,
}

impl VapidKey {
    /// 新しく作る。
    pub(crate) fn generate() -> Result<Self, PushError> {
        let rng = SystemRandom::new();
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .map_err(|_| PushError::Crypto)?;
        Self::from_pkcs8(pkcs8.as_ref().to_vec())
    }

    /// 置いておいた文字（`to_stored` の形）から読む。
    pub(crate) fn from_stored(stored: &str) -> Result<Self, PushError> {
        Self::from_pkcs8(from_b64url(stored).ok_or(PushError::BadKey)?)
    }

    fn from_pkcs8(pkcs8: Vec<u8>) -> Result<Self, PushError> {
        let pair = signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &pkcs8,
            &SystemRandom::new(),
        )
        .map_err(|_| PushError::BadKey)?;
        Ok(Self { pkcs8, pair })
    }

    /// 置いておく形（PKCS#8 の base64url）。秘密なので、ログには出さない。
    pub(crate) fn to_stored(&self) -> String {
        b64url(&self.pkcs8)
    }

    /// 公開鍵（非圧縮の点、65 バイト）の base64url。スマホの `applicationServerKey` に渡す。
    pub(crate) fn public_key(&self) -> String {
        b64url(signature::KeyPair::public_key(&self.pair).as_ref())
    }

    /// VAPID の `Authorization` の見出し（`vapid t=<JWT>, k=<公開鍵>`）。`aud` は送り先の origin、`now_secs` は UNIX 秒。
    pub(crate) fn authorization(&self, endpoint: &str, now_secs: u64) -> Result<String, PushError> {
        let audience = endpoint_origin(endpoint).ok_or(PushError::BadEndpoint)?;
        let header = b64url(
            json!({ "typ": "JWT", "alg": "ES256" })
                .to_string()
                .as_bytes(),
        );
        let claims =
            json!({ "aud": audience, "exp": now_secs + VAPID_LIFETIME_SECS, "sub": VAPID_SUBJECT });
        let input = format!("{header}.{}", b64url(claims.to_string().as_bytes()));
        let signed = self
            .pair
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| PushError::Crypto)?;
        Ok(format!(
            "vapid t={input}.{}, k={}",
            b64url(signed.as_ref()),
            self.public_key()
        ))
    }
}

impl std::fmt::Debug for VapidKey {
    /// 秘密の値を出さない。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VapidKey")
            .field("public_key", &self.public_key())
            .finish_non_exhaustive()
    }
}

/// 受ける送り先なら、その URL を読んだもの。https で、ホストが `push.apple.com` かその下、利用者名・パスワード・ポートの無いもの。
fn allowed_endpoint(endpoint: &str) -> Option<reqwest::Url> {
    if endpoint.len() > MAX_ENDPOINT_LEN {
        return None;
    }
    let url = reqwest::Url::parse(endpoint).ok()?;
    let host = url.host_str()?;
    let under = host
        .strip_suffix(PUSH_HOST)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
    let plain = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none();
    (plain && under).then_some(url)
}

/// 送り先として受けるか（スマホから受けたときと、送る直前に確かめる）。
pub(crate) fn is_allowed_endpoint(endpoint: &str) -> bool {
    allowed_endpoint(endpoint).is_some()
}

/// 送り先の origin（VAPID の `aud`）。受けない送り先なら `None`。
fn endpoint_origin(endpoint: &str) -> Option<String> {
    allowed_endpoint(endpoint).map(|url| url.origin().ascii_serialization())
}

/// スマホのブラウザが渡す購読（`PushSubscription.toJSON()` の形）を確かめたもの。
/// `Debug` では `auth`（受け手と分け合う秘密）を出さない。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Subscription {
    pub endpoint: String,
    /// 受け手の公開鍵（P-256 の非圧縮の点、65 バイト）。
    pub p256dh: Vec<u8>,
    pub auth: [u8; AUTH_LEN],
}

impl Subscription {
    /// スマホから届いた JSON を確かめて読む。送り先・鍵の形が違えば `None`。
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let endpoint = value.get("endpoint")?.as_str()?;
        if !is_allowed_endpoint(endpoint) {
            return None;
        }
        let keys = value.get("keys")?;
        let p256dh = from_b64url(keys.get("p256dh")?.as_str()?)?;
        let auth: [u8; AUTH_LEN] = from_b64url(keys.get("auth")?.as_str()?)?.try_into().ok()?;
        // 長さが合っていても、P-256 の点でなければ受けない（送るたびに失敗し、外れなくなる）
        if !is_valid_p256_point(&p256dh) {
            return None;
        }
        Some(Self {
            endpoint: endpoint.to_owned(),
            p256dh,
            auth,
        })
    }

    /// 置いておく・スマホに返す形（`parse` で読める）。
    pub(crate) fn to_json(&self) -> Value {
        json!({ "endpoint": self.endpoint, "keys": { "p256dh": b64url(&self.p256dh), "auth": b64url(&self.auth) } })
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("endpoint", &self.endpoint)
            .field("p256dh", &b64url(&self.p256dh))
            .finish_non_exhaustive()
    }
}

/// P-256 の公開鍵として正しいか。使い捨ての鍵で一度だけ鍵の交換をしてみる（`ring` は、曲線の上の点かを確かめてから交換する）。
pub(crate) fn is_valid_p256_point(point: &[u8]) -> bool {
    if point.len() != P256_POINT_LEN || point[0] != P256_UNCOMPRESSED {
        return false;
    }
    let Ok(probe) =
        agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
    else {
        return false;
    };
    agreement::agree_ephemeral(
        probe,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, point),
        |_| (),
    )
    .is_ok()
}

/// HKDF（RFC 5869。SHA-256）。出す長さは 32 バイトまで（1 回の展開で足りる）。
fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let prk = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, salt), ikm);
    let mut ctx = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, prk.as_ref()));
    ctx.update(info);
    ctx.update(&[HKDF_FIRST_BLOCK]);
    ctx.sign().as_ref()[..len].to_vec()
}

/// 本文を暗号化する（RFC 8291）。送るたびに使い捨ての鍵と salt を作る。
pub(crate) fn encrypt(subscription: &Subscription, plaintext: &[u8]) -> Result<Vec<u8>, PushError> {
    let rng = SystemRandom::new();
    let mut salt = [0u8; SALT_LEN];
    rng.fill(&mut salt).map_err(|_| PushError::Crypto)?;
    let sender = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| PushError::Crypto)?;
    let sender_public = sender.compute_public_key().map_err(|_| PushError::Crypto)?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &subscription.p256dh);
    agreement::agree_ephemeral(sender, &peer, |secret| {
        encrypt_with(
            secret,
            &subscription.p256dh,
            sender_public.as_ref(),
            &subscription.auth,
            &salt,
            plaintext,
        )
    })
    .map_err(|_| PushError::Crypto)?
}

/// 鍵の交換の結果（`ecdh_secret`）から先の暗号化。RFC 8291 の付録の値で確かめられるよう分けてある
/// （`ring` の使い捨ての鍵には、決まった値を入れられない）。
fn encrypt_with(
    ecdh_secret: &[u8],
    ua_public: &[u8],
    as_public: &[u8],
    auth: &[u8],
    salt: &[u8; SALT_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, PushError> {
    // 頭と中身と区切りと認証タグを合わせた本文の全体が、プッシュのサービスの受ける大きさに収まること（RFC 8291 §4）。
    // 収まれば、1 つのレコード（`RECORD_SIZE`）にも収まる
    let header_len = KEYID_AT + as_public.len();
    if header_len + plaintext.len() + DELIMITER_LEN + TAG_LEN > MAX_MESSAGE_BYTES {
        return Err(PushError::TooLarge);
    }
    let key_info = [b"WebPush: info\0".as_slice(), ua_public, as_public].concat();
    let ikm = hkdf(auth, ecdh_secret, &key_info, IKM_LEN);
    let cek = hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", CEK_LEN);
    let nonce: [u8; NONCE_LEN] = hkdf(salt, &ikm, b"Content-Encoding: nonce\0", NONCE_LEN)
        .try_into()
        .map_err(|_| PushError::Crypto)?;
    let key = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_128_GCM, &cek).map_err(|_| PushError::Crypto)?,
    );
    let mut record = [plaintext, &[LAST_RECORD_DELIMITER]].concat();
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::empty(),
        &mut record,
    )
    .map_err(|_| PushError::Crypto)?;
    let id_len = u8::try_from(as_public.len()).map_err(|_| PushError::Crypto)?;
    let mut out = Vec::with_capacity(header_len + record.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(id_len);
    out.extend_from_slice(as_public);
    out.extend_from_slice(&record);
    Ok(out)
}

/// 文を UTF-8 のバイト数で切る（字の途中では切らない）。切ったら `…` を付け、付けた分も含めて `max` に収める（`max` が印より短いときは印だけ）。
pub(crate) fn cut_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let room = max.saturating_sub(ELLIPSIS.len());
    let end = text
        .char_indices()
        .map(|(i, c)| i + c.len_utf8())
        .take_while(|&end| end <= room)
        .last()
        .unwrap_or(0);
    format!("{}{ELLIPSIS}", &text[..end])
}

/// 通知の中身（Mac の通知と同じ文）。`agent` は押したときに開く会話。タイトルと本文をまず決めた長さで切り、
/// JSON にしたあと（改行・引用符は倍に増える）も `PAYLOAD_MAX_BYTES` に収まるまで、本文・タイトルの順に縮める。
pub(crate) fn payload(title: &str, body: &str, agent: &str) -> Vec<u8> {
    let mut title_max = TITLE_MAX_BYTES;
    let mut body_max = BODY_MAX_BYTES;
    loop {
        let bytes = json!({ "title": cut_bytes(title, title_max), "body": cut_bytes(body, body_max), "agent": agent })
            .to_string()
            .into_bytes();
        let over = bytes.len().saturating_sub(PAYLOAD_MAX_BYTES);
        if over == 0 || (body_max == 0 && title_max == 0) {
            return bytes;
        }
        if body_max > 0 {
            body_max = body_max.saturating_sub(over);
        } else {
            title_max = title_max.saturating_sub(over);
        }
    }
}

/// 送る頼みの中身（送るのは呼ぶ側。リダイレクトは追わないこと）。`Debug` では見出しの値（VAPID の JWT）を出さない。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PushRequest {
    pub url: String,
    /// 見出し（名前は小文字）。
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl std::fmt::Debug for PushRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| *name).collect();
        f.debug_struct("PushRequest")
            .field("url", &self.url)
            .field("headers", &names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// 通知を 1 つ送る頼みを作る。送り先は、購読を受けたときにも確かめたが、ここでも確かめる。
/// 作れなければ、`PushResult::from` で結果に直す（受けない送り先なら `Gone`）。
pub(crate) fn request(
    subscription: &Subscription,
    payload: &[u8],
    key: &VapidKey,
    now_secs: u64,
) -> Result<PushRequest, PushError> {
    if !is_allowed_endpoint(&subscription.endpoint) {
        return Err(PushError::BadEndpoint);
    }
    let body = encrypt(subscription, payload)?;
    Ok(PushRequest {
        url: subscription.endpoint.clone(),
        headers: vec![
            (
                "authorization",
                key.authorization(&subscription.endpoint, now_secs)?,
            ),
            ("content-encoding", "aes128gcm".to_owned()),
            ("content-type", "application/octet-stream".to_owned()),
            ("ttl", PUSH_TTL_SECS.to_string()),
            ("urgency", PUSH_URGENCY.to_owned()),
        ],
        body,
    })
}

// ---- 送る係 ----

/// 送り先が返事を返すまで待つ長さ。過ぎたら失敗として捨てる。
pub(crate) const PUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Mac の画面から送る係へ渡す知らせの数の上限。送る係が詰まっていたら、それより後の知らせは捨てる
/// （Mac の画面を止めない）。
pub(crate) const PUSH_QUEUE: usize = 64;

/// 人の回答を待っている物。知らせを送り直す前に、同じ物をまだ待っているかを確かめます。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    /// 投稿のカード（投稿の ID）。
    Card(String),
    /// エージェントの会話の確認・質問・MCP サーバーの質問（スマホのカードの ID）と、ブラウザの操作。
    Permission {
        agent: String,
        id: String,
    },
    Question {
        agent: String,
        id: String,
    },
    Elicitation {
        agent: String,
        id: String,
    },
    Browser {
        agent: String,
        id: u64,
    },
}

/// スマホへ送る知らせ（Mac の通知と同じ文）。`agent` は押したときに開く会話（エージェントの鍵か、チャンネルとスレッドの場所の鍵）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub agent: String,
    pub title: String,
    pub body: String,
    /// 人の回答を待っていることの知らせなら、その相手。見ているはずの端末に届いていなかったら、あとからその端末へ送ります。
    pub waits: Option<Waiting>,
    /// この端末にだけ送る（`None` なら全部の端末）。
    pub only: Option<String>,
}

/// 送った返事の HTTP の状態。届かなかった（つながらない・時間切れ）なら `None`。
pub(crate) type Sent = std::pin::Pin<Box<dyn std::future::Future<Output = Option<u16>> + Send>>;

/// 送る口（テストでは作り物にして、本物の送り先に触らない）。
pub(crate) trait Transport: Send + Sync {
    fn send(&self, request: PushRequest) -> Sent;
}

/// 本物の送る口。リダイレクトは追わず（SSRF を防ぐ）、`PUSH_TIMEOUT` で打ち切る。
struct HttpTransport(reqwest::Client);

impl HttpTransport {
    fn new() -> Option<Self> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(PUSH_TIMEOUT)
            .build()
            .ok()
            .map(Self)
    }
}

impl Transport for HttpTransport {
    fn send(&self, request: PushRequest) -> Sent {
        let mut builder = self.0.post(&request.url).body(request.body);
        for (name, value) in request.headers {
            builder = builder.header(name, value);
        }
        Box::pin(async move {
            builder
                .send()
                .await
                .ok()
                .map(|response| response.status().as_u16())
        })
    }
}

/// 送る係を始め、知らせを渡す口を返す。口を捨てる（遠隔操作をオフにする）と止まる。
pub(crate) fn spawn_sender(
    runtime: &tokio::runtime::Handle,
    auth: crate::remote_auth::RemoteAuth,
    viewing: crate::remote_app::Viewing,
) -> tokio::sync::mpsc::Sender<Notice> {
    let (sender, mut notices) = tokio::sync::mpsc::channel::<Notice>(PUSH_QUEUE);
    runtime.spawn(async move {
        let Some(transport) = HttpTransport::new() else {
            // 知らせを受ける口が閉じるので、渡す側（`push_notify`）が「止まっている」とログに残す
            eprintln!("プッシュ通知の送信処理を作成できませんでした");
            return;
        };
        while let Some(notice) = notices.recv().await {
            let keys = auth.clone();
            // 鍵を作り直したら、全部の端末の購読を外す（`RemoteAuth` の鍵は、ここで初めて取る）
            let load_key = move || vapid_key(move || keys.lock().forget_all_push());
            deliver(&auth, &viewing, &transport, load_key, &notice, unix_secs()).await;
        }
    });
    sender
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// 知らせを 1 つ、購読のある端末へ送り、端末ごとの結果を返す（tanacode の `pushNotify`）。
/// - スマホでその会話を開いて見ている端末には送らない（Mac の通知と同じ。ほかの端末には送る）
/// - 404・410・受けない送り先（`Gone`）は、その購読を外す。そのほかの失敗（403・429・5xx・つながらない）は
///   ログに残して捨て、送り直さない（次の知らせでまた試す。tanacode と同じ）
/// - 送る相手（購読があり、その会話を見ていない端末）が無ければ、鍵を読まずに戻る（キーチェーンに触らない。tanacode と同じ）
/// - 鍵の持つ順: `load_key`（キーチェーンを読み、鍵を作り直したら `RemoteAuth` の鍵を取って購読を外す）は、
///   `RemoteAuth` の鍵を持たずに呼ぶ。`RemoteAuth` の鍵は、購読を読む・外す短い間だけ持つ
pub(crate) async fn deliver(
    auth: &crate::remote_auth::RemoteAuth,
    viewing: &crate::remote_app::Viewing,
    transport: &dyn Transport,
    load_key: impl FnOnce() -> Result<std::sync::Arc<VapidKey>, PushError> + Send + 'static,
    notice: &Notice,
    now_secs: u64,
) -> Vec<(String, PushResult)> {
    // 送る端末を選ぶ（その会話を前に出して見ている端末を除く）
    let targets = || -> Vec<(String, Subscription)> {
        let watching = viewing.watching(notice);
        auth.lock()
            .push_subscriptions()
            .into_iter()
            .filter(|(device, _)| {
                !watching.contains(device) && notice.only.as_ref().is_none_or(|only| only == device)
            })
            .collect()
    };
    // 送る相手が無ければ、鍵を読まない（キーチェーンに触らない・作らない。tanacode と同じ）
    if targets().is_empty() {
        return Vec::new();
    }
    let key = match tokio::task::spawn_blocking(load_key).await {
        Ok(Ok(key)) => key,
        // 鍵が用意できない（ログは `load_vapid_key` が残す）
        _ => return Vec::new(),
    };
    // 鍵を作り直したときは全部の購読が外れているので、選び直す（前の鍵の購読へは送らない）
    let targets = targets();
    let payload = payload(&notice.title, &notice.body, &notice.agent);
    // 端末へは同時に送る（1 つの端末が遅くても、ほかの端末を待たせない。tanacode と同じ）
    let sends = targets.into_iter().map(|(device, subscription)| {
        let payload = &payload;
        let key = &key;
        async move {
            let result = match request(&subscription, payload, key, now_secs) {
                Ok(request) => match transport.send(request).await {
                    Some(status) => PushResult::from_status(status),
                    None => PushResult::Failed,
                },
                Err(error) => PushResult::from(error),
            };
            (device, subscription.endpoint, result)
        }
    });
    let sent = futures_util::future::join_all(sends).await;
    let mut results = Vec::with_capacity(sent.len());
    for (device, endpoint, result) in sent {
        match result {
            PushResult::Gone => auth.lock().drop_push(&device, &endpoint),
            PushResult::Failed => eprintln!("プッシュ通知を送れませんでした（端末 {device}）"),
            PushResult::Ok => {}
        }
        results.push((device, result));
    }
    results
}

/// ほかのモジュールのテストで使う購読の JSON（RFC 8291 の付録の受け手の鍵と、Apple の送り先）。
#[cfg(test)]
pub(crate) fn test_subscription_json(endpoint: &str) -> Value {
    json!({
        "endpoint": endpoint,
        "keys": { "p256dh": tests::RFC_UA_PUBLIC, "auth": tests::RFC_AUTH },
    })
}

/// `test_subscription_json` を確かめて読んだもの。
#[cfg(test)]
pub(crate) fn test_subscription(endpoint: &str) -> Subscription {
    Subscription::parse(&test_subscription_json(endpoint)).expect("テストの購読は確かめに通る")
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8291 Appendix A
    const RFC_PLAINTEXT: &str = "When I grow up, I want to be a watermelon";
    pub(super) const RFC_UA_PUBLIC: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const RFC_AS_PUBLIC: &str =
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const RFC_ECDH_SECRET: &str = "kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs";
    const RFC_SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    pub(super) const RFC_AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";
    const RFC_BODY: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";
    const ENDPOINT: &str = "https://web.push.apple.com/QGuQyavXutnMH9";
    /// 2026-11-26 00:00 UTC（UNIX 秒）。
    const NOW: u64 = 1_795_651_200;

    fn bytes(text: &str) -> Vec<u8> {
        from_b64url(text).unwrap()
    }

    fn rfc_subscription() -> Subscription {
        Subscription::parse(
            &json!({ "endpoint": ENDPOINT, "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH } }),
        )
        .unwrap()
    }

    /// 受け取る側（スマホのブラウザ）と同じ手順で読む。`ua` は受け手の使い捨ての鍵（一度だけ鍵の交換に使える）。
    fn decrypt(body: &[u8], ua: agreement::EphemeralPrivateKey, auth: &[u8]) -> Vec<u8> {
        let ua_public = ua.compute_public_key().unwrap().as_ref().to_vec();
        let salt = &body[..SALT_LEN];
        assert_eq!(
            u32::from_be_bytes(body[RS_AT..IDLEN_AT].try_into().unwrap()),
            RECORD_SIZE
        );
        let id_len = body[IDLEN_AT] as usize;
        let as_public = &body[KEYID_AT..KEYID_AT + id_len];
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_public);
        let secret = agreement::agree_ephemeral(ua, &peer, |s| s.to_vec()).unwrap();
        let key_info = [b"WebPush: info\0".as_slice(), &ua_public, as_public].concat();
        let ikm = hkdf(auth, &secret, &key_info, IKM_LEN);
        let cek = hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", CEK_LEN);
        let nonce: [u8; NONCE_LEN] = hkdf(salt, &ikm, b"Content-Encoding: nonce\0", NONCE_LEN)
            .try_into()
            .unwrap();
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).unwrap());
        let mut data = body[KEYID_AT + id_len..].to_vec();
        let plain = key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::empty(),
                &mut data,
            )
            .unwrap();
        assert_eq!(plain.last(), Some(&LAST_RECORD_DELIMITER));
        plain[..plain.len() - 1].to_vec()
    }

    /// テスト用の受け手（使い捨ての鍵と、その公開鍵で作った購読）。
    fn receiver() -> (agreement::EphemeralPrivateKey, Subscription) {
        let ua =
            agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
                .unwrap();
        let public = ua.compute_public_key().unwrap();
        let subscription = Subscription::parse(&json!({
            "endpoint": ENDPOINT,
            "keys": { "p256dh": b64url(public.as_ref()), "auth": b64url(&[7u8; AUTH_LEN]) },
        }))
        .unwrap();
        (ua, subscription)
    }

    #[test]
    fn rfc_8291_の付録の例と同じものを作る() {
        let salt: [u8; SALT_LEN] = bytes(RFC_SALT).try_into().unwrap();
        let body = encrypt_with(
            &bytes(RFC_ECDH_SECRET),
            &bytes(RFC_UA_PUBLIC),
            &bytes(RFC_AS_PUBLIC),
            &bytes(RFC_AUTH),
            &salt,
            RFC_PLAINTEXT.as_bytes(),
        )
        .unwrap();
        assert_eq!(b64url(&body), RFC_BODY);
    }

    #[test]
    fn 送るたびに鍵と_salt_を作り_受け取る側の鍵で読める() {
        let (ua, subscription) = receiver();
        let a = encrypt(&subscription, "質問があります".as_bytes()).unwrap();
        let b = encrypt(&subscription, "質問があります".as_bytes()).unwrap();
        assert_ne!(a, b);
        assert_eq!(
            decrypt(&a, ua, &subscription.auth),
            "質問があります".as_bytes()
        );
    }

    #[test]
    fn 頭を含めた本文の全体が_4096_バイトを超える中身は断る() {
        let subscription = rfc_subscription();
        // RFC 8291 §4: 頭 86 バイト・区切り 1・タグ 16 を引いた 3993 バイトまで
        let limit = MAX_MESSAGE_BYTES - (KEYID_AT + P256_POINT_LEN) - DELIMITER_LEN - TAG_LEN;
        assert_eq!(limit, 3993);
        assert_eq!(
            encrypt(&subscription, &vec![b'a'; limit]).unwrap().len(),
            MAX_MESSAGE_BYTES
        );
        assert!(encrypt(&subscription, &vec![b'a'; limit]).is_ok());
        assert_eq!(
            encrypt(&subscription, &vec![b'a'; limit + 1]),
            Err(PushError::TooLarge)
        );
    }

    /// `vapid t=<header>.<claims>.<signature>, k=<key>` を分ける。
    fn split_authorization(header: &str) -> (String, String, String, String) {
        let rest = header.strip_prefix("vapid t=").unwrap();
        let (jwt, key) = rest.split_once(", k=").unwrap();
        let mut parts = jwt.split('.');
        let (h, c, s) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        assert!(parts.next().is_none());
        (h.to_owned(), c.to_owned(), s.to_owned(), key.to_owned())
    }

    #[test]
    fn vapid_の_jwt_は送り先の_origin_と_12_時間の期限とアプリの_url_を入れ_公開鍵で確かめられる() {
        let key = VapidKey::generate().unwrap();
        assert!(is_valid_p256_point(&bytes(&key.public_key())));
        let (header, claims, signed, public) =
            split_authorization(&key.authorization(ENDPOINT, NOW).unwrap());
        assert_eq!(public, key.public_key());
        let header_json: Value = serde_json::from_slice(&bytes(&header)).unwrap();
        assert_eq!(header_json, json!({ "typ": "JWT", "alg": "ES256" }));
        let claims_json: Value = serde_json::from_slice(&bytes(&claims)).unwrap();
        assert_eq!(
            claims_json,
            json!({ "aud": "https://web.push.apple.com", "exp": NOW + VAPID_LIFETIME_SECS, "sub": VAPID_SUBJECT })
        );
        let verifier =
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, bytes(&public));
        let input = format!("{header}.{claims}");
        assert!(verifier.verify(input.as_bytes(), &bytes(&signed)).is_ok());
        // 受けない送り先には署名しない
        assert_eq!(
            key.authorization("https://example.com/x", NOW).unwrap_err(),
            PushError::BadEndpoint
        );
    }

    #[test]
    fn 置いておいた鍵を読み直しても同じ鍵で_壊れた値は断る() {
        let key = VapidKey::generate().unwrap();
        let again = VapidKey::from_stored(&key.to_stored()).unwrap();
        assert_eq!(again.public_key(), key.public_key());
        assert!(!format!("{key:?}").contains(&key.to_stored()));
        assert_eq!(
            VapidKey::from_stored("AAAA").unwrap_err(),
            PushError::BadKey
        );
        assert_eq!(VapidKey::from_stored("%%%").unwrap_err(), PushError::BadKey);
    }

    #[test]
    fn 送り先は_https_の_push_apple_com_の下だけを受ける() {
        assert!(is_allowed_endpoint("https://web.push.apple.com/abc"));
        assert!(is_allowed_endpoint("https://push.apple.com/abc"));
        let long = format!(
            "https://web.push.apple.com/{}",
            "x".repeat(MAX_ENDPOINT_LEN)
        );
        for bad in [
            "http://web.push.apple.com/abc",
            "https://push.apple.com.evil.example/abc",
            "https://evilpush.apple.com.example/",
            "https://notpush.apple.com/abc",
            "https://user:pass@web.push.apple.com/abc",
            "https://web.push.apple.com:8443/abc",
            "https://127.0.0.1/abc",
            "https://fcm.googleapis.com/fcm/send/x",
            "not a url",
            long.as_str(),
        ] {
            assert!(!is_allowed_endpoint(bad), "{bad}");
        }
    }

    #[test]
    fn 購読は送り先と鍵の形を確かめる() {
        let good =
            json!({ "endpoint": ENDPOINT, "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH } });
        let subscription = Subscription::parse(&good).unwrap();
        assert_eq!(subscription.to_json(), good);
        // 末尾に = を付けるブラウザの形も読む
        let padded = json!({ "endpoint": ENDPOINT, "keys": { "p256dh": format!("{RFC_UA_PUBLIC}="), "auth": format!("{RFC_AUTH}==") } });
        assert_eq!(Subscription::parse(&padded), Some(subscription));
        let not_a_point = b64url(&[P256_UNCOMPRESSED; P256_POINT_LEN]);
        for bad in [
            json!({ "endpoint": "https://fcm.googleapis.com/x", "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH } }),
            json!({ "endpoint": ENDPOINT, "keys": { "p256dh": "AAAA", "auth": RFC_AUTH } }),
            // 長さは合っていても、P-256 の点でなければ受けない
            json!({ "endpoint": ENDPOINT, "keys": { "p256dh": not_a_point, "auth": RFC_AUTH } }),
            json!({ "endpoint": ENDPOINT, "keys": { "p256dh": RFC_UA_PUBLIC, "auth": "AAAA" } }),
            json!({ "endpoint": ENDPOINT }),
            json!({ "endpoint": 42 }),
            Value::Null,
        ] {
            assert_eq!(Subscription::parse(&bad), None, "{bad}");
        }
    }

    #[test]
    fn 文は字の途中で切らず_印を含めて上限に収める() {
        assert_eq!(cut_bytes("短い", 300), "短い");
        let cut = cut_bytes(&"あ".repeat(10), 10);
        assert_eq!(cut, "ああ…");
        assert!(cut.len() <= 10);
        assert_eq!(cut_bytes("abc", 2), ELLIPSIS);
    }

    #[test]
    fn 通知の中身は_json_にしたあとも上限に収める() {
        let short: Value = serde_json::from_slice(&payload("題", "本文", "a1")).unwrap();
        assert_eq!(
            short,
            json!({ "title": "題", "body": "本文", "agent": "a1" })
        );
        for (title, body) in [
            ("あ".repeat(500), "い".repeat(2000)),
            ("t".to_owned(), "\n".repeat(2700)),
            ("\"".repeat(300), "\u{1}".repeat(2700)),
        ] {
            let bytes = payload(&title, &body, "a1");
            assert!(bytes.len() <= PAYLOAD_MAX_BYTES, "{}", bytes.len());
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(value["body"].as_str().unwrap().ends_with(ELLIPSIS));
        }
    }

    #[test]
    fn 送る頼みは暗号化した中身と署名と見出しを持つ() {
        let (ua, subscription) = receiver();
        let key = VapidKey::generate().unwrap();
        let request = request(&subscription, br#"{"title":"t"}"#, &key, NOW).unwrap();
        assert_eq!(request.url, ENDPOINT);
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(header("content-encoding").as_deref(), Some("aes128gcm"));
        assert_eq!(header("ttl"), Some(PUSH_TTL_SECS.to_string()));
        assert_eq!(header("urgency").as_deref(), Some(PUSH_URGENCY));
        let authorization = header("authorization").unwrap();
        assert!(authorization.starts_with("vapid t="));
        // Debug には JWT と auth を出さない
        assert!(!format!("{request:?}").contains(&authorization));
        assert!(!format!("{subscription:?}").contains(&b64url(&subscription.auth)));
        assert_eq!(
            decrypt(&request.body, ua, &subscription.auth),
            br#"{"title":"t"}"#
        );
        // 送る直前にも送り先を確かめ、受けない送り先なら購読を外させる（tanacode と同じ）
        let wrong = Subscription {
            endpoint: "https://example.com/x".to_owned(),
            ..subscription
        };
        let error = super::request(&wrong, b"{}", &key, NOW).unwrap_err();
        assert_eq!(error, PushError::BadEndpoint);
        assert_eq!(PushResult::from(error), PushResult::Gone);
        for error in [
            PushError::BadKey,
            PushError::TooLarge,
            PushError::Crypto,
            PushError::Keychain,
        ] {
            assert_eq!(PushResult::from(error), PushResult::Failed);
        }
    }

    #[test]
    fn 送り先の返事から結果を決める() {
        assert_eq!(PushResult::from_status(201), PushResult::Ok);
        assert_eq!(PushResult::from_status(404), PushResult::Gone);
        assert_eq!(PushResult::from_status(410), PushResult::Gone);
        for status in [302, 400, 429, 500] {
            assert_eq!(PushResult::from_status(status), PushResult::Failed);
        }
    }

    #[test]
    fn 送り主の鍵は一度作ってキーチェーンに置き_同じ鍵を使い続ける() {
        let key = vapid_key(|| ()).unwrap();
        assert_eq!(vapid_key(|| ()).unwrap().public_key(), key.public_key());
        // テストではメモリの置き場所（本物のキーチェーンには触らない）
        let stored = keychain::STORED.lock().unwrap().clone().unwrap();
        assert_eq!(
            VapidKey::from_stored(&stored).unwrap().public_key(),
            key.public_key()
        );
    }

    /// テスト用の置き場所。置いた値・読めない・置けない、を入れられる。
    #[derive(Default)]
    struct FakeStore {
        stored: std::sync::Mutex<Option<String>>,
        load_fails: bool,
        /// 置いてあるが、文字として読めない（keyring の BadEncoding に当たる）。
        broken: bool,
        save_fails: bool,
        loads: std::sync::atomic::AtomicUsize,
    }

    impl KeyStore for FakeStore {
        fn load(&self) -> Result<StoredKey, PushError> {
            self.loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.load_fails {
                return Err(PushError::Keychain);
            }
            if self.broken {
                return Ok(StoredKey::Broken);
            }
            let stored = self.stored.lock().unwrap().clone();
            Ok(stored.map_or(StoredKey::Missing, StoredKey::Value))
        }

        fn save(&self, value: &str) -> Result<(), PushError> {
            if self.save_fails {
                return Err(PushError::Keychain);
            }
            *self.stored.lock().unwrap() = Some(value.to_owned());
            Ok(())
        }
    }

    /// 鍵を読み、購読を外させたかと一緒に返す。
    fn load(
        store: &FakeStore,
        cache: &mut KeyCache,
        now: std::time::Instant,
    ) -> (Result<std::sync::Arc<VapidKey>, PushError>, bool) {
        let mut forgot = false;
        let key = load_vapid_key(store, cache, now, || forgot = true);
        (key, forgot)
    }

    #[test]
    fn 置いた鍵はそのまま使い_購読は外さない() {
        let key = VapidKey::generate().unwrap();
        let store = FakeStore {
            stored: std::sync::Mutex::new(Some(key.to_stored())),
            ..Default::default()
        };
        let (loaded, forgot) = load(&store, &mut KeyCache::default(), std::time::Instant::now());
        assert_eq!(loaded.unwrap().public_key(), key.public_key());
        assert!(!forgot);
    }

    #[test]
    fn 壊れた値_文字として読めない値_無いときは作り直して置き_全部の端末の購読を外す() {
        // （置いた値, 文字として読めないか）
        for (stored, broken) in [
            (Some("AAAA".to_owned()), false),
            (None, true),
            (None, false),
        ] {
            let store = FakeStore {
                stored: std::sync::Mutex::new(stored),
                broken,
                ..Default::default()
            };
            let mut cache = KeyCache::default();
            let (loaded, forgot) = load(&store, &mut cache, std::time::Instant::now());
            let key = loaded.unwrap();
            assert!(forgot);
            let saved = store.stored.lock().unwrap().clone().unwrap();
            assert_eq!(
                VapidKey::from_stored(&saved).unwrap().public_key(),
                key.public_key()
            );
            // 二度目からは控えを使い、キーチェーンを読み直さない
            let (again, forgot) = load(&store, &mut cache, std::time::Instant::now());
            assert_eq!(again.unwrap().public_key(), key.public_key());
            assert!(!forgot);
            assert_eq!(store.loads.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn 読めないときは作り直さず_しばらく読み直さない() {
        let store = FakeStore {
            stored: std::sync::Mutex::new(Some("AAAA".to_owned())),
            load_fails: true,
            ..Default::default()
        };
        let mut cache = KeyCache::default();
        let start = std::time::Instant::now();
        let (loaded, forgot) = load(&store, &mut cache, start);
        assert_eq!(loaded.unwrap_err(), PushError::Keychain);
        assert!(!forgot);
        // 置いた値には触らない
        assert_eq!(store.stored.lock().unwrap().as_deref(), Some("AAAA"));
        let (loaded, _) = load(&store, &mut cache, start + KEYCHAIN_RETRY / 2);
        assert_eq!(loaded.unwrap_err(), PushError::Keychain);
        assert_eq!(store.loads.load(std::sync::atomic::Ordering::SeqCst), 1);
        // 間を空けたら読み直す
        let _ = load(&store, &mut cache, start + KEYCHAIN_RETRY);
        assert_eq!(store.loads.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn 置けないときは鍵を使わず_購読も外さない() {
        let store = FakeStore {
            save_fails: true,
            ..Default::default()
        };
        let mut cache = KeyCache::default();
        let (loaded, forgot) = load(&store, &mut cache, std::time::Instant::now());
        assert_eq!(loaded.unwrap_err(), PushError::Keychain);
        assert!(!forgot);
        assert!(cache.key.is_none());
    }

    /// テスト用の送る口。送り先ごとに返す状態を決めておき、送った頼みを控える。本物の送り先には触らない。
    /// 送っている間に `RemoteAuth` の鍵を持っていないことも確かめる。
    struct FakeTransport {
        auth: crate::remote_auth::RemoteAuth,
        statuses: std::collections::HashMap<String, Option<u16>>,
        sent: std::sync::Mutex<Vec<PushRequest>>,
    }

    impl Transport for FakeTransport {
        fn send(&self, request: PushRequest) -> Sent {
            assert!(!self.auth.is_locked(), "送る間は RemoteAuth の鍵を持たない");
            let status = self.statuses.get(&request.url).copied().flatten();
            self.sent.lock().unwrap().push(request);
            Box::pin(async move { status })
        }
    }

    fn endpoint(name: &str) -> String {
        format!("https://web.push.apple.com/{name}")
    }

    /// 端末ごとに購読を置いた本人確認と、送り先ごとの返事を決めた送る口。
    fn setup(devices: &[(&str, Option<u16>)]) -> (crate::remote_auth::RemoteAuth, FakeTransport) {
        let auth = crate::remote_auth::RemoteAuth::memory();
        let mut statuses = std::collections::HashMap::new();
        for (device, status) in devices {
            auth.add_test_device(device, Some(&test_subscription(&endpoint(device))));
            statuses.insert(endpoint(device), *status);
        }
        let transport = FakeTransport {
            auth: auth.clone(),
            statuses,
            sent: std::sync::Mutex::new(Vec::new()),
        };
        (auth, transport)
    }

    fn notice() -> Notice {
        Notice {
            agent: "a1".to_owned(),
            title: "@claude · 調べもの".to_owned(),
            body: "質問しています".to_owned(),
            waits: Some(Waiting::Card("p1".to_owned())),
            only: None,
        }
    }

    /// 本番と同じく、鍵を作り直したら `RemoteAuth` の鍵を取って購読を外す読み方。呼ばれた時点で鍵を持っていないことを確かめる。
    fn key_loader(
        auth: &crate::remote_auth::RemoteAuth,
    ) -> impl FnOnce() -> Result<std::sync::Arc<VapidKey>, PushError> + Send + 'static {
        let auth = auth.clone();
        move || {
            assert!(!auth.is_locked(), "鍵を読む間は RemoteAuth の鍵を持たない");
            let mut cache = KeyCache::default();
            let store = FakeStore::default();
            // 無い鍵を作るので、購読を外す道（`RemoteAuth` の鍵を取る）を通る。持ったまま呼ばれていれば、ここで止まる
            load_vapid_key(&store, &mut cache, std::time::Instant::now(), || {
                let _ = auth.lock().push_subscriptions();
            })
        }
    }

    #[tokio::test]
    async fn 知らせは購読のある端末へ送り_届かない購読だけを外す() {
        let (auth, transport) = setup(&[
            ("ok", Some(201)),
            ("gone", Some(410)),
            ("missing", Some(404)),
            ("forbidden", Some(403)),
            ("busy", Some(429)),
            ("offline", None),
        ]);
        let viewing = crate::remote_app::Viewing::default();
        let results = deliver(&auth, &viewing, &transport, key_loader(&auth), &notice(), 1).await;
        let result = |device: &str| results.iter().find(|(d, _)| d == device).map(|(_, r)| *r);
        assert_eq!(result("ok"), Some(PushResult::Ok));
        assert_eq!(result("gone"), Some(PushResult::Gone));
        assert_eq!(result("missing"), Some(PushResult::Gone));
        // 403・429・つながらないは、外さずに捨てる（送り直さない）
        assert_eq!(result("forbidden"), Some(PushResult::Failed));
        assert_eq!(result("busy"), Some(PushResult::Failed));
        assert_eq!(result("offline"), Some(PushResult::Failed));
        let mut left: Vec<String> = auth
            .lock()
            .push_subscriptions()
            .into_iter()
            .map(|(device, _)| device)
            .collect();
        left.sort();
        assert_eq!(left, ["busy", "forbidden", "offline", "ok"]);
        // 1 つの端末へ 1 回だけ送り、送り直さない
        assert_eq!(transport.sent.lock().unwrap().len(), 6);
        let sent = transport.sent.lock().unwrap();
        let first = &sent[0];
        assert!(
            first
                .headers
                .iter()
                .any(|(name, _)| *name == "authorization")
        );
        assert!(first.url.starts_with("https://web.push.apple.com/"));
    }

    #[tokio::test]
    async fn その会話を前に出して見ている端末には送らない() {
        let (auth, transport) = setup(&[("watching", Some(201)), ("other", Some(201))]);
        let viewing = crate::remote_app::Viewing::default();
        viewing.update(1, |seen| {
            seen.device = "watching".to_owned();
            seen.agent = Some("a1".to_owned());
            seen.visible = true;
        });
        // 裏に回っている画面は見ていない
        viewing.update(2, |seen| {
            seen.device = "other".to_owned();
            seen.agent = Some("a1".to_owned());
            seen.visible = false;
        });
        let results = deliver(&auth, &viewing, &transport, key_loader(&auth), &notice(), 1).await;
        assert_eq!(results, vec![("other".to_owned(), PushResult::Ok)]);
        // その会話のファイルなどの画面を出している間は、確認が見えないので送る
        viewing.update(1, |seen| seen.panel = true);
        let results = deliver(&auth, &viewing, &transport, key_loader(&auth), &notice(), 1).await;
        assert_eq!(results.len(), 2);
        viewing.update(1, |seen| seen.panel = false);
        // 応答が無くなった端末には、その端末にだけ送り直す
        let missed = viewing
            .update(1, |seen| {
                seen.silent = true;
                seen.missed.take()
            })
            .expect("見ているはずの端末への知らせを控える");
        let again = Notice {
            only: Some("watching".to_owned()),
            ..missed.0
        };
        let results = deliver(&auth, &viewing, &transport, key_loader(&auth), &again, 1).await;
        assert_eq!(results, vec![("watching".to_owned(), PushResult::Ok)]);
        viewing.update(1, |seen| seen.silent = false);
        // 回答を待っていない知らせは控えない
        let finished = Notice {
            waits: None,
            ..notice()
        };
        deliver(&auth, &viewing, &transport, key_loader(&auth), &finished, 1).await;
        assert_eq!(viewing.update(1, |seen| seen.missed.take()), None);
        // 別の会話の知らせなら、見ている端末にも送る
        let other = Notice {
            agent: "a2".to_owned(),
            ..notice()
        };
        let results = deliver(&auth, &viewing, &transport, key_loader(&auth), &other, 1).await;
        assert_eq!(results.len(), 2);
    }

    #[tokio::test]
    async fn 鍵が用意できなければ送らない() {
        let (auth, transport) = setup(&[("ok", Some(201))]);
        let viewing = crate::remote_app::Viewing::default();
        let results = deliver(
            &auth,
            &viewing,
            &transport,
            || Err(PushError::Keychain),
            &notice(),
            1,
        )
        .await;
        assert!(results.is_empty());
        assert!(transport.sent.lock().unwrap().is_empty());
        assert_eq!(auth.lock().push_subscriptions().len(), 1);
    }

    #[tokio::test]
    async fn 送る相手が無ければ鍵を読まない() {
        let viewing = crate::remote_app::Viewing::default();
        let never = || -> Result<std::sync::Arc<VapidKey>, PushError> {
            panic!("送る相手が無いのに鍵を読んだ")
        };
        // 購読のある端末が無い
        let (auth, transport) = setup(&[]);
        auth.add_test_device("off", None);
        let results = deliver(&auth, &viewing, &transport, never, &notice(), 1).await;
        assert!(results.is_empty());
        // 購読のある端末が、どれもその会話を前に出して見ている
        let (auth, transport) = setup(&[("watching", Some(201))]);
        viewing.update(1, |seen| {
            seen.device = "watching".to_owned();
            seen.agent = Some("a1".to_owned());
            seen.visible = true;
        });
        let results = deliver(&auth, &viewing, &transport, never, &notice(), 1).await;
        assert!(results.is_empty());
        assert!(transport.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn 鍵を作り直して購読が外れたら_前の購読へは送らない() {
        let (auth, transport) = setup(&[("ok", Some(201))]);
        let viewing = crate::remote_app::Viewing::default();
        let keys = auth.clone();
        // 本番と同じく、鍵を作り直したら全部の購読を外す
        let recreate = move || {
            keys.lock().forget_all_push();
            VapidKey::generate().map(std::sync::Arc::new)
        };
        let results = deliver(&auth, &viewing, &transport, recreate, &notice(), 1).await;
        assert!(results.is_empty());
        assert!(transport.sent.lock().unwrap().is_empty());
    }
}
