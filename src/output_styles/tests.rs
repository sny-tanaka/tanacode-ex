//! 出力のスタイルのテスト。一時フォルダだけを使い、本物の `~/.claude` には触りません。

use super::*;
use serde_json::json;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

struct Place {
    _dir: tempfile::TempDir,
    roots: Roots,
}

impl Place {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let workspace = repo.join("packages/app");
        std::fs::create_dir_all(&workspace).unwrap();
        let roots = Roots {
            workspace,
            home: Some(root.join("home")),
            added: Vec::new(),
            managed: Some(root.join("managed")),
            plugins: Some(root.join("home/.claude/plugins")),
        };
        Self { _dir: dir, roots }
    }

    fn home(&self) -> PathBuf {
        self.roots.home.clone().unwrap()
    }

    fn repo(&self) -> PathBuf {
        self.roots
            .workspace
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_owned()
    }
}

fn names(styles: &[OutputStyle]) -> Vec<&str> {
    styles.iter().map(|style| style.name.as_str()).collect()
}

#[test]
fn 組み込みと_個人_プロジェクト_管理者_プラグインのスタイルを読み_同じ名前は強い物を使う() {
    let place = Place::new();
    let style = |dir: &Path, file: &str, front: &str, body: &str| {
        write(
            &dir.join(".claude/output-styles").join(file),
            &format!("---\n{front}\n---\n{body}\n"),
        );
    };
    style(&place.home(), "terse.md", "description: 個人", "個人の短さ");
    style(
        &place.home(),
        "mine.md",
        "name: Mine\ndescription: 自分",
        "自分の形",
    );
    style(&place.repo(), "terse.md", "description: 上のフォルダ", "上");
    style(
        &place.roots.workspace,
        "terse.md",
        "description: 近いフォルダ",
        "近い",
    );
    style(
        place.roots.managed.as_ref().unwrap(),
        "policy.md",
        "description: 管理者\nkeep-coding-instructions: yes",
        "決まり",
    );
    // 前書きが読めなくても、ファイルの名前で読む。
    write(
        &place.home().join(".claude/output-styles/broken.md"),
        "---\nname: [壊れ\n---\n壊れた前書き\n",
    );
    // プラグインのスタイルは `<プラグイン>:<名前>`。
    let plugin = place
        .roots
        .plugins
        .clone()
        .unwrap()
        .join("cache/market/tools/1.0.0");
    write(
        &plugin.join(crate::plugins::MANIFEST),
        r#"{"name": "tools"}"#,
    );
    write(
        &plugin.join("output-styles/brief.md"),
        "---\ndescription: プラグイン\n---\nプラグインの形\n",
    );
    write(
        &place
            .roots
            .plugins
            .clone()
            .unwrap()
            .join(crate::plugins::INSTALLED_FILE),
        &json!({"plugins": {"tools@market": [{"scope": "user", "installPath": plugin}]}})
            .to_string(),
    );
    write(
        &place.home().join(".claude/settings.json"),
        &json!({"enabledPlugins": {"tools@market": true}}).to_string(),
    );

    let styles = discover(&place.roots);
    let found = |name: &str| styles.iter().find(|style| style.name == name).unwrap();
    for name in [
        "policy",
        "terse",
        "Mine",
        "broken",
        "tools:brief",
        "Proactive",
        "Concise",
        "Explanatory",
        "Learning",
    ] {
        assert!(
            names(&styles).contains(&name),
            "{name}: {:?}",
            names(&styles)
        );
    }
    // 作業フォルダに近いプロジェクトの物が、上のフォルダと個人の物より先。
    assert_eq!(found("terse").prompt, "近い");
    assert_eq!(found("terse").source, StyleSource::Project);
    assert!(found("policy").keep_coding_instructions);
    assert!(!found("terse").keep_coding_instructions);
    assert_eq!(found("broken").prompt, "壊れた前書き");
    assert_eq!(found("tools:brief").source, StyleSource::Plugin);
    // 組み込みは、ソフトウェア開発の指示を残す。
    assert!(found("Explanatory").keep_coding_instructions);
}

