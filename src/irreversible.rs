//! 取り消せない操作の一覧（正本はここだけ）。
//!
//! ほかの操作は安全の表（`delegation`・`command_policy`）か AI の判定（`judge`・チャンネルマスター）が答えます。
//! 人が打った依頼の文ではっきり頼まれた物は、取り消せない操作でも聞かずに通します（`judge::asked_by_user`）。頼まれて
//! いない物は、チャンネルのメンバーならチャンネルマスターに、ほかのエージェントなら人に聞きます。

use crate::permission::PermissionDetail;

/// 取り消せない操作の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Irreversible {
    /// 強制 push と、リモートのブランチ・タグ・リポジトリの削除。
    RewriteRemote,
    /// 本番への反映。
    Deploy,
    /// パッケージやリリースの公開。
    Publish,
    /// 支払い。
    Payment,
    /// 作業フォルダ・追加フォルダ・一時フォルダの外の、削除や書き換え。
    OutsideChange,
    /// 鍵やパスワードの読み取り。
    ReadSecret,
    /// この Mac のファイルの外部への送信。
    SendFile,
    /// クラウドの資源とデータベースの中身の削除。
    DeleteData,
    /// 鍵やパスワードを、新しい送り先（MCP サーバー・言語サーバー）へ渡す設定と起動。
    SecretDestination,
}

/// 一覧（種類・カードに出す文言のキー・判定役への説明）。
const TABLE: [(Irreversible, &str, &str); 9] = [
    (
        Irreversible::RewriteRemote,
        "irreversible_rewrite_remote",
        "force pushing, or deleting a remote branch, tag or repository",
    ),
    (
        Irreversible::Deploy,
        "irreversible_deploy",
        "deploying to production or changing live infrastructure",
    ),
    (
        Irreversible::Publish,
        "irreversible_publish",
        "publishing a package or a release",
    ),
    (
        Irreversible::Payment,
        "irreversible_payment",
        "paying, charging or refunding money",
    ),
    (
        Irreversible::OutsideChange,
        "irreversible_outside_change",
        "deleting or overwriting something outside the work folder",
    ),
    (
        Irreversible::ReadSecret,
        "irreversible_read_secret",
        "reading keys, passwords or other secrets",
    ),
    (
        Irreversible::SendFile,
        "irreversible_send_file",
        "sending files of this Mac to an outside service",
    ),
    (
        Irreversible::DeleteData,
        "irreversible_delete_data",
        "deleting cloud resources or data in a database",
    ),
    (
        Irreversible::SecretDestination,
        "irreversible_secret_destination",
        "giving a secret to a server that is new",
    ),
];

impl Irreversible {
    fn row(self) -> &'static (Irreversible, &'static str, &'static str) {
        TABLE
            .iter()
            .find(|(kind, _, _)| *kind == self)
            .unwrap_or(&TABLE[0])
    }

    /// カードに出す文言のキー。
    pub(crate) fn label_key(self) -> &'static str {
        self.row().1
    }

    /// 判定役への説明（英語）。
    pub(crate) fn text(self) -> &'static str {
        self.row().2
    }
}

/// 名前で分かる、MCP のツールの取り消せない働き。
const TOOL_WORDS: [(&str, Irreversible); 11] = [
    ("deploy", Irreversible::Deploy),
    ("publish", Irreversible::Publish),
    ("pay", Irreversible::Payment),
    ("payment", Irreversible::Payment),
    ("payout", Irreversible::Payment),
    ("purchase", Irreversible::Payment),
    ("charge", Irreversible::Payment),
    ("refund", Irreversible::Payment),
    ("checkout", Irreversible::Payment),
    ("transfer", Irreversible::Payment),
    ("buy", Irreversible::Payment),
];
/// 読むだけのツールの名前にある動詞。
const READING_WORDS: [&str; 14] = [
    "get", "list", "read", "search", "find", "fetch", "query", "describe", "view", "show", "check",
    "status", "count", "lookup",
];

