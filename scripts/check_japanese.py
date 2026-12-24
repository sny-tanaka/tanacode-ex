"""画面の文と文書に、使わないと決めた日本語が無いかを確かめます（make check が使う）。

使い方（リポジトリのルートで）:
    python3 -I scripts/check_japanese.py

使わない言葉の一覧は docs/japanese-style.md の「使わない言葉」の表だけにあり、このスクリプトは表を読んで動きます。
言葉を追加するときは表に行を追加してください。このスクリプトの変更は必要ありません。

見つけたら止める対象:
- 範囲が「画面」の言葉: 画面の文（ja.json、src の文字列、スマホの画面、InfoPlist.strings）とユーザー向けの文書
- 範囲が「すべて」の言葉: 上に加えて、開発者向けの文書（AGENTS.md、CONTRIBUTING.md、docs）

コードのコメントは、develop から追加した行だけを調べて注意を表示します（既存のコメントを移動しただけでも表示される
ため、止めません）。テストのコード、文書の中の `…` とコードブロックは調べません。
"""

import bisect
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
GUIDE = "docs/japanese-style.md"
HEADER = ["使わない言葉", "代わりの言葉", "例", "範囲", "そのまま使える言葉"]

USER_TEXT = ["assets/locales/ja.json", "native/macos/ja.lproj/InfoPlist.strings"]
USER_DOCS = ["README.md", "SECURITY.md", "docs/guide.md", "docs/privacy-and-safety.md"]
CODE = ["src/**/*.rs", "native/**/*.swift", "assets/remote/*.js", "assets/remote/*.css"]
DEV_DOCS = ["AGENTS.md", "CONTRIBUTING.md", "docs/*.md"] + [
    "docs/design/**/*." + kind for kind in ("md", "html", "css", "json")
]

# テストの属性。#[cfg(any(test, …))] は本番でも使うコードなので含めない。
TEST_ATTRIBUTE = re.compile(r"#\[(?:cfg\((?:all\()?test\b|(?:\w+::)*test\b)[^\]]*\]")
BRACKETS = re.compile(r"[()\[\]{};]")
TEST_MODULE = re.compile(
    r"#\[cfg\(test\)\]\s*(?:#\[path = \"([^\"]+)\"\]\s*)?(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;"
)
QUOTED = r'{0}[^{0}\\]*(?:\\.[^{0}\\]*)*{0}'
REGEX = r"/(?![*/])(?:[^/\\\[\n]|\\.|\[(?:[^\]\\\n]|\\.)*\])+/"
# コードの中のコメントと文字列の始まり（文字列は、生の文字列を除いて終わりまで）
TOKENS = {
    "rs": r"""/\*|//[^\n]*|(?<!\w)(?:br|cr|r)(?P<hashes>#*)"|'(?:\\(?:u\{[^}]*\}|x..|.)|[^\\'])'|""" + QUOTED.format('"'),
    "swift": r"/\*|//[^\n]*|" + QUOTED.format('"'),
    "js": r"/\*|//[^\n]*|" + "|".join(QUOTED.format(quote) for quote in "\"'`") + "|" + REGEX,
    "css": r"/\*|" + "|".join(QUOTED.format(quote) for quote in "\"'"),
}
TOKENS = {kind: re.compile(pattern, re.S) for kind, pattern in TOKENS.items()}
# 文字列に埋め込んだ SQL や JavaScript のコメントだけの行
EMBEDDED_COMMENT = re.compile(r"^[ \t]*(?:--|//) .*$", re.M)


class Rule:
    def __init__(self, words, instead, scope, allowed):
        self.words = words
        self.instead = instead
        self.everywhere = scope == "すべて"
        self.pattern = re.compile("|".join(map(re.escape, words)))
        self.allowed = re.compile("|".join(map(re.escape, allowed))) if allowed else None

    def find(self, text):
        """見つけた言葉と、その位置を返す。「そのまま使える言葉」の中にある物は除く。"""
        if self.allowed:
            text = self.allowed.sub(lambda match: " " * len(match.group(0)), text)
        return [(match.start(), match.group(0)) for match in self.pattern.finditer(text)]


