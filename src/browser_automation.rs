//! ページに「自動操作中」（`navigator.webdriver`）と伝えるかを、実際の状態に合わせるための部品。
//!
//! Chromium に `--remote-debugging-pipe` を付けると、人が操作しているタブも含めて `navigator.webdriver` が `true` に
//! なります。`cef_host` が起動時にその全体の設定を切り、エージェントが操作するタブだけを CDP で `true` にします。
//! いつ `true` にするかは `browser::Browsers` が決め、ここには CEF を起動せずに確かめられる部分を置きます。

use serde_json::{Value, json};

/// `navigator.webdriver` を変える CDP のメソッド。
pub(crate) const OVERRIDE: &str = "Emulation.setAutomationOverride";
/// 別オリジンのフレームは別のターゲットになり、タブへの設定が届かないので、自動で接続して同じ設定をする。
pub(crate) const AUTO_ATTACH: &str = "Target.setAutoAttach";
/// 接続で止まっているフレームを動かす。
pub(crate) const RESUME: &str = "Runtime.runIfWaitingForDebugger";
const SEND_TO_FRAME: &str = "Target.sendMessageToTarget";

pub(crate) fn override_params(on: bool) -> Value {
    json!({ "enabled": on })
}

/// フレームへの自動接続の設定。`wait` なら、設定が済むまで新しいフレームを止める。
pub(crate) fn auto_attach_params(on: bool, wait: bool, flatten: bool) -> Value {
    if on {
        json!({ "autoAttach": true, "waitForDebuggerOnStart": wait, "flatten": flatten,
            "filter": [{ "type": "iframe" }] })
    } else {
        json!({ "autoAttach": false, "waitForDebuggerOnStart": false, "flatten": flatten })
    }
}

/// CEF の `send_dev_tools_message` に渡す JSON。CEF は `id` が先頭にある物だけを受け付ける。
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CEF は macOS だけ")
)]
pub(crate) fn message(id: i32, method: &str, params: &Value) -> String {
    format!(
        "{{\"id\":{id},\"method\":{},\"params\":{params}}}",
        json!(method)
    )
}

/// `path`（外側から順の sessionId）のフレームに届く、タブへのメッセージのメソッドと引数。
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CEF は macOS だけ")
)]
pub(crate) fn to_frame(path: &[String], method: &str, params: &Value) -> (String, Value) {
    path.iter().rev().fold(
        (method.to_owned(), params.clone()),
        |(method, params), session| {
            (
                SEND_TO_FRAME.to_owned(),
                json!({ "sessionId": session, "message": message(1, &method, &params) }),
            )
        },
    )
}

/// タブの CDP の知らせが、フレームに接続した知らせなら、そのフレームまでの sessionId を外側から順に返す
/// （入れ子のフレームの知らせは、親のフレームからのメッセージとして届く）。
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CEF は macOS だけ")
)]
pub(crate) fn attached_frame(method: &str, params: &Value) -> Option<Vec<String>> {
    let (mut method, mut params) = (method.to_owned(), params.clone());
    let mut path = Vec::new();
    loop {
        path.push(params["sessionId"].as_str()?.to_owned());
        match method.as_str() {
            "Target.attachedToTarget" => return Some(path),
            "Target.receivedMessageFromTarget" => {
                let inner: Value = serde_json::from_str(params["message"].as_str()?).ok()?;
                method = inner["method"].as_str()?.to_owned();
                params = inner["params"].clone();
            }
            _ => return None,
        }
    }
}

/// 自動操作中のページが開いたタブの、最初の読み込みをどうするか。
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CEF は macOS だけ")
)]
pub(crate) enum Load {
    Continue,
    Wait,
    Cancel,
}

enum Stage<C> {
    /// `Browsers` の設定を待っている。止めた読み込みがあれば、続けるための物を持つ。
    Waiting(Option<C>),
    Released,
    Expired,
}

/// 自動操作中のページが開いたタブの読み込みを、`Browsers` が `navigator.webdriver` を決めるまで止める。
/// 後から設定すると、最初のスクリプトが `false` を読んでしまう。
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CEF は macOS だけ")
)]
pub(crate) struct FirstLoad<C>(std::sync::Mutex<Stage<C>>);

