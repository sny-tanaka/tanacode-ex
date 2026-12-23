//! 投稿に添える画像。人が入力欄で添えた画像と、エージェントが `post_message` の `images` で添えた画像を、アプリのデータ領域の
//! `post_images/` に写して置き、投稿にはそのファイルの名前だけを持たせます（作業フォルダや worktree を
//! 消しても、投稿の画像は残ります）。メンションで届くエージェントには、その依頼の間だけ画像を見せます。

use std::path::{Path, PathBuf};

use crate::attachment::{self, Image};

/// エージェントが `post_message` で 1 つの投稿に添えられる画像の枚数。
pub(crate) const MAX_IMAGES: usize = 4;

/// 置き場のフォルダの名前（前の版の画像がそのまま見えるよう、ほかのファイルを置くようになっても変えない）。
pub(crate) const DIR: &str = "post_images";

/// データ領域の中の、投稿の画像と、添えたファイルの写し（`post_file`）の置き場。
pub(crate) fn dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

/// 置き場のファイルの名前として正しいか（区切りと制御文字を含まず、送れる画像の拡張子で終わるか、
/// どんなファイルも写す仕組み `post_file` の名前）。
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && (crate::post_file::is_file(name)
            || [".png", ".jpg", ".gif", ".webp"]
                .iter()
                .any(|extension| name.ends_with(extension)))
}

pub(crate) fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// エージェントが指した画像のファイルを読みます。相対パスは作業フォルダから数えます。
/// 枚数・形式・大きさのどれかが合わなければ、理由を返します。
pub(crate) fn load_all(workspace: &Path, paths: &[String]) -> Result<Vec<Image>, String> {
    if paths.len() > MAX_IMAGES {
        return Err(format!("画像は 1 つの投稿に {MAX_IMAGES} 枚までです。"));
    }
    paths
        .iter()
        .map(|path| {
            let path = Path::new(path.trim());
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                workspace.join(path)
            };
            attachment::load(&path).map_err(|error| error.to_string())
        })
        .collect()
}

/// 画像を置き場に書き、投稿に持たせる名前を返します。
pub(crate) fn save(dir: &Path, post: &str, images: &[Image]) -> std::io::Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let name = format!("{post}-{}.{}", index + 1, extension(image.media_type));
            std::fs::write(dir.join(&name), &image.data)?;
            Ok(name)
        })
        .collect()
}

/// 置き場の画像を消します（取り消した予約投稿の画像）。置き場の名前でないものは触りません。
pub(crate) fn remove(dir: &Path, names: &[String]) {
    for name in names.iter().filter(|name| valid_name(name)) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// 置き場の画像を、依頼に添える形で読み直します。読めないものは飛ばします。`post_file` で写したファイル（大きな画像も）は
/// 依頼に中身を添えず、場所を文で渡すので読みません（`post_file::lines_for_agent`）。
pub(crate) fn load_saved(dir: &Path, names: &[String]) -> Vec<Image> {
    load_named(dir, names)
        .into_iter()
        .map(|(_, image)| image)
        .collect()
}

/// `load_saved` と同じに読み、読めた画像の置き場の名前も返します。
pub(crate) fn load_named(dir: &Path, names: &[String]) -> Vec<(String, Image)> {
    names
        .iter()
        .filter(|name| valid_name(name) && !crate::post_file::is_file(name))
        .filter_map(|name| Some((name.clone(), attachment::load(&dir.join(name)).ok()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    #[test]
    fn 置き場の名前だけを受け付ける() {
        assert!(valid_name("abc-1.png"));
        assert!(valid_name("abc-2.webp"));
        assert!(!valid_name("../abc-1.png"));
        assert!(!valid_name("a/b.png"));
        assert!(!valid_name(".png"));
        assert!(!valid_name("abc.txt"));
    }

    #[test]
    fn 作業フォルダからの相対パスで読み_置き場に写して読み直せる() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("cat.png"), PNG).unwrap();
        let images = load_all(workspace.path(), &["cat.png".to_owned()]).unwrap();
        assert_eq!(images[0].media_type, "image/png");
        let store = tempfile::tempdir().unwrap();
        let names = save(store.path(), "post", &images).unwrap();
        assert_eq!(names, vec!["post-1.png".to_owned()]);
        assert_eq!(load_saved(store.path(), &names)[0].data, PNG);
        remove(store.path(), &names);
        assert!(load_saved(store.path(), &names).is_empty());
    }

    #[test]
    fn 多すぎる画像と画像でないファイルは断る() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("note.txt"), "x").unwrap();
        assert!(load_all(workspace.path(), &["note.txt".to_owned()]).is_err());
        let many = vec!["a.png".to_owned(); MAX_IMAGES + 1];
        assert!(load_all(workspace.path(), &many).is_err());
    }
}
