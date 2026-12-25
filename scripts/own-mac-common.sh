# 自分の Mac で GitHub Actions のジョブを動かすスクリプトの共通部分です。単独では実行しません。
# scripts/ci-on-own-mac.sh と scripts/release-on-own-mac.sh が読み込みます。

REPO=sny-tanaka/tanacode-ex
# ログインシェルでないターミナル（アプリの中のターミナルなど）でも、Homebrew の gh・cmake・ninja を見つける。
PATH="$PATH:/opt/homebrew/bin"
export PATH

stop() {
  printf '%s\n' "$1" >&2
  exit 1
}

# 専用のユーザー $1 で、残りの引数のコマンドを実行する。普段のユーザーの環境変数（トークンやパス）は渡さない。
# 環境変数を追加するときは、コマンドの前に NAME=値 の形で並べる（PATH もここで上書きできる）。
as_user() {
  ACCOUNT="$1"
  shift
  sudo -H -u "$ACCOUNT" /usr/bin/env -i HOME="/Users/$ACCOUNT" USER="$ACCOUNT" LOGNAME="$ACCOUNT" SHELL=/bin/zsh \
    PATH=/usr/bin:/bin:/usr/sbin:/sbin LANG=en_US.UTF-8 "$@"
}

need_tools() {
  [ "$(uname -s) $(uname -m)" = 'Darwin arm64' ] || stop 'Apple silicon の Mac で実行してください'
  [ "$(id -u)" != 0 ] || stop 'sudo を付けずに、普段のユーザーで実行してください'
  for TOOL in gh cmake ninja; do
    command -v "$TOOL" >/dev/null || stop "$TOOL がありません。brew install $TOOL でインストールしてください"
  done
  xcrun --find clang >/dev/null 2>&1 || stop 'Xcode Command Line Tools がありません。xcode-select --install を実行してください'
}

user_exists() {
  id "$1" >/dev/null 2>&1
}

# 作成が途中で止まると、UID のないユーザーが残ることがある。そのときも true になる。
record_exists() {
  dscl . -read "/Users/$1" >/dev/null 2>&1
}

# ユーザー $1 の設定 $2 を、値 $3 にする。すでに同じなら何もしない。
set_user() {
  [ "$(dscl . -read "/Users/$1" "$2" 2>/dev/null)" = "$2: $3" ] || sudo dscl . -create "/Users/$1" "$2" "$3"
}

tell_dialog() {
  echo 'Mac の画面に、コンピュータの管理を求める確認が出たら、許可してください。答えるまで先へ進みません（スマホからは見えません）。'
}

# 管理者権限のない専用のユーザー $1（表示名 $2）を作成する。$3 は、作成の途中で止まったときに案内するコマンド。
create_user() {
  if record_exists "$1" && ! user_exists "$1"; then
    stop "作成の途中で止まったユーザー $1 が残っています。$3 で削除してから、もう一度実行してください"
  fi
  # グループも専用にする。既定の staff のままだと、普段のユーザーと同じグループになり、読めるファイルが増えるため。
  dscl . -read "/Groups/$1" >/dev/null 2>&1 || sudo dseditgroup -o create -r "$2" "$1"
  GROUP_ID="$(dscl . -read "/Groups/$1" PrimaryGroupID | awk '{ print $2 }')"
  [ -n "$GROUP_ID" ] || stop "グループ $1 を作成できませんでした"
  if ! user_exists "$1"; then
    # パスワードは、その場で作る使い捨ての長い値にする（画面からはログインせず、sudo で切り替えて使うため）。
    # sysadminctl は失敗しても 0 で終わることがあるので、作成できたかは下で確かめる。
    sudo sysadminctl -addUser "$1" -fullName "$2" -GID "$GROUP_ID" -home "/Users/$1" \
      -shell /bin/zsh -password "$(openssl rand -hex 24)" || true
    user_exists "$1" || stop "ユーザー $1 を作成できませんでした。確認を許可しなかったときは、macOS のターミナル.app から実行し直してください"
  fi
  # 前の setup が途中で止まっていても、ここで残りの設定をそろえる。IsHidden はログイン画面に出さないため。
  set_user "$1" PrimaryGroupID "$GROUP_ID"
  set_user "$1" UserShell /bin/zsh
  set_user "$1" NFSHomeDirectory "/Users/$1"
  set_user "$1" IsHidden 1
  if id -Gn "$1" | tr ' ' '\n' | grep -qx admin; then
    stop "$1 に管理者権限があります。使わずに、システム設定で確かめてください"
  fi
}

