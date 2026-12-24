//! アプリの設定（自分の名前とアイコン、自作のスタンプ、接続先とモデル）。
//!
//! アプリのデータ領域のデータベース（`tanacode.db`）の `user_profile`・`app_settings`・`stamps` に
//! 保存します。画像はデータベースに入れず、データ領域の `avatars/`・`stamps/` のファイルを指します。
//! API キーはここには置かず、OS のキーチェーン（macOS のキーチェーン、Windows の資格情報マネージャー、
//! Linux の Secret Service）に保存します。

use crate::db::{self, Db};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 登録した接続（名前・種類・URL）。同じ種類を何個でも登録できます（仕事用と私用の OpenAI など）。
/// API キーはここに置かず、接続の ID をアカウントにして OS のキーチェーンに置きます。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConnectionProfile {
    /// 変わらない ID（前の版から移した接続は種類の ID と同じ。キーチェーンのアカウントにもなる）。
    pub id: String,
    /// 画面に出す名前（「OpenAI（仕事）」など）。
    pub name: String,
    pub kind: crate::ProviderKind,
    /// OpenAI 互換 API の接続先（例: `https://openrouter.ai/api/v1`）。ほかの種類では使いません。
    pub base_url: String,
    /// Claude Code の設定フォルダ（CLI に `CLAUDE_CONFIG_DIR` として渡す）。空なら CLI の既定（`~/.claude`）。
    /// フォルダごとにログインが分かれるので、Claude のサブスクリプションを複数使い分けられます（tanacode のプロファイル）。
    pub claude_dir: String,
    /// 接続の色（tanacode のプロファイルの色）。Claude の接続が 2 つ以上あるときだけ、名前と並べて点で出します。
    pub color: ProfileColor,
    /// Remote Control を使うか（Claude Code の接続だけ。既定は切）。入れると、この接続で動く立ち上げたままのエージェントを
    /// すべて claude.ai・スマホの Claude アプリにつなぎます。ほかの種類では使いません。
    pub remote_control: bool,
    /// CLI の側に登録してある MCP サーバーも使うか（Claude Code と Codex の接続だけ。既定は切）。入れると、
    /// `claude mcp add`・`codex mcp add` で足したサーバーや、claude.ai・ChatGPT でつないだコネクタのツールも、
    /// tanacode-ex の確認を通して使えます。ログインは CLI の側の物をそのまま使います。
    pub cli_mcp: bool,
    /// サーバーを使うときだけ動かす設定（OpenAI 互換 API の接続だけ）。ほかの種類では使いません。
    pub server: ServerSettings,
}

/// 接続先のサーバーを、使うときだけ動かす設定（`provider` の `local_server`）。入れて変えるのは、この Mac の設定の画面だけ
/// です（コマンドをそのまま動かすので、エージェントのツール・ファイル・スマホの画面からは変えられない）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ServerSettings {
    /// 起動コマンド。空なら何も起動しない。
    pub command: String,
    /// 使わずにこの分数がたったら止める（0 は止めない）。
    pub idle_minutes: u32,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            command: String::new(),
            idle_minutes: crate::provider::DEFAULT_SERVER_IDLE_MINUTES,
        }
    }
}

/// 接続の色（tanacode の `PROFILE_COLORS` と同じ 6 色。値は `tokens::PROFILE_*`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProfileColor {
    #[default]
    Blue,
    Orange,
    Green,
    Purple,
    Ochre,
    Pink,
}

