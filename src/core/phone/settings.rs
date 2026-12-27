//! スマホの「設定」の画面: 一般・権限・既定の接続とモデル・プラグインのお知らせ。
//!
//! - 返事を待つ依頼（`remote_app::SettingsRequest`）です。スマホには、出す行（スイッチ・選択・数・一覧・文）の並びを作って送り、
//!   変えた行の ID と値だけを受け取ります。知らない ID と選べない値は断ります。
//! - キー・URL・設定フォルダ・CLI のエラー出力は送りません（接続は名前と ID だけ）。キーの入力とログイン・リモート操作・アプリの更新は、Mac の
//!   設定だけにあります。

use crate::{
    ProviderKind,
    archive_retention::Retention,
    compact, context_window,
    core::{
        CliError, Core, Effect, ProblemLevel, SectionPlace, SettingChange, SettingsEffect, Shown,
        plugin_sections, short_folder_name,
    },
    permission,
    plugin_cli::Failure,
    provider,
    remote_app::{SettingsDeed, SettingsRequest},
    settings,
    tool_groups::ToolGroup,
};
use serde_json::{Value, json};

fn refused(reason: String) -> Value {
    json!({ "state": "refused", "reason": reason })
}

/// スイッチの行。
fn switch(id: &str, label: String, note: String, on: bool, off_limits: bool) -> Value {
    json!({ "type": "switch", "id": id, "label": label, "note": note, "on": on, "disabled": off_limits })
}

/// 選択の行（`options` は ID と名前）。
fn choice(id: &str, label: String, value: &str, options: Vec<(String, String)>) -> Value {
    let options: Vec<Value> = options
        .into_iter()
        .map(|(id, label)| json!({ "id": id, "label": label }))
        .collect();
    json!({ "type": "choice", "id": id, "label": label, "value": value, "options": options })
}

fn note(text: String) -> Value {
    json!({ "type": "note", "text": text })
}

impl Core {
    pub(super) fn answer_settings_request(&mut self, request: &SettingsRequest, shown: &Shown) {
        let value = match &request.deed {
            SettingsDeed::Open => self.settings_for_phone(shown),
            SettingsDeed::Set { id, value } => self
                .set_from_phone(id, value, shown)
                .unwrap_or_else(|| json!({ "state": "gone" })),
            SettingsDeed::Host { host, on } => self.set_host_from_phone(host, *on),
            SettingsDeed::Model {
                judge,
                connection,
                model,
                effort,
            } => self.set_model_from_phone(
                *judge,
                connection.as_deref(),
                model.as_deref(),
                effort.as_deref(),
                shown,
            ),
            SettingsDeed::CheckPlugins => {
                self.recheck_all_plugin_folders();
                json!({ "state": "done" })
            }
        };
        request.answer.send(value);
    }

