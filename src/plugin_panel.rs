//! アプリの設定の「プラグイン」の欄と、入力欄の上のカード（言語サーバーのおすすめ、コマンドの確認）を描きます。
//! 状態と処理は `core/plugins.rs` にあります。

use super::*;
use crate::core::{
    CliError, PendingCommand, ProblemLevel, SectionPlace, failure_text, short_folder_name,
};

impl TanacodeApp {
    /// 入力欄の上の、コマンドの確認のカード（今のエージェントに付いた物）。
    pub(super) fn plugin_command_cards(&mut self, ui: &mut Ui) {
        let public = self.snapshot();
        let Some(agent) = self.current_agent().and_then(|key| public.agent(key)) else {
            return;
        };
        let stale = |pending: &PendingCommand| {
            agent.archived
                || agent.workspace.as_ref() != Some(&pending.target.workspace)
                || agent.added_folders != pending.target.added
        };
        let commands = &agent.dialogs.plugin_commands;
        if commands.iter().any(stale) {
            self.request(Command::Settings(
                SettingsCommand::DropStalePluginCommands {
                    agent: agent.key.clone(),
                },
            ));
        }
        let busy = public.dialogs.plugins.installing.contains(&agent.key);
        for pending in commands.iter().filter(|pending| !stale(pending)) {
            let answer =
                conversation::plugin_command_card(ui, &public.l, &agent.name, pending, !busy);
            if let Some(run) = answer {
                self.request(Command::Settings(SettingsCommand::AnswerPluginCommand {
                    agent: agent.key.clone(),
                    pending: Box::new(pending.clone()),
                    run,
                }));
            }
        }
    }

    /// 入力欄の上の、言語サーバーのおすすめのカード。
    pub(super) fn lsp_recommendation_card(&mut self, ui: &mut Ui) {
        let public = self.snapshot();
        let Some(agent) = self.current_agent().and_then(|key| public.agent(key)) else {
            return;
        };
        let Some((offer, path)) = &agent.dialogs.lsp_offer else {
            return;
        };
        // 入れている途中と、このエージェントでほかの仕事が動いている間は、操作を出さない（2 回動かさない）。
        let installing =
            agent.dialogs.lsp_installing || public.dialogs.plugins.installing.contains(&agent.key);
        let action = conversation::lsp_recommendation_card(ui, &public.l, offer, path, installing);
        if let Some(action) = action {
            self.request(Command::Settings(SettingsCommand::AnswerLspOffer {
                agent: agent.key.clone(),
                offer: Box::new(offer.clone()),
                action,
            }));
        }
    }

    /// アプリの設定の「プラグイン」の欄（読むだけ。入れる・外す・切り替えるのはターミナルの
    /// Claude Code の `/plugin`）。読めなかった言語サーバーの設定と、CLI が読めなかったと言う
    /// プラグインだけを出し、何も無ければそう書く。
    pub(super) fn plugins_section(&mut self, ui: &mut Ui) {
        let public = self.snapshot();
        let l = self.public.l.clone();
        let busy = public.dialogs.plugins.busy;
        let mut reload = false;
        ui.add_enabled_ui(!busy, |ui| {
            let label = l.t("plugins_reload");
            let actions = [(Icon::Reload, label.as_str())];
            reload =
                list::section_header(ui, None, &l.t("plugins_title"), None, &actions).is_some();
        });
        widgets::form_help(ui, &l.t("plugins_in_terminal"));
        if reload {
            self.request(Command::Settings(SettingsCommand::CheckPlugins));
        }
        if public.dialogs.plugins.folders.is_empty() {
            widgets::form_help(ui, &l.t("mcp_no_workspace"));
            return;
        }
        if public.dialogs.plugins.busy {
            ui.prose(
                RichText::new(l.t("plugin_working"))
                    .small()
                    .color(theme::TEXT_TERTIARY),
            );
        }
        let sections = public.dialogs.plugins.sections(&l);
        let all_read = public.dialogs.plugins.all_read();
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
