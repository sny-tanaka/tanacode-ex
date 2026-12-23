"""画像のマスク（ImageMask の XObject）とインラインの画像（BI … EI）を 1 つずつ置いた 1 ページの PDF を作ります
（assets/pdf_page/missing.js が、どちらの命令も数えるかの試し。scripts/pdfjs_check.mjs が読みます）。

使い方:

    python3 -I scripts/make_mask_pdf.py testdata/pdf/mask_inline.pdf
"""

import sys

# 8x8 の 1 ビットのマスク（市松）。
MASK = bytes([0b10101010, 0b01010101] * 4)
# 4x4 の 8 ビットの灰色のインラインの画像。
INLINE = bytes(range(0, 256, 16))


def main():
    content = (
        b"q 100 0 0 100 20 150 cm 0 0 1 rg /M1 Do Q\n"
        b"q 100 0 0 100 150 150 cm BI /W 4 /H 4 /BPC 8 /CS /G ID "
        + INLINE
        + b" EI Q\n"
    )
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] "
        b"/Resources << /XObject << /M1 4 0 R >> >> /Contents 5 0 R >>",
        f"<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ImageMask true "
        f"/BitsPerComponent 1 /Length {len(MASK)} >>\nstream\n".encode()
        + MASK
        + b"\nendstream",
        f"<< /Length {len(content)} >>\nstream\n".encode() + content + b"\nendstream",
    ]
    out = bytearray(b"%PDF-1.5\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += f"{number} 0 obj\n".encode() + body + b"\nendobj\n"
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        out += f"{offset:010d} 00000 n \n".encode()
    out += (
        f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ).encode()
    open(sys.argv[1], "wb").write(out)


if __name__ == "__main__":
    main()
