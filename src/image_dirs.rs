//! データ領域の中の、取り込んだ画像の保存先。画面（egui）とコアの両方から使うので、どちらにも依存しません。
//! 投稿の画像の保存先は `post_image::dir_in` です。

use std::path::{Path, PathBuf};

/// 取り込んだアイコンの画像の保存先。
pub(crate) fn avatars(data_dir: &Path) -> PathBuf {
    data_dir.join("avatars")
}

/// 自作のスタンプの画像の保存先。
pub(crate) fn stamps(data_dir: &Path) -> PathBuf {
    data_dir.join("stamps")
}
