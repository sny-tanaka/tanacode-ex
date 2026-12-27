//! スマホの「自分」の画面（ステータス・名前とアイコン・自作のスタンプ）と「残高」の画面（利用枠）。
//!
//! - 返事を待つ依頼（`remote_app::MeRequest`）です。変える道と検証は、Mac の左下のメニューとプロフィールの画面と同じ物を使います。
//! - 画像はスマホで小さくした物が届き、Mac の取り込み（`avatar::import_bytes`。正方形に切り抜いて PNG で置く）を通します。
//!
//! `app` の子のモジュールです。

use super::*;
use crate::remote_app::{MeDeed, MeRequest};
use base64::Engine;
use serde_json::{Value, json};

fn refused(field: &str, reason: String) -> Value {
    json!({ "state": "refused", "field": field, "reason": reason })
}

/// 利用枠の段階の、スマホの画面での名前（`app.css` の `.usage-cell` のクラス）。
fn level_id(level: status_ui::GaugeLevel) -> &'static str {
    match level {
        status_ui::GaugeLevel::Normal => "normal",
        status_ui::GaugeLevel::Near => "near",
        status_ui::GaugeLevel::Full => "full",
    }
}

/// 接続の種類ごとの輪の色（Mac の左下と同じ値）。`app.js` が CSS の変数にする。
fn hue_for_phone(kind: ProviderKind) -> Value {
    let hue = usage_cards::ring_hue(kind);
    json!({ "stops": hue.stops.map(css_hex), "text": css_hex(hue.text) })
}

/// 届いた画像を `dir` に取り込みます。
fn import_image(data: &str, dir: &Path) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| error.to_string())?;
    avatar::import_bytes(&bytes, dir)
}

impl TanacodeApp {
    pub(super) fn answer_me_request(&mut self, request: &MeRequest, now: f64) {
        let done = json!({ "state": "done" });
        let value = match &request.deed {
            MeDeed::Open => self.me_for_phone(),
            MeDeed::Usage => self.usages_for_phone(),
            MeDeed::Rename { name } => match self.check_user_name(name) {
                Ok(_) => {
                    self.rename_user(name);
                    done
                }
                Err(reason) => refused("name", reason),
            },
            MeDeed::Icon { icon } => match icon.as_deref().map(Avatar::from_id) {
                Some(None | Some(Avatar::Image(_))) => {
                    refused("icon", self.core.l.t("avatar_failed"))
                }
                chosen => {
                    self.set_avatar(&Member::User, chosen.flatten());
                    done
                }
            },
            MeDeed::Picture { data } => {
                match self.import_for_phone(data, self.core.avatars_dir.clone()) {
                    Ok(file) => {
                        self.set_avatar(&Member::User, Some(Avatar::Image(file)));
                        done
                    }
                    Err(reason) => refused("icon", reason),
                }
            }
            MeDeed::Status { status, until } => {
                let later = until.is_none_or(|until| until > store::now_secs());
                match UserStatus::parse(status).filter(|_| later) {
                    Some(status) => {
                        // 終わりを決められるのは取り込み中だけ（Mac のメニューと同じ）。
                        let until = until.filter(|_| status == UserStatus::Busy);
                        self.set_status(status, until, now);
                        done
                    }
                    None => refused("status", self.core.l.t("schedule_past")),
                }
            }
            MeDeed::AddStamp {
                name,
                meaning,
                data,
            } => self.add_stamp_from_phone(name, meaning, data),
            MeDeed::RemoveStamp { name } => {
                if self
                    .core
                    .settings
                    .stamps
                    .iter()
                    .any(|stamp| stamp.name == *name)
                    && !self.core.stamp_removing(name)
                {
                    self.remove_stamp(name);
                    done
                } else {
                    json!({ "state": "gone" })
                }
            }
        };
        request.answer.send(value);
    }

    pub(super) fn import_for_phone(
        &self,
        data: &str,
        dir: Option<PathBuf>,
    ) -> Result<String, String> {
        dir.ok_or_else(String::new)
            .and_then(|dir| import_image(data, &dir))
            .map_err(|error| {
                format!("{} {error}", self.core.l.t("avatar_failed"))
                    .trim()
                    .to_owned()
            })
    }

    fn add_stamp_from_phone(&mut self, name: &str, meaning: &str, data: &str) -> Value {
        // 名前は、画像を置く前に確かめる（使えない名前で、不要な画像を残さない）。消すのを待っているスタンプの名前は使える。
        let kept: Vec<Stamp> = (self.core.settings.stamps.iter())
            .filter(|stamp| !self.core.stamp_removing(&stamp.name))
            .cloned()
            .collect();
        if let Err(reason) = stamp::check_new_name(&kept, name) {
            return refused("name", reason.text(&self.core.l));
        }
        let image = match self.import_for_phone(data, self.core.stamps_dir.clone()) {
            Ok(image) => image,
            Err(reason) => return refused("image", reason),
        };
        let added = self.add_stamp(&StampDraft {
            image: Some(image),
            name: name.to_owned(),
            meaning: meaning.to_owned(),
        });
        match added {
            Ok(()) => json!({ "state": "done" }),
            Err(reason) => refused("name", reason),
        }
    }

