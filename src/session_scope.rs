//! 「このセッションで許可」の範囲を画面の言葉にします（Mac とスマホの確認のカード・エージェントの設定の一覧）。

use crate::l10n::L10n;
use crate::permission::{PermissionDetail, Remembered};

/// 何を確認しなくなるか（ボタンのツールチップ）。選べない確認は `None`。
pub(crate) fn label(detail: &PermissionDetail, l: &L10n) -> Option<String> {
    let items = Remembered::of(detail);
    let first = items.first()?;
    let key = match first {
        Remembered::Command(_) => "allow_session_command",
        Remembered::CommandKind(_) => "allow_session_command_kind",
        Remembered::McpTool(_) => "allow_session_mcp_tool",
        Remembered::McpResources(_) => "allow_session_mcp_resource",
        Remembered::WebHost(_) => "allow_session_web_fetch",
        Remembered::Skill(_) => "allow_session_skill",
        Remembered::File(_) => "allow_session_file",
        Remembered::Delegate(_) => "allow_session_delegate",
        Remembered::Workflow(_) => "allow_session_workflow",
        Remembered::Terminal => "allow_session_terminal",
        Remembered::PostComment => "allow_session_post_comment",
        Remembered::Site(_) => "allow_session_site",
        Remembered::Setting(_) => "allow_session_setting",
    };
    Some(l.t(key).replace("{kinds}", &kinds(&items)))
}

/// カードに書く範囲の説明。カードに出している物だけに効くコマンドとスキルには書かない。
pub(crate) fn note(detail: &PermissionDetail, l: &L10n) -> Option<String> {
    let items = Remembered::of(detail);
    let key = match items.first()? {
        Remembered::Command(_) | Remembered::Skill(_) => return None,
        Remembered::CommandKind(_) => "permission_command_kind_scope",
        Remembered::McpTool(_) => "permission_mcp_tool_scope",
        Remembered::McpResources(_) => "permission_mcp_resource_scope",
        Remembered::WebHost(_) => "permission_web_fetch_scope",
        Remembered::File(_) => "permission_file_scope",
        Remembered::Delegate(_) => "permission_delegate_scope",
        Remembered::Workflow(_) => "permission_workflow_scope",
        Remembered::Terminal => "permission_terminal_scope",
        Remembered::PostComment => "permission_post_comment_scope",
        Remembered::Site(_) => "permission_site_scope",
        Remembered::Setting(_) => "permission_setting_scope",
    };
    Some(l.t(key).replace("{kinds}", &kinds(&items)))
}

fn kinds(items: &[Remembered]) -> String {
    let names: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            Remembered::CommandKind(kind) => Some(kind.as_str()),
            _ => None,
        })
        .collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn 範囲の文は種類ごとに日英にある() {
        let ja: serde_json::Value =
            serde_json::from_str(include_str!("../assets/locales/ja.json")).unwrap();
        let en: serde_json::Value =
            serde_json::from_str(include_str!("../assets/locales/en.json")).unwrap();
        let source = include_str!("session_scope.rs");
        let keys = source
            .split('"')
            .filter(|text| text.len() > 14 && !text.contains([' ', '\n']))
            .filter(|text| text.starts_with("allow_session_") || text.ends_with("_scope"));
        let mut count = 0;
        for key in keys {
            assert!(ja[key].is_string() && en[key].is_string(), "{key}");
            count += 1;
        }
        assert!(count >= 24);
    }
}
