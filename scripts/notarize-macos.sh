#!/bin/sh
# scripts/package-macos.sh --release で作った tanacode-ex.app を Apple に公証してもらい、配る zip を target/release に作ります。
#
#   ./scripts/notarize-macos.sh [--dry-run]
#
# 公証の認証は、App Store Connect の API キー（チームのキー）です。環境変数で渡します。
#   APPLE_API_KEY     キーのファイル（.p8）の場所
#   APPLE_API_KEY_ID  キー ID
#   APPLE_API_ISSUER  Issuer ID
#
# --dry-run を付けたら、Apple に送る手前までを確かめます。環境変数は無くてもよく、配る zip は作らず、前の物にも触りません。
#
# 途中で失敗したら、配る名前の zip は残しません。くわしい手順は docs/release.md にあります。
set -eu

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$ROOT_DIR"
APP_NAME=tanacode-ex.app
APP="$ROOT_DIR/target/release/$APP_NAME"
# 公証の返事を待つ上限（ふだんは数分）。過ぎても Apple の側では続く。
NOTARY_TIMEOUT=60m
# 公証が通った直後は、票がまだ取れないことがあるので、何度か試す。
STAPLE_ATTEMPTS=5
STAPLE_WAIT_SECONDS=10

DRY_RUN=0
for ARGUMENT in "$@"; do
  case "$ARGUMENT" in
    --dry-run) DRY_RUN=1 ;;
    *)
      printf '%s\n' "知らない引数です: $ARGUMENT" >&2
      exit 2
      ;;
  esac
done

stop() {
  printf '%s\n' "$1" >&2
  exit 1
}

ZIP=''
WORK=''
# 最後まで行ったら 1。行かずに終わったら、配る名前の zip を残さず、0 でも終わらない（macOS の sh は、未定義の変数などで
# 止まったとき、trap の中の終わりのコードで終わることがある）。
FINISHED=0
finish() {
  CODE=$?
  [ -z "$WORK" ] || rm -rf "$WORK"
  if [ "$FINISHED" = 0 ]; then
    if [ "$DRY_RUN" = 0 ]; then
      if [ -n "$ZIP" ]; then
        rm -f "$ZIP"
      else
        # 版を読む前に止まった。どれが今回の版か分からないので、配る名前の物をどれも残さない。
        rm -f "$ROOT_DIR"/target/release/tanacode-ex-*-mac-arm64.zip
      fi
    fi
    [ "$CODE" != 0 ] || CODE=1
  fi
  exit "$CODE"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM
VERSION="$(awk -F '"' '/^version = / { print $2; exit }' Cargo.toml)"
[ -n "$VERSION" ] || stop 'Cargo.toml から版を読めません'
ZIP_NAME="tanacode-ex-$VERSION-mac-arm64.zip"
ZIP="$ROOT_DIR/target/release/$ZIP_NAME"
# 前に作った同じ版の zip を、今回の物と取り違えないように、何かを確かめる前に消す。
[ "$DRY_RUN" = 1 ] || rm -f "$ZIP"

# 認証がそろっているか。足りない物は名前だけを言う（値は、場所やキー ID も含めて、どこにも出さない）。
MISSING=''
for NAME in APPLE_API_KEY APPLE_API_KEY_ID APPLE_API_ISSUER; do
  eval "VALUE=\${$NAME:-}"
  [ -n "$VALUE" ] || MISSING="$MISSING $NAME"
done
VALUE=''
if [ -n "$MISSING" ]; then
  [ "$DRY_RUN" = 1 ] || stop "公証に要る環境変数がありません:$MISSING"
  printf '%s\n' "公証に要る環境変数がありません（--dry-run なので続けます）:$MISSING"
elif [ ! -r "$APPLE_API_KEY" ]; then
  [ "$DRY_RUN" = 1 ] || stop 'APPLE_API_KEY の場所に、読めるファイルがありません'
  printf '%s\n' 'APPLE_API_KEY の場所に、読めるファイルがありません（--dry-run なので続けます）'
fi

[ -d "$APP" ] || stop "target/release/$APP_NAME がありません。先に ./scripts/package-macos.sh --release で作ってください"
# 今のコミットから --release で作り終えた物か（控えは package-macos.sh が書く）。
BUILT_FROM="$(cat "$ROOT_DIR/target/release/release-commit" 2>/dev/null)" || BUILT_FROM=''
[ -n "$BUILT_FROM" ] || stop 'アプリが package-macos.sh --release で作り終えた物ではありません。作り直してください'
[ "$BUILT_FROM" = "$(git rev-parse --verify HEAD)" ] || stop 'アプリが今のコミットから作った物ではありません。作り直してください'
BUILT_VERSION="$(plutil -extract CFBundleShortVersionString raw -o - "$APP/Contents/Info.plist")"
[ "$BUILT_VERSION" = "$VERSION" ] \
  || stop "アプリの版（${BUILT_VERSION}）が Cargo.toml（${VERSION}）と違います。作り直してください"
ARCHS="$(lipo -archs "$APP/Contents/MacOS/tanacode-ex")"
[ "$ARCHS" = arm64 ] || stop "配るのは arm64 だけの物ですが、このアプリは $ARCHS です"

# 送る前に、全部の部品が公証に出せる形かを確かめる。
if ! CHECKED="$(./scripts/check-macos-signing.sh --release "$APP")"; then
  printf '%s\n' "$CHECKED"
  stop '公証に出せる形ではないので、送りません'
fi
printf '%s\n' "$CHECKED" | tail -n 1

WORK="$(mktemp -d "$ROOT_DIR/target/release/notarize.XXXXXX")"

# $1 の zip を作る。拡張属性は、別のファイル（._ で始まる物）になって署名を崩すことがあるので入れない。
make_zip() {
  ditto -c -k --norsrc --noextattr --noacl --keepParent "$APP" "$1"
}
# $1 の zip から出したアプリを $WORK/unzipped に置く。
unzip_app() {
  rm -rf "$WORK/unzipped"
  mkdir "$WORK/unzipped"
  ditto -x -k "$1" "$WORK/unzipped"
}
# 公証の済んだアプリとして通るか。$1 アプリ、$2 呼び名。
check_notarized() {
  codesign --verify --deep --strict "$1" || stop "$2 の署名が壊れています"
  xcrun stapler validate "$1" || stop "$2 に公証の票が付いていません"
  GATEKEEPER="$(spctl -a -vv "$1" 2>&1)" || stop "$2 を Gatekeeper が通しません: $GATEKEEPER"
  case "$GATEKEEPER" in
    *'source=Notarized Developer ID'*) printf '%s\n' "$2: 公証済みとして通りました" ;;
    *) stop "$2 が公証済みと見なされません: $GATEKEEPER" ;;
  esac
}

