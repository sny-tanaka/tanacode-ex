//! スマホの画面でチャンネルの作業フォルダを選ぶための、Mac のフォルダの一覧。
//!
//! - 出すのはフォルダの名前だけです（ファイル・隠しフォルダは出しません）。
//! - 開けるのは、ホームと `/Volumes`（外付けディスクなど）の中だけです。`..` やシンボリックリンクで外へ出る道は、
//!   実際の場所に直してから確かめて拒否します。
//! - ディスクを読むので、画面のループではなく待ち受けの側で動かします（macOS の許可の確認が出ても Mac の画面が固まらない）。

use crate::remote_contents::Failure;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// フォルダの一覧の頼みの種類（`{type:call, kind, folder: 開くフォルダ（null ならホーム）}`）。
pub(crate) const LIST_CALL: &str = "folder_list";
/// 新しいフォルダを作る頼みの種類（`{type:call, kind, folder: 作る場所, name}`）。
pub(crate) const MAKE_CALL: &str = "folder_make";

/// 1 度に出すフォルダの数。
const MAX_FOLDERS: usize = 1000;

/// 開ける場所の根。
fn roots() -> Vec<PathBuf> {
    crate::delegation_facts::home_dir()
        .into_iter()
        .chain([PathBuf::from("/Volumes")])
        .filter_map(|root| root.canonicalize().ok())
        .collect()
}

/// スマホが指したフォルダの、実際の場所。フォルダでない物と、開ける場所の外なら拒否します。
pub(crate) fn resolve(path: &str) -> Result<PathBuf, Failure> {
    resolve_in(path, &roots())
}

fn resolve_in(path: &str, roots: &[PathBuf]) -> Result<PathBuf, Failure> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(Failure::BadRequest);
    }
    let real = path.canonicalize().map_err(|_| Failure::NotFound)?;
    if !roots.iter().any(|root| real.starts_with(root)) {
        return Err(Failure::Outside);
    }
    if !real.is_dir() {
        return Err(Failure::WrongKind);
    }
    Ok(real)
}

/// 頼みに応えます（ディスクを読むので、`spawn_blocking` の中で呼ぶ）。
pub(crate) fn run(message: &Value) -> Result<Value, Failure> {
    run_in(message, &roots())
}

fn run_in(message: &Value, roots: &[PathBuf]) -> Result<Value, Failure> {
    let folder = match &message["folder"] {
        Value::Null => roots.first().cloned().ok_or(Failure::NotFound)?,
        Value::String(path) => resolve_in(path, roots)?,
        _ => return Err(Failure::BadRequest),
    };
    if message["kind"] == MAKE_CALL {
        let name = message["name"].as_str().ok_or(Failure::BadRequest)?;
        let made = crate::explorer::create(&folder, name, true)
            .map_err(crate::remote_contents::of_entry)?;
        return list(&made, roots);
    }
    list(&folder, roots)
}

fn list(folder: &Path, roots: &[PathBuf]) -> Result<Value, Failure> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .map_err(|_| Failure::Failed)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_by_key(|name| (name.to_lowercase(), name.clone()));
    let more = names.len() > MAX_FOLDERS;
    names.truncate(MAX_FOLDERS);
    // 根より上には戻れない。
    let up = folder
        .parent()
        .filter(|parent| roots.iter().any(|root| parent.starts_with(root)));
    Ok(json!({
        "path": folder,
        "name": folder.file_name().map(|name| name.to_string_lossy()),
        "up": up,
        "folders": names,
        "more": more,
        // 外付けディスクなどへの入口（つながっている物が無くても、置き場はある）。
        "roots": roots,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn フォルダだけを並べ_開ける場所の外とリンクで外へ出る道は拒否する() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (home, outside) = (base.join("home"), base.join("outside"));
        for folder in ["app/src", "Docs", ".hidden"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(home.join("memo.txt"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, home.join("link")).unwrap();
        let roots = [home.clone()];
        let list = |folder: Value| run_in(&json!({ "kind": LIST_CALL, "folder": folder }), &roots);

        let top = list(Value::Null).unwrap();
        assert_eq!(top["folders"], json!(["app", "Docs", "link"]));
        assert_eq!((&top["path"], &top["up"]), (&json!(home), &Value::Null));
        let app = list(json!(home.join("app"))).unwrap();
        assert_eq!(
            (&app["folders"], &app["up"]),
            (&json!(["src"]), &json!(home))
        );

        assert_eq!(list(json!(outside)), Err(Failure::Outside));
        assert_eq!(list(json!(home.join("../outside"))), Err(Failure::Outside));
        #[cfg(unix)]
        assert_eq!(list(json!(home.join("link"))), Err(Failure::Outside));
        assert_eq!(list(json!(home.join("memo.txt"))), Err(Failure::WrongKind));
        assert_eq!(list(json!(home.join("gone"))), Err(Failure::NotFound));
        assert_eq!(list(json!("app")), Err(Failure::BadRequest));

        // 新しいフォルダは、開いている場所の中にだけ作れる
        let make = |name: &str| {
            let message = json!({ "kind": MAKE_CALL, "folder": home, "name": name });
            run_in(&message, &roots)
        };
        assert_eq!(make("new").unwrap()["path"], json!(home.join("new")));
        assert_eq!(make("new"), Err(Failure::Exists));
        assert_eq!(make("../outside/x"), Err(Failure::BadName));
        assert!(!outside.join("x").exists());
    }
}
