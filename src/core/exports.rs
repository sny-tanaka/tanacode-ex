//! 会話の書き出し。

use super::{Core, delivery::with_files_note, local_parts};
use crate::{
    l10n::L10n,
    store::{self, Entry},
};

/// 会話を書き出すダイアログの状態。
pub(crate) struct ExportDialog {
    /// 書き出すエージェント（`agents` の位置）。
    pub agent: usize,
    /// 範囲（人の発言の番号。0 から）。
    pub from: usize,
    pub to: usize,
    pub options: crate::export::Options,
}

/// 書き出しに渡す行（依頼の文に、すぐ後ろの行に記録した添付の名前の一言を足す）。
pub(crate) fn entries_with_notes(l: &L10n, mut entries: Vec<Entry>) -> Vec<Entry> {
    for at in 1..entries.len() {
        let (before, after) = entries.split_at_mut(at);
        if let (
            Some(Entry::User(text) | Entry::Mention { text, .. }),
            Some(Entry::AttachedFiles(names)),
        ) = (before.last_mut(), after.first())
        {
            *text = with_files_note(l, text, names);
        }
    }
    entries
}

impl Core {
    /// 書き出しに渡す行（`entries_with_notes`）。
    pub(crate) fn entries_with_notes(&self, entries: Vec<Entry>) -> Vec<Entry> {
        entries_with_notes(&self.l, entries)
    }

    /// 書き出す HTML と、そのファイルの名前。
    pub(crate) fn export_html(&self, dialog: &ExportDialog, entries: &[Entry]) -> (String, String) {
        let agent = &self.agents[dialog.agent];
        let l = &self.l;
        let range = crate::export::slice(entries, dialog.from, dialog.to);
        let total = crate::export::prompts(entries).len();
        let range_text = if dialog.from == 0 && dialog.to + 1 >= total {
            l.t("export_range_whole").replace("{n}", &total.to_string())
        } else {
            l.t("export_range_part")
                .replace("{from}", &(dialog.from + 1).to_string())
                .replace("{to}", &(dialog.to + 1).to_string())
                .replace("{n}", &total.to_string())
        };
        let counts = crate::export::counts(range);
        let mut omitted = Vec::new();
        if !dialog.options.tool_output && counts.outputs > 0 {
            omitted.push(l.t("export_omitted_output"));
        }
        if !dialog.options.diffs && counts.diffs > 0 {
            omitted.push(l.t("export_omitted_diffs"));
        }
        let mut title = format!("@{}", agent.name);
        if let Some(topic) = &agent.title {
            title.push_str(" · ");
            title.push_str(topic);
        }
        let workspace = agent
            .workspace
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let branch = agent.branch.clone().or_else(|| {
            let workspace = agent.workspace.as_ref()?;
            crate::git::read(workspace, &["rev-parse", "--abbrev-ref", "HEAD"])
                .ok()
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty() && text != "HEAD")
        });
        let home = std::env::var("HOME").ok();
        let now = store::now_secs();
        let (year, month, day, hour, minute) = local_parts(now);
        let exported_at = format!("{year}/{month}/{day} {hour}:{minute:02}");
        let texts = crate::export::Texts {
            workspace: l.t("export_meta_workspace"),
            branch: l.t("export_meta_branch"),
            range: l.t("export_meta_range"),
            omitted: l.t("export_meta_omitted"),
            files: l.t("export_meta_files"),
            exported_at: l.t("export_meta_exported"),
            user: self.settings.user_name.clone(),
            tool_output: l.t("export_meta_output"),
            sent_files: l.t("sent_files_title").replace("{name}", &agent.name),
            sent_failed: l.t(crate::store::SendRefusal::Missing.label_key()),
            sent_failed_folder: l.t(crate::store::SendRefusal::Folder.label_key()),
        };
        let source = crate::export::Source {
            title: &title,
            workspace: workspace.as_deref(),
            branch: branch.as_deref(),
            entries: range,
            home: home.as_deref(),
            exported_at: &exported_at,
            range: &range_text,
            omitted: &omitted,
        };
        let html = crate::export::render(&source, dialog.options, &texts);
        let name = crate::export::file_name(
            agent.title.as_deref().unwrap_or(&agent.name),
            &l.t("export_default_name"),
        );
        (name, html)
    }
}
