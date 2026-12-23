//! Finder から窓に落としたファイルを、落とした場所で受け取る側に分けます（tanacode の `editor/dropFiles.ts` にあたる）。
//!
//! 受け取る側はエディタと入力欄（エージェントの会話・チャンネル）の 2 つで、フレームの初め、何も描く前の 1 か所
//! （`decide`）で、落とした位置を 1 回だけ読んでどちらか 1 つに決めます（両方が受ける・どちらも受けない、が起きない）。
//! エディタの枠は前のフレームで描いた所（`register_editor`）を使い、このフレームでエディタを出さないなら入力欄にします。
//! winit は落とした位置を知らせないため、macOS では落とした瞬間（とドラッグしている間）のマウスの位置を窓から読みます。
//! 読めなければ egui の最後のポインタの位置を使い、それも無ければ入力欄が受けます（今までの動きのまま）。

use eframe::egui::{self, Pos2, Rect};
use std::path::PathBuf;

/// 落としたファイルの受け手。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Receiver {
    /// エディタで開く。
    Editor,
    /// 入力欄が受ける（ファイルを添える。フォルダはパスを文に入れる）。
    Composer,
}

/// このフレームに落としたファイルと、受け手・落とした位置。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Drop {
    pub files: Vec<PathBuf>,
    pub receiver: Receiver,
    /// 落とした位置（分からなければ `None`）。
    pub pos: Option<Pos2>,
}

/// 受け手を決めます。エディタの枠（このフレームで出さないなら `None`）の中に落としたときだけエディタ、
/// それ以外（位置が分からないときも）は入力欄です。
pub(crate) fn choose(files: Vec<PathBuf>, pos: Option<Pos2>, editor: Option<Rect>) -> Option<Drop> {
    if files.is_empty() {
        return None;
    }
    let receiver = match (pos, editor) {
        (Some(pos), Some(editor)) if editor.contains(pos) => Receiver::Editor,
        _ => Receiver::Composer,
    };
    Some(Drop {
        files,
        receiver,
        pos,
    })
}

/// エディタを描いた枠と、描いたフレームの番号を置く所。
fn editor_id() -> egui::Id {
    egui::Id::unique("file_drop_editor")
}

/// このフレームの受け手を置く所（決めたフレームの番号と一緒に）。
fn drop_id() -> egui::Id {
    egui::Id::unique("file_drop_decided")
}

/// エディタを描いた枠を覚えます（次のフレームの `decide` が使う）。
pub(crate) fn register_editor(ctx: &egui::Context, rect: Rect) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| data.insert_temp(editor_id(), (frame, rect)));
}

/// 前のフレームでエディタを描いた枠（それより前のものは、エディタを閉じたので使わない）。
fn last_editor(ctx: &egui::Context) -> Option<Rect> {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| data.get_temp::<(u64, Rect)>(editor_id()))
        .filter(|(at, _)| at + 1 >= frame)
        .map(|(_, rect)| rect)
}

/// フレームの初め、何も描く前に 1 回だけ呼び、落としたファイルの受け手を決めます。
/// `editor_shown` はこのフレームでエディタを出すか。エディタが受けるなら、そのファイルを返します（呼ぶ側が開く）。
pub(crate) fn decide(ctx: &egui::Context, editor_shown: bool) -> Vec<PathBuf> {
    let frame = ctx.cumulative_frame_nr();
    let files = dropped(ctx);
    let editor = editor_shown.then(|| last_editor(ctx)).flatten();
    let pos = if files.is_empty() { None } else { pointer(ctx) };
    let decided = choose(files, pos, editor);
    ctx.data_mut(|data| data.insert_temp(drop_id(), (frame, decided.clone())));
    match decided {
        Some(Drop {
            files,
            receiver: Receiver::Editor,
            ..
        }) => files,
        _ => Vec::new(),
    }
}

/// 入力欄が受ける、このフレームに落としたファイル。`area` があれば、その中に落としたものだけ
/// （位置が分からなければ受ける）。エディタが受けたものは受けません。
pub(crate) fn for_composer(ctx: &egui::Context, area: Option<Rect>) -> Vec<PathBuf> {
    let frame = ctx.cumulative_frame_nr();
    let decided = ctx
        .data(|data| data.get_temp::<(u64, Option<Drop>)>(drop_id()))
        .filter(|(at, _)| *at == frame)
        .and_then(|(_, drop)| drop);
    composer_files(decided, area)
}

/// 決めた受け手のうち、入力欄が `area` で受けるもの。
fn composer_files(decided: Option<Drop>, area: Option<Rect>) -> Vec<PathBuf> {
    match decided {
        Some(Drop {
            files,
            receiver: Receiver::Composer,
            pos,
        }) if !matches!((area, pos), (Some(area), Some(pos)) if !area.contains(pos)) => files,
        _ => Vec::new(),
    }
}

