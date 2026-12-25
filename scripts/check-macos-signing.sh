#!/bin/sh
# できあがった .app の全部の部品の、署名・Hardened Runtime・entitlements・Team ID・macOS の下限と、
# 許可を聞くときの説明文（日本語と英語）、同梱する許諾の文を確かめます（make check-signing）。
# 合わない所を全部出し、1 つでもあれば失敗で終わります。アプリは起動せず、何も書き換えません。
#
#   ./scripts/check-macos-signing.sh [--release] [アプリ]
#
# --release を付けたら（配布する物）、Developer ID の署名とタイムスタンプも求め、ビルドした Mac のフォルダの名前が
# 残っていないことも確かめます。別のユーザーがビルドした物なら、そのホームフォルダを環境変数 BUILD_HOME で渡します。
# 付けなければ、ad-hoc や Apple Development で署名した手元のビルドも、その証明書なりの形かを確かめます。
set -eu

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
RELEASE=0
APP=''
for ARGUMENT in "$@"; do
  case "$ARGUMENT" in
    --release) RELEASE=1 ;;
    -*)
      printf '%s\n' "知らない引数です: $ARGUMENT" >&2
      exit 2
      ;;
    *)
      if [ -n "$APP" ]; then
        printf '%s\n' "アプリは 1 つだけ渡してください: $ARGUMENT" >&2
        exit 2
      fi
      APP="$ARGUMENT"
      ;;
  esac
done
APP="${APP:-$ROOT_DIR/target/release/tanacode-ex.app}"
if [ ! -d "$APP" ]; then
  printf '%s\n' "$APP がありません。先に make app で作ってください。" >&2
  exit 1
fi
APP="$(CDPATH= cd -- "$APP" && pwd -P)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/tanacode-ex-signing.XXXXXX")"
# 最後まで確かめていないのに 0 で終わらない（macOS の sh は、未定義の変数などで止まったとき、trap の中の終わりのコードで
# 終わることがある）。
FINISHED=0
finish() {
  CODE=$?
  rm -rf "$WORK"
  if [ "$FINISHED" = 0 ] && [ "$CODE" = 0 ]; then
    CODE=1
  fi
  exit "$CODE"
}
trap finish EXIT
FAILURES=0
fail() {
  printf '  ✗ %s\n' "$1"
  FAILURES=$((FAILURES + 1))
}

# 署名の様子を読む。$INFO に codesign の出力を置く。
read_signature() {
  INFO="$(codesign --display --verbose=2 "$1" 2>&1)" || INFO=''
}
field() {
  printf '%s\n' "$INFO" | sed -n "s/^$1=//p" | head -n 1
}

read_signature "$APP"
AUTHORITY="$(field Authority)"
TEAM="$(field TeamIdentifier)"
case "$AUTHORITY" in
  'Developer ID Application: '*) KIND=developer-id ;;
  'Apple Development: '*) KIND=development ;;
  *) KIND=other ;;
esac
MIN_MACOS="$(plutil -extract LSMinimumSystemVersion raw -o - "$APP/Contents/Info.plist" 2>/dev/null)" || MIN_MACOS=''
printf 'アプリ: %s\n署名: %s\nTeam ID: %s\nmacOS の下限: %s\n' "$APP" "${AUTHORITY:-ad-hoc}" "${TEAM:-無し}" "${MIN_MACOS:-無し}"

if [ "$RELEASE" = 1 ] && [ "$KIND" != developer-id ]; then
  fail 'Developer ID Application で署名されていません'
fi
if [ -z "$MIN_MACOS" ]; then
  fail 'Info.plist に LSMinimumSystemVersion がありません'
fi
# macOS の確認に出る説明文。無いと、使おうとしたときに確認を出せず、アプリが止められるか断られる。
for KEY in NSCameraUsageDescription NSMicrophoneUsageDescription NSAppleEventsUsageDescription; do
  TEXT="$(plutil -extract "$KEY" raw -o - "$APP/Contents/Info.plist" 2>/dev/null)" || TEXT=''
  [ -n "$TEXT" ] || fail "Info.plist に ${KEY}（説明文）がありません"
  for LANGUAGE in en ja; do
    TEXT="$(plutil -extract "$KEY" raw -o - "$APP/Contents/Resources/$LANGUAGE.lproj/InfoPlist.strings" 2>/dev/null)" || TEXT=''
    [ -n "$TEXT" ] || fail "$LANGUAGE.lproj の InfoPlist.strings に ${KEY}（説明文）がありません"
  done
