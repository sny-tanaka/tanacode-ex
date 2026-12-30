//! 利用枠の中身。左下の輪と設定のゲージ、スマホの「残高」に出します。描くのは `usage_cards` です。

use super::{Core, local_parts, post_clock};
use crate::{
    ProviderKind,
    l10n::L10n,
    settings::{ConnectionProfile, ProfileColor},
    usage_limit::{Limit, Limits, Window},
};
use std::collections::HashSet;

/// 1 つのアカウントの、左下に出すもの。
pub(crate) struct UsageAccount {
    pub name: String,
    pub kind: ProviderKind,
    /// 接続の色（Claude の接続が 2 つ以上のときだけ）。
    pub dot: Option<ProfileColor>,
    pub limits: Option<Limits>,
}

/// ゲージの色の段。ふつうは `GAUGE`、手前で `WARN`、達したら `DANGER`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GaugeLevel {
    Normal,
    Near,
    Full,
}

impl GaugeLevel {
    /// 割合（0〜100）を、`near` 以上で手前、`full` 以上で達した、にします。
    pub(crate) fn of(percent: f32, near: f32, full: f32) -> Self {
        if percent >= full {
            Self::Full
        } else if percent >= near {
            Self::Near
        } else {
            Self::Normal
        }
    }

    /// スマホの画面での名前（`app.css` の `.usage-cell` のクラス）。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Near => "near",
            Self::Full => "full",
        }
    }
}

/// 利用枠の輪の色の組（赤、緑、青）。Mac の輪（`fx::RingHue`）とスマホの「残高」で同じ値を使います。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hue {
    /// 使った部分の始まり・真ん中・終わりの色。
    pub stops: [[u8; 3]; 3],
    /// 輪の中の割合の文字の色。
    pub text: [u8; 3],
}

// ロゴ（`assets/logo-text.svg`・`assets/icon.svg`）に合わせた青緑・青・紫・桃。`WARN` と `DANGER` に似た橙と赤は使いません。
const LOGO_TEAL: [u8; 3] = [0x6b, 0xe8, 0xe9];
const LOGO_BLUE: [u8; 3] = [0x55, 0xaa, 0xf3];
const LOGO_PERIWINKLE: [u8; 3] = [0x8f, 0xa2, 0xee];
const LOGO_PURPLE: [u8; 3] = [0xb7, 0x8d, 0xf5];
const LOGO_PINK: [u8; 3] = [0xe5, 0x6f, 0xcc];

impl Hue {
    /// CSS の色（`#rrggbb`）。
    pub(crate) fn css([red, green, blue]: [u8; 3]) -> String {
        format!("#{red:02x}{green:02x}{blue:02x}")
    }

    /// Claude Code: 青緑 → 青 → 紫。
    pub(crate) const CLAUDE: Self = Self {
        stops: [LOGO_TEAL, LOGO_BLUE, LOGO_PURPLE],
        text: LOGO_TEAL,
    };
    /// Codex: 青 → 紫 → 桃。
    pub(crate) const CODEX: Self = Self {
        stops: [LOGO_PERIWINKLE, LOGO_PURPLE, LOGO_PINK],
        text: LOGO_PURPLE,
    };
    /// そのほかの接続: 青緑 → 青 → 青紫（今は利用枠の届く接続が無い）。
    pub(crate) const OTHER: Self = Self {
        stops: [LOGO_TEAL, LOGO_BLUE, LOGO_PERIWINKLE],
        text: LOGO_BLUE,
    };

    /// 接続の種類ごとの色。
    pub(crate) fn of(kind: ProviderKind) -> Self {
        match kind {
            ProviderKind::Claude => Self::CLAUDE,
            ProviderKind::Codex => Self::CODEX,
            ProviderKind::Ollama
            | ProviderKind::OpenAI
            | ProviderKind::Gemini
            | ProviderKind::Compatible
            | ProviderKind::Antigravity => Self::OTHER,
        }
    }
}

/// 利用枠の名前（設定の「接続」）。
pub(crate) fn usage_label(l: &L10n, window: &Window) -> String {
    match window {
        Window::FiveHour => l.t("usage_five_hour"),
        Window::Week => l.t("usage_week"),
        Window::WeekModel(model) => l.t("usage_week_model").replace("{model}", model),
        Window::Minutes(minutes) => usage_minutes(l, *minutes),
        Window::Named {
            name,
            minutes: Some(minutes),
        } => l
            .t("usage_named")
            .replace("{window}", &usage_minutes(l, *minutes))
            .replace("{name}", name),
        Window::Named { name, .. } => name.clone(),
    }
}