/// いまのマウスの位置（egui の点）。ドラッグしている間も読めるよう、macOS では窓から読みます。
fn pointer(ctx: &egui::Context) -> Option<Pos2> {
    native_pointer(ctx).or_else(|| ctx.input(|input| input.pointer.latest_pos()))
}

/// このフレームに落としたファイル（パスの無いものは除く）。
fn dropped(ctx: &egui::Context) -> Vec<PathBuf> {
    ctx.input(|input| {
        input
            .raw
            .dropped_files
            .iter()
            .map(|file| file.path().to_path_buf())
            .filter(|path| !path.as_os_str().is_empty())
            .collect()
    })
}

/// クリップボードにあるファイル（Finder でコピーした物）。貼り付けの知らせが来たときだけ読みます（egui はファイルの
/// 名前の文か、アイコンの絵しか渡さないため）。
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) fn clipboard_files() -> Vec<PathBuf> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
    use objc2_foundation::NSURL;
    let Some(items) = NSPasteboard::generalPasteboard().pasteboardItems() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            // SAFETY: AppKit が持つ、変わらない文字列の定数。
            let url = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
            // Finder はファイルの番号の URL で渡すことがあるので、パスの URL に直す。
            let path = NSURL::URLWithString(&url)?.filePathURL()?.path()?;
            Some(PathBuf::from(path.to_string()))
        })
        .collect()
}

