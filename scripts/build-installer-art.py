#!/usr/bin/env python3
"""Build the Windows installer artwork in src-tauri/installer/.

Run from anywhere:  python3 scripts/build-installer-art.py
Needs Pillow, fonttools and brotli (the last two to read the website's woff2 font).

Sizes:
- NSIS header and sidebar are drawn at twice their nominal size (150x57, 164x314).
  Modern UI loads both with /RESIZETOFIT, so Windows scales them to the control,
  which grows with the display scale. A 2x source stays sharp up to 200 %.
- The WiX bitmaps are exactly 493x58 and 493x312, the sizes WixUI documents.
"""

import io
import struct
import sys
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

try:
    import brotli  # noqa: F401  (fontTools needs it for woff2)
    from fontTools.ttLib import TTFont
except ImportError:
    sys.exit("build-installer-art.py needs fonttools and brotli: pip install fonttools brotli")

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "src-tauri" / "installer"
# The tracked 512 px render of app-icon.png (the 1024 px master is not in git).
ICON = ROOT / "src-tauri" / "icons" / "icon.png"
FONT = ROOT / "website" / "src" / "fonts" / "inter-latin-wght-normal.woff2"

WHITE = (255, 255, 255)
NAVY = (28, 41, 69)
ORANGE = (244, 106, 28)
TEXT = (255, 255, 255)
MUTED = (178, 189, 212)

ICO_SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)


def load_font_bytes():
    font = TTFont(FONT)
    font.flavor = None
    buf = io.BytesIO()
    font.save(buf)
    return buf.getvalue()


def font(data, size, weight):
    f = ImageFont.truetype(io.BytesIO(data), size)
    f.set_variation_by_axes([weight])
    return f


def cropped_icon():
    """The icon without its transparent margin, on a square canvas."""
    im = Image.open(ICON).convert("RGBA")
    im = im.crop(im.getchannel("A").getbbox())
    side = max(im.size)
    square = Image.new("RGBA", (side, side))
    square.paste(im, ((side - im.width) // 2, (side - im.height) // 2))
    return square


def paste_icon(canvas, icon, x, y, size):
    small = icon.resize((size, size), Image.LANCZOS)
    canvas.paste(small, (x, y), small)


def paste_shadow(canvas, icon, x, y, size, scale):
    """A short soft shadow, so the dark notebook stands off the navy."""
    pad = 14 * scale
    alpha = Image.new("L", (size + 2 * pad, size + 2 * pad))
    alpha.paste(icon.resize((size, size), Image.LANCZOS).getchannel("A"), (pad, pad))
    alpha = alpha.filter(ImageFilter.GaussianBlur(5 * scale)).point(lambda a: a * 55 // 100)
    canvas.paste((6, 10, 22), (x - pad, y - pad + 5 * scale), alpha)


def panel(icon, font_data, width, height, scale):
    """The navy brand panel; width and height are in 1x pixels."""
    s = scale
    im = Image.new("RGB", (width * s, height * s), NAVY)
    draw = ImageDraw.Draw(im)
    centre = width * s // 2

    size = 88 * s
    x, y = centre - size // 2, 58 * s
    paste_shadow(im, icon, x, y, size, s)
    paste_icon(im, icon, x, y, size)

    draw.text((centre, 180 * s), "NoteDeck", font=font(font_data, 25 * s, 650), fill=TEXT, anchor="ms")
    draw.rectangle((centre - 14 * s, 194 * s, centre + 14 * s - 1, 196 * s - 1), fill=ORANGE)
    tagline = font(font_data, 12 * s, 400)
    for i, line in enumerate(("Your notes,", "in your own folders")):
        draw.text((centre, (218 + 18 * i) * s), line, font=tagline, fill=MUTED, anchor="ms")
    return im


def header(icon):
    """NSIS header: white like the MUI header, the icon at the right."""
    s = 2
    im = Image.new("RGB", (150 * s, 57 * s), WHITE)
    size = 40 * s
    paste_icon(im, icon, 150 * s - size - 11 * s, (57 * s - size) // 2, size)
    return im


def wix_banner(icon):
    im = Image.new("RGB", (493, 58), WHITE)
    paste_icon(im, icon, 493 - 42 - 12, 8, 42)
    return im


def wix_dialog(icon, font_data):
    im = Image.new("RGB", (493, 312), WHITE)
    im.paste(panel(icon, font_data, 164, 312, 1), (0, 0))
    return im


def bold_ribbon(icon):
    """For the tiny sizes: the bookmark enlarged, so it is more than a fleck."""
    r, g, b, a = icon.split()
    orange = ImageChops.multiply(
        r.point(lambda v: 255 if v > 170 else 0),
        b.point(lambda v: 255 if v < 110 else 0),
    )
    orange = ImageChops.multiply(orange, a)
    left, top, right, bottom = orange.getbbox()
    ribbon = icon.crop((left, top, right, bottom))
    ribbon.putalpha(orange.crop((left, top, right, bottom)))
    ribbon = ribbon.resize((ribbon.width * 3 // 2, ribbon.height * 3 // 2), Image.LANCZOS)
    out = icon.copy()
    out.alpha_composite(ribbon, ((left + right - ribbon.width) // 2, top))
    return out


def icon_frame(icon, size):
    if size <= 24:
        icon = bold_ribbon(icon)
    frame = icon.resize((size, size), Image.LANCZOS)
    if size <= 48:
        # Sharpen the colours only; sharpening alpha would roughen the outline.
        alpha = frame.getchannel("A")
        amount = 110 if size <= 24 else 60
        frame = frame.convert("RGB")
        if size <= 24:
            # Lift the dark cover a little so it also reads on a dark taskbar.
            frame = frame.point([round(255 * (v / 255) ** 0.85) for v in range(256)] * 3)
        frame = frame.filter(ImageFilter.UnsharpMask(0.6, amount, 0))
        frame.putalpha(alpha)
    return frame


def dib(frame):
    """A 32-bit icon bitmap: BGRA bottom-up, followed by the 1-bit AND mask."""
    w, h = frame.size
    head = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    pixels = frame.transpose(Image.FLIP_TOP_BOTTOM).tobytes("raw", "BGRA")
    mask = frame.getchannel("A").point(lambda a: 255 if a == 0 else 0).convert("1")
    stride = (w + 31) // 32 * 4
    packed = mask.transpose(Image.FLIP_TOP_BOTTOM).tobytes()
    row = (w + 7) // 8
    rows = b"".join(packed[i * row:(i + 1) * row].ljust(stride, b"\0") for i in range(h))
    return head + pixels + rows


def png(frame):
    buf = io.BytesIO()
    frame.save(buf, "PNG", optimize=True)
    return buf.getvalue()


def write_ico(path, icon):
    images = [(s, png(icon_frame(icon, s)) if s == 256 else dib(icon_frame(icon, s))) for s in ICO_SIZES]
    out = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    for size, data in images:
        out += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    path.write_bytes(out + b"".join(data for _, data in images))


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    icon = cropped_icon()
    font_data = load_font_bytes()
    bitmaps = {
        "nsis-header.bmp": header(icon),
        "nsis-sidebar.bmp": panel(icon, font_data, 164, 314, 2),
        "wix-banner.bmp": wix_banner(icon),
        "wix-dialog.bmp": wix_dialog(icon, font_data),
    }
    for name, im in bitmaps.items():
        im.save(OUT / name, "BMP")
    write_ico(OUT / "installer.ico", icon)
    for name in [*bitmaps, "installer.ico"]:
        print(f"{OUT / name}  {(OUT / name).stat().st_size} bytes")


if __name__ == "__main__":
    main()
