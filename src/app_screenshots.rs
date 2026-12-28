//! 今の画面の写真を撮ります（デザインの依頼に添えるもの）。
//!
//! 本物のアプリは起動せず、egui_kittest で画面の外に描いて PNG にします。データは架空のもので、
//! 利用者のデータ領域は読みません。ふだんのテストを重くしないよう `#[ignore]` にしてあり、
//! `cargo test screenshots -- --ignored` で `docs/design/screenshots/` に書き出します。

use super::*;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use tokio::sync::oneshot;

const WIDTH: f32 = 1440.0;
const HEIGHT: f32 = 900.0;

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("SHOTS_OUT").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/design/screenshots"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 撮る場面か。`SHOTS`（コンマ区切りの名前）があれば、その名前だけを撮る。
fn wanted(name: &str) -> bool {
    std::env::var("SHOTS").map_or(true, |names| names.split(',').any(|want| want == name))
}

/// 環境変数 `key` の数。無ければ `usual`。
fn shot_size(key: &str, usual: f32) -> f32 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(usual)
}

/// 窓の幅。`SHOTS_WIDTH` があれば、どの場面もその幅で撮る（窓の最小の幅で崩れないかを見る）。
fn shot_width(width: f32) -> f32 {
    shot_size("SHOTS_WIDTH", width)
}

/// 窓の高さ。`SHOTS_HEIGHT` があれば、どの場面もその高さで撮る（低い窓で切れないかを見る）。
fn shot_height() -> f32 {
    shot_size("SHOTS_HEIGHT", HEIGHT)
}

fn setup(ctx: &egui::Context) {
    theme::apply(ctx);
    // 本物の窓では、☐ などの記号は OS の書体の補い（eframe の `system_font_fallback`）が描く。
    // kittest には補いが無いので、同じ記号を持つ Apple Symbols を後ろに足す。
    if let Ok(bytes) = std::fs::read("/System/Library/Fonts/Apple Symbols.ttf") {
        use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
        ctx.add_font(FontInsert::new(
            "apple-symbols",
            egui::FontData::from_owned(bytes),
            [
                egui::FontFamily::Proportional,
                egui::FontFamily::Monospace,
                crate::fonts::bold(),
            ]
            .into_iter()
            .map(|family| InsertFontFamily {
                family,
                priority: FontPriority::Lowest,
            })
            .collect(),
        ));
    }
}

fn harness(app: TanacodeApp) -> Harness<'static, TanacodeApp> {
    harness_wide(app, WIDTH)
}

/// 窓の幅を変えて撮る（広い窓で、右の広い所が広いときの形を見る）。
fn harness_wide(app: TanacodeApp, width: f32) -> Harness<'static, TanacodeApp> {
    Harness::builder()
        .with_size(egui::vec2(shot_width(width), shot_height()))
        .with_pixels_per_point(2.0)
        .with_accessibility_check(false)
        // 記号が欠けたら豆腐（□）で描く。撮った写真を見て確かめる。
        .allow_missing_glyphs()
        .wgpu()
        .with_context_setup(setup)
        .build_ui_state(draw_full, app)
}

/// kittest は外側に 8px の余白を取るので、窓いっぱいに描き直します（本物の窓と同じ見た目にする）。
fn draw_full(ui: &mut Ui, app: &mut TanacodeApp) {
    let rect = ui.ctx().content_rect();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    child.set_clip_rect(rect);
    // 本物の窓（`app.ui`）で毎フレーム進める物のうち、写真に出る物を同じく進める（mermaid の図を描き始める・
    // 片付ける。進めないと、図が描く前のまま写る）。
    let now = child.input(|input| input.time);
    app.editor.tick(child.ctx(), now);
    app.tick(now);
    app.draw(&mut child);
}

/// 何フレームか描いてから撮ります（書体と絵の読み込み、ふわっと出す動きを待つ）。
fn shoot(harness: &mut Harness<'static, TanacodeApp>, name: &str) {
    // 裏の糸で読むもの（git の状態・検索）を待つ。
    for _ in 0..20 {
        harness.step();
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let image = harness.render().expect("描けません");
    image.save(out_dir().join(format!("{name}.png"))).unwrap();
}

/// 架空の作業フォルダ（git のリポジトリ。コミットと、まだコミットしていない変更がある）。
fn sample_workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("invoice-app");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.as_path();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "README.md",
        "# invoice-app\n\n請求書を作る小さな Web アプリです。\n\n## 使い方\n\n```sh\nnpm install\nnpm run dev\n```\n\n- 請求書の作成\n- 税率の設定\n- PDF の書き出し\n",
    );
    write(
        "src/tax.ts",
        "export const TAX_RATE = 0.08;\n\nexport function withTax(price: number): number {\n  return Math.round(price * (1 + TAX_RATE));\n}\n",
    );
    write(
        "src/invoice.ts",
        "import { withTax } from './tax';\n\nexport interface Line {\n  name: string;\n  price: number;\n  quantity: number;\n}\n\nexport function total(lines: Line[]): number {\n  return lines.reduce((sum, line) => sum + withTax(line.price) * line.quantity, 0);\n}\n",
    );
    write(
        "src/main.ts",
        "import { total } from './invoice';\n\nconsole.log(total([]));\n",
    );
    write(
        "package.json",
        "{\n  \"name\": \"invoice-app\",\n  \"private\": true\n}\n",
    );
    write("docs/design.md", "# 設計\n\n税率は設定から読む。\n");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "sample")
            .env("GIT_AUTHOR_EMAIL", "sample@example.com")
            .env("GIT_COMMITTER_NAME", "sample")
            .env("GIT_COMMITTER_EMAIL", "sample@example.com")
            .output()
            .unwrap();
        assert!(status.status.success(), "{status:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "はじめのコミット"]);
    // まだコミットしていない変更。
    write(
        "src/tax.ts",
        "import { settings } from './settings';\n\nexport function withTax(price: number): number {\n  return Math.round(price * (1 + settings.taxRate));\n}\n",
    );
    write(
        "src/settings.ts",
        "export const settings = { taxRate: 0.1 };\n",
    );
    git(&["add", "src/settings.ts"]);
    write(
        "docs/design.md",
        "# 設計\n\n税率は settings.ts から読む。軽減税率は次の段階。\n",
    );
    let root = root.to_path_buf();
    (dir, root)
}

fn connection(kind: ProviderKind, name: &str) -> ConnectionProfile {
    ConnectionProfile {
        id: kind.id().to_owned(),
        name: name.to_owned(),
        kind,
        base_url: String::new(),
        claude_dir: String::new(),
        color: crate::settings::ProfileColor::default(),
        remote_control: false,
        cli_mcp: false,
        server: Default::default(),
    }
}

fn template(
    id: &str,
    name: &str,
    icon: usize,
    connection: ProviderKind,
    model: &str,
) -> StoredTemplate {
    StoredTemplate {
        id: id.to_owned(),
        name: name.to_owned(),
        persona: None,
        persona_prompt: String::new(),
        icon: Some(Avatar::Template(icon).id()),
        connection_id: Some(connection.id().to_owned()),
        model: Some(model.to_owned()),
        builtins_off: Vec::new(),
        context_size: None,
        effort: Some("high".to_owned()),
        created_at: 0,
        updated_at: 0,
    }
}

fn now() -> u64 {
    store::now_secs()
}

/// 架空のチャンネル「invoice」に、チャンネルマスターと 3 人のエージェント、投稿・スレッド・カード・概要を入れた画面。
fn sample_app(workspace: &std::path::Path) -> TanacodeApp {
    let settings = Settings {
        provider: Some("claude".to_owned()),
        connections: vec![
            connection(ProviderKind::Claude, "Claude（仕事）"),
            connection(ProviderKind::Codex, "Codex"),
            connection(ProviderKind::Gemini, "Gemini"),
            connection(ProviderKind::Ollama, "Ollama"),
        ],
        model: Some("claude-opus-5-5".to_owned()),
        effort: Some("high".to_owned()),
        workspace: Some(workspace.to_path_buf()),
        user_name: "tanaka".to_owned(),
        user_icon: Some(Avatar::Template(2).id()),
        ..Settings::default()
    };
    let mut app = TanacodeApp::with_settings(&egui::Context::default(), settings, true);
    let models = [
        (
            "claude",
            vec!["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
        ),
        ("codex", vec!["gpt-5.5-codex", "gpt-5.5"]),
        ("gemini", vec!["gemini-3-pro", "gemini-3-flash"]),
        ("ollama", vec!["qwen3:14b", "llama4:8b"]),
    ];
    for (id, list) in models {
        app.core.models_by_connection.insert(
            id.to_owned(),
            Ok(list.into_iter().map(str::to_owned).collect()),
        );
    }
    *app.core.templates = vec![
        template(
            "t-review",
            "reviewer",
            3,
            ProviderKind::Codex,
            "gpt-5.5-codex",
        ),
        template(
            "t-coder",
            "coder",
            5,
            ProviderKind::Claude,
            "claude-sonnet-5-5",
        ),
        template(
            "t-design",
            "designer",
            7,
            ProviderKind::Gemini,
            "gemini-3-pro",
        ),
    ];
    // チャンネル「invoice」（作ったときのチャンネルの名前を変える）。
    app.core.channels[0].name = "invoice".to_owned();
    let master = app.core.agent_index(&app.core.channels[0].master).unwrap();
    app.core.agents[master].name = "master".to_owned();
    app.core.agents[master].icon = Some(Avatar::Template(1));
    app.invite_new_agent(0, None, Some("coder".to_owned()));
    app.invite_new_agent(0, None, Some("reviewer".to_owned()));
    app.invite_new_agent(0, None, Some("designer".to_owned()));
    let by_name = |app: &TanacodeApp, name: &str| {
        app.core
            .agents
            .iter()
            .position(|agent| agent.name == name)
            .unwrap_or_else(|| panic!("{name} がいません: {}", app.last_error))
    };
    let coder = by_name(&app, "coder");
    let reviewer = by_name(&app, "reviewer");
    let designer = by_name(&app, "designer");
    app.core.agents[coder].icon = Some(Avatar::Template(5));
    app.core.agents[coder].connection = Some(("claude".to_owned(), "claude-sonnet-5-5".to_owned()));
    app.core.agents[coder].title = Some("税率を設定から読む".to_owned());
    app.core.agents[reviewer].icon = Some(Avatar::Template(3));
    app.core.agents[reviewer].connection = Some(("codex".to_owned(), "gpt-5.5-codex".to_owned()));
    app.core.agents[reviewer].title = Some("税率の変更を見る".to_owned());
    app.core.agents[designer].icon = Some(Avatar::Template(7));
    app.core.agents[designer].connection = Some(("gemini".to_owned(), "gemini-3-pro".to_owned()));
    // 二つめのチャンネル（一覧に並べるだけ）。
    app.create_channel();
    let second = app.core.channels.len() - 1;
    app.core.channels[second].name = "docs".to_owned();
    let second_master = app
        .core
        .agent_index(&app.core.channels[second].master)
        .unwrap();
    app.core.agents[second_master].name = "writer".to_owned();
    app.core.agents[second_master].icon = Some(Avatar::Template(8));
    app.select_channel(0);

    let key = |app: &TanacodeApp, index: usize| Member::Agent(app.core.agents[index].key.clone());
    let (m, c, r, d) = (
        key(&app, master),
        key(&app, coder),
        key(&app, reviewer),
        key(&app, designer),
    );
    let t = now();
    let channel = &mut app.core.channels[0];
    channel.posts.clear();
    let post = |channel: &mut Channel,
                author: &Member,
                text: &str,
                parent: Option<&str>,
                mentions: Vec<Member>,
                ago: u64| {
        let id = channel.post(
            author.clone(),
            text.to_owned(),
            parent.map(str::to_owned),
            mentions,
        );
        channel.posts.last_mut().unwrap().created_at = t - ago;
        id
    };
    let root = post(
        channel,
        &Member::User,
        "@master 請求書の税率を、決め打ちの 8% から設定で変えられるようにしたい。軽減税率は次の段階でいいです。",
        None,
        vec![m.clone()],
        3600,
    );
    post(
        channel,
        &m,
        "了解です。@coder に実装、@reviewer にレビューを頼みます。進み具合は概要の「進み具合」に書きます。",
        None,
        vec![c.clone(), r.clone()],
        3500,
    );
    post(
        channel,
        &m,
        "作業の分け方:\n\n1. `src/settings.ts` に税率を置く\n2. `src/tax.ts` を設定から読むように直す\n3. テストを足す",
        None,
        vec![],
        3480,
    );
    let thread = post(
        channel,
        &c,
        "`src/tax.ts` を直しました。`withTax` は `settings.taxRate` を読みます。レビューお願いします @reviewer",
        None,
        vec![r.clone()],
        1800,
    );
    post(
        channel,
        &r,
        "見ました。端数の丸めが `Math.round` のままなので、切り捨てにするか確認したいです。",
        Some(&thread),
        vec![],
        1700,
    );
    post(
        channel,
        &Member::User,
        "切り捨てでお願いします。",
        Some(&thread),
        vec![c.clone()],
        1650,
    );
    post(
        channel,
        &c,
        "切り捨てに直しました。テストも足してあります。",
        Some(&thread),
        vec![],
        1600,
    );
    channel
        .posts
        .iter_mut()
        .find(|p| p.id == thread)
        .unwrap()
        .reactions = vec![
        crate::channel::Reaction {
            stamp: "LGTM".to_owned(),
            by: vec![Member::User, r.clone()],
        },
        crate::channel::Reaction {
            stamp: "テストして".to_owned(),
            by: vec![m.clone()],
        },
    ];
    // 答えた質問のカード。
    let answered = crate::card::Card {
        to_master: false,
        agent: app_key(&d),
        label: "Gemini · gemini-3-pro".to_owned(),
        origin: Some(root.clone()),
        kind: crate::card::CardKind::Question {
            questions: vec![crate::question::Question {
                question: "請求書の PDF の税の行は、どちらの形にしますか？".to_owned(),
                header: "税の行".to_owned(),
                multi_select: false,
                options: vec![
                    crate::question::Choice {
                        label: "税率ごとに分ける".to_owned(),
                        description: "インボイス制度の形".to_owned(),
                        preview: None,
                    },
                    crate::question::Choice {
                        label: "合計だけ".to_owned(),
                        description: "今の形".to_owned(),
                        preview: None,
                    },
                ],
            }],
        },
        answered: Some(crate::card::CardAnswer {
            at: t - 900,
            text: "税率ごとに分ける".to_owned(),
            answers: vec![crate::question::Answer {
                question: "請求書の PDF の税の行は、どちらの形にしますか？".to_owned(),
                answer: "税率ごとに分ける".to_owned(),
                notes: Some("軽減税率を入れたときにも使うため".to_owned()),
                preview: None,
                typed: false,
            }],
            declined: false,
            closed: false,
            delivered: Some(true),
            reason: None,
            by_master: false,
        }),
    };
    channel.post_card(
        d.clone(),
        "@tanaka PDF の形について質問です。".to_owned(),
        None,
        vec![Member::User],
        answered,
    );
    channel.posts.last_mut().unwrap().created_at = t - 1000;
    // まだ答えていない実行の確認のカード。
    let waiting = crate::card::Card {
        to_master: false,
        agent: app_key(&c),
        label: "Claude Code · claude-sonnet-5-5".to_owned(),
        origin: Some(thread.clone()),
        kind: crate::card::CardKind::Permission {
            description: Some("テストを動かします".to_owned()),
            detail: PermissionDetail::Command {
                command: "npm test -- src/tax.test.ts".to_owned(),
                timeout_secs: 120,
                background: false,
            },
            skill_call: None,
        },
        answered: None,
    };
    channel.post_card(
        c.clone(),
        "@tanaka テストを動かしてよいですか？".to_owned(),
        None,
        vec![Member::User],
        waiting,
    );
    channel.posts.last_mut().unwrap().created_at = t - 120;
    post(
        channel,
        &Member::User,
        "メモ: 軽減税率は来週。",
        None,
        vec![],
        60,
    );
    // 撮る画面に未読の印を出さないよう、すべて読んだことにする。
    channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);

    // 概要（チャンネルのメモ）。
    let env = app.core.channel_memo_env(master).unwrap();
    let run = |app: &TanacodeApp,
               env: &crate::channel_memo::ChannelEnv,
               name: &str,
               args: serde_json::Value| {
        let result = crate::channel_memo::call(&app.core.memo, env, name, &args);
        assert!(!result.is_error, "{}", result.content);
    };
    run(
        &app,
        &env,
        "channel_memo_add",
        serde_json::json!({"section":"purpose","cards":[{"title":"請求書の税率を設定で変えられるようにする"}]}),
    );
    run(
        &app,
        &env,
        "channel_memo_add",
        serde_json::json!({"section":"remember","cards":[{"title":"main には直接 push しない"},{"title":"端数は切り捨て"}]}),
    );
    run(
        &app,
        &env,
        "channel_memo_add",
        serde_json::json!({"section":"remaining","cards":[{"title":"settings.ts に税率を置く","assignee":"@coder"},{"title":"tax.ts を設定から読む","assignee":"@coder"},{"title":"テストを足す","assignee":"@coder"},{"title":"変更をレビューする","assignee":"@reviewer"}]}),
    );
    run(
        &app,
        &env,
        "channel_memo_check",
        serde_json::json!({"section":"remaining","numbers":"1-2","note":"npm test が通った"}),
    );
    run(
        &app,
        &env,
        "channel_memo_add",
        serde_json::json!({"section":"for_user","cards":[{"title":"テストの実行を許可する"}]}),
    );
    let coder_env = app.core.channel_memo_env(coder).unwrap();
    run(
        &app,
        &coder_env,
        "channel_memo_progress",
        serde_json::json!({"title":"tax.ts を直し、テストを足している","body":"src/tax.ts と src/tax.test.ts"}),
    );
    app
}

fn app_key(member: &Member) -> String {
    match member {
        Member::Agent(key) => key.clone(),
        Member::User => String::new(),
    }
}

/// 画面を組み、`prepare` で開くものを決めてから撮ります。
fn shoot_with(name: &str, prepare: impl FnOnce(&mut TanacodeApp, &std::path::Path)) {
    shoot_with_width(name, WIDTH, prepare);
}

/// `shoot_with` を、窓の幅を決めて撮ります。
fn shoot_with_width(
    name: &str,
    width: f32,
    prepare: impl FnOnce(&mut TanacodeApp, &std::path::Path),
) {
    if !wanted(name) {
        return;
    }
    let (_dir, root) = sample_workspace();
    let mut app = sample_app(&root);
    prepare(&mut app, &root);
    let file = OPEN_FILE.with(|file| file.borrow_mut().take());
    let expand = EXPAND_DIRS.with(|dirs| std::mem::take(&mut *dirs.borrow_mut()));
    let mut h = harness_wide(app, width);
    // 最初に描くときにエクスプローラーの根が決まり、エディタのタブが閉じるので、そのあとで開く。
    h.step();
    let app = h.state_mut();
    let root = app.agent().workspace.clone().unwrap();
    for dir in expand {
        app.explorer.expand_for_test(&root.join(dir));
    }
    if let Some(file) = file {
        app.editor.open(&root, &root.join(file));
        app.center = WorkbenchTab::Editor;
    }
    if let Some(at) = HOVER_FILE_AT.with(std::cell::Cell::take) {
        let input = h.input_mut();
        input.hovered_files.push(egui::HoveredFile {
            path: Some(root.join("README.md")),
            ..Default::default()
        });
        input.events.push(egui::Event::PointerMoved(at));
    }
    shoot(&mut h, name);
}

thread_local! {
    /// 最初に描いたあとでエディタに開くファイル（作業フォルダからの相対パス）。
    static OPEN_FILE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// 最初に描いたあとでエクスプローラーで開くフォルダ（作業フォルダからの相対パス）。
    static EXPAND_DIRS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// 最初に描いたあとで、Finder からファイルをドラッグしている形にする位置（エディタの上なら紫の線で囲む）。
    static HOVER_FILE_AT: std::cell::Cell<Option<egui::Pos2>> = const { std::cell::Cell::new(None) };
}

/// ブランチで変えたファイルの印を見せる、作業ツリーの git の状態（tax.ts は基点から行を変え・足し・消した）。
fn git_marks_sample(app: &mut TanacodeApp, root: &std::path::Path) {
    use crate::git::{BranchFile, ChangeKind, StatusEntry};
    const TAX_BASE: &str = "export const TAX_RATE = 0.1;\n\n// 端数は切り捨てる\nexport function withTax(price: number): number {\n  return Math.floor(price * (1 + TAX_RATE));\n}\n";
    const TAX_NOW: &str = "export const TAX_RATE = 0.08;\n\nexport function withTax(price: number): number {\n  return Math.round(price * (1 + TAX_RATE));\n}\n\nexport const taxOf = (price: number): number => withTax(price) - price;\n";
    std::fs::write(root.join("src/tax.ts"), TAX_NOW).unwrap();
    std::fs::write(
        root.join("src/discount.ts"),
        "export const DISCOUNT = 0.1;\n",
    )
    .unwrap();
    let entry = |path: &str, index: char, worktree: char| StatusEntry {
        path: path.to_owned(),
        from: None,
        index,
        worktree,
    };
    let branch = |path: &str, kind: ChangeKind| BranchFile {
        path: path.to_owned(),
        kind,
        added: 0,
        removed: 0,
        binary: false,
    };
    app.git_marks = crate::git_marks::GitMarks::fixed_for_test(
        root,
        &[
            entry("src/tax.ts", ' ', 'M'),
            entry("src/discount.ts", '?', '?'),
            entry("README.md", 'M', ' '),
        ],
        &[
            branch("src/tax.ts", ChangeKind::Modified),
            branch("src/discount.ts", ChangeKind::Added),
        ],
        &[("src/tax.ts", TAX_BASE)],
    );
    EXPAND_DIRS.with(|dirs| dirs.borrow_mut().push("src".to_owned()));
}

/// 以前のバージョンが coder の作業（`src/tax.ts` のスレッド）に残した記録のカード。すぐ通した物（畳まれる）・マスターが
/// 通した物と答えた質問（`WARN`）・断った物・人に回した物を 1 枚に並べる。
fn master_log(app: &mut TanacodeApp) {
    use crate::card::{Card, CardKind, LogEntry, LogKind, LogOutcome, PassedClass, SafeClass};
    let coder = index_of(app, "coder");
    let root_post = post_id(app, "`src/tax.ts` を直しました");
    let entry = |kind, target: &str, outcome, reason: Option<&str>| LogEntry {
        at: store::now_secs(),
        kind,
        target: target.to_owned(),
        outcome,
        reason: reason.map(str::to_owned),
    };
    let passed = |class| LogOutcome::Passed(Some(PassedClass::Known(class)));
    let (command, file) = (LogKind::Command, LogKind::File);
    let entries = vec![
        entry(file, "src/tax.ts", passed(SafeClass::Edit), None),
        entry(file, "src/settings.ts", passed(SafeClass::Edit), None),
        entry(command, "npm test", passed(SafeClass::Check), None),
        entry(
            command,
            "git push origin tanacode/coder",
            LogOutcome::Allowed,
            Some("作業ブランチへの push で、main には触れない"),
        ),
        entry(
            command,
            "rm -rf node_modules dist",
            LogOutcome::Denied,
            Some("node_modules は消さずに npm ci で入れ直してください"),
        ),
        entry(
            command,
            "curl -X POST https://api.example.com/deploy",
            LogOutcome::AskedHuman,
            Some("本番へのデプロイなので、あなたが決めてください"),
        ),
        entry(
            file,
            ".env",
            LogOutcome::Fallback(crate::master_ask::Fallback::TimedOut),
            None,
        ),
        entry(
            LogKind::Question,
            "税込みの金額の端数は、どう扱いますか？",
            LogOutcome::Answered("切り捨て".to_owned()),
            Some("今の請求書の画面と同じにそろえる"),
        ),
    ];
    let member = app.core.agents[coder].key.clone();
    let card = Card {
        to_master: false,
        agent: member.clone(),
        label: "coder".to_owned(),
        origin: None,
        kind: CardKind::MasterLog { member, entries },
        answered: None,
    };
    let master = Member::Agent(app.core.channels[0].master.clone());
    let text = "@coder の確認と質問にチャンネルマスターが回答しました".to_owned();
    app.core.channels[0].post_card(master, text, Some(root_post), vec![], card);
}

/// 典型的な依頼 1 件のスレッド（`tests::typical_request`）。
#[test]
#[ignore]
fn screenshots_typical_request() {
    for (name, height) in [("typical-900", HEIGHT), ("typical-tall", 2100.0)] {
        if !wanted(name) {
            continue;
        }
        // git のフォルダだと、招いたエージェントが worktree の用意を待って動き出さないので、ただのフォルダにする。
        let dir = tempfile::tempdir().unwrap();
        let (mut app, thread) = super::tests::typical_request(dir.path(), true, |app, _| {
            for (index, icon) in [1, 5, 3].into_iter().enumerate() {
                app.core.agents[index].icon = Some(Avatar::Template(icon));
            }
            app.select_channel(0);
        });
        app.core.notices.clear();
        app.open_thread(thread);
        side(&mut app, WorkbenchTab::Overview);
        let mut h = harness_wide(app, WIDTH);
        h.set_size(egui::vec2(WIDTH, height));
        shoot(&mut h, name);
    }
}

/// 作業の切れ目で届く依頼: 待っている・渡している（× を押せない）・届いた（会話に出る）・届いたか分からないと、スレッドの行。
#[test]
#[ignore]
fn screenshots_steer() {
    use crate::steer::{News, Place};
    fn scene(app: &mut TanacodeApp) -> usize {
        let queued = ["端数は切り捨てにして", "終わったら README の説明も直して"];
        let coder = coder_conversation(app);
        app.core.agents[coder].pending_permission = None;
        app.core.agents[coder].steer_place = Some(Place::Conversation);
        // 途中で届けられる接続で作業している形にする。
        app.core.agents[coder].steer_on = Some((
            "example".to_owned(),
            ProviderKind::Compatible,
            "example-model".to_owned(),
        ));
        for text in queued {
            app.agent_view_mut(coder).input = text.to_owned();
            app.send(0.0);
        }
        coder
    }
    fn hand_over(app: &mut TanacodeApp, coder: usize) {
        let (answer, mut order) = oneshot::channel();
        app.steer_news(coder, News::Next(answer));
        assert!(order.try_recv().is_ok());
    }
    for (name, is_ja) in [("steer-waiting", true), ("steer-waiting-en", false)] {
        shoot_with(name, |app, _| {
            app.core.l = L10n::load(is_ja);
            app.update_public();
            scene(app);
        });
    }
    shoot_with("steer-handing", |app, _| {
        let coder = scene(app);
        hand_over(app, coder);
    });
    shoot_with("steer-too-long", |app, _| {
        let coder = scene(app);
        hand_over(app, coder);
        app.steer_news(coder, News::Later);
    });
    shoot_with("steer-arrived", |app, _| {
        let coder = scene(app);
        hand_over(app, coder);
        app.steer_news(coder, News::Arrived);
    });
    shoot_with("steer-unsure", |app, _| {
        let coder = scene(app);
        hand_over(app, coder);
        app.steer_news(coder, News::Unknown);
    });
    // 画像とファイルを添えた依頼: 待っている・渡している・届いた・作業の後に回した。
    let data = tempfile::tempdir().unwrap();
    let with_files = |app: &mut TanacodeApp| {
        let store = data.path().join(crate::post_image::DIR);
        std::fs::create_dir_all(&store).unwrap();
        let file = "draft-1~請求書の税率ごとの小計_2026年12月分_確認用.pdf";
        std::fs::write(store.join(file), b"%PDF-1.7\n").unwrap();
        let coder = scene(app);
        app.core.agents[coder].inbox.clear();
        app.core.post_images_dir = Some(store.clone());
        let key = ComposerKey::Agent(app.core.agents[coder].key.clone());
        let image = crate::attachment::Image {
            name: "税率の画面.png".to_owned(),
            media_type: "image/png",
            data: sample_png(96, 96, 1),
        };
        let file = crate::post_file::Copying::stored(&store, file).unwrap();
        let items = vec![Attachment::Image(image), Attachment::File(file)];
        app.attachments.insert(key, items);
        for text in [
            "この画面と請求書に合わせて",
            "終わったら README の説明も直して",
        ] {
            app.agent_view_mut(coder).input = text.to_owned();
            app.send(0.0);
        }
        coder
    };
    shoot_with("steer-files-waiting", |app, _| {
        with_files(app);
    });
    for (name, news) in [
        ("steer-files-handing", None),
        ("steer-files-arrived", Some(News::Arrived)),
        ("steer-files-later", Some(News::Later)),
    ] {
        shoot_with(name, |app, _| {
            let coder = with_files(app);
            hand_over(app, coder);
            if let Some(news) = news {
                app.steer_news(coder, news);
            }
        });
    }
    shoot_with("steer-unsure-thread", |app, _| {
        let coder = scene(app);
        let root = post_id(app, "`src/tax.ts` を直しました");
        let at = (app.core.channels[0].id.clone(), root.clone());
        let now = store::now_secs();
        app.mark_end(coder, &at, channel::WorkEnd::Unsure { at: now });
        app.select_channel(0);
        app.open_thread(root);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("steer-thread", |app, _| {
        let coder = scene(app);
        app.core.agents[coder].inbox.clear();
        let root = post_id(app, "`src/tax.ts` を直しました");
        let channel = app.core.channels[0].id.clone();
        app.core.agents[coder].origin_post = Some((channel.clone(), root.clone()));
        app.core.agents[coder].steer_place = Some(Place::Thread {
            channel,
            root: root.clone(),
        });
        let text = "@coder 端数は切り捨てにしてください。".to_owned();
        app.publish(0, Member::User, text, Some(root.clone()), 0.0);
        app.select_channel(0);
        app.open_thread(root);
        side(app, WorkbenchTab::Overview);
    });
}

/// スレッドの依頼で作業中・停止を待っている・順番待ちの行。`-en` は英語。
#[test]
#[ignore]
fn screenshots_thread_work() {
    for (name, is_ja) in [("thread-work", true), ("thread-work-en", false)] {
        shoot_with(name, |app, _| {
            app.core.l = L10n::load(is_ja);
            app.update_public();
            let root_post = post_id(app, "`src/tax.ts` を直しました");
            let at = (app.core.channels[0].id.clone(), root_post.clone());
            for (name, stops) in [("coder", false), ("reviewer", true)] {
                let index = index_of(app, name);
                let agent = &mut app.core.agents[index];
                let (cancel, _) = runtime::cancel_pair();
                if stops {
                    cancel.cancel();
                }
                agent.busy = true;
                agent.cancel = Some(cancel);
                agent.origin_post = Some(at.clone());
            }
            let designer = index_of(app, "designer");
            app.core.agents[designer].busy = true;
            let text = "@designer 見本の PDF も更新してください。".to_owned();
            app.publish(0, Member::User, text, Some(root_post.clone()), 0.0);
            app.open_thread(root_post);
            side(app, WorkbenchTab::Overview);
        });
    }
}

/// チャンネルで頼んだ作業が、エラーと利用枠の上限で停止した所。
#[test]
#[ignore]
fn screenshots_failed_in_thread() {
    shoot_with("failed-in-thread", |app, _| {
        let now = store::now_secs();
        let root_post = post_id(app, "`src/tax.ts` を直しました");
        let at = (app.core.channels[0].id.clone(), root_post.clone());
        let coder = index_of(app, "coder");
        app.core.agents[coder].origin_post = Some(at.clone());
        app.core
            .fail_in_thread(coder, channel::WorkEnd::Failed { at: now });
        let reviewer = index_of(app, "reviewer");
        app.core.agents[reviewer].origin_post = Some(at);
        let end = channel::WorkEnd::UsageLimit {
            at: now,
            resume_at: Some(now + 3600),
        };
        app.core.fail_in_thread(reviewer, end);
        app.open_thread(root_post);
        side(app, WorkbenchTab::Overview);
    });
}

fn index_of(app: &TanacodeApp, name: &str) -> usize {
    app.core
        .agents
        .iter()
        .position(|agent| agent.name == name)
        .unwrap()
}

fn open_file(_app: &mut TanacodeApp, _root: &std::path::Path, path: &str) {
    OPEN_FILE.with(|file| *file.borrow_mut() = Some(path.to_owned()));
}

fn side(app: &mut TanacodeApp, tab: WorkbenchTab) {
    app.side = tab;
    app.tab = tab;
}

/// 根の投稿（本文の始まりで探す）。
fn post_id(app: &TanacodeApp, starts: &str) -> String {
    app.core.channels[0]
        .posts
        .iter()
        .find(|post| post.text.starts_with(starts))
        .unwrap()
        .id
        .clone()
}

/// coder の会話（読む・書く・差分・確認のカード・作業中）。
fn coder_conversation(app: &mut TanacodeApp) -> usize {
    let coder = index_of(app, "coder");
    let root_post = post_id(app, "`src/tax.ts` を直しました");
    app.select_agent(coder);
    let label = "Claude Code · claude-sonnet-5-5".to_owned();
    let core = &mut *app.core;
    let agent = &mut core.agents[coder];
    agent.items.push(ChatItem::Mention {
        header: "#invoice で @master から".to_owned(),
        text: "@coder `src/tax.ts` を、決め打ちの 8% から設定で変えられるようにしてください。"
            .to_owned(),
        post: Some((core.channels[0].id.clone(), root_post)),
    });
    agent.busy = true;
    agent.run_started = Some(0.0);
    agent.current_label = label.clone();
    let (answer, _answered) = oneshot::channel();
    let events = [
        UiEvent::Delta("今の税率の読み方を確かめます。".to_owned()),
        UiEvent::ToolStarted {
            id: "1".to_owned(),
            name: "read_workspace_file".to_owned(),
            kind: ToolKind::Read,
            summary: "src/tax.ts".to_owned(),
            file: Some("src/tax.ts".to_owned()),
            arguments: Default::default(),
        },
        UiEvent::ToolFinished {
            id: "1".to_owned(),
            output: "export const TAX_RATE = 0.08;".to_owned(),
            is_error: false,
            patch: None,
        },
        UiEvent::ToolStarted {
            id: "2".to_owned(),
            name: "search_workspace".to_owned(),
            kind: ToolKind::Search,
            summary: "TAX_RATE".to_owned(),
            file: None,
            arguments: Default::default(),
        },
        UiEvent::ToolFinished {
            id: "2".to_owned(),
            output: "src/tax.ts:1\nsrc/invoice.ts:1".to_owned(),
            is_error: false,
            patch: None,
        },
        UiEvent::ToolStarted {
            id: "3".to_owned(),
            name: "write_workspace_file".to_owned(),
            kind: ToolKind::Edit,
            summary: "src/settings.ts".to_owned(),
            file: Some("src/settings.ts".to_owned()),
            arguments: Default::default(),
        },
        UiEvent::ToolFinished {
            id: "3".to_owned(),
            output: "書きました".to_owned(),
            is_error: false,
            patch: None,
        },
        UiEvent::Delta(
            "`TAX_RATE` は `src/tax.ts` だけで使われています。`src/settings.ts` に税率を置き、`withTax` を直します。".to_owned(),
        ),
        UiEvent::ToolStarted {
            id: "4".to_owned(),
            name: "edit_workspace_file".to_owned(),
            kind: ToolKind::Edit,
            summary: "src/tax.ts".to_owned(),
            file: Some("src/tax.ts".to_owned()),
            arguments: Default::default(),
        },
        UiEvent::ToolFinished {
            id: "4".to_owned(),
            output: "書き換えました".to_owned(),
            is_error: false,
            patch: None,
        },
        UiEvent::Delta(
            "CI でも税率のテストを回すよう、`.github/workflows/ci.yml` に足します。".to_owned(),
        ),
        // 作業フォルダの中のふつうのファイルは 1 段目の表ですぐ通るので、人に出るのは CI の設定（機微なパス）のような物。
        UiEvent::ToolStarted {
            id: "5".to_owned(),
            name: "edit_workspace_file".to_owned(),
            kind: ToolKind::Edit,
            summary: ".github/workflows/ci.yml".to_owned(),
            file: Some(".github/workflows/ci.yml".to_owned()),
            arguments: Default::default(),
        },
        UiEvent::Permission(PermissionRequest {
            late: None,
            master_note: None,
            route: crate::delegation::Route::AskMaster(crate::delegation::Risk::SensitivePath(
                crate::delegation::SensitivePath::CiConfig,
            )),
            agent: label,
            description: None,
            detail: PermissionDetail::Edit {
                path: ".github/workflows/ci.yml".to_owned(),
                old: "      - run: npm run lint".to_owned(),
                new: "      - run: npm run lint\n      - run: npm test -- src/tax.test.ts".to_owned(),
                occurrences: 1,
            },
            skill_call: None,
            answer,
        }),
    ];
    for event in events {
        app.core.agents[coder].tx.send(event).unwrap();
    }
    app.handle_events(0.0);
    // 最初のツールのまとまりを開いておく。
    let agent = &mut app.core.agents[coder];
    let view = app.agent_views.of_mut(&agent.key);
    if let Some(at) = agent
        .items
        .iter()
        .position(|item| matches!(item, ChatItem::Tools(_)))
    {
        view.open_groups.insert(at);
    }
    std::mem::forget(_answered);
    coder
}

/// 架空の画像（色の帯の PNG）。`hue` で色を変える。
fn sample_png(width: u32, height: u32, hue: u8) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        let t = (x + y) as f32 / (width + height) as f32;
        let shade = |base: u8| (f32::from(base) * (0.45 + 0.55 * t)) as u8;
        match hue % 3 {
            0 => image::Rgb([shade(0x6a), shade(0x8c), shade(0xd8)]),
            1 => image::Rgb([shade(0xd8), shade(0x8a), shade(0x5a)]),
            _ => image::Rgb([shade(0x7a), shade(0xc0), shade(0x8e)]),
        }
    });
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