SUBMISSION="$WORK/submission.zip"
make_zip "$SUBMISSION"
unzip_app "$SUBMISSION"
codesign --verify --deep --strict "$WORK/unzipped/$APP_NAME" || stop 'zip から出したアプリの署名が壊れています'
printf '送る zip: %s MB（アプリ %s MB）\n' "$(($(stat -f %z "$SUBMISSION") / 1000000))" "$(($(du -sk "$APP" | cut -f 1) / 1000))"

if [ "$DRY_RUN" = 1 ]; then
  printf '%s\n' "ここまで問題ありません。--dry-run なので、Apple には送りません（送って通れば target/release/$ZIP_NAME ができます）"
  FINISHED=1
  exit 0
fi

# notarytool の出力から、認証の値を伏せる。値は環境変数で渡し、awk の引数にも出さない。
hide_credentials() {
  awk '
    function hide(line, value,   at, out) {
      if (value == "") return line
      while ((at = index(line, value)) > 0) {
        out = out substr(line, 1, at - 1) "***"
        line = substr(line, at + length(value))
      }
      return out line
    }
    {
      line = hide($0, ENVIRON["APPLE_API_KEY"])
      line = hide(line, ENVIRON["APPLE_API_KEY_ID"])
      print hide(line, ENVIRON["APPLE_API_ISSUER"])
    }'
}
notary() {
  COMMAND="$1"
  shift
  xcrun notarytool "$COMMAND" "$@" --key "$APPLE_API_KEY" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER"
}

export APPLE_API_KEY APPLE_API_KEY_ID APPLE_API_ISSUER
printf '%s\n' "Apple に送り、返事を待ちます（上限 ${NOTARY_TIMEOUT}）"
SUBMITTED=0
notary submit "$SUBMISSION" --wait --timeout "$NOTARY_TIMEOUT" --output-format json \
  >"$WORK/submit.json" 2>"$WORK/submit.err" || SUBMITTED=$?
ID="$(plutil -extract id raw -o - "$WORK/submit.json" 2>/dev/null)" || ID=''
STATUS="$(plutil -extract status raw -o - "$WORK/submit.json" 2>/dev/null)" || STATUS=''
if [ "$SUBMITTED" != 0 ] || [ "$STATUS" != Accepted ]; then
  printf '%s\n' "公証が通りませんでした（状態: ${STATUS:-不明}・受付の番号: ${ID:-無し}）" >&2
  hide_credentials <"$WORK/submit.err" >&2
  if [ -n "$ID" ]; then
    printf '%s\n' 'Apple の記録:' >&2
    if notary log "$ID" >"$WORK/log" 2>&1; then
      hide_credentials <"$WORK/log" >&2
    else
      hide_credentials <"$WORK/log" >&2
      printf '%s\n' '記録を取れませんでした（まだ調べている途中のことがあります）' >&2
    fi
  else
    hide_credentials <"$WORK/submit.json" >&2
  fi
  exit 1
fi
printf '%s\n' "公証が通りました（受付の番号: ${ID}）"

ATTEMPT=1
until xcrun stapler staple "$APP"; do
  [ "$ATTEMPT" -lt "$STAPLE_ATTEMPTS" ] || stop 'アプリに公証の票を付けられませんでした'
  ATTEMPT=$((ATTEMPT + 1))
  sleep "$STAPLE_WAIT_SECONDS"
done
check_notarized "$APP" 'アプリ'

# 票は zip には付けられないので、票の付いたアプリから作り直す。確かめ終えてから、配る名前にする。
make_zip "$WORK/$ZIP_NAME"
unzip_app "$WORK/$ZIP_NAME"
check_notarized "$WORK/unzipped/$APP_NAME" 'zip から出したアプリ'
SHA256="$(shasum -a 256 "$WORK/$ZIP_NAME" | cut -d ' ' -f 1)"
case "$SHA256" in
  '' | *[!0-9a-f]*) stop 'zip の SHA-256 を計算できませんでした' ;;
esac
[ "${#SHA256}" = 64 ] || stop 'zip の SHA-256 を計算できませんでした'
mv "$WORK/$ZIP_NAME" "$ZIP"
printf '%s\n' "できました: target/release/${ZIP_NAME}（$(($(stat -f %z "$ZIP") / 1000000)) MB）" "SHA-256: $SHA256"
FINISHED=1
