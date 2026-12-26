//! ウィンドウが隠れている間に macOS の App Nap で処理が遅れるのを防ぎます。
//!
//! App Nap は、どのウィンドウも見えないアプリのタイマーを間引き、CPU の優先度を下げます。スマホへの応答とエージェントの
//! 作業が遅れるので、その間だけ `NSProcessInfo` に作業中だと伝えます。Mac のスリープは妨げません。

#[cfg(target_os = "macos")]
use objc2::{
    rc::Retained,
    runtime::{NSObjectProtocol, ProtocolObject},
};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// 作業中だと伝えている間だけ中身を持ちます。捨てると解除します。
#[derive(Default)]
pub(crate) struct Awake {
    #[cfg(target_os = "macos")]
    activity: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

impl Awake {
    /// 作業中かどうかを合わせます。変わっていなければ何もしません。
    #[cfg(target_os = "macos")]
    pub(crate) fn set(&mut self, on: bool) {
        if on == self.activity.is_some() {
            return;
        }
        let process = NSProcessInfo::processInfo();
        if let Some(activity) = self.activity.take() {
            // SAFETY: `beginActivityWithOptions_reason` が返した物を、ここで 1 回だけ渡す
            unsafe { process.endActivity(&activity) };
        } else {
            self.activity = Some(process.beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                &NSString::from_str("Agents are working or a phone is connected"),
            ));
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn set(&mut self, _on: bool) {}

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn is_on(&self) -> bool {
        self.activity.is_some()
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn mac_のスリープは妨げない() {
        assert!(
            !NSActivityOptions::UserInitiatedAllowingIdleSystemSleep
                .contains(NSActivityOptions::IdleSystemSleepDisabled)
        );
    }
}
