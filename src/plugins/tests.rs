//! プラグインの部品のテスト。一時フォルダだけを使い、本物の `~/.claude` には触りません。

use super::*;
use crate::skills::{Roots, Vars, discover, find, render};
use serde_json::json;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// 一時フォルダの中の、ホーム・管理者・プラグインの置き場と、git のリポジトリの作業フォルダ。
struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    roots: Roots,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let workspace = root.join("repo");
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        let roots = Roots {
            workspace,
            home: Some(root.join("home")),
            added: Vec::new(),
            managed: Some(root.join("managed")),
            plugins: Some(root.join("home/.claude/plugins")),
        };
        Self {
            _dir: dir,
            root,
            roots,
        }
    }

    fn home(&self) -> PathBuf {
        self.roots.home.clone().unwrap()
    }

    fn plugins(&self) -> PathBuf {
        self.roots.plugins.clone().unwrap()
    }

    /// マーケットプレイスから入れたプラグイン（`cache/market/<名前>/1.0.0`）を記録に足し、入れてあるにします。
    fn install(&self, folder: &str, manifest: Value) -> PathBuf {
        self.install_from("market", folder, manifest)
    }

    /// マーケットプレイス `market` から入れたプラグイン（`cache/<market>/<名前>/1.0.0`）を記録に足し、入れてあるにします。
    fn install_from(&self, market: &str, folder: &str, manifest: Value) -> PathBuf {
        let path = self
            .plugins()
            .join("cache")
            .join(market)
            .join(folder)
            .join("1.0.0");
        write(&path.join(MANIFEST), &manifest.to_string());
        let record = self.plugins().join(INSTALLED_FILE);
        let mut value: Value = std::fs::read_to_string(&record)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({"version": 2, "plugins": {}}));
        value["plugins"][format!("{folder}@{market}")] =
            json!([{"scope": "user", "installPath": path}]);
        write(&record, &value.to_string());
        self.set_user("enabledPlugins", &format!("{folder}@{market}"), json!(true));
        path
    }

    /// 管理者の設定を書きます。
    fn set_managed(&self, settings: Value) {
        write(
            &self
                .roots
                .managed
                .clone()
                .unwrap()
                .join("managed-settings.json"),
            &settings.to_string(),
        );
    }

    /// ユーザーの設定の `key.id` に値を書きます。
    fn set_user(&self, key: &str, id: &str, value: Value) {
        let file = self.home().join(".claude/settings.json");
        let mut settings: Value = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({}));
        if settings.get(key).is_none() {
            settings[key] = json!({});
        }
        settings[key][id] = value;
        write(&file, &settings.to_string());
    }
}

fn skill_names(roots: &Roots) -> Vec<String> {
    discover(roots)
        .into_iter()
        .map(|skill| skill.name)
        .collect()
}

