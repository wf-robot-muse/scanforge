#!/usr/bin/env python3
"""Generate ScanForge logo/icon assets (design A3c-4).

Geometry (viewBox 0 0 64 64): bold S, baseline y=54, font-size 60, centered
x=32, filled with horizontal gradient bands light-to-dark top-to-bottom and
dark facet lines clipped to the letterform.

The S is converted to a vector outline (fontTools) so the SVGs render
identically with no font installed. Arial Black is not available on the
build VM, so the outline comes from Noto Sans Black (true 900 weight),
stretched x1.2 horizontally to match Arial Black's wider proportions.

Variants:
  standalone - transparent background, S only (in-app / README)
  tile       - S on a rounded slate #1f2937 tile (exe ICO / AppImage /
               ICNS / favicon only)

Run from the repo root:  python3 assets/generate-logo-assets.py
Requires: Pillow, fontTools, Noto Sans Black.
"""
import io
import struct
from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
FONT = "/usr/share/fonts/truetype/noto/NotoSans-Black.ttf"
XSCALE = 1.2                      # Noto Black -> Arial Black width
SLATE = "#1f2937"
BANDS = [(4, 15, "#ffedd5"), (15, 25, "#fed7aa"), (25, 35, "#fdba74"),
         (35, 45, "#fb923c"), (45, 55, "#ea580c"), (55, 64, "#c2410c")]
FACETS = [(7, 4, 30, 64), (28, 4, 51, 64), (49, 4, 64, 42),
          (5, 31, 59, 5), (5, 54, 59, 28)]


def s_outline():
    """Return (svg path data in font units, advance width, units-per-em)."""
    font = TTFont(FONT)
    glyph_set = font.getGlyphSet()
    pen = SVGPathPen(glyph_set)
    glyph_set["S"].draw(pen)
    return pen.getCommands(), glyph_set["S"].width, font["head"].unitsPerEm


def svg(tile: bool) -> str:
    path, advance, upem = s_outline()
    s = 60 / upem                 # font-size 60 in a 64-unit viewBox
    transform = (f"translate(32 54) scale({s * XSCALE:.6f} {-s:.6f}) "
                 f"translate({-advance / 2:.1f} 0)")
    bands = "".join(
        f'<rect y="{y0}" width="64" height="{y1 - y0}" fill="{c}"/>'
        for y0, y1, c in BANDS)
    facets = "".join(f"M{x0} {y0}L{x1} {y1}" for x0, y0, x1, y1 in FACETS)
    tile_rect = (f'<rect width="64" height="64" rx="14" fill="{SLATE}"/>'
                 if tile else "")
    kind = "tile (rounded slate, for exe/AppImage/ICNS/favicon)" if tile \
        else "standalone S, transparent (in-app/README)"
    return f"""<!-- ScanForge logo A3c-4: {kind}.
     S outline extracted from Noto Sans Black 900, x{XSCALE} wide to match
     Arial Black proportions; font-independent. Regenerate with
     assets/generate-logo-assets.py. -->
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
<defs><clipPath id="s"><path transform="{transform}" d="{path}"/></clipPath></defs>
{tile_rect}
<g clip-path="url(#s)">
{bands}
<g stroke="{SLATE}" stroke-width="1.4"><path d="{facets}" fill="none"/></g>
</g></svg>
"""


