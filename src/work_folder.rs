//! チャンネルの 2 つ目以降の作業フォルダ（`Channel::folders`）と、エージェントがそこで働く場所。
//!
//! 1 つ目の作業フォルダは `Channel::workspace` とエージェントの `workspace` が持ち、相対パスとコマンドの起点になります。
//! 2 つ目以降は、エージェントごとに働く場所を [`WorkFolder`] で持ちます。チャンネルマスターはフォルダそのもの、ほかの
//! エージェントは、フォルダが git のリポジトリなら専用の worktree です（1 つ目と同じ扱い）。
//!
//! エージェントに渡すときは追加フォルダ（`AgentEnv::added_folders`）に合流するので、中か外かの判定（`place`）、スキル、
//! MCP の roots は追加フォルダと同じに動きます。

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// チャンネルの作業フォルダ 1 つと、エージェントがそこで働く場所。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkFolder {
    /// チャンネルに設定したフォルダ。
    pub source: PathBuf,
    /// 働く場所（専用の worktree か、その中の同じ場所か、`source` そのもの）。
    pub path: PathBuf,
    /// このフォルダのために作った worktree のブランチ。作っていなければ `None`。
    pub branch: Option<String>,
    /// 今もチャンネルに設定されているか。外したフォルダの worktree は、作業が失われないようアーカイブまで残し、偽にして
    /// エージェントには渡しません。設定し直すと同じ worktree を続けて使います。
    pub active: bool,
}

impl WorkFolder {
    /// `source` をそのまま使う形。
    pub(crate) fn in_place(source: &Path) -> Self {
        Self {
            source: source.to_path_buf(),
            path: source.to_path_buf(),
            branch: None,
            active: true,
        }
    }

    /// このフォルダのために作った worktree の最上位。作っていなければ `None`。
    pub(crate) fn worktree(&self) -> Option<PathBuf> {
        self.branch.as_ref()?;
        crate::worktree::containing(&self.path)
    }

    fn to_value(&self) -> Value {
        json!({
            "source": self.source.to_string_lossy(),
            "path": self.path.to_string_lossy(),
            "branch": self.branch,
            "active": self.active,
        })
    }

    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            source: PathBuf::from(value["source"].as_str()?),
            path: PathBuf::from(value["path"].as_str()?),
            branch: value["branch"].as_str().map(str::to_owned),
            active: value["active"].as_bool()?,
        })
    }
}

/// 保存する形（JSON の配列）。
pub(crate) fn encode(folders: &[WorkFolder]) -> String {
    Value::from(folders.iter().map(WorkFolder::to_value).collect::<Vec<_>>()).to_string()
}

/// 保存した形から戻します。読めない物は飛ばします。
pub(crate) fn decode(text: &str) -> Vec<WorkFolder> {
    let value: Value = serde_json::from_str(text).unwrap_or_default();
    let list = value.as_array().into_iter().flatten();
    list.filter_map(WorkFolder::from_value).collect()
}

/// 1 つ目の作業フォルダのほかに、エージェントが使えるフォルダ。チャンネルの 2 つ目以降の作業フォルダ、そのエージェントの
/// 追加フォルダの順で、重なりは除きます。
pub(crate) fn reachable(work: &[WorkFolder], added: &[PathBuf]) -> Vec<PathBuf> {
    let work = work.iter().filter(|folder| folder.active);
    let mut folders: Vec<PathBuf> = Vec::new();
    for folder in work.map(|folder| &folder.path).chain(added) {
        if !folders.contains(folder) {
            folders.push(folder.clone());
        }
    }
    folders
}

/// 1 つ目の作業フォルダが `main` のチャンネルに、2 つ目以降として `folders` を設定できるか確かめます。設定できなければ、
/// 理由の文言のキーを返します。
pub(crate) fn check(main: Option<&Path>, folders: &[PathBuf]) -> Result<(), &'static str> {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let main = main.map(real);
    let mut seen: Vec<PathBuf> = main.iter().cloned().collect();
    for folder in folders {
        if !folder.is_dir() {
            return Err("channel_folder_gone");
        }
        let folder = real(folder);
        if seen.contains(&folder) {
            return Err("channel_folder_duplicate");
        }
        if let Some(main) = &main {
            if main.starts_with(&folder) {
                return Err("channel_folder_contains");
            }
            // 中にあっても、別のリポジトリなら 1 つ目の worktree には入らないので設定できる。
            let nested = || {
                let between = folder.ancestors().take_while(|path| *path != main);
                between.into_iter().any(|path| path.join(".git").exists())
            };
            if folder.starts_with(main) && !nested() {
                return Err("channel_folder_inside");
            }
        }
        seen.push(folder);
    }
    Ok(())
}

/// 画面に出すフォルダの名前。同じ名前のフォルダが `all` にほかにもあれば、上のフォルダの名前を添えます。
pub(crate) fn label(folder: &Path, all: &[&Path]) -> String {
    let name = |path: &Path| {
        let name = path.file_name().unwrap_or(path.as_os_str());
        name.to_string_lossy().into_owned()
    };
    let own = name(folder);
    let same = all
        .iter()
        .any(|other| *other != folder && name(other) == own);
    match folder.parent().filter(|_| same) {
        Some(parent) => format!("{}/{own}", name(parent)),
        None => own,
    }
}