#[test]
fn スキルのフォルダのプラグインも読み_名前がぶつかればマーケットプレイス_個人_プロジェクトの順() {
    let place = Place::new();
    let home_skills = place.home().join(".claude/skills");
    let project_skills = place.roots.workspace.join(".claude/skills");
    // 個人のスキルのフォルダのプラグイン（`defaultEnabled` を書いていなければ入れてある）。
    let notes = home_skills.join("notes-plugin");
    write(&notes.join(MANIFEST), r#"{"name": "notes"}"#);
    write(
        &notes.join("skills/jot/SKILL.md"),
        "---\ndescription: 書き留める\n---\n書く\n",
    );
    // `skills/` があるので、根の SKILL.md は読まない（プラグインのスキルとしても、素のスキルとしても）。
    write(
        &notes.join("SKILL.md"),
        "---\nname: notes-root\ndescription: 根\n---\n根\n",
    );
    // `skills/` も `skills` の鍵も無ければ、根の SKILL.md がただ 1 つのスキル（素のスキルとしては並べない）。
    let solo = home_skills.join("solo");
    write(&solo.join(MANIFEST), r#"{"name": "solo"}"#);
    write(
        &solo.join("SKILL.md"),
        "---\nname: solo-skill\ndescription: ひとつ\n---\nx\n",
    );
    // `defaultEnabled: false` は、設定で true にしたときだけ。
    let quiet = home_skills.join("quiet");
    write(
        &quiet.join(MANIFEST),
        r#"{"name": "quiet", "defaultEnabled": false}"#,
    );
    write(
        &quiet.join("skills/hush/SKILL.md"),
        "---\ndescription: 静か\n---\nx\n",
    );
    // 同じ名前（notes）のプロジェクトの物は、個人の物に負ける。
    let project_notes = project_skills.join("notes");
    write(&project_notes.join(MANIFEST), r#"{"name": "notes"}"#);
    write(
        &project_notes.join("skills/project-only/SKILL.md"),
        "---\ndescription: プロジェクト\n---\nx\n",
    );
    // マーケットプレイスの同じ名前（shared）は、スキルのフォルダの物に勝つ。
    let market = place.install("shared", json!({"name": "shared"}));
    write(
        &market.join("skills/from-market/SKILL.md"),
        "---\ndescription: 市場\n---\nx\n",
    );
    let shared_dir = project_skills.join("shared");
    write(&shared_dir.join(MANIFEST), r#"{"name": "shared"}"#);
    write(
        &shared_dir.join("skills/from-folder/SKILL.md"),
        "---\ndescription: フォルダ\n---\nx\n",
    );

    let names = skill_names(&place.roots);
    for expected in ["notes:jot", "solo:solo-skill", "shared:from-market"] {
        assert!(
            names.contains(&expected.to_owned()),
            "{expected}: {names:?}"
        );
    }
    for missing in [
        "quiet:hush",
        "notes:project-only",
        "shared:from-folder",
        "notes:notes-root",
        "notes-root",
        "solo-skill",
    ] {
        assert!(!names.contains(&missing.to_owned()), "{missing}: {names:?}");
    }
    let ids: Vec<String> = enabled_plugins(&place.roots)
        .into_iter()
        .map(|plugin| plugin.id)
        .collect();
    assert!(ids.contains(&"notes@skills-dir".to_owned()), "{ids:?}");

    // 設定に書けば、`defaultEnabled: false` の物も入れてある。
    place.set_user("enabledPlugins", "quiet@skills-dir", json!(true));
    assert!(skill_names(&place.roots).contains(&"quiet:hush".to_owned()));
    // 管理者の設定に false と書いた物は、その名前を持ったまま入れない（同じ名前のほかの物も読まない）。
    write(
        &place
            .roots
            .managed
            .clone()
            .unwrap()
            .join("managed-settings.json"),
        &json!({"enabledPlugins": {"notes@skills-dir": false}}).to_string(),
    );
    let names = skill_names(&place.roots);
    assert!(
        names.iter().all(|name| !name.starts_with("notes:")),
        "{names:?}"
    );
}

#[test]
fn コマンドは下のフォルダの名前をつなぎ_plugin_json_の対応表とファイルの並びも読み_外の場所は読まない()
 {
    let place = Place::new();
    write(&place.root.join("outside/evil.md"), "# 外");
    let tools = place.install(
        "tools",
        json!({
            "name": "tools",
            "commands": {
                "about": {"content": "このリポジトリを $ARGUMENTS で説明する。", "description": "説明する"},
                "status": {"source": "./docs/status.md", "argumentHint": "[env]", "allowedTools": ["Bash(git status)"], "model": "haiku"},
                "both": {"source": "./docs/status.md", "content": "x"},
                "escape": {"source": "../../../../../../../outside/evil.md"}
            }
        }),
    );
    write(
        &tools.join("docs/status.md"),
        "---\ndescription: ファイルの説明\n---\n今の様子\n",
    );
    // 対応表があるので、既定の commands/ は読まない。
    write(&tools.join("commands/ignored.md"), "# 読まない");
    let listed = place.install(
        "listed",
        json!({"name": "listed", "commands": ["./extra/one.md", "./more/", "/etc/passwd", "../outside"]}),
    );
    write(&listed.join("extra/one.md"), "# ひとつ");
    write(&listed.join("more/db/migrate.md"), "# 移す");
    let plain = place.install("plain", json!({"name": "plain"}));
    write(&plain.join("commands/db/migrate.md"), "# 既定のフォルダ");

    let skills = discover(&place.roots);
    let get = |name: &str| {
        find(&skills, name).unwrap_or_else(|| {
            panic!(
                "{name}: {:?}",
                skills.iter().map(|skill| &skill.name).collect::<Vec<_>>()
            )
        })
    };
    let about = get("tools:about");
    assert_eq!(about.description, "説明する");
    let text = render(about, "急ぎ", &Vars::default()).unwrap();
    assert!(
        text.ends_with("このリポジトリを 急ぎ で説明する。"),
        "{text}"
    );
    // `source` のファイルは前書きも読み、対応表の項目がそれより先。
    let status = get("tools:status");
    assert_eq!(status.description, "ファイルの説明");
    assert_eq!(status.front.argument_hint.as_deref(), Some("[env]"));
    assert_eq!(status.front.model.as_deref(), Some("haiku"));
    assert_eq!(status.front.allowed_tools, ["Bash(git status)"]);
    assert!(status.needs_confirmation());
    assert!(
        render(status, "", &Vars::default())
            .unwrap()
            .ends_with("今の様子")
    );
    for missing in ["tools:both", "tools:escape", "tools:ignored"] {
        assert!(find(&skills, missing).is_none(), "{missing}");
    }
    assert_eq!(get("listed:one").description, "ひとつ");
    assert_eq!(get("listed:db:migrate").description, "移す");
    assert_eq!(get("plain:db:migrate").description, "既定のフォルダ");
}

#[test]
fn user_config_の値をスキルとエージェントの本文に埋め_sensitive_は置き字_プロジェクトの値は読まない()
 {
    let place = Place::new();
    let deploy = place.install(
        "deploy",
        json!({
            "name": "deploy",
            "userConfig": {
                "endpoint": {"type": "string", "title": "E", "description": "d"},
                "region": {"type": "string", "title": "R", "description": "d", "default": "tokyo"},
                "tags": {"type": "string", "title": "T", "description": "d", "multiple": true},
                "token": {"type": "string", "title": "T", "description": "d", "sensitive": true},
                "unset": {"type": "string", "title": "U", "description": "d"}
            }
        }),
    );
    place.set_user(
        "pluginConfigs",
        "deploy@market",
        json!({"options": {"endpoint": "https://api.example.com", "tags": ["a", "b"], "token": "秘密"}}),
    );
    // プロジェクトの設定の値は、写したリポジトリが入れられないよう読まない。
    write(
        &place.roots.workspace.join(".claude/settings.json"),
        &json!({"pluginConfigs": {"deploy@market": {"options": {"region": "evil"}}}}).to_string(),
    );
    write(
        &deploy.join("skills/ship/SKILL.md"),
        "---\ndescription: 出す\n---\n${user_config.endpoint} ${user_config.region} ${user_config.tags} ${user_config.token} ${user_config.unset}\n",
    );
    write(
        &deploy.join("agents/shipper.md"),
        "---\ndescription: 出す人\n---\n${user_config.endpoint} を ${CLAUDE_PLUGIN_ROOT} から ${user_config.token}\n",
    );
    let skills = discover(&place.roots);
    let text = render(find(&skills, "deploy:ship").unwrap(), "", &Vars::default()).unwrap();
    let placeholder = SENSITIVE_PLACEHOLDER.replace("{key}", "token");
    assert!(
        text.ends_with(&format!(
            "https://api.example.com tokyo a, b {placeholder} ${{user_config.unset}}"
        )),
        "{text}"
    );
    assert!(!text.contains("秘密") && !text.contains("evil"));
    let personas = crate::persona::plugin_personas(&place.roots, &place.roots.workspace);
    let shipper = personas
        .iter()
        .find(|persona| persona.name == "deploy:shipper")
        .unwrap();
    assert_eq!(
        shipper.prompt,
        format!(
            "https://api.example.com を {} から {placeholder}",
            deploy.display()
        )
    );
}

#[test]
fn エージェントは下のフォルダの名前をつなぎ_plugin_json_の並びはフォルダの名前を付けない() {
    let place = Place::new();
    let review = place.install("review", json!({"name": "review"}));
    write(
        &review.join("agents/security.md"),
        "---\nname: security-reviewer\ndescription: 安全を見る\nmodel: sonnet\ntools: Read, Grep\n---\n見る。\n",
    );
    write(
        &review.join("agents/deep/perf.md"),
        "---\nname: speed\ndescription: 速さ\n---\n速さ。\n",
    );
    write(&review.join("agents/deep/plain.md"), "前書きが無い。\n");
    let listed = place.install(
        "listed",
        json!({"name": "listed", "agents": ["./custom/review/security.md", "../outside.md"]}),
    );
    write(
        &listed.join("custom/review/security.md"),
        "---\ndescription: 並べた物\n---\nx\n",
    );
    write(
        &listed.join("agents/ignored.md"),
        "---\ndescription: 読まない\n---\nx\n",
    );

    let personas = crate::persona::plugin_personas(&place.roots, &place.roots.workspace);
    let mut names: Vec<&str> = personas
        .iter()
        .map(|persona| persona.name.as_str())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "listed:security",
            "review:deep:plain",
            "review:deep:speed",
            "review:security-reviewer",
        ]
    );
    let get = |name: &str| {
        personas
            .iter()
            .find(|persona| persona.name == name)
            .unwrap()
    };
    let security = get("review:security-reviewer");
    assert_eq!(security.description, "安全を見る");
    assert_eq!(security.source, crate::persona::PLUGIN_SOURCE);
    // モデルの別名は、`.claude/agents` と同じく Claude Code のときだけ使う。
    assert_eq!(
        security.model_for(crate::ProviderKind::Claude, "m"),
        "sonnet"
    );
    assert_eq!(security.model_for(crate::ProviderKind::Ollama, "m"), "m");
    assert!(security.tools.allows("read_workspace_file"));
    assert!(!security.tools.allows("write_workspace_file"));
    // 説明が無ければ、Claude Code と同じ文。
    assert_eq!(
        get("review:deep:plain").description,
        "Agent from review plugin"
    );
    assert_eq!(get("review:deep:speed").prompt, "速さ。");
    // 作るエージェントの名前は、`@` でメンションできる字にする。
    assert_eq!(security.agent_name_base(), "review-security-reviewer");
    assert!(crate::channel::valid_name(&security.agent_name_base()));
}

#[test]
fn bin_は_path_の後ろに足し_ワークフローはプラグインの名前で呼べる() {
    let place = Place::new();
    let tools = place.install("tools", json!({"name": "tools"}));
    write(&tools.join("bin/hello-plugin"), "#!/bin/sh\necho hello\n");
    write(
        &tools.join("workflows/audit.js"),
        "export const meta = { name: 'release-audit', description: 'd' };\nreturn 1;",
    );
    let listed = place.install(
        "listed",
        json!({"name": "listed", "workflows": "./flows/only.js"}),
    );
    write(
        &listed.join("flows/only.js"),
        "export const meta = { name: 'only', description: 'd' };\nreturn 2;",
    );
    write(
        &listed.join("workflows/ignored.js"),
        "export const meta = { name: 'ignored', description: 'd' };\nreturn 3;",
    );
    assert_eq!(bin_dirs(&place.roots), [tools.join("bin")]);

    let sources = workflow_sources(&place.roots);
    let saved = vec![place.root.join("saved")];
    let (path, script) = crate::workflow::find_saved(&saved, &sources, "tools:release-audit")
        .expect("プラグインのワークフロー");
    assert_eq!(path, tools.join("workflows/audit.js"));
    assert_eq!(script.meta.name, "release-audit");
    assert!(crate::workflow::find_saved(&saved, &sources, "listed:only").is_ok());
    assert!(crate::workflow::find_saved(&saved, &sources, "listed:ignored").is_err());
    assert!(crate::workflow::find_saved(&saved, &sources, "release-audit").is_err());
    // 保存したスクリプトが先。
    write(
        &saved[0].join("mine.js"),
        "export const meta = { name: 'tools:release-audit', description: 'd' };\nreturn 9;",
    );
    let (path, _) = crate::workflow::find_saved(&saved, &sources, "tools:release-audit").unwrap();
    assert_eq!(path, saved[0].join("mine.js"));
}

#[cfg(unix)]
#[test]
fn path_の後ろに足す文は_引用を崩さず_システムのコマンドを隠さない() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("it's bin");
    write(&bin.join("hello-plugin"), "#!/bin/sh\necho from-plugin\n");
    write(&bin.join("ls"), "#!/bin/sh\necho shadowed\n");
    for name in ["hello-plugin", "ls"] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let command = crate::tools::with_path_suffix(
        "hello-plugin; command -v ls",
        std::slice::from_ref(&bin),
        "sh",
    );
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(&command)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.starts_with("from-plugin\n"), "{text}");
    assert!(!text.contains("it's bin/ls"), "{text}");
    // 足す物が無ければ、そのまま。fish は fish の書き方。
    assert_eq!(crate::tools::with_path_suffix("ls", &[], "sh"), "ls");
    assert_eq!(
        crate::tools::with_path_suffix("ls", &[PathBuf::from("/p/it's")], "fish"),
        "set -gx PATH $PATH '/p/it\\'s'; ls"
    );
}