    fn settings_for_phone(&mut self, shown: &Shown) -> Value {
        let t = |key: &str| self.l.t(key);
        let blank = String::new;
        let mut sections = vec![
            json!({ "id": "model", "title": t("default_connection_model"), "rows": [
            self.model_row(false),
            note(t("default_model_help")),
        ] }),
        ];
        let languages = settings::LANGUAGES
            .iter()
            .map(|id| {
                let name = match *id {
                    "ja" => "日本語".to_owned(),
                    "en" => "English".to_owned(),
                    _ => t("language_system"),
                };
                ((*id).to_owned(), name)
            })
            .collect();
        let language = self.settings.language.clone();
        sections.push(json!({ "id": "language", "title": t("language"), "rows": [
            choice("language", t("language"), &language, languages),
        ] }));
        sections.push(json!({ "id": "notifications", "title": t("notifications"), "rows": [
            switch("notifications", t("notifications_on"), blank(), self.settings.notifications, false),
        ] }));
        sections.push(
            json!({ "id": "usage", "title": t("usage_resume_section"), "rows": [
            switch(
                "usage_resume",
                t("usage_resume_on"),
                t("usage_resume_detail"),
                self.settings.usage_resume,
                false,
            ),
        ] }),
        );
        let translates = self.translations.lock().available();
        sections.push(
            json!({ "id": "translate", "title": t("translate_section"), "rows": [
            switch(
                "auto_translate",
                t("auto_translate"),
                t(if translates { "auto_translate_detail" } else { "auto_translate_unavailable" }),
                self.settings.auto_translate,
                !translates,
            ),
        ] }),
        );
        let percents = compact::AUTO_PERCENTS
            .iter()
            .map(|percent| {
                let name = match percent {
                    0 => t("auto_compact_off"),
                    percent => format!("{percent}%"),
                };
                (percent.to_string(), name)
            })
            .collect();
        let idles = crate::provider::LIVE_IDLE_CHOICES
            .iter()
            .map(|minutes| {
                let name = match minutes {
                    0 => t("live_idle_off"),
                    minutes => t("live_idle_minutes").replace("{minutes}", &minutes.to_string()),
                };
                (minutes.to_string(), name)
            })
            .collect();
        let auto = self.settings.auto_compact.to_string();
        let idle = self.settings.live_idle_minutes.to_string();
        sections.push(
            json!({ "id": "compact", "title": t("auto_compact"), "rows": [
            choice("auto_compact", t("auto_compact"), &auto, percents),
            {
                "type": "number",
                "id": "context_window",
                "label": t("context_window"),
                "value": self.settings.context_window,
                "hint": context_window::choose(self.selected_kind(shown), None, None).to_string(),
            },
            note(t("auto_compact_help")),
            choice("live_idle", t("live_idle"), &idle, idles),
            note(t("live_idle_help")),
        ] }),
        );
        sections.push(json!({ "id": "judge", "title": t("judge_model"), "rows": [
            self.model_row(true),
            note(t("judge_model_help")),
        ] }));
        let groups = &self.settings.tool_groups_off;
        let mut rows: Vec<Value> = ToolGroup::ALL
            .iter()
            .map(|group| {
                switch(
                    &format!("tool_group:{}", group.id()),
                    t(group.label_key()),
                    t(group.detail_key()),
                    group.is_on(groups),
                    false,
                )
            })
            .collect();
        rows.push(note(t("tool_groups_help")));
        sections.push(json!({ "id": "tool_groups", "title": t("tool_groups"), "rows": rows }));
        let mut rows: Vec<Value> = permission::BUILTIN_TOOLS
            .iter()
            .map(|(tool, key, group)| {
                switch(
                    &format!("always_allow:{tool}"),
                    t(key),
                    blank(),
                    self.settings.always_allow.contains(*tool),
                    !group.is_on(groups),
                )
            })
            .collect();
        rows.push(note(t("always_allow_help")));
        sections.push(json!({ "id": "always_allow", "title": t("always_allow"), "rows": rows }));
        sections.push(
            json!({ "id": "browser_hosts", "title": t("browser_hosts"), "rows": [
            note(t("browser_hosts_help")),
            {
                "type": "hosts",
                "fixed": crate::browser_hosts::defaults().collect::<Vec<_>>(),
                "hosts": self.settings.browser_hosts,
            },
        ] }),
        );
        let plugins = self.plugins_for_phone();
        let retention = self.retention_for_phone(shown.now);
        sections.insert(6, retention);
        sections.push(plugins);
        json!({ "state": "ready", "sections": sections })
    }

    /// Mac で選んでいるエージェントの接続の種類（コンテキストの大きさの既定を決めるのに使う）。
    fn selected_kind(&self, shown: &Shown) -> ProviderKind {
        let selected = shown.selected.as_deref();
        selected
            .and_then(|key| self.agent_index(key))
            .and_then(|index| self.agent_connection(index))
            .map_or(ProviderKind::Ollama, |(profile, _)| profile.kind)
    }

    /// 古いアーカイブの削除の区切り。
    fn retention_for_phone(&mut self, now: f64) -> Value {
        let preview = self.archive_preview(now);
        let options = Retention::ALL
            .iter()
            .map(|&retention| {
                let id = retention.id().to_owned();
                (id, self.retention_label(retention, &preview))
            })
            .collect();
        let chosen = self
            .settings
            .archive_retention
            .unwrap_or(Retention::Never)
            .id();
        let title = self.l.t("archive_retention");
        let mut rows = vec![choice("archive_retention", title.clone(), chosen, options)];
        rows.extend(self.retention_lines(&preview).into_iter().map(note));
        json!({ "id": "archive", "title": title, "rows": rows })
    }

    /// 接続とモデルの行（`judge` なら判定に使うモデル、そうでなければ既定）。
    fn model_row(&self, judge: bool) -> Value {
        // 判定はエフォートを選ばず、「エージェントと同じ」も選べる。
        let same = judge.then(|| json!({ "id": null, "label": self.l.t("judge_model_same") }));
        let connections: Vec<Value> = same
            .into_iter()
            .chain(self.settings.connections.iter().map(|profile| {
                if judge {
                    return json!({ "id": profile.id, "label": profile.name });
                }
                let follow = json!({ "id": null, "label": self.l.t("effort_default") });
                let efforts: Vec<Value> = std::iter::once(follow)
                    .chain(
                        provider::efforts(profile.kind)
                            .iter()
                            .map(|id| json!({ "id": id, "label": self.effort_label(id) })),
                    )
                    .collect();
                json!({ "id": profile.id, "label": profile.name, "efforts": efforts })
            }))
            .collect();
        let (connection, model, effort) = if judge {
            let chosen = self
                .settings
                .judge_model
                .as_ref()
                .filter(|chosen| self.connection_profile(&chosen.connection).is_some());
            (
                chosen.map(|chosen| chosen.connection.clone()),
                chosen.map(|chosen| chosen.model.clone()),
                None,
            )
        } else {
            let profile = self.default_connection();
            (
                profile.map(|profile| profile.id.clone()),
                Some(self.model.clone()).filter(|model| !model.is_empty()),
                profile.and_then(|profile| self.default_effort(profile.kind)),
            )
        };
        json!({
            "type": "model",
            "judge": judge,
            "connections": connections,
            "connection": connection,
            "model": model,
            "effort": effort,
        })
    }

