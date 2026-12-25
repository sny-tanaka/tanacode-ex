//! 閉じたときに見ていた場所（チャンネル・スレッド・エージェントの会話）。次に起動したときに同じ場所を開きます。
//! 無くなっても困らない物なので、データベースには入れず、データ領域の小さなファイルに置きます。

use serde_json::{Value, json};
use std::path::Path;

const FILE: &str = "last_place.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LastPlace {
    Channel {
        channel: String,
        thread: Option<String>,
    },
    Agent(String),
    Inbox,
    Threads,
    Drafts,
}

impl LastPlace {
    fn to_value(&self) -> Value {
        match self {
            Self::Channel { channel, thread } => json!({ "channel": channel, "thread": thread }),
            Self::Agent(key) => json!({ "agent": key }),
            Self::Inbox => json!({ "list": "inbox" }),
            Self::Threads => json!({ "list": "threads" }),
            Self::Drafts => json!({ "list": "drafts" }),
        }
    }

    fn from_value(value: &Value) -> Option<Self> {
        if let Some(channel) = value["channel"].as_str() {
            return Some(Self::Channel {
                channel: channel.to_owned(),
                thread: value["thread"].as_str().map(str::to_owned),
            });
        }
        if let Some(key) = value["agent"].as_str() {
            return Some(Self::Agent(key.to_owned()));
        }
        match value["list"].as_str()? {
            "inbox" => Some(Self::Inbox),
            "threads" => Some(Self::Threads),
            "drafts" => Some(Self::Drafts),
            _ => None,
        }
    }

    pub(crate) fn save(&self, data_dir: &Path) {
        if let Err(error) = std::fs::write(data_dir.join(FILE), self.to_value().to_string()) {
            eprintln!("見ていた場所を保存できませんでした: {error}");
        }
    }

    /// 前に見ていた場所。記録が無い・読めないなら `None`。
    pub(crate) fn load(data_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(data_dir.join(FILE)).ok()?;
        Self::from_value(&serde_json::from_str(&text).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書いた場所を読み戻し_壊れた記録は使わない() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(LastPlace::load(dir.path()), None);
        for place in [
            LastPlace::Channel {
                channel: "c1".to_owned(),
                thread: Some("p1".to_owned()),
            },
            LastPlace::Channel {
                channel: "c1".to_owned(),
                thread: None,
            },
            LastPlace::Agent("a1".to_owned()),
            LastPlace::Inbox,
            LastPlace::Threads,
            LastPlace::Drafts,
        ] {
            place.save(dir.path());
            assert_eq!(LastPlace::load(dir.path()), Some(place));
        }
        std::fs::write(dir.path().join(FILE), "{").unwrap();
        assert_eq!(LastPlace::load(dir.path()), None);
    }
}