/// 画像を 4 枚添えた投稿と、英語の投稿（翻訳の操作が出る）を足します。画像は作業フォルダの外に置く。
fn image_posts(app: &mut TanacodeApp, root: &std::path::Path) {
    let dir = root.parent().unwrap().join("post_images");
    std::fs::create_dir_all(&dir).unwrap();
    let names: Vec<String> = (0..4)
        .map(|index| {
            let name = format!("sample-{}.png", index + 1);
            let (width, height) = if index == 0 { (640, 400) } else { (400, 400) };
            std::fs::write(dir.join(&name), sample_png(width, height, index as u8)).unwrap();
            name
        })
        .collect();
    app.core.post_images_dir = Some(dir);
    let designer = index_of(app, "designer");
    let reviewer = index_of(app, "reviewer");
    let designer = Member::Agent(app.core.agents[designer].key.clone());
    let reviewer = Member::Agent(app.core.agents[reviewer].key.clone());
    let t = now();
    let channel = &mut app.core.channels[0];
    channel.post(
        designer,
        "PDF の見本を 4 枚書き出しました。税率ごとの小計の行を見てください。".to_owned(),
        None,
        vec![],
    );
    let post = channel.posts.last_mut().unwrap();
    post.images = names;
    post.created_at = t - 30;
    channel.post(
        reviewer,
        "The rounding looks right now. I left one note about the PDF footer.".to_owned(),
        None,
        vec![],
    );
    channel.posts.last_mut().unwrap().created_at = t - 10;
}

/// エージェントが投稿に付けたファイルの場面: 画像・動画・レポートと、見つからないファイル。`thread` ならスレッドの中に投稿する。
fn post_files_scene(app: &mut TanacodeApp, root: &std::path::Path, thread: bool) {
    let write = |name: &str, data: &[u8]| {
        let path = root.join("out").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();
        path
    };
    let mut movie = b"\0\0\0\x18ftypmp42".to_vec();
    movie.resize(3_400_000, 0);
    let files = vec![
        write("請求書の画面.png", &sample_png(640, 400, 0)),
        write("税率を変えて PDF に書き出すまでの操作.mp4", &movie),
        write("税率の確認.md", "# 税率の確認\n\n問題なし\n".as_bytes()),
        root.join("out/以前の結果.csv"),
    ];
    let t = now();
    let coder = Member::Agent(app.core.agents[index_of(app, "coder")].key.clone());
    let parent = thread.then(|| post_id(app, "`src/tax.ts` を直しました"));
    if let Some(parent) = &parent {
        app.open_thread(parent.clone());
    }
    let text = "税率ごとの小計を直しました。画面と操作の動画、確認の結果を付けます。";
    let channel = &mut app.core.channels[0];
    channel.post(coder, text.to_owned(), parent, vec![]);
    let post = channel.posts.last_mut().unwrap();
    post.files = files;
    post.created_at = t - 10;
}

/// 投稿に付いたファイルのカード（チャンネルと、スレッドの狭い列）。
#[test]
#[ignore]
fn screenshots_post_files() {
    for (name, thread, ja) in [
        ("17a-post-files", false, true),
        ("17b-post-files-thread", true, true),
        ("17c-post-files-thread-en", true, false),
    ] {
        shoot_with(name, |app, root| {
            app.core.l = L10n::load(ja);
            app.update_public();
            post_files_scene(app, root, thread);
        });
    }
}

/// 引用返信の場面: 質問の投稿に、引用して返した投稿を足し、次の返信の札を欄に付ける。`thread` なら、同じことをスレッドの
/// 中でする。返すのは、引用した投稿の ID。
fn quote_scene(app: &mut TanacodeApp, thread: bool) -> String {
    let t = now();
    let coder = Member::Agent(app.core.agents[index_of(app, "coder")].key.clone());
    let root = thread.then(|| post_id(app, "`src/tax.ts` を直しました"));
    let channel = &mut app.core.channels[0];
    let asked = "丸めは税率ごとに合計してから 1 回だけ行う形にしました。明細ごとに丸める形にも変えられます。どちらがよいですか？";
    let source = channel.post(coder.clone(), asked.to_owned(), root.clone(), vec![]);
    channel.posts.last_mut().unwrap().created_at = t - 50;
    let quote = PostQuote::whole(source.clone());
    channel.post_quoting(
        Member::User,
        "@coder 税率ごとに 1 回でお願いします。".to_owned(),
        root.clone(),
        vec![coder],
        Some(quote.clone()),
    );
    channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
    let key = match &root {
        Some(root) => ComposerKey::Thread(root.clone()),
        None => ComposerKey::Channel(channel.id.clone()),
    };
    app.quotes.insert(key, quote);
    let next = "@coder テストも足してください。".to_owned();
    match root {
        Some(root) => {
            app.open_thread(root);
            app.thread_input = next;
        }
        None => app.channel_input = next,
    }
    side(app, WorkbenchTab::Overview);
    source
}

/// 引用返信: 乗せたときの帯・札・箱、スレッドの狭い列、元を消したとき、英語、右クリックのメニュー。
#[test]
#[ignore]
fn screenshots_quote() {
    let hover = |h: &mut Harness<'static, TanacodeApp>| {
        let body = "丸めは税率ごとに合計してから 1 回だけ行う形にしました。明細ごとに丸める形にも変えられます。どちらがよいですか？";
        h.query_all_by_value(body).next().unwrap().hover();
        h.step();
        h.step();
    };
    shoot_acting(
        "13a-quote-channel",
        |app, _| {
            quote_scene(app, false);
        },
        hover,
    );
    shoot_with("13b-quote-thread", |app, _| {
        quote_scene(app, true);
    });
    shoot_with_width("13c-quote-thread-1100", 1100.0, |app, _| {
        quote_scene(app, true);
    });
    shoot_with("13d-quote-deleted", |app, _| {
        let source = quote_scene(app, false);
        let key = app.core.agents[index_of(app, "coder")].key.clone();
        app.core.channels[0]
            .delete(&source, &Member::Agent(key))
            .unwrap();
    });
    shoot_with_width("13e-quote-thread-1100-en", 1100.0, |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        quote_scene(app, true);
    });
    shoot_with("13f-quote-channel-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        quote_scene(app, false);
    });
    shoot_acting(
        "13g-quote-menu",
        |app, _| {
            quote_scene(app, false);
        },
        |h| {
            let body = "メモ: 軽減税率は来週。";
            h.query_all_by_value(body).next().unwrap().hover();
            h.step();
            h.step();
            h.query_all_by_value(body).next().unwrap().click_secondary();
        },
    );
    // 飛んで着いた投稿が光っている所。
    shoot_acting(
        "13h-quote-flash",
        |app, _| {
            quote_scene(app, false);
        },
        |h| {
            let app = h.state_mut();
            let post = post_id(app, "丸めは税率ごとに");
            // 写すまでの間も光っているよう、着いた時刻を先にする。
            app.flash = Some((post, 1.0e6));
        },
    );
    // 自分宛ての行（薄い黄）の中の箱を、コード（オレンジ）と並べる。i は 260 の列（スレッドを開いたチャンネルの側）。
    let marks = |app: &mut TanacodeApp| {
        let source = quote_scene(app, false);
        let coder = Member::Agent(app.core.agents[index_of(app, "coder")].key.clone());
        app.core.channels[0].post_quoting(
            coder,
            "@tanaka 丸めは `Math.floor` の 1 回だけにしました。".to_owned(),
            None,
            vec![Member::User],
            Some(PostQuote::whole(source)),
        );
    };
    shoot_with("13i-quote-narrow-channel", |app, _| {
        marks(app);
        let root = post_id(app, "`src/tax.ts` を直しました");
        app.open_thread(root);
    });
    shoot_with("13j-quote-marks", |app, _| marks(app));
    // 箱の書き出しの中のパスは字のまま（箱を押すと元の投稿へ飛ぶ）、本文の中のパスは紫。
    shoot_with("13k-quote-paths", |app, _| {
        let key = |app: &TanacodeApp, name| {
            Member::Agent(app.core.agents[index_of(app, name)].key.clone())
        };
        let (coder, reviewer) = (key(app, "coder"), key(app, "reviewer"));
        let channel = &mut app.core.channels[0];
        let source = channel.post(
            coder,
            "`src/tax.ts` の丸めを src/invoice.ts:9 に移しました。".to_owned(),
            None,
            vec![],
        );
        channel.post_quoting(
            reviewer,
            "見ました。src/invoice.ts:9 は `src/main.ts` からも呼ばれています。".to_owned(),
            None,
            vec![],
            Some(PostQuote::whole(source)),
        );
        side(app, WorkbenchTab::Overview);
    });
}

/// 一部だけを引用した投稿と札のある場面（`quote_scene` の引用を、選んだ所だけに替える）。`lost` なら、元を直してその字が無い。
fn part_scene(app: &mut TanacodeApp, thread: bool, lost: bool) {
    let source = quote_scene(app, thread);
    let coder = Member::Agent(app.core.agents[index_of(app, "coder")].key.clone());
    let channel = &mut app.core.channels[0];
    let text = channel.find_any(&source).unwrap().text.clone();
    let part = Part::find(
        &crate::part::shown(&text, false),
        "明細ごとに丸める形にも変えられます。",
    );
    assert!(part.is_some());
    let quote = PostQuote { post: source, part };
    channel.posts.last_mut().unwrap().quote = Some(quote.clone());
    if lost {
        let text = "丸めは税率ごとに 1 回だけにしました。".to_owned();
        channel.edit(&quote.post, &coder, text).unwrap();
    }
    for kept in app.quotes.values_mut() {
        *kept = quote.clone();
    }
}

/// 一部だけの引用: 選んだところと帯・札・箱、元を直して無くなったとき、狭い列、右クリックのメニュー、1 対 1、英語。
#[test]
#[ignore]
fn screenshots_part_quote() {
    // `text` の初めの行の `from` から `to` までを、ドラッグで選ぶ。
    let select = |h: &mut Harness<'static, TanacodeApp>, text: &str, from: f32, to: f32| {
        let rect = h.query_all_by_value(text).next().unwrap().rect();
        let at = |x: f32| egui::pos2(rect.left() + x, rect.top() + 10.0);
        h.hover_at(at(from));
        h.step();
        h.drag_at(at(from));
        h.step();
        for step in 1..=4 {
            h.hover_at(at(from + (to - from) * step as f32 / 4.0));
            h.step();
        }
        h.drop_at(at(to));
        h.step();
        // 離したあと、選んだ字の上に戻す（帯を出す）。
        let middle = at((from + to) / 2.0);
        h.hover_at(middle);
        h.step();
        h.step();
        middle
    };
    let body = "丸めは税率ごとに合計してから 1 回だけ行う形にしました。明細ごとに丸める形にも変えられます。どちらがよいですか？";
    for (ja, suffix) in [(true, ""), (false, "-en")] {
        let scene = move |app: &mut TanacodeApp, thread, lost| {
            app.core.l = L10n::load(ja);
            app.update_public();
            part_scene(app, thread, lost);
        };
        shoot_acting(
            &format!("15a-part-quote{suffix}"),
            |app, _| scene(app, false, false),
            |h| {
                select(h, body, 60.0, 200.0);
            },
        );
        shoot_acting(
            &format!("15b-part-quote-menu{suffix}"),
            |app, _| scene(app, false, false),
            |h| {
                let at = select(h, body, 60.0, 200.0);
                for pressed in [true, false] {
                    h.event(egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    });
                    h.step();
                }
            },
        );
        shoot_with(&format!("15c-part-quote-lost{suffix}"), |app, _| {
            scene(app, false, true);
        });
        shoot_with_width(
            &format!("15d-part-quote-thread-1100{suffix}"),
            1100.0,
            |app, _| scene(app, true, false),
        );
        shoot_with_width(
            &format!("15e-part-quote-lost-1100{suffix}"),
            1100.0,
            |app, _| scene(app, true, true),
        );
        shoot_with(&format!("15f-part-quote-narrow{suffix}"), |app, _| {
            scene(app, false, false);
            let root = post_id(app, "`src/tax.ts` を直しました");
            app.open_thread(root);
        });
        shoot_acting(
            &format!("15g-part-quote-direct{suffix}"),
            |app, _| {
                app.core.l = L10n::load(ja);
                app.update_public();
                let coder = direct_quote_scene(app, false);
                let part = Part::find(&crate::part::shown(DIRECT_REPLY, false), "税率ごと");
                assert!(part.is_some());
                let marks = &mut app.core.agents[coder].item_marks;
                for mark in marks.values_mut().filter(|mark| mark.quote.is_some()) {
                    mark.part = part;
                }
                for kept in app.quotes.values_mut() {
                    kept.part = part;
                }
            },
            |h| {
                select(h, DIRECT_REPLY, 20.0, 160.0);
            },
        );
    }
}

/// 投稿に乗せて出る帯と、その下の押せる字: 名前の付いた投稿・続けて書いた投稿・引用の箱の付いた投稿・コードで始まる投稿を、
/// チャンネルのふつうの幅（520）と、スレッドの狭い列（260 と 350）で撮る（1 枚が 1 つの投稿に乗せた形）。
#[test]
#[ignore]
fn screenshots_post_bar() {
    // 名前と、投稿の本文（どれも @coder が続けて書く）。
    let posts = [
        (
            "named",
            "直したのは src/tax.ts:3 と `src/invoice.ts:9` です。確認は @reviewer に頼みました。",
        ),
        ("link", "呼び出し側の直しは、ここだけです src/invoice.ts:9"),
        ("short", "税率は src/tax.ts:3"),
        ("quote", "引用の返事です。src/tax.ts:3 を見てください。"),
        ("code", "```sh\nnpm test\n```"),
    ];
    // 場面の名前・会話の列を広げる幅・列の左右の端・スレッドか。
    let left = tokens::COL_LEFT;
    for (scene, widen, (from, to), thread) in [
        ("channel-520", 0.0, (left, left + 520.0), false),
        ("thread-260", 0.0, (left + 260.0, left + 520.0), true),
        ("thread-350", 180.0, (left + 350.0, left + 700.0), true),
    ] {
        if !wanted(&format!("post-bar-{scene}")) {
            continue;
        }
        let (_dir, root) = sample_workspace();
        let mut app = sample_app(&root);
        let coder = Member::Agent(app.core.agents[index_of(&app, "coder")].key.clone());
        let parent = thread.then(|| post_id(&app, "`src/tax.ts` を直しました"));
        let source = post_id(&app, "`src/tax.ts` を直しました");
        let ids: Vec<String> = posts
            .iter()
            .map(|(name, body)| {
                let quote = (*name == "quote").then(|| PostQuote::whole(source.clone()));
                let channel = &mut app.core.channels[0];
                channel.post_quoting(
                    coder.clone(),
                    (*body).to_owned(),
                    parent.clone(),
                    vec![],
                    quote,
                )
            })
            .collect();
        let channel = &mut app.core.channels[0];
        channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
        if let Some(parent) = parent {
            app.open_thread(parent);
        }
        let mut h = harness(app);
        h.run_steps(5);
        // 会話の列の右の端を引いて広げ、スレッドの左の端（いちばん狭い 320 で開いている）を 350 まで引く。
        let edges = [(520.0, widen), (380.0, from - left - 380.0)];
        for (edge, by) in edges.into_iter().filter(|_| widen > 0.0) {
            let edge = egui::pos2(left + edge, 300.0);
            h.hover_at(edge);
            h.step();
            for (at, pressed) in [(edge, true), (edge + egui::vec2(by, 0.0), false)] {
                h.event(egui::Event::PointerMoved(at));
                h.step();
                h.event(egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                h.step();
            }
        }
        // 乗せた形を、上から順に 1 枚に並べる。
        let mut sheet = image::RgbaImage::new(((to - from) * 2.0) as u32, posts.len() as u32 * 410);
        for (row, ((name, _), id)) in posts.iter().zip(&ids).enumerate() {
            // 名前の行か本文の頭の少し左（アバターの列）に乗せる。
            let head = {
                let app = h.state();
                let post = app.core.channels[0].find(id).unwrap();
                let body: String = post.text.chars().filter(|c| *c != '`').collect();
                let body = if *name == "code" {
                    "npm test"
                } else {
                    body.as_str()
                };
                let nodes = h.query_all_by_value(body);
                let mut rects = nodes.map(|node| node.rect());
                rects.rfind(|rect| rect.left() > from).unwrap()
            };
            h.hover_at(egui::pos2(from + tokens::SP_24, head.top() + 4.0));
            h.run_steps(20);
            std::thread::sleep(std::time::Duration::from_millis(60));
            h.run_steps(3);
            let image = h.render().expect("描けません");
            let area =
                [from, head.top() - 90.0, to - from, 200.0].map(|at| (at.max(0.0) * 2.0) as u32);
            let part = image::imageops::crop_imm(&image, area[0], area[1], area[2], area[3]);
            image::imageops::replace(&mut sheet, &part.to_image(), 0, row as i64 * 410);
        }
        let path = out_dir().join(format!("post-bar-{scene}.png"));
        sheet.save(path).unwrap();
        if thread {
            continue;
        }
        // 帯のボタンの様子: 乗せた（ツールチップ）・押している・「…」のメニューを開いた。
        let mut sheet = image::RgbaImage::new(1040, 3 * 410);
        let center = |h: &Harness<'static, TanacodeApp>, key: &str| {
            let label = h.state().core.l.t(key);
            h.query_all_by_label(&label).next().unwrap().rect().center()
        };
        let button = |h: &mut Harness<'static, TanacodeApp>, pos, pressed| {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            // 長く押したままにすると、クリックと数えられず、押した地も消える。
            h.run_steps(1);
        };
        let quote = center(&h, "quote_reply");
        for row in 0..3 {
            match row {
                0 => {
                    h.hover_at(quote);
                    h.run_steps(20);
                }
                1 => button(&mut h, quote, true),
                _ => {
                    let more = center(&h, "more_actions");
                    // 引用を押したことにしないよう、外で離す。
                    h.hover_at(more);
                    button(&mut h, more, false);
                    button(&mut h, more, true);
                    button(&mut h, more, false);
                    h.run_steps(20);
                }
            }
            let image = h.render().expect("描けません");
            let area = [from, quote.y - 60.0].map(|at| (at * 2.0) as u32);
            let part = image::imageops::crop_imm(&image, area[0], area[1], 1040, 400);
            image::imageops::replace(&mut sheet, &part.to_image(), 0, row * 410);
        }
        sheet.save(out_dir().join("post-bar-states.png")).unwrap();
    }
}

