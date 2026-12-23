#!/bin/sh
# tanacode-ex.app を target/release に作ります（make app）。
#
#   ./scripts/package-macos.sh [--release [--build-only | --assemble-only]]
#
# --release を付けたら（配布する物）、Developer ID の証明書が無ければ、作らずに失敗します。
# 付けなければ、この Mac にある証明書で署名し、無ければ名前の無い署名（ad-hoc）にします。
#
# GitHub Actions では、依存のコード（build script など）を動かすビルドと、証明書のある所での署名を、別の Mac に分けます。
# --build-only: ビルドだけをして、組み立てに要る物を target/release/build-output.tar にまとめます。証明書は要りません。
# --assemble-only: scripts/unpack_build.py で build-output.tar から取り出した物を組み立てて署名します。ビルドはしません。
#   今のコミットから作った物だけを受けます。
set -eu

RELEASE=0
STEP=all
for ARGUMENT in "$@"; do
  case "$ARGUMENT" in
    --release) RELEASE=1 ;;
    --build-only | --assemble-only)
      if [ "$STEP" != all ]; then
        printf '%s\n' '--build-only と --assemble-only は、どちらか 1 つだけ付けてください。' >&2
        exit 2
      fi
      STEP="${ARGUMENT#--}"
      ;;
    *)
      printf '%s\n' "知らない引数です: $ARGUMENT" >&2
      exit 2
      ;;
  esac
done
if [ "$STEP" != all ] && [ "$RELEASE" = 0 ]; then
  printf '%s\n' '--build-only と --assemble-only は、--release と一緒に使ってください。' >&2
  exit 2
fi

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$ROOT_DIR"
APP_BUNDLE="$ROOT_DIR/target/release/tanacode-ex.app"
# 組み立ては .app で終わらない別の名前の場所で行い、できあがってから .app の名前に移す。
# 途中（Info.plist やアイコンがまだ無い間）の .app を Finder や Launch Services が見ると、
# 汎用のアイコンで覚えてしまい、できあがった後もアイコンが出なくなる（CEF を写す間が長いので起きやすい）。
STAGE="$ROOT_DIR/target/release/tanacode-ex.app-building"
CONTENTS="$STAGE/Contents"
ICONSET="$ROOT_DIR/target/release/AppIcon.iconset"
VERSION="$(awk -F '"' '/^version = / { print $2; exit }' Cargo.toml)"

# 配布する物を、どのコミットから作ったかの控え（scripts/notarize-macos.sh が、今のコミットと照らす）。ふだんのビルドや、
# 途中で失敗したビルドの .app を公証に出さないよう、先に消し、作り終えたときだけ書く。
BUILD_COMMIT="$ROOT_DIR/target/release/release-commit"
rm -f "$BUILD_COMMIT"
source_commit() {
  if ! COMMIT="$(git rev-parse --verify HEAD 2>/dev/null)" || ! CHANGES="$(git status --porcelain 2>/dev/null)"; then
    printf '%s\n' '配布する物（--release）は、git のリポジトリから作ってください。' >&2
    exit 1
  fi
  if [ -n "$CHANGES" ]; then
    printf '%s\n' 'コミットしていない変更があります。配布する物（--release）は、コミットした物だけから作ってください:' "$CHANGES" >&2
    exit 1
  fi
}
if [ "$RELEASE" = 1 ]; then
  # 前の回の物も消す。途中で失敗したときに、古い物を新しい物と取り違えないように。
  rm -rf "$APP_BUNDLE"
  rm -f "$ROOT_DIR/target/release/tanacode-ex-$VERSION-mac-arm64.zip"
  source_commit
  STARTED_FROM="$COMMIT"
fi

# 動く macOS の下限。同梱する CEF が 13.0 以上なので、それにそろえる。Info.plist にも同じ値を書く。
# （翻訳の補助プログラムだけは macOS 15 以上。古い macOS では、アプリが翻訳を出さない）
MIN_MACOS=13.0
export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"

