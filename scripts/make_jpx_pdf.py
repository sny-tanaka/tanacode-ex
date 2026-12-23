"""JPEG 2000（JPXDecode）の画像を 1 つ置いた 1 ページの PDF を作ります（pdf.js が wasm/ の部品で画像を解けるかの
試し。scripts/pdfjs_check.mjs が読みます）。

使い方（JPEG 2000 の画像は、たとえば `sips -s format jp2 -Z 48 assets/avatars/01-robot.png --out img.jp2` で作る）:

    python3 -I scripts/make_jpx_pdf.py <img.jp2> <幅> <高さ> testdata/pdf/jpx.pdf
"""

import sys


def main():
    image = open(sys.argv[1], "rb").read()
    width, height = int(sys.argv[2]), int(sys.argv[3])
    content = f"q 200 0 0 200 50 50 cm /Im1 Do Q".encode()
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] "
        b"/Resources << /XObject << /Im1 4 0 R >> >> /Contents 5 0 R >>",
        f"<< /Type /XObject /Subtype /Image /Width {width} /Height {height} "
        f"/Filter /JPXDecode /Length {len(image)} >>\nstream\n".encode()
        + image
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
    open(sys.argv[4], "wb").write(out)


if __name__ == "__main__":
    main()
