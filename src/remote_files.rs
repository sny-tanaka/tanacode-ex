//! スマホの画面からのファイルの添付と、受け取ったファイルの保存。
//!
//! - 添付（`attach_file`。tanacode の AttachmentSave に当たる）: スマホが選んだファイルの中身（base64）を、Mac の入力欄で
//!   添えたときと同じ置き場に写し（`post_file`）、その名前を返します。依頼を送るとき、名前を `files` に付けます。種類では
//!   断りません。大きさは、伝文の上限に収まるよう tanacode と同じ 1 つ 10 MB までです。
//! - 外す（`attach_drop`）: 送る前の写しを消します。送らずに閉じた物は、Mac を起動したときに片付きます。
//! - 保存（`download_file`）: ファイルを [`CHUNK_BYTES`] ずつ返します。Mac の側に大きさの上限はありませんが、スマホは全部を
//!   メモリに集めてから書くので、保存できる大きさは端末のメモリで決まります。途中で元のファイルが変わったら（[`stamp`]）、
//!   新旧を混ぜずに断ります。どこを読めるかは、ファイルを読む頼みと同じ決め（`remote_contents::watch_target`。絶対パスは
//!   そのまま通す）です。

use crate::post_file;
use crate::remote_contents::{Failure, Workspace, watch_target};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// 1 つのファイルの大きさの上限（tanacode の `REMOTE_MAX_ATTACHMENT_BYTES` と同じ）。
pub(crate) const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
/// 保存で 1 回に返す量。
const CHUNK_BYTES: u64 = 3 * 1024 * 1024;
/// 頼みで受ける名前の長さの上限（バイト）。
const MAX_NAME: usize = 4_096;

/// 頼みの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileCall {
    Attach,
    Drop,
    Download,
}

impl FileCall {
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "attach_file" => Some(Self::Attach),
            "attach_drop" => Some(Self::Drop),
            "download_file" => Some(Self::Download),
            _ => None,
        }
    }
}

/// スマホが送る前のファイルの名前として受けてよいか（送った物・ほかの場所の物を指させない）。
pub(crate) fn is_draft(name: &str) -> bool {
    crate::post_image::valid_name(name)
        && post_file::is_file(name)
        && name
            .strip_prefix(post_file::DRAFT_HEAD)
            .is_some_and(|rest| rest.starts_with('-'))
}

/// 頼みに応えます（ファイルを読み書きするので、待ち受けの糸の外で呼ぶ）。`store` は添えたファイルの置き場。
pub(crate) fn run(
    kind: FileCall,
    store: Option<&Path>,
    workspace: Option<&Workspace>,
    message: &Value,
) -> Result<Value, Failure> {
    let text = |key: &str| message[key].as_str().ok_or(Failure::BadRequest);
    match kind {
        FileCall::Attach => {
            // 会話が無い（アーカイブした）なら受けない。
            workspace.ok_or(Failure::NoWorkspace)?;
            let name = text("name")?;
            if name.len() > MAX_NAME {
                return Err(Failure::BadRequest);
            }
            let encoded = text("data")?;
            if encoded.len() > MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 {
                return Err(Failure::TooLarge);
            }
            let data = STANDARD.decode(encoded).map_err(|_| Failure::BadRequest)?;
            if data.len() > MAX_ATTACHMENT_BYTES {
                return Err(Failure::TooLarge);
            }
            // 途中で切れた物・大きさの違う物を、そろった物として置かない。
            if message["size"].as_u64() != Some(data.len() as u64) {
                return Err(Failure::BadRequest);
            }
            let stored = post_file::store_bytes(store.ok_or(Failure::Failed)?, name, &data)
                .map_err(|_| Failure::Failed)?;
            Ok(json!({ "file": stored, "name": post_file::display_name(&stored) }))
        }
        FileCall::Drop => {
            let name = text("file")?;
            if !is_draft(name) {
                return Err(Failure::BadRequest);
            }
            let _ = std::fs::remove_file(store.ok_or(Failure::Failed)?.join(name));
            Ok(json!({}))
        }
        FileCall::Download => {
            let path = watch_target(workspace, text("path")?)?;
            let offset = message["offset"].as_u64().ok_or(Failure::BadRequest)?;
            let known = message["stamp"].as_str();
            // 続きを頼むときは、始めの印が要る（途中で変わっていないかを確かめられない頼みは受けない）。
            if offset > 0 && known.is_none() {
                return Err(Failure::BadRequest);
            }
            chunk(&path, offset, known)
        }
    }
}

