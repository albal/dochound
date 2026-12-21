#!/usr/bin/env python3
"""Regenerates the OCR sample files in testdata/.

Needs the Python standard library, poppler's `pdftoppm`, and pikepdf (which
comes with ocrmypdf) for password.pdf. Each OCR sample is text typeset into a
PDF, rasterised, and (for the PDFs) wrapped back into a PDF that holds nothing
but the picture, so only OCR can read it.

    scripts/make-testdata.py            # writes into testdata/
"""

import os
import subprocess
import sys
import tempfile
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "testdata")


def pdf(objects):
    """Serialises numbered PDF objects (bytes bodies, 1-based) into a file."""
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for i, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % i + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    for off in offsets:
        out += b"%010d 00000 n \n" % off
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (
        len(objects) + 1,
        xref,
    )
    return bytes(out)


def stream(dictionary, data):
    return b"<< %s /Length %d >>\nstream\n" % (dictionary, len(data)) + data + b"\nendstream"


def text_pdf(lines, width, height, size):
    """A PDF with `lines` typeset in Helvetica: the source we rasterise."""
    ops = b"BT /F1 %d Tf 24 %d Td %d TL\n" % (size, height - 24 - size, int(size * 1.3))
    for line in lines:
        ops += b"(" + line.encode("latin-1") + b") '\n"
    ops += b"ET"
    return pdf(
        [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 %d %d] "
            b"/Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>" % (width, height),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
            stream(b"", ops),
        ]
    )


def rasterise(source_pdf, fmt, dpi, tmp):
    """Runs pdftoppm on a one-page PDF and returns the image file's bytes."""
    src = os.path.join(tmp, "src.pdf")
    with open(src, "wb") as f:
        f.write(source_pdf)
    flag = {"pgm": ["-gray"], "png": ["-png", "-gray"], "jpeg": ["-jpeg", "-gray"]}[fmt]
    base = os.path.join(tmp, "page")
    subprocess.run(["pdftoppm", *flag, "-r", str(dpi), "-singlefile", src, base], check=True)
    ext = {"pgm": ".pgm", "png": ".png", "jpeg": ".jpg"}[fmt]
    with open(base + ext, "rb") as f:
        return f.read()


def parse_pgm(data):
    """Returns (width, height, pixels) of a binary PGM (P5, maxval 255)."""
    fields = []
    pos = 0
    while len(fields) < 4:
        while data[pos : pos + 1].isspace():
            pos += 1
        if data[pos : pos + 1] == b"#":
            pos = data.index(b"\n", pos)
            continue
        end = pos
        while not data[end : end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    assert fields[0] == b"P5" and fields[3] == b"255"
    width, height = int(fields[1]), int(fields[2])
    pos += 1
    return width, height, data[pos : pos + width * height]


def scanned_pdf(pgm, dpi, pages):
    """A PDF whose `pages` pages all show the same greyscale picture, no text."""
    width, height, pixels = parse_pgm(pgm)
    w_pt, h_pt = width * 72 / dpi, height * 72 / dpi
    image = stream(
        b"/Type /XObject /Subtype /Image /Width %d /Height %d "
        b"/ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode" % (width, height),
        zlib.compress(pixels, 9),
    )
    content = stream(b"", b"q %.2f 0 0 %.2f 0 0 cm /Im0 Do Q" % (w_pt, h_pt))
    # 1 catalog, 2 pages, 3 image, 4 content, then one object per page.
    kids = b" ".join(b"%d 0 R" % (5 + i) for i in range(pages))
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [%s] /Count %d >>" % (kids, pages),
        image,
        content,
    ]
    for _ in range(pages):
        objects.append(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 %.2f %.2f] "
            b"/Resources << /XObject << /Im0 3 0 R >> >> /Contents 4 0 R >>" % (w_pt, h_pt)
        )
    return pdf(objects)


def password_pdf(source):
    """`source` encrypted so that it opens only with the password "secret"."""
    import io

    import pikepdf

    out = io.BytesIO()
    with pikepdf.open(source) as pdf_file:
        pdf_file.save(out, encryption=pikepdf.Encryption(user="secret", owner="owner", R=6))
    return out.getvalue()


def write(name, data):
    with open(os.path.join(OUT, name), "wb") as f:
        f.write(data)
    print(f"testdata/{name}: {len(data)} bytes")


def main():
    invoice = text_pdf(
        ["Acme Plumbing Ltd", "Invoice for boiler repair", "Total due: 240 pounds"],
        360,
        130,
        20,
    )
    screenshot = text_pdf(
        ["Meeting room booking confirmed", "Kingfisher suite, Thursday"],
        380,
        100,
        20,
    )
    letter = text_pdf(
        ["Annual statement", "Quarterly dividend summary", "Page of a long scan"],
        612,
        792,
        28,
    )
    with tempfile.TemporaryDirectory() as tmp:
        write("scanned.pdf", scanned_pdf(rasterise(invoice, "pgm", 150, tmp), 150, 1))
        write("screenshot.png", rasterise(screenshot, "png", 150, tmp))
        write("screenshot.jpg", rasterise(screenshot, "jpeg", 150, tmp))
        # Many letter-size pages sharing one picture: small on disk, slow to OCR.
        write("oversized-scan.pdf", scanned_pdf(rasterise(letter, "pgm", 200, tmp), 200, 40))
    # Starts like a PDF, but nothing after the header is one.
    write("broken.pdf", b"%PDF-1.7\n" + bytes((i * 37 + 11) % 256 for i in range(2048)))
    write("password.pdf", password_pdf(os.path.join(OUT, "native-text.pdf")))
    return 0


if __name__ == "__main__":
    sys.exit(main())