    fn me_for_phone(&self) -> Value {
        let status = self.core.presence.status();
        let statuses: Vec<Value> = [UserStatus::Active, UserStatus::Busy, UserStatus::Away]
            .into_iter()
            .map(|status| {
                json!({
                    "id": status.id(),
                    "name": self.core.l.t(status.label_key()),
                    "hint": self.core.l.t(status.hint_key()),
                })
            })
            .collect();
        let icons: Vec<Value> = (0..avatar::TEMPLATES)
            .map(|index| {
                let icon = Avatar::Template(index);
                json!({ "id": icon.id(), "face": crate::face_image::avatar_url(&icon, index, None) })
            })
            .collect();
        let stamps: Vec<Value> = (self.core.settings.stamps.iter())
            .filter(|stamp| !self.core.stamp_removing(&stamp.name))
            .map(|stamp| json!({ "name": stamp.name, "meaning": stamp.meaning }))
            .collect();
        json!({
            "state": "ready",
            "name": self.core.user_name(),
            "default": settings::DEFAULT_USER_NAME,
            "icon": self.core.settings.user_icon,
            "icons": icons,
            "status": status.id(),
            "until": self.core.presence.until(),
            "statuses": statuses,
            "stamps": stamps,
        })
    }

    /// 「残高」の画面の中身。
    fn usages_for_phone(&self) -> Value {
        let now = store::now_secs();
        let accounts: Vec<Value> = self
            .usage_accounts()
            .iter()
            .map(|account| usage_for_phone(&self.core.l, account, now))
            .collect();
        json!({ "state": "ready", "accounts": accounts })
    }
}

/// 利用枠のある接続 1 つ。
fn usage_for_phone(l: &L10n, account: &usage_cards::UsageAccount, now: u64) -> Value {
    let limits = account
        .limits
        .as_ref()
        .filter(|limits| !limits.limits.is_empty());
    let rows: Vec<Value> = limits
        .iter()
        .flat_map(|limits| &limits.limits)
        .map(|limit| {
            let percent = limit.percent_at(now);
            json!({
                "name": usage_label(l, &limit.window),
                "short": usage_short_label(l, &limit.window),
                "percent": percent.round(),
                "level": level_id(usage_level(percent)),
                "reset": usage_reset_text(l, limit, now),
                "time": usage_cards::ring_time(l, limit, now),
            })
        })
        .collect();
    let note = limits.map_or_else(
        || l.t("usage_none"),
        |limits| {
            let updated = l
                .t("usage_updated")
                .replace("{time}", &post_clock(limits.updated_at, now));
            match &limits.plan {
                Some(plan) => format!("{updated} · {}", l.t("usage_plan").replace("{plan}", plan)),
                None => updated,
            }
        },
    );
    let mut value = json!({ "name": account.name, "limits": rows, "note": note });
    // 輪が無ければ色も無い。
    if limits.is_some() {
        value["hue"] = hue_for_phone(account.kind);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 残高の輪の段階は_80_と_100_で変わる() {
        let level = |percent| level_id(usage_level(percent));
        assert_eq!(
            [0.0, 79.9, 80.0, 99.9, 100.0].map(level),
            ["normal", "normal", "near", "near", "full"]
        );
    }

    #[test]
    fn 残高の輪の色は_mac_の左下と同じ値を渡し_ページには書かない() {
        let page = [
            include_str!("../assets/remote/app.js"),
            include_str!("../assets/remote/app.css"),
        ]
        .map(str::to_lowercase);
        for kind in ProviderKind::ALL {
            let hue = usage_cards::ring_hue(kind);
            let sent = hue_for_phone(kind);
            let drawn = [0.0, 0.5, 1.0].map(|along| {
                css_hex(status_ui::ring_color(
                    status_ui::GaugeLevel::Normal,
                    hue,
                    along,
                ))
            });
            assert_eq!(sent, json!({ "stops": drawn, "text": css_hex(hue.text) }));
            for color in drawn {
                assert!(
                    !page.iter().any(|source| source.contains(&color)),
                    "{color}"
                );
            }
        }
        assert_eq!(
            hue_for_phone(ProviderKind::Claude),
            json!({ "stops": ["#6be8e9", "#55aaf3", "#b78df5"], "text": "#6be8e9" })
        );
        assert_eq!(
            hue_for_phone(ProviderKind::Codex),
            json!({ "stops": ["#8fa2ee", "#b78df5", "#e56fcc"], "text": "#b78df5" })
        );
    }

    #[test]
    fn 残高の返事には_枠がある接続だけ輪の色を付ける() {
        use crate::usage_limit::{Limit, Limits, Window};
        let account = |limits| usage_cards::UsageAccount {
            name: "Work".to_owned(),
            kind: ProviderKind::Codex,
            dot: None,
            limits,
        };
        let l = L10n::load(true);
        let sent = |limits| usage_for_phone(&l, &account(limits), 0);
        let week = Limit {
            window: Window::Week,
            percent: 40.0,
            resets_at: None,
        };
        let shown = sent(Some(Limits {
            limits: vec![week],
            ..Limits::default()
        }));
        assert_eq!(shown["limits"].as_array().unwrap().len(), 1);
        assert_eq!(shown["hue"], hue_for_phone(ProviderKind::Codex));
        for limits in [None, Some(Limits::default())] {
            let shown = sent(limits);
            assert_eq!(shown["limits"], json!([]));
            assert!(shown.get("hue").is_none(), "{shown}");
        }
    }
}
