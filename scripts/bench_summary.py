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


def load(path: str) -> dict[tuple[str, str], list[float]]:
    """計測の名前と条件、値の名前ごとの値（回数分）。"""
    values: dict[tuple[str, str], list[float]] = {}
    with open(path, encoding="utf-8") as log:
        for line in log:
            words = line.split()
            conditions = [
                word
                for word in words[1:]
                if "=" in word and not re.search(r"_(median|p95|max)=|instructions=", word)
            ]
            case = " ".join([words[0], *conditions])
            for name, value in re.findall(r"(\w+_(?:median|p95)|instructions)=([\d.]+)", line):
                values.setdefault((case, name), []).append(float(value))
    return values


def spread(values: list[float]) -> str:
    return f"{min(values):,.4g}〜{max(values):,.4g}"


def main() -> None:
    before, after = load(sys.argv[1]), load(sys.argv[2])
    print("| 計測 | 値 | 前（範囲） | 後（範囲） | 差 | |")
    print("|---|---|---|---|---|---|")
    for key, old in before.items():
        new = after.get(key)
        if not new:
            continue
        middle = statistics.median(old), statistics.median(new)
        change = (middle[1] / middle[0] - 1) * 100 if middle[0] else 0.0
        # 範囲が重ならなければ、小さな差でも本物とみなす。
        apart = "遅い" if min(new) > max(old) else "速い" if max(new) < min(old) else ""
        print(
            f"| {key[0]} | {key[1]} | {middle[0]:,.4g}（{spread(old)}）"
            f" | {middle[1]:,.4g}（{spread(new)}） | {change:+.1f}% | {apart} |"
        )


if __name__ == "__main__":
    if sys.argv[1:] == ["--executable"]:
        print(executable())
    else:
        main()
