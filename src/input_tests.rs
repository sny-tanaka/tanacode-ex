//! 入力欄から送る側のテスト。コアの分離の段階 5 で、送信と予約をコアへの操作に置き換えても動きが変わらないことを確かめます。

use super::composer::ComposerKey;
use super::tests::{attach_now, connect_review_prompt, ollama_app, workspace};
use super::*;

/// つながるのを待つ間に加えた物は、押したときには無くても一緒に送る。送り直しをコアに移しても、押したときの物だけを
/// 送って、後から加えた物を欄から消さないようにする。
#[test]
fn 接続を待つ間に添えたファイルと引用は_送り直すときに一緒に送る() {
    let dir = workspace();
    let store = tempfile::tempdir().unwrap();
    let mut app = ollama_app(dir.path());
    app.core.post_images_dir = Some(store.path().to_path_buf());
    app.select_agent(0);
    let key = ComposerKey::Agent(app.agent().key.clone());
    let text = "/mcp__github__pr_review 456".to_owned();
    app.shown_view_mut().input.clone_from(&text);
    app.shown_view_mut().waiting_prompt = Some((1, text));
    app.agent_mut().connect_wait = Some(1);
    app.agent_mut().mcp_connecting = true;
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "メモ").unwrap();
    attach_now(&mut app, key.clone(), &[file]);
    let quote = PostQuote::whole("row".to_owned());
    app.quotes.insert(key.clone(), quote.clone());
    connect_review_prompt(&mut app);
    // 受け箱に入った物を見られるよう、別の作業中にする。
    app.agent_mut().busy = true;
    app.agent().tx.send(UiEvent::McpConnected).unwrap();
    app.handle_events(1.0);
    let waiting = &app.agent().inbox;
    assert_eq!(waiting.len(), 1, "{}", app.last_error);
    assert_eq!(waiting[0].images.len(), 1);
    assert_eq!(entry_quote::of_delivery(&waiting[0]), Some(quote));
    assert!(app.shown_view().input.is_empty());
    assert!(!app.attachments.contains_key(&key) && !app.quotes.contains_key(&key));
}

#[test]
fn 過ぎた時刻の予約は断り_文と引用を入力欄に残す() {
    let dir = workspace();
    let mut app = ollama_app(dir.path());
    app.select_agent(0);
    let key = ComposerKey::Agent(app.agent().key.clone());
    let quote = PostQuote::whole("row".to_owned());
    app.quotes.insert(key.clone(), quote.clone());
    app.append_input(&key, "引いた文", Some(vec![TextPart::quote("引いた文")]));
    app.schedule_input(store::now_secs() - 1);
    assert_eq!(app.last_error, app.public.l.t("schedule_past"));
    assert!(app.core.scheduled.list(None).is_empty());
    assert_eq!(app.shown_view().input, "引いた文");
    assert_eq!(app.quotes.get(&key), Some(&quote));
    // 人が打っていない文だという記録も残し、送り直すときに人の文として扱わない。
    assert!(app.inserted_text.contains_key(&key));
}
