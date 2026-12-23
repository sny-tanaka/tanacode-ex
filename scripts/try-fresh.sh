#!/bin/sh
# 前の設定やデータを使わずに、初めての状態から tanacode-ex を試します（make try）。
# 毎回新しい空のフォルダを作り、環境変数 TANACODE_EX_DATA_DIR でそこをデータ領域にして .app を開きます。
# 設定・接続・会話・スタンプ・内蔵ブラウザのクッキーと、窓の位置はそのフォルダに入り、
# いつもの ~/Library/Application Support/tanacode-ex には触れません。
# 同じフォルダで続きから試すときは、表示したフォルダを TRY_DIR=… で渡します。
# 試しに登録した API キーはキーチェーン（サービス名 tanacode-ex、接続ごとに新しい ID）に入ります。
# 接続を消せば一緒に消えますが、フォルダごと捨てたときは残ります。
set -eu

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
APP="${APP:-$ROOT_DIR/target/release/tanacode-ex.app}"

if [ ! -d "$APP" ]; then
  echo "$APP がありません。先に make app で作ってください。" >&2
  exit 1
fi

if [ -n "${TRY_DIR:-}" ]; then
  mkdir -p "$TRY_DIR"
  DIR="$(CDPATH= cd -- "$TRY_DIR" && pwd -P)"
else
  TMP="${TMPDIR:-/tmp}"
  DIR="$(mktemp -d "${TMP%/}/tanacode-ex-try.XXXXXX")"
fi
# /var → /private/var のようなリンクをほどく。CEF はキャッシュのパスがリンク越しだと使わず、メモリに置いてしまう。
DIR="$(CDPATH= cd -- "$DIR" && pwd -P)"

echo "データ領域: $DIR"
echo "同じ状態で続けるとき: make try TRY_DIR=$DIR"
echo "試しに登録した API キーは、アプリで接続を消すとキーチェーンからも消えます。"

if [ "${DRY_RUN:-0}" = 1 ]; then
  echo "open -n --env TANACODE_EX_DATA_DIR=$DIR $APP"
  exit 0
fi
# -n: いつもの tanacode-ex が開いていても、別に開く。
exec open -n --env "TANACODE_EX_DATA_DIR=$DIR" "$APP"