def render_master(tile: bool, size: int = 2048) -> Image.Image:
    """Render at `size` px (supersampled geometry, downscaled by callers)."""
    k = size / 64
    mask = Image.new("L", (size, size), 0)
    draw = ImageDraw.Draw(mask)
    font = ImageFont.truetype(FONT, int(60 * k))
    draw.text((32 * k, 54 * k), "S", font=font, fill=255, anchor="ms")
    stretched = mask.resize((int(size * XSCALE), size), Image.LANCZOS)
    mask = Image.new("L", (size, size), 0)
    mask.paste(stretched, ((size - stretched.width) // 2, 0))

    img = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    if tile:
        ImageDraw.Draw(img).rounded_rectangle(
            [0, 0, size - 1, size - 1], radius=14 * k, fill=SLATE)
    fill = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    fd = ImageDraw.Draw(fill)
    for y0, y1, c in BANDS:
        fd.rectangle([0, y0 * k, size, y1 * k], fill=c)
    for x0, y0, x1, y1 in FACETS:
        fd.line([x0 * k, y0 * k, x1 * k, y1 * k], fill=SLATE,
                width=max(1, round(1.4 * k)))
    img.paste(fill, (0, 0), mask)
    return img


def quantized(img: Image.Image, size: int) -> Image.Image:
    # 8 flat colours + anti-aliasing: 256-colour palette is visually
    # lossless here and ~5x smaller than truecolour PNG.
    return img.resize((size, size), Image.LANCZOS).quantize(
        colors=256, method=Image.FASTOCTREE)


def png_bytes(img: Image.Image, size: int) -> bytes:
    buf = io.BytesIO()
    quantized(img, size).save(buf, "PNG", optimize=True)
    return buf.getvalue()


def write_ico(master: Image.Image, dest: Path, sizes) -> None:
    blobs = [(px, png_bytes(master, px)) for px, _ in sizes]
    header = struct.pack("<HHH", 0, 1, len(blobs))
    offset = len(header) + 16 * len(blobs)
    entries = b""
    for px, blob in blobs:
        entries += struct.pack(
            "<BBBBHHII", px % 256, px % 256, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    dest.write_bytes(header + entries + b"".join(b for _, b in blobs))


def write_icns(master: Image.Image, dest: Path) -> None:
    # Same entry types as the previous icon.icns (PNG-compressed).
    entries = [(b"ic07", 128), (b"ic08", 256), (b"ic09", 512),
               (b"ic10", 1024), (b"ic11", 32), (b"ic12", 64),
               (b"ic13", 256), (b"ic14", 512)]
    blobs = [(typ, png_bytes(master, px)) for typ, px in entries]
    toc = b"".join(typ + struct.pack(">I", len(blob) + 8)
                   for typ, blob in blobs)
    body = b"TOC " + struct.pack(">I", len(toc) + 8) + toc
    body += b"".join(typ + struct.pack(">I", len(blob) + 8) + blob
                     for typ, blob in blobs)
    dest.write_bytes(b"icns" + struct.pack(">I", len(body) + 8) + body)


def main() -> None:
    standalone = render_master(tile=False)
    tile = render_master(tile=True)

    def save(img, rel, size):
        path = ROOT / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        quantized(img, size).save(path, optimize=True)
        print(f"{rel}  {size}x{size}")

    (ROOT / "assets/logo.svg").write_text(svg(tile=False))
    print("assets/logo.svg  standalone")
    (ROOT / "assets/logo-tile.svg").write_text(svg(tile=True))
    print("assets/logo-tile.svg  tile")
    (ROOT / "web/favicon.svg").write_text(svg(tile=True))
    print("web/favicon.svg  tile")

    save(standalone, "assets/logo-1024.png", 1024)
    save(tile, "assets/logo-tile-1024.png", 1024)
    save(standalone, "gui/logo.png", 256)
    save(standalone, "web/logo.png", 256)
    save(tile, "web/favicon.png", 64)
    save(tile, "src-tauri/icons/32x32.png", 32)
    save(tile, "src-tauri/icons/128x128.png", 128)
    save(tile, "src-tauri/icons/128x128@2x.png", 256)
    save(tile, "src-tauri/icons/icon.png", 512)

    ico_sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64),
                 (128, 128), (256, 256)]
    write_ico(tile, ROOT / "src-tauri/icons/icon.ico", ico_sizes)
    print("src-tauri/icons/icon.ico", ico_sizes)
    write_icns(tile, ROOT / "src-tauri/icons/icon.icns")
    print("src-tauri/icons/icon.icns  ic07-ic14")


if __name__ == "__main__":
    main()