#[test]
fn 管理者の設定の_output_style_は_force_for_plugin_とほかの設定より先() {
    let place = Place::new();
    write(
        &place.roots.workspace.join(".claude/settings.local.json"),
        &json!({"outputStyle": "Concise"}).to_string(),
    );
    let plugin = place
        .roots
        .plugins
        .clone()
        .unwrap()
        .join("cache/market/tools/1.0.0");
    write(
        &plugin.join(crate::plugins::MANIFEST),
        r#"{"name": "tools"}"#,
    );
    write(
        &plugin.join("output-styles/house.md"),
        "---\nforce-for-plugin: true\n---\n会社の形\n",
    );
    write(
        &place
            .roots
            .plugins
            .clone()
            .unwrap()
            .join(crate::plugins::INSTALLED_FILE),
        &json!({"plugins": {"tools@market": [{"scope": "user", "installPath": plugin}]}})
            .to_string(),
    );
    write(
        &place.home().join(".claude/settings.json"),
        &json!({"enabledPlugins": {"tools@market": true}}).to_string(),
    );
    assert_eq!(active(&place.roots).unwrap().name, "tools:house");
    assert_eq!(managed_name(&place.roots), None);
    write(
        &place
            .roots
            .managed
            .clone()
            .unwrap()
            .join("managed-settings.json"),
        &json!({"outputStyle": "Explanatory"}).to_string(),
    );
    assert_eq!(managed_name(&place.roots).as_deref(), Some("Explanatory"));
    assert_eq!(active(&place.roots).unwrap().name, "Explanatory");
    // 管理者が Default にしたら、どれも入れない。
    write(
        &place
            .roots
            .managed
            .clone()
            .unwrap()
            .join("managed-settings.json"),
        &json!({"outputStyle": DEFAULT_NAME}).to_string(),
    );
    assert!(active(&place.roots).is_none());
    // Claude Code の CLI は管理者の値を自分で効かせる（`--settings` より強い）ので、その接続では tanacode-ex は字を足さない。
    assert!(crate::provider::cli_keeps_forced_output_style(
        crate::ProviderKind::Claude
    ));
    assert!(!crate::provider::cli_keeps_forced_output_style(
        crate::ProviderKind::Ollama
    ));
}

#[test]
fn 設定の_output_style_で選び_プラグインの_force_for_plugin_が先_default_は選んでいない() {
    let place = Place::new();
    assert!(active(&place.roots).is_none());
    write(
        &place.home().join(".claude/settings.json"),
        &json!({"outputStyle": "Concise"}).to_string(),
    );
    assert_eq!(active(&place.roots).unwrap().name, "Concise");
    // プロジェクトの設定がユーザーの設定より先。大文字と小文字も合わせる（設定の字は Claude Code と同じく区別する）。
    write(
        &place.roots.workspace.join(".claude/settings.json"),
        &json!({"outputStyle": "explanatory"}).to_string(),
    );
    assert!(active(&place.roots).is_none());
    // `/output-style` は大文字と小文字を区別せずに探し、`.claude/settings.local.json` に書く（ほかの設定は残す）。
    write(
        &place.roots.workspace.join(".claude/settings.local.json"),
        &json!({"permissions": {"allow": ["Bash(ls)"]}}).to_string(),
    );
    let styles = discover(&place.roots);
    let chosen = find_ignoring_case(&styles, "explanatory").unwrap();
    save_choice(&place.roots.workspace, &chosen.name).unwrap();
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(place.roots.workspace.join(".claude/settings.local.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(saved["outputStyle"], "Explanatory");
    assert_eq!(saved["permissions"]["allow"][0], "Bash(ls)");
    assert_eq!(active(&place.roots).unwrap().name, "Explanatory");
    save_choice(&place.roots.workspace, DEFAULT_NAME).unwrap();
    assert!(active(&place.roots).is_none());
    // プラグインの `force-for-plugin` は、設定より先（プラグイン以外の `force-for-plugin` は効かない）。
    write(
        &place.home().join(".claude/output-styles/self.md"),
        "---\nforce-for-plugin: true\n---\n自分\n",
    );
    assert!(active(&place.roots).is_none());
    let plugin = place
        .roots
        .plugins
        .clone()
        .unwrap()
        .join("cache/market/tools/1.0.0");
    write(
        &plugin.join(crate::plugins::MANIFEST),
        r#"{"name": "tools"}"#,
    );
    write(
        &plugin.join("output-styles/house.md"),
        "---\nforce-for-plugin: true\n---\n会社の形\n",
    );
    write(
        &place
            .roots
            .plugins
            .clone()
            .unwrap()
            .join(crate::plugins::INSTALLED_FILE),
        &json!({"plugins": {"tools@market": [{"scope": "user", "installPath": plugin}]}})
            .to_string(),
    );
    write(
        &place.home().join(".claude/settings.json"),
        &json!({"enabledPlugins": {"tools@market": true}}).to_string(),
    );
    assert_eq!(active(&place.roots).unwrap().name, "tools:house");
    assert!(prompt_section(&active(&place.roots).unwrap()).contains("会社の形"));
}

#[test]
fn 壊れた設定のファイルには書かない() {
    let place = Place::new();
    write(
        &place.roots.workspace.join(".claude/settings.local.json"),
        "{ 壊れた",
    );
    assert!(save_choice(&place.roots.workspace, "Concise").is_err());
    assert_eq!(
        std::fs::read_to_string(place.roots.workspace.join(".claude/settings.local.json")).unwrap(),
        "{ 壊れた"
    );
}
