// 動いているアプリの様子を外から見る小さな道具（scripts/check-release-app.sh が使う）。画面の録画の許可は要りません。
//
//   app-probe windows <プロセス番号>   画面に出ている、ふつうの大きさの窓の数を出す
//   app-probe quit <プロセス番号>      メニューの「終了」と同じ頼みを送る（強制終了ではない）

import AppKit

// これより小さい窓（知らせやメニュー）は数えない。
let minimumWidth: CGFloat = 600
let minimumHeight: CGFloat = 400

let arguments = CommandLine.arguments
guard arguments.count == 3, let pid = pid_t(arguments[2]) else {
    FileHandle.standardError.write(Data("使い方: app-probe windows|quit <プロセス番号>\n".utf8))
    exit(2)
}

switch arguments[1] {
case "windows":
    let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    let windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
    let shown = windows.filter { window in
        guard window[kCGWindowOwnerPID as String] as? pid_t == pid,
            window[kCGWindowLayer as String] as? Int == 0,
            let bounds = window[kCGWindowBounds as String] as? NSDictionary,
            let frame = CGRect(dictionaryRepresentation: bounds)
        else { return false }
        return frame.width >= minimumWidth && frame.height >= minimumHeight
    }
    print(shown.count)
case "quit":
    guard let app = NSRunningApplication(processIdentifier: pid), app.terminate() else {
        FileHandle.standardError.write(Data("終了を頼めませんでした\n".utf8))
        exit(1)
    }
default:
    exit(2)
}
