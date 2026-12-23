#!/bin/sh
# 翻訳の補助プログラム（native/translate/main.swift）を作り、target/native/tanacode-translate に置きます。
# Apple Silicon と Intel の両方で動くよう、2 つ作って lipo で 1 つにまとめ、ad-hoc で署名し直します
# （lipo のあとの署名が無いと、起動を止められることがある）。元のファイルより新しいものがあれば作り直しません。
# macOS でない・swiftc が無い・作れないときは、警告だけ出して進めます（翻訳のボタンが出ないだけ）。
# --require を付けたら（配布用のビルド）、失敗にします。
set -eu

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
SOURCE="$ROOT_DIR/native/translate/main.swift"
OUT_DIR="$ROOT_DIR/target/native"
OUTPUT="$OUT_DIR/tanacode-translate"
# Translation フレームワークが使えるのは macOS 15 以降。
MIN_MACOS=15.0
REQUIRED=0
[ "${1:-}" = "--require" ] && REQUIRED=1

skip() {
  if [ "$REQUIRED" = 1 ]; then
    printf '翻訳の補助プログラムを作れませんでした: %s\n' "$1" >&2
    exit 1
  fi
  printf '翻訳の補助プログラムを作らずに進めます（翻訳のボタンは出ません）: %s\n' "$1" >&2
  exit 0
}

[ "$(uname -s)" = Darwin ] || skip 'macOS ではありません'
if [ -f "$OUTPUT" ] && [ "$OUTPUT" -nt "$SOURCE" ] && [ "$OUTPUT" -nt "$0" ]; then
  exit 0
fi
# Command Line Tools が無い Mac では、xcrun がインストールのダイアログを出すので、先に xcode-select で確かめる。
if ! xcode-select -p >/dev/null 2>&1 || ! xcrun --sdk macosx --find swiftc >/dev/null 2>&1; then
  skip 'swiftc がありません（Xcode Command Line Tools を入れてください: xcode-select --install）'
fi

mkdir -p "$OUT_DIR"
cleanup() { rm -f "$OUT_DIR/tanacode-translate-arm64" "$OUT_DIR/tanacode-translate-x86_64"; }
if xcrun --sdk macosx swiftc -O -target "arm64-apple-macos$MIN_MACOS" -o "$OUT_DIR/tanacode-translate-arm64" "$SOURCE" \
  && xcrun --sdk macosx swiftc -O -target "x86_64-apple-macos$MIN_MACOS" -o "$OUT_DIR/tanacode-translate-x86_64" "$SOURCE" \
  && lipo -create -output "$OUTPUT" "$OUT_DIR/tanacode-translate-arm64" "$OUT_DIR/tanacode-translate-x86_64" \
  && codesign --force --sign - "$OUTPUT" \
  && codesign --verify "$OUTPUT"; then
  cleanup
  printf '翻訳の補助プログラムを作りました（%s）\n' "$(lipo -archs "$OUTPUT")"
else
  # 古いものが残っていると、直したつもりのものが使われるので消す。
  cleanup
  rm -f "$OUTPUT"
  skip 'swiftc でのビルドに失敗しました'
fi
