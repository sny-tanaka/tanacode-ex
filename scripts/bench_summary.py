"""`scripts/bench_compare.sh` の結果を、前後で比べた表にする。

使い方: bench_summary.py 前のログ 後のログ
`--executable` なら、標準入力の cargo の JSON から、テストの実行ファイルの場所だけを出す。
"""

import json
import re
import statistics
import sys


def executable() -> str:
    found = [
        message["executable"]
        for message in map(json.loads, sys.stdin)
        if message.get("reason") == "compiler-artifact" and message.get("executable")
    ]
    return found[-1]


# 計測の条件（値ではない物）。
CONDITIONS = {"screen", "channels", "agents", "posts", "turns", "chars", "shown", "windowed", "case"}
# 比べる値。最大値は 1 回の揺れが大きいので比べない。
IGNORED = {"fill", "idle_delay", "idle_cpu", "frame_max", "step_max", "scroll_max", "threads"}


def load(path: str) -> dict[tuple[str, str], list[float]]:
    """計測の名前と条件、値の名前ごとの値（回数分）。"""
    values: dict[tuple[str, str], list[float]] = {}
    with open(path, encoding="utf-8") as log:
        for line in log:
            found = re.findall(r"(\w+)=\(?([\w.]+?)(?:ms|%)?(?=[\s,)]|$)", line)
            conditions = [f"{name}={value}" for name, value in found if name in CONDITIONS]
            case = " ".join([line.split()[0], *conditions])
            phone = line.startswith("PERFPHONELISTS")
            for name, value in found:
                if name in CONDITIONS or (name in IGNORED and not phone):
                    continue
                if re.fullmatch(r"[\d.]+", value):
                    values.setdefault((case, name), []).append(float(value))
    return values


def number(value: float) -> str:
    return f"{value:,.0f}" if value >= 1_000 else f"{value:.4g}"


def spread(values: list[float]) -> str:
    return f"{number(min(values))}〜{number(max(values))}"


def main() -> None:
    before, after = load(sys.argv[1]), load(sys.argv[2])
    print("| 計測 | 値 | 前（範囲） | 後（範囲） | 差 | |")
    print("|---|---|---|---|---|---|")
    for key in {**before, **after}:
        old, new = before.get(key), after.get(key)
        if not old or not new:
            shown = [f"{number(statistics.median(v))}（{spread(v)}）" if v else "無し" for v in (old, new)]
            print(f"| {key[0]} | {key[1]} | {shown[0]} | {shown[1]} | | |")
            continue
        middle = statistics.median(old), statistics.median(new)
        change = (middle[1] / middle[0] - 1) * 100 if middle[0] else 0.0
        # 範囲が重ならなければ、小さな差でも本物とみなす。
        apart = "遅い" if min(new) > max(old) else "速い" if max(new) < min(old) else ""
        print(
            f"| {key[0]} | {key[1]} | {number(middle[0])}（{spread(old)}）"
            f" | {number(middle[1])}（{spread(new)}） | {change:+.1f}% | {apart} |"
        )


if __name__ == "__main__":
    if sys.argv[1:] == ["--executable"]:
        print(executable())
    else:
        main()