impl ProfileColor {
    /// 選べる順（tanacode と同じ）。
    pub(crate) const ALL: [Self; 6] = [
        Self::Blue,
        Self::Orange,
        Self::Green,
        Self::Purple,
        Self::Ochre,
        Self::Pink,
    ];

    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Orange => "orange",
            Self::Green => "green",
            Self::Purple => "purple",
            Self::Ochre => "ochre",
            Self::Pink => "pink",
        }
    }

    /// 保存した ID から読みます。知らない ID は `None`（読む側が既定の色にする）。
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|color| color.id() == id)
    }

    /// 読み上げとツールチップに出す色の名前のロケールのキー。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Blue => "profile_color_blue",
            Self::Orange => "profile_color_orange",
            Self::Green => "profile_color_green",
            Self::Purple => "profile_color_purple",
            Self::Ochre => "profile_color_ochre",
            Self::Pink => "profile_color_pink",
        }
    }

    pub(crate) fn color32(self) -> eframe::egui::Color32 {
        use crate::tokens;
        match self {
            Self::Blue => tokens::PROFILE_BLUE,
            Self::Orange => tokens::PROFILE_ORANGE,
            Self::Green => tokens::PROFILE_GREEN,
            Self::Purple => tokens::PROFILE_PURPLE,
            Self::Ochre => tokens::PROFILE_OCHRE,
            Self::Pink => tokens::PROFILE_PINK,
        }
    }

    /// 新しく作る接続の色: ほかの Claude の接続がまだ使っていない最初の色（全部使われていれば最初の色。tanacode と
    /// 同じ）。点を出すのは Claude の接続だけなので、Claude 以外の接続の色は「使っている」に数えません。
    pub(crate) fn next_free(connections: &[ConnectionProfile]) -> Self {
        let used: Vec<Self> = connections
            .iter()
            .filter(|profile| profile.kind == crate::ProviderKind::Claude)
            .map(|profile| profile.color)
            .collect();
        Self::first_unused(&used)
    }

    /// `used` にまだ無い最初の色（全部あれば最初の色）。新しい接続と、前の版の接続に色を付ける移し替えで使う。
    pub(crate) fn first_unused(used: &[Self]) -> Self {
        Self::ALL
            .into_iter()
            .find(|color| !used.contains(color))
            .unwrap_or_default()
    }
}

/// 接続の色の点を出すか: Claude の接続が 2 つ以上あるときだけ（tanacode もプロファイルが 2 つ以上のときだけ出す）。
pub(crate) fn shows_profile_colors(connections: &[ConnectionProfile]) -> bool {
    connections
        .iter()
        .filter(|profile| profile.kind == crate::ProviderKind::Claude)
        .count()
        >= 2
}

