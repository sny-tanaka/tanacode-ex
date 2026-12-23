"""同梱する pdf.js（pdfjs-dist）を assets/vendor/pdfjs/ に入れます。

PDF のページを画像にするページ（src/pdf_pages.rs）が使います。入れる物:

- pdf.min.mjs と pdf.worker.min.mjs（本体と、裏で PDF を読む部分）
- LICENSE（pdf.js の Apache-2.0）
- cmaps.pack（日本語などの PDF を描くのに要る CMap。cmaps/*.bcmap を 1 つにまとめた物。形は下の pack を見る）
- wasm.pack（wasm/ の中身を全部。JPEG 2000（openjpeg）・JBIG2・色の変換（qcms）などの画像を解く部品と、
  WebAssembly を使えないときの代わりの JS（*_nowasm_fallback.js）。アプリの中だけのページの CSP は WebAssembly を
  許していないので、pdf.js は代わりの JS で解く）
- standard_fonts.pack（標準の 14 の文字の形のうち、Foxit の物（PDFium の BSD）だけ。Liberation の物は GPL なので
  入れない。無いときは、pdf.js は macOS の文字の形で描く）
- THIRD_PARTY_NOTICES.txt（pdf.js・CMap・wasm の部品・Foxit の文字の形の許諾の文。.app の
  Resources/licenses/pdfjs/ にも入れる）

使い方（pdfjs-dist の tgz を展開したフォルダの package/ を渡す）:

    python3 -I scripts/pdfjs_vendor.py <pdfjs-dist の package のフォルダ> assets/vendor/pdfjs
"""

import json
import pathlib
import shutil
import struct
import sys

# 標準の文字の形のうち、入れる物（Foxit。許諾は LICENSE_FOXIT の BSD）。Liberation（LICENSE_LIBERATION の GPL）は入れない。
FONT_PREFIX = "Foxit"
FONT_LICENSE = "LICENSE_FOXIT"


def pack(files):
    """(名前, 中身) の並びを 1 つにまとめる。名前の長さ（4 バイト LE）・名前（UTF-8）・中身の長さ（4 バイト LE）・中身の順。"""
    out = bytearray()
    for name, data in files:
        encoded = name.encode("utf-8")
        out += struct.pack("<I", len(encoded)) + encoded
        out += struct.pack("<I", len(data)) + data
    return bytes(out)


def section(title, text):
    return ["", "=" * 72, title, "=" * 72, "", text]


def main():
    source = pathlib.Path(sys.argv[1])
    target = pathlib.Path(sys.argv[2])
    target.mkdir(parents=True, exist_ok=True)
    version = json.loads((source / "package.json").read_text())["version"]
    for name in ["pdf.min.mjs", "pdf.worker.min.mjs"]:
        shutil.copyfile(source / "build" / name, target / name)
    shutil.copyfile(source / "LICENSE", target / "LICENSE")
    cmaps = sorted((source / "cmaps").glob("*.bcmap"))
    (target / "cmaps.pack").write_bytes(
        pack([(path.name, path.read_bytes()) for path in cmaps])
    )
    wasm_files = sorted(
        path
        for path in (source / "wasm").iterdir()
        if path.is_file() and not path.name.startswith("LICENSE")
    )
    (target / "wasm.pack").write_bytes(
        pack([(path.name, path.read_bytes()) for path in wasm_files])
    )
    wasm_licenses = sorted((source / "wasm").glob("LICENSE*"))
    fonts = sorted((source / "standard_fonts").glob(FONT_PREFIX + "*"))
    (target / "standard_fonts.pack").write_bytes(
        pack([(path.name, path.read_bytes()) for path in fonts])
    )
    notices = [
        f"tanacode-ex に同梱している pdf.js（pdfjs-dist {version}）と、その CMap・画像を解く部品（wasm/）・"
        "標準の文字の形（Foxit）の許諾の文です。",
        "標準の文字の形のうち Liberation の物は GPL のため同梱していません。",
    ]
    notices += section(
        f"pdf.js {version} (https://github.com/mozilla/pdf.js)\n"
        "Copyright Mozilla Foundation and contributors\n"
        "Licensed under the Apache License, Version 2.0",
        (source / "LICENSE").read_text(),
    )
    notices += section(
        "Adobe CMap resources (pdfjs-dist cmaps/*.bcmap)",
        (source / "cmaps" / "LICENSE").read_text(),
    )
    for license_file in wasm_licenses:
        notices += section(
            f"pdfjs-dist wasm/{license_file.name}", license_file.read_text()
        )
    notices += section(
        "Foxit standard fonts (pdfjs-dist standard_fonts/Foxit*.pfb, from PDFium)",
        (source / "standard_fonts" / FONT_LICENSE).read_text(),
    )
    (target / "THIRD_PARTY_NOTICES.txt").write_text("\n".join(notices))
    print(
        f"pdf.js {version}: {len(cmaps)} cmaps, {len(wasm_files)} wasm files, {len(fonts)} fonts"
    )


if __name__ == "__main__":
    main()