/// 表の中のリンク: チャンネル（520）・スレッド（260。表は横に送れる）・1 対 1 で、表の中のパスに乗せた所。表の外の同じリンクを
/// 上に並べて、色を比べる。
#[test]
#[ignore]
fn screenshots_table_links() {
    let text = "直したのは src/tax.ts:3 と `src/invoice.ts` です（https://example.com/tax）。\n\n| 場所 src/main.ts | 中身 | 参照 |\n|---|:-:|--:|\n| src/tax.ts:3 | 税率を設定から読む | https://example.com/tax |\n| `src/invoice.ts` | `cargo test` と @reviewer | [手順](https://example.com/b) |\n| src/none.ts | **無いファイル** | — |";
    for place in ["channel", "thread", "direct"] {
        let name = format!("table-links-{place}");
        if !wanted(&name) {
            continue;
        }
        let (_dir, root) = sample_workspace();
        let mut app = sample_app(&root);
        let coder = index_of(&app, "coder");
        if place == "direct" {
            app.select_agent(coder);
            app.core.agents[coder].items = vec![ChatItem::Assistant {
                label: "Claude Code".to_owned(),
                text: text.to_owned(),
            }]
            .into();
            app.core.agents[coder].stamp_items();
        } else {
            let author = Member::Agent(app.core.agents[coder].key.clone());
            let thread = (place == "thread").then(|| post_id(&app, "`src/tax.ts` を直しました"));
            app.core.channels[0].post(author, text.to_owned(), thread.clone(), vec![]);
            let channel = &mut app.core.channels[0];
            channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
            if let Some(thread) = thread {
                app.open_thread(thread);
            }
        }
        let mut h = harness(app);
        for _ in 0..5 {
            h.run_steps(4);
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        let cell = h.query_all_by_value("src/tax.ts:3").next().unwrap().rect();
        // ツールチップが下の行を隠さないよう、出る前に写す。
        h.hover_at(cell.center());
        h.run_steps(2);
        let image = h.render().expect("描けません");
        let area = [tokens::COL_LEFT, cell.top() - 200.0, 520.0, 330.0];
        let area = area.map(|at| (at.max(0.0) * 2.0) as u32);
        let part = image::imageops::crop_imm(&image, area[0], area[1], area[2], area[3]);
        let path = out_dir().join(format!("{name}.png"));
        part.to_image().save(path).unwrap();
    }
}

/// 表の枠線と、1 行おきの地の色: 最後の列が狭い表と、横に送る表。左がチャンネル（投稿に乗せていない所）、右が 1 対 1。
#[test]
#[ignore]
fn screenshots_table_border() {
    let long = "税率は設定から読み、端数は税率ごとに合計してから 1 回だけ切り捨てる形に直した";
    let text = format!(
        "| 場所 | 中身 |\n|---|---|\n| src/main.ts | 入口 |\n| src/tax.ts | 税率 |\n| docs | 文書 |\n\n| 場所 | 中身 |\n|---|---|\n| src/invoice.ts | {long} |\n| src/tax.ts:3 | {long} |"
    );
    let mut sheet = image::RgbaImage::new(2 * 1050, 640);
    for (at, direct) in [false, true].into_iter().enumerate() {
        let (_dir, root) = sample_workspace();
        let mut app = sample_app(&root);
        let coder = index_of(&app, "coder");
        if direct {
            app.select_agent(coder);
            app.core.agents[coder].items = vec![ChatItem::Assistant {
                label: "Claude Code".to_owned(),
                text: text.clone(),
            }]
            .into();
            app.core.agents[coder].stamp_items();
        } else {
            let author = Member::Agent(app.core.agents[coder].key.clone());
            app.core.channels[0].post(author, text.clone(), None, vec![]);
            let channel = &mut app.core.channels[0];
            channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
        }
        let mut h = harness(app);
        for _ in 0..5 {
            h.run_steps(4);
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        let cell = h.query_all_by_value("src/main.ts").next().unwrap().rect();
        let image = h.render().expect("描けません");
        let area = [tokens::COL_LEFT, cell.top() - 60.0, 520.0, 320.0];
        let area = area.map(|at| (at.max(0.0) * 2.0) as u32);
        let part = image::imageops::crop_imm(&image, area[0], area[1], area[2], area[3]);
        image::imageops::replace(&mut sheet, &part.to_image(), at as i64 * 1050, 0);
    }
    sheet.save(out_dir().join("table-border.png")).unwrap();
}

/// 横に送る表の、一番下の行のリンクの下の端に乗せた所（チャンネルと、2 列の短い表を置いた 260 のスレッド）。下に、横に送らない
/// 表を並べる。
#[test]
#[ignore]
fn screenshots_table_scroll() {
    let small = "| 場所 | 中身 |\n|---|---|\n| src/main.ts | 入口 |";
    let long = "税率は設定から読み、端数は税率ごとに合計してから 1 回だけ切り捨てる形に直した";
    let wide = format!(
        "| 場所 | 中身 |\n|---|---|\n| src/invoice.ts | {long} |\n| src/tax.ts:3 | {long} |\n\n{small}"
    );
    let short = format!(
        "| 場所 | 中身 |\n|---|---|\n| src/invoice.ts:12 | 合計の丸め方 |\n| src/tax.ts:3 | 税率の読み方 |\n\n{small}"
    );
    let mut sheet = image::RgbaImage::new(2 * 1050, 500);
    for (at, (text, thread)) in [(wide, false), (short, true)].into_iter().enumerate() {
        let (_dir, root) = sample_workspace();
        let mut app = sample_app(&root);
        let author = Member::Agent(app.core.agents[index_of(&app, "coder")].key.clone());
        let thread = thread.then(|| post_id(&app, "`src/tax.ts` を直しました"));
        app.core.channels[0].post(author, text, thread.clone(), vec![]);
        let channel = &mut app.core.channels[0];
        channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
        if let Some(thread) = thread {
            app.open_thread(thread);
        }
        let mut h = harness(app);
        for _ in 0..5 {
            h.run_steps(4);
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        let cell = h.query_all_by_value("src/tax.ts:3").next().unwrap().rect();
        h.hover_at(cell.center_bottom() - egui::vec2(0.0, 3.0));
        h.run_steps(2);
        let image = h.render().expect("描けません");
        let area = [tokens::COL_LEFT, cell.top() - 120.0, 520.0, 250.0];
        let area = area.map(|at| (at.max(0.0) * 2.0) as u32);
        let part = image::imageops::crop_imm(&image, area[0], area[1], area[2], area[3]);
        image::imageops::replace(&mut sheet, &part.to_image(), at as i64 * 1050, 0);
    }
    sheet.save(out_dir().join("table-scroll.png")).unwrap();
}

/// 狭い列（スレッドを開いたチャンネルの側の 260）で「…」に畳んだ帯: 乗せた所・メニューを開いた所・そこからスタンプ選びを
/// 開いた所。
#[test]
#[ignore]
fn screenshots_post_bar_folded() {
    let (_dir, root) = sample_workspace();
    let mut app = sample_app(&root);
    let coder = Member::Agent(app.core.agents[index_of(&app, "coder")].key.clone());
    let texts = [
        "税率を直しました。",
        "変更は src/tax.ts です",
        "確認を @coder に",
    ];
    for text in texts {
        app.core.channels[0].post(coder.clone(), text.to_owned(), None, vec![]);
    }
    let channel = &mut app.core.channels[0];
    channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
    let thread = post_id(&app, "`src/tax.ts` を直しました");
    app.open_thread(thread);
    let mut h = harness(app);
    h.run_steps(5);
    std::thread::sleep(std::time::Duration::from_millis(60));
    h.run_steps(5);
    let body = h.query_all_by_value(texts[1]).next().unwrap().rect();
    h.hover_at(egui::pos2(body.left() - tokens::SP_24, body.center().y));
    h.run_steps(5);
    // 画面の高さの半分ほどを、上と下に余白を取って写す。
    let area = [tokens::COL_LEFT, body.top() - 300.0].map(|at| (at.max(0.0) * 2.0) as u32);
    let mut sheet = image::RgbaImage::new(3 * 1050, 1000);
    for part in 0..3 {
        let key = ["", "more_actions", "add_reaction"][part];
        if part > 0 {
            let label = h.state().core.l.t(key);
            // ほかの投稿のチップの横にも同じ名前のボタンがあるので、いちばん幅の広い物（メニューの行）を押す。
            let rects = h.query_all_by_label(&label).map(|node| node.rect());
            let widest = rects.max_by(|a, b| a.width().total_cmp(&b.width()));
            let at = widest.unwrap().center();
            h.hover_at(at);
            h.step();
            for pressed in [true, false] {
                h.event(egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
                h.step();
            }
            h.run_steps(10);
        }
        let image = h.render().expect("描けません");
        let crop = image::imageops::crop_imm(&image, area[0], area[1], 1040, 1000);
        image::imageops::replace(&mut sheet, &crop.to_image(), part as i64 * 1050, 0);
    }
    sheet.save(out_dir().join("post-bar-folded.png")).unwrap();
}

/// 1 対 1 の引用の場面で、引用する返事。
const DIRECT_REPLY: &str =
    "端数は税率ごとに合計してから 1 回だけ切り捨てます。明細ごとに丸める形にも変えられます。";

/// 1 対 1 の引用返信の場面: @coder の返事を引用して頼んだ発言のあと、同じ返事をもう一度引用して札を欄に付ける。`queued` なら、
/// 作業中にして、引用の付いた依頼を順番待ちに積む。返すのは @coder の位置。
fn direct_quote_scene(app: &mut TanacodeApp, queued: bool) -> usize {
    let coder = coder_conversation(app);
    let label = "Claude Code · claude-sonnet-5-5".to_owned();
    let t = now();
    let agent = &mut app.core.agents[coder];
    agent.pending_permission = None;
    agent.busy = false;
    agent.items.push(ChatItem::Assistant {
        label: label.clone(),
        text: DIRECT_REPLY.to_owned(),
    });
    let source = agent.items.len() - 1;
    agent
        .items
        .push(ChatItem::User("これで進めて。テストも足して。".to_owned()));
    agent.items.push(ChatItem::Assistant {
        label,
        text: "進めます。`src/tax.test.ts` に端数のテストを足しました。".to_owned(),
    });
    *agent.item_times = vec![t - 60; agent.items.len()];
    let id = "e-source".to_owned();
    agent.item_marks.entry(source).or_default().id = Some(id.clone());
    agent.item_marks.entry(source + 1).or_default().quote = Some(id.clone());
    let quote = PostQuote::whole(id);
    let key = ComposerKey::Agent(agent.key.clone());
    if queued {
        agent.busy = true;
        app.quotes.insert(key.clone(), quote.clone());
        app.agent_view_mut(coder).input = "明細ごとの形も、設定で選べるようにして".to_owned();
        app.send(0.0);
        app.agent_view_mut(coder).input = "終わったら README も直して".to_owned();
        app.send(0.0);
    }
    app.quotes.insert(key, quote);
    app.agent_view_mut(coder).input = "この説明を README にも書いて".to_owned();
    side(app, WorkbenchTab::Overview);
    coder
}

/// 1 対 1 の引用返信: 帯・箱・札、右クリックのメニュー、順番待ち、狭い列、元が残っていないとき、光る行、英語。
#[test]
#[ignore]
fn screenshots_direct_quote() {
    let at_reply = |h: &Harness<'static, TanacodeApp>| {
        h.query_all_by_value(DIRECT_REPLY)
            .next()
            .unwrap()
            .rect()
            .center()
    };
    shoot_acting(
        "14a-direct-quote",
        |app, _| {
            direct_quote_scene(app, false);
        },
        |h| {
            h.hover_at(at_reply(h));
            h.step();
            h.step();
        },
    );
    shoot_acting(
        "14b-direct-quote-menu",
        |app, _| {
            direct_quote_scene(app, false);
        },
        |h| {
            h.hover_at(at_reply(h));
            h.step();
            h.step();
            h.query_all_by_value(DIRECT_REPLY)
                .next()
                .unwrap()
                .click_secondary();
        },
    );
    shoot_with("14c-direct-quote-queue", |app, _| {
        direct_quote_scene(app, true);
    });
    shoot_acting(
        "14d-direct-quote-narrow",
        |app, _| {
            direct_quote_scene(app, true);
        },
        |h| {
            narrow_chat(h);
            h.hover_at(at_reply(h));
            h.step();
            h.step();
        },
    );
    // すぐ上が人の発言の返事と、引用の付いた人の発言に乗せた所。
    for (name, text) in [
        ("14i-direct-quote-below-user", "進めます。"),
        ("14j-direct-quote-user", "これで進めて。"),
    ] {
        shoot_acting(
            name,
            |app, _| {
                direct_quote_scene(app, false);
            },
            |h| {
                use egui_kittest::kittest::NodeT;
                let row = h.query_all_by(|_| true).find(|node| {
                    let value = node.accesskit_node().value().unwrap_or_default();
                    value.starts_with(text)
                });
                let at = row.unwrap().rect().center();
                h.hover_at(at);
                h.step();
                h.step();
            },
        );
    }
    shoot_with("14e-direct-quote-gone", |app, _| {
        let coder = direct_quote_scene(app, false);
        for mark in app.core.agents[coder].item_marks.values_mut() {
            mark.id = None;
        }
    });
    shoot_with("14f-direct-quote-flash", |app, _| {
        let coder = direct_quote_scene(app, false);
        let at = app.core.agents[coder].items.len() - 3;
        // 写すまでの間も光っているよう、着いた時刻を先にする。
        app.agent_view_mut(coder).flash_item = Some((at, 1.0e6));
    });
    // 英語の返事には「日本語訳」のボタンが付くので、帯が隠さないかも見る。
    shoot_acting(
        "14g-direct-quote-translate",
        |app, _| {
            app.core.translations =
                crate::shared::Shared::new(crate::translate::Translations::with_runner(Some(
                    std::sync::Arc::new(|texts: &[String]| crate::translate::Outcome::Done {
                        texts: texts.to_vec(),
                    }),
                )));
            let coder = direct_quote_scene(app, false);
            app.core.agents[coder].items.push(ChatItem::Assistant {
                label: "Claude Code · claude-sonnet-5-5".to_owned(),
                text: "The rounding now happens once per tax rate, after the subtotal.".to_owned(),
            });
        },
        |h| {
            let text = "The rounding now happens once per tax rate, after the subtotal.";
            let at = h.query_all_by_value(text).next().unwrap().rect().center();
            h.hover_at(at);
            h.step();
            h.step();
        },
    );
    shoot_with("14h-direct-quote-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        direct_quote_scene(app, true);
    });
}

/// 予約した投稿（チャンネルに 1 件・スレッドに 1 件）。
fn scheduled_posts(app: &mut TanacodeApp) {
    let t = now();
    let channel = app.core.channels[0].id.clone();
    let thread = post_id(app, "`src/tax.ts` を直しました");
    app.core
        .scheduled
        .add_post(
            &channel,
            None,
            "@coder 朝のうちに軽減税率の続きをお願いします。",
            &[],
            t + 9 * 3600,
            t,
        )
        .unwrap();
    app.core
        .scheduled
        .add_post(
            &channel,
            Some(&thread),
            "テストが通ったらマージしてください。",
            &[],
            t + 2 * 3600,
            t,
        )
        .unwrap();
}

/// `pos` を押します。
fn press(h: &mut Harness<'static, TanacodeApp>, pos: egui::Pos2) {
    h.hover_at(pos);
    h.step();
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
}

/// エージェントの会話の入力欄の上に、許可と、選択肢が 4 つの質問を重ねます。
fn permission_and_question(app: &mut TanacodeApp, _root: &std::path::Path) {
    let coder = coder_conversation(app);
    let agent = &mut app.core.agents[coder];
    assert!(agent.pending_permission.is_some());
    let option = |label: &str, description: &str| question::Choice {
        label: label.to_owned(),
        description: description.to_owned(),
        preview: None,
    };
    let question = question::Question {
        question: "税込みの金額の端数は、どう扱いますか？".to_owned(),
        header: "端数".to_owned(),
        multi_select: true,
        options: vec![
            option("切り捨て", "いちばん多い形"),
            option("四捨五入", "0.5 円から上げる"),
            option("切り上げ", "損をしない形"),
            option("そのまま", "小数のまま持つ"),
        ],
    };
    agent.pending_question = Some(Arc::new(crate::core::PendingQuestion {
        number: 1,
        note: None,
        request: question::Asked {
            agent: "Claude Code · claude-sonnet-5-5".to_owned(),
            questions: vec![question],
        },
        origin: None,
        card: None,
    }));
}

/// 画面を組み、`prepare` で開くものを決め、何フレームか描いてから `act` で押したり打ったりして撮ります。
fn shoot_acting(
    name: &str,
    prepare: impl FnOnce(&mut TanacodeApp, &std::path::Path),
    act: impl FnOnce(&mut Harness<'static, TanacodeApp>),
) {
    if !wanted(name) {
        return;
    }
    let (_dir, root) = sample_workspace();
    let mut app = sample_app(&root);
    prepare(&mut app, &root);
    let mut h = harness(app);
    for _ in 0..3 {
        h.step();
    }
    act(&mut h);
    shoot(&mut h, name);
}

#[test]
#[ignore]
fn screenshots() {
    shoot_with("02-channel", |app, root| {
        side(app, WorkbenchTab::Overview);
        open_file(app, root, "README.md");
    });
    // 概要の「覚えておくこと」の見出しの ＋ を押して、追加の欄を開いた形。
    shoot_with("02ad-overview-adding", |app, root| {
        side(app, WorkbenchTab::Overview);
        open_file(app, root, "README.md");
        // 別のチャンネルに移った扱いで欄が閉じないよう、このチャンネルを読み込み済みにしておく（中身は読み直す）。
        app.overview_view.loaded = Some((app.core.channels[0].id.clone(), u64::MAX, false));
        app.overview_view.adding = Some(channel_memo::Section::Remember);
        app.overview_view.focus_add = true;
    });
    // 古いアーカイブとして消したエージェント（名簿の @reviewer）の投稿。同じチャンネルに同じ名前の今の @reviewer が
    // いるので、消えた方の書き手の名前の横に「退出」の印（Logout）が付く。顔は名簿に残したもの。
    shoot_with("02g-channel-departed-author", |app, _| {
        let channel = app.core.channels[0].id.clone();
        app.core.archived_agents.insert(
            "gone-reviewer".to_owned(),
            ArchivedAgent {
                name: "reviewer".to_owned(),
                channel,
                icon: Some(Avatar::Template(9).id()),
                left_at: 0,
                departed: true,
                folders: Default::default(),
            },
        );
        app.core.channels[0].post(
            Member::Agent("gone-reviewer".to_owned()),
            "前の版のレビューは済んでいます（3 か月前に退出したエージェントの投稿）".to_owned(),
            None,
            vec![],
        );
    });
    shoot_with("03-thread", |app, root| {
        let root_post = post_id(app, "`src/tax.ts` を直しました");
        app.open_thread(root_post);
        side(app, WorkbenchTab::Overview);
        open_file(app, root, "README.md");
    });
    shoot_with("03b-thread-master-log", |app, root| {
        master_log(app);
        let root_post = post_id(app, "`src/tax.ts` を直しました");
        app.open_thread(root_post);
        side(app, WorkbenchTab::Overview);
        open_file(app, root, "README.md");
    });
    shoot_with("03c-thread-master-log-en", |app, root| {
        // 英語は長くなりやすいので、英語でも撮る。
        app.core.l = L10n::load(false);
        app.update_public();
        master_log(app);
        let root_post = post_id(app, "`src/tax.ts` を直しました");
        app.open_thread(root_post);
        side(app, WorkbenchTab::Overview);
        open_file(app, root, "README.md");
    });
    shoot_with("02b-channel-images", |app, root| {
        image_posts(app, root);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02c-image-viewer", |app, root| {
        image_posts(app, root);
        let post = app.core.channels[0]
            .posts
            .iter()
            .find(|post| !post.images.is_empty())
            .unwrap()
            .id
            .clone();
        app.viewing_image = Some((app.core.channels[0].id.clone(), post, 1));
    });
    shoot_with("02d-channel-scheduled-tray", |app, _| {
        scheduled_posts(app);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("04b-agent-scheduled", |app, _| {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        let key = app.core.agents[reviewer].key.clone();
        app.core.agents[reviewer].busy = true;
        app.core.agents[reviewer].run_started = Some(0.0);
        app.core.agents[reviewer].current_label = "Codex · gpt-5.5-codex".to_owned();
        app.core.agents[reviewer].items.push(ChatItem::User(
            "税率の変更をレビューしてください。".to_owned(),
        ));
        let t = now();
        // 時刻が来て、手が空くのを待っているもの（送る途中）と、まだ時刻を待っているもの。
        app.core
            .scheduled
            .add(
                &key,
                "レビューの結果を #invoice に書いてください。",
                t + 1,
                crate::scheduled::By::User,
                t,
            )
            .unwrap();
        app.core.scheduled.tick(t + 2);
        app.core
            .scheduled
            .add(
                &key,
                "PDF の見本も見てください。",
                t + 3 * 3600,
                crate::scheduled::By::User,
                t,
            )
            .unwrap();
        app.core
            .scheduled
            .add(
                &key,
                "CI の結果を見に行く",
                t + 600,
                crate::scheduled::By::Agent,
                t,
            )
            .unwrap();
        side(app, WorkbenchTab::Explorer);
    });
    shoot_with("04t-agent-background-wake", |app, _| {
        // 裏で流したテストが終わり、手の空いていたエージェントを起こした場面。終わりの知らせは本物の終わりの道
        // （`finish_for_test`）で予約に入れ、起こす依頼も本物の組み立て（`background_wake`。予約から取り出し、画面の
        // 言葉で会話に出す）で作る。依頼を始める所（`start_run`）は CLI を起動するので、写真では始めたときと同じ印
        // （作業中）だけを付ける。起こされて作業している間に次のコマンドが終わり、入力欄の上で手が空くのを待っている。
        use crate::background::JobState;
        app.core.background.set_launch_for_test("4f2a9c");
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        let key = app.core.agents[reviewer].key.clone();
        app.core.agents[reviewer].items.push(ChatItem::User(
            "テストを裏で流して、終わったら結果を見てください。".to_owned(),
        ));
        app.core.agents[reviewer].items.push(ChatItem::Assistant {
            label: "Codex · gpt-5.5-codex".to_owned(),
            text: "テストを裏で流しました。終わったら結果を見ます。".to_owned(),
        });
        let (test, _stop) = app.core.background.insert_for_test(
            &key,
            "cargo test",
            Some("テスト"),
            JobState::Running,
            "running 128 tests\ntest tax::rounds_half_up ... ok\ntest result: ok. 128 passed; 0 failed\n",
            std::time::Duration::from_secs(95),
        );
        app.core
            .background
            .finish_for_test(&test, JobState::Exited(Some(0)));
        let wake = app
            .core
            .background_wake(reviewer)
            .expect("終わった知らせが予約に入っている");
        let agent = &mut app.core.agents[reviewer];
        agent.run_item = Some(agent.items.len());
        agent.items.push(wake.item);
        agent.busy = true;
        agent.run_started = Some(0.0);
        agent.current_label = "Codex · gpt-5.5-codex".to_owned();
        let (build, _stop) = app.core.background.insert_for_test(
            &key,
            "npm run build",
            Some("本番用のビルド"),
            JobState::Running,
            "built in 41s\n",
            std::time::Duration::from_secs(41),
        );
        app.core
            .background
            .finish_for_test(&build, JobState::Exited(Some(0)));
        side(app, WorkbenchTab::Explorer);
    });
    shoot_with("04c-agent-usage-limit", |app, _| {
        // 利用枠の上限で止まり、枠が戻る時刻に再開を待っているエージェント（会話の知らせ・入力欄の上の予約・左の一覧の時計）。
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        app.core.agents[reviewer].items.push(ChatItem::User(
            "税率の変更をレビューしてください。".to_owned(),
        ));
        let t = now();
        let hit = crate::usage_limit::LimitHit {
            resets_at: Some(t + 2 * 3600),
            window: Some(crate::usage_limit::Window::FiveHour),
            message: "You've hit your limit".to_owned(),
        };
        app.core.agents[reviewer].busy = true;
        app.core.usage_limit_hit(reviewer, &hit, t);
        // 本当の画面と同じく、上限の知らせのあとにエラーの行も流す（Runtime は UsageLimit のあとに Failed を送る）。
        app.core.agents[reviewer]
            .tx
            .send(UiEvent::Failed(hit.message.clone()))
            .unwrap();
        app.handle_events(0.0);
        side(app, WorkbenchTab::Explorer);
    });
    // エクスプローラーの末尾の「Claude の設定ファイル」。読む場所は一時フォルダ（本物の ~/.claude は読まない）。
    // 管理者・ローカル・プロジェクト・ユーザーの 4 段で、開いているプロジェクトの settings.json の行を選ぶ。
    shoot_with("06q-explorer-claude-settings", |app, root| {
        let outside = root.parent().unwrap();
        let write = |path: std::path::PathBuf| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "{\n  \"permissions\": {}\n}\n").unwrap();
        };
        write(outside.join("managed/managed-settings.json"));
        write(root.join(".claude/settings.local.json"));
        write(root.join(".claude/settings.json"));
        write(outside.join("home/.claude/settings.json"));
        app.core.claude_settings_roots = crate::claude_settings::Roots {
            managed: Some(outside.join("managed")),
            config_env: None,
            home: Some(outside.join("home")),
        };
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, ".claude/settings.json");
    });
    // エクスプローラーの「フォルダの外」の 2 段。外のリポジトリ（開いて中身を出す。読んだだけ）と、リポジトリに入っていない
    // ファイル 2 つ（読んだ・書こうとして判定に断られた）。断られた行だけ、右に鍵の印が付く。場所は一時フォルダ。
    shoot_with("06r-explorer-outside-files", |app, root| {
        use crate::outside_reads::{Access, Entry, Unit};
        let outside = root.parent().unwrap().join("outside");
        std::fs::create_dir_all(outside.join("design-system/.git")).unwrap();
        std::fs::create_dir_all(outside.join("design-system/tokens")).unwrap();
        std::fs::write(outside.join("design-system/README.md"), "# tokens\n").unwrap();
        std::fs::write(outside.join("design-system/tokens/color.json"), "{}\n").unwrap();
        let index = app.current();
        app.core.agents[index].outside_files = vec![
            Entry {
                path: outside.join("design-system"),
                unit: Unit::Folder,
                access: Access::Read,
                refused: false,
            },
            Entry {
                path: outside.join("notes/tax-rules.md"),
                unit: Unit::File,
                access: Access::Read,
                refused: false,
            },
            Entry {
                path: outside.join("deploy.env"),
                unit: Unit::File,
                access: Access::Write,
                refused: true,
            },
        ];
        side(app, WorkbenchTab::Explorer);
        // 根を決めるとツリーの開き具合を空にするので、先に根を決めてから外のリポジトリを開く。
        app.explorer.set_root(Some(root));
        app.explorer.expand_for_test(&outside.join("design-system"));
    });
    shoot_with("04-agent-conversation", |app, root| {
        coder_conversation(app);
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "src/tax.ts");
    });
    // 1 対 1 の会話で、色の見分けを見る: 自分宛て（黄）・ほかの人宛て（青の地）・URL（青）・エディタで開くパス（紫）・
    // コード（オレンジ）を 1 つの返事に並べ、下に答え待ちのカード（`WARN`）を置く。
    shoot_with("04v-agent-marks", |app, root| {
        let coder = coder_conversation(app);
        let agent = &mut app.core.agents[coder];
        let last = agent
            .items
            .iter()
            .rposition(|item| matches!(item, ChatItem::Assistant { .. }))
            .unwrap();
        if let ChatItem::Assistant { text, .. } = &mut agent.items[last] {
            *text = "@tanaka 税率の直しが終わりました。src/tax.ts の `withTax` が `settings.taxRate` を読みます。端数の決まりは **@reviewer** が https://example.com/tax-rules にまとめました。"
                .to_owned();
        }
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "src/tax.ts");
    });
    // チャンネルの投稿で、同じ見分けを見る。確認のカードの付いた自分宛ての投稿に並べる。
    shoot_with("02ab-channel-marks", |app, _| {
        let post = app.core.channels[0]
            .posts
            .iter_mut()
            .find(|post| post.text.contains("テストを動かしてよいですか"))
            .unwrap();
        post.text = "@tanaka 直しが終わりました。src/tax.ts:3 の `withTax` が `settings.taxRate` を読みます。決まりは **@reviewer** が https://example.com/tax-rules にまとめました。テストを動かしてよいですか？"
            .to_owned();
        side(app, WorkbenchTab::Overview);
    });
    // ウォークスルーの吹き出し。地が `BG_SURFACE` なので、文の中のコードとメンションの地が消えないかを見る。
    // 始める道具は画面が場所を示すまで返らないので、裏で呼び、段が入ったら描き始める。
    shoot_with("06v-walkthrough", |app, root| {
        coder_conversation(app);
        side(app, WorkbenchTab::Explorer);
        let (walks, key, folder) = (
            app.core.walkthroughs.clone(),
            app.agent().key.clone(),
            root.to_path_buf(),
        );
        let agent = key.clone();
        std::thread::spawn(move || {
            let steps = serde_json::json!({"title": "税率を設定に移す", "steps": [
                {"path": "src/tax.ts", "start_line": 1, "title": "税率の読み方",
                 "body": "決め打ちの `0.08` をやめ、`withTax` が `settings.taxRate` を読む形にしました。端数の決まりは @reviewer が https://example.com/tax-rules にまとめています。\n\n- `settings` が空のときは、前と同じ `0.08` を使います。"},
                {"path": "src/tax.ts", "start_line": 2, "title": "呼ぶ側", "body": "呼ぶ側は変えていません。"}
            ]});
            tokio::runtime::Runtime::new().unwrap().block_on(walks.call(
                &agent,
                &folder,
                crate::walkthrough::START_TOOL,
                &steps,
            ));
        });
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.core.walkthroughs.get(&key).is_none() {
            assert!(
                std::time::Instant::now() < limit,
                "ウォークスルーが始まらない"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
    // ツールのカードを開いた形。中の差分と出力の面が、カードの地と見分けられるかを見る。
    shoot_with("04w-agent-tool-open", |app, _| {
        let coder = coder_conversation(app);
        let agent = &mut app.core.agents[coder];
        let view = app.agent_views.of_mut(&agent.key);
        agent.busy = false;
        agent.pending_permission = None;
        let patch = crate::diff::unified(
            "export const TAX_RATE = 0.08;\n\nexport function withTax(price: number) {\n  return price * (1 + TAX_RATE);\n}\n",
            "import { settings } from './settings';\n\nexport function withTax(price: number) {\n  return price * (1 + settings.taxRate);\n}\n",
        );
        // 話の頭のまとまりだけを残し、差分のあるカードと、出力だけのカードを開く。
        let first = agent
            .items
            .iter()
            .position(|item| matches!(item, ChatItem::Tools(_)))
            .unwrap();
        agent.items.truncate(first + 1);
        view.open_groups.insert(first);
        if let ChatItem::Tools(rows) = &mut agent.items[first] {
            rows[2].patch = Some(std::sync::Arc::new(patch));
            for row in [&rows[1], &rows[2]] {
                view.open_tools.insert(row.id.clone());
            }
        }
        side(app, WorkbenchTab::Explorer);
    });
    // 会話の一番下で、差分も出力も長いツールのカードを押して開いた所。押した見出しは押した場所に残り、右下に
    // 「最新へ戻る」が出る（低い窓で見るときは `SHOTS_HEIGHT=600`）。
    shoot_acting(
        "04wa-agent-tool-open-long",
        |app, _| {
            let coder = coder_conversation(app);
            let agent = &mut app.core.agents[coder];
            let view = app.agent_views.of_mut(&agent.key);
            agent.busy = false;
            agent.pending_permission = None;
            let first = agent
                .items
                .iter()
                .position(|item| matches!(item, ChatItem::Tools(_)))
                .unwrap();
            agent.items.truncate(first + 1);
            view.open_groups.insert(first);
            let before: String = (0..60).map(|n| format!("  row({n}, 0.08),\n")).collect();
            let after = before.replace("0.08", "settings.taxRate");
            if let ChatItem::Tools(rows) = &mut agent.items[first] {
                rows[2].patch = Some(std::sync::Arc::new(crate::diff::unified(&before, &after)));
                rows[2].output = (0..60)
                    .map(|n| format!("row {n}: ok\n"))
                    .collect::<String>()
                    .into();
            }
            side(app, WorkbenchTab::Explorer);
        },
        |h| {
            use egui_kittest::kittest::Queryable;
            let at = h.get_by_label("src/settings.ts").rect().center();
            press(h, at);
        },
    );
    // 許可と質問のカードが重なった所。選択肢は中で切れず、積んだ所ごと送る。`-below` は下まで送った所。
    for (name, down) in [
        ("05ae-permission-and-question", false),
        ("05ae-permission-and-question-below", true),
    ] {
        shoot_acting(name, permission_and_question, |h| {
            if down {
                h.hover_at(egui::pos2(500.0, shot_height() - 200.0));
                h.event(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -2000.0),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                });
            }
        });
    }
    // エージェントが send_file で渡したファイルのカード。画像は絵で、ほかは名前とフォルダの行で出す。下のカードは、
    // フォルダを指したので「送れませんでした（フォルダは送れません）」の印が付き、絵は出さない。場所は一時フォルダ。
    // 許可のカードを出さない会話にして、カード全体が入るようにする。絵は裏で読むので、読み終わるまで何回か描く。
    fn sent_files_conversation(app: &mut TanacodeApp, root: &Path) {
        let writer = index_of(app, "writer");
        app.select_agent(writer);
        let shot = root.join("docs/tax-table.png");
        let mut image = image::RgbaImage::new(360, 220);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            // 表の画像の代わり: 罫線の入った明るい地
            let line = x % 60 == 0 || y % 44 == 0;
            *pixel = if line {
                image::Rgba([150, 160, 175, 255])
            } else {
                image::Rgba([236, 240, 245, 255])
            };
        }
        image.save(&shot).unwrap();
        std::fs::write(root.join("docs/tax-report.md"), "# 税率の確認\n").unwrap();
        let agent = &mut app.core.agents[writer];
        agent.items.clear();
        agent.items.push(ChatItem::User(
            "税率ごとの小計の表と、確かめた結果を渡してください。".to_owned(),
        ));
        agent.items.push(ChatItem::Assistant {
            label: "Claude Code · claude-sonnet-5-5".to_owned(),
            text: "表とまとめを作りました。".to_owned(),
        });
        agent
            .items
            .push(ChatItem::SentFiles(crate::store::SentFiles {
                paths: vec![shot, root.join("docs/tax-report.md")],
                caption: Some("税率ごとの小計の表と、確かめた結果のまとめです。".to_owned()),
                refusal: None,
            }));
        agent
            .items
            .push(ChatItem::SentFiles(crate::store::SentFiles {
                paths: vec![root.join("docs")],
                caption: None,
                refusal: Some(crate::store::SendRefusal::Folder),
            }));
        side(app, WorkbenchTab::Explorer);
    }
    shoot_acting("04m-agent-sent-files", sent_files_conversation, |h| {
        for _ in 0..40 {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    shoot_with("05a-agent-question", |app, root| {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        let agent = &mut app.core.agents[reviewer];
        agent.items.push(ChatItem::User(
            "税率の変更をレビューしてください。".to_owned(),
        ));
        agent.items.push(ChatItem::Assistant {
            label: "Codex · gpt-5.5-codex".to_owned(),
            text: "差分を読みました。端数の扱いだけ決めてください。".to_owned(),
        });
        let (answer, answered) = oneshot::channel();
        app.core.agents[reviewer]
            .tx
            .send(UiEvent::Question(question::QuestionRequest {
                // チャンネルマスターに聞いたが、利用者が決めることとして回ってきた質問。
                master_note: Some(crate::master_ask::MasterNote::AskedHuman {
                    reason: "端数の扱いはお客さんとの約束で決まるので、あなたが決めてください"
                        .to_owned(),
                }),
                agent: "Codex · gpt-5.5-codex".to_owned(),
                questions: vec![
                    question::Question {
                        question: "税込みの金額の端数は、どう扱いますか？".to_owned(),
                        header: "端数".to_owned(),
                        multi_select: false,
                        options: vec![
                            question::Choice {
                                label: "切り捨て".to_owned(),
                                description: "Math.floor。いちばん多い形".to_owned(),
                                preview: Some("Math.floor(price * (1 + rate))".to_owned()),
                            },
                            question::Choice {
                                label: "四捨五入".to_owned(),
                                description: "今の Math.round のまま".to_owned(),
                                preview: None,
                            },
                            question::Choice {
                                label: "切り上げ".to_owned(),
                                description: "Math.ceil".to_owned(),
                                preview: None,
                            },
                        ],
                    },
                    question::Question {
                        question: "テストで確かめる税率を選んでください。".to_owned(),
                        header: "テスト".to_owned(),
                        multi_select: true,
                        options: vec![
                            question::Choice {
                                label: "10%".to_owned(),
                                description: "標準の税率".to_owned(),
                                preview: None,
                            },
                            question::Choice {
                                label: "8%".to_owned(),
                                description: "軽減税率".to_owned(),
                                preview: None,
                            },
                        ],
                    },
                ],
                answer,
            }))
            .unwrap();
        app.handle_events(0.0);
        std::mem::forget(answered);
        side(app, WorkbenchTab::Scm);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06a-search", |app, root| {
        side(app, WorkbenchTab::Search);
        app.search.set_query("taxRate");
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06b-source-control", |app, root| {
        side(app, WorkbenchTab::Scm);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06b-source-control-tree", |app, root| {
        side(app, WorkbenchTab::Scm);
        app.core.settings.scm_layout = Some(crate::scm_tree::ScmLayout::Tree);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06c-memo", |app, root| {
        let coder = coder_conversation(app);
        let key = app.core.agents[coder].key.clone();
        let add = |list: &str, kind: &str, cards: serde_json::Value| {
            let result = crate::memo::call(
                &app.core.memo,
                &key,
                "memo_add",
                &serde_json::json!({"list": list, "kind": kind, "description": "", "cards": cards}),
            );
            assert!(!result.is_error, "{}", result.content);
        };
        add(
            "決定事項",
            "decisions",
            serde_json::json!([{"title":"端数は切り捨て"},{"title":"税率は settings.ts に置く"}]),
        );
        add(
            "いまの状態",
            "state",
            serde_json::json!([{"title":"tax.ts を直した。次はテスト","body":"npm test -- src/tax.test.ts"}]),
        );
        add(
            "やること",
            "todo",
            serde_json::json!([{"title":"settings.ts を作る"},{"title":"tax.ts を設定から読む"},{"title":"テストを足す"}]),
        );
        let _ = crate::memo::call(
            &app.core.memo,
            &key,
            "memo_check",
            &serde_json::json!({"list":"やること","numbers":"1"}),
        );
        side(app, WorkbenchTab::Memo);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06d-context", |app, root| {
        coder_conversation(app);
        side(app, WorkbenchTab::Context);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06e-agent-settings", |app, root| {
        coder_conversation(app);
        side(app, WorkbenchTab::AgentSettings);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06f-terminal", |app, _| {
        side(app, WorkbenchTab::Explorer);
        app.center = WorkbenchTab::Terminal;
        app.tab = WorkbenchTab::Terminal;
    });
    shoot_with("06g-browser", |app, _| {
        side(app, WorkbenchTab::Explorer);
        app.center = WorkbenchTab::Browser;
        app.tab = WorkbenchTab::Browser;
    });
    shoot_with("06h-markdown-preview", |app, root| {
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "README.md");
    });
    // Markdown のプレビューの mermaid。写真では CEF を始めないので、図は描けず、コードのまま出して下にわけを出す。
    shoot_with("06u-markdown-mermaid-not-ready", |app, root| {
        side(app, WorkbenchTab::Explorer);
        std::fs::write(
            root.join("docs/flow.md"),
            "# 請求書の流れ\n\n```mermaid\ngraph TD\n  A[注文] --> B[請求書を作る]\n  B --> C{税率}\n  C -->|10%| D[標準]\n  C -->|8%| E[軽減]\n```\n",
        )
        .unwrap();
        open_file(app, root, "docs/flow.md");
    });
    shoot_with("06j-image-tab", |app, root| {
        side(app, WorkbenchTab::Explorer);
        std::fs::write(root.join("docs/sample.png"), sample_png(800, 500, 0)).unwrap();
        open_file(app, root, "docs/sample.png");
    });
    // PDF のタブ。写真では CEF を始めないので、内蔵ブラウザの準備がまだのときの出し方になる。
    shoot_with("06s-pdf-not-ready", |app, root| {
        side(app, WorkbenchTab::Explorer);
        std::fs::write(root.join("docs/invoice.pdf"), b"%PDF-1.7\n%sample\n").unwrap();
        open_file(app, root, "docs/invoice.pdf");
    });
    shoot_with("06t-pdf-too-large", |app, root| {
        side(app, WorkbenchTab::Explorer);
        let path = root.join("docs/scan.pdf");
        std::fs::write(&path, b"%PDF-1.7\n").unwrap();
        // 中身を書かずに大きさだけ広げる（上限を 5MB 超える。1 バイトだと、出す数が上限と同じに見える）。
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(crate::pdf_view::MAX_PDF_BYTES + 5 * 1024 * 1024)
            .unwrap();
        open_file(app, root, "docs/scan.pdf");
    });
    shoot_with("06m-editor-drop", |app, root| {
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "src/tax.ts");
        HOVER_FILE_AT.with(|at| at.set(Some(egui::pos2(1100.0, 400.0))));
    });
    shoot_with("06k-git-marks", |app, root| {
        side(app, WorkbenchTab::Explorer);
        git_marks_sample(app, root);
        open_file(app, root, "src/tax.ts");
    });
    shoot_with("06i-quick-open", |app, root| {
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "src/tax.ts");
        app.quick_open.show_for(root);
    });
    // ダイアログ。
    shoot_with("07a-dialog-channel-create-1", |app, _| {
        app.new_channel();
        if let Some(draft) = &mut app.channel_draft {
            draft.name = "billing".to_owned();
            draft.folders = draft
                .workspace
                .iter()
                .map(|path| path.with_file_name("invoice-web"))
                .collect();
            draft.master = Some("t-coder".to_owned());
        }
    });
    shoot_with("07b-dialog-channel-create-2", |app, _| {
        app.new_channel();
        if let Some(draft) = &mut app.channel_draft {
            draft.name = "billing".to_owned();
            draft.adding = true;
            draft.members = vec![
                ("t-review".to_owned(), 1),
                ("t-coder".to_owned(), 2),
                ("t-design".to_owned(), 0),
            ];
        }
    });
    shoot_with("07c-dialog-agent-edit", |app, _| {
        let coder = index_of(app, "coder");
        app.open_agent_edit(coder);
    });
    shoot_with("07d-dialog-members", |app, _| {
        app.members_open = Some(app.core.channels[0].id.clone());
    });
    shoot_with("07w-dialog-channel-edit-folders", |app, root| {
        let front = root.with_file_name("invoice-web");
        std::fs::create_dir_all(&front).unwrap();
        app.core.channels[0].folders = vec![front];
        app.update_public();
        app.open_channel_edit(0);
    });
    shoot_with("07e-dialog-add-agents", |app, _| {
        app.open_add_agents(0);
    });
    shoot_with("07g-dialog-delete-post", |app, _| {
        let id = post_id(app, "メモ: 軽減税率");
        app.deleting_post = Some((app.core.channels[0].id.clone(), id));
    });
    shoot_with("07h-dialog-export", |app, _| {
        let coder = coder_conversation(app);
        app.open_export(coder);
    });
    shoot_with("07i-dialog-profile", |app, _| {
        app.open_profile(Member::User);
    });
    shoot_with("07j-dialog-stamps", |app, _| {
        app.stamp_window = Some(StampDraft::default());
    });
    shoot_with("07k-dialog-agent-template", |app, _| {
        app.open_agent_profile("t-review");
    });
    shoot_with("07l-dialog-trash", |app, root| {
        side(app, WorkbenchTab::Explorer);
        app.trash_confirm = Some(root.join("docs/design.md"));
    });
    shoot_with("07m-dialog-quit-busy", |app, _| {
        coder_conversation(app);
        app.quit_busy_dialog = true;
    });
    // アーカイブしたエージェントの窓。worktree の残っている行にだけ「worktree を片付ける」を出す。
    shoot_with("07r-dialog-archived-agents", |app, _| {
        let coder = index_of(app, "coder");
        let reviewer = index_of(app, "reviewer");
        let channel = app.core.agents[coder].channel.clone();
        let row = |index: usize| {
            (
                app.core.agents[index].key.clone(),
                app.core.agents[index].name.clone(),
            )
        };
        let list = Archived {
            agents: vec![row(coder), row(reviewer)],
            channels: Vec::new(),
            worktrees: [app.core.agents[coder].key.clone()].into_iter().collect(),
            ..Archived::default()
        };
        let kind = ArchiveKind::Agents(channel);
        app.archive_window = Some(kind.clone());
        app.core.archive_list = crate::shared::Kept::new(Some((kind, list)));
    });
    // 既存の会話を開く窓。Claude の接続が 2 つあるので、上の段は 接続（色の点つき）・入れるチャンネル・検索の順。
    // 候補の 2 行目を選んでいて（紫）、右下の「取り込む」が押せる。左の列の「新規チャンネル」の下に入口がある。
    shoot_with("07v-dialog-import", |app, root| {
        let mut home = connection(ProviderKind::Claude, "Claude（個人）");
        home.id = "claude-home".to_owned();
        home.color = crate::settings::ProfileColor::Pink;
        app.core.settings.connections.insert(1, home);
        let now = store::now_secs();
        let found = |id: &str, title: &str, folder: &str, ago: u64| provider::FoundConversation {
            id: id.to_owned(),
            cwd: root.join(folder),
            title: title.to_owned(),
            updated_at: now - ago,
            path: root.join(format!("{id}.jsonl")),
        };
        let connection = app.core.settings.connections[0].id.clone();
        let mut dialog = crate::import::ImportDialog {
            channel: app.core.channels[0].id.clone(),
            found: Some(vec![
                found("a", "税率の変更を 8% に戻す", "src", 600),
                found("b", "README の手順を直す", "docs", 3_600 * 5),
                found("c", "discount.ts にテストを足す", "src", 86_400 * 3),
            ]),
            selected: Some("b".to_owned()),
            ..Default::default()
        };
        dialog.connection = connection;
        *app.core.imports.mac = Some(dialog);
    });
    // 取り込んだあとの会話。Claude Code の会話ログ（一時フォルダ）を読んで写した形で、依頼・考えの行・応答・ツールの行・
    // 画像を取り込めない知らせ・コマンドの補足の行が並ぶ。次の依頼で、同じ会話を --resume で続ける。
    shoot_with("04n-agent-imported", |app, root| {
        use serde_json::json;
        let config = root.join(".import-config");
        let dir = config.join("projects/-sample");
        std::fs::create_dir_all(&dir).unwrap();
        let user = |content: serde_json::Value| json!({ "type": "user", "cwd": root, "message": { "role": "user", "content": content } });
        let part = |block: serde_json::Value| json!({ "type": "assistant", "message": { "id": "m1", "model": "claude-opus-5-5", "content": [block] } });
        let lines = [
            user(json!(
                "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>"
            )),
            user(json!(
                "<local-command-stdout>Set model to opus</local-command-stdout>"
            )),
            user(json!("税率を 8% に戻して、端数は四捨五入にしてください。")),
            part(
                json!({ "type": "thinking", "thinking": "tax.ts の TAX_RATE と withTax の丸め方を見る。" }),
            ),
            part(json!({ "type": "text", "text": "tax.ts を読みます。" })),
            part(
                json!({ "type": "tool_use", "id": "t1", "name": "Read", "input": { "file_path": root.join("src/tax.ts") } }),
            ),
            user(
                json!([{ "type": "tool_result", "tool_use_id": "t1", "content": "export const TAX_RATE = 0.1;" }]),
            ),
            json!({ "type": "assistant", "message": { "id": "m2", "model": "claude-opus-5-5", "content": [{ "type": "text", "text": "`TAX_RATE` を 0.08 にし、`Math.floor` を `Math.round` に替えました。" }] } }),
            user(
                json!([{ "type": "text", "text": "画面の写しも見てください。" }, { "type": "image", "source": {} }]),
            ),
            json!({ "type": "assistant", "message": { "id": "m3", "model": "claude-opus-5-5", "content": [{ "type": "text", "text": "画像は受け取れませんでした。表示の崩れを文で教えてください。" }] } }),
        ];
        let text: Vec<String> = lines.iter().map(serde_json::Value::to_string).collect();
        let path = dir.join("imported.jsonl");
        std::fs::write(&path, text.join("\n")).unwrap();
        let imported = provider::ConversationSource::of(ProviderKind::Claude, Some(config.clone()))
            .unwrap()
            .read(&path)
            .unwrap();
        // 読み終えた設定フォルダは、エクスプローラーに出ないよう消しておく。
        std::fs::remove_dir_all(&config).unwrap();
        let found = provider::FoundConversation {
            id: "imported".to_owned(),
            cwd: root.to_path_buf(),
            title: String::new(),
            updated_at: 0,
            path,
        };
        let connection = app.core.settings.connections[0].id.clone();
        let channel = app.core.channels[0].id.clone();
        let mut shown = app.shown_now();
        app.on_core(|core| {
            core.create_imported_agent(&connection, &channel, &found, imported, Some(&mut shown))
        })
        .unwrap();
        // 取り込みの知らせのトーストは、会話を隠さないよう消しておく。
        app.toasts = Toasts::default();
        side(app, WorkbenchTab::Explorer);
    });
    // 設定の窓。
    for (name, page) in [
        ("08a-settings-connections", SettingsPage::Connections),
        ("08b-settings-general", SettingsPage::General),
        ("08c-settings-permissions", SettingsPage::Permissions),
        ("08d-settings-remote", SettingsPage::Remote),
    ] {
        shoot_with(name, |app, _| {
            app.settings_page = Some(page);
        });
    }
    // 接続の色: Claude の接続が 2 つ（仕事・個人）あるので、設定の接続の一覧と、ステータスバーの接続名の横に色の点が
    // 出る。仕事の接続を直していて、色を選ぶ 6 つの丸（今の色に輪）が並ぶ。
    fn profile_colors(app: &mut TanacodeApp) {
        use crate::settings::ProfileColor;
        let mut home = connection(ProviderKind::Claude, "Claude（個人）");
        home.id = "claude-home".to_owned();
        home.claude_dir = "~/.claude-home".to_owned();
        home.color = ProfileColor::Pink;
        app.core.settings.connections.insert(1, home);
        let work = app.core.settings.connections[0].clone();
        app.connection_form = Some(ConnectionForm {
            editing: Some(work.id.clone()),
            name: work.name.clone(),
            kind: work.kind,
            base_url: String::new(),
            key: String::new(),
            claude_dir: work.claude_dir.clone(),
            color: work.color,
            remote_control: work.remote_control,
            cli_mcp: false,
            server: work.server.clone(),
            error: None,
        });
        app.settings_page = Some(SettingsPage::Connections);
    }
    shoot_with("08m-settings-profile-colors", |app, _| profile_colors(app));
    // 同じ形を、仕事の接続を直す欄（色を選ぶ 6 つの丸）まで下へ送った形。
    shoot_acting(
        "08n-settings-profile-color-pick",
        |app, _| profile_colors(app),
        |h| {
            h.hover_at(egui::pos2(900.0, 500.0));
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -650.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            });
            for _ in 0..20 {
                h.step();
            }
        },
    );
    // Claude Code の版の印: 動作を確かめた版より古い CLI のとき。ステータスバーと、乗せて出した理由。
    fn older(app: &mut TanacodeApp) {
        let (profile, _) = app.core.agent_connection(app.current()).unwrap();
        let status = CliStatus {
            path: Some("/usr/local/bin/claude".into()),
            version: Some("2.1.200 (Claude Code)".to_owned()),
            logged_in: Some(true),
            auth_method: Some("claude.ai".to_owned()),
        };
        app.core.claude_version.learn(&status);
        app.core.cli_status.insert(profile.id, status);
    }
    shoot_with("08h-claude-version-older", |app, _| older(app));
    shoot_acting(
        "08i-claude-version-tip",
        |app, _| older(app),
        |h| {
            use egui_kittest::kittest::Queryable;
            h.query_all_by_label("v2.1.200").next().unwrap().hover();
            // ツールチップは乗せて少し待ってから出る。
            for _ in 0..60 {
                h.step();
            }
        },
    );
    // 設定の接続のページを、Claude Code CLI の欄（印と理由）まで下へ送った形。
    shoot_acting(
        "08j-claude-version-settings",
        |app, _| {
            older(app);
            app.settings_page = Some(SettingsPage::Connections);
        },
        |h| {
            h.hover_at(egui::pos2(900.0, 500.0));
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -2000.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            });
            for _ in 0..20 {
                h.step();
            }
        },
    );
    // 一般のページの「古いアーカイブを消す」。30 日を選んでいて、消える頃を過ぎたアーカイブが 2 つあるとき
    // （選ぶ一覧を開き、日数ごとに今なら消える数を添えた形）。
    fn old_archives(app: &mut TanacodeApp) {
        let now = store::now_secs();
        let mut db = crate::db::Db::memory().unwrap();
        // legacy は最後に動いた時刻が読めない（0）ので、消す頃でも残す（わけごとの数に出る）。
        for (name, updated_at) in [
            ("old-invoice", now - 40 * 24 * 60 * 60),
            ("q3-report", now - 120 * 24 * 60 * 60),
            ("legacy", 0),
        ] {
            let mut channel = Channel::new(name.to_owned(), String::new());
            channel.archived = true;
            db.save_channel(&channel).unwrap();
            db.set_channel_updated_at(&channel.id, updated_at);
        }
        // 生きているチャンネルの中で、50 日前にアーカイブしたエージェント（@old-helper）。マスターは消さない。
        let live = Channel::new("design".to_owned(), "live-master".to_owned());
        db.save_channel(&live).unwrap();
        let stored = |id: &str| crate::store::StoredAgent {
            channel: live.id.clone(),
            ..crate::store::tests::agent(id, 0)
        };
        db.save_agent(&stored("live-master")).unwrap();
        db.save_agent(&crate::store::StoredAgent {
            name: "old-helper".to_owned(),
            archived: true,
            ..stored("old-helper-key")
        })
        .unwrap();
        db.set_agent_updated_at("old-helper-key", now - 50 * 24 * 60 * 60);
        app.core.db = Some(db);
        app.core.settings.archive_retention = Some(crate::archive_retention::Retention::Days30);
        app.settings_page = Some(SettingsPage::General);
    }
    fn scroll_settings(h: &mut Harness<'static, TanacodeApp>) {
        h.hover_at(egui::pos2(900.0, 500.0));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -2000.0),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        });
        for _ in 0..20 {
            h.step();
        }
    }
    shoot_acting(
        "08k-settings-archive-retention",
        |app, _| old_archives(app),
        |h| {
            use egui_kittest::kittest::Queryable;
            scroll_settings(h);
            h.query_all_by_label_contains("30 日間動きがない場合")
                .next()
                .unwrap()
                .click();
            for _ in 0..10 {
                h.step();
            }
        },
    );
    // 同じとき、選ぶ一覧を閉じた形（下に、次に消えるチャンネルの名前を並べる）。
    shoot_acting(
        "08l-settings-archive-retention-next",
        |app, _| old_archives(app),
        scroll_settings,
    );
    // 権限のページで、内蔵ブラウザのツールを外した形（常に許可の内蔵ブラウザの行は選べない）。
    shoot_with("08e-settings-tool-group-off", |app, _| {
        crate::tool_groups::set(
            &mut app.core.settings.tool_groups_off,
            crate::tool_groups::ToolGroup::Browser,
            false,
        );
        app.settings_page = Some(SettingsPage::Permissions);
    });
}

