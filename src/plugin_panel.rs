//! アプリの設定の「プラグイン」の欄と、入力欄の上のカード（言語サーバーのおすすめ、コマンドの確認）を描きます。
//! 状態と処理は `core/plugins.rs` にあります。

use super::*;
use crate::core::{
    CliError, ProblemLevel, SectionPlace, failure_text, plugin_sections, short_folder_name,
};

impl TanacodeApp {
    /// 入力欄の上の、コマンドの確認のカード（今のエージェントに付いた物）。
    pub(super) fn plugin_command_cards(&mut self, ui: &mut Ui) {
        let index = self.current();
        self.on_core(|core| core.prune_plugin_commands(index));
        if self.core.agents[index].plugin_commands.is_empty() {
            return;
        }
        let l = self.public.l.clone();
        let name = self.core.agents[index].name.clone();
        let busy = self.core.plugin_busy_for(&self.core.agents[index].key);
        let mut answer = None;
        for (position, pending) in self.core.agents[index].plugin_commands.iter().enumerate() {
            if let Some(run) = conversation::plugin_command_card(ui, &l, &name, pending, !busy) {
                answer = Some((position, run));
            }
        }
        if let Some((position, run)) = answer {
            self.on_core(|core| core.answer_plugin_command(index, position, run));
        }
    }

    /// 入力欄の上の、言語サーバーのおすすめのカード。
    pub(super) fn lsp_recommendation_card(&mut self, ui: &mut Ui) {
        let index = self.current();
        let Some((offer, path)) = self.core.agents[index].lsp_recommendation.offer.clone() else {
            return;
        };
        // 入れている途中と、このエージェントでほかの仕事が動いている間は、操作を出さない（2 回動かさない）。
        let installing = self.core.agents[index].lsp_recommendation.installing
            || self.core.plugin_busy_for(&self.core.agents[index].key);
        let l = self.public.l.clone();
        if let Some(action) =
            conversation::lsp_recommendation_card(ui, &l, &offer, &path, installing)
        {
            self.on_core(|core| core.answer_lsp_recommendation(index, offer, action));
        }
    }

    /// アプリの設定の「プラグイン」の欄（読むだけ。入れる・外す・切り替えるのはターミナルの
    /// Claude Code の `/plugin`）。読めなかった言語サーバーの設定と、CLI が読めなかったと言う
    /// プラグインだけを出し、何も無ければそう書く。
    pub(super) fn plugins_section(&mut self, ui: &mut Ui) {
        let l = self.public.l.clone();
        let busy = self.core.plugins.busy();
        let mut reload = false;
        ui.add_enabled_ui(!busy, |ui| {
            let label = l.t("plugins_reload");
            let actions = [(Icon::Reload, label.as_str())];
            reload =
                list::section_header(ui, None, &l.t("plugins_title"), None, &actions).is_some();
        });
        widgets::form_help(ui, &l.t("plugins_in_terminal"));
        if reload {
            self.on_core(Core::recheck_all_plugin_folders);
        }
        if self.core.plugins.folders.is_empty() {
            widgets::form_help(ui, &l.t("mcp_no_workspace"));
            return;
        }
        if self.core.plugins.busy() {
            ui.prose(
                RichText::new(l.t("plugin_working"))
                    .small()
                    .color(theme::TEXT_TERTIARY),
            );
        }
        let sections = plugin_sections(&l, &self.core.plugins);
        let all_read = self
            .core
            .plugins
            .folders
            .values()
            .all(|folder| matches!(folder.listing, Some(Ok(_))));
        if all_read && sections.iter().all(|section| section.problems.is_empty()) {
            widgets::form_help(ui, &l.t("plugins_no_problems"));
        }
        for section in &sections {
            if section.problems.is_empty() && section.failure.is_none() {
                continue;
            }
            ui.add_space(tokens::SP_8);
            ui.horizontal(|ui| match &section.place {
                SectionPlace::User => {
                    Icon::User.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                    ui.label(
                        RichText::new(l.t("plugins_user_place"))
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    );
                }
                SectionPlace::Folder { workspace, agents } => {
                    Icon::Folder.show(ui, IconSize::Small, theme::TEXT_SECONDARY);
                    let short = short_folder_name(workspace);
                    let names = agents
                        .iter()
                        .map(|name| format!("@{name}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{short} · {names}"))
                                .small()
                                .color(theme::TEXT_SECONDARY),
                        )
                        .truncate(),
                    )
                    .on_hover_text(workspace.display().to_string());
                }
            });
            match &section.failure {
                Some(CliError::Missing) => widgets::form_help(ui, &l.t("plugin_cli_missing")),
                Some(CliError::Failed(failure)) => {
                    ui.add(Prose::new(
                        RichText::new(failure_text(&l, failure))
                            .small()
                            .color(theme::DANGER),
                    ));
                }
                None => {}
            }
            for problem in &section.problems {
                ui.horizontal(|ui| {
                    Icon::AlertCircle.show(ui, IconSize::Small, theme::DANGER);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&problem.subject).small().color(theme::DANGER),
                        )
                        .truncate(),
                    );
                });
                for line in &problem.lines {
                    let color = match line.level {
                        ProblemLevel::Error => theme::DANGER,
                        ProblemLevel::Note => theme::WARN,
                    };
                    ui.add(Prose::new(RichText::new(&line.text).small().color(color)));
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "plugin_panel_tests.rs"]
mod tests;
