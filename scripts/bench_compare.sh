#!/bin/bash
# 2 つのコミットの速さを比べる。使い方: scripts/bench_compare.sh 前 後 [回数]
#
# どちらもリリースでビルドし（1 つ 5 分ほど）、負荷が下がるのを待ってから、src/perf_bench.rs の計測を交互に実行する。
# 作業中のファイルには触らない（target/bench/ に取り出してビルドする）。結果は target/bench/result/ に残る。
# 同時に動かすと値がずれるので、ほかのビルドやテストと一緒に使わない。
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
[ $# -ge 2 ] || { sed -n '2,6p' "$0"; exit 1; }
before=$(git rev-parse --verify "$1^{commit}")
after=$(git rev-parse --verify "$2^{commit}")
rounds=${3:-5}
work=$PWD/target/bench
mkdir -p "$work"
trap 'git worktree remove --force "$work/source" 2>/dev/null || true' EXIT

build() { # コミット 名前
  if [ -x "$work/$2" ] && [ "$(cat "$work/$2.commit" 2>/dev/null)" = "$1" ]; then return; fi
  git worktree remove --force "$work/source" 2>/dev/null || true
  git worktree add -q --detach "$work/source" "$1"
  local binary
  binary=$(cd "$work/source" && CARGO_TARGET_DIR="$root/target" cargo test --release --bin tanacode-ex --no-run \
    --message-format=json 2>"$work/$2-build.log" | python3 -I "$root/scripts/bench_summary.py" --executable) || {
    tail -20 "$work/$2-build.log"
    return 1
  }
  cp "$binary" "$work/$2"
  echo "$1" >"$work/$2.commit"
  echo "ビルドしました: $2 $(git rev-parse --short "$1")"
}

build "$before" before
build "$after" after

quiet=0
for _ in $(seq 180); do # 負荷 5 未満で、ビルドも無い状態が 30 秒続くまで（最長 30 分）
  load=$(sysctl -n vm.loadavg | awk '{print $2}')
  if awk -v l="$load" 'BEGIN{exit !(l<5)}' && ! pgrep -x cargo >/dev/null && ! pgrep -x rustc >/dev/null; then
    quiet=$((quiet + 1))
  else
    quiet=0
  fi
  [ "$quiet" -ge 3 ] && break
  sleep 10
done
[ "$quiet" -ge 3 ] || { echo "負荷が下がらないので始めませんでした（${load}）"; exit 3; }

rm -rf "$work/result" && mkdir -p "$work/result"
run() { # 名前 計測
  "$work/$1" "$2" --ignored --nocapture --test-threads=1 2>&1 | grep -oE 'PERF[A-Z]* .*' >>"$work/result/$1.log"
}
for ((round = 0; round < rounds; round++)); do
  # 先に実行した方が有利にならないよう、回ごとに順番を替える。
  if ((round % 2)); then order="after before"; else order="before after"; fi
  for name in $order; do
    for bench in perf_bench_step perf_bench_streaming perf_bench_conversation perf_bench_frames; do run "$name" "$bench"; done
  done
done
# 投稿 10 万件の一覧とスマホの一覧は、時間がかかるので 2 回だけにする。
for order in "before after" "after before"; do
  for name in $order; do
    for bench in perf_bench_threads perf_bench_phone_lists; do run "$name" "$bench"; done
  done
done
python3 -I scripts/bench_summary.py "$work/result/before.log" "$work/result/after.log"