# 実行ファイルを作り、target/release と target/native に置く。内蔵ブラウザの CEF（アプリに組み込む Chromium）を、
# 初めては取ってくる（約 200MB）。CEF_PATH を決めれば、そこにあるものを使う。
build_programs() {
  # 配布する物では、ビルドした Mac のフォルダの名前（人の名前が入る）が、エラーの場所などとして実行ファイルに残らないよう、
  # 別の名前に替える。後ろの組ほど優先される。残っていないかは、scripts/check-macos-signing.sh --release が確かめる。
  # 環境変数で渡すので、この下のビルドにだけ効き、利用者の rustflags（環境変数と cargo の設定ファイル）は使われなくなる。
  # 配布する物は、作る人の設定で変わらない方がよい。ふだんの make app では何も渡さず、利用者の設定が効く。
  if [ "$RELEASE" = 1 ]; then
    RUST_FLAGS=''
    C_FLAGS=''
    for PAIR in "$HOME=/home" "${CARGO_HOME:-$HOME/.cargo}=/cargo" "$ROOT_DIR=/tanacode-ex"; do
      RUST_FLAGS="$RUST_FLAGS${RUST_FLAGS:+$(printf '\037')}--remap-path-prefix=$PAIR"
      # C と C++（SQLite・QuickJS・CEF のラッパーなど）の __FILE__。空白で区切って渡すので、空白のあるフォルダの名前は渡せない。
      case "$PAIR" in
        *' '*) ;;
        *) C_FLAGS="$C_FLAGS -ffile-prefix-map=$PAIR" ;;
      esac
    done
    export CARGO_ENCODED_RUSTFLAGS="$RUST_FLAGS" CFLAGS="$C_FLAGS" CXXFLAGS="$C_FLAGS"
  fi
  # 出力先は、利用者の設定（CARGO_TARGET_DIR や cargo の設定ファイルの target-dir・build-dir）によらず、いつも target にする。
  # この下で target/release から詰めるので、別の所に作られると、前に作った古い物を詰めてしまう。
  # 実行ファイルは先に消す。ほかの設定（build.target など）で別の所に作られたら、詰める所で「無い」と止まる
  # （消しても、変わっていなければ cargo は作り直さずに置き直すだけ）。
  export CARGO_TARGET_DIR="$ROOT_DIR/target" CARGO_BUILD_BUILD_DIR="$ROOT_DIR/target"
  rm -f target/release/tanacode-ex target/release/tanacode-ex-helper
  if [ "$RELEASE" = 1 ]; then
    rm -f target/native/tanacode-translate
  fi
  cargo build --release --bin tanacode-ex --bin tanacode-ex-helper
  for BUILT in target/release/tanacode-ex target/release/tanacode-ex-helper; do
    if [ ! -f "$BUILT" ]; then
      printf '%s\n' "cargo build は終わりましたが、$BUILT がありません。cargo の設定（build.target など）で、別の所に作られていないかを見てください。" >&2
      exit 1
    fi
  done
  # 翻訳の補助プログラム（配布用なので、作れなければ止める）。
  sh scripts/build-translate-helper.sh --require
}