/// 設定画面の権限: エージェントが確認なしに書けるフォルダ（足した 1 つと、登録できない入力のエラー）。
#[test]
#[ignore]
fn screenshots_settings_output_folders() {
    shoot_acting(
        "08g-settings-output-folders",
        |app, _| {
            app.settings_page = Some(SettingsPage::Permissions);
            app.core.settings.output_folders = vec![".claude/design-briefs".to_owned()];
            app.output_folder_input = ".claude/agents".to_owned();
            app.output_folder_error = Some(
                app.core
                    .l
                    .t("output_folders_invalid")
                    .replace("{input}", ".claude/agents"),
            );
            app.update_public();
        },
        |h| {
            h.get_all_by(|node| {
                node.value()
                    .is_some_and(|value| &*value == ".claude/agents")
            })
            .next()
            .expect("足す欄")
            .scroll_to_me();
            for _ in 0..3 {
                h.step();
            }
        },
    );
}

/// 設定の窓の権限: 内蔵ブラウザでエージェントに許す先（既定の先・足した 2 つ・書き方の違う入力のエラー）。
#[test]
#[ignore]
fn screenshots_settings_browser_hosts() {
    shoot_acting(
        "08f-settings-browser-hosts",
        |app, _| {
            app.settings_page = Some(SettingsPage::Permissions);
            app.core.settings.browser_hosts =
                vec!["*.example.test".to_owned(), "myapp.test".to_owned()];
            app.browser_host_input = "*.com".to_owned();
            app.browser_host_error = Some(
                app.core
                    .l
                    .t("browser_hosts_invalid")
                    .replace("{input}", "*.com"),
            );
        },
        // 権限のページは縦に長いので、足す欄まで送る。
        |h| {
            // 字の入った欄はプレースホルダーを出さないので、入れた字で探す。
            h.get_all_by(|node| node.value().is_some_and(|value| &*value == "*.com"))
                .next()
                .expect("足す欄")
                .scroll_to_me();
            for _ in 0..3 {
                h.step();
            }
        },
    );
}

/// アプリの設定の「プラグイン」（作業フォルダごとと、自分の置き場の物）と、言語サーバーのおすすめのカード。
/// 一覧は作り物で、CLI は動かさない。
#[test]
#[ignore]
fn screenshots_plugins() {
    let listing =
        |value: serde_json::Value| crate::plugin_cli::parse_listing(&value.to_string()).unwrap();
    let skipped = |plugin: &str, user: bool, reason: &str| crate::lsp::SkippedSource {
        plugin: plugin.to_owned(),
        user,
        file: None,
        reason: reason.to_owned(),
    };
    shoot_acting(
        "05x-plugins",
        |app, _| {
            // 作業フォルダの組（エージェントごとの worktree）を、読み終えた形で入れる（起動の読み直しは走らない）。
            let set = app.core.plugin_folder_set();
            for (position, (workspace, (agents, added))) in set.into_iter().enumerate() {
                let mut folder = crate::core::FolderCheck::default();
                folder.agents = agents;
                folder.added = added;
                let user = serde_json::json!({"id": "rust-analyzer-lsp@claude-plugins-official",
                    "version": "1.0.0", "scope": "user", "enabled": true,
                    "errors": ["Executable not found in $PATH: \"rust-analyzer\""]});
                folder.listing = Some(Ok(match position {
                    0 => listing(
                        serde_json::json!([user, {"id": "formatter@acme", "version": "2.3.1",
                        "scope": "project", "enabled": false,
                        "errors": ["Executable not found in $PATH: \"acme-fmt\""]}]),
                    ),
                    _ => listing(serde_json::json!([user])),
                }));
                if position == 1 {
                    folder.skipped = vec![skipped(
                        "acme-go@acme",
                        false,
                        "unknown key \"startupTimout\"",
                    )];
                }
                app.core.plugins.folders.insert(workspace, folder);
            }
            // アプリの設定の「プラグイン」（プラグインはエージェントごとの物ではない）。
            app.settings_page = Some(SettingsPage::Plugins);
        },
        |h| {
            for _ in 0..10 {
                h.step();
            }
        },
    );
    shoot_with("05w-lsp-recommendation", |app, root| {
        let coder = index_of(app, "coder");
        app.select_agent(coder);
        let agent = &mut app.core.agents[coder];
        agent.items.push(ChatItem::User(
            "src/parser.py に、空の行を飛ばす処理を足してください。".to_owned(),
        ));
        agent.items.push(ChatItem::Assistant {
            label: "Claude Code · claude-opus-5-5".to_owned(),
            text: "src/parser.py に空の行を飛ばす処理を足しました。".to_owned(),
        });
        agent.lsp_shown = true;
        app.core.agents[coder].lsp_recommendation.offer = Some((
            crate::plugin_cli::LspOffer {
                id: "pyright-lsp@claude-plugins-official".to_owned(),
                marketplace: "claude-plugins-official".to_owned(),
                description: Some(
                    "Python language server (Pyright) for type checking and code intelligence"
                        .to_owned(),
                ),
                extensions: vec![".py".to_owned()],
                commands: vec!["pyright-langserver".to_owned()],
            },
            root.join("src/parser.py"),
        ));
    });
    // マーケットプレイスが決めたコマンドの確認（頼んだエージェントの入力欄の上。エージェントとフォルダを書く）。
    shoot_with("05y-plugin-command", |app, _| {
        let coder = index_of(app, "coder");
        app.select_agent(coder);
        let target = app.core.plugin_target(coder).unwrap();
        app.core.agents[coder]
            .plugin_commands
            .push(crate::core::PendingCommand {
                target,
                action: crate::plugin_cli::Action {
                    plugin: "acme-tools@acme".to_owned(),
                    accept: None,
                },
                shown: crate::plugin_cli::ShownCommand {
                    sha256: "9f2c…".to_owned(),
                    details: vec![
                        (
                            "command".to_owned(),
                            "./scripts/install.sh --prefix .".to_owned(),
                        ),
                        ("plugin".to_owned(), "acme-tools@acme".to_owned()),
                    ],
                },
            });
    });
}

/// MCP サーバーの「ログインしてください」のカード（ログイン前・ブラウザでログインしている途中・スコープを足すとき）。
#[test]
#[ignore]
fn screenshots_mcp_login() {
    /// エージェントの会話の入力欄の上に、`notion` のログインのカードを出します。
    fn login_card(
        app: &mut TanacodeApp,
        reason: mcp::LoginReason,
        scope: Option<&str>,
        signing_in: bool,
    ) {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        let agent = &mut app.core.agents[reviewer];
        agent.items.push(ChatItem::User(
            "議事録を Notion のページにまとめてください。".to_owned(),
        ));
        agent.items.push(ChatItem::Assistant {
            label: "Codex · gpt-5.5-codex".to_owned(),
            text: "Notion の MCP サーバーにつなぐには、ログインが要ります。カードからログインしてください。"
                .to_owned(),
        });
        // エージェントを開くと設定を読み直してつなぎ、設定に無いサーバーの待ちは外れてカードが消えるので、本物と同じく
        // 作業フォルダの設定にも書いておく（ログインを待つサーバーにはつなぎに行かないので、通信はしない）。
        std::fs::write(
            agent.workspace.as_ref().unwrap().join(".mcp.json"),
            r#"{"mcpServers": {"notion": {"type": "http", "url": "https://mcp.notion.com/mcp"}}}"#,
        )
        .unwrap();
        let hub = Arc::new(mcp::McpHub::default());
        hub.wait_login_for_test("notion", "https://mcp.notion.com/mcp", reason, scope);
        if signing_in {
            // 写真のあいだ、ログインの途中のままにする（やめる口は落とさない）。
            std::mem::forget(hub.begin_login("notion"));
        }
        agent.mcp = hub;
        agent
            .tx
            .send(UiEvent::McpLogin("notion".to_owned()))
            .unwrap();
        app.handle_events(0.0);
    }
    shoot_with("05m-mcp-login", |app, _| {
        login_card(app, mcp::LoginReason::Required, None, false);
    });
    shoot_with("05n-mcp-login-signing-in", |app, _| {
        login_card(app, mcp::LoginReason::Required, None, true);
    });
    shoot_with("05o-mcp-login-scope", |app, _| {
        login_card(
            app,
            mcp::LoginReason::MoreScope,
            Some("read:content update:content offline_access"),
            false,
        );
    });
}

#[test]
#[ignore]
fn screenshots_mcp_tools_offered() {
    use egui_kittest::kittest::Queryable;
    // エージェントの設定の MCP の欄で、つながったサーバーのツールごとに「常に許可」と「AI に渡す」を出す
    // （delete_repo は「AI に渡す」を外してある）。サーバーは作り物で、プロセスも通信も使わない。
    shoot_acting(
        "05u-mcp-tools-offered",
        |app, _| {
            let coder = index_of(app, "coder");
            let root = app.core.agents[coder].workspace.clone().unwrap();
            let root = root.as_path();
            std::fs::write(
                root.join(".mcp.json"),
                r#"{"mcpServers": {"github": {"type": "http", "url": "https://mcp.github.example/mcp", "headers": {"Authorization": "Bearer ${GITHUB_TOKEN:-x}"}}}}"#,
            )
            .unwrap();
            let config = mcp::load(root);
            let hub = Arc::new(mcp::McpHub::default());
            hub.connected_for_test(
                config.servers[0].clone(),
                vec![
                    serde_json::json!({"name": "search_issues", "annotations": {"readOnlyHint": true}}),
                    serde_json::json!({"name": "create_issue"}),
                    serde_json::json!({"name": "delete_repo", "annotations": {"destructiveHint": true}}),
                ],
            );
            app.core
                .settings
                .mcp_tools_off
                .insert(permission::mcp_tool_id("github", "delete_repo"));
            app.core
                .settings
                .always_allow
                .insert(permission::mcp_tool_id("github", "search_issues"));
            app.select_agent(coder);
            app.core.agents[coder].mcp = hub;
            side(app, WorkbenchTab::AgentSettings);
        },
        |h| {
            // サーバーの行を開き、ツールの行が見えるところまで送る。
            h.query_all_by_label_contains("github · ")
                .next()
                .unwrap()
                .scroll_to_me();
            for _ in 0..5 {
                h.step();
            }
            h.query_all_by_label_contains("github · ")
                .next()
                .unwrap()
                .click();
            for _ in 0..5 {
                h.step();
            }
            h.query_all_by_label("delete_repo")
                .next()
                .or_else(|| h.query_all_by_label_contains("delete_repo").next())
                .unwrap()
                .scroll_to_me();
            for _ in 0..10 {
                h.step();
            }
        },
    );
}

/// 判定役: 判定役が人に回した確認のカード（わけの 1 行つき）、リポジトリのプラグインの言語サーバーを
/// 初めて起こす確認（判定役につなげなかった）、作業フォルダの外の機微な場所を読む確認、設定の「判定に使うモデル」で
/// 接続とモデルを選んだ形。
#[test]
#[ignore]
fn screenshots_judge() {
    use crate::judge::JudgeNote;
    use crate::master_ask::MasterNote;
    fn judged_card(app: &mut TanacodeApp, ask: &str, note: MasterNote, detail: PermissionDetail) {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        app.core.agents[reviewer]
            .items
            .push(ChatItem::User(ask.to_owned()));
        let (answer, answered) = oneshot::channel();
        app.core.agents[reviewer]
            .tx
            .send(UiEvent::Permission(PermissionRequest {
                late: None,
                master_note: Some(note),
                route: crate::delegation::Route::AskMaster(crate::delegation::Risk::Command(
                    crate::delegation::CommandRisk::Known(crate::delegation::RiskyCommand::GitPush),
                )),
                agent: "Codex · gpt-5.5-codex".to_owned(),
                description: None,
                detail,
                skill_call: None,
                answer,
            }))
            .unwrap();
        app.handle_events(0.0);
        std::mem::forget(answered);
    }
    shoot_with("05aa-judge-asked-human", |app, _| {
        let detail = PermissionDetail::Command {
            command: "git push --force-with-lease origin main".to_owned(),
            timeout_secs: 120,
            background: false,
        };
        crate::permission::note_asked(&detail, true, Vec::new());
        let note = MasterNote::Irreversible(crate::irreversible::Irreversible::RewriteRemote);
        judged_card(app, "税率の変更を main に入れて", note, detail);
    });
    // 「このセッションで許可」が効く範囲の文。
    shoot_with("05ae-permission-scope", |app, _| {
        let detail = PermissionDetail::Command {
            command: "docker build -t invoice . && npm publish --dry-run".to_owned(),
            timeout_secs: 600,
            background: false,
        };
        let kinds = vec!["docker build".to_owned(), "npm publish".to_owned()];
        crate::permission::note_asked(&detail, false, kinds);
        let note = MasterNote::Judge(JudgeNote::Failed(crate::judge::JudgeFailure::TimedOut));
        judged_card(app, "イメージを作って", note, detail);
    });
    shoot_with("05ab-judge-language-server", |app, _| {
        judged_card(
            app,
            "型の定義を探して",
            MasterNote::Judge(JudgeNote::Unreachable {
                error: "HTTP 401: invalid x-api-key".to_owned(),
            }),
            PermissionDetail::LanguageServer {
                plugin: "tax-lsp@team-market".to_owned(),
                name: "tax-ls".to_owned(),
                command: "tax-ls".to_owned(),
                args: vec!["--stdio".to_owned()],
                env: vec![("PATH".to_owned(), "/Users/me/work/tax/bin".to_owned())],
                sent: vec![("extensionToLanguage".to_owned(), ".tax=tax".to_owned())],
                fingerprint: None,
            },
        );
    });
    // 作業フォルダの外の鍵の場所を読む確認。
    shoot_with("05ad-judge-read-outside", |app, _| {
        judged_card(
            app,
            "ssh の設定を見て、つながらないわけを調べて",
            MasterNote::Irreversible(crate::irreversible::Irreversible::ReadSecret),
            PermissionDetail::ReadOutside {
                tool: crate::permission::ReadTool::Read,
                path: "/Users/me/.ssh/config".to_owned(),
            },
        );
    });
    // 判定役が許したツールの行（見出しの下に理由を添える）。
    shoot_with("05ac-judge-allowed-tool", |app, _| {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        let agent = &mut app.core.agents[reviewer];
        agent
            .items
            .push(ChatItem::User("税率の変更をまとめて push して".to_owned()));
        agent.busy = true;
        agent.run_started = Some(0.0);
        for event in [
            UiEvent::ToolStarted {
                id: "j1".to_owned(),
                name: "run_command".to_owned(),
                kind: ToolKind::Execute,
                summary: "git push origin tanacode/reviewer".to_owned(),
                file: None,
                arguments: Default::default(),
            },
            UiEvent::ToolJudged {
                id: "j1".to_owned(),
                // 改行を含む長い理由（描くときに 1 行にそろえ、長さで切る）。
                judged: store::Judged {
                    by: store::JudgedBy::Judge,
                    reason: "頼まれた作業のブランチへの push で、取り消せる。\n\n本番の main には触れず、\
                         force push でもない。ブランチは tanacode/reviewer で、利用者が今の依頼で push \
                         を頼んでいる。リモートは origin だけで、ほかの送り先は無い。履歴を書き換える選び肢も無い。"
                        .to_owned(),
                },
            },
        ] {
            agent.tx.send(event).unwrap();
        }
        app.handle_events(0.0);
    });
    shoot_with("08o-settings-judge-model", |app, _| {
        app.core.settings.judge_model = Some(crate::settings::JudgeModel {
            connection: "claude".to_owned(),
            model: "claude-haiku-5-5".to_owned(),
        });
        app.settings_page = Some(SettingsPage::Permissions);
    });
}