#[cfg(all(not(target_os = "macos"), not(test)))]
pub(crate) fn clipboard_files() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
thread_local! {
    /// テストで、クリップボードにあることにするファイル（本物のクリップボードは読まない）。
    pub(crate) static CLIPBOARD: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn clipboard_files() -> Vec<PathBuf> {
    CLIPBOARD.with(|files| files.borrow().clone())
}

/// ファイルを `area` の上でドラッグしているか（エディタを紫の線で囲むため）。
/// ドラッグの間は位置の知らせが来ないので、描き直しを頼み続けます。
pub(crate) fn hovering(ctx: &egui::Context, area: Rect) -> bool {
    if ctx.input(|input| input.raw.hovered_files.is_empty()) {
        return false;
    }
    ctx.request_repaint();
    pointer(ctx).is_some_and(|pos| area.contains(pos))
}

#[cfg(target_os = "macos")]
static CONTENT_VIEW: std::sync::atomic::AtomicPtr<std::ffi::c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// 窓の contentView を覚えます（アプリを始めるときに 1 回）。
#[cfg(target_os = "macos")]
pub(crate) fn set_content_view(view: *mut std::ffi::c_void) {
    CONTENT_VIEW.store(view, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_os = "macos")]
fn native_pointer(ctx: &egui::Context) -> Option<Pos2> {
    use objc2::{MainThreadMarker, rc::Retained};
    use objc2_app_kit::NSView;
    MainThreadMarker::new()?;
    let view = CONTENT_VIEW.load(std::sync::atomic::Ordering::SeqCst);
    // SAFETY: eframe（winit）の窓の contentView。窓はアプリが終わるまであり、メインスレッドでだけ触る。
    let view = unsafe { Retained::retain(view.cast::<NSView>()) }?;
    let window = view.window()?;
    let at = view.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
    // AppKit の座標は、ふつう左下が原点（winit のビューは上下を返さない）。egui の点は AppKit の点を拡大率で割ったもの。
    let y = if view.isFlipped() {
        at.y
    } else {
        view.bounds().size.height - at.y
    };
    let zoom = f64::from(ctx.zoom_factor());
    Some(Pos2::new((at.x / zoom) as f32, (y / zoom) as f32))
}

#[cfg(not(target_os = "macos"))]
fn native_pointer(_ctx: &egui::Context) -> Option<Pos2> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 コマ描く（描いた絵の受け渡しは捨てる）。
    fn run(ctx: &egui::Context, input: egui::RawInput, add: impl FnMut(&mut egui::Ui)) {
        let mut output = ctx.run_ui(input, add);
        output.textures_delta.clear();
    }

    /// 落としたファイル（中身は読まない）。
    #[derive(Debug)]
    struct TestFile(PathBuf);

    impl egui::DroppedFile for TestFile {
        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            Err("読まない".to_owned())
        }
    }

    fn editor() -> Rect {
        Rect::from_min_max(Pos2::new(100.0, 0.0), Pos2::new(300.0, 200.0))
    }

    fn files() -> Vec<PathBuf> {
        vec![PathBuf::from("/tmp/a.rs")]
    }

    /// 1 コマの中で、決める → 入力欄 → エディタを描く、の順に動かし、エディタと入力欄が受けたものを返す。
    /// `pos` は落とした位置（`None` なら位置の知らせ無し）、`shown` はこのフレームでエディタを出すか。
    fn frame(
        ctx: &egui::Context,
        pos: Option<Pos2>,
        drop: bool,
        shown: bool,
        area: Option<Rect>,
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut input = egui::RawInput::default();
        if let Some(pos) = pos {
            input.events.push(egui::Event::PointerMoved(pos));
        }
        if drop {
            input
                .dropped_files
                .push(std::sync::Arc::new(TestFile(PathBuf::from("/tmp/a.rs"))));
        }
        let mut got = (Vec::new(), Vec::new());
        run(ctx, input, |ui| {
            got.0 = decide(ui.ctx(), shown);
            got.1 = for_composer(ui.ctx(), area);
            if shown {
                register_editor(ui.ctx(), editor());
            }
        });
        got
    }

    #[test]
    fn 受け手はエディタの枠の中のときだけエディタで_それ以外は入力欄() {
        let inside = Some(Pos2::new(150.0, 50.0));
        let outside = Some(Pos2::new(50.0, 50.0));
        let receiver = |pos, editor| choose(files(), pos, editor).map(|drop| drop.receiver);
        assert_eq!(receiver(inside, Some(editor())), Some(Receiver::Editor));
        assert_eq!(receiver(outside, Some(editor())), Some(Receiver::Composer));
        // 位置が分からない・エディタを出さないときは入力欄
        assert_eq!(receiver(None, Some(editor())), Some(Receiver::Composer));
        assert_eq!(receiver(inside, None), Some(Receiver::Composer));
        assert_eq!(choose(Vec::new(), inside, Some(editor())), None);
    }

    #[test]
    fn 入力欄は自分の枠の中か_位置が分からないときに受ける() {
        let composer = Rect::from_min_max(Pos2::new(0.0, 300.0), Pos2::new(400.0, 400.0));
        let to_composer = |pos| choose(files(), pos, None);
        assert_eq!(
            composer_files(to_composer(Some(Pos2::new(10.0, 350.0))), Some(composer)),
            files()
        );
        assert!(
            composer_files(to_composer(Some(Pos2::new(10.0, 10.0))), Some(composer)).is_empty()
        );
        // 位置が分からなければ受ける
        assert_eq!(composer_files(to_composer(None), Some(composer)), files());
        assert_eq!(composer_files(to_composer(None), None), files());
        // エディタが受けたものは受けない
        let to_editor = choose(files(), Some(Pos2::new(150.0, 50.0)), Some(editor()));
        assert!(composer_files(to_editor, None).is_empty());
    }

    #[test]
    fn どのフレームでも_エディタと入力欄のどちらか1つだけが受ける() {
        let inside = Some(Pos2::new(150.0, 50.0));
        // エディタを開いた最初のフレーム: 前のフレームの枠が無いので入力欄
        let ctx = egui::Context::default();
        assert_eq!(frame(&ctx, inside, true, true, None), (Vec::new(), files()));
        // 次のフレームからはエディタ
        assert_eq!(frame(&ctx, inside, true, true, None), (files(), Vec::new()));
        // エディタを閉じたフレーム: 前のフレームの枠があっても、出さないので入力欄
        assert_eq!(
            frame(&ctx, inside, true, false, None),
            (Vec::new(), files())
        );
        // 位置が分からない: 入力欄
        let ctx = egui::Context::default();
        frame(&ctx, None, false, true, None);
        assert_eq!(frame(&ctx, None, true, true, None), (Vec::new(), files()));
        // 落としていないフレームは、どちらも受けない
        assert_eq!(
            frame(&ctx, inside, false, true, None),
            (Vec::new(), Vec::new())
        );
    }

    #[test]
    fn エディタを2フレーム描かなければ枠を忘れる() {
        let ctx = egui::Context::default();
        run(&ctx, egui::RawInput::default(), |ui| {
            register_editor(ui.ctx(), editor());
        });
        let mut seen = Vec::new();
        for _ in 0..2 {
            run(&ctx, egui::RawInput::default(), |ui| {
                seen.push(last_editor(ui.ctx()));
            });
        }
        assert_eq!(seen, vec![Some(editor()), None]);
    }

    #[test]
    fn ドラッグしている間だけ_枠の上かを返す() {
        let ctx = egui::Context::default();
        let hover = |hovered: bool, pos: Pos2| {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(pos));
            if hovered {
                input.hovered_files.push(egui::HoveredFile::default());
            }
            let mut got = false;
            run(&ctx, input, |ui| got = hovering(ui.ctx(), editor()));
            got
        };
        assert!(hover(true, Pos2::new(150.0, 50.0)));
        assert!(!hover(true, Pos2::new(50.0, 50.0)));
        assert!(!hover(false, Pos2::new(150.0, 50.0)));
    }
}