# 取ってきた CEF の .framework を探し、FRAMEWORK に入れる。
FRAMEWORK_NAME='Chromium Embedded Framework.framework'
FRAMEWORK=''
find_cef() {
  # 今の依存が使う CEF の版（crate の版の + の後ろ）。前の版の CEF もビルドの出力に残るので、並んで入っている
  # archive.json（取ってきた物の名前）で、版の合う物だけを選ぶ。
  CEF_VERSION="$(awk -F '"' '/^name = "cef-dll-sys"$/ { getline; sub(/^.*\+/, "", $2); print $2; exit }' Cargo.lock)"
  if [ -n "${CEF_PATH:-}" ] && [ -d "$CEF_PATH/$FRAMEWORK_NAME" ]; then
    printf '%s\n' "$CEF_PATH/$FRAMEWORK_NAME"
  else
    # cargo の版で置き場所の形が違う（build/cef-dll-sys-<ハッシュ>/out と build/cef-dll-sys/<ハッシュ>/out）ので両方に当てる。
    find target/release/build -type d -name "$FRAMEWORK_NAME" -path '*/cef-dll-sys[-/]*' -prune 2>/dev/null || true
  fi >"$ROOT_DIR/target/release/cef-frameworks"
  while IFS= read -r FOUND_FRAMEWORK; do
    if grep -qF "cef_binary_$CEF_VERSION+" "$(dirname -- "$FOUND_FRAMEWORK")/archive.json" 2>/dev/null; then
      FRAMEWORK="$FOUND_FRAMEWORK"
      break
    fi
  done <"$ROOT_DIR/target/release/cef-frameworks"
  rm -f "$ROOT_DIR/target/release/cef-frameworks"
  if [ -z "$CEF_VERSION" ] || [ -z "$FRAMEWORK" ]; then
    printf '%s\n' "CEF ${CEF_VERSION} の $FRAMEWORK_NAME が見つかりません（cargo build が取ってくるはずです）。" >&2
    exit 1
  fi
  if [ "$RELEASE" = 1 ]; then
    check_framework_plist
  fi
}
# codesign は、署名する .framework の Info.plist を読んで動きを変える。CFBundleExecutable が外の場所を指すと、外の実行ファイルを
# 署名で書き換え、MainHTML は署名する物を、CSFlags は署名の印を、CFBundleResourceSpecification は封じる範囲を変える。
# キーの後ろに -macos を付けて、元のキーを差し替える書き方もある。危ないキーを並べて断るのでは漏れるので、CEF の plist に
# あるキーだけを受け、実行ファイルの名前と種類は決めた値だけを受ける。CEF の版を上げてキーが増えたら、読んでから足す。
check_framework_plist() {
  FOUND_PLISTS="$(find "$FRAMEWORK" -iname '*info*.plist')"
  if [ "$FOUND_PLISTS" != "$FRAMEWORK/Resources/Info.plist" ]; then
    printf '%s\n' 'CEF の Info.plist が、決めた 1 つではありません:' "$FOUND_PLISTS" >&2
    exit 1
  fi
  # plutil でそろえた形にしてから、行で見る（いちばん外のキーは、タブ 1 つで始まる。値の中の < は &lt; になる）。
  if ! plutil -convert xml1 -o - "$FOUND_PLISTS" | EXECUTABLE="${FRAMEWORK_NAME%.framework}" awk '
    BEGIN {
      count = split("CFBundleDevelopmentRegion CFBundleExecutable CFBundleIdentifier CFBundleInfoDictionaryVersion" \
        " CFBundlePackageType CFBundleShortVersionString CFBundleSignature CFBundleVersion" \
        " DTCompiler DTSDKBuild DTSDKName DTXcode DTXcodeBuild SCMRevision", names, " ")
      for (i = 1; i <= count; i++) known["\t<key>" names[i] "</key>"] = 1
      fixed["\t<key>CFBundleExecutable</key>"] = "\t<string>" ENVIRON["EXECUTABLE"] "</string>"
      fixed["\t<key>CFBundlePackageType</key>"] = "\t<string>FMWK</string>"
    }
    want != "" {
      if ($0 == want) matched++
      else print "決めた値ではありません: " $0
      want = ""
    }
    /^\t<key>/ {
      if (!($0 in known)) print "知らないキーです: " $0
      if ($0 in fixed) want = fixed[$0]
    }
    END { if (matched != 2) print "CFBundleExecutable と CFBundlePackageType が、決めた値でそろっていません" }
  ' >"$ROOT_DIR/target/release/cef-plist-problems" || [ -s "$ROOT_DIR/target/release/cef-plist-problems" ]; then
    printf '%s\n' 'CEF の Info.plist を受け取りません。署名はしていません:' >&2
    cat "$ROOT_DIR/target/release/cef-plist-problems" >&2
    rm -f "$ROOT_DIR/target/release/cef-plist-problems"
    exit 1
  fi
  rm -f "$ROOT_DIR/target/release/cef-plist-problems"
}

# 詰める実行ファイルのあるフォルダ。
PROGRAMS=target/release
TRANSLATE=target/native/tanacode-translate