#[test]
#[ignore]
fn screenshots_mcp_setup() {
    use crate::mcp_tools::{McpAction, McpChange, ServerOrigin};
    /// 1 対 1 のエージェントの会話に、MCP の設定の確認のカードを出します。
    fn setup_card(app: &mut TanacodeApp, ask: &str, change: McpChange) {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        app.core.agents[reviewer]
            .items
            .push(ChatItem::User(ask.to_owned()));
        let (answer, answered) = oneshot::channel();
        app.core.agents[reviewer]
            .tx
            .send(UiEvent::Permission(PermissionRequest {
                late: None,
                master_note: None,
                route: crate::delegation::Route::AskMaster(crate::delegation::Risk::Action(
                    crate::delegation::ActionKind::McpSetup,
                )),
                agent: "Codex · gpt-5.5-codex".to_owned(),
                description: None,
                detail: PermissionDetail::McpSetup { change },
                skill_call: None,
                answer,
            }))
            .unwrap();
        app.handle_events(0.0);
        std::mem::forget(answered);
    }
    shoot_with("05p-mcp-setup-add", |app, _| {
        setup_card(
            app,
            "Notion の MCP をつないで",
            McpChange {
                action: McpAction::Add,
                server: "notion".to_owned(),
                place: mcp::ConfigSource::Global,
                entry: "{\n  \"type\": \"http\",\n  \"url\": \"https://mcp.notion.com/mcp\"\n}"
                    .to_owned(),
                target: "HTTP https://mcp.notion.com/mcp".to_owned(),
                secrets: Vec::new(),
                origin: ServerOrigin::Catalog,
                origin_url: Some(
                    "https://developers.notion.com/guides/mcp/get-started-with-mcp".to_owned(),
                ),
                forget_credentials: false,
                fingerprint: None,
            },
        );
    });
    shoot_with("05q-mcp-setup-add-web", |app, _| {
        setup_card(
            app,
            "社内の Wiki の MCP をつないで",
            McpChange {
                action: McpAction::Add,
                server: "wiki".to_owned(),
                place: mcp::ConfigSource::Global,
                entry: "{\n  \"command\": \"npx\",\n  \"args\": [\"-y\", \"@acme/wiki-mcp\"],\n  \"env\": {\n    \"WIKI_TOKEN\": \"${secret:wiki-token}\"\n  }\n}".to_owned(),
                target: "npx -y @acme/wiki-mcp\nenv: WIKI_TOKEN".to_owned(),
                secrets: vec!["wiki-token".to_owned()],
                origin: ServerOrigin::Web,
                origin_url: Some("https://acme.example/docs/mcp".to_owned()),
                forget_credentials: false,
                fingerprint: None,
            },
        );
    });
    shoot_with("05r-mcp-setup-update", |app, _| {
        setup_card(
            app,
            "Linear の MCP を読むだけにして",
            McpChange {
                action: McpAction::Update,
                server: "linear".to_owned(),
                place: mcp::ConfigSource::Global,
                entry: "{\n  \"type\": \"http\",\n  \"url\": \"https://mcp.linear.app/mcp/readonly\"\n}".to_owned(),
                target: "HTTP https://mcp.linear.app/mcp/readonly".to_owned(),
                secrets: Vec::new(),
                origin: ServerOrigin::User,
                origin_url: None,
                forget_credentials: false,
                fingerprint: None,
            },
        );
    });
    shoot_with("05s-mcp-setup-remove", |app, _| {
        setup_card(
            app,
            "Sentry の MCP はもう要らないので、ログアウトして消して",
            McpChange {
                action: McpAction::Remove,
                server: "sentry".to_owned(),
                place: mcp::ConfigSource::Global,
                entry: String::new(),
                target: "HTTP https://mcp.sentry.dev/mcp".to_owned(),
                secrets: Vec::new(),
                origin: ServerOrigin::Existing,
                origin_url: None,
                forget_credentials: true,
                fingerprint: None,
            },
        );
    });
    shoot_with("05t-mcp-secret", |app, _| {
        let reviewer = index_of(app, "reviewer");
        app.select_agent(reviewer);
        let agent = &mut app.core.agents[reviewer];
        agent
            .items
            .push(ChatItem::User("Brave Search の MCP をつないで".to_owned()));
        agent
            .tx
            .send(UiEvent::McpSecret {
                server: "brave-search".to_owned(),
                names: vec!["brave-api-key".to_owned()],
            })
            .unwrap();
        app.handle_events(0.0);
    });
}

/// README の絵: 大きな単位のチャンネルに、頼みごとが 1 つずつスレッドで並ぶ。そのうちの 1 つを開き、エージェントどうしが
/// メンションで進めて、人に報告が届くまでを見せる 1 場面。
/// 入口のテストは `app::readme::readme_pictures`。時計を止めるので、いつ撮っても同じ日付と時刻になります。
pub(super) fn readme_pictures() {
    /// 絵の中の日（2026-12-23 の昼。UTC）。
    const DAY: u64 = 1_798_027_200;
    /// 引いて広げた会話の列の幅（中にチャンネルの流れとスレッドが並ぶ）。
    const CHAT: f32 = 744.0;
    /// そのうちのスレッドの幅。
    const THREAD: f32 = 364.0;
    /// 切り抜いて残す、窓の左上からの幅と高さ（一覧と会話の列だけ）。
    const KEEP: (u32, u32) = ((tokens::COL_LEFT + CHAT) as u32 - 1, 751);
    /// 投稿: 書いた人（`None` は人）・本文・メンションした相手（`None` は人）・10 時からの分。
    type Line = (
        Option<&'static str>,
        &'static str,
        &'static [Option<&'static str>],
        u64,
    );
    /// 場面: ファイルの名前・日本語か・人の名前・チャンネルの名前（先頭を開く）・エージェントの作業の題・開いて見せる
    /// スレッド・ほかのスレッド。スレッドは、先頭がチャンネル直下の投稿で、残りが返信。
    type Scene = (
        &'static str,
        bool,
        &'static str,
        [&'static str; 3],
        [&'static str; 4],
        [Line; 7],
        [[Line; 3]; 2],
    );
    let scenes: [Scene; 2] = [
        (
            "channel-ja",
            true,
            "あなた",
            ["ショップサイト", "モバイルアプリ", "サポート"],
            [
                "進行の管理",
                "送料の表示",
                "添付のレビュー",
                "セールのバナー",
            ],
            [
                (
                    None,
                    "@lead 問い合わせフォームに、ファイルを添付できるようにして。",
                    &[Some("lead")],
                    2,
                ),
                (
                    Some("lead"),
                    "@coder 実装をお願いします。",
                    &[Some("coder")],
                    3,
                ),
                (
                    Some("coder"),
                    "@reviewer レビューお願いします。",
                    &[Some("reviewer")],
                    14,
                ),
                (
                    Some("reviewer"),
                    "@coder 大きなファイルで止まります。上限を付けてください。",
                    &[Some("coder")],
                    19,
                ),
                (
                    Some("coder"),
                    "@reviewer 10MB までにしました。",
                    &[Some("reviewer")],
                    25,
                ),
                (
                    Some("reviewer"),
                    "@lead 問題ありません。",
                    &[Some("lead")],
                    28,
                ),
                (
                    Some("lead"),
                    "@あなた 終わりました。10MB まで添付できます。",
                    &[None],
                    29,
                ),
            ],
            [
                [
                    (
                        None,
                        "@lead スマホで送料の表示が崩れているので、直して。",
                        &[Some("lead")],
                        31,
                    ),
                    (Some("lead"), "@coder お願いします。", &[Some("coder")], 32),
                    (Some("coder"), "原因が分かりました。直しています。", &[], 36),
                ],
                [
                    (
                        None,
                        "@lead 年末セールのバナーを 3 案出して。",
                        &[Some("lead")],
                        34,
                    ),
                    (
                        Some("lead"),
                        "@designer 3 案お願いします。",
                        &[Some("designer")],
                        35,
                    ),
                    (
                        Some("designer"),
                        "1 案目ができました。残りを作っています。",
                        &[],
                        41,
                    ),
                ],
            ],
        ),
        (
            "channel-en",
            false,
            "you",
            ["shop-site", "mobile-app", "support"],
            [
                "Tracking the work",
                "Shipping cost",
                "Attachment review",
                "Sale banners",
            ],
            [
                (
                    None,
                    "@lead Let people attach files to the contact form.",
                    &[Some("lead")],
                    2,
                ),
                (
                    Some("lead"),
                    "@coder Can you build this?",
                    &[Some("coder")],
                    3,
                ),
                (
                    Some("coder"),
                    "@reviewer It's ready for review.",
                    &[Some("reviewer")],
                    14,
                ),
                (
                    Some("reviewer"),
                    "@coder Large files make it hang. Please add a size limit.",
                    &[Some("coder")],
                    19,
                ),
                (
                    Some("coder"),
                    "@reviewer Added a 10 MB limit.",
                    &[Some("reviewer")],
                    25,
                ),
                (
                    Some("reviewer"),
                    "@lead Checked. Looks good.",
                    &[Some("lead")],
                    28,
                ),
                (
                    Some("lead"),
                    "@you Done. People can now attach files up to 10 MB.",
                    &[None],
                    29,
                ),
            ],
            [
                [
                    (
                        None,
                        "@lead The shipping cost looks broken on phones. Please fix it.",
                        &[Some("lead")],
                        31,
                    ),
                    (
                        Some("lead"),
                        "@coder Can you take this?",
                        &[Some("coder")],
                        32,
                    ),
                    (Some("coder"), "Found the cause. Fixing it now.", &[], 36),
                ],
                [
                    (
                        None,
                        "@lead I need three banner ideas for the year-end sale.",
                        &[Some("lead")],
                        34,
                    ),
                    (
                        Some("lead"),
                        "@designer Three ideas, please.",
                        &[Some("designer")],
                        35,
                    ),
                    (
                        Some("designer"),
                        "The first one is ready. Working on the other two.",
                        &[],
                        41,
                    ),
                ],
            ],
        ),
    ];
    // 手元の 10 時から投稿を並べ、最後の投稿の少しあとで時計を止める。
    let day = crate::scheduled::local_day_at(DAY, 0, 10);
    let _clock = store::FixedClock::at(day + 45 * 60);
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/readme");
    for (file, is_ja, user, channel_names, titles, opened, others) in scenes {
        let (_dir, root) = sample_workspace();
        let settings = Settings {
            provider: Some("claude".to_owned()),
            connections: vec![
                connection(ProviderKind::Claude, "Claude Code"),
                connection(ProviderKind::Codex, "Codex"),
                connection(ProviderKind::Gemini, "Gemini"),
            ],
            model: Some("opus".to_owned()),
            workspace: Some(root),
            user_name: user.to_owned(),
            user_icon: Some(Avatar::Template(2).id()),
            ..Settings::default()
        };
        let mut app = TanacodeApp::with_settings(&egui::Context::default(), settings, is_ja);
        app.create_channel();
        app.create_channel();
        for (index, name) in channel_names.into_iter().enumerate() {
            app.core.channels[index].name = name.to_owned();
            let master = app
                .core
                .agent_index(&app.core.channels[index].master)
                .unwrap();
            app.core.agents[master].name = "lead".to_owned();
            app.core.agents[master].icon = Some(Avatar::Template(1));
        }
        let lead = app.core.agent_index(&app.core.channels[0].master).unwrap();
        for name in ["coder", "reviewer", "designer"] {
            app.invite_new_agent(0, None, Some(name.to_owned()));
        }
        let agents = [
            ("lead", 1, "claude", "opus"),
            ("coder", 5, "codex", "gpt-5.5-codex"),
            ("reviewer", 3, "gemini", "gemini-3-pro"),
            ("designer", 7, "claude", "opus"),
        ];
        let home = app.core.channels[0].id.clone();
        for ((name, icon, provider, model), title) in agents.into_iter().zip(titles) {
            let agent = app
                .core
                .agents
                .iter_mut()
                .find(|agent| agent.name == name && agent.channel == home)
                .unwrap();
            agent.icon = Some(Avatar::Template(icon));
            agent.connection = Some((provider.to_owned(), model.to_owned()));
            agent.title = Some(title.to_owned());
            // まだ終わっていない 2 つのスレッドの担当は、作業している。
            agent.busy = matches!(name, "coder" | "designer");
        }
        for agent in &mut app.core.agents {
            // CLI は立ち上げたまま（オンライン）にし、見回りに閉じられないよう、今使ったことにする。
            let (_, epoch) = agent.live.take();
            agent.live.put(crate::provider::LiveProcess::Test, epoch);
            agent.last_active = now();
        }
        // worktree の用意が済んだ形にする。
        app.core.preparing_worktrees.clear();
        app.core.preparing_notes.clear();
        app.core.agents[lead].created_at = day;
        app.select_channel(0);
        let member = |app: &TanacodeApp, name: Option<&str>| {
            name.map_or(Member::User, |name| {
                let agent = app
                    .core
                    .agents
                    .iter()
                    .find(|agent| agent.name == name && agent.channel == home)
                    .unwrap();
                Member::Agent(agent.key.clone())
            })
        };
        for channel in &mut app.core.channels {
            channel.posts.clear();
        }
        let mut roots = Vec::new();
        for thread in [&opened[..], &others[0][..], &others[1][..]] {
            let mut root = None;
            for (author, text, mentions, minute) in thread {
                let author = member(&app, *author);
                let mentions = mentions.iter().map(|name| member(&app, *name)).collect();
                let channel = &mut app.core.channels[0];
                let id = channel.post(author, (*text).to_owned(), root.clone(), mentions);
                channel.posts.last_mut().unwrap().created_at = day + minute * 60;
                root.get_or_insert(id);
            }
            roots.extend(root);
        }
        let channel = &mut app.core.channels[0];
        channel.read = crate::channel::ReadMarks::initial(&channel.posts, false, &[]);
        app.open_thread(roots.swap_remove(0));
        side(&mut app, WorkbenchTab::Overview);
        let mut h = Harness::builder()
            .with_size(egui::vec2(1440.0, 780.0))
            .with_pixels_per_point(2.0)
            .with_accessibility_check(false)
            .allow_missing_glyphs()
            .wgpu()
            .with_context_setup(setup)
            .build_ui_state(draw_full, app);
        h.step();
        // 会話の列の右の境を引いて、チャンネルの流れとスレッドの両方が読める幅にする。
        let at = |x: f32| egui::pos2(x, 400.0);
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // 会話の列を広げたあと、スレッドは最小の幅になっているので、その境も引く。
        let right = tokens::COL_LEFT + CHAT;
        for (from, to) in [
            (tokens::COL_LEFT + CHAT_WIDTH.0, right),
            (right - tokens::COL_THREAD_MIN, right - THREAD),
        ] {
            for event in [
                egui::Event::PointerMoved(at(from)),
                press(at(from), true),
                egui::Event::PointerMoved(at(to)),
                press(at(to), false),
                egui::Event::PointerMoved(at(1430.0)),
            ] {
                h.event(event);
                h.step();
            }
        }
        // 書体と絵の読み込みを待つ（`shoot` と同じ）。
        for _ in 0..20 {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        // 基本の使い方だけが見えるよう、一覧と会話の列だけを残す（右の作業台と、下の帯を切り落とす）。
        let picture = image::DynamicImage::from(h.render().expect("描けません"));
        picture
            .crop_imm(0, 0, KEEP.0 * 2, KEEP.1 * 2)
            .save(out.join(format!("{file}.png")))
            .unwrap();
    }
}

#[test]
#[ignore]
fn screenshots_welcome() {
    let settings = Settings::default();
    let app = TanacodeApp::with_settings(&egui::Context::default(), settings, true);
    let mut h = harness(app);
    shoot(&mut h, "01-welcome");
}

/// 公開のための断りと案内: 設定の「一般」の終わりの「このアプリについて」、遠隔操作で端末を足す所の注意
/// （足す前と、登録を受け付けている間）、接続が無いときの設定の「接続」、初めの案内の接続の文。日本語と英語。
#[test]
#[ignore]
fn screenshots_public_notices() {
    for (is_ja, language) in [(true, ""), (false, "-en")] {
        let l = L10n::load(is_ja);
        let show = |h: &mut Harness<'static, TanacodeApp>, label: &str| {
            h.get_by_label(label).scroll_to_me();
            for _ in 0..20 {
                h.step();
            }
        };
        shoot_acting(
            &format!("08s-settings-about{language}"),
            |app, _| {
                app.core.l = L10n::load(is_ja);
                app.update_public();
                app.settings_page = Some(SettingsPage::General);
            },
            |h| show(h, &l.t("about_unofficial")),
        );
        shoot_acting(
            &format!("08w-settings-notifications{language}"),
            |app, _| {
                app.core.l = L10n::load(is_ja);
                app.update_public();
                app.settings_page = Some(SettingsPage::General);
            },
            |h| show(h, &l.t("notifications_on")),
        );
        for (name, pairing) in [("08t-remote-add", false), ("08u-remote-pairing", true)] {
            shoot_acting(
                &format!("{name}{language}"),
                |app, _| {
                    app.core.l = L10n::load(is_ja);
                    app.update_public();
                    app.settings_page = Some(SettingsPage::Remote);
                    let free = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                    app.core.settings.remote_port = free.local_addr().unwrap().port();
                    drop(free);
                    app.core.settings.remote_enabled = true;
                    app.core.settings.remote_url = "https://mac.example.ts.net".to_owned();
                    app.remote_form.url = app.core.settings.remote_url.clone();
                    app.remote_form.port = app.core.settings.remote_port.to_string();
                    app.apply_remote();
                    if pairing {
                        app.remote_auth.lock().start_pairing();
                    }
                },
                |h| {
                    let notice = l.t("remote_own_devices");
                    for _ in 0..100 {
                        h.step();
                        if h.query_by_label(&notice).is_some() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                    show(h, &notice);
                },
            );
        }
        let name = format!("08v-connections-empty{language}");
        if wanted(&name) {
            let mut app =
                TanacodeApp::with_settings(&egui::Context::default(), Settings::default(), is_ja);
            app.settings_page = Some(SettingsPage::Connections);
            shoot(&mut harness(app), &name);
        }
        let name = format!("01-welcome-connect{language}");
        if wanted(&name) {
            let mut app =
                TanacodeApp::with_settings(&egui::Context::default(), Settings::default(), is_ja);
            // 名前のステップを済ませ、接続のステップを開く。
            app.profile_step.close();
            let mut h = harness(app);
            h.run_steps(3);
            show(&mut h, &l.t("welcome_connect_help"));
            shoot(&mut h, &name);
        }
    }
}

/// 案内の「あなたの名前とアイコン」のステップと、設定の「プロフィール」（名前は架空）。
#[test]
#[ignore]
fn screenshots_profile_step() {
    for (is_ja, name, file) in [
        (true, "山田花子", "01b-welcome-profile"),
        (false, "Hanako-Yamada", "01b-welcome-profile-en"),
    ] {
        let mut app =
            TanacodeApp::with_settings(&egui::Context::default(), Settings::default(), is_ja);
        app.profile_step.suggest(name.to_owned());
        let mut h = harness(app);
        shoot(&mut h, file);
    }
    let settings = Settings {
        user_name: "山田花子".to_owned(),
        user_icon: Some(Avatar::Template(3).id()),
        ..Settings::default()
    };
    let app = TanacodeApp::with_settings(&egui::Context::default(), settings, true);
    shoot(&mut harness(app), "01c-welcome-profile-decided");
    shoot_with("08q-settings-profile", |app, _| {
        app.settings_page = Some(SettingsPage::Profile);
    });
    shoot_with("08r-settings-profile-taken", |app, _| {
        app.settings_page = Some(SettingsPage::Profile);
        // 大文字と小文字だけが違う名前も断る。
        app.settings_profile = Some("Coder".to_owned());
    });
}

/// 押したり打ったりして開くもの（メニュー・選び・補完）を撮ります。
fn shoot_after(name: &str, act: impl FnOnce(&mut Harness<'static, TanacodeApp>)) {
    let (_dir, root) = sample_workspace();
    let app = sample_app(&root);
    let mut h = harness(app);
    for _ in 0..3 {
        h.step();
    }
    act(&mut h);
    shoot(&mut h, name);
}

#[test]
#[ignore]
fn screenshots_menus() {
    use egui_kittest::kittest::Queryable;
    shoot_after("09a-menu-channel-row", |h| {
        h.query_all_by_label("# invoice")
            .next()
            .unwrap()
            .click_secondary();
    });
    shoot_after("09g-status-zoom", |h| {
        h.ctx.set_zoom_factor(1.1);
    });
    shoot_after("09b-menu-agent-row", |h| {
        h.query_all_by_label("@coder")
            .next()
            .unwrap()
            .click_secondary();
    });
    shoot_after("09c-menu-status", |h| {
        h.query_all_by_label("@tanaka").next().unwrap().click();
    });
    shoot_after("09d-menu-stamp-picker", |h| {
        h.query_all_by_value("作業の分け方:")
            .next()
            .unwrap()
            .hover();
        h.step();
        h.step();
        h.query_all_by_label("スタンプを付ける")
            .next()
            .unwrap()
            .click();
    });
    shoot_acting(
        "09f-menu-scheduled-posts",
        |app, _| scheduled_posts(app),
        |h| {
            h.query_all_by_label("予約した投稿 2")
                .next()
                .unwrap()
                .click();
        },
    );
    shoot_after("09e-mention-suggestions", |h| {
        let input = h
            .query_all_by_role(egui::accesskit::Role::MultilineTextInput)
            .last()
            .unwrap();
        input.focus();
        h.step();
        h.query_all_by_role(egui::accesskit::Role::MultilineTextInput)
            .last()
            .unwrap()
            .type_text("@");
    });
}

/// 長いチャンネル（数百件。見えない行は描かない `virtual_rows` が働く）に、長さのそろわない投稿を足します。
/// 投稿の時刻は今から 10 分ずつさかのぼり、5 件に 1 件はコードの囲み、3 件に 1 件は 3 行の本文にします。
fn long_posts(app: &mut TanacodeApp, count: usize) -> Vec<String> {
    let writers: Vec<Member> = ["coder", "reviewer", "designer"]
        .iter()
        .map(|name| Member::Agent(app.core.agents[index_of(app, name)].key.clone()))
        .collect();
    let base = store::now_secs() - count as u64 * 600;
    let channel = &mut app.core.channels[0];
    let start = channel.posts.len();
    (0..count)
        .map(|index| {
            let text = if index % 5 == 0 {
                format!("{index} 件目: テストを足しました。\n\n```rust\nassert_eq!(with_tax(100), 110);\n```")
            } else if index % 3 == 0 {
                format!("{index} 件目: 税率の読み方を確かめます。\n設定から読み、\n丸め方を合わせます。")
            } else {
                format!("{index} 件目: 確認しました。")
            };
            let id = channel.post(writers[index % 3].clone(), text, None, vec![]);
            channel.posts[start + index].created_at = base + index as u64 * 600;
            id
        })
        .collect()
}

/// 窓（手元に持つのは末尾までの続きだけ）を撮るための画面。2,000 件と、
/// 古い投稿（301 件目）への返信を DB に書いてから開き直し、窓を縮めたあと（窓の頭は 1,600 件目）の画面を返す。
/// 返り値の ID は投稿の並びの順。
fn window_harness() -> (
    Harness<'static, TanacodeApp>,
    usize,
    Vec<String>,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let (dir, root) = sample_workspace();
    let data = tempfile::tempdir().unwrap();
    let mut sample = sample_app(&root);
    let ids = long_posts(&mut sample, 2000);
    let writer = Member::Agent(
        sample.core.agents[index_of(&sample, "reviewer")]
            .key
            .clone(),
    );
    sample.core.channels[0].post(
        writer,
        "301 件目への返信: 前の確かめの続きです。".to_owned(),
        Some(ids[300].clone()),
        vec![],
    );
    let last = sample.core.channels[0].posts.last().unwrap().id.clone();
    sample.core.channels[0]
        .read
        .set(channel::ReadPlace::Top, last);
    // 書き手は人にする（写真用のエージェントは保存しない画面で作った物で、保存する画面へ移しても同じ鍵では戻らない
    // ため、開き直すと書き手の名前が出ない。写真で見たいのは窓の動き）。
    sample.core.channels[0].posts.update_each(
        |_| true,
        |post| {
            post.author = Member::User;
            true
        },
    );
    let settings = sample.core.settings.clone();
    let mut store = TanacodeApp::with_store(
        &egui::Context::default(),
        settings.clone(),
        true,
        Some(data.path().to_path_buf()),
    );
    std::mem::swap(&mut store.core.channels, &mut sample.core.channels);
    std::mem::swap(&mut store.core.agents, &mut sample.core.agents);
    store.save_all();
    drop(store);
    let mut app = TanacodeApp::with_store(
        &egui::Context::default(),
        settings,
        true,
        Some(data.path().to_path_buf()),
    );
    // 読み直した並びは作った時刻の順なので、長いチャンネルを ID で探す。
    let long = (0..app.core.channels.len())
        .find(|&index| {
            app.core.channels[index]
                .posts
                .iter()
                .any(|post| post.id == ids[0])
        })
        .unwrap();
    app.select_channel(long);
    side(&mut app, WorkbenchTab::Overview);
    let mut h = harness(app);
    window_steps(&mut h, 3);
    assert!(
        h.state().core.channels[long].posts.first() > 0,
        "窓が縮まない"
    );
    (h, long, ids, dir, data)
}

/// 本物の窓と同じく、裏の糸の答えを受け取りながら何フレームか描く。
fn window_steps(h: &mut Harness<'static, TanacodeApp>, frames: usize) {
    for _ in 0..frames {
        h.state_mut().finish_window_jobs();
        h.step();
    }
}

/// 窓の 4 枚: 開いて窓の頭まで戻したところ（窓の頭の行の日付の区切りと、その上の空け場所）・上へ戻して前を
/// 読み足したところ（見ていた投稿は動かない）・窓より前の投稿へ飛んだところ・根が窓より前のスレッドを開いた
/// ところ。
#[test]
#[ignore]
fn screenshots_window() {
    {
        let (mut h, long, ids, _dir, _data) = window_harness();
        let head = h.state().core.channels[long].posts.first();
        h.state_mut().scroll_to_post = Some(ids[head].clone());
        window_steps(&mut h, 12);
        shoot(&mut h, "02u-channel-window-head");
        h.state_mut().widen_for_spacer(long);
        window_steps(&mut h, 12);
        assert!(h.state().core.channels[long].posts.first() < head);
        shoot(&mut h, "02v-channel-window-prepended");
    }
    {
        let (mut h, long, ids, _dir, _data) = window_harness();
        let channel = h.state().core.channels[long].id.clone();
        h.state_mut().open_place(&crate::inbox::Place::Post {
            channel,
            root: None,
            post: ids[900].clone(),
        });
        window_steps(&mut h, 12);
        assert!(h.state().core.channels[long].find(&ids[900]).is_some());
        shoot(&mut h, "02w-channel-window-jump");
    }
    {
        let (mut h, long, ids, _dir, _data) = window_harness();
        h.state_mut().open_thread(ids[300].clone());
        window_steps(&mut h, 12);
        assert!(h.state().core.channels[long].find(&ids[300]).is_some());
        shoot(&mut h, "02x-thread-window-root");
    }
}

/// 長いチャンネルの一番下と、真ん中まで送ったところ（見えない行は描かずに、高さだけを空ける）。
/// 3 枚目は 2,000 件（1 フレームに測れる 400 行より多い）で、開いてすぐ遠くの投稿へ送ったところ
/// （まだ測っていない行が残るうちは見積もりの高さを使い、測り終えるまで送り直す）。
#[test]
#[ignore]
fn screenshots_long_channel() {
    shoot_acting(
        "02t-channel-long-jump-while-measuring",
        |app, _| {
            let ids = long_posts(app, 2000);
            app.scroll_to_post = Some(ids[700].clone());
            side(app, WorkbenchTab::Overview);
        },
        |_| {},
    );
    shoot_acting(
        "02r-channel-long-bottom",
        |app, _| {
            long_posts(app, 400);
            side(app, WorkbenchTab::Overview);
        },
        |h| {
            for _ in 0..6 {
                h.step();
            }
        },
    );
    shoot_acting(
        "02s-channel-long-middle",
        |app, _| {
            let ids = long_posts(app, 400);
            app.scroll_to_post = Some(ids[200].clone());
            side(app, WorkbenchTab::Overview);
        },
        |h| {
            for _ in 0..6 {
                h.step();
            }
        },
    );
}

/// チャンネルを上へ戻して読んでいる間に、新しい投稿が 3 件届いたところ（一覧の右下に「最新へ戻る ↓」と数の印）。
#[test]
#[ignore]
fn screenshots_jump_to_latest() {
    shoot_acting(
        "02e-channel-jump-to-latest",
        |app, root| {
            image_posts(app, root);
            side(app, WorkbenchTab::Overview);
        },
        |h| {
            h.hover_at(egui::pos2(600.0, 400.0));
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 600.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
            });
            for _ in 0..10 {
                h.step();
            }
            let app = h.state_mut();
            let reviewer = index_of(app, "reviewer");
            let reviewer = Member::Agent(app.core.agents[reviewer].key.clone());
            let channel = &mut app.core.channels[0];
            for text in [
                "PDF のフッターの注を直しました。",
                "テストを流し直して、すべて通りました。",
                "レビューは以上です。マージして大丈夫です。",
            ] {
                channel.post(reviewer.clone(), text.to_owned(), None, vec![]);
            }
            h.step();
        },
    );
}

/// メンバーの窓で、マスターでないメンバー（@coder）の行に乗せ、チャンネルマスターにするボタン（王冠）の
/// ツールチップを出した形。`busy` なら @coder を作業中にして、王冠が押せない形と理由のツールチップを撮る。
fn shoot_member_swap(name: &str, busy: bool) {
    shoot_acting(
        name,
        |app, _| {
            // 見本では worktree を用意している途中なので、用意を終えた形にする（途中は交代できない）。
            let coder = index_of(app, "coder");
            let key = app.core.agents[coder].key.clone();
            app.core.preparing_worktrees.remove(&key);
            app.core.preparing_notes.remove(&key);
            app.core.agents[coder].busy = busy;
            app.members_open = Some(app.core.channels[0].id.clone());
        },
        |h| {
            use egui_kittest::kittest::Queryable;
            // 行と王冠は、表の字ではなくエージェントの名前と文言のキーから探す。
            let (row, tip) = {
                let app = h.state();
                let coder = index_of(app, "coder");
                let tip = if busy {
                    "master_swap_busy"
                } else {
                    "master_swap"
                };
                (
                    format!("@{}", app.core.agents[coder].name),
                    app.core.l.t(tip),
                )
            };
            // 窓の中の行（左の一覧の同じ名前の行より後に描く）。
            h.query_all_by_label(&row).last().unwrap().hover();
            h.step();
            h.step();
            h.query_all_by_label(&tip).next().unwrap().hover();
            // ツールチップは乗せて少し待ってから出る。
            for _ in 0..60 {
                h.step();
            }
        },
    );
}

#[test]
#[ignore]
fn screenshots_member_swap() {
    shoot_member_swap("07s-dialog-members-make-master", false);
    shoot_member_swap("07t-dialog-members-make-master-busy", true);
}

/// オフラインのエージェント（CLI を閉じている）。左の一覧の行に電源のアイコンと「オフライン」、
/// 見出しの右に電源のボタン（押すとオンラインにする）。作業中の @coder はオフラインと出さない。
#[test]
#[ignore]
fn screenshots_agent_offline() {
    shoot_with("04p-agent-offline", |app, _| {
        coder_conversation(app);
        // @master は Claude Code の接続。@reviewer の Codex も立ち上げたままにできるので、CLI を起こしていなければ
        // 同じくオフラインと出る。
        let master = index_of(app, "master");
        app.select_agent(master);
        app.core.agents[master].items.push(ChatItem::User(
            "請求書の税率の扱いを見直してください。".to_owned(),
        ));
    });
}

/// 手でオンラインにして、CLI を起こしている途中（つないでいます）。@master の行に動いている印と「つないでいます…」、
/// 見出しの電源のボタンは押せない（乗せると「つないでいます…」）。
#[test]
#[ignore]
fn screenshots_agent_connecting() {
    shoot_with("04q-agent-connecting", |app, _| {
        coder_conversation(app);
        let master = index_of(app, "master");
        app.select_agent(master);
        app.core.agents[master].items.push(ChatItem::User(
            "請求書の税率の扱いを見直してください。".to_owned(),
        ));
        // 起こしている途中の札を持ったままにする（写真のあいだ、つないでいる形を保つ）。
        let ticket = app.core.agents[master].live.begin_warming().unwrap();
        std::mem::forget(ticket);
    });
}

/// 設定の一般のページの「使わずにオフラインにするまで」（選ぶ一覧を開いた形）。
#[test]
#[ignore]
fn screenshots_settings_live_idle() {
    shoot_acting(
        "08o-settings-live-idle",
        |app, _| app.settings_page = Some(SettingsPage::General),
        |h| {
            let label = {
                let app = h.state();
                app.core.l.t("live_idle_minutes").replace("{minutes}", "30")
            };
            h.query_all_by_label(&label).next().unwrap().scroll_to_me();
            for _ in 0..10 {
                h.step();
            }
            h.query_all_by_label(&label).next().unwrap().click();
            for _ in 0..10 {
                h.step();
            }
        },
    );
}

/// Remote Control でつながっているエージェント。左の一覧の @master のアイコンの左下にスマホの印、乗せると
/// 「Remote Control でつながっています」。
#[test]
#[ignore]
fn screenshots_agent_remote_connected() {
    shoot_acting(
        "04r-agent-remote-connected",
        |app, _| {
            coder_conversation(app);
            let master = index_of(app, "master");
            // CLI は立ち上げたまま（オンライン）で、Remote Control でつながっている。
            let live = app.core.agents[master].live.clone();
            let (_, epoch) = live.take();
            live.put(crate::provider::LiveProcess::Test, epoch);
            live.fake_remote(true, false);
            // 使わない時間の見回りに閉じられないよう、今使ったことにする。
            app.core.agents[master].last_active = crate::store::now_secs();
        },
        |h| {
            h.query_all_by_label("@master").next().unwrap().hover();
            // ツールチップは乗せて少し待ってから出る。
            for _ in 0..60 {
                h.step();
            }
        },
    );
}

/// スマホ・claude.ai から来た依頼を引き取った会話。補足の行「Remote Control: スマホ・claude.ai から依頼が来ました」
/// （文は出さない）のあとに、人の発言の吹き出しに依頼の文が 1 回だけ入り、確認を通ったツール（書き込み 2 つ）と
/// 答えが続く。日本語と英語。
#[test]
#[ignore]
fn screenshots_agent_remote_request() {
    shoot_with("04s-agent-remote-request", |app, _| {
        remote_request_conversation(
            app,
            "請求書の税率を 10% にそろえて、テストを足しておいて",
            "`src/tax.ts` の税率を `settings.taxRate`（10%）から読むようにし、`tax.test.ts` にテストを足しました。",
        );
    });
    shoot_with("04s-agent-remote-request-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        remote_request_conversation(
            app,
            "Make the invoice tax rate 10% everywhere and add a test",
            "`src/tax.ts` now reads the rate from `settings.taxRate` (10%), and I added a test in `tax.test.ts`.",
        );
    });
}

