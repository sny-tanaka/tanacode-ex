//! 投稿と会話に付いたファイルの、画面に出す中身。描くのは `attach.rs` です。

use super::Core;
use crate::{
    channel::Attached,
    l10n::L10n,
    post_file::{self, Shown},
    store::Delivery,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// 種類と大きさの 1 行（「PDF · 1.2 MB」）。
pub(crate) fn info_line(l: &L10n, info: &post_file::Info) -> String {
    format!(
        "{} · {}",
        l.t(info.kind.label_key()),
        post_file::file_size_text(info.size)
    )
}

/// カードの名前の下の 1 行。まだ確かめていなければ空です。
pub(crate) fn card_line(l: &L10n, shown: &Shown) -> String {
    match shown.info {
        Some(info) => info_line(l, &info),
        None if shown.checking => String::new(),
        None => l.t("attached_missing"),
    }
}

/// 置き場 `dir` のファイルの、画面に出す中身（1 度読んだら `seen` に覚える。置き場の物は書き換わらない）。
pub(crate) fn shown_in(
    dir: Option<&Path>,
    seen: &crate::shared::Shared<HashMap<String, Shown>>,
    stored: &str,
) -> Shown {
    if let Some(shown) = seen.lock().get(stored) {
        return *shown;
    }
    let shown = match dir {
        Some(dir) if crate::post_image::valid_name(stored) => {
            let path = dir.join(stored);
            // 以前からの画像（内容を添付できる大きさの物）は、読めなくても画像の場所に「読み込めません」と出す。
            if post_file::is_file(stored) {
                Shown::look(&path, post_file::display_name(stored))
            } else {
                Shown::PICTURE
            }
        }
        _ if post_file::is_file(stored) => Shown::MISSING,
        _ => Shown::PICTURE,
    };
    seen.lock().insert(stored.to_owned(), shown);
    shown
}

impl Core {
    /// 順番待ちの依頼の、一覧に出す文（添えた画像とファイルの名前の一言つき。取り消すと一緒に戻る物が分かるように）。
    pub(crate) fn queued_text(&self, delivery: &Delivery) -> String {
        let images: Vec<&str> = delivery.typed().map_or_else(Vec::new, |typed| {
            typed.image_names.iter().map(String::as_str).collect()
        });
        let files: Vec<String> = delivery
            .images
            .iter()
            .filter(|name| post_file::is_file(name))
            .cloned()
            .collect();
        let text = crate::attachment::with_note(&delivery.text, &images);
        self.with_files_note(&text, &files)
    }

    /// スマホの会話に出す、添えたファイルのカードの中身。
    pub(crate) fn files_for_phone(&self, names: &[String]) -> Vec<crate::remote_app::FileShown> {
        let shown = |name: &String| self.file_for_phone(&Attached::Stored(name.clone()));
        names.iter().map(shown).collect()
    }

    /// スマホに出す、付いた物 1 つのカードの中身。
    pub(crate) fn file_for_phone(&self, item: &Attached) -> crate::remote_app::FileShown {
        let shown = self.shown(item);
        let mut note = card_line(&self.l, &shown);
        if let Some(seconds) = shown.video.and_then(|video| video.seconds) {
            note = format!("{note} · {}", crate::remote_media::length_text(seconds));
        }
        let path = match item {
            Attached::Stored(name) => self.post_images_dir.clone().unwrap_or_default().join(name),
            Attached::Linked(path) => path.clone(),
        };
        crate::remote_app::FileShown {
            path: path.display().to_string(),
            name: item.name(),
            note,
            video: shown.video.is_some(),
        }
    }

    /// 置き場のファイルの、画面に出す中身。
    pub(crate) fn attached(&self, stored: &str) -> Shown {
        shown_in(
            self.post_images_dir.as_deref(),
            &self.attached_shown,
            stored,
        )
    }

    /// 投稿に付いた物の、画面に出す中身。元の場所にあるファイルは、描く間はディスクを見ません（`post_files`）。
    pub(crate) fn shown(&self, item: &Attached) -> Shown {
        match item {
            Attached::Stored(name) => self.attached(name),
            Attached::Linked(path) => self.post_files.lock().linked(path),
        }
    }

    /// 投稿に付いた物の場所。
    pub(crate) fn attached_path(&self, item: &Attached) -> Option<PathBuf> {
        path_in(self.post_images_dir.as_deref(), item)
    }
}

/// 投稿に付いた物の場所（`dir` は保存先）。
pub(crate) fn path_in(dir: Option<&Path>, item: &Attached) -> Option<PathBuf> {
    match item {
        Attached::Stored(name) => dir
            .filter(|_| crate::post_image::valid_name(name))
            .map(|dir| dir.join(name)),
        Attached::Linked(path) => Some(path.clone()),
    }
}
