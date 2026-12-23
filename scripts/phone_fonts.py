"""スマホの画面に配る Noto Sans JP（assets/fonts/phone/）と、その読み込みの決まり（assets/remote/noto.css）を作ります。

使い方（リポジトリのルートで。fontTools と brotli が要る。書体か分け方を変えたときだけ使う）:
    python3 -I scripts/phone_fonts.py

元の書体は約 10 MB あり、そのままでは初めて開くときに重いので、woff2 に圧縮して分けます。ブラウザは unicode-range を
見て、画面に出た字の入ったファイルだけを取りに来ます。

- 0 番: かな・記号・common.txt の漢字（このリポジトリの文書とコードに出てくる漢字。ほとんどの文はこれだけで足りる）
- 1 番から: 残りの漢字（JIS の第 1・第 2 水準）を、文字コードの順に同じ数ずつ
  CSS では「最初の字から最後の字まで」とだけ書いて短くする。0 番を後ろに書くので、0 番にある字は 0 番が先に描く
- どれにも入れない字（めったに使わない漢字・絵文字・罫線）は、端末の書体が補います

スマホはファイルを名前で長く覚えるので、中身が変わるときは VERSION を上げます。
"""

import io
import os

from fontTools import subset

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SOURCE = os.path.join(ROOT, "assets", "fonts", "NotoSansJP-Variable.ttf")
TARGET = os.path.join(ROOT, "assets", "fonts", "phone")
CSS = os.path.join(ROOT, "assets", "remote", "noto.css")
VERSION = 1
REST_FILES = 8
# 罫線（0x2500〜0x259f）はターミナルの等幅の書体に、0x2600 からの絵文字は端末の絵文字に任せる
SYMBOLS = [(0x2010, 0x24FF), (0x25A0, 0x25FF), (0x3000, 0x30FF), (0x31F0, 0x33FF), (0xFF00, 0xFFEF)]
EXTRA = "★☆♪♭♯"
# 絵文字としても使う、囲み文字と時計など
EMOJI = {0x231A, 0x231B, 0x2328, 0x23CF, *range(0x23E9, 0x23FB), 0x24C2, 0x3030, 0x303D, 0x3297, 0x3299}


def jis_kanji():
    """JIS X 0208 の漢字（16 区から 84 区）。"""
    found = set()
    for row in range(16, 85):
        for cell in range(1, 95):
            try:
                found.add(ord(bytes([row + 0xA0, cell + 0xA0]).decode("euc_jp")))
            except UnicodeDecodeError:
                pass
    return found


def ranges(codes):
    """文字コードの集まりを、CSS の unicode-range の書き方にする。"""
    parts, codes = [], sorted(codes)
    start = last = codes[0]
    for code in codes[1:] + [None]:
        if code is not None and code == last + 1:
            last = code
            continue
        parts.append(f"U+{start:X}" if start == last else f"U+{start:X}-{last:X}")
        start = last = code
    return ",".join(parts)


def make(codes):
    """`codes` の字だけを残した woff2。太さの軸は残す（400 と 700 を 1 つのファイルで描く）。"""
    options = subset.Options()
    options.flavor = "woff2"
    options.layout_features = ["ccmp", "locl"]
    options.hinting = False
    options.notdef_outline = True
    font = subset.load_font(SOURCE, options)
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=codes)
    subsetter.subset(font)
    data = io.BytesIO()
    subset.save_font(font, data, options)
    return data.getvalue()


def main():
    available = set(subset.load_font(SOURCE, subset.Options()).getBestCmap())
    with open(os.path.join(TARGET, "common.txt"), encoding="utf-8") as file:
        common = {ord(letter) for letter in file.read() if not letter.isspace()}
    first = {code for start, end in SYMBOLS for code in range(start, end + 1)} - EMOJI
    first = (first | common | {ord(letter) for letter in EXTRA}) & available
    rest = sorted((jis_kanji() & available) - first)
    size = -(-len(rest) // REST_FILES)
    groups = [first] + [rest[at : at + size] for at in range(0, len(rest), size)]

    for name in os.listdir(TARGET):
        if name.endswith(".woff2"):
            os.remove(os.path.join(TARGET, name))
    rules = []
    for number, codes in enumerate(groups):
        name = f"noto-sans-jp-{VERSION}-{number}.woff2"
        data = make(codes)
        with open(os.path.join(TARGET, name), "wb") as file:
            file.write(data)
        print(f"{name}: {len(codes)} 字、{len(data):,} バイト")
        covers = ranges(codes) if number == 0 else f"U+{codes[0]:X}-{codes[-1]:X}"
        for weight in (400, 700):
            rules.insert(
                0,
                "@font-face { font-family: 'Noto Sans JP'; font-weight: %d; font-display: swap; "
                "src: url('/%s') format('woff2'); unicode-range: %s; }" % (weight, name, covers),
            )
    with open(CSS, "w", encoding="utf-8") as file:
        file.write("\n".join(["/* scripts/phone_fonts.py が作る。手で直さない */", *rules]) + "\n")
    print(f"noto.css: {os.path.getsize(CSS):,} バイト")


if __name__ == "__main__":
    main()