/// 接続 `profile` に出す色の点（Claude の接続で、色を出すときだけ）。
pub(crate) fn profile_dot(
    profile: &ConnectionProfile,
    connections: &[ConnectionProfile],
) -> Option<ProfileColor> {
    (profile.kind == crate::ProviderKind::Claude && shows_profile_colors(connections))
        .then_some(profile.color)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    /// 前の版の、OpenAI 互換 API の接続先（1 つだけ）。いまは接続ごとの `ConnectionProfile::base_url` を使い、
    /// これは接続を移すときにだけ読みます。
    pub compatible_base_url: String,
    /// 登録した接続（並べる順）。
    pub connections: Vec<ConnectionProfile>,
    /// Claude Code CLI の場所。空なら自動で探します。
    pub claude_path: String,
    /// 既定の接続（`connections` の ID）とモデル。接続を選んでいないエージェントが使います。
    /// 前の版では Provider の種類の ID でしたが、移した接続の ID は種類の ID と同じです。
    pub provider: Option<String>,
    pub model: Option<String>,
    /// 判定に使うモデル（アプリの設定の権限の「判定に使うモデル」。`judge`）。`None` なら、そのエージェントと同じ接続と
    /// モデル（既定）。選んだ接続が消えていても、そのエージェントと同じにする。
    pub judge_model: Option<JudgeModel>,
    /// 既定のエフォート（`provider::efforts` の値）。エフォートを決めていないエージェントが使います。
    /// 接続 → モデル → エフォートの順に決まるので、接続ではなく既定のモデルと並べて持ちます。`None` ならモデルの既定。
    pub effort: Option<String>,
    /// 前回使ったワークスペース。次に起動したときに戻します。
    pub workspace: Option<PathBuf>,
    /// 自分（人）の名前。チャンネルでのメンション（`@名前`）に使います。
    pub user_name: String,
    /// 自分が前に使った名前（今の名前は入れない。古い順）。前の名前を覚えているエージェントが書いたメンションを、
    /// 自分へのものとして拾うために残します（`other_user_names`）。
    pub past_user_names: Vec<String>,
    /// 自分のアイコン（`avatar::Avatar::id` の形）。無ければ既定のテンプレート。
    pub user_icon: Option<String>,
    /// 自作のスタンプ（同梱のスタンプは含みません）。
    pub stamps: Vec<crate::stamp::Stamp>,
    /// 自動の最適化圧縮を始める、コンテキストの割合（0 は切る）。
    pub auto_compact: u8,
    /// モデルのコンテキストの大きさ（トークン）。`None` なら接続先ごとの既定。
    pub context_window: Option<usize>,
    /// 立ち上げたままの CLI を、使わずにこの分数がたったら閉じる（オフラインにする）。0 なら自動では閉じない。
    pub live_idle_minutes: u32,
    /// OS の通知を出すか。
    pub notifications: bool,
    /// 報告（report_result）の無い「作業が完了しました」の通知も出すか。
    pub plain_notices: bool,
    /// 確認なしで通すツール（`permission::tool_id` の形）。アプリ全体で 1 つ。
    pub always_allow: std::collections::BTreeSet<String>,
    /// 切った tanacode-ex のツールの群（`tool_groups::ToolGroup::id` の形。既定は空で、すべて入）。アプリ全体で 1 つ。
    /// この版の知らない ID もそのまま持ち、保存し直しても残します。
    pub tool_groups_off: std::collections::BTreeSet<String>,
    /// モデルに渡さない MCP のツール（`permission::mcp_tool_id` の形）。アプリ全体で 1 つ。既定は空で、すべて渡す。
    pub mcp_tools_off: std::collections::BTreeSet<String>,
    /// 言語サーバーのプラグインを勧めない（おすすめの「全部出さない」）。Claude Code の `~/.claude.json` の決めも別に読む
    /// （`plugin_cli::RecommendationOff`）。
    pub lsp_recommendation_off: bool,
    /// 勧めない言語サーバーのプラグイン（`name@marketplace`。おすすめの「このプラグインは出さない」）。
    pub lsp_recommendation_never: std::collections::BTreeSet<String>,
    /// サイトごとに控えた 1Password のアイテムのリンク（秘密は控えません）。サイトの順。
    pub credential_links: Vec<crate::onepassword::CredentialLink>,
    /// 内蔵ブラウザで、エージェントに確認なしで許す先（既定の localhost などに足す。`browser_hosts::clean` で
    /// そろえた物。名前の順）。
    pub browser_hosts: Vec<String>,
    /// 画面の言語（`system`・`ja`・`en`。system は OS の言語の設定に合わせます）。
    pub language: String,
    /// 遠隔操作（スマホの画面）の待ち受けを使うか。
    pub remote_enabled: bool,
    /// 遠隔操作の待ち受けのポート（127.0.0.1 のこのポート。転送の先にする）。
    pub remote_port: u16,
    /// スマホで開く、公開する URL（転送が出す https の URL）。空なら未設定。
    pub remote_url: String,
    /// Homebrew で入れたとき、終了するときに用意できた新しいバージョンを入れるか。
    pub update_on_quit: bool,
    /// 画面の言語でない返事と投稿を、ボタンを押さなくても自動で訳すか（既定は切）。
    pub auto_translate: bool,
    /// 利用枠の上限で止まったエージェントを、枠が戻ったら自動で再開するか（既定は入）。
    pub usage_resume: bool,
    /// ソース管理の変更の見せ方（一覧かツリー。既定は一覧）。保存してある値をこの版が知らないときは `None` で、
    /// 画面は一覧にし、保存し直すときもデータベースの値をそのまま残します。
    pub scm_layout: Option<crate::scm_tree::ScmLayout>,
    /// 古いアーカイブを消すまでの日数（既定は消さない）。保存してある値をこの版が知らないときは `None` で、
    /// 消さないものとして扱い、保存し直すときもデータベースの値をそのまま残します。
    pub archive_retention: Option<crate::archive_retention::Retention>,
}

/// 判定に使う接続（`connections` の ID）とモデル。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JudgeModel {
    pub connection: String,
    pub model: String,
}