    /// 読み込めなかったプラグインの区切り。
    fn plugins_for_phone(&self) -> Value {
        let l = &self.l;
        let mut rows = vec![note(l.t("plugins_in_terminal"))];
        if self.plugins.folders.is_empty() {
            rows.push(note(l.t("mcp_no_workspace")));
        } else {
            rows.push(json!({ "type": "check_plugins", "busy": self.plugins.busy() }));
            let shown = plugin_sections(l, &self.plugins);
            let all_read = self
                .plugins
                .folders
                .values()
                .all(|folder| matches!(folder.listing, Some(Ok(_))));
            if all_read && shown.iter().all(|section| section.problems.is_empty()) {
                rows.push(note(l.t("plugins_no_problems")));
            }
            for section in &shown {
                if section.problems.is_empty() && section.failure.is_none() {
                    continue;
                }
                let place = match &section.place {
                    SectionPlace::User => l.t("plugins_user_place"),
                    SectionPlace::Folder { workspace, .. } => short_folder_name(workspace),
                };
                rows.push(json!({ "type": "place", "text": place }));
                match &section.failure {
                    Some(CliError::Missing) => rows.push(note(l.t("plugin_cli_missing"))),
                    Some(CliError::Failed(failure)) => rows.push(json!({
                        "type": "problem",
                        "text": self.plugin_failure_for_phone(failure),
                        "lines": [],
                    })),
                    None => {}
                }
                // 行の文は CLI と読み手の言う理由（パスが入りうる）なので、重さだけを伝える。
                rows.extend(section.problems.iter().map(|problem| {
                    let error = problem
                        .lines
                        .iter()
                        .any(|line| line.level == ProblemLevel::Error);
                    let line =
                        json!({ "text": l.t("remote_app_plugin_details_on_mac"), "error": error });
                    json!({ "type": "problem", "text": problem.subject, "lines": [line] })
                }));
            }
        }
        json!({ "id": "plugins", "title": l.t("plugins_title"), "rows": rows })
    }

    /// 一覧を読めなかった理由の、スマホ向けの文。CLI と OS の出力は入れない。
    fn plugin_failure_for_phone(&self, failure: &Failure) -> String {
        let reason = match failure {
            Failure::UnreadableList(_) => self.l.t("remote_app_plugin_unreadable"),
            Failure::TimedOut(seconds) => self
                .l
                .t("plugin_failure_timeout")
                .replace("{seconds}", &seconds.to_string()),
            Failure::NotStarted(_) => self.l.t("remote_app_plugin_not_started"),
            Failure::NoResult(_) => self.l.t("remote_app_plugin_no_result"),
        };
        let more = self.l.t("remote_app_plugin_details_on_mac");
        format!("{reason}\n{more}")
    }