#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "CEF は macOS だけ")
)]
impl<C> FirstLoad<C> {
    pub(crate) fn new() -> Self {
        Self(std::sync::Mutex::new(Stage::Waiting(None)))
    }

    fn stage(&self) -> std::sync::MutexGuard<'_, Stage<C>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 読み込みが始まる。`Wait` なら `resume` を預かる。
    pub(crate) fn arrive(&self, resume: C) -> Load {
        match &mut *self.stage() {
            Stage::Waiting(held) => {
                *held = Some(resume);
                Load::Wait
            }
            Stage::Released => Load::Continue,
            Stage::Expired => Load::Cancel,
        }
    }

    /// 設定が済んだ。返した物で読み込みを続ける（ロックの外で呼べるように返す）。時間切れの後でも、これからの
    /// 読み込みは止めない。
    pub(crate) fn release(&self) -> Option<C> {
        match std::mem::replace(&mut *self.stage(), Stage::Released) {
            Stage::Waiting(held) => held,
            Stage::Released | Stage::Expired => None,
        }
    }

    /// 設定が済まないまま時間切れになった。返した物で読み込みを取り消す。設定が済むまでの読み込みも取り消す。
    pub(crate) fn expire(&self) -> Option<C> {
        let mut stage = self.stage();
        let Stage::Waiting(held) = &mut *stage else {
            return None;
        };
        let held = held.take();
        *stage = Stage::Expired;
        held
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 設定が済むまで最初の読み込みを止め_時間切れなら取り消す() {
        let load = FirstLoad::new();
        assert_eq!(load.arrive(1), Load::Wait);
        assert_eq!(load.release(), Some(1));
        assert_eq!(load.arrive(2), Load::Continue);
        // 済んだ後の時間切れは、読み込みに影響しない
        assert_eq!(load.expire(), None);
        assert_eq!(load.arrive(3), Load::Continue);

        let load = FirstLoad::new();
        assert_eq!(load.arrive(1), Load::Wait);
        assert_eq!(load.expire(), Some(1));
        assert_eq!(load.arrive(2), Load::Cancel);
        // 時間切れの後に設定が済めば、次の読み込みからは開ける
        assert_eq!(load.release(), None);
        assert_eq!(load.arrive(3), Load::Continue);
    }

    #[test]
    fn 読み込みより先に設定が済めば止めない() {
        let load = FirstLoad::new();
        assert_eq!(load.release(), None);
        assert_eq!(load.arrive(1), Load::Continue);
    }

    #[test]
    fn 入れ子のフレームの接続を読み取り_同じフレームへメッセージを送る() {
        let attached =
            json!({ "method": "Target.attachedToTarget", "params": { "sessionId": "B" } });
        let params = json!({ "sessionId": "A", "message": attached.to_string() });
        let path = attached_frame("Target.receivedMessageFromTarget", &params).unwrap();
        assert_eq!(path, ["A", "B"]);
        assert_eq!(
            attached_frame("Target.attachedToTarget", &json!({ "sessionId": "A" })).unwrap(),
            ["A"]
        );
        assert_eq!(
            attached_frame("Page.loadEventFired", &json!({ "sessionId": "A" })),
            None
        );

        let (method, params) = to_frame(&path, OVERRIDE, &override_params(true));
        assert_eq!(
            (method.as_str(), &params["sessionId"]),
            (SEND_TO_FRAME, &json!("A"))
        );
        let outer: Value = serde_json::from_str(params["message"].as_str().unwrap()).unwrap();
        assert_eq!(outer["params"]["sessionId"], "B");
        let inner: Value =
            serde_json::from_str(outer["params"]["message"].as_str().unwrap()).unwrap();
        assert_eq!(inner["method"], OVERRIDE);
        assert_eq!(inner["params"]["enabled"], true);
    }

    #[test]
    fn cef_へのメッセージは_id_を先頭にする() {
        let text = message(7, OVERRIDE, &override_params(true));
        assert!(text.starts_with("{\"id\":7,\"method\":"));
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["params"]["enabled"],
            true
        );
    }
}