def load_rules():
    """docs/japanese-style.md の表を読む。表の形が崩れていたら、何も調べずに通ることがないように止める。"""
    rules = []
    inside = False
    for number, line in enumerate((ROOT / GUIDE).read_text(encoding="utf-8").splitlines(), 1):
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")] if line.startswith("|") else []
        if cells == HEADER:
            inside = True
        elif inside and not cells:
            break
        elif inside and not set(line) <= set("|-: "):
            words = re.findall(r"`([^`]+)`", cells[0])
            if len(cells) != len(HEADER) or not words or cells[3] not in ("すべて", "画面"):
                sys.exit("{}:{}: 「使わない言葉」の表の行を読めません".format(GUIDE, number))
            rules.append(Rule(words, cells[1].replace("`", ""), cells[3], re.findall(r"`([^`]+)`", cells[4])))
    if not rules:
        sys.exit("{} に「使わない言葉」の表がありません".format(GUIDE))
    return rules


def spaces(text):
    """改行だけ残して空白にする。"""
    return re.sub(r"[^\n]+", lambda match: " " * len(match.group(0)), text)


def split_code(source, kind):
    """コードを、本体・文字列・コメントの 3 つに分ける。ほかの部分は空白にし、長さと改行の位置は元のまま残す。"""
    hidden = spaces(source)
    code, strings, comments = [], [], []
    index = 0
    while index < len(source):
        token = TOKENS[kind].search(source, index)
        while token and kind == "js" and re.match(r"/[^*/]", token.group(0)):
            # 割り算の / と正規表現の始まりは、前の文字で見分ける。
            if source[: token.start()].rstrip()[-1:] in tuple("(,=:[!&|?{};>+") + ("",):
                break
            token = TOKENS[kind].search(source, token.start() + 1)
        start, end = token.span() if token else (len(source), len(source))
        text = token.group(0) if token else ""
        target = comments if text.startswith(("/*", "//")) else strings
        if text == "/*":
            depth = 0
            for mark in re.compile(r"/\*|\*/").finditer(source, start):
                # 入れ子のコメントは Rust と Swift だけにある。
                depth += -1 if mark.group(0) == "*/" else 1 if kind in ("rs", "swift") or not depth else 0
                end = mark.end()
                if not depth:
                    break
        elif kind == "rs" and token and token.group("hashes") is not None:
            close = '"' + token.group("hashes")
            close_at = source.find(close, end)
            end = len(source) if close_at < 0 else close_at + len(close)
        for part in (code, strings, comments):
            part.append((source if part is code else hidden)[index:start])
            part.append((source if part is target else hidden)[start:end])
        index = end
    return "".join(code), "".join(strings), "".join(comments)


def without_tests(code, strings):
    """#[cfg(test)] と #[test] の付いた項目の文字列を消す。"""
    kept, done = [], 0
    for match in TEST_ATTRIBUTE.finditer(code):
        if match.start() < done:
            continue
        depth, end = 0, len(code)
        for mark in BRACKETS.finditer(code, match.end()):
            char = mark.group(0)
            depth += 1 if char in "([{" else -1 if char in ")]}" else 0
            if depth <= 0 and char in "};":
                end = mark.end()
                break
        kept += [strings[done : match.start()], spaces(strings[match.start() : end])]
        done = end
    return "".join(kept) + strings[done:]


def test_files(path, source):
    """#[cfg(test)] mod 名前; で読み込むファイルとフォルダ。"""
    base = path.parent if path.stem in ("main", "lib", "mod") else path.parent / path.stem
    for other, name in TEST_MODULE.findall(source):
        yield from [path.parent / other] if other else [base / (name + ".rs"), base / name]