# ビルドと組み立てを分けるときに渡す物。中の名前は scripts/unpack_build.py の一覧と同じにする。
BUILD_OUTPUT="$ROOT_DIR/target/release/build-output.tar"
# 取り出した物（unpack_build.py が作る）。依存のコードが触れた物なので、信用しない: ここにある物は、写す・署名する・
# 決めた字を探す・比べる だけにし、動かしたり、設定や台本として読み込んだりしない。codesign が読む CEF の Info.plist は、
# 署名の前に check_framework_plist で確かめる。
UNPACKED=target/release/build-output
use_unpacked() {
  if [ ! -d "$UNPACKED" ]; then
    printf '%s\n' "$UNPACKED がありません。先に python3 -I scripts/unpack_build.py で build-output.tar を開いてください。" >&2
    exit 1
  fi
  if [ "$(head -c 100 "$UNPACKED/built-from")" != "$STARTED_FROM" ]; then
    printf '%s\n' 'ビルドの出力が、今のコミットから作った物ではありません。' >&2
    exit 1
  fi
  PROGRAMS="$UNPACKED"
  TRANSLATE="$UNPACKED/tanacode-translate"
  # CEF も、受け取った物だけを使う。
  CEF_PATH="$ROOT_DIR/$UNPACKED/cef"
}
if [ "$STEP" = build-only ]; then
  rm -f "$BUILD_OUTPUT"
  build_programs
  find_cef
  source_commit
  if [ "$COMMIT" != "$STARTED_FROM" ]; then
    printf '%s\n' '作っている間にコミットが変わりました。もう一度作ってください。' >&2
    exit 1
  fi
  PACK="$ROOT_DIR/target/release/build-output-pack"
  rm -rf "$PACK"
  mkdir -p "$PACK/cef"
  printf '%s\n' "$STARTED_FROM" >"$PACK/built-from"
  cp target/release/tanacode-ex target/release/tanacode-ex-helper "$TRANSLATE" "$PACK/"
  CEF_FOLDER="$(dirname -- "$FRAMEWORK")"
  ditto --norsrc --noextattr --noacl "$FRAMEWORK" "$PACK/cef/$FRAMEWORK_NAME"
  cp "$CEF_FOLDER/CREDITS.html" "$CEF_FOLDER/archive.json" "$PACK/cef/"
  # ふつうのファイルだけを、名前を並べて入れる（フォルダの項目や、拡張属性の ._ の物を入れない）。
  (cd "$PACK" && find . -type f | sed 's|^\./||' | sort >"$ROOT_DIR/target/release/build-output-files")
  COPYFILE_DISABLE=1 tar -cf "$BUILD_OUTPUT" --format ustar -C "$PACK" -T "$ROOT_DIR/target/release/build-output-files"
  rm -rf "$PACK" "$ROOT_DIR/target/release/build-output-files"
  printf '%s\n' 'ビルドしました: target/release/build-output.tar'
  exit 0
fi

# 署名に使う証明書。SIGN_IDENTITY（SHA-1 か名前。ad-hoc は -）で決められる。決めなければ、この Mac のキーチェーンから
# 次の順に選ぶ。
# 1. Developer ID Application: 配布に使う物。署名の要件が Team ID で決まるので、配った物と手元で作った物が同じアプリと
#    見なされ、キーチェーンや通知の許可がそのまま使える。
# 2. Apple Development
# 3. 無ければ、名前の無い署名（ad-hoc）。ビルドのたびに別のアプリと見なされ、内蔵ブラウザ（CEF）が使う
#    キーチェーンの「tanacode-ex Browser Safe Storage」を、開くたびに確認されてしまう。
# --release（配布する物）のときは、2 と 3 に落とさず、Developer ID が無ければ止める。
IDENTITIES="$(security find-identity -v -p codesigning 2>/dev/null || true)"
# $1 に当たる証明書を「SHA-1 名前」の行で全部出す。SHA-1 は大文字と小文字を区別せずに全体で、名前は一部で当てる
# （codesign と同じ）。同じ証明書が 2 つのキーチェーンにあっても 1 行にする。
find_identities() {
  printf '%s\n' "$IDENTITIES" | WANT="$1" awk '
    BEGIN {
      want = ENVIRON["WANT"]
      by_hash = length(want) == 40 && want !~ /[^0-9A-Fa-f]/
    }
    /^ *[0-9]+\) [0-9A-F]+ "/ {
      hash = $2
      name = $0
      sub(/^[^"]*"/, "", name)
      sub(/"[^"]*$/, "", name)
      if ((by_hash ? hash == toupper(want) : index(name, want)) && !seen[hash]++) print hash, name
    }'
}
if [ -z "${SIGN_IDENTITY:-}" ]; then
  FOUND="$(find_identities 'Developer ID Application: ' | head -n 1)"
  if [ -z "$FOUND" ] && [ "$RELEASE" = 0 ]; then
    FOUND="$(find_identities 'Apple Development: ' | head -n 1)"
  fi
elif [ "$SIGN_IDENTITY" = - ]; then
  FOUND=''