done
# 許諾の文。あるはずの物と、入口のページ（index.html）のリンクの先が、どれも空でないこと。
LICENSES="$APP/Contents/Resources/licenses"
{
  printf '%s\n' index.html LICENSE.txt rust-crates.txt cef/LICENSE.txt cef/CREDITS.html fonts/JetBrainsMono-OFL.txt \
    fonts/Lato-OFL.txt fonts/NotoSansJP-OFL.txt mermaid/LICENSE mermaid/THIRD_PARTY_NOTICES.txt pdfjs/LICENSE pdfjs/THIRD_PARTY_NOTICES.txt
  grep -o 'href="[^"]*"' "$LICENSES/index.html" 2>/dev/null | sed 's/^href="//; s/"$//' || true
} | sort -u >"$WORK/licenses"
while IFS= read -r FILE; do
  [ -s "$LICENSES/$FILE" ] || fail "許諾の文がありません: $FILE"
done <"$WORK/licenses"
# 逆に、入れたのにページから開けない物が無いこと。
if [ -d "$LICENSES" ]; then
  (cd "$LICENSES" && find . -type f) | sed 's|^\./||' | sort >"$WORK/bundled"
  while IFS= read -r FILE; do
    [ "$FILE" = index.html ] || grep -qF "href=\"$FILE\"" "$LICENSES/index.html" 2>/dev/null \
      || fail "許諾のページ（index.html）にリンクがありません: $FILE"
  done <"$WORK/bundled"
fi
if ! codesign --verify --deep --strict "$APP" 2>"$WORK/verify"; then
  fail "署名が壊れています: $(tr '\n' ' ' <"$WORK/verify")"
fi

# $1（X.Y[.Z]）が $2 以下か。
at_most() {
  [ "$(printf '%s\n%s\n' "$1" "$2" | sort -t . -k 1,1n -k 2,2n -k 3,3n | head -n 1)" = "$1" ]
}

# entitlements が、決めた物とちょうど同じか。$2 は native/macos の中の名前（空なら、何も付いていないこと）。
check_entitlements() {
  codesign --display --entitlements - --xml "$1" >"$WORK/actual" 2>/dev/null || true
  if [ -z "$2" ]; then
    if [ -s "$WORK/actual" ]; then
      fail '付けないはずの entitlements が付いています'
    fi
    return 0
  fi
  if [ ! -s "$WORK/actual" ]; then
    fail "entitlements（$2）が付いていません"
    return 0
  fi
  plutil -convert xml1 -o "$WORK/actual.plist" "$WORK/actual"
  plutil -convert xml1 -o "$WORK/expected.plist" "$ROOT_DIR/native/macos/$2.entitlements"
  if ! cmp -s "$WORK/actual.plist" "$WORK/expected.plist"; then
    fail "entitlements が native/macos/$2.entitlements と違います"
  fi
}

# 1 つの Mach-O を確かめる。
# $1 ファイル、$2 種類（program・library）、$3 entitlements の名前（空なら無し）、$4 macOS の下限（exact・at-most・own）
#   exact: アプリの下限と同じ（自分で作る物） at-most: アプリの下限以下（CEF） own: その部品だけの下限（表示だけ）
check_binary() {
  printf '%s\n' "- ${1#"$APP/Contents/"}"
  read_signature "$1"
  if [ -z "$INFO" ]; then
    fail '署名がありません'
    return 0
  fi
  if [ "$(field TeamIdentifier)" != "$TEAM" ]; then
    fail "Team ID が違います: $(field TeamIdentifier)"
  fi
  if [ "$(field Authority)" != "$AUTHORITY" ]; then
    fail "証明書が違います: $(field Authority)"
  fi
  if [ "$KIND" = developer-id ] && [ -z "$(field Timestamp)" ]; then
    fail 'タイムスタンプがありません'
  fi
  if [ "$2" = program ]; then
    FLAGS="$(printf '%s\n' "$INFO" | sed -n 's/^CodeDirectory .* flags=[^(]*(\([^)]*\)).*$/\1/p' | head -n 1)"
    case ",$FLAGS," in
      *,runtime,*)
        if [ "$KIND" = other ]; then
          fail 'Team ID の無い署名に Hardened Runtime が付いています（CEF を読み込めません）'
        fi
        ;;
      *)
        if [ "$KIND" != other ]; then
          fail 'Hardened Runtime が付いていません'
        fi
        ;;
    esac
  fi
  check_entitlements "$1" "$3"
  # 2 つの CPU を 1 つにまとめた物は、CPU ごとに出る。
  VERSIONS="$(vtool -show-build "$1" | awk '$1 == "minos" { print $2 }' | sort -u)"
  if [ -z "$VERSIONS" ]; then
    fail 'macOS の下限を読めません'
  fi
  for VERSION in $VERSIONS; do
    case "$4" in
      exact) [ "$VERSION" = "$MIN_MACOS" ] || fail "macOS の下限が $VERSION です" ;;
      at-most) at_most "$VERSION" "$MIN_MACOS" || fail "macOS の下限が $VERSION で、アプリより新しいです" ;;
      own) printf '  この部品だけの macOS の下限: %s\n' "$VERSION" ;;
    esac
  done
}

