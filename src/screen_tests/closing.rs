//! 終了の間の入力と、コアが動いていないときの画面のテスト。

use super::*;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput};

fn key(key: Key, pressed: bool) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn button(pressed: bool) -> Event {
    Event::PointerButton {
        pos: Pos2::new(10.0, 10.0),
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// 編集できる入力を一通り。
fn typed() -> RawInput {
    RawInput {
        events: vec![
            Event::PointerMoved(Pos2::new(10.0, 10.0)),
            button(true),
            button(false),
            key(Key::A, true),
            Event::Text("a".to_owned()),
            Event::Paste("貼り付け".to_owned()),
            Event::Cut,
            Event::Ime(egui::ImeEvent::Commit("変換".to_owned())),
            key(Key::A, false),
        ],
        ..RawInput::default()
    }
}

/// 終了してよいと決まった後、実際に閉じるまでに編集すると、保存した後の内容が失われる。
#[test]
fn 終了が決まったら_閉じるまで入力を受けず_離したことだけを伝える() {
    let (mut app, _, _dir) = app();
    let mut input = typed();
    app.hold_events(&mut input);
    assert_eq!(input.events, typed().events);
    assert_eq!(
        app.core.request_quit(0.0, &Default::default()),
        QuitAnswer::Ready
    );
    app.update_public();
    app.hold_events(&mut input);
    let [moved, released, key_up] = &input.events[..] else {
        panic!("{:?}", input.events);
    };
    assert_eq!(*moved, Event::PointerMoved(Pos2::new(10.0, 10.0)));
    assert_eq!(*key_up, key(Key::A, false));
    // 押していたボタンの上で離したことにしない。
    let Event::PointerButton { pos, pressed, .. } = released else {
        panic!("{released:?}");
    };
    assert!(!pressed && pos.x < 0.0 && pos.y < 0.0);
}

#[test]
fn 終了が決まった後の操作は_下書きの保存のほかは行わない() {
    let (mut app, _, _dir) = app();
    let agent = app.core.agents[1].key.clone();
    let rename = |name: &str| {
        Command::Talk(TalkCommand::Rename {
            agent: agent.clone(),
            name: name.to_owned(),
        })
    };
    app.request(rename("before"));
    assert_eq!(app.core.agents[1].name, "before");
    assert_eq!(
        app.core.request_quit(0.0, &Default::default()),
        QuitAnswer::Ready
    );
    app.request(rename("after"));
    assert_eq!(app.core.agents[1].name, "before");
}