else
  # 指定に当たる証明書が無いまま進むと、Hardened Runtime もタイムスタンプも付かない物が、できたように見えてしまう。
  FOUND="$(find_identities "$SIGN_IDENTITY")"
  if [ -z "$FOUND" ]; then
    printf '%s\n' "SIGN_IDENTITY に当たる、使える証明書がキーチェーンにありません: $SIGN_IDENTITY" >&2
    exit 1
  fi
  if [ "$(printf '%s\n' "$FOUND" | wc -l)" -gt 1 ]; then
    printf '%s\n' "SIGN_IDENTITY に当たる証明書が 2 つ以上あります。SHA-1 で決めてください: $SIGN_IDENTITY" "$FOUND" >&2
    exit 1
  fi
fi
SIGN_IDENTITY="${FOUND%% *}"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
IDENTITY_NAME="${FOUND#* }"
if [ "$RELEASE" = 1 ]; then
  case "$IDENTITY_NAME" in
    'Developer ID Application: '*) ;;
    *)
      printf '%s\n' '配布する物（--release）には、証明書「Developer ID Application」が要ります。' >&2
      exit 1
      ;;
  esac
fi
# 証明書の種類で、付ける物を変える。
# - Hardened Runtime（公証に要る）は、Apple の証明書のときだけ。ad-hoc や自己署名には Team ID が無く、
#   付けると同梱の CEF を「別の人のライブラリ」と見なして読み込めなくなる。
# - タイムスタンプ（公証に要る。Apple のサーバーに聞く）は、Developer ID のときだけ。
RUNTIME=0
TIMESTAMP=--timestamp=none
if [ "$SIGN_IDENTITY" = - ]; then
  printf '%s\n' '署名: ad-hoc（開くたびにキーチェーンの確認が出ることがあります。SIGN_IDENTITY で証明書を決められます）'
else
  case "$IDENTITY_NAME" in
    'Developer ID Application: '*)
      RUNTIME=1
      TIMESTAMP=--timestamp
      ;;
    'Apple Development: '*) RUNTIME=1 ;;
  esac
  printf '署名: %s\n' "$IDENTITY_NAME"
fi

# ライブラリの署名。entitlements も Hardened Runtime も、読み込む側の実行ファイルで決まるので付けない。
# 1 つ目が対象で、残りは codesign に足す引数。
sign_library() {
  TARGET="$1"
  shift
  codesign --force --sign "$SIGN_IDENTITY" "$TIMESTAMP" "$@" "$TARGET"
}
# 実行ファイルと .app の署名。1 つ目が対象で、残りは codesign に足す引数。
sign_program() {
  TARGET="$1"
  shift
  if [ "$RUNTIME" = 1 ]; then
    set -- --options runtime "$@"
  fi
  codesign --force --sign "$SIGN_IDENTITY" "$TIMESTAMP" "$@" "$TARGET"
}

# アプリのアイコン。ロゴの assets/icon.png を板に載せた絵で、作り方は scripts/app-icon.swift。
if [ ! -f assets/app-icon.png ]; then
  printf '%s\n' 'assets/app-icon.png が見つかりません。'
  exit 1
fi

if [ "$STEP" = assemble-only ]; then
  use_unpacked
else
  build_programs
fi
# 内蔵ブラウザの CEF。何かを署名する前に、中の Info.plist まで見ておく。
find_cef
rm -rf "$STAGE" "$ICONSET"
mkdir -p "$CONTENTS/MacOS" "$CONTENTS/Resources" "$ICONSET"
# entitlements は、注を落としてから codesign に渡す（Apple は注の無い XML を求めている）。
ENTITLEMENTS="$ROOT_DIR/target/release/entitlements"
mkdir -p "$ENTITLEMENTS"
for NAME in app jit-helper; do
  plutil -convert xml1 -o "$ENTITLEMENTS/$NAME.entitlements" "native/macos/$NAME.entitlements"
