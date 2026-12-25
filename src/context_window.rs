//! モデルごとのコンテキストの大きさを決めます。
//!
//! 決め方は接続先によって違います。
//! - Ollama・Gemini・OpenAI 互換 API: 依頼を始めるときに、接続先の API からモデルの大きさを読みます（`provider::context_length`）。
//! - Claude Code: 依頼の最初に CLI へ聞き、CLI が測っている大きさ（自動圧縮の大きさ。既定は 400K、
//!   `/autocompact 1M` にしていれば 1M）を使います。答えはここに覚えておき、次の依頼の始めから使います。
//! - Codex: 依頼のあとに、CLI が書く会話の記録から `model_context_window` を読みます。
//! - OpenAI: API がモデルの一覧にも応答の使用量にも大きさを載せていないので、公式の値の表から決めます
//!   （`provider::openai::context_length`）。表に無いモデルは接続先ごとの既定。
//! - 読めないとき（CLI の答えがまだ無いときなど）は、接続先ごとの既定（`compact::default_window`）。
//! - 上限を超えたエラーの本文に大きさが書いてあれば（OpenAI の Chat Completions・vLLM など）、それを覚えて、
//!   次の依頼から使います（`from_error`）。OpenAI の Responses API のエラーには数が書かれていません。
//!
//! 決める順:
//! 1. エージェントの設定で手で入れた大きさ（`Connection::context_fixed`）。読まずにそのまま使います。
//! 2. 上で読めた大きさ。アプリの設定の「コンテキストの大きさの上限」より大きければ、上限にします。
//! 3. 読めなければ、アプリの設定の値か、接続先ごとの既定。

use crate::ProviderKind;
use crate::provider::{self, Connection};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};

/// 接続先の API に大きさを聞くときに待つ長さ。返事が無ければ既定に戻して依頼を進めます。
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Ollama で大きさを決めていないときに送る `num_ctx`（モデルがもっと小さければ、モデルの大きさ）。
const OLLAMA_DEFAULT: usize = 32_000;

/// 接続（ID）とモデルごとの、読めた大きさ。アプリを動かしている間だけ覚えます。
fn cache() -> &'static Mutex<HashMap<(String, String), usize>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, String), usize>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 前に読めた、そのモデルの大きさ。
pub(crate) fn remembered(connection: &str, model: &str) -> Option<usize> {
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&(connection.to_owned(), model.to_owned()))
        .copied()
}

/// 読めた大きさを覚えます。
pub(crate) fn remember(connection: &str, model: &str, window: usize) {
    if window == 0 {
        return;
    }
    cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert((connection.to_owned(), model.to_owned()), window);
}

/// 依頼に使う大きさ。`cap` は設定の大きさ（決めていなければ `None`）。
pub(crate) async fn resolve(connection: &Connection, model: &str, cap: Option<usize>) -> usize {
    let mut found = remembered(&connection.id, model);
    if found.is_none() {
        found = tokio::time::timeout(LOOKUP_TIMEOUT, provider::context_length(connection, model))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        if let Some(window) = found {
            remember(&connection.id, model, window);
        }
    }
    choose(connection.kind, found, cap)
}

/// 読めたモデルの大きさと設定の上限から、使う大きさを選びます。
pub(crate) fn choose(kind: ProviderKind, found: Option<usize>, cap: Option<usize>) -> usize {
    // Ollama は送った大きさで動くので、決めていなければ重くなりすぎない大きさにする。
    let cap = match kind {
        ProviderKind::Ollama => cap.or(Some(OLLAMA_DEFAULT)),
        _ => cap,
    };
    match (found, cap) {
        (Some(found), Some(cap)) => found.min(cap),
        (Some(found), None) => found,
        (None, Some(cap)) => cap,
        (None, None) => crate::compact::default_window(kind),
    }
}

/// 上限を超えたエラーの本文から、モデルのコンテキストの大きさを読みます。
/// 例: 「This model's maximum context length is 128000 tokens.」（OpenAI の Chat Completions・vLLM）。
pub(crate) fn from_error(text: &str) -> Option<usize> {
    const MARKERS: [&str; 3] = [
        "maximum context length is ",
        "maximum context length of ",
        "context window of ",
    ];
    let lower = text.to_ascii_lowercase();
    MARKERS.iter().find_map(|marker| {
        let start = lower.find(marker)? + marker.len();
        let digits: String = lower[start..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ',')
            .filter(char::is_ascii_digit)
            .collect();
        digits.parse().ok().filter(|window| *window >= 1_000)
    })
}

/// 上限を超えたことを知らせるエラーの本文か。型の印を付けない接続（ストリーミングの途中のエラー・`codex exec` など）の
/// ために、決まった言い回しで見分けます。
pub(crate) fn exceeded(text: &str) -> bool {
    const PHRASES: [&str; 5] = [
        "context_length_exceeded",
        "exceeds the context window",
        "exceed the context window",
        "ran out of room in the model's context window",
        "exceeds the available context size",
    ];
    let lower = text.to_ascii_lowercase();
    from_error(text).is_some() || PHRASES.iter().any(|phrase| lower.contains(phrase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 上限を超えたエラーだけを見分ける() {
        for full in [
            "This model's maximum context length is 128000 tokens. However, you requested 130512 tokens.",
            "Your input exceeds the context window of this model. Please adjust your input and try again.",
            "Codex ran out of room in the model's context window. Start a new thread.",
            "the request exceeds the available context size, try increasing it",
        ] {
            assert!(exceeded(full), "{full}");
        }
        for other in [
            "HTTP 503: overloaded, try again later",
            "You've hit your usage limit.",
            "connection closed before message completed",
        ] {
            assert!(!exceeded(other), "{other}");
        }
    }

    #[test]
    fn the_smaller_of_model_and_setting_wins() {
        assert_eq!(
            choose(ProviderKind::Gemini, Some(1_048_576), Some(200_000)),
            200_000
        );
        assert_eq!(
            choose(ProviderKind::Gemini, Some(131_072), Some(200_000)),
            131_072
        );
        assert_eq!(
            choose(ProviderKind::Claude, Some(1_000_000), None),
            1_000_000
        );
        assert_eq!(choose(ProviderKind::Claude, None, None), 400_000);
        assert_eq!(choose(ProviderKind::OpenAI, None, Some(300_000)), 300_000);
    }

    #[test]
    fn ollama_stays_small_unless_asked() {
        assert_eq!(choose(ProviderKind::Ollama, Some(131_072), None), 32_000);
        assert_eq!(choose(ProviderKind::Ollama, Some(8_192), None), 8_192);
        assert_eq!(
            choose(ProviderKind::Ollama, Some(131_072), Some(100_000)),
            100_000
        );
        assert_eq!(choose(ProviderKind::Ollama, None, None), 32_000);
    }

    #[test]
    fn reads_the_window_from_an_error() {
        let openai = "This model's maximum context length is 128000 tokens. However, your messages resulted in 130512 tokens.";
        assert_eq!(from_error(openai), Some(128_000));
        let vllm = "This model's maximum context length is 32,768 tokens. However, you requested 40000 tokens";
        assert_eq!(from_error(vllm), Some(32_768));
        let responses = "Your input exceeds the context window of this model. Please adjust your input and try again.";
        assert_eq!(from_error(responses), None);
    }

    #[test]
    fn remembers_per_connection_and_model() {
        remember("test-conn", "model-a", 400_000);
        assert_eq!(remembered("test-conn", "model-a"), Some(400_000));
        assert_eq!(remembered("test-conn", "model-b"), None);
        assert_eq!(remembered("other", "model-a"), None);
    }
}
