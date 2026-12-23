//! OS の通知（macOS の通知センター）。tanacode と同じく、題は「tanacode-ex」、音は Glass です。
//!
//! 通知を押すと `on_click` を呼びます。通知が押されるか消されるまで待つので、通知ごとにスレッドを 1 つ使います。
//! macOS 以外では何もしません（画面の中の知らせだけになります）。

/// 通知を出します。押されたら `on_click` を呼びます（ほかのスレッドから呼ばれます）。
pub(crate) fn show(subtitle: String, body: String, on_click: impl FnOnce() + Send + 'static) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::thread::Builder::new()
            .name("notification".to_owned())
            .spawn(move || macos::show(&subtitle, &body, on_click));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (subtitle, body, on_click);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use mac_notification_sys::{Notification, NotificationResponse, set_application};
    use std::sync::Once;

    /// `scripts/package-macos.sh` で作る `.app` の識別子。
    const BUNDLE_ID: &str = "com.sny-tanaka.tanacode-ex";
    /// `.app` に入れずに動かしているとき（`cargo run` など）の差出人。
    const FALLBACK_BUNDLE_ID: &str = "com.apple.Finder";

    static APPLICATION: Once = Once::new();

    pub(super) fn show(subtitle: &str, body: &str, on_click: impl FnOnce()) {
        APPLICATION.call_once(|| {
            let _ = set_application(if crate::in_app_bundle() {
                BUNDLE_ID
            } else {
                FALLBACK_BUNDLE_ID
            });
        });
        let response = Notification::new()
            .title("tanacode-ex")
            .subtitle(subtitle)
            .message(body)
            .sound("Glass")
            .wait_for_click(true)
            .send();
        if matches!(response, Ok(NotificationResponse::Click)) {
            on_click();
        }
    }
}
