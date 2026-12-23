"""シェルのスクリプト（scripts/*.sh）に、macOS で落ちる書き方が無いかを確かめます（make check が使う）。

使い方（リポジトリのルートで）:
    python3 -I scripts/check_shell.py

見る書き方: 変数名のすぐ後ろに日本語などの字が続く物（$NAME と書いて、そのまま全角のかっこを続けるなど）。文字コードが
UTF-8 の端末では、macOS の /bin/sh（bash 3.2）が、続く字の一部まで変数名と読み、「unbound variable」で止まります。
${NAME} の形で書けば起きません。

シェルの文法は読まず、行の字だけを見ます。注や、変数を開かない引用（'…'）の中にあっても知らせるので、そこでも ${NAME} と
書いてください。
"""

import pathlib
import re
import sys

SCRIPTS = pathlib.Path(__file__).resolve().parent
UNBRACED = re.compile(r"\$[A-Za-z_][A-Za-z0-9_]*(?=[^\x00-\x7f])")


def main():
    problems = []
    for path in sorted(SCRIPTS.glob("*.sh")):
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            for match in UNBRACED.finditer(line):
                name = match.group(0)
                problems.append("scripts/{}:{}: {} を ${{{}}} にしてください".format(path.name, number, name, name[1:]))
    if problems:
        sys.exit("変数名のすぐ後ろに日本語などの字が続いています（macOS の sh で止まります）。\n" + "\n".join(problems))


if __name__ == "__main__":
    main()