done
cp "$PROGRAMS/tanacode-ex" "$CONTENTS/MacOS/tanacode-ex"
chmod 755 "$CONTENTS/MacOS/tanacode-ex"
cp "$TRANSLATE" "$CONTENTS/Resources/tanacode-translate"
chmod 755 "$CONTENTS/Resources/tanacode-translate"
# 作ったときの署名は ad-hoc なので、アプリと同じ証明書で署名し直す。
sign_program "$CONTENTS/Resources/tanacode-translate" --identifier com.sny-tanaka.tanacode-ex.translate
# 許諾の文。設定の「このアプリについて」から index.html を開く（下の CEF の分も、ここから開ける）。足すときは、
# assets/licenses/index.html にもリンクを足す（make check-signing が、リンクの先があるかを確かめる）。
LICENSES="$CONTENTS/Resources/licenses"
mkdir -p "$LICENSES/fonts"
cp assets/licenses/index.html "$LICENSES/index.html"
cp LICENSE "$LICENSES/LICENSE.txt"
# Rust の crate（egui の既定のフォントも）。作り方は scripts/crate_licenses.py（make licenses）。
cp assets/licenses/rust-crates.txt "$LICENSES/rust-crates.txt"
cp assets/fonts/JetBrainsMono-OFL.txt "$LICENSES/fonts/JetBrainsMono-OFL.txt"
# アプリに埋め込んだ mermaid（Markdown のプレビューの図）の許諾の文を添える。束ねられた elkjs は EPL-2.0 の側で
# 使うので、配る物に許諾の文とソースの入手先を付ける（assets/vendor/mermaid/。作り方は scripts/mermaid_notices.py）。
mkdir -p "$LICENSES/mermaid"
cp assets/vendor/mermaid/LICENSE "$LICENSES/mermaid/LICENSE"
cp assets/vendor/mermaid/THIRD_PARTY_NOTICES.txt "$LICENSES/mermaid/THIRD_PARTY_NOTICES.txt"
# アプリに埋め込んだ pdf.js（PDF のページを画像にする）と CMap の許諾の文を添える（assets/vendor/pdfjs/。
# 作り方は scripts/pdfjs_vendor.py）。
mkdir -p "$LICENSES/pdfjs"
cp assets/vendor/pdfjs/LICENSE "$LICENSES/pdfjs/LICENSE"
cp assets/vendor/pdfjs/THIRD_PARTY_NOTICES.txt "$LICENSES/pdfjs/THIRD_PARTY_NOTICES.txt"

# 等倍の 16px と 32px（icon_16x16.png・icon_32x32.png）は入れない。入れると、macOS 27 がその大きさだけ
# 灰色の板に載せ直す。無ければ、2 倍用の 32px・64px の絵から描く。
while read -r size filename; do
  sips -s format png -z "$size" "$size" assets/app-icon.png --out "$ICONSET/$filename" >/dev/null
done <<'SIZES'
32 icon_16x16@2x.png
64 icon_32x32@2x.png
128 icon_128x128.png
256 icon_128x128@2x.png
256 icon_256x256.png
512 icon_256x256@2x.png
512 icon_512x512.png
1024 icon_512x512@2x.png
SIZES

iconutil -c icns "$ICONSET" -o "$CONTENTS/Resources/AppIcon.icns"

