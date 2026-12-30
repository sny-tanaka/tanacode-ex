mod app;
mod app_menu;
mod app_nap;
mod app_update;
mod archive_retention;
mod aside;
mod ask;
mod attachment;
mod avatar;
mod avatar_id;
mod background;
mod browser;
mod browser_act;
mod browser_automation;
mod browser_hosts;
mod card;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CDP をつなぐ相手の CEF は macOS だけ")
)]
mod cdp;
#[cfg(target_os = "macos")]
mod cef_host;
mod channel;
mod channel_counts;
mod channel_memo;
mod channel_summary;
mod claude_settings;
mod claude_version;
mod command_places;
mod command_policy;
mod commands;
mod compact;
mod config_tools;
mod context_view;
mod context_window;
mod control_chars;
mod core;
mod db;
mod delegation;
mod delegation_facts;
mod diagram;
mod dialog;
mod diff;
mod disk_gate;
mod editor;
mod elicitation;
mod explorer;
mod export;
mod face_image;
mod file_drop;
mod file_links;
mod file_ref;
mod fonts;
mod fx;
mod git;
mod git_marks;
mod handover;
mod icon_id;
mod icons;
mod image_dirs;
mod image_view;
mod import;
mod inbox;
mod irreversible;
mod judge;
mod jump_latest;
mod l10n;
mod last_place;
mod leftover;
mod licenses;
mod list;
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "アプリの中だけのページを描く CEF は macOS だけ")
)]
mod local_page;
mod locale;
mod lsp;
mod markdown;
mod markdown_text;
mod masking;
mod master_ask;
mod mcp;
mod mcp_auth;
mod mcp_tools;
mod memo;
mod node_modules;
mod notice;
mod notify;
mod onepassword;
mod output_folders;
mod output_styles;
mod outside_reads;
mod overlay;
mod part;
mod pdf_pages;
mod pdf_view;
mod peers;
mod permission;
mod persona;
mod place;
mod plugin_cli;
mod plugins;
mod post_file;
mod post_files;
mod post_image;
mod post_search;
mod post_window;
mod pr_link;
mod prose;
mod provider;
mod qr;
mod question;
mod quick_switch;
mod read_media;
mod remote_app;
mod remote_auth;
mod remote_browser;
mod remote_contents;
mod remote_files;
mod remote_folders;
mod remote_git;
mod remote_media;
mod remote_push;
mod remote_search;
mod remote_server;
mod remote_terminal;
mod remote_watch;
mod report;
mod request_room;
mod review;
mod runtime;
mod saved;
mod saves;
mod scheduled;
mod scm_tree;
mod scm_view;
mod search;
mod search_view;
mod session_scope;
mod settings;
mod shared;
mod shell_path;
mod shell_script;
mod shortcuts;
mod single_instance;
mod skills;
mod stall;
mod stamp;
mod stamp_view;
mod status;
mod status_ui;
mod steer;
mod store;
mod system_stats;
mod terminal;
mod terminal_input;
mod terminal_screen;
mod terminal_view;
#[cfg(test)]
mod test_env;
#[cfg(test)]
mod test_wait;
mod theme;
mod thread_list;
mod thread_name;
mod toast;
mod tokens;
mod tool_groups;
mod tools;
mod translate;
mod update_wait;
mod usage_limit;
mod usage_resume;
mod virtual_rows;
mod wake;
mod walkthrough;
mod walkthrough_github;
mod walkthrough_view;
mod web_fetch;
mod web_search;
mod widgets;
mod work_folder;
mod work_words;
mod workflow;
mod worktree;

use eframe::egui;

/// つなぐ先の種類。API の形式の違いは `provider` のアダプターに閉じ込めます。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ProviderKind {
    Ollama,
    OpenAI,
    Gemini,
    /// OpenAI 互換 API（Chat Completions）を話す、任意の接続先。
    Compatible,
    /// 利用者が自分でログインした Claude Code CLI。Claude のサブスクリプションで動かせます。
    Claude,
    /// 利用者が自分でログインした Codex CLI。ChatGPT のアカウント（プラン）で動かせます。
    Codex,
    /// ユーザーが自分でログインした Antigravity CLI（agy）。Google Antigravity のアカウントで動かせます。
    Antigravity,
}