/// 遠隔操作の待ち受けのポートの既定（tanacode と同じ）。
pub(crate) const DEFAULT_REMOTE_PORT: u16 = 47413;

/// 自分の名前の既定。
pub(crate) const DEFAULT_USER_NAME: &str = "user";

impl Default for Settings {
    fn default() -> Self {
        Self {
            compatible_base_url: String::new(),
            connections: Vec::new(),
            claude_path: String::new(),
            provider: None,
            model: None,
            judge_model: None,
            effort: None,
            workspace: None,
            user_name: DEFAULT_USER_NAME.to_owned(),
            past_user_names: Vec::new(),
            user_icon: None,
            stamps: Vec::new(),
            auto_compact: crate::compact::DEFAULT_AUTO_PERCENT,
            context_window: None,
            live_idle_minutes: crate::provider::DEFAULT_LIVE_IDLE_MINUTES,
            notifications: true,
            plain_notices: true,
            always_allow: Default::default(),
            tool_groups_off: Default::default(),
            mcp_tools_off: Default::default(),
            lsp_recommendation_off: false,
            lsp_recommendation_never: Default::default(),
            credential_links: Vec::new(),
            browser_hosts: Vec::new(),
            language: LANGUAGE_SYSTEM.to_owned(),
            remote_enabled: false,
            remote_port: DEFAULT_REMOTE_PORT,
            remote_url: String::new(),
            update_on_quit: true,
            auto_translate: false,
            usage_resume: true,
            scm_layout: Some(crate::scm_tree::ScmLayout::List),
            archive_retention: Some(crate::archive_retention::Retention::DEFAULT),
        }
    }
}

impl Settings {
    /// 自分の名前を変え、それまでの名前を前の名前として残します。
    pub(crate) fn rename_user(&mut self, name: String) {
        let before = std::mem::replace(&mut self.user_name, name);
        self.past_user_names
            .retain(|past| *past != before && *past != self.user_name);
        if before != self.user_name {
            self.past_user_names.push(before);
        }
    }

    /// 今の名前のほかに、自分のこととみなす名前（前に使った名前と既定の名前）。既定の名前は、名前の記録が無い前の版で
    /// 変えた人のためにも、いつも入れます。
    pub(crate) fn other_user_names(&self) -> Vec<String> {
        let mut names = self.past_user_names.clone();
        if !names.iter().any(|name| name == DEFAULT_USER_NAME) {
            names.push(DEFAULT_USER_NAME.to_owned());
        }
        names.retain(|name| *name != self.user_name);
        names
    }
}

/// 言語の設定の、OS に合わせるもの。
pub(crate) const LANGUAGE_SYSTEM: &str = "system";
/// 選べる言語の設定。
pub(crate) const LANGUAGES: [&str; 3] = [LANGUAGE_SYSTEM, "ja", "en"];

/// 言語の設定から、日本語で出すかを決めます。system なら、OS の優先する言語に日本語があれば日本語
/// （2 番目以降でも日本語にする。tanacode と同じ）。
pub(crate) fn resolve_japanese(setting: &str, preferred: &[String]) -> bool {
    match setting {
        "ja" => true,
        "en" => false,
        _ => preferred.iter().any(|locale| {
            let locale = locale.to_lowercase();
            locale == "ja" || locale.starts_with("ja-") || locale.starts_with("ja_")
        }),
    }
}

/// アプリのデータ領域。macOS では `~/Library/Application Support/tanacode-ex`。
pub(crate) fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = data_dir_override(std::env::var_os(DATA_DIR_ENV)) {
        return Some(dir);
    }
    let home = PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty())?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support/tanacode-ex"))
    } else {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Some(config.join("tanacode-ex"))
    }
}

/// データ領域を変える環境変数。空のフォルダを渡すと、今のデータに触れずに初めての状態から試せます
/// （`make try`）。
pub(crate) const DATA_DIR_ENV: &str = "TANACODE_EX_DATA_DIR";

