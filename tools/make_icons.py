"""Renders the Lanes mark into the app icons. Run: python3 tools/make_icons.py

Same mark as `paint_logo` in crates/lanes/src/ui/widgets.rs: three bars of different heights,
the last one signal orange, on a near-black square tile.
Outputs (crates/lanes/assets/): lanes.ico (16-256 px), icon-64.rgba (raw RGBA for window/tray),
logo-512.png (docs, the Mac app icon).
"""
from pathlib import Path
from PIL import Image, ImageDraw

BG = (0x0E, 0x0F, 0x10, 255)
TEXT = (0xE8, 0xE6, 0xE1, 255)
ACCENT = (0xFF, 0x7A, 0x1A, 255)
# (x, top) in a unit box, bars 0.18 wide reaching the bottom; inside a margin of the tile.
BARS = [(0.04, 0.14, TEXT), (0.41, 0.0, TEXT), (0.78, 0.26, ACCENT)]
OUT = Path(__file__).resolve().parent.parent / "crates" / "lanes" / "assets"


def render(size, ss=4):
    s = size * ss
    img = Image.new("RGBA", (s, s), BG)
    d = ImageDraw.Draw(img)
    # The mark fills the middle 62% of the tile (a bit more at tray sizes, where it must read).
    frac = 0.62 if size >= 48 else 0.74
    box = s * frac
    o = (s - box) / 2
    for x, top, color in BARS:
        d.rectangle([o + x * box, o + top * box, o + (x + 0.18) * box, o + box], fill=color)
    return img.resize((size, size), Image.LANCZOS)


def main():
    big = render(256)
    big.save(OUT / "lanes.ico", sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (128, 128), (256, 256)])
    (OUT / "icon-64.rgba").write_bytes(render(64).tobytes())
    render(512).save(OUT / "logo-512.png")


if __name__ == "__main__":
    main()