pub(crate) fn usage_minutes(l: &L10n, minutes: u64) -> String {
    if minutes.is_multiple_of(1440) {
        l.tn("usage_days", (minutes / 1440) as usize)
    } else {
        l.tn("usage_hours", minutes.div_ceil(60) as usize)
    }
}

/// 利用枠のゲージの色の段（8 割から黄、使い切ったら赤）。
pub(crate) fn usage_level(percent: f32) -> GaugeLevel {
    GaugeLevel::of(percent, USAGE_NEAR, USAGE_FULL)
}

/// 利用枠の短い名前（左下の輪の下）。モデル別の枠は、サーバーが付けたモデルの名前だけにする。
pub(crate) fn usage_short_label(l: &L10n, window: &Window) -> String {
    match window {
        Window::FiveHour => l.t("usage_five_hour_short"),
        Window::Week => l.t("usage_week_short"),
        Window::WeekModel(name) => name.clone(),
        Window::Named {
            name,
            minutes: Some(minutes),
        } => format!(
            "{name} {}",
            usage_short_label(l, &Window::Minutes(*minutes))
        ),
        Window::Named { name, .. } => name.clone(),
        Window::Minutes(minutes) if minutes.is_multiple_of(1440) => l
            .t("usage_days_short")
            .replace("{n}", &(minutes / 1440).to_string()),
        Window::Minutes(minutes) => l
            .t("usage_hours_short")
            .replace("{n}", &minutes.div_ceil(60).to_string()),
    }
}

/// 枠が戻るまで: 1 日より先なら時刻、それより近ければ残りの時間。
pub(crate) fn usage_reset_text(l: &L10n, limit: &Limit, now: u64) -> String {
    let Some(at) = limit.resets_at else {
        return String::new();
    };
    if at <= now {
        return l.t("usage_reset_done");
    }
    let rest = at - now;
    if rest >= USAGE_CLOCK_AFTER_SECS {
        return l
            .t("usage_resets_at")
            .replace("{time}", &post_clock(at, now));
    }
    let minutes = rest.div_ceil(60);
    let time = if minutes >= 60 {
        l.t("usage_hm")
            .replace("{h}", &(minutes / 60).to_string())
            .replace("{m}", &(minutes % 60).to_string())
    } else {
        l.tn("usage_m", minutes as usize)
    };
    l.t("usage_resets_in").replace("{time}", &time)
}

/// 戻るまでがこれ以上なら、残りの時間ではなく戻る時刻で出す（秒。1 日）。
pub(crate) const USAGE_CLOCK_AFTER_SECS: u64 = 24 * 3600;

/// 利用枠のゲージの黄（手前）と赤（使い切った）の割合。
pub(crate) const USAGE_NEAR: f32 = 80.0;

pub(crate) const USAGE_FULL: f32 = 100.0;

/// 輪の下の、枠が戻る日時（今日なら時刻だけ）。いつまでも同じ字で済むよう、「あと n 分」はツールチップにだけ出す。
/// 先の日時しか出さず、いちばん長い枠でも 1 年より短いので、年は書かない。
pub(crate) fn ring_time(l: &L10n, limit: &Limit, now: u64) -> String {
    let Some(at) = limit.resets_at else {
        return String::new();
    };
    if at <= now {
        return l.t("usage_reset_done");
    }
    let (year, month, day, hour, minute) = local_parts(at);
    let (this_year, this_month, today, ..) = local_parts(now);
    if (year, month, day) == (this_year, this_month, today) {
        format!("{hour}:{minute:02}")
    } else {
        format!("{month}/{day} {hour}:{minute:02}")
    }
}

/// 利用枠のある接続（Claude Code・Codex）と、その利用枠。同じアカウントの接続は、最初の 1 つにまとめます。
pub(crate) fn usage_accounts(connections: &[ConnectionProfile]) -> Vec<UsageAccount> {
    let mut seen = HashSet::new();
    connections
        .iter()
        .filter_map(|profile| {
            let key = crate::provider::usage_key(profile)?;
            seen.insert(key.clone()).then(|| UsageAccount {
                name: profile.name.clone(),
                kind: profile.kind,
                dot: crate::settings::profile_dot(profile, connections),
                limits: crate::usage_limit::get(&key),
            })
        })
        .collect()
}

impl Core {
    /// 利用枠のある接続と、その利用枠。
    pub(crate) fn usage_accounts(&self) -> Vec<UsageAccount> {
        usage_accounts(&self.settings.connections)
    }
}