impl ProviderKind {
    pub(crate) const ALL: [Self; 7] = [
        Self::Ollama,
        Self::OpenAI,
        Self::Gemini,
        Self::Compatible,
        Self::Claude,
        Self::Codex,
        Self::Antigravity,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAI => "openai",
            Self::Gemini => "gemini",
            Self::Compatible => "compatible",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::OpenAI => "OpenAI API",
            Self::Gemini => "Google Gemini API",
            Self::Compatible => "OpenAI-compatible API",
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    /// API キーの入力欄を出すか。互換 API は、キーの要らない手元のサーバーもあるので任意。
    /// CLI で動く接続（Claude Code・Codex・Antigravity）はユーザーが CLI でログインするので、キーを預かりません。
    pub(crate) fn accepts_key(self) -> bool {
        !matches!(self, Self::Ollama) && !self.uses_cli()
    }

    /// ユーザーがインストールしてログインした CLI を呼び出し、CLI に依頼を丸ごと任せる接続か。
    pub(crate) fn uses_cli(self) -> bool {
        matches!(self, Self::Claude | Self::Codex | Self::Antigravity)
    }
}

fn main() -> eframe::Result {
    // CEF の CDP のパイプ（fd 3・4）は、ほかに何も開く前に取っておく。
    #[cfg(target_os = "macos")]
    cef_host::prepare();
    // 同じデータ領域で動いているアプリがあれば、その窓を前に出して、こちらは何も作らずに終わる。
    // 鍵を取れないとき（データ領域が分からない・書けない）は、起動を止めずにそのまま動かす。
    let mut instance = match settings::data_dir()
        .map(|dir| single_instance::acquire(&dir, single_instance::Request::Activate))
    {
        Some(Ok(single_instance::Startup::Secondary)) => return Ok(()),
        Some(Ok(single_instance::Startup::Primary(instance))) => {
            // 前に落ちたアプリが残した CLI やコマンドを止め（同じ会話を 2 つの CLI が書かないように）、
            // これから見張るものを書いておく。1 つだけ起動の鍵を取ったあとなので、動いているほかのアプリの子は止めない。
            // 前の記録は先に読んで消し（このあとすぐ同じ所に書き始める）、照らし合わせて止めるのは起動を遅らせないよう裏で行う。
            if let Some(dir) = settings::data_dir() {
                let path = dir.join(leftover::RECORD_FILE);
                let record = leftover::take_record(&path);
                leftover::record_to(path);
                if !record.is_empty() {
                    // 止め終えるまで、アップデートの続き（同じ会話を再開するもの）は送らない。
                    // 印を手放すと戻るので、reap が途中で panic しても続きが送られないままにならない。
                    let reaping = leftover::Reaping::start();
                    std::thread::spawn(move || {
                        let _reaping = reaping;
                        leftover::reap(&record);
                    });
                }
            }
            Some(instance)
        }
        Some(Err(error)) => {
            eprintln!("単一起動の鍵を取れませんでした: {error}");
            None
        }
        None => None,
    };
    // CLI やコマンドを最初に起動するときに待たせないよう、先に取得しておく。
    shell_path::warm_up();
    #[cfg(target_os = "macos")]
    repeat_held_keys();
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1440.0, 900.0])
        // 窓の最小の幅はデザインシステムの Skeleton にそろえる。
        .with_min_inner_size([1100.0, 600.0])
        .with_icon(window_icon());
    // macOS では、tanacode と同じく、ウインドウのボタンを画面のタイトルバーに重ねる。
    #[cfg(target_os = "macos")]
    let viewport = viewport
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false);
    // ウインドウの位置と大きさは eframe の保存機能（persistence）で覚える。保存先はアプリ名ごと。
    // データ領域を環境変数で変えたとき（make try）は、その中に置いて、いつもの位置を持ち込まない。
    let options = eframe::NativeOptions {
        viewport,
        persistence_path: settings::window_state_file(),
        ..Default::default()
    };
    eframe::run_native(
        "tanacode-ex",
        options,
        Box::new(|cc| {
            let mut app = app::TanacodeApp::new(cc);
            if let Some(instance) = instance.as_mut() {
                let ctx = cc.egui_ctx.clone();
                app.activation = instance.listen(move || ctx.request_repaint());
            }
            Ok(Box::new(app))
        }),
    )
}

/// 字のキーを押したままにすると、続けて打てるようにします。日本語などを変換できる欄では、macOS がアクセント付きの字の一覧を
/// 出そうとして、続けて届かなくなるためです（vim で j を押したままにして動けなくなる。egui はその一覧も扱えない）。
/// 既定の値を登録するだけなので、ユーザーが自分で決めた値があればそちらが使われます。
#[cfg(target_os = "macos")]
fn repeat_held_keys() {
    use objc2::{class, msg_send, runtime::AnyObject};
    let name = objc2_foundation::NSString::from_str("ApplePressAndHoldEnabled");
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: どれも Foundation の公開のメソッドで、引数と戻り値の型は宣言どおり。戻り値はこのプールの中だけで使う
        unsafe {
            let off: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: false];
            let values: *mut AnyObject =
                msg_send![class!(NSDictionary), dictionaryWithObject: off, forKey: &*name];
            let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
            let _: () = msg_send![defaults, registerDefaults: values];
        }
    });
}

/// `.app` の中の実行ファイルとして動いているか（`cargo run` などでは false）。
#[cfg(target_os = "macos")]
fn in_app_bundle() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// ウィンドウと Dock に出すアイコン。
///
/// eframe は、渡した絵を macOS の起動後に Dock へ入れます（`setApplicationIconImage`）。`.app` では、それをせずに
/// `.app` の `AppIcon.icns` をそのまま出させます。空の `IconData` を渡すと差し替えません（渡さないと egui の絵になる）。
fn window_icon() -> egui::IconData {
    #[cfg(target_os = "macos")]
    if in_app_bundle() {
        return egui::IconData::default();
    }
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/app-icon.png"))
        .expect("assets/app-icon.png を読み込めません")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_でないときのアイコンは板に載せた絵() {
        let icon = window_icon();
        assert_eq!((icon.width, icon.height), (1024, 1024));
        // 角は透明、板の上の端の内側は不透明。
        assert_eq!(icon.rgba[3], 0);
        assert_eq!(icon.rgba[(150 * 1024 + 512) * 4 + 3], 255);
    }

    #[test]
    fn provider_の名前は往復できる() {
        for kind in ProviderKind::ALL {
            assert_eq!(ProviderKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(ProviderKind::from_id("claude"), Some(ProviderKind::Claude));
        assert_eq!(ProviderKind::from_id("unknown"), None);
        assert!(!ProviderKind::Ollama.accepts_key());
        assert!(ProviderKind::Compatible.accepts_key());
        // Claude Code は利用者が CLI でログインする。キーは預からない。
        assert!(!ProviderKind::Claude.accepts_key());
        assert!(!ProviderKind::Codex.accepts_key());
        assert!(!ProviderKind::Antigravity.accepts_key());
        assert!(ProviderKind::Codex.uses_cli());
        assert!(ProviderKind::Antigravity.uses_cli());
        assert!(!ProviderKind::OpenAI.uses_cli());
    }
}