/// ファイルの中身が変わったかを見分ける印（実体・大きさ・更新時刻。入れ替えられた物も、書き足された物も変わる）。
pub(crate) fn stamp(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt as _;
    format!(
        "{}-{}-{}.{}",
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec()
    )
}

/// `offset` からの 1 回分。`done` なら終わりまで返した。`known` は、始めの 1 回で返した印（[`stamp`]）。
fn chunk(path: &Path, offset: u64, known: Option<&str>) -> Result<Value, Failure> {
    let failed = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => Failure::NotFound,
        _ => Failure::Failed,
    };
    // 名前付きパイプなどは、開くと待ち続けるので、開く前に確かめる。
    let meta = std::fs::metadata(path).map_err(failed)?;
    if !meta.is_file() {
        return Err(Failure::WrongKind);
    }
    let mut file = std::fs::File::open(path).map_err(failed)?;
    let meta = file.metadata().map_err(failed)?;
    let now = stamp(&meta);
    file.seek(SeekFrom::Start(offset)).map_err(failed)?;
    let mut data = Vec::new();
    (&file)
        .take(CHUNK_BYTES)
        .read_to_end(&mut data)
        .map_err(failed)?;
    // 前の回から変わっていた・読んでいる間に変わった。
    let after = stamp(&file.metadata().map_err(failed)?);
    if after != now || known.is_some_and(|known| known != now) {
        return Err(Failure::Conflict);
    }
    let next = offset + data.len() as u64;
    Ok(json!({
        "stamp": now,
        "data": STANDARD.encode(&data),
        "next": next,
        "size": meta.len(),
        "done": data.is_empty() || next >= meta.len(),
        "name": post_file::original_name(path).unwrap_or_else(|| post_file::file_name(path)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 添えると置き場に写し_送る前の物だけを消せる() {
        let store = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(store.path());
        let call = |kind, message: Value| run(kind, Some(store.path()), Some(&workspace), &message);
        let added = call(
            FileCall::Attach,
            json!({ "name": "../a/データ.bin", "size": 3, "data": STANDARD.encode([0u8, 1, 2]) }),
        )
        .unwrap();
        let stored = added["file"].as_str().unwrap();
        assert!(is_draft(stored));
        assert_eq!(added["name"], ".._a_データ.bin");
        assert_eq!(
            std::fs::read(store.path().join(stored)).unwrap(),
            [0u8, 1, 2]
        );
        // 送った物・前からの画像・外の物は消せない
        let sent = post_file::rename(store.path(), stored, post_file::CHAT_HEAD).unwrap();
        for name in [sent.as_str(), "draft-1.png", "../draft-1~a"] {
            assert_eq!(
                call(FileCall::Drop, json!({ "file": name })),
                Err(Failure::BadRequest)
            );
        }
        assert!(store.path().join(&sent).exists());
        assert_eq!(
            run(
                FileCall::Attach,
                Some(store.path()),
                None,
                &json!({ "name": "a", "size": 0, "data": "" })
            ),
            Err(Failure::NoWorkspace)
        );
    }

    #[test]
    fn 切れた物や大きさを偽った物は断り_おかしな名前は直して_同じ物は別々に置く() {
        let store = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(store.path());
        let attach = |name: &str, size: Value, data: &str| {
            let message = json!({ "name": name, "size": size, "data": data });
            run(
                FileCall::Attach,
                Some(store.path()),
                Some(&workspace),
                &message,
            )
        };
        let count = || std::fs::read_dir(store.path()).unwrap().count();
        let data = STANDARD.encode([7u8; 9]);
        // 途中で切れた（4 字の区切りで切れて base64 として読める物も）・大きさが違う・大きさが無い
        for (size, data) in [
            (json!(9), &data[..data.len() - 1]),
            (json!(9), &data[..data.len() - 4]),
            (json!(8), &data[..]),
            (json!(-9), &data[..]),
            (Value::Null, &data[..]),
            (json!(1), "?"),
        ] {
            assert_eq!(attach("a", size, data), Err(Failure::BadRequest));
        }
        // 上限を超えた中身は、小さい大きさを名乗っても断る（base64 の長さは上限どおりで、1 バイトだけ多い物も）
        let over = "A".repeat((MAX_ATTACHMENT_BYTES.div_ceil(3) + 1) * 4);
        assert_eq!(attach("a", json!(1), &over), Err(Failure::TooLarge));
        let one_more = STANDARD.encode(vec![0u8; MAX_ATTACHMENT_BYTES + 1]);
        assert_eq!(attach("a", json!(1), &one_more), Err(Failure::TooLarge));
        assert_eq!(count(), 0, "断った物は、書きかけも残さない");
        // おかしな名前でも断らず、置き場の外に出ない名前にする
        for (name, shown) in [
            ("", "file"),
            ("..", "file"),
            ("/etc/passwd", "_etc_passwd"),
            ("a\u{0}\n\u{202e}b.txt", "a___b.txt"),
        ] {
            let added = attach(name, json!(9), &data).unwrap();
            assert_eq!(added["name"], shown, "{name:?}");
            assert!(store.path().join(added["file"].as_str().unwrap()).is_file());
        }
        let long = "あ".repeat(MAX_NAME);
        assert_eq!(attach(&long, json!(9), &data), Err(Failure::BadRequest));
        // 同じ物を 2 回送っても、前の物を上書きしない
        let before = count();
        let first = attach("same.txt", json!(9), &data).unwrap();
        let second = attach("same.txt", json!(9), &data).unwrap();
        assert_ne!(first["file"], second["file"]);
        assert_eq!(count(), before + 2);
    }

    #[test]
    fn 保存は分けて返し_つなぐと元の中身になる() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..CHUNK_BYTES * 2 + 5).map(|n| (n % 251) as u8).collect();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, &data).unwrap();
        let workspace = Workspace::at(dir.path());
        let (mut got, mut offset, mut calls) = (Vec::new(), 0, 0);
        let mut stamp = Value::Null;
        loop {
            let value = run(
                FileCall::Download,
                None,
                Some(&workspace),
                &json!({ "path": path.to_str().unwrap(), "offset": offset, "stamp": stamp }),
            )
            .unwrap();
            stamp = value["stamp"].clone();
            got.extend(STANDARD.decode(value["data"].as_str().unwrap()).unwrap());
            offset = value["next"].as_u64().unwrap();
            calls += 1;
            if value["done"] == true {
                break;
            }
        }
        assert_eq!(calls, 3);
        assert!(got == data);
        let ask = |path: &str| {
            run(
                FileCall::Download,
                None,
                Some(&workspace),
                &json!({ "path": path, "offset": 0 }),
            )
        };
        // 途中で元のファイルが変わったら、新旧を混ぜずに断る（書き足し・同じ大きさの別のファイルへの入れ替え）
        let more = |stamp: Value| {
            run(
                FileCall::Download,
                None,
                Some(&workspace),
                &json!({ "path": "a.bin", "offset": CHUNK_BYTES, "stamp": stamp }),
            )
        };
        let first = ask("a.bin").unwrap()["stamp"].clone();
        assert!(more(first.clone()).is_ok());
        assert_eq!(more(Value::Null), Err(Failure::BadRequest));
        let other = dir.path().join("b.bin");
        std::fs::write(&other, vec![1u8; data.len()]).unwrap();
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(more(first), Err(Failure::Conflict));
        let first = ask("a.bin").unwrap()["stamp"].clone();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, b"more").unwrap();
        assert_eq!(more(first), Err(Failure::Conflict));
        assert_eq!(ask("none"), Err(Failure::NotFound));
        assert_eq!(ask("../x"), Err(Failure::Outside));
        assert_eq!(ask(""), Err(Failure::WrongKind));
    }
}
