"""package-macos.sh --release --build-only の出力（build-output.tar）を、決めた名前の物だけ取り出します。

使い方:
    python3 -I scripts/unpack_build.py <build-output.tar> <新しく作るフォルダ>

配る物の署名は、ビルドのあとで、証明書を置いてからします。ビルドでは依存のコード（build script など）が動くので、渡された tar は
信用できない物として扱い、中身を開く前に全部の項目を見ます。次のどれかがあれば、何も書かずに止まります。

- 下の一覧に無い名前（.git/config のような物も、絶対の場所や .. も、ここで止まる）
- ふつうのファイルでない物（リンク・装置・フォルダなど）
- 同じ名前が 2 つ（大文字と小文字だけの違いも。macOS では同じファイルになる）
- 一覧の物が足りない、大きすぎる

取り出した物は、中身を写すだけで、動かしも読み込みもしません。権限も、ここで決めた物を付けます。
"""

import os
import re
import shutil
import stat
import sys
import tarfile

FRAMEWORK = "cef/Chromium Embedded Framework.framework/"
# 動かせる印を付ける物。
PROGRAMS = {
    "tanacode-ex",
    "tanacode-ex-helper",
    "tanacode-translate",
    FRAMEWORK + "Chromium Embedded Framework",
    FRAMEWORK + "Libraries/libcef_sandbox.dylib",
    FRAMEWORK + "Libraries/libvk_swiftshader.dylib",
    FRAMEWORK + "Libraries/libvulkan.dylib",
}
# 必ずある物。CEF の版を上げて中身が変わったら、読んでから直す。
REQUIRED = PROGRAMS | {
    "built-from",
    "cef/CREDITS.html",
    "cef/archive.json",
    FRAMEWORK + "Libraries/vk_swiftshader_icd.json",
    FRAMEWORK + "Resources/Info.plist",
    FRAMEWORK + "Resources/chrome_100_percent.pak",
    FRAMEWORK + "Resources/chrome_200_percent.pak",
    FRAMEWORK + "Resources/gpu_shader_cache.bin",
    FRAMEWORK + "Resources/icudtl.dat",
    FRAMEWORK + "Resources/resources.pak",
    FRAMEWORK + "Resources/v8_context_snapshot.arm64.bin",
    FRAMEWORK + "Resources/webui_code_cache.arm64.pak",
}
# 言語ごとの文。数は CEF の版で変わる。
LOCALE = re.compile(re.escape(FRAMEWORK) + r"Resources/[A-Za-z]{2,3}(_[A-Za-z0-9]+)*\.lproj/locale\.pak")
MAX_ENTRIES = 1000
MAX_BYTES = 1024 * 1024 * 1024


def stop(message):
    sys.exit("::error::ビルドの出力を受け取りません: " + message)


def check(members):
    seen = set()
    total = 0
    for member in members:
        name = member.name
        if len(seen) >= MAX_ENTRIES:
            stop("項目が多すぎます")
        if name not in REQUIRED and not LOCALE.fullmatch(name):
            stop("知らない名前があります: {!r}".format(name))
        if member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE) or member.linkname or member.issparse():
            stop("ふつうのファイルでない物があります: {!r}".format(name))
        if name.lower() in seen:
            stop("同じ名前が 2 つあります: {!r}".format(name))
        seen.add(name.lower())
        total += member.size
        if member.size < 0 or total > MAX_BYTES:
            stop("大きすぎます")
    missing = sorted(name for name in REQUIRED if name.lower() not in seen)
    if missing:
        stop("足りない物があります: " + "、".join(missing))
    if not any(LOCALE.fullmatch(member.name) for member in members):
        stop("CEF の言語の文がありません")


def main():
    if len(sys.argv) != 3:
        sys.exit("使い方: python3 -I scripts/unpack_build.py <build-output.tar> <新しく作るフォルダ>")
    archive, folder = sys.argv[1:]
    # 前からある物に混ぜない（あれば、ここで失敗する）。
    os.mkdir(folder, 0o755)
    root = os.path.realpath(folder)
    try:
        with tarfile.open(archive, "r:") as tar:
            members = []
            for member in tar:
                members.append(member)
                if len(members) > MAX_ENTRIES:
                    stop("項目が多すぎます")
            check(members)
            for member in members:
                path = os.path.join(root, *member.name.split("/"))
                os.makedirs(os.path.dirname(path), mode=0o755, exist_ok=True)
                # O_EXCL: 前からある物やリンクの先には書かない。
                mode = 0o755 if member.name in PROGRAMS else 0o644
                handle = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
                with os.fdopen(handle, "wb") as out, tar.extractfile(member) as source:
                    shutil.copyfileobj(source, out)
                if not stat.S_ISREG(os.lstat(path).st_mode) or os.path.getsize(path) != member.size:
                    stop("書いた物が違います: {!r}".format(member.name))
    except (tarfile.TarError, EOFError) as error:
        stop("tar として読めません（{}）".format(error))
    print("ビルドの出力を取り出しました（{} 個）".format(len(members)))


if __name__ == "__main__":
    main()