def prose(text):
    """文書から、コードブロックと `…` を除く。"""
    text = re.sub(r"^[ \t]*(```|~~~).*?^[ \t]*\1[^\n]*$", lambda match: spaces(match.group(0)), text, flags=re.M | re.S)
    return re.sub(r"(`+)(?!`).+?(?<!`)\1(?!`)", lambda match: spaces(match.group(0)), text)


def expand(patterns):
    return sorted({path for pattern in patterns for path in ROOT.glob(pattern)} - {ROOT / GUIDE})


def search(path, text, rules, lines=None):
    """見つけた所を「ファイル:行: 言葉 → 代わり」の形で返す。lines があれば、その行だけを見る。"""
    starts = [0] + [match.end() for match in re.finditer("\n", text)]
    found = []
    for rule in rules:
        for offset, word in rule.find(text):
            number = bisect.bisect_right(starts, offset)
            if lines is None or number in lines:
                found.append((str(path.relative_to(ROOT)), number, word, rule.instead))
    return found


def added_lines():
    """develop から追加・変更した行（まだコミットしていない物も含む）。git で比べられなければ空。"""

    def git(*args):
        run = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
        return run.stdout if run.returncode == 0 else ""

    base = git("merge-base", "HEAD", "origin/develop").strip()
    lines, name = {}, None
    options = ["-U0", "--no-ext-diff", "--no-color", "--src-prefix=a/", "--dst-prefix=b/"]
    diff = git("-c", "core.quotepath=off", "diff", *options, base, "--") if base else ""
    for line in diff.splitlines():
        if line.startswith("+++ "):
            name = line[6:]
        hunk = re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", line)
        if hunk:
            first, count = int(hunk.group(1)), int(hunk.group(2) or 1)
            lines.setdefault(name, set()).update(range(first, first + count))
    return lines


def report(found):
    return "\n".join("  {}:{}: 「{}」→ {}".format(*item) for item in sorted(set(found)))


def main():
    rules = load_rules()
    everywhere = [rule for rule in rules if rule.everywhere]
    problems, notes = [], []

    for path in expand(USER_TEXT):
        problems += search(path, path.read_text(encoding="utf-8"), rules)
    user_docs = expand(USER_DOCS)
    for path in user_docs:
        problems += search(path, prose(path.read_text(encoding="utf-8")), rules)
    for path in expand(DEV_DOCS):
        if path not in user_docs:
            text = path.read_text(encoding="utf-8")
            problems += search(path, prose(text) if path.suffix == ".md" else text, everywhere)

    added = added_lines()
    sources = {path: path.read_text(encoding="utf-8") for path in expand(CODE)}
    tests = {test for path, source in sources.items() if path.suffix == ".rs" for test in test_files(path, source)}
    for path, source in sources.items():
        only_test = path in tests or tests.intersection(path.parents)
        lines = added.get(str(path.relative_to(ROOT)))
        if only_test and not lines:
            continue
        code, strings, comments = split_code(source, path.suffix[1:])
        if lines:
            notes += search(path, comments, everywhere, lines)
        if only_test:
            continue
        if path.suffix == ".rs":
            text = EMBEDDED_COMMENT.sub(lambda match: spaces(match.group(0)), without_tests(code, strings))
        else:
            # 文字列のほかに日本語があるのはコメントだけなので、コメント以外をまとめて調べる。
            text = "".join(string if char == " " else char for char, string in zip(code, strings))
        problems += search(path, text, rules)

    if notes:
        print("追加した行のコメントに、使わない言葉があります。書き直してください（{}）。\n{}".format(GUIDE, report(notes)))
    if problems:
        sys.exit("使わない言葉があります。代わりの言葉と、誤検知のときの直し方は {} にあります。\n{}".format(GUIDE, report(problems)))


if __name__ == "__main__":
    main()
