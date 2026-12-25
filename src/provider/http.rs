//! API の接続（OpenAI・Gemini・Ollama・OpenAI 互換）が使う HTTP クライアントと、待ち時間の上限。
//!
//! 切れた回線は TCP の keepalive で見つけます。モデルが長く考えていても、つながっていれば相手の OS が keepalive に答えるので、
//! 正常な待ちは切りません。つながったまま何も返さない接続先のために、受信が途絶えてよい長さの上限も付けます。

use super::refused;
use crate::handover::Cause;
use reqwest::Client;
use std::time::Duration;

/// 待ち時間の上限。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// 接続できるまで。
    pub connect: Duration,
    /// 応答の始まりか、ストリームの次のデータが届くまで。データが届くたびに数え直す。
    /// 大きなモデルの読み込みや長い推論では何分も無音になるため、長くする。
    pub silence: Duration,
}

const LIMITS: Limits = Limits {
    connect: Duration::from_secs(30),
    silence: Duration::from_secs(30 * 60),
};
/// 無音がこの長さ続いたら、回線が生きているかを確かめ始める。
const KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
/// 確かめる間隔と回数。続けて答えが無ければ切れたとする（合わせて約 90 秒）。
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_RETRIES: u32 = 4;
/// モデルの一覧や大きさを読む依頼の、全体の上限。
pub(super) const LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(test)]
tokio::task_local! {
    /// テストで使う短い上限。
    pub(crate) static TEST_LIMITS: Limits;
}

fn limits() -> Limits {
    #[cfg(test)]
    if let Ok(limits) = TEST_LIMITS.try_with(|limits| *limits) {
        return limits;
    }
    LIMITS
}

/// 依頼に使うクライアント。
pub(super) fn client() -> reqwest::Result<Client> {
    let limits = limits();
    Client::builder()
        .connect_timeout(limits.connect)
        .read_timeout(limits.silence)
        .tcp_keepalive(KEEPALIVE_IDLE)
        .tcp_keepalive_interval(KEEPALIVE_INTERVAL)
        .tcp_keepalive_retries(KEEPALIVE_RETRIES)
        .build()
}

/// 通信の失敗を、依頼の失敗にします。応答が途絶えたときは、そうと分かる文にします。
pub(super) fn failed(error: reqwest::Error) -> anyhow::Error {
    // 接続できなかった失敗には、つなぐ先の入った reqwest の文を残す。
    if error.is_timeout() && !error.is_connect() {
        refused(Cause::Elsewhere, crate::locale::text("api_no_response"))
    } else {
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// 応答の頭を返し、`gap` ごとに 1 文字ずつ `count` 文字を送ったあと、つないだまま黙る接続先。
    async fn trickle(gap: Duration, count: usize) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0_u8; 4096]).await;
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
            for _ in 0..count {
                tokio::time::sleep(gap).await;
                let _ = socket.write_all(b"x").await;
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        url
    }

    #[tokio::test]
    async fn データが届くたびに数え直し_途絶えたら失敗にする() {
        let limits = Limits {
            connect: Duration::from_secs(10),
            silence: Duration::from_millis(800),
        };
        // 全体では上限より長くかかるが、間は上限より短い。
        let url = trickle(Duration::from_millis(200), 8).await;
        let client = TEST_LIMITS.sync_scope(limits, client).unwrap();
        let mut stream = client.get(url).send().await.unwrap().bytes_stream();
        let mut received = 0;
        let error = loop {
            match stream.next().await.expect("失敗せずに終わった") {
                Ok(bytes) => received += bytes.len(),
                Err(error) => break failed(error),
            }
        };
        assert_eq!(received, 8);
        assert_eq!(crate::provider::cause_of(&error), Cause::Elsewhere);
        assert_eq!(error.to_string(), crate::locale::text("api_no_response"));
    }
}