/// master が、スマホ・claude.ai から来た依頼を引き取って答えた会話（`screenshots_agent_remote_request`）。
fn remote_request_conversation(app: &mut TanacodeApp, prompt: &str, answer: &str) {
    let master = index_of(app, "master");
    app.select_agent(master);
    let live = app.core.agents[master].live.clone();
    let (_, epoch) = live.take();
    live.put(crate::provider::LiveProcess::Test, epoch);
    live.fake_remote(true, false);
    app.core.agents[master].last_active = crate::store::now_secs();
    let agent = &mut app.core.agents[master];
    // 答えの上に出す送り手の名前（接続とモデル）。
    agent.current_label = "Claude Code · claude-opus-5-5".to_owned();
    agent.items.push(ChatItem::Aside(crate::aside::Aside::keyed(
        crate::aside::AsideKind::Remote,
        "remote_prompt",
        "",
    )));
    agent.items.push(ChatItem::User(prompt.to_owned()));
    let edit = |id: &str, name: &str, kind: ToolKind, file: &str| {
        [
            UiEvent::ToolStarted {
                id: id.to_owned(),
                name: name.to_owned(),
                kind,
                summary: file.to_owned(),
                file: Some(file.to_owned()),
                arguments: Default::default(),
            },
            UiEvent::ToolFinished {
                id: id.to_owned(),
                output: "ok".to_owned(),
                is_error: false,
                patch: None,
            },
        ]
    };
    let events = edit("1", "edit_workspace_file", ToolKind::Edit, "src/tax.ts")
        .into_iter()
        .chain(edit(
            "2",
            "write_workspace_file",
            ToolKind::Edit,
            "src/tax.test.ts",
        ))
        .chain([UiEvent::Delta(answer.to_owned())]);
    for event in events {
        app.core.agents[master].tx.send(event).unwrap();
    }
    app.handle_events(0.0);
    // 確認を通って動いたツールの行が見えるよう、ツールのまとまりを開いておく。
    let agent = &mut app.core.agents[master];
    let view = app.agent_views.of_mut(&agent.key);
    if let Some(at) = agent
        .items
        .iter()
        .position(|item| matches!(item, ChatItem::Tools(_)))
    {
        view.open_groups.insert(at);
    }
}

/// Claude Code の接続を直す欄の「Remote Control を有効にする」（入れた形。スマホのアイコン・説明 1 行・乗せた詳しい説明）。
#[test]
#[ignore]
fn screenshots_settings_remote_control() {
    shoot_acting(
        "08p-settings-remote-control",
        |app, _| {
            let mut work = app.core.settings.connections[0].clone();
            work.remote_control = true;
            app.connection_form = Some(ConnectionForm {
                editing: Some(work.id.clone()),
                name: work.name.clone(),
                kind: work.kind,
                base_url: String::new(),
                key: String::new(),
                claude_dir: work.claude_dir.clone(),
                color: work.color,
                remote_control: work.remote_control,
                cli_mcp: false,
                server: work.server.clone(),
                error: None,
            });
            app.settings_page = Some(SettingsPage::Connections);
        },
        |h| {
            let label = h.state().core.l.t("remote_control");
            h.query_all_by_label(&label).next().unwrap().scroll_to_me();
            for _ in 0..10 {
                h.step();
            }
            h.query_all_by_label(&label).next().unwrap().hover();
            // ツールチップは乗せて少し待ってから出る。
            for _ in 0..60 {
                h.step();
            }
        },
    );
}

/// 人が「止める」を押して、CLI がターンを終えるのを待っている間（会話の「止めています…」と、左の一覧の行の印）。
#[test]
#[ignore]
fn screenshots_agent_stopping() {
    shoot_with("04o-agent-stopping", |app, _| {
        let coder = coder_conversation(app);
        let (handle, _token) = runtime::cancel_pair();
        handle.cancel();
        app.core.agents[coder].cancel = Some(handle);
    });
}

/// メンバーの窓のマスターの行の下の 2 つの設定。「メンション以外にも反応する」を入にし、その情報アイコンに乗せた形。
#[test]
#[ignore]
fn screenshots_master_toggles() {
    shoot_acting(
        "07u-dialog-members-master-toggles",
        |app, _| {
            app.core.channels[0].master_hears_all = true;
            app.members_open = Some(app.core.channels[0].id.clone());
        },
        |h| {
            use egui_kittest::kittest::Queryable;
            // チェックの行（文言のキーから探す）の右端の情報アイコンに乗せる。情報アイコンは、窓の × と同じ列にある。
            let (label, close) = {
                let l = &h.state().core.l;
                (l.t("master_hears_all_toggle"), l.t("close"))
            };
            let row = h.query_all_by_label(&label).next().unwrap().rect();
            let x = h
                .query_all_by_label(&close)
                .last()
                .unwrap()
                .rect()
                .center()
                .x;
            // アイコンは題の行の高さにある（説明が付くと、行全体の真ん中より上になる）。
            let y = row.top() + tokens::TextRole::Body.line_height() / 2.0;
            h.hover_at(egui::pos2(x, y));
            h.step();
            for _ in 0..60 {
                h.step();
            }
        },
    );
}

/// ブラウザのタブを、スマホの遠隔の画面に映している間の知らせ（出しているタブを映している。偽のブラウザで開く）。
#[test]
#[ignore]
fn screenshots_browser_mirroring() {
    shoot_with("06k-browser-mirroring", |app, root| {
        side(app, WorkbenchTab::Explorer);
        app.center = WorkbenchTab::Browser;
        app.tab = WorkbenchTab::Browser;
        app.core.browsers = crate::browser::Browsers::with_launcher(
            crate::browser::tests::fake_launcher(),
            root.join(".shots"),
        );
        let key = app.agent().key.clone();
        let handle = app.core.rt.handle().clone();
        handle.block_on(app.core.browsers.call(
            &key,
            "browser_navigate",
            &serde_json::json!({ "url": "http://localhost:3000/" }),
        ));
        let targets = handle
            .block_on(app.core.browsers.mirror_tabs(&key))
            .into_iter()
            .map(|tab| tab.target)
            .collect();
        app.core.remote_app.link().mirrored.set(targets);
    });
}

/// ブラウザのツールバー: ページの幅を「スマホ」にし、コンソールのエラー 3 件の印が出ている形。
/// 狭い右の広い所（1440 の窓）では右の操作を「…」に畳み、広い所（1920 の窓）では並べる。どちらも URL が読める。
#[test]
#[ignore]
fn screenshots_browser_width_errors() {
    shoot_with("06l-browser-width-errors", prepare_browser_width_errors);
    shoot_with_width(
        "06m-browser-width-errors-wide",
        WIDE_WIDTH,
        prepare_browser_width_errors,
    );
    shoot_with_width(
        "06n-browser-width-errors-narrowest",
        NARROWEST_WIDTH,
        prepare_browser_width_errors,
    );
}

/// 広い窓で撮るときの幅。
const WIDE_WIDTH: f32 = 1920.0;
/// ブラウザの列がいちばん狭く（右の列の下限 `COL_SIDE_MIN` ほどに）なる窓の幅。
const NARROWEST_WIDTH: f32 = 1332.0;

/// ブラウザ: チャンネルマスターがページをクリックしている間の「@master が操作中 · クリック」の帯。
#[test]
#[ignore]
fn screenshots_browser_operating() {
    shoot_with_width("06o-browser-operating", WIDE_WIDTH, |app, root| {
        side(app, WorkbenchTab::Explorer);
        app.center = WorkbenchTab::Browser;
        app.tab = WorkbenchTab::Browser;
        app.core.browsers = crate::browser::Browsers::with_launcher(
            crate::browser::tests::fake_launcher(),
            root.join(".shots"),
        );
        let key = app.agent().key.clone();
        let handle = app.core.rt.handle().clone();
        handle.block_on(app.core.browsers.call(
            &key,
            "browser_navigate",
            &serde_json::json!({ "url": "http://localhost:3000/" }),
        ));
        app.core
            .browsers
            .hold_activity_for_test(&key, crate::browser::BrowserTool::Click);
    });
}

/// ブラウザ: 「要素を選ぶ」が入（紫）で選んでいる途中のツールバーと、前に選んだ要素の文と画像を添えた
/// チャンネルの入力欄。
#[test]
#[ignore]
fn screenshots_browser_pick() {
    shoot_with_width("06p-browser-pick", WIDE_WIDTH, |app, root| {
        side(app, WorkbenchTab::Explorer);
        app.center = WorkbenchTab::Browser;
        app.tab = WorkbenchTab::Browser;
        app.core.browsers = crate::browser::Browsers::with_launcher(
            crate::browser::tests::fake_launcher(),
            root.join(".shots"),
        );
        let key = app.agent().key.clone();
        let handle = app.core.rt.handle().clone();
        // `hold` のページでは、偽のブラウザは選ぶまで答えないので、選んでいる途中のままになる。
        handle.block_on(app.core.browsers.call(
            &key,
            "browser_navigate",
            &serde_json::json!({ "url": "http://localhost:3000/hold" }),
        ));
        app.core.browsers.watch(&handle, &key, None, None);
        let script = crate::browser_act::picker_script("#9083cf", "#111111");
        app.core.browsers.start_pick(&handle, script);
        let element = crate::browser_act::PickedElement::from_value(&serde_json::json!({
            "url": "http://localhost:3000/invoice",
            "selector": "main > section.total > button.pay",
            "text": "支払う ¥12,800",
            "html": "<button class=\"pay\">支払う ¥12,800</button>",
            "rect": { "x": 0, "y": 0, "width": 160, "height": 40 },
            "viewport": { "width": 800, "height": 600 },
        }))
        .unwrap();
        app.send_picked(crate::browser::Picked {
            element,
            image: Some(sample_png(176, 56, 0)),
        });
        // 撮る前にページを開いたツールの「操作中」は出さず、CEF のビューの代わりに見本のページを描く。
        app.core.browsers.forget_activity_for_test();
        app.screenshot_page = Some(paint_sample_page);
    });
}

/// 見本のページ（請求書の画面）と、要素を選ぶ式がページに出す枠と札（乗せている「支払う」のボタン）。
/// 画面の写真で、CEF のビューの代わりに描く。
fn paint_sample_page(ui: &mut Ui, rect: egui::Rect) {
    use egui::{Align2, Color32, CornerRadius, FontId, Stroke, StrokeKind, pos2, vec2};
    let painter = ui.painter_at(rect);
    painter.rect_filled(
        rect,
        CornerRadius::ZERO,
        Color32::from_rgb(0xf7, 0xf7, 0xf5),
    );
    let ink = Color32::from_rgb(0x22, 0x22, 0x22);
    let muted = Color32::from_rgb(0x77, 0x77, 0x77);
    let left = rect.left() + 48.0;
    let mut y = rect.top() + 40.0;
    painter.text(
        pos2(left, y),
        Align2::LEFT_TOP,
        "請求書 #2024-118",
        FontId::proportional(22.0),
        ink,
    );
    y += 44.0;
    for (item, price) in [
        ("デザイン 3 画面", "¥9,000"),
        ("修正 2 回", "¥2,800"),
        ("送料", "¥1,000"),
    ] {
        painter.text(
            pos2(left, y),
            Align2::LEFT_TOP,
            item,
            FontId::proportional(15.0),
            ink,
        );
        painter.text(
            pos2(left + 360.0, y),
            Align2::RIGHT_TOP,
            price,
            FontId::proportional(15.0),
            ink,
        );
        y += 30.0;
    }
    painter.line_segment(
        [pos2(left, y + 4.0), pos2(left + 360.0, y + 4.0)],
        Stroke::new(1.0, muted),
    );
    y += 16.0;
    painter.text(
        pos2(left, y),
        Align2::LEFT_TOP,
        "合計",
        FontId::proportional(16.0),
        muted,
    );
    painter.text(
        pos2(left + 360.0, y),
        Align2::RIGHT_TOP,
        "¥12,800",
        FontId::proportional(16.0),
        ink,
    );
    y += 44.0;
    let button = egui::Rect::from_min_size(pos2(left + 200.0, y), vec2(160.0, 40.0));
    painter.rect_filled(
        button,
        CornerRadius::same(6),
        Color32::from_rgb(0x2f, 0x6f, 0xeb),
    );
    painter.text(
        button.center(),
        Align2::CENTER_CENTER,
        "支払う ¥12,800",
        FontId::proportional(15.0),
        Color32::WHITE,
    );
    // 要素を選ぶ式の枠（IDE の色・15% の塗り）と札（IDE の地に塗りの上の字）。
    let accent = crate::theme::IDE;
    painter.rect(
        button,
        CornerRadius::same(3),
        accent.gamma_multiply(0.15),
        Stroke::new(1.5, accent),
        StrokeKind::Outside,
    );
    let label = "button.pay  160×40";
    let galley = painter.layout_no_wrap(
        label.to_owned(),
        FontId::monospace(11.0),
        crate::theme::TEXT_ON_FILL,
    );
    let tag = egui::Rect::from_min_size(
        pos2(button.left(), button.top() - 22.0),
        galley.size() + vec2(12.0, 4.0),
    );
    painter.rect_filled(tag, CornerRadius::same(4), accent);
    painter.galley(tag.min + vec2(6.0, 2.0), galley, crate::theme::TEXT_ON_FILL);
}

fn prepare_browser_width_errors(app: &mut TanacodeApp, root: &std::path::Path) {
    {
        side(app, WorkbenchTab::Explorer);
        app.center = WorkbenchTab::Browser;
        app.tab = WorkbenchTab::Browser;
        app.core.browsers = crate::browser::Browsers::with_launcher(
            crate::browser::tests::fake_launcher(),
            root.join(".shots"),
        );
        let key = app.agent().key.clone();
        let handle = app.core.rt.handle().clone();
        handle.block_on(app.core.browsers.call(
            &key,
            "browser_navigate",
            &serde_json::json!({ "url": "http://localhost:3000/" }),
        ));
        handle.block_on(app.core.browsers.call(
            &key,
            "browser_set_viewport",
            &serde_json::json!({ "width": "mobile" }),
        ));
        for error in [
            "TypeError: Cannot read properties of undefined (reading 'rate')",
            "Failed to load resource: 404 (http://localhost:3000/missing.js)",
            "Uncaught ReferenceError: withTax is not defined",
        ] {
            app.core.browsers.push_console_error_for_test(&key, error);
        }
    }
}

/// 入力欄に `/mcp` と打ったところ。つないだ MCP サーバーの prompts が、`/mcp__サーバー__プロンプト` の候補に、サーバーと
/// 引数（必須は <名前>、ほかは [名前]）と説明を添えて出る。サーバーは作り物で、プロセスも通信も使わない。
#[test]
#[ignore]
fn screenshots_mcp_prompts() {
    shoot_with("05v-mcp-prompts-slash", |app, _root| {
        let coder = coder_conversation(app);
        let root = app.core.agents[coder].workspace.clone().unwrap();
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers": {"github": {"type": "http", "url": "https://mcp.github.example/mcp"}}}"#,
        )
        .unwrap();
        let config = mcp::load(&root);
        let hub = Arc::new(mcp::McpHub::default());
        hub.connected_for_test(config.servers[0].clone(), Vec::new());
        hub.set_prompts_for_test(
            "github",
            vec![
                serde_json::json!({"name": "pr_review", "description": "PR の差分を読んで指摘する", "arguments": [{"name": "pr", "required": true}, {"name": "focus"}]}),
                serde_json::json!({"name": "release_notes", "description": "前のタグからの変更をまとめる", "arguments": [{"name": "since"}]}),
                serde_json::json!({"name": "triage"}),
            ],
        );
        app.core.agents[coder].mcp = hub;
        app.core.agents[coder].busy = false;
        app.agent_view_mut(coder).input = "/mcp".to_owned();
    });
}

/// 入力欄に `@` と打ったところ。ファイルと並べて、つないだ MCP サーバーの resources が `@サーバー:URI` の候補に、
/// サーバー・名前・説明を添えて出る。サーバーは作り物で、プロセスも通信も使わない。
#[test]
#[ignore]
fn screenshots_mcp_resource_mentions() {
    shoot_with("05z-mcp-resource-mentions", |app, _root| {
        let coder = coder_conversation(app);
        let root = app.core.agents[coder].workspace.clone().unwrap();
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers": {"github": {"type": "http", "url": "https://mcp.github.example/mcp"}}}"#,
        )
        .unwrap();
        let config = mcp::load(&root);
        let hub = Arc::new(mcp::McpHub::default());
        hub.connected_for_test(config.servers[0].clone(), Vec::new());
        hub.set_resources_for_test(
            "github",
            vec![
                serde_json::json!({"uri": "issue://123", "name": "税率の計算がずれる", "description": "請求書の合計が 1 円ずれる"}),
                serde_json::json!({"uri": "issue://128", "name": "設定の画面で税率を変えたい"}),
                serde_json::json!({"uri": "repo://invoice/README.md", "name": "README.md"}),
            ],
        );
        app.core.agents[coder].mcp = hub;
        app.core.agents[coder].mcp_opened = Some(root);
        app.core.agents[coder].busy = false;
        app.agent_view_mut(coder).input = "この不具合を見て @i".to_owned();
    });
}

/// 画像でないファイルを添えた形: 投稿のカードと入力欄のチップ（写している途中・写し終えた・画像と混ぜた物）と、
/// エージェントとの 1 対 1 の会話のカード。どれも架空の中身で、置き場は一時フォルダ。
#[test]
#[ignore]
fn screenshots_attached_files() {
    let store = tempfile::tempdir().unwrap();
    let dir = store.path().join(crate::post_image::DIR);
    std::fs::create_dir_all(&dir).unwrap();
    let put = |name: &str, head: &[u8], size: usize| {
        let mut data = head.to_vec();
        data.resize(size.max(head.len()), b' ');
        std::fs::write(dir.join(name), data).unwrap();
        name.to_owned()
    };
    let picture = "sample-1.png".to_owned();
    std::fs::write(dir.join(&picture), sample_png(640, 400, 0)).unwrap();
    let files = vec![
        picture,
        put(
            "post-1~請求書の税率ごとの小計_2026年12月分_確認用.xlsx",
            b"PK\x03\x04",
            48_210,
        ),
        put("post-2~invoice-sample.pdf", b"%PDF-1.7\n", 1_320_400),
        "post-3~消したファイル.zip".to_owned(),
    ];
    let csv = put("draft-1~tax-rates.csv", b"rate,total\n", 2_150);
    let chat = vec![put("chat-1~server.log", b"[info] start\n", 6_420_000)];
    for (name, japanese) in [
        ("02y-channel-attached-files", true),
        ("02y-channel-attached-files-en", false),
    ] {
        let (dir, files, csv) = (dir.clone(), files.clone(), csv.clone());
        shoot_with(name, move |app, root| {
            app.core.l = L10n::load(japanese);
            app.update_public();
            app.core.post_images_dir = Some(dir.clone());
            let channel = &mut app.core.channels[0];
            channel.post(
                Member::User,
                "先月分の表と見本です。小計の列を見てください。".to_owned(),
                None,
                vec![],
            );
            let post = channel.posts.last_mut().unwrap();
            post.images = files;
            post.created_at = now() - 20;
            let key = ComposerKey::Channel(channel.id.clone());
            let movie = crate::post_file::Info {
                kind: crate::post_file::Kind::Video,
                size: 1_840_000_000,
                text: false,
            };
            app.attachments.insert(
                key,
                vec![
                    Attachment::Image(crate::attachment::Image {
                        name: "shot.png".to_owned(),
                        media_type: "image/png",
                        data: sample_png(96, 96, 1),
                    }),
                    Attachment::File(crate::post_file::Copying::stored(&dir, &csv).unwrap()),
                    Attachment::File(crate::post_file::Copying::halfway(
                        "操作の録画.mov",
                        movie,
                        790_000_000,
                    )),
                ],
            );
            side(app, WorkbenchTab::Overview);
            open_file(app, root, "README.md");
        });
    }
    shoot_with("04u-agent-attached-files", |app, root| {
        app.core.post_images_dir = Some(dir.clone());
        let writer = index_of(app, "writer");
        app.select_agent(writer);
        let agent = &mut app.core.agents[writer];
        agent.items.clear();
        agent.items.push(ChatItem::User(
            "起動が遅い原因を、このログから探してください。".to_owned(),
        ));
        agent.items.push(ChatItem::AttachedFiles(chat.clone()));
        agent.items.push(ChatItem::Assistant {
            label: "Claude Code · claude-sonnet-5-5".to_owned(),
            text: "ログを読みました。設定の読み込みが 3 回走っています。".to_owned(),
        });
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "src/tax.ts");
    });
    // 写して添えた画像を拡大した窓。切れていないかが分かるよう、画像の四辺に色の縁を付ける（縦に長い画像が、上の見出しと
    // 下の操作の帯の間に収まる）。
    let framed = "post-4~framed.png".to_owned();
    image::RgbImage::from_fn(900, 1400, |x, y| {
        let edge = 24;
        if y < edge {
            image::Rgb([0xe0, 0x50, 0x50])
        } else if y >= 1400 - edge {
            image::Rgb([0x50, 0xb0, 0x60])
        } else if x < edge || x >= 900 - edge {
            image::Rgb([0x50, 0x80, 0xe0])
        } else {
            image::Rgb([0xec, 0xec, 0xec])
        }
    })
    .save(dir.join(&framed))
    .unwrap();
    shoot_with("02z-attached-image-viewer", |app, _| {
        app.core.post_images_dir = Some(dir.clone());
        let channel = &mut app.core.channels[0];
        let post = channel.post(Member::User, "縦に長い見本です。".to_owned(), None, vec![]);
        channel.posts.last_mut().unwrap().images = vec![framed, "sample-1.png".to_owned()];
        app.viewing_image = Some((channel.id.clone(), post, 0));
    });
}

/// エージェントの入力欄に、長いログを貼り付けたところ（本文に展開せず「n 行」のチップにまとめる。添付の画像と同じ並び）。
#[test]
#[ignore]
fn screenshots_paste_chips() {
    let short = "このテストの失敗を直して。ログを貼ります".to_owned();
    // 長い下書き。低いウィンドウ（`SHOTS_HEIGHT=600`）でも、確認のカードのボタンと送信のボタンが見える。
    let long = (1..=10)
        .map(|n| format!("{n}. 失敗したテストを直す"))
        .collect::<Vec<_>>()
        .join("\n");
    for (name, draft) in [
        ("04c-agent-composer-paste", short),
        ("04ca-agent-composer-long-draft", long),
    ] {
        shoot_paste_chips(name, draft);
    }
}

fn shoot_paste_chips(name: &str, draft: String) {
    shoot_with(name, |app, root| {
        let coder = coder_conversation(app);
        app.core.agents[coder].busy = false;
        app.agent_view_mut(coder).input = draft;
        let key = ComposerKey::Agent(app.core.agents[coder].key.clone());
        app.attachments.insert(
            key.clone(),
            vec![Attachment::Image(crate::attachment::Image {
                name: "failure.png".to_owned(),
                media_type: "image/png",
                data: sample_png(96, 96, 200),
            })],
        );
        let log: String = (1..=42)
            .map(|n| format!("FAIL src/tax.test.ts > 税率 > 設定の値を使う ({n})\n"))
            .collect();
        let diff: String = (1..=8)
            .map(|n| format!("- const RATE = 0.08; // {n}\n"))
            .collect();
        app.pastes.insert(key, vec![log, diff]);
        side(app, WorkbenchTab::Explorer);
        open_file(app, root, "src/tax.ts");
    });
}

/// 作業中の coder（確認のカードは片付いている）に、`queued` を順に送り、入力欄に `input` を書いた形。`queued` の 2 つ目には
/// 画像を添える。
fn working_composer(app: &mut TanacodeApp, queued: &[&str], input: &str) {
    let coder = coder_conversation(app);
    app.core.agents[coder].pending_permission = None;
    let store = std::env::temp_dir().join("tanacode-ex-queue-screenshots");
    std::fs::create_dir_all(&store).unwrap();
    app.core.post_images_dir = Some(store);
    let key = ComposerKey::Agent(app.core.agents[coder].key.clone());
    for (index, text) in queued.iter().enumerate() {
        if index == 1 {
            let image = crate::attachment::Image {
                name: "税率の画面.png".to_owned(),
                media_type: "image/png",
                data: sample_png(96, 96, 1),
            };
            app.attachments
                .insert(key.clone(), vec![Attachment::Image(image)]);
        }
        app.agent_view_mut(coder).input = (*text).to_owned();
        app.send(0.0);
    }
    app.agent_view_mut(coder).input = input.to_owned();
}

/// 撮った写し `name` から、点の単位の枠 `area` を切り抜いて `<name>-crop.png` に残します（撮らない場面なら何もしない）。
fn crop(name: &str, area: egui::Rect) {
    if !wanted(name) {
        return;
    }
    let path = out_dir().join(format!("{name}.png"));
    let image = image::open(&path).unwrap();
    let scale = image.height() as f32 / shot_height();
    let px = |value: f32| (value * scale) as u32;
    image
        .crop_imm(
            px(area.left()),
            px(area.top()),
            px(area.width()),
            px(area.height()),
        )
        .save(out_dir().join(format!("{name}-crop.png")))
        .unwrap();
}

/// 作業中の入力欄: 空（中断だけ）・文あり（中断と送信）・順番待ちが複数（画像つき）・列が狭いとき。
#[test]
#[ignore]
fn screenshots_queue() {
    let queued = [
        "終わったら README の税率の説明も直して",
        "この画面の「税率」の欄も、設定から読むようにして",
        "最後に、変えた所をまとめて #invoice に投稿して",
    ];
    let area = egui::Rect::from_min_max(egui::pos2(247.0, 640.0), egui::pos2(770.0, 876.0));
    for (name, queued, input) in [
        ("10a-composer-working-empty", &queued[..0], ""),
        (
            "10b-composer-working-filled",
            &queued[..0],
            "テストも足して",
        ),
        ("10c-composer-queue", &queued[..], "あと、端数の扱いも"),
    ] {
        shoot_with(name, |app, _| working_composer(app, queued, input));
        crop(name, area);
    }
    // 会話の列を、境を引いていちばん狭く（`COL_CHAT_MIN`）する。文は長い物（1 行に収まらない）。
    let name = "10d-composer-queue-narrow";
    let long = "README の税率の説明と、設定の画面の「税率」の欄の説明と、請求書の明細の端数の書き方をそろえて直して";
    shoot_acting(
        name,
        |app, _| working_composer(app, &[long, long], "あと、端数の扱いも"),
        narrow_chat,
    );
    crop(name, area);
    // 前の作業が失敗したので、残りを止めている（見出しに、わけと「始める」）。
    let name = "10e-composer-queue-failed-narrow";
    shoot_acting(
        name,
        |app, _| {
            working_composer(app, &queued, "");
            app.agent()
                .tx
                .send(UiEvent::Failed("HTTP 500".to_owned()))
                .unwrap();
            app.handle_events(6.0);
        },
        narrow_chat,
    );
    crop(name, area);
}