fn data_dir_override(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

/// ウインドウの位置と大きさを覚えるファイル。データ領域を環境変数で変えたときだけ、その中に置きます
/// （変えていなければ eframe の決まった場所。macOS ではいつものデータ領域の `app.ron`）。
pub(crate) fn window_state_file() -> Option<PathBuf> {
    window_state_file_for(std::env::var_os(DATA_DIR_ENV))
}

fn window_state_file_for(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    data_dir_override(value).map(|dir| dir.join("app.ron"))
}

/// 設定を読みます。データベースにまだ無く、前の版の `settings.json` があれば、それを読んで
/// データベースに移し、ファイルは消します。
pub(crate) fn load() -> Settings {
    // テストでは、利用者の本物のデータ領域（データベース）を開かない（読むだけでも、開くとファイルが作られうる）。
    // テストで設定が要るときは `load_in` に一時フォルダを渡す。
    if cfg!(test) {
        return Settings::default();
    }
    data_dir().map(|dir| load_in(&dir)).unwrap_or_default()
}

pub(crate) fn load_in(data_dir: &Path) -> Settings {
    let Ok(mut db) = Db::open(&db::path_in(data_dir)) else {
        return Settings::default();
    };
    if let Ok(Some(settings)) = db.load_settings() {
        return settings;
    }
    let legacy = data_dir.join("settings.json");
    if !legacy.exists() {
        return Settings::default();
    }
    let settings = load_legacy(&legacy);
    if db.save_settings(&settings).is_ok() {
        let _ = std::fs::remove_file(&legacy);
    }
    settings
}

/// 前の版の `settings.json` を読みます。読めない・壊れているときは、既定の設定を返します。
fn load_legacy(path: &Path) -> Settings {
    let Some(value) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Settings::default();
    };
    let text = |key: &str| {
        value[key]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    Settings {
        compatible_base_url: text("compatibleBaseUrl").unwrap_or_default(),
        claude_path: text("claudePath").unwrap_or_default(),
        // 前の版の `permissionMode` は読まない（どのエージェントも auto で動く）。
        provider: text("provider"),
        model: text("model"),
        workspace: text("workspace").map(PathBuf::from),
        user_name: text("userName")
            .filter(|name| crate::channel::valid_name(name))
            .unwrap_or_else(|| DEFAULT_USER_NAME.to_owned()),
        user_icon: text("userIcon"),
        stamps: crate::stamp::from_value(&value["stamps"]),
        ..Settings::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(id: &str, kind: crate::ProviderKind, color: ProfileColor) -> ConnectionProfile {
        ConnectionProfile {
            id: id.to_owned(),
            name: id.to_owned(),
            kind,
            base_url: String::new(),
            claude_dir: String::new(),
            color,
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        }
    }

    #[test]
    fn 新しい接続の色は_まだ使っていない最初の色で_全部使っていれば最初の色() {
        use crate::ProviderKind::{Claude, OpenAI};
        assert_eq!(ProfileColor::next_free(&[]), ProfileColor::Blue);
        let used = [
            connection("a", Claude, ProfileColor::Blue),
            connection("b", OpenAI, ProfileColor::Orange),
            connection("c", Claude, ProfileColor::Green),
        ];
        // Claude 以外の接続の色（橙）は「使っている」に数えない
        assert_eq!(ProfileColor::next_free(&used), ProfileColor::Orange);
        let only_others = [connection("b", OpenAI, ProfileColor::Blue)];
        assert_eq!(ProfileColor::next_free(&only_others), ProfileColor::Blue);
        let all: Vec<_> = ProfileColor::ALL
            .iter()
            .enumerate()
            .map(|(index, color)| connection(&index.to_string(), Claude, *color))
            .collect();
        assert_eq!(ProfileColor::next_free(&all), ProfileColor::Blue);
    }

    #[test]
    fn 色の_id_は保存して読み戻せ_知らない_id_は読まない() {
        for color in ProfileColor::ALL {
            assert_eq!(ProfileColor::from_id(color.id()), Some(color));
        }
        assert_eq!(ProfileColor::from_id("teal"), None);
        assert_eq!(ProfileColor::from_id(""), None);
    }

    #[test]
    fn 色の点は_claude_の接続が2つ以上あるときの_claude_の接続にだけ出す() {
        use crate::ProviderKind::{Claude, OpenAI};
        let one = [
            connection("a", Claude, ProfileColor::Blue),
            connection("b", OpenAI, ProfileColor::Orange),
            connection("c", OpenAI, ProfileColor::Green),
        ];
        assert!(!shows_profile_colors(&one));
        assert!(
            one.iter()
                .all(|profile| profile_dot(profile, &one).is_none())
        );
        let two = [
            connection("a", Claude, ProfileColor::Blue),
            connection("b", OpenAI, ProfileColor::Orange),
            connection("c", Claude, ProfileColor::Pink),
        ];
        assert_eq!(
            two.iter()
                .map(|profile| profile_dot(profile, &two))
                .collect::<Vec<_>>(),
            [Some(ProfileColor::Blue), None, Some(ProfileColor::Pink)]
        );
    }

    #[test]
    fn データ領域を環境変数で変えたときだけ_窓の位置もその中に覚える() {
        use std::ffi::OsString;
        assert_eq!(
            window_state_file_for(Some(OsString::from("/tmp/try"))),
            Some(PathBuf::from("/tmp/try/app.ron"))
        );
        assert_eq!(window_state_file_for(Some(OsString::new())), None);
        assert_eq!(window_state_file_for(None), None);
        assert_eq!(
            data_dir_override(Some(OsString::from("/tmp/try"))),
            Some(PathBuf::from("/tmp/try"))
        );
        assert_eq!(data_dir_override(Some(OsString::new())), None);
    }

    #[test]
    fn 空のデータ領域では初めての状態になる() {
        let dir = tempfile::tempdir().unwrap();
        let settings = load_in(dir.path());
        assert!(settings.connections.is_empty());
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn 設定はデータベースに保存して読み戻せる() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            compatible_base_url: "https://example.com/v1".to_owned(),
            connections: vec![
                ConnectionProfile {
                    id: "compatible".to_owned(),
                    name: "OpenRouter".to_owned(),
                    kind: crate::ProviderKind::Compatible,
                    base_url: "https://example.com/v1".to_owned(),
                    claude_dir: String::new(),
                    color: ProfileColor::Blue,
                    remote_control: false,
                    cli_mcp: false,
                    server: Default::default(),
                },
                ConnectionProfile {
                    id: "a1".to_owned(),
                    name: "OpenAI（仕事）".to_owned(),
                    kind: crate::ProviderKind::OpenAI,
                    base_url: String::new(),
                    claude_dir: String::new(),
                    color: ProfileColor::Orange,
                    remote_control: false,
                    cli_mcp: false,
                    server: Default::default(),
                },
                ConnectionProfile {
                    id: "c2".to_owned(),
                    name: "Claude（仕事）".to_owned(),
                    kind: crate::ProviderKind::Claude,
                    base_url: String::new(),
                    claude_dir: "/Users/me/.claude-work".to_owned(),
                    // 保存して読み戻せる（既定でない色）。
                    color: ProfileColor::Pink,
                    // Remote Control も保存して読み戻せる。
                    remote_control: true,
                    cli_mcp: false,
                    server: Default::default(),
                },
            ],
            claude_path: "/opt/tools/claude".to_owned(),
            provider: Some("compatible".to_owned()),
            model: Some("some-model".to_owned()),
            // 判定に使うモデルも保存して読み戻せる。
            judge_model: Some(JudgeModel {
                connection: "a1".to_owned(),
                model: "gpt-5-mini".to_owned(),
            }),
            effort: Some("high".to_owned()),
            workspace: Some(PathBuf::from("/tmp/作業")),
            user_name: "hoge".to_owned(),
            past_user_names: vec!["user".to_owned(), "taro".to_owned()],
            user_icon: Some("image:a.png".to_owned()),
            stamps: vec![
                crate::stamp::Stamp {
                    look: crate::stamp::Look::Image("a.png".to_owned()),
                    name: "急ぎ".to_owned(),
                    meaning: "急いで".to_owned(),
                },
                crate::stamp::Stamp {
                    look: crate::stamp::Look::Image("b.png".to_owned()),
                    name: "見て".to_owned(),
                    meaning: "見てください".to_owned(),
                },
            ],
            auto_compact: 60,
            context_window: Some(128_000),
            live_idle_minutes: 5,
            notifications: false,
            plain_notices: false,
            language: "en".to_owned(),
            remote_enabled: true,
            remote_port: 48000,
            remote_url: "https://mac.example.ts.net".to_owned(),
            update_on_quit: false,
            auto_translate: true,
            usage_resume: false,
            scm_layout: Some(crate::scm_tree::ScmLayout::Tree),
            archive_retention: Some(crate::archive_retention::Retention::Days90),
            always_allow: ["mcp:github/search".to_owned(), "terminal".to_owned()]
                .into_iter()
                .collect(),
            tool_groups_off: ["browser".to_owned()].into_iter().collect(),
            mcp_tools_off: ["mcp:github/delete_repo".to_owned()].into_iter().collect(),
            lsp_recommendation_off: true,
            lsp_recommendation_never: ["clangd-lsp@claude-plugins-official".to_owned()]
                .into_iter()
                .collect(),
            credential_links: vec![crate::onepassword::CredentialLink {
                site: "localhost:3000".to_owned(),
                link: format!(
                    "https://start.1password.com/open/i?a={}&v={}&i={}",
                    "A".repeat(26),
                    "b".repeat(26),
                    "c".repeat(26)
                ),
            }],
            browser_hosts: vec!["*.example.test".to_owned(), "myapp.test".to_owned()],
        };
        assert_eq!(load_in(dir.path()), Settings::default());
        let mut db = Db::open(&db::path_in(dir.path())).unwrap();
        db.save_settings(&settings).unwrap();
        assert_eq!(load_in(dir.path()), settings);
        // スタンプを外すと行も消え、並びは一覧のとおり。
        let mut fewer = settings.clone();
        fewer.stamps.remove(0);
        fewer.user_icon = Some("template:3".to_owned());
        db.save_settings(&fewer).unwrap();
        assert_eq!(load_in(dir.path()), fewer);
        assert!(!dir.path().join("settings.json").exists());
    }

    #[test]
    fn 前の版の_settings_json_はデータベースに移して消す() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("settings.json");
        std::fs::write(
            &legacy,
            r#"{"provider":"claude","model":"opus","userName":"hoge","userIcon":"template:2",
                "claudePath":"/opt/claude","stamps":[{"name":"急ぎ","meaning":"急いで","image":"a.png"}]}"#,
        )
        .unwrap();
        let settings = load_in(dir.path());
        assert_eq!(settings.provider.as_deref(), Some("claude"));
        assert_eq!(settings.user_name, "hoge");
        assert_eq!(settings.user_icon.as_deref(), Some("template:2"));
        assert_eq!(settings.claude_path, "/opt/claude");
        assert_eq!(settings.stamps.len(), 1);
        assert!(!legacy.exists());
        // 2 回目からはデータベースから読む。
        assert_eq!(load_in(dir.path()), settings);
    }

    #[test]
    fn 無い設定と壊れた設定は既定に戻す() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_legacy(&dir.path().join("none.json")),
            Settings::default()
        );
        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "{ not json").unwrap();
        assert_eq!(load_legacy(&broken), Settings::default());
        let unknown = dir.path().join("unknown.json");
        std::fs::write(
            &unknown,
            r#"{"permissionMode":"bypass","model":"  ","userName":"あ い"}"#,
        )
        .unwrap();
        assert_eq!(load_legacy(&unknown), Settings::default());
    }
}

#[cfg(test)]
mod language_tests {
    use super::*;

    #[test]
    fn language_follows_the_setting_or_the_os() {
        let os = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(resolve_japanese("system", &os(&["en-US", "ja-JP"])));
        assert!(!resolve_japanese("system", &os(&["en-US"])));
        assert!(resolve_japanese("ja", &os(&["en-US"])));
        assert!(!resolve_japanese("en", &os(&["ja-JP"])));
    }
}