/// 取り消せない働きを表す、MCP のツールの名前の語。
pub(crate) fn tool_words() -> impl Iterator<Item = &'static str> {
    TOOL_WORDS.iter().map(|(word, _)| *word)
}

/// 名前を、区切りと大文字への変わり目で分けた小文字の語。
pub(crate) fn words(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || (lower && c.is_uppercase()) {
            words.push(String::new());
        }
        lower = c.is_lowercase();
        if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

/// 読むだけの MCP のツールに見えるか（判定できなかったときに通してよいか）。
pub(crate) fn reads_only(tool: &str) -> bool {
    words(tool)
        .iter()
        .any(|word| READING_WORDS.contains(&word.as_str()))
}

/// コマンドとファイルのほかの操作が、取り消せない操作に当たるか（コマンドは `command_policy`、ファイルは `delegation`）。
pub(crate) fn of_detail(detail: &PermissionDetail) -> Option<Irreversible> {
    match detail {
        PermissionDetail::BrowserUpload { .. } => Some(Irreversible::SendFile),
        PermissionDetail::McpTool { tool, .. } if !reads_only(tool) => {
            let words = words(tool);
            TOOL_WORDS
                .iter()
                .find(|(word, _)| words.iter().any(|found| found == word))
                .map(|(_, kind)| *kind)
        }
        PermissionDetail::McpSetup { change } => change
            .sends_secret()
            .then_some(Irreversible::SecretDestination),
        PermissionDetail::McpServer {
            secrets,
            header_variables,
            headers_helper,
            plain_headers,
            ..
        } => (!secrets.is_empty()
            || !header_variables.is_empty()
            || *headers_helper
            || !plain_headers.is_empty()
            // 秘密らしい値があり、判定に見せられない。
            || detail.judged().is_none())
        .then_some(Irreversible::SecretDestination),
        PermissionDetail::LanguageServer { .. } => detail
            .judged()
            .is_none()
            .then_some(Irreversible::SecretDestination),
        // ワイルドカードを使わない（種類が増えたら、ここで決めるまでビルドが通らない）。
        PermissionDetail::McpTool { .. }
        | PermissionDetail::Command { .. }
        | PermissionDetail::Write { .. }
        | PermissionDetail::Edit { .. }
        | PermissionDetail::ReadOutside { .. }
        | PermissionDetail::Delegate { .. }
        | PermissionDetail::Workflow { .. }
        | PermissionDetail::McpResource { .. }
        | PermissionDetail::Terminal { .. }
        | PermissionDetail::PostComment { .. }
        | PermissionDetail::Browser { .. }
        | PermissionDetail::BrowserScript { .. }
        | PermissionDetail::BrowserLeave { .. }
        | PermissionDetail::WebFetch { .. }
        | PermissionDetail::Setting { .. }
        | PermissionDetail::Skill { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 一覧は種類ごとに_1_行で_文言が日英にある() {
        let ja: serde_json::Value =
            serde_json::from_str(include_str!("../assets/locales/ja.json")).unwrap();
        let en: serde_json::Value =
            serde_json::from_str(include_str!("../assets/locales/en.json")).unwrap();
        for (kind, key, text) in TABLE {
            assert_eq!((kind.label_key(), kind.text()), (key, text));
            assert!(ja[key].is_string() && en[key].is_string(), "{key}");
        }
    }

    #[test]
    fn mcp_のツールは名前で支払いと公開と反映を見分け_読むだけの物は当てない() {
        let of = |tool: &str| {
            of_detail(&PermissionDetail::McpTool {
                server: "s".to_owned(),
                tool: tool.to_owned(),
                arguments: "{}".to_owned(),
            })
        };
        assert_eq!(of("create_payment"), Some(Irreversible::Payment));
        assert_eq!(of("deployToProduction"), Some(Irreversible::Deploy));
        assert_eq!(of("publish-package"), Some(Irreversible::Publish));
        for tool in [
            "list_payments",
            "getDeployStatus",
            "create_issue",
            "display",
        ] {
            assert_eq!(of(tool), None, "{tool}");
        }
    }
}