/// 最適化圧縮の失敗。`manual` はボタンで始めた圧縮か（偽なら、返事のあとの自動の圧縮）、`offer` は原因を見分けられず、
/// どうするかを選んでもらうか。
fn failed_compaction(app: &mut TanacodeApp, manual: bool, offer: bool) {
    let coder = coder_conversation(app);
    app.core.agents[coder].pending_permission = None;
    let tx = app.core.agents[coder].tx.clone();
    let mut events = Vec::new();
    if manual {
        let core = &mut *app.core;
        core.agents[coder].items.push(ChatItem::Notice {
            text: core.l.t("compact_requested"),
            kind: NoticeKind::Compacted,
        });
        events.push(compact::Event::Started(compact::Trigger::Manual));
    } else {
        tx.send(UiEvent::Delta(
            "税率を `src/settings.ts` から読むようにし、テストも通りました。".to_owned(),
        ))
        .unwrap();
        events.push(compact::Event::Started(compact::Trigger::Auto {
            percent: 82,
            mid_turn: false,
        }));
    }
    events.push(compact::Event::Failed {
        error: if offer {
            "HTTP 400: Invalid request."
        } else {
            "HTTP 503: The server is overloaded. Please try again later."
        }
        .to_owned(),
        offer,
    });
    for event in events {
        tx.send(UiEvent::Compact(event)).unwrap();
    }
    tx.send(UiEvent::Finished).unwrap();
    app.handle_events(6.0);
}

/// 最適化圧縮の失敗: 返事のあとの失敗の 1 行・ボタンで始めて待てば直る失敗のとき（帯なし）・原因を見分けられない
/// ときの帯（列が狭いときも）・消去して再開する確認。
#[test]
#[ignore]
fn screenshots_compact_failed() {
    // 切り抜きは、`label` の文字の高さを中心にした 500 点四方（2 倍の画素で 1,000 ピクセル）まで。横は、確認なら文字の
    // 中心、ほかは会話の列の左端に合わせる。
    let take = |name: &str,
                (manual, offer): (bool, bool),
                label: &str,
                act: &dyn Fn(&mut Harness<'static, TanacodeApp>)| {
        if !wanted(name) {
            return;
        }
        let (_dir, root) = sample_workspace();
        let mut app = sample_app(&root);
        failed_compaction(&mut app, manual, offer);
        let label = app.core.l.t(label);
        let label = label.split('{').next().unwrap().to_owned();
        let mut h = harness(app);
        h.run_steps(3);
        act(&mut h);
        shoot(&mut h, name);
        let center = h
            .get_all_by_label_contains(&label)
            .last()
            .unwrap()
            .rect()
            .center();
        let window = h.ctx.content_rect();
        let size = egui::Vec2::splat(500.0).min(window.size());
        let mut min = center - size / 2.0;
        if h.state().resetting.is_none() {
            min.x = tokens::COL_LEFT;
        }
        let min = min.clamp(window.min, window.max - size);
        crop(name, egui::Rect::from_min_size(min, size));
    };
    let open = |h: &mut Harness<'static, TanacodeApp>| {
        let label = h.state().core.l.t("compact_reset_open");
        h.get_by_label(&label).click();
        h.run_steps(3);
    };
    let nothing = |_: &mut Harness<'static, TanacodeApp>| {};
    take(
        "10f-compact-failed-auto",
        (false, false),
        "compact_failed",
        &nothing,
    );
    take(
        "10j-compact-failed-temporary",
        (true, false),
        "compact_failed",
        &nothing,
    );
    let offered = "compact_reset_open";
    take("10g-compact-failed-offer", (true, true), offered, &nothing);
    take(
        "10h-compact-failed-offer-narrow",
        (true, true),
        offered,
        &narrow_chat,
    );
    take(
        "10i-compact-reset-confirm",
        (true, true),
        "compact_reset_detail",
        &open,
    );
}

/// 会話の列の右の境を引いて、いちばん狭くします。
fn narrow_chat(h: &mut Harness<'static, TanacodeApp>) {
    let edge = tokens::COL_LEFT + super::CHAT_WIDTH.0;
    let from = egui::pos2(edge, 400.0);
    let to = egui::pos2(edge - 200.0, 400.0);
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for event in [
        egui::Event::PointerMoved(from),
        press(from, true),
        egui::Event::PointerMoved(to),
        press(to, false),
        egui::Event::PointerMoved(egui::pos2(edge, 200.0)),
    ] {
        h.event(event);
        h.step();
    }
}

/// 「再起動して更新」を押したとき、作業中のエージェントがツールの区切りで止まるのを待つ帯。
/// 待ち始めと、上限（`update_wait::UPDATE_WAIT_LIMIT_SECS`）を過ぎて選ばせるところ。
#[test]
#[ignore]
fn screenshots_update_wait() {
    shoot_with("07n-banner-update-wait", |app, _| {
        let coder = coder_conversation(app);
        app.core.update_wait = Some(crate::update_wait::UpdateWait::new(
            0.0,
            crate::update_wait::AfterWait::Relaunch,
        ));
        // 待つ間に入力欄から送り、アップデートのあとに送るよう取っておいた依頼。
        let core = &mut *app.core;
        core.agents[coder].inbox.push_back(Delivery {
            parts: Default::default(),
            header: core.l.t("update_queued_header"),
            text: "テストも足して".to_owned(),
            prompt: "テストも足して".to_owned(),
            channel: String::new(),
            post: String::new(),
            images: Vec::new(),
            after_update: true,
            grant: None,
            skill: None,
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: Vec::new(),
            quotes: Vec::new(),
            reason: crate::store::DeliveryReason::Typed(crate::store::Typed::new(Vec::new())),
        });
    });
    // 閉じるときに更新する設定で閉じた（入れ替えて閉じ、次に開いたら続ける）。
    shoot_with("07p-banner-update-wait-quit", |app, _| {
        coder_conversation(app);
        app.core.update_wait = Some(crate::update_wait::UpdateWait::new(
            0.0,
            crate::update_wait::AfterWait::Quit,
        ));
    });
    // エージェントの restart_app で、入れ替える版が無いまま起動し直す。
    shoot_with("07q-banner-restart-wait", |app, _| {
        coder_conversation(app);
        app.core.update_wait = Some(crate::update_wait::UpdateWait::new(
            0.0,
            crate::update_wait::AfterWait::Restart,
        ));
    });
    // 前回、作業の途中でアプリが閉じた（落ちた）エージェントの、入力欄の上の「続ける」。
    shoot_with("04f-agent-interrupted-resume", |app, _| {
        let coder = coder_conversation(app);
        let stored = app.core.agents[coder].to_stored();
        app.core.agents[coder] = Agent::from_stored(99, stored, &app.core.l);
        app.select_agent(coder);
    });
    shoot_with("07o-banner-update-wait-overdue", |app, _| {
        coder_conversation(app);
        let started = -(crate::update_wait::UPDATE_WAIT_LIMIT_SECS + 120.0);
        app.core.update_wait = Some(crate::update_wait::UpdateWait::new(
            started,
            crate::update_wait::AfterWait::Relaunch,
        ));
    });
}

/// coder の会話に、考え（thinking）と補足の行（hooks の結果・警告・知らない出来事）を並べる。
/// `open` なら、最初の考えと hooks の結果を開いておく（既定は畳む）。
fn thinking_conversation(app: &mut TanacodeApp, open: bool) {
    use crate::aside::{Aside, AsideKind};
    let root_post = post_id(app, "`src/tax.ts` を直しました");
    let coder = index_of(app, "coder");
    app.select_agent(coder);
    let core = &mut *app.core;
    core.agents[coder].items.push(ChatItem::Mention {
        header: "#invoice で @master から".to_owned(),
        text: "@coder `src/tax.ts` の税率を設定で変えられるようにしてください。".to_owned(),
        post: Some((core.channels[0].id.clone(), root_post)),
    });
    app.core.agents[coder].current_label = "Claude Code · claude-sonnet-5-5".to_owned();
    let tool = |id: &str, name: &str, kind: ToolKind, summary: &str| UiEvent::ToolStarted {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        summary: summary.to_owned(),
        file: None,
        arguments: Default::default(),
    };
    let done = |id: &str, output: &str| UiEvent::ToolFinished {
        id: id.to_owned(),
        output: output.to_owned(),
        is_error: false,
        patch: None,
    };
    // 起きた順に並べる（補足の行を挟んだツールは別のまとまり）。応答の見出しは依頼の中で 1 回だけ。
    let events = [
        UiEvent::Thinking(
            "税率は `src/tax.ts` に決め打ちされている。設定の読み方を先に確かめ、`withTax` を呼ぶ側に影響が無いかを見る。\n端数の扱い（四捨五入か切り捨てか）も今の動きに合わせる。".to_owned(),
        ),
        UiEvent::Delta("今の税率の読み方を確かめます。".to_owned()),
        UiEvent::Thinking("`settings.ts` に置けば、テストでも差し替えられる。".to_owned()),
        UiEvent::Delta(
            "`src/settings.ts` に税率を置き、`withTax` を直します。".to_owned(),
        ),
        tool("1", "read_workspace_file", ToolKind::Read, "src/tax.ts"),
        done("1", "export const TAX_RATE = 0.08;"),
        UiEvent::Aside(Aside::new(
            AsideKind::Hook,
            "PostToolUse:Read",
            "stdout:\nprettier --check src/tax.ts\nsrc/tax.ts 12ms",
        )),
        tool("2", "write_workspace_file", ToolKind::Edit, "src/settings.ts"),
        done("2", "書きました"),
        UiEvent::Aside(Aside::new(
            AsideKind::Warning,
            "コンテキストの残りが 20% を切りました",
            "",
        )),
        UiEvent::Aside(Aside::unknown(
            "system/brand_new_subtype",
            &serde_json::json!({ "type": "system", "subtype": "brand_new_subtype", "detail": "…" }),
        )),
        UiEvent::Delta("`withTax` を設定から読むように直しました。".to_owned()),
    ];
    for event in events {
        app.core.agents[coder].tx.send(event).unwrap();
    }
    app.handle_events(0.0);
    if open {
        let agent = &mut app.core.agents[coder];
        let view = app.agent_views.of_mut(&agent.key);
        for (at, item) in agent.items.iter().enumerate() {
            if matches!(item, ChatItem::Thinking(_)) {
                view.open_groups.insert(at);
                break;
            }
        }
        if let Some(at) = agent.items.iter().position(
            |item| matches!(item, ChatItem::Aside(aside) if aside.kind == AsideKind::Hook),
        ) {
            view.open_groups.insert(at);
        }
    }
}

/// エージェントの会話の考え（既定で畳む）と補足の行。畳んだままの形と、押して開いた形。
#[test]
#[ignore]
fn screenshots_thinking() {
    shoot_with("04d-agent-thinking-folded", |app, _| {
        thinking_conversation(app, false);
    });
    shoot_with("04e-agent-thinking-open", |app, _| {
        thinking_conversation(app, true);
    });
}

/// coder がタスク（裏のコマンド・ワークフロー・委任）を動かしている。入力欄の上のトレイと、右の「タスク」のパネル。
fn tasks_conversation(app: &mut TanacodeApp) {
    use crate::background::JobState;
    use std::time::Duration;
    thinking_conversation(app, false);
    let coder = index_of(app, "coder");
    let key = app.core.agents[coder].key.clone();
    let tool = |id: &str, name: &str, kind: ToolKind, summary: &str| UiEvent::ToolStarted {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        summary: summary.to_owned(),
        file: None,
        arguments: Default::default(),
    };
    let agent = |label: &str, phase: &str, state: &'static str| crate::workflow::AgentState {
        label: label.to_owned(),
        phase: Some(phase.to_owned()),
        state,
        key: String::new(),
        result: None,
    };
    let events = [
        tool(
            "wf",
            crate::workflow::RUN_TOOL,
            ToolKind::Other,
            "review-changes",
        ),
        UiEvent::Workflow {
            tool_id: "wf".to_owned(),
            name: "review-changes".to_owned(),
            status: "running",
            progress: crate::workflow::Progress {
                phase: Some("Verify".to_owned()),
                logs: Vec::new(),
                agents: vec![
                    agent("review:bugs", "Review", "done"),
                    agent("review:perf", "Review", "done"),
                    agent("verify:bugs", "Verify", "running"),
                    agent("verify:perf", "Verify", "running"),
                ],
            },
        },
        tool(
            "dg",
            crate::tools::DELEGATE_TOOL,
            ToolKind::Delegate,
            "税率の端数の扱いを、ほかの請求書の画面と比べて調べる",
        ),
    ];
    for event in events {
        app.core.agents[coder].tx.send(event).unwrap();
    }
    app.handle_events(0.0);
    // 経過時間が出るよう、始めた時刻を前にずらす。
    let agent = &mut app.core.agents[coder];
    for at in 0..agent.items.len() {
        if let ChatItem::Tools(rows) = &mut agent.items[at] {
            for row in rows
                .iter_mut()
                .filter(|row| row.state == ToolState::Running)
            {
                row.started_at = Some(if row.id == "wf" { -312.0 } else { -48.0 });
            }
        }
    }
    app.core.agents[coder].busy = true;
    app.core.agents[coder].run_started = Some(-312.0);
    let (_, stop) = app.core.background.insert_for_test(
        &key,
        "npm run dev",
        Some("開発サーバー"),
        JobState::Running,
        "> invoice-app@0.1.0 dev\n> vite\n\n  VITE v6.0.0  ready in 412 ms\n  Local:   http://localhost:5173/\n",
        Duration::from_secs(1260),
    );
    std::mem::forget(stop);
    app.core.background.insert_for_test(
        &key,
        "npm test -- --watch=false",
        Some("テストを流す"),
        JobState::Exited(Some(1)),
        "FAIL src/tax.test.ts\n  ✕ 端数を切り捨てる (4 ms)\n",
        Duration::from_secs(21),
    );
    app.core.background.insert_for_test(
        &key,
        "npm run lint",
        None,
        JobState::Exited(Some(0)),
        "",
        Duration::from_secs(7),
    );
    side(app, WorkbenchTab::Tasks);
    app.task_open = Some(tasks::TaskId {
        kind: tasks::TaskKind::Workflow,
        id: "wf".to_owned(),
    });
}

/// タスクのトレイ（入力欄の上）と「タスク」のパネル（開いたワークフローのカード）。
#[test]
#[ignore]
fn screenshots_tasks() {
    shoot_with("04f-agent-tasks", |app, _| {
        tasks_conversation(app);
    });
}

/// 左の一覧の状態の印を作る: @coder は作業中（ぐるぐる）、@reviewer は裏の作業待ち（Terminal・動かない言葉）、
/// @designer はブラウザでの操作待ち（Globe `WARN`）。
fn list_state_marks(app: &mut TanacodeApp) {
    use crate::background::JobState;
    use std::time::Duration;
    tasks_conversation(app);
    let reviewer = index_of(app, "reviewer");
    let key = app.core.agents[reviewer].key.clone();
    let (_, stop) = app.core.background.insert_for_test(
        &key,
        "npm test -- --watch",
        Some("テストを見張る"),
        JobState::Running,
        "",
        Duration::from_secs(80),
    );
    std::mem::forget(stop);
    let designer = index_of(app, "designer");
    let key = app.core.agents[designer].key.clone();
    // ブラウザで頼むのは依頼の途中（作業中）なので、送るボタンではなく止めるボタンが出る形にする。
    app.core.agents[designer].busy = true;
    app.core.agents[designer].run_started = Some(-40.0);
    app.core.agents[designer].current_label = "Claude Code · claude-sonnet-5-5".to_owned();
    let answer = app.core.browsers.insert_ask_for_test(
        &key,
        1,
        "テスト用のアカウントでログインしてください",
    );
    std::mem::forget(answer);
    app.handle_events(0.0);
    // ブラウザの頼みで右の枠がブラウザに移るので、タスクのパネルに戻す。
    let coder = index_of(app, "coder");
    app.select_agent(coder);
    side(app, WorkbenchTab::Tasks);
    app.center = WorkbenchTab::Editor;
}

/// 左の一覧の状態の印（日本語・英語）と、選んでいる行（紫の地）がブラウザ待ちのとき。
#[test]
#[ignore]
fn screenshots_list_state_marks() {
    shoot_with("04g-list-state-marks", |app, _| {
        list_state_marks(app);
    });
    shoot_with("04g-list-state-marks-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        list_state_marks(app);
    });
    shoot_with("04h-list-browser-selected", |app, _| {
        list_state_marks(app);
        let designer = index_of(app, "designer");
        app.select_agent(designer);
        side(app, WorkbenchTab::Tasks);
        app.center = WorkbenchTab::Editor;
    });
}

/// coder のメモに「やること」を書き、1 つ済ませた状態にする（タスクも動かしている）。リストの ID を返す。
fn todo_conversation(app: &mut TanacodeApp) -> i64 {
    tasks_conversation(app);
    let coder = index_of(app, "coder");
    let key = app.core.agents[coder].key.clone();
    for (name, args) in [
        (
            "memo_add",
            serde_json::json!({"list": "やること", "kind": "todo", "description": "",
                "cards": [{"title": "settings.ts に税率を置く"}, {"title": "tax.ts を設定から読む"},
                          {"title": "端数の扱いをほかの画面とそろえる"}, {"title": "テストを足す"}]}),
        ),
        (
            "memo_check",
            serde_json::json!({"list": "やること", "numbers": "1"}),
        ),
    ] {
        let result = crate::memo::call(&app.core.memo, &key, name, &args);
        assert!(!result.is_error, "{}", result.content);
    }
    app.core.memo.lists(&key, false).unwrap()[0].id
}

/// 標本（`sample_app`）の 2 つ目のチャンネル「docs」の並びの番号。
const DOCS_CHANNEL: usize = 1;
/// 標本の「invoice」のメンバーのうち、@designer の番号（マスター・coder・reviewer・designer の順）。
const DESIGNER_MEMBER: usize = 3;
/// 標本の「invoice」の直下の投稿のうち、人が始めた最初の投稿（@master への頼み）の番号。
const REQUEST_POST: usize = 0;
/// 標本の「invoice」の直下の投稿のうち、@coder の「src/tax.ts を直しました」（返信 3 件のスレッド）の番号。
const TAX_POST: usize = 3;

/// 未読の形にする: 一覧の「docs」に人へのメンション 2 件（数の印）、「design」にメンションでない新しい投稿
/// （題の太字だけ）、開いている「invoice」は途中まで読んで「ここから未読」の線。人が始めたスレッドと、人が
/// 返信した @coder のスレッドに新しい返信（まとめに「新しい返信」の数の印）。
fn unread_scene(app: &mut TanacodeApp) {
    let agent_of = |app: &TanacodeApp, index: usize| {
        Member::Agent(
            app.core.agents[app
                .core
                .agent_index(&app.core.channels[index].master)
                .unwrap()]
            .key
            .clone(),
        )
    };
    let docs = DOCS_CHANNEL;
    let writer = agent_of(app, docs);
    for text in [
        "@tanaka README の章立てを見てください",
        "@tanaka 英語版も直しました",
    ] {
        app.core.channels[docs].post(writer.clone(), text.to_owned(), None, vec![Member::User]);
    }
    app.create_channel();
    let design = app.core.channels.len() - 1;
    app.core.channels[design].name = "design".to_owned();
    let designer = agent_of(app, design);
    app.core.channels[design].post(designer, "色の案を 3 つ置きました".to_owned(), None, vec![]);
    // invoice: @coder の「直しました」の手前まで読んだことにする。
    let channel = &mut app.core.channels[0];
    let top: Vec<String> = channel.top_level().map(|post| post.id.clone()).collect();
    let (request, tax) = (top[REQUEST_POST].clone(), top[TAX_POST].clone());
    assert_eq!(channel.reply_count(&tax), 3, "標本の並びが変わった");
    channel
        .read
        .set(channel::ReadPlace::Top, top[TAX_POST - 1].clone());
    // 人が始めたスレッドは、前からある返信まで読み、そのあとにマスターの返信が届いた。
    let master = Member::Agent(channel.master.clone());
    channel.post(
        master.clone(),
        "設定の画面に置くか、設定ファイルに置くかを決めます".to_owned(),
        Some(request.clone()),
        vec![],
    );
    channel.mark_read(crate::channel::ReadPlace::Thread(&request));
    channel.post(
        master,
        "税率の設定は、設定の画面の「請求書」の欄に置きます".to_owned(),
        Some(request),
        vec![],
    );
    // @coder のスレッドに人が返信して加わり、そのあとに @coder の返信が届いた（まとめに「新しい返信 1」）。
    let coder = channel.find(&tax).unwrap().author.clone();
    channel.post(
        Member::User,
        "端数の扱いも合わせてください".to_owned(),
        Some(tax.clone()),
        vec![],
    );
    channel.mark_read(crate::channel::ReadPlace::Thread(&tax));
    channel.post(
        coder,
        "端数は切り捨てにそろえました".to_owned(),
        Some(tax),
        vec![],
    );
    // 開き直して、最初の未読に線を引く。
    app.select_agent(0);
    app.select_channel(0);
}

/// 未読の形（一覧の数の印と太字・「ここから未読」の線・スレッドの新しい返信）。
#[test]
#[ignore]
fn screenshots_unread() {
    shoot_with("02h-channel-unread", |app, _| {
        unread_scene(app);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02h-channel-unread-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        unread_scene(app);
        side(app, WorkbenchTab::Overview);
    });
    // 人が始めたスレッドを開いた所。左のチャンネルの列には @coder のスレッドのまとめ（新しい返信 1）が写る。
    shoot_with("03d-thread-unread", |app, _| {
        unread_scene(app);
        let root = app.core.channels[0]
            .top_level()
            .nth(REQUEST_POST)
            .unwrap()
            .id
            .clone();
        app.open_thread(root);
        side(app, WorkbenchTab::Overview);
    });
}

/// 受信箱の形にする: 未読の形（`unread_scene`）に足して、@designer が 1 対 1 の会話でブラウザでの操作を頼み
/// （エージェントの会話の対応待ち）、@coder が人の頼み（invoice の最初の投稿）に LGTM のスタンプを付け、docs の
/// メンションの 1 件目を読んだことにする（「すべて」にだけ出る行）。
fn inbox_scene(app: &mut TanacodeApp) {
    unread_scene(app);
    // @designer（invoice のメンバーの 4 人目）が、1 対 1 の会話でブラウザでの操作を頼んでいる。
    let designer = app
        .core
        .agent_index(&app.core.channels[0].members[DESIGNER_MEMBER])
        .unwrap();
    app.core.agents[designer].origin_post = None;
    app.core.agents[designer].browser_ask = Some(1);
    // 返事の受け口は持たない（写真では答えない）。
    drop(app.core.browsers.insert_ask_for_test(
        &app.core.agents[designer].key,
        1,
        "Figma にログインしてください",
    ));
    // @coder（「直しました」の書き手）が、人の頼みに LGTM を付けた。
    let coder = app.core.channels[0]
        .top_level()
        .nth(TAX_POST)
        .map(|post| post.author.clone())
        .unwrap();
    let request = app.core.channels[0]
        .top_level()
        .nth(REQUEST_POST)
        .unwrap()
        .id
        .clone();
    app.core.channels[0].react(&request, "LGTM", &coder, true);
    // docs のメンションの 1 件目は読んだ。
    let read = app.core.channels[DOCS_CHANNEL]
        .top_level()
        .next()
        .map(|post| post.id.clone());
    if let Some(read) = read {
        app.core.channels[DOCS_CHANNEL]
            .read
            .set(channel::ReadPlace::Top, read);
    }
    app.select_inbox();
}

/// 未読の形で、invoice の 2 つのスレッドに名前を付け、@coder のスレッドの中で人へのメンションが届いた形にする。
/// 返すのは @coder の「直しました」のスレッドの根。
fn named_threads_scene(app: &mut TanacodeApp) -> String {
    unread_scene(app);
    let top: Vec<String> = app.core.channels[0]
        .top_level()
        .map(|post| post.id.clone())
        .collect();
    let (request, tax) = (top[REQUEST_POST].clone(), top[TAX_POST].clone());
    app.name_thread(0, &request, "税率の置き場所");
    app.name_thread(0, &tax, "税率の計算の直し");
    let coder = app.core.channels[0].find(&tax).unwrap().author.clone();
    app.core.channels[0].post(
        coder,
        "@tanaka 端数の丸め方はこれでよいですか？".to_owned(),
        Some(tax.clone()),
        vec![Member::User],
    );
    tax
}

/// スレッドの名前: 見出しとチャンネルの中のスレッドの行・名前の欄・右クリックのメニュー・受信箱の補助の字・⌘K。
#[test]
#[ignore]
fn screenshots_thread_name() {
    shoot_with("03e-thread-named", |app, _| {
        let tax = named_threads_scene(app);
        app.open_thread(tax);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("03e-thread-named-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        let tax = named_threads_scene(app);
        app.open_thread(tax);
        side(app, WorkbenchTab::Overview);
    });
    // チャンネルの中のスレッドの行（スレッドを閉じて、列が広いとき）。
    shoot_with("03g-channel-thread-named", |app, _| {
        named_threads_scene(app);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("03f-thread-naming", |app, _| {
        let tax = named_threads_scene(app);
        app.start_naming_thread(tax);
        side(app, WorkbenchTab::Overview);
    });
    shoot_acting(
        "09g-menu-thread-name",
        |app, _| {
            let tax = named_threads_scene(app);
            app.open_thread(tax);
            side(app, WorkbenchTab::Overview);
        },
        |h| {
            h.query_all_by_label("税率の計算の直し · #invoice")
                .next()
                .unwrap()
                .click_secondary();
        },
    );
    shoot_with("03h-inbox-thread-name", |app, _| {
        named_threads_scene(app);
        app.select_inbox();
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02k-quick-switch-threads", |app, _| {
        named_threads_scene(app);
        app.quick_switch.show_window();
        side(app, WorkbenchTab::Overview);
    });
}

/// スレッドの一覧: 名前の付いたスレッド・未読のメンション・新しい返信・読み終えたスレッドを混ぜた形と、空の形。
#[test]
#[ignore]
fn screenshots_thread_list() {
    let scene = |app: &mut TanacodeApp| {
        named_threads_scene(app);
        let ago = |minutes: u64| crate::store::now_secs() - minutes * 60;
        // docs: 読み終えたスレッドと、名前の無いスレッド（人が始めて、新しい返信が付いた）。
        let docs = &mut app.core.channels[DOCS_CHANNEL];
        let writer = Member::Agent(docs.master.clone());
        for (text, reply, minutes, read) in [
            (
                "用語集の「税率」の書き方をそろえたい",
                "表にまとめました。**軽減税率** の行だけ確かめてください",
                20,
                false,
            ),
            (
                "リリースノートの下書きを作って",
                "`docs/release-notes.md` に置きました",
                60 * 26,
                true,
            ),
        ] {
            let root = docs.post(Member::User, text.to_owned(), None, vec![]);
            let id = docs.post(writer.clone(), reply.to_owned(), Some(root.clone()), vec![]);
            docs.posts.update(
                |post| post.id == id,
                |post| {
                    post.created_at = ago(minutes);
                    true
                },
            );
            if read {
                docs.mark_read(crate::channel::ReadPlace::Thread(&root));
            }
        }
        app.select_threads();
        side(app, WorkbenchTab::Overview);
    };
    shoot_with("03i-threads", |app, _| scene(app));
    shoot_with("03i-threads-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        scene(app);
    });
    shoot_with("03j-threads-empty", |app, _| {
        for channel in &mut app.core.channels {
            channel.posts = Vec::new().into();
        }
        app.select_threads();
        side(app, WorkbenchTab::Overview);
    });
}

/// 受信箱（未読だけ・すべて）。
#[test]
#[ignore]
fn screenshots_inbox() {
    shoot_with("02i-inbox", |app, _| {
        inbox_scene(app);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02i-inbox-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        inbox_scene(app);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02j-inbox-all", |app, _| {
        inbox_scene(app);
        app.inbox_filter = crate::inbox::Filter::All;
        side(app, WorkbenchTab::Overview);
    });
}

/// 左下の利用枠のカード。枠の組み合わせ・80% と 100%・いちばん狭い左の列。`-crop.png` は左の列の下だけの拡大。
/// 戻る日時は、撮る日で変わらないよう「撮った日の何日後の何時」で決める。
#[test]
#[ignore]
fn screenshots_usage_cards() {
    use crate::usage_limit::{CODEX_KEY, Coverage, Limit, Report, Window, update};
    /// 枠・使った割合・戻る日時（撮った日の何日後の、何時）。
    type Rings = Vec<(Window, f32, i64, i64)>;
    /// 接続の名前と枠（中の `Option` が `None` なら Codex。あれば Claude の設定フォルダの名前）。
    type Accounts = Vec<(&'static str, Option<&'static str>, Rings)>;
    fn usage(app: &mut TanacodeApp, root: &Path, accounts: Accounts) {
        app.core
            .settings
            .connections
            .retain(|profile| crate::provider::usage_key(profile).is_none());
        for (index, (name, home, rings)) in accounts.into_iter().enumerate() {
            let kind = match home {
                Some(_) => ProviderKind::Claude,
                None => ProviderKind::Codex,
            };
            let mut profile = connection(kind, name);
            if let Some(home) = home {
                profile.id = home.to_owned();
                profile.claude_dir = root.join(home).display().to_string();
                if index > 0 {
                    profile.color = crate::settings::ProfileColor::Pink;
                }
            }
            let key = crate::provider::usage_key(&profile).unwrap();
            assert_eq!(home.is_none(), key == CODEX_KEY);
            app.core.settings.connections.insert(index, profile);
            let limits = rings
                .into_iter()
                .map(|(window, percent, days, hour)| Limit {
                    window,
                    percent,
                    resets_at: Some(crate::scheduled::local_day_at(now(), days, hour)),
                })
                .collect();
            let report = Report {
                limits,
                coverage: Coverage::All,
                ..Report::default()
            };
            update(&key, report, store::now_secs());
        }
    }
    /// 左の列の右の境を引いて、いちばん狭くする。
    fn narrow_left(h: &mut Harness<'static, TanacodeApp>) {
        let at = |x| egui::pos2(x, 400.0);
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for event in [
            egui::Event::PointerMoved(at(tokens::COL_LEFT)),
            press(at(tokens::COL_LEFT), true),
            egui::Event::PointerMoved(at(tokens::COL_LEFT_MIN - 40.0)),
            press(at(tokens::COL_LEFT_MIN - 40.0), false),
            egui::Event::PointerMoved(at(tokens::COL_LEFT * 3.0)),
        ] {
            h.event(event);
            h.step();
        }
    }
    let fable = || Window::WeekModel("Fable".to_owned());
    let month = || Window::Minutes(30 * 24 * 60);
    let area = |width: f32, height: f32| {
        let bottom = shot_height() - tokens::BAR_STATUS;
        egui::Rect::from_min_max(egui::pos2(0.0, bottom - height), egui::pos2(width, bottom))
    };
    let shoot_usage = |name: &str, accounts: Accounts, narrow: bool, height: f32| {
        shoot_acting(
            name,
            |app, root| usage(app, root, accounts),
            |h| {
                if narrow {
                    narrow_left(h);
                }
            },
        );
        let width = if narrow {
            tokens::COL_LEFT_MIN
        } else {
            tokens::COL_LEFT
        };
        crop(name, area(width, height));
    };
    shoot_usage(
        "11a-usage-week-model",
        vec![
            (
                "ClaudeCode",
                Some("one"),
                vec![(Window::Week, 61.0, 4, 9), (fable(), 12.0, 4, 9)],
            ),
            ("Codex", None, vec![(month(), 74.0, 20, 12)]),
        ],
        false,
        190.0,
    );
    shoot_usage(
        "11b-usage-five-hour",
        vec![
            (
                "ClaudeCode",
                Some("two"),
                vec![
                    (Window::FiveHour, 34.0, 1, 1),
                    (Window::Week, 61.0, 4, 9),
                    (fable(), 12.0, 4, 9),
                ],
            ),
            (
                "Codex",
                None,
                vec![(Window::FiveHour, 8.0, 1, 2), (Window::Week, 47.0, 5, 18)],
            ),
        ],
        false,
        300.0,
    );
    shoot_usage(
        "11c-usage-near-full",
        vec![
            (
                "ClaudeCode",
                Some("three"),
                vec![(Window::Week, 80.0, 4, 9), (fable(), 100.0, 4, 9)],
            ),
            ("Codex", None, vec![(month(), 92.0, 20, 12)]),
        ],
        false,
        190.0,
    );
    shoot_usage(
        "11d-usage-two-accounts-narrow",
        vec![
            (
                "Claude（仕事）",
                Some("four"),
                vec![
                    (Window::FiveHour, 34.0, 1, 1),
                    (Window::Week, 61.0, 4, 9),
                    (fable(), 12.0, 4, 9),
                ],
            ),
            (
                "Claude（個人）",
                Some("five"),
                vec![(Window::Week, 88.0, 2, 9), (fable(), 0.0, 2, 9)],
            ),
        ],
        true,
        400.0,
    );
    // 依頼の見本と見比べる形（1 つずつの輪が横に 2 枚）。
    shoot_usage(
        "11e-usage-one-each",
        vec![
            ("ClaudeCode", Some("six"), vec![(Window::Week, 61.0, 4, 9)]),
            ("Codex", None, vec![(month(), 79.0, 20, 12)]),
        ],
        false,
        190.0,
    );
}

/// ⌘K の名前で移る窓（何も打っていない形と、「de」と打った形）と、左の列の「未読だけ」。中身は未読の形
/// （`unread_scene`）で、invoice・docs・design に未読がある。
#[test]
#[ignore]
fn screenshots_quick_switch() {
    shoot_with("02k-quick-switch", |app, _| {
        unread_scene(app);
        app.quick_switch.show_window();
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02k-quick-switch-typed", |app, _| {
        unread_scene(app);
        app.quick_switch.show_window();
        app.quick_switch.set_query_for_test("de");
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("02k-quick-switch-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        unread_scene(app);
        app.quick_switch.show_window();
        side(app, WorkbenchTab::Overview);
    });
    // 「未読だけ」: docs を読み終えて、未読のある invoice と design だけが残る（見出しの絞り込みが紫）。
    shoot_with("02l-list-unread-only", |app, _| {
        unread_scene(app);
        let docs = &mut app.core.channels[DOCS_CHANNEL];
        docs.read = crate::channel::ReadMarks::initial(&docs.posts, false, &[]);
        app.unread_only = true;
        app.select_inbox();
        side(app, WorkbenchTab::Overview);
    });
}

/// 投稿を探す形にする: 未読の形（`unread_scene`）の投稿をメモリの上のデータベースに入れ、右の「検索」のタブを
/// 投稿にして「税率」で探す（invoice のチャンネル直下とスレッドの投稿が当たる）。
fn post_search_scene(app: &mut TanacodeApp, query: &str) {
    unread_scene(app);
    app.core.db = Some(crate::db::Db::memory().unwrap());
    for index in 0..app.core.channels.len() {
        app.save_channel(index);
    }
    app.search_mode = crate::post_search::SearchMode::Posts;
    app.post_search.set_query(query);
    side(app, WorkbenchTab::Search);
}

/// 投稿を探す画面（右の「検索」のタブを「投稿」にした形）と、書いた人で絞った形。
#[test]
#[ignore]
fn screenshots_post_search() {
    shoot_with("02m-post-search", |app, _| post_search_scene(app, "税率"));
    shoot_with("02m-post-search-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        post_search_scene(app, "税率");
    });
    shoot_with("02m-post-search-author", |app, _| {
        post_search_scene(app, "税率");
        let master = app.core.channels[0].master.clone();
        app.post_search.author = crate::post_search::AuthorFilter::Agent(master);
    });
    shoot_with("02m-post-search-empty", |app, _| post_search_scene(app, ""));
}

/// 下書き: 未読の形（`unread_scene`）で、design（未読のメンションの無いチャンネル）に書きかけてから invoice に
/// 戻った形。design の行の右に鉛筆の印（invoice・docs はメンションの数の印が先）。invoice の欄は空。
#[test]
#[ignore]
fn screenshots_drafts() {
    let scene = |app: &mut TanacodeApp| {
        unread_scene(app);
        let design = app.core.channels.len() - 1;
        app.select_channel(design);
        app.channel_input = "色の案は 2 つ目がよさそうです".to_owned();
        // docs（未読のメンションの数がある）にも書きかける: 数と鉛筆の両方が出る
        app.select_channel(DOCS_CHANNEL);
        app.channel_input = "@writer 章立ては今のままで".to_owned();
        app.select_channel(0);
        side(app, WorkbenchTab::Overview);
    };
    shoot_with("02n-list-drafts", |app, _| scene(app));
    shoot_with("02n-list-drafts-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        scene(app);
    });
    // 下書きの一覧（左の列の「スレッド」のすぐ下の「下書き」）。design と docs のチャンネル直下に書きかけ、invoice の
    // スレッドには貼り付けのチップだけがある。
    let list = |app: &mut TanacodeApp| {
        scene(app);
        let root = app.core.channels[0]
            .top_level()
            .nth(REQUEST_POST)
            .unwrap()
            .id
            .clone();
        // 属するチャンネルは、根を持つ開いているチャンネルから引く（`draft_channel`）。
        app.pastes
            .insert(ComposerKey::Thread(root), vec!["ログの全文".to_owned()]);
        app.select_drafts();
    };
    shoot_with("02p-drafts", |app, _| list(app));
    shoot_with("02p-drafts-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        list(app);
    });
}