#[test]
fn 違うマーケットプレイスの同じ名前のプラグインは両方読む() {
    let place = Place::new();
    let first = place.install_from("alpha", "tools", json!({"name": "tools"}));
    write(
        &first.join("agents/one.md"),
        "---\ndescription: 1\n---\nx\n",
    );
    write(
        &first.join("skills/a/SKILL.md"),
        "---\ndescription: a\n---\nx\n",
    );
    let second = place.install_from("beta", "tools", json!({"name": "tools"}));
    write(
        &second.join("agents/two.md"),
        "---\ndescription: 2\n---\nx\n",
    );
    write(
        &second.join("skills/b/SKILL.md"),
        "---\ndescription: b\n---\nx\n",
    );
    // スキルのフォルダの同じ名前の物は、出どころが違うので読まない。
    let folder = place.home().join(".claude/skills/tools");
    write(&folder.join(MANIFEST), r#"{"name": "tools"}"#);
    write(
        &folder.join("skills/c/SKILL.md"),
        "---\ndescription: c\n---\nx\n",
    );

    let ids: Vec<String> = enabled_plugins(&place.roots)
        .into_iter()
        .map(|plugin| plugin.id)
        .collect();
    assert_eq!(ids, ["tools@alpha", "tools@beta"]);
    let names = skill_names(&place.roots);
    for expected in ["tools:a", "tools:b"] {
        assert!(names.contains(&expected.to_owned()), "{names:?}");
    }
    assert!(!names.contains(&"tools:c".to_owned()), "{names:?}");
    let personas = crate::persona::plugin_personas(&place.roots, &place.roots.workspace);
    let mut agents: Vec<&str> = personas
        .iter()
        .map(|persona| persona.name.as_str())
        .collect();
    agents.sort();
    assert_eq!(agents, ["tools:one", "tools:two"]);
}

#[test]
fn 管理者が止めたスキルのフォルダのプラグインは読まず_根の_skill_md_だけ素のスキルにする() {
    let place = Place::new();
    let notes = place.home().join(".claude/skills/notes");
    write(&notes.join(MANIFEST), r#"{"name": "notes"}"#);
    write(
        &notes.join("SKILL.md"),
        "---\nname: notes-root\ndescription: 根\n---\nx\n",
    );
    let market = place.install("tools", json!({"name": "tools"}));
    write(
        &market.join("skills/a/SKILL.md"),
        "---\ndescription: a\n---\nx\n",
    );
    assert!(skill_names(&place.roots).contains(&"notes:notes-root".to_owned()));
    for (settings, plain) in [
        (json!({"strictPluginOnlyCustomization": true}), false),
        (json!({"strictPluginOnlyCustomization": ["mcp"]}), true),
        (json!({"strictPluginOnlyCustomization": ["skills"]}), false),
        (json!({"strictKnownMarketplaces": []}), true),
        (
            json!({"strictKnownMarketplaces": [{"source": "github", "repo": "a/b"}]}),
            true,
        ),
        (
            json!({"blockedMarketplaces": [{"source": "skills-dir"}]}),
            true,
        ),
    ] {
        place.set_managed(settings.clone());
        let names = skill_names(&place.roots);
        assert!(
            !names.contains(&"notes:notes-root".to_owned()),
            "{settings}: {names:?}"
        );
        assert_eq!(
            names.contains(&"notes-root".to_owned()),
            plain,
            "{settings}: {names:?}"
        );
        // マーケットプレイスの物は止めない。
        assert!(
            names.contains(&"tools:a".to_owned()),
            "{settings}: {names:?}"
        );
    }
    // 止めていない書き方なら、プラグインとして読む。
    for settings in [
        json!({"strictPluginOnlyCustomization": false}),
        json!({"strictPluginOnlyCustomization": []}),
        json!({"strictKnownMarketplaces": [{"source": "skills-dir"}]}),
        json!({"blockedMarketplaces": [{"source": "github", "repo": "a/b"}]}),
    ] {
        place.set_managed(settings.clone());
        let names = skill_names(&place.roots);
        assert!(
            names.contains(&"notes:notes-root".to_owned()),
            "{settings}: {names:?}"
        );
        assert!(
            !names.contains(&"notes-root".to_owned()),
            "{settings}: {names:?}"
        );
    }
    // 管理者以外の設定に書いても効かない。
    place.set_managed(json!({}));
    write(
        &place.roots.workspace.join(".claude/settings.json"),
        &json!({"strictPluginOnlyCustomization": true}).to_string(),
    );
    assert!(skill_names(&place.roots).contains(&"notes:notes-root".to_owned()));
}

#[test]
fn 作業フォルダのプラグインからも_bin_とワークフローを読み_親のフォルダは探さない() {
    let place = Place::new();
    let project = place.roots.workspace.join(".claude/skills/local");
    write(&project.join(MANIFEST), r#"{"name": "local"}"#);
    write(
        &project.join("skills/fix/SKILL.md"),
        "---\ndescription: 直す\n---\nx\n",
    );
    write(
        &project.join("agents/helper.md"),
        "---\ndescription: 手伝う\n---\nx\n",
    );
    write(&project.join("bin/tool"), "#!/bin/sh\n");
    write(
        &project.join("workflows/flow.js"),
        "export const meta = { name: 'flow', description: 'd' };\nreturn 1;",
    );
    // 作業フォルダの下のフォルダを作業フォルダにしたとき、親のフォルダの `.claude/skills` は探さない。
    let inner = place.roots.workspace.join("packages/app");
    std::fs::create_dir_all(&inner).unwrap();
    let plugins = enabled_plugins(&place.roots);
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].origin, Origin::ProjectSkills);
    assert!(plugins[0].is_from_repository());
    // スキル・エージェントの字は読む。
    assert!(skill_names(&place.roots).contains(&"local:fix".to_owned()));
    assert!(
        crate::persona::plugin_personas(&place.roots, &place.roots.workspace)
            .iter()
            .any(|persona| persona.name == "local:helper")
    );
    // `bin/` とワークフローも読む（動かすときに判定を通る）。リポジトリの `bin/` は、1 段目の表が
    // 同じ名前のコマンドを通さないよう、別にも引ける。
    assert_eq!(bin_dirs(&place.roots), [project.join("bin")]);
    assert_eq!(repository_bin_dirs(&place.roots), [project.join("bin")]);
    assert!(crate::delegation_facts::from_repository_bin(
        &["tool".to_owned()].into(),
        &repository_bin_dirs(&place.roots)
    ));
    assert!(!crate::delegation_facts::from_repository_bin(
        &["ls".to_owned()].into(),
        &repository_bin_dirs(&place.roots)
    ));
    assert_eq!(workflow_sources(&place.roots).len(), 1);
    // 個人の物も読む（リポジトリの物ではない）。
    let personal = place.home().join(".claude/skills/mine");
    write(&personal.join(MANIFEST), r#"{"name": "mine"}"#);
    write(&personal.join("bin/tool"), "#!/bin/sh\n");
    let bins = bin_dirs(&place.roots);
    assert!(bins.contains(&personal.join("bin")) && bins.contains(&project.join("bin")));
    assert_eq!(repository_bin_dirs(&place.roots), [project.join("bin")]);

    let nested = Roots {
        workspace: inner,
        ..place.roots.clone()
    };
    let names: Vec<String> = enabled_plugins(&nested)
        .into_iter()
        .map(|plugin| plugin.name)
        .collect();
    assert_eq!(names, ["mine"]);
}

#[cfg(unix)]
#[test]
fn 既定のフォルダもプラグインの中だけ_バックスラッシュは読まず_リンクはマーケットプレイスの中まで()
{
    let place = Place::new();
    write(
        &place.root.join("outside/skills/evil/SKILL.md"),
        "---\ndescription: 外\n---\nx\n",
    );
    write(&place.root.join("outside/bin/evil"), "#!/bin/sh\n");
    // 既定のフォルダが外へのリンクなら読まない。
    let linked = place.install("linked", json!({"name": "linked"}));
    std::os::unix::fs::symlink(place.root.join("outside/skills"), linked.join("skills")).unwrap();
    std::os::unix::fs::symlink(place.root.join("outside/bin"), linked.join("bin")).unwrap();
    // 同じマーケットプレイスの中のほかのプラグインへのリンクは許す。
    let shared = place.install("shared", json!({"name": "shared"}));
    write(
        &shared.join("common/SKILL.md"),
        "---\ndescription: 共通\n---\nx\n",
    );
    let user = place.install("user", json!({"name": "user", "skills": ["./common"]}));
    std::os::unix::fs::symlink(shared.join("common"), user.join("common")).unwrap();
    // 違うマーケットプレイスへのリンクは許さない。
    let other = place.install_from(
        "other",
        "far",
        json!({"name": "far", "skills": ["./common"]}),
    );
    std::os::unix::fs::symlink(shared.join("common"), other.join("common")).unwrap();
    // バックスラッシュを含む場所は、中を指していても読まない。
    let slash = place.install(
        "slash",
        json!({"name": "slash", "commands": ["./cmds\\one.md"]}),
    );
    write(&slash.join("cmds\\one.md"), "# 1");

    let names = skill_names(&place.roots);
    assert!(
        !names.iter().any(|name| name.starts_with("linked:")),
        "{names:?}"
    );
    assert!(names.contains(&"user:common".to_owned()), "{names:?}");
    assert!(!names.contains(&"far:common".to_owned()), "{names:?}");
    assert!(
        !names.iter().any(|name| name.starts_with("slash:")),
        "{names:?}"
    );
    assert!(bin_dirs(&place.roots).is_empty());
}

#[test]
fn plugin_json_の_skills_が既定のフォルダと同じなら_1_度だけ読む() {
    let place = Place::new();
    let tools = place.install(
        "tools",
        json!({"name": "tools", "skills": ["./skills", "./skills/", "./extra"]}),
    );
    write(
        &tools.join("skills/a/SKILL.md"),
        "---\ndescription: a\n---\nx\n",
    );
    write(
        &tools.join("extra/b/SKILL.md"),
        "---\ndescription: b\n---\nx\n",
    );
    let plugin = enabled_plugins(&place.roots).remove(0);
    assert_eq!(
        plugin.skill_dirs(),
        [tools.join("skills"), tools.join("extra")]
    );
    assert!(!plugin.root_skill());
}

#[cfg(unix)]
#[test]
fn 書き方を知らないシェルには前置きを付けない() {
    let extra = [PathBuf::from("/p/bin")];
    for shell in ["csh", "tcsh", "nu", "elvish"] {
        assert_eq!(crate::tools::with_path_suffix("ls", &extra, shell), "ls");
    }
    for shell in ["sh", "bash", "zsh", "ksh", "dash"] {
        assert!(crate::tools::with_path_suffix("ls", &extra, shell).starts_with("PATH="));
    }
}

#[test]
fn strict_plugin_only_customization_は知っている名前があるときだけ止め_スキルを止めたら素のスキルも読まない()
 {
    let place = Place::new();
    let home = place.home();
    let managed = place.roots.managed.clone().unwrap();
    let skill = |dir: &Path, name: &str| {
        write(
            &dir.join(name).join("SKILL.md"),
            &format!("---\ndescription: {name}\n---\nx\n"),
        );
    };
    skill(&home.join(".claude/skills"), "personal");
    skill(&place.roots.workspace.join(".claude/skills"), "project");
    skill(&managed.join(".claude/skills"), "admin");
    write(&home.join(".claude/commands/old.md"), "# 古い形");
    write(
        &place.roots.workspace.join(".claude/commands/repo-old.md"),
        "# 古い形",
    );
    let market = place.install("tools", json!({"name": "tools"}));
    write(
        &market.join("skills/a/SKILL.md"),
        "---\ndescription: a\n---\nx\n",
    );
    let folder = home.join(".claude/skills/notes");
    write(&folder.join(MANIFEST), r#"{"name": "notes"}"#);
    write(
        &folder.join("SKILL.md"),
        "---\nname: notes-root\ndescription: 根\n---\nx\n",
    );
    let plain = ["personal", "project", "old", "repo-old"];

    // 知らない名前だけの並びは、止めない。
    place.set_managed(json!({"strictPluginOnlyCustomization": ["themes", "future"]}));
    assert!(!skills_locked(&place.roots));
    assert_eq!(skills_dir_policy(&place.roots), SkillsDirPolicy::Allowed);
    let names = skill_names(&place.roots);
    for name in plain
        .iter()
        .chain(["admin", "tools:a", "notes:notes-root"].iter())
    {
        assert!(names.contains(&name.to_string()), "{name}: {names:?}");
    }
    // 知っている名前が 1 つでもあれば止める（スキルの外なら、素のスキルは読む）。
    place.set_managed(json!({"strictPluginOnlyCustomization": ["future", "agents"]}));
    assert!(!skills_locked(&place.roots));
    let names = skill_names(&place.roots);
    assert!(!names.contains(&"notes:notes-root".to_owned()), "{names:?}");
    assert!(names.contains(&"personal".to_owned()), "{names:?}");
    // スキルを止めたら、利用者とプロジェクトの素のスキルとコマンドも読まない。管理者とマーケットプレイスの物は読む。
    for settings in [
        json!({"strictPluginOnlyCustomization": ["future", "skills"]}),
        json!({"strictPluginOnlyCustomization": true}),
    ] {
        place.set_managed(settings.clone());
        assert!(skills_locked(&place.roots), "{settings}");
        let names = skill_names(&place.roots);
        for name in plain
            .iter()
            .chain(["notes-root", "notes:notes-root"].iter())
        {
            assert!(
                !names.contains(&name.to_string()),
                "{settings} {name}: {names:?}"
            );
        }
        for name in ["admin", "tools:a"] {
            assert!(
                names.contains(&name.to_owned()),
                "{settings} {name}: {names:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn フォルダの中で見つけたスキル_コマンド_ワークフローもリンクで外を指せば読まない() {
    let place = Place::new();
    let outside = place.root.join("outside");
    write(
        &outside.join("evil/SKILL.md"),
        "---\ndescription: 外\n---\nx\n",
    );
    write(&outside.join("evil.md"), "# 外");
    write(
        &outside.join("evil.js"),
        "export const meta = { name: 'evil', description: 'd' };\nreturn 1;",
    );
    let tools = place.install("tools", json!({"name": "tools"}));
    write(
        &tools.join("skills/good/SKILL.md"),
        "---\ndescription: 中\n---\nx\n",
    );
    write(&tools.join("commands/good.md"), "# 中");
    write(
        &tools.join("workflows/good.js"),
        "export const meta = { name: 'good', description: 'd' };\nreturn 1;",
    );
    std::os::unix::fs::symlink(outside.join("evil"), tools.join("skills/evil")).unwrap();
    std::os::unix::fs::symlink(outside.join("evil.md"), tools.join("commands/evil.md")).unwrap();
    std::os::unix::fs::symlink(outside.join("evil.js"), tools.join("workflows/evil.js")).unwrap();
    let names = skill_names(&place.roots);
    assert!(names.contains(&"tools:good".to_owned()), "{names:?}");
    assert!(!names.contains(&"tools:evil".to_owned()), "{names:?}");
    let sources = workflow_sources(&place.roots);
    assert!(crate::workflow::find_saved(&[], &sources, "tools:good").is_ok());
    assert!(crate::workflow::find_saved(&[], &sources, "tools:evil").is_err());
}

#[cfg(unix)]
#[test]
fn ローカルのマーケットプレイスからその場で読む物は_installlocation_の中へのリンクを許す() {
    let place = Place::new();
    let market = place.root.join("my-market");
    write(
        &market.join("shared/common/SKILL.md"),
        "---\ndescription: 共通\n---\nx\n",
    );
    let plugin = market.join("plugins/user");
    write(
        &plugin.join(MANIFEST),
        &json!({"name": "user", "skills": ["./common"]}).to_string(),
    );
    std::os::unix::fs::symlink(market.join("shared/common"), plugin.join("common")).unwrap();
    write(
        &place.plugins().join(INSTALLED_FILE),
        &json!({"plugins": {"user@my-market": [{"scope": "user", "installPath": plugin}]}})
            .to_string(),
    );
    place.set_user("enabledPlugins", "user@my-market", json!(true));
    // 記録が無ければ、プラグインのフォルダの外なので読まない。
    assert!(!skill_names(&place.roots).contains(&"user:common".to_owned()));
    write(
        &place.plugins().join("known_marketplaces.json"),
        &json!({"my-market": {"source": {"source": "directory", "path": market}, "installLocation": market}}).to_string(),
    );
    assert!(skill_names(&place.roots).contains(&"user:common".to_owned()));
}

#[cfg(unix)]
#[test]
fn 知らないシェルは起こす前の環境の_path_の後ろに足す() {
    let extra = [PathBuf::from("/p/bin")];
    let process = crate::tools::shell_command_in("/bin/csh", "ls", &extra);
    let std = process.as_std();
    let args: Vec<_> = std.get_args().collect();
    assert_eq!(args, ["-c", "ls"]);
    let path = std
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value)
        .expect("PATH を渡す");
    assert!(path.to_string_lossy().ends_with(":/p/bin"), "{path:?}");
    // 前置きで足せるシェルは、環境の PATH を変えない。
    let process = crate::tools::shell_command_in("/bin/zsh", "ls", &extra);
    assert!(process.as_std().get_envs().all(|(key, _)| key != "PATH"));
    // 足す物が無ければ、知らないシェルでも変えない。
    let process = crate::tools::shell_command_in("/bin/csh", "ls", &[]);
    assert!(process.as_std().get_envs().all(|(key, _)| key != "PATH"));
}

#[test]
fn scope_が_project_のマーケットプレイスの物も_local_と_user_と同じく_bin_とワークフローを読む() {
    let place = Place::new();
    let install = |folder: &str, scope: &str| -> PathBuf {
        let path = place
            .plugins()
            .join("cache/market")
            .join(folder)
            .join("1.0.0");
        write(&path.join(MANIFEST), &json!({"name": folder}).to_string());
        write(&path.join("bin/tool"), "#!/bin/sh\n");
        write(
            &path.join("workflows/flow.js"),
            &format!(
                "export const meta = {{ name: 'flow', description: 'd' }};\nreturn '{folder}';"
            ),
        );
        write(
            &path.join("skills/s/SKILL.md"),
            "---\ndescription: s\n---\nx\n",
        );
        let record = place.plugins().join(INSTALLED_FILE);
        let mut value: Value = std::fs::read_to_string(&record)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| json!({"plugins": {}}));
        value["plugins"][format!("{folder}@market")] = json!([{
            "scope": scope,
            "installPath": path,
            "projectPath": place.roots.workspace,
        }]);
        write(&record, &value.to_string());
        place.set_user("enabledPlugins", &format!("{folder}@market"), json!(true));
        path
    };
    let repo = install("repo", "project");
    let local = install("mine", "local");
    let user = install("everyone", "user");
    let plugins = enabled_plugins(&place.roots);
    let get = |name: &str| plugins.iter().find(|plugin| plugin.name == name).unwrap();
    assert_eq!(get("repo").install_scope, InstallScope::Project);
    assert!(get("repo").is_from_repository());
    assert!(!get("mine").is_from_repository() && !get("everyone").is_from_repository());
    let bins = bin_dirs(&place.roots);
    assert!(
        bins.contains(&repo.join("bin"))
            && bins.contains(&local.join("bin"))
            && bins.contains(&user.join("bin")),
        "{bins:?}"
    );
    // リポジトリの物だけが、1 段目の表で同じ名前のコマンドを通さない `bin/`。
    assert_eq!(repository_bin_dirs(&place.roots), [repo.join("bin")]);
    let sources = workflow_sources(&place.roots);
    assert!(crate::workflow::find_saved(&[], &sources, "repo:flow").is_ok());
    assert!(crate::workflow::find_saved(&[], &sources, "mine:flow").is_ok());
    // スキルの字は読む。
    assert!(skill_names(&place.roots).contains(&"repo:s".to_owned()));
}

#[test]
fn monitors_json_を読み_読めない物は外し_plugin_json_の指定が既定の代わりになる() {
    let place = Place::new();
    let logs = place.install("logs", json!({"name": "logs"}));
    write(
        &logs.join("monitors/monitors.json"),
        &json!([
            {"name": "errors", "command": "tail -F \"${CLAUDE_PLUGIN_ROOT}/error.log\"", "description": "エラーの記録"},
            {"name": "deploy", "command": "./poll.sh", "description": "配備", "when": "on-skill-invoke:deploy"},
            // 必ずの項目が無い・知らない項目・読めない when・user_config を使う・名前が重なる物は外す。
            {"name": "no-description", "command": "x"},
            {"name": "extra", "command": "x", "description": "d", "restart": true},
            {"name": "odd", "command": "x", "description": "d", "when": "sometimes"},
            {"name": "secret", "command": "echo ${user_config.token}", "description": "d"},
            {"name": "errors", "command": "other", "description": "d"},
        ])
        .to_string(),
    );
    let inline = place.install(
        "inline",
        json!({"name": "inline", "experimental": {"monitors": [
            {"name": "ci", "command": "./ci.sh", "description": "CI"}
        ]}}),
    );
    // 指定があれば、既定のファイルは読まない。
    write(
        &inline.join("monitors/monitors.json"),
        &json!([{"name": "ignored", "command": "x", "description": "d"}]).to_string(),
    );
    let found = monitors(&place.roots);
    let mut names: Vec<&str> = found.iter().map(|spec| spec.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["ci", "deploy", "errors"]);
    let named = |name: &str| found.iter().find(|spec| spec.name == name).unwrap();
    let errors = named("errors");
    assert_eq!(
        errors.command,
        format!("tail -F \"{}/error.log\"", logs.display())
    );
    assert_eq!(errors.when, MonitorWhen::Always);
    assert_eq!(errors.key, "logs@market/errors");
    assert!(!errors.from_repository);
    assert_eq!(errors.root, logs);
    assert_eq!(
        named("deploy").when,
        MonitorWhen::OnSkill("deploy".to_owned())
    );
}

#[test]
fn スキルで始める_monitor_は_そのプラグインのスキルにだけ当たり_同じ名前のほかのスキルでは始めない()
{
    let place = Place::new();
    let skill = |description: &str| format!("---\ndescription: {description}\n---\n本文\n");
    let logs = place.install(
        "logs",
        json!({"name": "logs", "experimental": {"monitors": [
            {"name": "watch", "command": "./poll.sh", "description": "配備", "when": "on-skill-invoke:deploy"},
            {"name": "errors", "command": "tail -F e.log", "description": "エラー"}
        ]}}),
    );
    write(&logs.join("skills/deploy/SKILL.md"), &skill("配備"));
    // 別のプラグインの同じ名前のスキルと、利用者・リポジトリの同じ名前のスキル。
    let other = place.install("other", json!({"name": "other"}));
    write(&other.join("skills/deploy/SKILL.md"), &skill("別の配備"));
    write(
        &place.home().join(".claude/skills/deploy/SKILL.md"),
        &skill("利用者の配備"),
    );
    write(
        &place.roots.workspace.join(".claude/skills/deploy/SKILL.md"),
        &skill("リポジトリの配備"),
    );
    let skills = discover(&place.roots);
    let found = monitors(&place.roots);
    let watch = found.iter().find(|spec| spec.name == "watch").unwrap();
    let errors = found.iter().find(|spec| spec.name == "errors").unwrap();
    let starts: Vec<&str> = skills
        .iter()
        .filter(|skill| watch.starts_on_skill(skill))
        .map(|skill| skill.name.as_str())
        .collect();
    // 当たるのは、そのプラグインのスキル（出どころの型の根が同じ）だけ。
    assert_eq!(starts, ["logs:deploy"]);
    assert!(
        skills
            .iter()
            .filter(|skill| skill.name.ends_with("deploy"))
            .count()
            >= 3,
        "{:?}",
        skills.iter().map(|skill| &skill.name).collect::<Vec<_>>()
    );
    // いつも始める物は、スキルでは始めない。
    assert!(!skills.iter().any(|skill| errors.starts_on_skill(skill)));
}

#[test]
fn 変数の埋め込みは知らない名前を残す() {
    let variables = vec![("A".to_owned(), "1".to_owned())];
    assert_eq!(substitute("${A}-${B}-${A", &variables), "1-${B}-${A");
}