# CEF と、その中の Chromium の許諾の文。CREDITS.html は CEF の配布物に .framework と並んで入っていて、CEF の版ごとに違う。
# LICENSE.txt は取ってくる途中で落とされるので、リポジトリに置いた物を使う。
mkdir -p "$LICENSES/cef"
cp assets/licenses/cef/LICENSE.txt "$LICENSES/cef/LICENSE.txt"
cp "$(dirname -- "$FRAMEWORK")/CREDITS.html" "$LICENSES/cef/CREDITS.html"
mkdir -p "$CONTENTS/Frameworks"
# シンボリックリンクを保ったまま写す。
ditto "$FRAMEWORK" "$CONTENTS/Frameworks/$FRAMEWORK_NAME"
# CEF の配布物はリンカーの仮の署名だけで、中身（Resources）が封じられていない。
# 外側のアプリの署名は中の部品を署名し直さないので、内側の dylib から順に署名する。
for LIBRARY in "$CONTENTS/Frameworks/$FRAMEWORK_NAME/Libraries"/*.dylib; do
  sign_library "$LIBRARY"
done
# 署名に入る名前は、中の Info.plist から決めさせず、ここで決める（受け取った物に、別の名前を名乗らせない）。
sign_library "$CONTENTS/Frameworks/$FRAMEWORK_NAME" --identifier org.cef.framework
# CEF の子プロセス（描画・GPU など）。Chromium は「アプリ名 Helper (役).app」を探す。
for ROLE in '' ' (GPU)' ' (Renderer)' ' (Plugin)' ' (Alerts)'; do
  HELPER_NAME="tanacode-ex Helper$ROLE"
  HELPER_ID="com.sny-tanaka.tanacode-ex.helper$(printf '%s' "$ROLE" | tr -d ' ()' | tr '[:upper:]' '[:lower:]' | sed 's/^./.&/')"
  HELPER="$CONTENTS/Frameworks/$HELPER_NAME.app"
  mkdir -p "$HELPER/Contents/MacOS"
  cp "$PROGRAMS/tanacode-ex-helper" "$HELPER/Contents/MacOS/$HELPER_NAME"
  chmod 755 "$HELPER/Contents/MacOS/$HELPER_NAME"
  cat > "$HELPER/Contents/Info.plist" <<HELPER_PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>$HELPER_NAME</string>
  <key>CFBundleIdentifier</key>
  <string>$HELPER_ID</string>
  <key>CFBundleName</key>
  <string>$HELPER_NAME</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleShortVersionString</key>
  <string>$VERSION</string>
  <key>CFBundleVersion</key>
  <string>$VERSION</string>
  <key>LSEnvironment</key>
  <dict>
    <key>MallocNanoZone</key>
    <string>0</string>
  </dict>
  <key>LSFileQuarantineEnabled</key>
  <true/>
  <key>LSMinimumSystemVersion</key>
  <string>$MIN_MACOS</string>
  <key>LSUIElement</key>
  <string>1</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
HELPER_PLIST
  # JIT を使うのは、描画と GPU の子プロセスだけ。
  case "$ROLE" in
    ' (GPU)' | ' (Renderer)') sign_program "$HELPER" --entitlements "$ENTITLEMENTS/jit-helper.entitlements" ;;
    *) sign_program "$HELPER" ;;
  esac
done
rm -rf "$ICONSET"
cat > "$CONTENTS/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>tanacode-ex</string>
  <key>CFBundleIdentifier</key>
  <string>com.sny-tanaka.tanacode-ex</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleName</key>
  <string>tanacode-ex</string>
  <key>CFBundleDisplayName</key>
  <string>tanacode-ex</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$VERSION</string>
  <key>CFBundleVersion</key>
  <string>$VERSION</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>$MIN_MACOS</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
PLIST

plutil -insert LSEnvironment -json '{"MallocNanoZone":"0"}' "$CONTENTS/Info.plist"
# macOS が許可を聞くときの説明文。文は native/macos/<言語>.lproj/InfoPlist.strings にあり、Mac の言語で選ばれる。
# Info.plist にも同じ名前が要るので、日本語と英語のどちらでもないときに使われる英語を入れる。
for LANGUAGE in en ja; do
  mkdir -p "$CONTENTS/Resources/$LANGUAGE.lproj"
  cp "native/macos/$LANGUAGE.lproj/InfoPlist.strings" "$CONTENTS/Resources/$LANGUAGE.lproj/InfoPlist.strings"
done
for KEY in NSAppleEventsUsageDescription NSCameraUsageDescription NSMicrophoneUsageDescription; do
  TEXT="$(plutil -extract "$KEY" raw -o - native/macos/en.lproj/InfoPlist.strings)"
  plutil -insert "$KEY" -string "$TEXT" "$CONTENTS/Info.plist"
done
# 中身がそろったので、最後に外側のアプリを署名する。
sign_program "$STAGE" --entitlements "$ENTITLEMENTS/app.entitlements"

if [ "$RELEASE" = 1 ]; then
  # 作っている間にソースが変わっていないこと。
  source_commit
  if [ "$COMMIT" != "$STARTED_FROM" ]; then
    printf '%s\n' '作っている間にコミットが変わりました。もう一度作ってください。' >&2
    exit 1
  fi
fi

# できあがった物を .app の名前に移し、Launch Services にアイコンを含めて覚え直させる。
rm -rf "$APP_BUNDLE"
mv "$STAGE" "$APP_BUNDLE"
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
if [ "$STEP" = all ] && [ -x "$LSREGISTER" ]; then
  "$LSREGISTER" -f "$APP_BUNDLE" >/dev/null 2>&1 || true
fi

if [ "$RELEASE" = 1 ]; then
  printf '%s\n' "$STARTED_FROM" >"$BUILD_COMMIT"
fi
printf 'アプリを作成しました: %s\n' "$APP_BUNDLE"