# .app の中の Mach-O を全部さがし、どれも下の表のどれかに当たることを求める（足した部品の署名を忘れないように）。
find "$APP/Contents" -type f -print >"$WORK/files"
: >"$WORK/binaries"
while IFS= read -r FILE; do
  case "$(file -b "$FILE")" in
    Mach-O*) printf '%s\n' "$FILE" >>"$WORK/binaries" ;;
  esac
done <"$WORK/files"

while IFS= read -r FILE; do
  case "${FILE#"$APP/Contents/"}" in
    MacOS/tanacode-ex) check_binary "$FILE" program app exact ;;
    Resources/tanacode-translate) check_binary "$FILE" program '' own ;;
    Frameworks/*.app/Contents/MacOS/*'(GPU)' | Frameworks/*.app/Contents/MacOS/*'(Renderer)')
      check_binary "$FILE" program jit-helper exact
      ;;
    Frameworks/*.app/Contents/MacOS/*) check_binary "$FILE" program '' exact ;;
    'Frameworks/Chromium Embedded Framework.framework/'*) check_binary "$FILE" library '' at-most ;;
    *)
      printf '%s\n' "- ${FILE#"$APP/Contents/"}"
      fail '知らない部品です（署名の決まりを、このスクリプトと scripts/package-macos.sh に足してください）'
      ;;
  esac
done <"$WORK/binaries"

# file が動かないと 1 つも見つからず、上の確かめを全部飛ばしてしまう。
[ -s "$WORK/binaries" ] || fail '.app の中に実行ファイルが 1 つも見つかりません（部品の署名を確かめられていません）'

# あるはずの部品がそろっているか（消えていても、上の表では気づけない）。
for PART in 'MacOS/tanacode-ex' 'Resources/tanacode-translate' \
  'Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework'; do
  [ -f "$APP/Contents/$PART" ] || fail "$PART がありません"
done
for ROLE in '' ' (GPU)' ' (Renderer)' ' (Plugin)' ' (Alerts)'; do
  HELPER="$APP/Contents/Frameworks/tanacode-ex Helper$ROLE.app/Contents"
  if [ ! -f "$HELPER/MacOS/tanacode-ex Helper$ROLE" ]; then
    fail "tanacode-ex Helper$ROLE.app がありません"
    continue
  fi
  HELPER_MIN="$(plutil -extract LSMinimumSystemVersion raw -o - "$HELPER/Info.plist" 2>/dev/null)" || HELPER_MIN=''
  [ "$HELPER_MIN" = "$MIN_MACOS" ] || fail "tanacode-ex Helper$ROLE.app の Info.plist の下限が ${HELPER_MIN:-無し} です"
done

# 配布する物に、ビルドした人のフォルダの名前が残っていないこと（消すのは scripts/package-macos.sh）。.app の中の全部の
# ファイルを見る。探すのはこの Mac のホームと作業フォルダだけなので、CEF などにもとから入っている、ほかのビルド環境の
# パスには当たらない。
if [ "$RELEASE" = 1 ]; then
  {
    printf '%s\n' "$HOME" "$ROOT_DIR" "${CARGO_HOME:-$HOME/.cargo}"
    (CDPATH= cd -- "$HOME" && pwd -P)
    (CDPATH= cd -- "$ROOT_DIR" && pwd -P)
    [ -z "${BUILD_HOME:-}" ] || printf '%s\n' "$BUILD_HOME"
  } | sort -u >"$WORK/folders"
  while IFS= read -r FILE; do
    COUNT="$(LC_ALL=C grep -aoF -f "$WORK/folders" -- "$FILE" | wc -l | tr -d ' ')"
    [ "$COUNT" = 0 ] || fail "ビルドした Mac のフォルダの名前が $COUNT か所に残っています: ${FILE#"$APP/Contents/"}"
  done <"$WORK/files"
fi

if [ "$FAILURES" -gt 0 ]; then
  printf '合わない所が %s 件あります。\n' "$FAILURES"
  exit 1
fi
case "$KIND" in
  developer-id) printf '%s\n' '全部の部品が、公証に出せる形です。' ;;
  *) printf '%s\n' '手元で使う形としては問題ありません（配布には Developer ID の署名が要ります）。' ;;
esac
FINISHED=1
