use crate::runtime::Turn;
use anyhow::Result;
use futures_util::StreamExt;
use serde_json::Value;

pub(super) async fn parse<F>(response: reqwest::Response, mut map: F) -> Result<Turn>
where
    F: FnMut(Value) -> Result<Turn>,
{
    let mut stream = response.bytes_stream();
    let mut pending = Vec::<u8>::new();
    let mut turn = Turn {
        text: String::new(),
        calls: Vec::new(),
        images: Vec::new(),
    };
    while let Some(bytes) = stream.next().await {
        pending.extend_from_slice(&bytes.map_err(super::http::failed)?);
        while let Some((position, separator_length)) = find_separator(&pending) {
            let block = String::from_utf8(pending[..position].to_vec())?;
            pending.drain(..position + separator_length);
            consume_block(&block, &mut map, &mut turn)?;
        }
    }
    if !pending.is_empty() {
        let block = String::from_utf8(pending)?;
        consume_block(&block, &mut map, &mut turn)?;
    }
    Ok(turn)
}

fn find_separator(bytes: &[u8]) -> Option<(usize, usize)> {
    let lf = bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|position| (position, 2));
    let crlf = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| (position, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 < b.0 { a } else { b }),
        (Some(found), None) | (None, Some(found)) => Some(found),
        (None, None) => None,
    }
}

fn consume_block<F>(block: &str, map: &mut F, turn: &mut Turn) -> Result<()>
where
    F: FnMut(Value) -> Result<Turn>,
{
    if let Some(data) = block.lines().find_map(|line| line.strip_prefix("data:")) {
        if data.trim() == "[DONE]" {
            return Ok(());
        }
        let event: Value = serde_json::from_str(data.trim())?;
        let piece = map(event)?;
        turn.text.push_str(&piece.text);
        turn.calls.extend(piece.calls);
        turn.images.extend(piece.images);
    }
    Ok(())
}