/// システムプロンプトに足す、チャンネルの 2 つ目以降の作業フォルダの説明と、そのフォルダの AGENTS.md。無ければ空です。
pub(crate) fn prompt(folders: &[WorkFolder], max_instructions: usize) -> String {
    if folders.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "\nMore working folders: this channel works in several folders at once, for example a backend and a frontend repository. Besides the workspace root you work in these. The file tools accept absolute paths inside them (relative paths still start at the workspace root), and run_command starts in the workspace root, so use `cd <folder> && ...` for commands in them.\n",
    );
    for folder in folders {
        let path = folder.path.display();
        match &folder.branch {
            Some(branch) => text.push_str(&format!(
                "- {path} (your own git worktree of {}, on branch {branch}; change files here, not in the original folder)\n",
                folder.source.display()
            )),
            None => text.push_str(&format!("- {path}\n")),
        }
        if folder.path.join("CLAUDE.md").is_file() {
            text.push_str("  Read its CLAUDE.md before you work there.\n");
        }
    }
    text.push_str(
        "Folders in different git repositories have separate histories: commit, push and open pull requests in each repository you changed.\n",
    );
    for folder in folders {
        let Ok(instructions) = std::fs::read_to_string(folder.path.join("AGENTS.md")) else {
            continue;
        };
        let instructions = instructions.trim();
        if !instructions.is_empty() {
            text.push_str(&format!(
                "\nProject instructions from AGENTS.md in {} (for work in that folder):\n\n",
                folder.path.display()
            ));
            text.extend(instructions.chars().take(max_instructions));
            text.push('\n');
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(source: &str, path: &str, branch: Option<&str>, active: bool) -> WorkFolder {
        WorkFolder {
            source: PathBuf::from(source),
            path: PathBuf::from(path),
            branch: branch.map(str::to_owned),
            active,
        }
    }

    #[test]
    fn 保存した形から元に戻り_読めない物は飛ばす() {
        let folders = vec![
            folder(
                "/front",
                "/front/.tanacode/worktrees/a",
                Some("tanacode/a"),
                true,
            ),
            folder("/docs", "/docs", None, false),
        ];
        assert_eq!(decode(&encode(&folders)), folders);
        assert_eq!(decode("[{\"source\": \"/x\"}, 3]"), []);
        assert_eq!(decode("こわれた"), []);
    }

    #[test]
    fn 外したフォルダは渡さず_重なりは_1_つにする() {
        let work = [
            folder("/front", "/w/front", Some("b"), true),
            folder("/old", "/w/old", Some("b"), false),
        ];
        let added = [PathBuf::from("/shared"), PathBuf::from("/w/front")];
        assert_eq!(
            reachable(&work, &added),
            [PathBuf::from("/w/front"), PathBuf::from("/shared")]
        );
    }

    #[test]
    fn 重なるフォルダと中のフォルダは設定できず_中の別のリポジトリは設定できる() {
        let temp = tempfile::tempdir().unwrap();
        let at = |name: &str| temp.path().join(name);
        for name in ["main/src", "main/vendor/lib/.git", "other"] {
            std::fs::create_dir_all(at(name)).unwrap();
        }
        std::os::unix::fs::symlink(at("other"), at("link")).unwrap();
        let check = |folders: &[&str]| {
            let folders: Vec<PathBuf> = folders.iter().map(|name| at(name)).collect();
            super::check(Some(&at("main")), &folders)
        };
        assert_eq!(check(&["other"]), Ok(()));
        assert_eq!(check(&["main/vendor/lib"]), Ok(()));
        assert_eq!(check(&["main"]), Err("channel_folder_duplicate"));
        assert_eq!(check(&["other", "link"]), Err("channel_folder_duplicate"));
        assert_eq!(check(&["main/src"]), Err("channel_folder_inside"));
        assert_eq!(check(&["missing"]), Err("channel_folder_gone"));
        assert_eq!(
            super::check(Some(&at("main")), &[temp.path().to_path_buf()]),
            Err("channel_folder_contains")
        );
    }

    #[test]
    fn 同じ名前のフォルダには上のフォルダの名前を添える() {
        let (one, two, three) = (
            Path::new("/a/web/app"),
            Path::new("/a/api/app"),
            Path::new("/a/docs"),
        );
        let all = [one, two, three];
        assert_eq!(label(one, &all), "web/app");
        assert_eq!(label(two, &all), "api/app");
        assert_eq!(label(three, &all), "docs");
    }

    #[test]
    fn 説明には働く場所とブランチと_agents_md_が入る() {
        assert_eq!(prompt(&[], 100), "");
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("AGENTS.md"), "画面は React で書く。\n").unwrap();
        std::fs::write(temp.path().join("CLAUDE.md"), "x").unwrap();
        let path = temp.path().to_string_lossy().into_owned();
        let text = prompt(&[folder("/front", &path, Some("tanacode/a"), true)], 5);
        assert!(text.contains(&format!("- {path} (your own git worktree of /front")));
        assert!(text.contains("on branch tanacode/a"));
        assert!(text.contains("Read its CLAUDE.md"));
        assert!(text.contains("画面は R\n"));
        assert!(!text.contains("React"));
    }
}
