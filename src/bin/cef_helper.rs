//! 内蔵ブラウザ（CEF）の子プロセス（描画・GPU・ネットワークなど）。
//!
//! .app の `Contents/Frameworks/tanacode-ex Helper*.app` として置き、Chromium がそれぞれの役で起動します。
//! 役は引数（`--type=renderer` など）で決まり、ここは CEF に任せるだけです。

#[cfg(target_os = "macos")]
fn main() {
    let Ok(exe) = std::env::current_exe() else {
        std::process::exit(1);
    };
    // 子プロセスは、.app の Frameworks の中から CEF の .framework を探す。
    let loader = cef::library_loader::LibraryLoader::new(&exe, true);
    if !loader.load() {
        std::process::exit(1);
    }
    let args = cef::args::Args::new();
    // 子プロセスは、macOS のサンドボックスの中で動かす（Chrome と同じ）。
    let mut sandbox = cef::sandbox::Sandbox::new();
    sandbox.initialize(args.as_main_args());
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let code = cef::execute_process(
        Some(args.as_main_args()),
        None::<&mut cef::App>,
        std::ptr::null_mut(),
    );
    drop(sandbox);
    std::process::exit(code.max(0));
}

#[cfg(not(target_os = "macos"))]
fn main() {}