/// 受信箱の「後で」: 未読の形（`unread_scene`）で、invoice の投稿 3 つに「後で見る」の印を付けた形。1 つは
/// 知らせる時刻を入れ、1 つは済みにした（下にまとまる）。
#[test]
#[ignore]
fn screenshots_saved() {
    let scene = |app: &mut TanacodeApp| {
        unread_scene(app);
        let now = crate::store::now_secs();
        let channel = app.core.channels[0].id.clone();
        let posts: Vec<String> = app.core.channels[0]
            .top_level()
            .map(|post| post.id.clone())
            .collect();
        app.core
            .saved
            .save(&posts[REQUEST_POST], &channel, now - 600);
        app.core
            .saved
            .remind(&posts[TAX_POST], &channel, now + 3600, now - 300);
        app.core.saved.save(&posts[1], &channel, now - 900);
        app.core.saved.done(&posts[1], now - 60);
        app.select_inbox();
        app.inbox_filter = crate::inbox::Filter::Saved;
        side(app, WorkbenchTab::Overview);
    };
    // 投稿の「…」の「あとで知らせる」→「日時を入れる…」で開く、日時の欄のポップオーバー（時刻を打った形）。
    shoot_acting(
        "02q-post-remind-custom",
        |app, _| side(app, WorkbenchTab::Overview),
        |h| {
            let post = h.state().core.channels[0]
                .top_level()
                .nth(TAX_POST)
                .unwrap()
                .id
                .clone();
            // 一番下まで送った一覧の上の方にある、@coder の「src/tax.ts を直しました」の投稿に乗せる。
            h.hover_at(egui::pos2(700.0, 150.0));
            h.step();
            h.step();
            let id = conversation::remind_custom_id(PostColumn::Channel, &post);
            egui::Popup::open_id(&h.ctx, id);
            let text_id = id.with("text");
            h.ctx
                .data_mut(|data| data.insert_temp(text_id, "12-21 15:00".to_owned()));
            for _ in 0..6 {
                h.step();
            }
        },
    );
    shoot_with("02o-inbox-saved", |app, _| scene(app));
    shoot_with("02o-inbox-saved-en", |app, _| {
        app.core.l = L10n::load(false);
        app.update_public();
        scene(app);
    });
}

/// 投稿の中のメンションに乗せた形（手の形のカーソルは写らない。字の色の下線とツールチップ）。日本語と英語。
#[test]
#[ignore]
fn screenshots_mention_hover() {
    use egui_kittest::kittest::Queryable;
    for (name, is_ja) in [("02s-mention-hover", true), ("02s-mention-hover-en", false)] {
        let text = "@coder に PDF の書き出しを、@reviewer にその確認を頼みます。";
        shoot_acting(
            name,
            |app, _| {
                app.core.l = L10n::load(is_ja);
                app.update_public();
                let key = |app: &TanacodeApp, name| {
                    Member::Agent(app.core.agents[index_of(app, name)].key.clone())
                };
                let mentions = vec![key(app, "coder"), key(app, "reviewer")];
                let master = key(app, "master");
                app.core.channels[0].post(master, text.to_owned(), None, mentions);
                app.select_channel(0);
                side(app, WorkbenchTab::Overview);
            },
            |h| {
                h.run_steps(5);
                let rect = h.query_all_by_value(text).next().unwrap().rect();
                // 名前の頭（`@` のすぐ右）に乗せる。
                h.hover_at(rect.left_top() + egui::vec2(20.0, 11.0));
                // ツールチップは乗せて少し待ってから出る。
                h.run_steps(60);
            },
        );
    }
}

/// 狭いエディタの列の、ウォークスルーの吹き出し（幅 260・350・広い 700、高さはふつうの 900 と低い 500。短い題と
/// 説明・長い題と説明）。日本語と英語。
#[test]
#[ignore]
fn screenshots_walkthrough_narrow() {
    use crate::walkthrough::{Mover, Step, View, Walkthrough};
    use crate::walkthrough_view::{Texts, WalkView};
    let titles = [
        (
            "税率を設定に移す",
            "端数の丸めを税率ごとの合計に移し、明細ごとの丸めをやめる",
        ),
        (
            "Tax rate",
            "Move rounding from each line to the per-rate totals",
        ),
    ];
    for (is_ja, (short, long)) in [true, false].into_iter().zip(titles) {
        let sentence = if is_ja {
            "決め打ちの `0.08` をやめ、`withTax` が `settings.taxRate` を読む形にしました。"
        } else {
            "`withTax` now reads `settings.taxRate` instead of the fixed `0.08`. "
        };
        let shapes = [260, 350, 700]
            .into_iter()
            .flat_map(|width| [900, 500].map(|height| (width, height)));
        for (width, height) in shapes {
            for (size, title, body) in [
                ("short", short, sentence.to_owned()),
                ("long", long, sentence.repeat(24)),
            ] {
                let language = if is_ja { "" } else { "-en" };
                let name = format!("06w-walkthrough-{width}x{height}-{size}{language}");
                if !wanted(&name) {
                    continue;
                }
                let l = L10n::load(is_ja);
                let texts = Texts::new(&|key| l.t(key));
                let step = |start| Step {
                    path: "src/invoice.ts".to_owned(),
                    start,
                    end: start,
                    title: String::new(),
                    body: body.clone(),
                    view: View::File,
                };
                let walk = Walkthrough {
                    title: title.to_owned(),
                    steps: vec![step(9), step(10)],
                    open: true,
                    current: 0,
                    aside: None,
                    visited: vec![0],
                    moved_by: Mover::Agent,
                    seq: 1,
                    shown: None,
                };
                let mut view = WalkView::default();
                let mut h = Harness::builder()
                    .with_size(egui::vec2(width as f32, height as f32))
                    .with_pixels_per_point(2.0)
                    .with_accessibility_check(false)
                    .allow_missing_glyphs()
                    .wgpu()
                    .with_context_setup(setup)
                    .build_ui(move |ui| {
                        let rect = ui.ctx().content_rect();
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                        child.set_clip_rect(rect);
                        view.callout(&mut child, Path::new("/"), &walk, &texts, &|_, _| {});
                    });
                h.run_steps(5);
                let image = h.render().expect("描けません");
                image.save(out_dir().join(format!("{name}.png"))).unwrap();
            }
        }
    }
}

/// 投稿の中のファイルのパスに乗せた形（字の色の下線と、開く場所のツールチップ）。書き手の作業フォルダが無いときの
/// 知らせも、日本語と英語で撮る。
#[test]
#[ignore]
fn screenshots_path_hover() {
    use egui_kittest::kittest::Queryable;
    for (name, is_ja, gone) in [
        ("02ac-path-hover", true, false),
        ("02ac-path-hover-gone", true, true),
        ("02ac-path-hover-gone-en", false, true),
    ] {
        let text =
            "src/tax.ts:3 と `src/invoice.ts` を直しました。src/none.ts はこれから作ります。";
        shoot_acting(
            name,
            |app, _| {
                app.core.l = L10n::load(is_ja);
                app.update_public();
                let coder = index_of(app, "coder");
                if gone {
                    app.core.agents[coder].workspace = None;
                }
                let author = Member::Agent(app.core.agents[coder].key.clone());
                app.core.channels[0].post(author, text.to_owned(), None, vec![]);
                app.select_channel(0);
                side(app, WorkbenchTab::Overview);
            },
            |h| {
                h.run_steps(5);
                // 裏の確かめが終わってから乗せる。
                std::thread::sleep(std::time::Duration::from_millis(200));
                h.run_steps(5);
                let shown = text.replace('`', "");
                let rect = h.query_all_by_value(&shown).next().unwrap().rect();
                h.hover_at(rect.left_top() + egui::vec2(20.0, 11.0));
                h.run_steps(60);
            },
        );
    }
}

/// 入力欄の上のやることのトレイ（畳んだ形と、開いた形）。
#[test]
#[ignore]
fn screenshots_todo_tray() {
    shoot_with("04i-agent-todo-folded", |app, _| {
        todo_conversation(app);
        side(app, WorkbenchTab::Memo);
    });
    shoot_with("04j-agent-todo-open", |app, _| {
        let list = todo_conversation(app);
        app.todo_open.insert(list);
        side(app, WorkbenchTab::Memo);
    });
}

/// 段とエージェントの多いワークフロー（4 段・1 つの段に `MAX_NODES` を超えるエージェント・失敗と前回の結果を含む）。
fn many_workflow(app: &mut TanacodeApp) {
    tasks_conversation(app);
    let coder = index_of(app, "coder");
    let agent = |label: String, phase: &str, state: &'static str| crate::workflow::AgentState {
        label,
        phase: Some(phase.to_owned()),
        state,
        key: String::new(),
        result: None,
    };
    let mut agents = vec![
        agent("plan:scope".to_owned(), "Plan", "cached"),
        agent("plan:risks".to_owned(), "Plan", "done"),
    ];
    agents.extend((1..=15).map(|n| agent(format!("review:file-{n:02}.ts"), "Review", "done")));
    agents.push(agent("review:settings.ts".to_owned(), "Review", "failed"));
    agents.extend((1..=4).map(|n| {
        let state = if n <= 2 { "done" } else { "running" };
        agent(format!("verify:finding-{n}"), "Verify", state)
    }));
    agents.push(agent("summary".to_owned(), "Report", "running"));
    app.core.agents[coder]
        .tx
        .send(UiEvent::Workflow {
            tool_id: "wf".to_owned(),
            name: "review-changes".to_owned(),
            status: "running",
            progress: crate::workflow::Progress {
                phase: Some("Verify".to_owned()),
                logs: Vec::new(),
                agents,
            },
        })
        .unwrap();
    app.handle_events(0.0);
    side(app, WorkbenchTab::Tasks);
    app.task_open = Some(tasks::TaskId {
        kind: tasks::TaskKind::Workflow,
        id: "wf".to_owned(),
    });
}

/// タスクのパネルのワークフローの図（段とエージェントが多い例。右のパネルの既定の幅と、広げた幅）。
#[test]
#[ignore]
fn screenshots_workflow_graph() {
    shoot_with("04k-workflow-graph-many", |app, _| {
        many_workflow(app);
    });
    // 右のパネルの右の辺をつかんで、いちばん広く（`SIDE_WIDTH` の上限まで）広げた形。
    shoot_acting(
        "04l-workflow-graph-wide",
        |app, _| many_workflow(app),
        |h| {
            // 右のパネルはアイコンバーのすぐ右から既定の幅で並ぶので、アイコンバーの「タスク」のボタンの右の辺から求める。
            let edge = h
                .get_by_role_and_label(egui::accesskit::Role::Tab, "タスク")
                .rect()
                .right()
                + SIDE_WIDTH.0;
            let from = egui::pos2(edge, HEIGHT / 2.0);
            let to = egui::pos2(edge + SIDE_WIDTH.2, HEIGHT / 2.0);
            h.event(egui::Event::PointerMoved(from));
            h.step();
            h.event(egui::Event::PointerButton {
                pos: from,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
            h.event(egui::Event::PointerMoved(to));
            h.step();
            h.event(egui::Event::PointerButton {
                pos: to,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
            h.event(egui::Event::PointerGone);
        },
    );
}

/// 作業中の動き（ぐるぐる・流れる枠・進行中の文字）を、描き直す 1 回ごとに並べた写真。上の段は前の毎フレーム
/// （1/60 秒ごと）、下の段は今の間隔（ぐるぐる `SPIN_FRAME`・流れる色 `FLOW_FRAME`）で、左から 6 回分です。
/// 1 回に進む量が小さく、流れ方が変わって見えないことを確かめます。
#[test]
#[ignore = "写真（cargo test screenshots -- --ignored）"]
fn screenshots_motion_steps() {
    const CELL: egui::Vec2 = egui::vec2(150.0, 64.0);
    const STEPS: usize = 6;
    let draw = |ui: &mut Ui, _: &mut ()| {
        let rect = egui::Rect::from_min_size(ui.max_rect().min, CELL);
        ui.painter().rect_filled(rect, 0.0, theme::BG_SURFACE);
        crate::fx::paint_spinner(ui, egui::pos2(rect.left() + 20.0, rect.top() + 20.0), 16.0);
        let card = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 36.0, rect.top() + 8.0),
            egui::vec2(104.0, 24.0),
        );
        crate::fx::gradient_border(
            ui,
            card,
            6.0,
            crate::fx::Border::Flowing(crate::fx::FLOW_SECS),
            1.0,
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
            egui::pos2(rect.left() + 12.0, rect.top() + 38.0),
            egui::vec2(130.0, 20.0),
        )));
        crate::fx::flow_text(&mut child, "作業しています…", 13.0);
    };
    // `times(k)` は k 回目の描き直しの時刻（ぐるぐると流れる色で別の間隔）。
    let strip = |spin: f64, flow: f64| -> image::RgbaImage {
        let frames: Vec<image::RgbaImage> = (0..STEPS)
            .map(|k| {
                let mut harness = Harness::builder()
                    .with_size(CELL)
                    .with_pixels_per_point(2.0)
                    .with_accessibility_check(false)
                    .allow_missing_glyphs()
                    .wgpu()
                    .with_context_setup(setup)
                    .build_ui_state(draw, ());
                // ぐるぐると流れる色は同じ時刻を読むので、別々に撮って左右を貼り合わせる（左 32 点がぐるぐる）。
                let mut shot = |time: f64| {
                    for _ in 0..3 {
                        harness.input_mut().time = Some(time);
                        harness.step();
                    }
                    harness.render().expect("描けません")
                };
                let spun = shot(1.0 + spin * k as f64);
                let flowed = shot(1.0 + flow * k as f64);
                let mut cell = flowed.clone();
                let split = (32.0 * 2.0) as u32;
                for y in 0..cell.height() {
                    for x in 0..split.min(cell.width()) {
                        cell.put_pixel(x, y, *spun.get_pixel(x, y));
                    }
                }
                cell
            })
            .collect();
        let (width, height) = (frames[0].width(), frames[0].height());
        let mut out = image::RgbaImage::new(width * STEPS as u32, height);
        for (k, frame) in frames.iter().enumerate() {
            image::imageops::replace(&mut out, frame, (width * k as u32) as i64, 0);
        }
        out
    };
    let before = strip(1.0 / 60.0, 1.0 / 60.0);
    let after = strip(
        crate::fx::SPIN_FRAME.as_secs_f64(),
        crate::fx::FLOW_FRAME.as_secs_f64(),
    );
    let mut out = image::RgbaImage::new(before.width(), before.height() * 2);
    image::imageops::replace(&mut out, &before, 0, 0);
    image::imageops::replace(&mut out, &after, 0, before.height() as i64);
    out.save(out_dir().join("09f-motion-steps.png")).unwrap();
}

/// ローカルのサーバーを使うときだけ動かす: 設定の欄・起動を待つ間・起動できなかったとき（日本語と英語）。
#[test]
#[ignore]
fn screenshots_local_server() {
    use crate::aside::{Aside, AsideKind, SERVER_STARTING};
    for (japanese, suffix) in [(true, ""), (false, "-en")] {
        let speak = move |app: &mut TanacodeApp| {
            app.core.l = L10n::load(japanese);
            app.update_public();
            crate::locale::set_japanese(japanese);
        };
        shoot_acting(
            &format!("08q-settings-local-server{suffix}"),
            |app, _| {
                speak(app);
                app.connection_form = Some(ConnectionForm {
                    editing: Some("local".to_owned()),
                    name: "Local LLM".to_owned(),
                    kind: ProviderKind::Compatible,
                    base_url: "http://127.0.0.1:8000/v1".to_owned(),
                    key: String::new(),
                    claude_dir: String::new(),
                    color: Default::default(),
                    remote_control: false,
                    cli_mcp: false,
                    server: crate::settings::ServerSettings {
                        command: "~/llm/start.sh".to_owned(),
                        ..Default::default()
                    },
                    error: None,
                });
                app.settings_page = Some(SettingsPage::Connections);
            },
            |h| {
                let label = h.state().core.l.t("server_idle");
                h.query_all_by_label(&label).next().unwrap().scroll_to_me();
                for _ in 0..10 {
                    h.step();
                }
            },
        );
        let talk = |app: &mut TanacodeApp, failed: bool| {
            speak(app);
            let master = index_of(app, "master");
            app.select_agent(master);
            let row =
                |key, detail: &str| UiEvent::Aside(Aside::keyed(AsideKind::Server, key, detail));
            let prompt = if japanese {
                "税率を設定から読むようにして"
            } else {
                "Read the tax rate from the settings"
            };
            let agent = &mut app.core.agents[master];
            agent.items.push(ChatItem::User(prompt.to_owned()));
            agent.busy = !failed;
            agent.tx.send(row(SERVER_STARTING, "")).unwrap();
            if failed {
                let tail = "loading model…\nerror: address already in use (port 8000)";
                let head = crate::locale::text("server_failed_exit").replace("{code}", "1");
                agent.tx.send(row("server_failed", tail)).unwrap();
                agent
                    .tx
                    .send(UiEvent::Failed(format!("{head}\n{tail}")))
                    .unwrap();
            }
            app.handle_events(0.0);
        };
        shoot_with(&format!("04t-local-server-starting{suffix}"), |app, _| {
            talk(app, false);
        });
        shoot_with(&format!("04u-local-server-failed{suffix}"), |app, _| {
            talk(app, true);
        });
    }
}

/// 列の幅を見る場面（`w-<大きさ>-<右に出す物>`）。1440×900・1100×600 と、それぞれの 110%。どれもスレッドを開いておく。
#[test]
#[ignore]
fn screenshots_widths() {
    let sizes = [
        ("1440", 1440.0, 900.0, 1.0),
        ("1440-110", 1440.0, 900.0, 1.1),
        ("1100", 1100.0, 600.0, 1.0),
        ("1100-110", 1100.0, 600.0, 1.1),
    ];
    for (size, width, height, zoom) in sizes {
        for (place, tab) in [
            ("panel", WorkbenchTab::Overview),
            ("editor", WorkbenchTab::Editor),
        ] {
            let name = format!("w-{size}-{place}");
            if !wanted(&name) {
                continue;
            }
            let (_dir, root) = sample_workspace();
            let mut app = sample_app(&root);
            let root_post = post_id(&app, "`src/tax.ts` を直しました");
            app.open_thread(root_post);
            side(&mut app, WorkbenchTab::Overview);
            let mut h = harness_wide(app, width);
            h.set_size(egui::vec2(width, height));
            h.step();
            h.ctx.set_zoom_factor(zoom);
            h.step();
            let app = h.state_mut();
            let folder = app.agent().workspace.clone().unwrap();
            app.editor.open(&folder, &folder.join("src/tax.ts"));
            app.tab = tab;
            shoot(&mut h, &name);
        }
    }
}

/// 点検の指摘を直した所: ステータスバーと左の一覧の今の依頼・もう一度の依頼と始められない理由・Tab で選んだ投稿・
/// 確認しない操作の一覧・作業フォルダのメニュー・「最新へ戻る」と確認のカードのボタン・名前を後で決めた案内・
/// 英語の MCP と Web の確認カード。
#[test]
#[ignore]
fn screenshots_review_fixes() {
    let command = |command: &str| PermissionDetail::Command {
        command: command.to_owned(),
        timeout_secs: 60,
        background: false,
    };
    let steps = |h: &mut Harness<'static, TanacodeApp>, count: usize| {
        for _ in 0..count {
            h.step();
        }
    };
    let wheel = |h: &mut Harness<'static, TanacodeApp>, at: egui::Pos2, up: f32| {
        h.hover_at(at);
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, up),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        });
    };
    shoot_with("20a-channel-status", |app, _| {
        coder_conversation(app);
        let reviewer = index_of(app, "reviewer");
        let agent = &mut app.core.agents[reviewer];
        agent.busy = true;
        agent.run_started = Some(0.0);
        let request = "税率の変更をレビューして、端数の扱いを確かめてください。";
        agent.items.push(ChatItem::User(request.to_owned()));
        agent.run_item = Some(agent.items.len() - 1);
        app.select_channel(0);
        side(app, WorkbenchTab::Overview);
    });
    shoot_with("20b-ask-again", |app, _| {
        // worktree の用意を待たず、すぐ始めようとして断られる形にする。
        app.core.preparing_worktrees.clear();
        app.core.preparing_notes.clear();
        let text = "@coder @reviewer 端数の扱いをそろえてください。".to_owned();
        let root_post = app.core.channels[0].post(Member::User, text, None, vec![]);
        let at = (app.core.channels[0].id.clone(), root_post.clone());
        let now = store::now_secs();
        for name in ["coder", "reviewer"] {
            let index = index_of(app, name);
            app.core.agents[index].origin_post = Some(at.clone());
            app.core
                .fail_in_thread(index, channel::WorkEnd::Failed { at: now });
        }
        let coder = app.core.agents[index_of(app, "coder")].key.clone();
        app.core.settings.connections.clear();
        app.ask_again(0, &root_post, &coder, 0.0);
        side(app, WorkbenchTab::Overview);
    });
    shoot_acting(
        "20c-post-focus",
        |app, _| side(app, WorkbenchTab::Overview),
        |h| {
            let post = post_id(h.state(), "メモ: 軽減税率");
            let id = egui::Id::unique("post_focus").with((PostColumn::Channel, post));
            h.ctx.memory_mut(|memory| memory.request_focus(id));
            steps(h, 3);
        },
    );
    for (name, is_ja) in [("20d-allowed", true), ("20d-allowed-en", false)] {
        shoot_acting(
            name,
            |app, _| {
                app.core.l = L10n::load(is_ja);
                app.update_public();
                let coder = index_of(app, "coder");
                let permissions = app.core.agents[coder].permissions.clone();
                let mut permissions = permissions.lock().unwrap();
                let long = "set -e\nnpm ci\nnpm run lint -- --max-warnings 0 --report-unused-disable-directives\nnpm test -- src/tax.test.ts\nnpm run build\nls -la dist\ndu -sh dist";
                for detail in [
                    command("npm test"),
                    command(long),
                    PermissionDetail::McpTool {
                        server: "github".to_owned(),
                        tool: "create_issue".to_owned(),
                        arguments: String::new(),
                    },
                    PermissionDetail::McpResource {
                        server: "github".to_owned(),
                        uri: "issue://1".to_owned(),
                    },
                    PermissionDetail::WebFetch {
                        host: "www.example.com".to_owned(),
                        url: "https://www.example.com/tax".to_owned(),
                    },
                ] {
                    permissions.remember(&detail);
                }
                drop(permissions);
                app.select_agent(coder);
                side(app, WorkbenchTab::AgentSettings);
            },
            |h| {
                let label = h.state().core.l.t("session_allowed");
                h.get_by_label(&label).scroll_to_me();
                steps(h, 10);
            },
        );
    }
    shoot_acting(
        "20e-folder-menu",
        |app, root| {
            let coder = index_of(app, "coder");
            let own = root.join("src");
            app.core.agents[coder].workspace = Some(own);
            app.select_channel(0);
            side(app, WorkbenchTab::Overview);
        },
        |h| {
            let label = h
                .state()
                .core
                .l
                .t("activity_owner_folder")
                .replace("{path}", "");
            h.query_all_by_label_contains(&label)
                .next()
                .unwrap()
                .click();
            steps(h, 5);
        },
    );
    for (name, narrow, up) in [
        ("20f-latest-card", false, 70.0),
        ("20f-latest-card-narrow", true, 70.0),
    ] {
        shoot_acting(
            name,
            |app, _| {
                // スレッドを開くと列が狭くなり、カードのボタンが縦に積まれる。
                if narrow {
                    let root_post = post_id(app, "`src/tax.ts` を直しました");
                    app.open_thread(root_post);
                }
                side(app, WorkbenchTab::Overview);
            },
            |h| {
                wheel(h, egui::pos2(400.0, 300.0), up);
                steps(h, 10);
            },
        );
    }
    if wanted("20g-welcome-later") {
        let app = TanacodeApp::with_settings(&egui::Context::default(), Settings::default(), true);
        let mut h = harness(app);
        steps(&mut h, 3);
        h.get_by_label("後で決める").scroll_to_me();
        steps(&mut h, 20);
        h.get_by_label("後で決める").click();
        steps(&mut h, 3);
        shoot(&mut h, "20g-welcome-later");
    }
    for (name, detail) in [
        (
            "20h-mcp-card-en",
            PermissionDetail::McpTool {
                server: "github".to_owned(),
                tool: "create_issue".to_owned(),
                arguments: "{\n  \"title\": \"Tax rate is fixed\",\n  \"labels\": [\"bug\"]\n}"
                    .to_owned(),
            },
        ),
        (
            "20i-web-card-en",
            PermissionDetail::WebFetch {
                host: "www.example.com".to_owned(),
                url: "https://www.example.com/guides/consumption-tax/rounding".to_owned(),
            },
        ),
    ] {
        shoot_acting(
            name,
            |app, _| {
                app.core.l = L10n::load(false);
                app.update_public();
                let reviewer = index_of(app, "reviewer");
                app.select_agent(reviewer);
                let agent = &mut app.core.agents[reviewer];
                let request = "Check the tax rules and file an issue.";
                agent.items.push(ChatItem::User(request.to_owned()));
                let (answer, answered) = oneshot::channel();
                let request = PermissionRequest {
                    late: None,
                    master_note: None,
                    route: crate::delegation::Route::AskMaster(crate::delegation::Risk::Command(
                        crate::delegation::CommandRisk::Known(
                            crate::delegation::RiskyCommand::GitPush,
                        ),
                    )),
                    agent: "Codex · gpt-5.5-codex".to_owned(),
                    description: None,
                    detail,
                    skill_call: None,
                    answer,
                };
                agent.tx.send(UiEvent::Permission(request)).unwrap();
                app.handle_events(0.0);
                std::mem::forget(answered);
            },
            |h| {
                narrow_chat(h);
                h.hover_at(egui::pos2(5.0, 5.0));
                steps(h, 5);
            },
        );
    }
}
