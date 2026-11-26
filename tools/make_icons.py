"""Renders the Lanes mark into the app icons. Run: python3 tools/make_icons.py

Same geometry as `paint_logo` in crates/lanes/src/ui/widgets.rs: three lanes receding to a
vanishing point (a road ahead), violet -> cyan, here on a dark rounded tile.
Outputs (crates/lanes/assets/): lanes.ico (16-256 px), icon-64.rgba (raw RGBA for window/tray),
logo-512.png (docs).
"""
from pathlib import Path
from PIL import Image, ImageDraw

ACCENT = (0x7C, 0x5C, 0xFF)
ACCENT_2 = (0x22, 0xD3, 0xEE)
TILE_TOP = (0x1A, 0x21, 0x30)
TILE_BOTTOM = (0x0B, 0x0E, 0x14)
# (bottom x0, x1), (top x0, x1) in a unit box; bottom y 0.92, top y 0.08
LANES = [((0.04, 0.30), (0.33, 0.41)), ((0.37, 0.63), (0.455, 0.545)), ((0.70, 0.96), (0.59, 0.67))]
BOTTOM, TOP = 0.92, 0.08
OUT = Path(__file__).resolve().parent.parent / "crates" / "lanes" / "assets"


def mix(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def render(size, ss=4):
    s = size * ss
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    # tile with vertical gradient
    tile = Image.new("RGBA", (s, s))
    td = ImageDraw.Draw(tile)
    for y in range(s):
        td.line([(0, y), (s, y)], fill=mix(TILE_TOP, TILE_BOTTOM, y / s) + (255,))
    mask = Image.new("L", (s, s), 0)
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, s - 1, s - 1], radius=int(s * 0.22), fill=255)
    img.paste(tile, (0, 0), mask)

    # three lanes receding to a vanishing point, inset to 66% of the tile
    inset, box = s * 0.17, s * 0.66
    for (bx0, bx1), (tx0, tx1) in LANES:
        steps = 96
        for i in range(steps):  # horizontal slices for the gradient
            t0, t1 = i / steps, (i + 1) / steps
            y0 = BOTTOM - (BOTTOM - TOP) * t0
            y1 = BOTTOM - (BOTTOM - TOP) * t1
            l0, r0 = bx0 + (tx0 - bx0) * t0, bx1 + (tx1 - bx1) * t0
            l1, r1 = bx0 + (tx0 - bx0) * t1, bx1 + (tx1 - bx1) * t1
            pts = [(inset + px * box, inset + py * box) for px, py in [(l0, y0), (r0, y0), (r1, y1), (l1, y1)]]
            ImageDraw.Draw(img).polygon(pts, fill=mix(ACCENT, ACCENT_2, (t0 + t1) / 2) + (255,))
    return img.resize((size, size), Image.LANCZOS)


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    big = render(256)
    big.save(OUT / "lanes.ico", sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (128, 128), (256, 256)])
    (OUT / "icon-64.rgba").write_bytes(render(64).tobytes())
    render(512).save(OUT / "logo-512.png")
    print("wrote", OUT)


if __name__ == "__main__":
    main()