    /// 1 つの行を変えます（知らない ID か、選べない値なら `None`）。
    fn set_from_phone(&mut self, id: &str, value: &Value, shown: &Shown) -> Option<Value> {
        let on = value.as_bool();
        match id {
            "language" => {
                let language = value
                    .as_str()
                    .filter(|id| settings::LANGUAGES.contains(id))?;
                let _ = self.change_setting(SettingChange::Language(language.to_owned()), shown);
            }
            "notifications" => {
                let _ = self.change_setting(SettingChange::Notifications(on?), shown);
            }
            "usage_resume" => {
                let _ = self.change_setting(SettingChange::UsageResume(on?), shown);
            }
            "auto_translate" => {
                let on = on.filter(|_| self.translations.lock().available())?;
                let _ = self.change_setting(SettingChange::AutoTranslate(on), shown);
            }
            "auto_compact" => {
                let percent = value.as_str()?.parse().ok()?;
                compact::AUTO_PERCENTS.contains(&percent).then_some(())?;
                let _ = self.change_setting(SettingChange::AutoCompact(percent), shown);
            }
            "live_idle" => {
                let minutes = value.as_str()?.parse().ok()?;
                let known = &crate::provider::LIVE_IDLE_CHOICES;
                known.contains(&minutes).then_some(())?;
                let _ = self.change_setting(SettingChange::LiveIdleMinutes(minutes), shown);
            }
            "context_window" => {
                let window = match value {
                    Value::Null => None,
                    value => Some(usize::try_from(value.as_u64()?).ok()?),
                };
                if window.is_some_and(|window| !(1_000..=1_000_000_000).contains(&window)) {
                    return Some(refused(self.l.t("phone_context_window_range")));
                }
                let _ = self.change_setting(SettingChange::ContextWindow(window), shown);
                self.effects
                    .push(Effect::Settings(SettingsEffect::ContextWindowChanged));
            }
            "archive_retention" => {
                let retention = Retention::from_id(value.as_str()?)?;
                let _ = self.change_setting(SettingChange::ArchiveRetention(retention), shown);
            }
            id => {
                let (kind, name) = id.split_once(':')?;
                match kind {
                    "tool_group" => {
                        let group = ToolGroup::ALL
                            .into_iter()
                            .find(|group| group.id() == name)?;
                        let change = SettingChange::ToolGroup { group, on: on? };
                        let _ = self.change_setting(change, shown);
                    }
                    "always_allow" => {
                        let (tool, _, _) = permission::BUILTIN_TOOLS
                            .iter()
                            .find(|(tool, _, _)| *tool == name)?;
                        let change = SettingChange::AlwaysAllow {
                            tool: (*tool).to_owned(),
                            on: on?,
                        };
                        let _ = self.change_setting(change, shown);
                    }
                    _ => return None,
                }
            }
        }
        Some(json!({ "state": "done" }))
    }

    /// 内蔵ブラウザで許可するサイトを足すか外します。
    fn set_host_from_phone(&mut self, host: &str, on: bool) -> Value {
        let mut hosts = self.settings.browser_hosts.clone();
        if on {
            if let Some(host) = crate::browser_hosts::normalize(host)
                .filter(|host| crate::browser_hosts::is_default(host))
            {
                let text = self.l.t("browser_hosts_already_default");
                return refused(text.replace("{host}", &host));
            }
            hosts.push(host.to_owned());
        } else {
            hosts.retain(|kept| kept != host);
        }
        match self.set_browser_hosts(&hosts) {
            Ok(()) => json!({ "state": "done" }),
            Err(bad) => refused(
                self.l
                    .t("browser_hosts_invalid")
                    .replace("{input}", &bad.join(", ")),
            ),
        }
    }

    /// 既定の接続・モデル・エフォートか、判定に使うモデルを変えます。
    fn set_model_from_phone(
        &mut self,
        judge: bool,
        connection: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        shown: &Shown,
    ) -> Value {
        let done = json!({ "state": "done" });
        let Some(id) = connection else {
            // 接続を選ばないのは、判定の「エージェントと同じ」だけ。
            if !judge {
                return json!({ "state": "gone" });
            }
            self.effects
                .push(Effect::Settings(SettingsEffect::JudgeModelChosen));
            let _ = self.change_setting(SettingChange::JudgeModel(None), shown);
            return done;
        };
        let Some(kind) = self.connection_profile(id).map(|profile| profile.kind) else {
            return json!({ "state": "gone" });
        };
        // 一覧を読めているなら、その中のモデルだけを受ける（今のモデルは、一覧に無くても選んだままにできる）。
        let current = if judge {
            let chosen = self.settings.judge_model.as_ref();
            chosen.is_some_and(|chosen| {
                chosen.connection == id && Some(chosen.model.as_str()) == model
            })
        } else {
            Some(self.model.as_str()) == model
        };
        let known = match (self.models_by_connection.get(id), model) {
            (Some(Ok(models)), Some(model)) => models.iter().any(|known| known == model),
            (_, model) => model.is_some(),
        };
        let Some(model) = model.filter(|_| known || current) else {
            return refused(self.l.t("template_pick_model"));
        };
        if judge {
            self.effects
                .push(Effect::Settings(SettingsEffect::JudgeModelChosen));
            let chosen = crate::settings::JudgeModel {
                connection: id.to_owned(),
                model: model.to_owned(),
            };
            let _ = self.change_setting(SettingChange::JudgeModel(Some(chosen)), shown);
            return done;
        }
        let changed = self.default_connection().map(|profile| profile.id.as_str()) != Some(id);
        self.settings.provider = Some(id.to_owned());
        self.settings.effort = effort.and_then(|effort| provider::clean_effort(kind, effort));
        model.clone_into(&mut self.model);
        let _ = self.persist(shown);
        if changed {
            self.refresh_models();
        }
        done
    }
}