# 専用のユーザー $1 を、グループごと削除する。
delete_user() {
  ! user_exists "$1" || sudo pkill -KILL -u "$1" || true
  sudo sysadminctl -deleteUser "$1" || true
  # 作成の途中で止まったユーザーは、sysadminctl で削除できないことがある。
  ! record_exists "$1" || sudo dscl . -delete "/Users/$1" || true
  ! record_exists "$1" || stop "$1 を削除できませんでした。システム設定の「ユーザとグループ」から削除してください"
  ! dscl . -read "/Groups/$1" >/dev/null 2>&1 || sudo dseditgroup -o delete "$1"
  [ ! -d "/Users/$1" ] || echo "/Users/$1 が残っています。中を確かめてから削除してください。"
}

# 専用のユーザー $1 から、普段のユーザーのホームフォルダが見えるときに知らせる。
warn_visible_home() {
  if as_user "$1" ls "$HOME" >/dev/null 2>&1; then
    echo "注意: $1 から、あなたのホームフォルダの一覧が見えます。見えなくするには chmod 750 ~ を実行します。"
  fi
}

# sudo のパスワードを聞き、終わるまで期限を延ばす（片付けのときに、パスワードの入力で止まらないように）。
# 終わったら kill "$KEEP" で止める。
keep_sudo() {
  sudo -v
  (while sleep 60 && sudo -n -v; do :; done) >/dev/null 2>&1 &
  KEEP=$!
}

# GitHub のランナーを $1/runner.tar.gz に取得し、SHA-256 を確かめる。
fetch_runner() {
  gh api repos/actions/runner/releases/latest \
    --jq '.assets[] | select(.name | test("^actions-runner-osx-arm64-[0-9.]+[.]tar[.]gz$")) | "\(.digest) \(.browser_download_url)"' \
    >"$1/asset"
  read -r DIGEST URL <"$1/asset"
  curl -fsSL "$URL" -o "$1/runner.tar.gz"
  [ "sha256:$(shasum -a 256 "$1/runner.tar.gz" | cut -d ' ' -f 1)" = "$DIGEST" ] ||
    stop 'ランナーの SHA-256 が GitHub の公開している値と一致しません'
}

# 専用のユーザー $1 のフォルダ $2 に展開したランナーを、名前 $3・ラベル $4 で、1 つのジョブだけを受け取る形で登録する。
# トークンは標準入力で渡す（引数に書くと、同じ Mac のほかのプロセスから見えるため）。
register_runner() {
  gh api -X POST "repos/$REPO/actions/runners/registration-token" --jq .token |
    as_user "$1" sh -c 'cd "$1" && read -r ACTIONS_RUNNER_INPUT_TOKEN && export ACTIONS_RUNNER_INPUT_TOKEN &&
      ./config.sh --unattended --ephemeral --disableupdate --no-default-labels --labels "$2" --name "$3" --url "$4"' \
      sh "$2" "$4" "$3" "https://github.com/$REPO"
}

# 名前 $1 のランナーの登録が残っていれば外す。
unregister_runner() {
  gh api --paginate "repos/$REPO/actions/runners" --jq ".runners[] | select(.name == \"$1\") | .id" |
    while read -r ID; do gh api -X DELETE "repos/$REPO/actions/runners/$ID" >/dev/null; done
}

# 公開されるログに出る Mac の名前を HOST に入れて、知らせる。
tell_host() {
  HOST="$(hostname)"
  HOST="${HOST%%.*}"
  echo "公開されるログの最初に、この Mac の名前「${HOST}」が${1}出ます（ランナーの仕様で消せません）。"
  echo '出したくないときは Ctrl+C で中止し、sudo scutil --set HostName ci-mac で一時的に変えてください（戻すには sudo scutil --set HostName ""）。'
}
