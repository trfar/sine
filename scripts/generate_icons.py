#!/usr/bin/env python3
"""Regenerate Sine PWA icons from static/icons/icon.svg.

The SVG is the single source of truth: a white skip-back glyph (square +
left-pointing triangle) on a full-bleed black square, rasterized with
rsvg-convert.

Outputs: icon-180.png (apple-touch-icon), icon-192.png, icon-512.png,
icon-512-maskable.png.

The glyph fits inside the maskable adaptive safe zone (central 80%), and
the background is full-bleed, so the maskable variant is the plain
full-size raster.
"""
import os
import shutil
import subprocess
import sys

ICONS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "static", "icons")
SVG = os.path.join(ICONS, "icon.svg")


def main():
    if not os.path.exists(SVG):
        sys.exit(f"missing {SVG}")
    for size in (180, 192, 512):
        out = os.path.join(ICONS, f"icon-{size}.png")
        subprocess.run(
            ["rsvg-convert", "-w", str(size), "-h", str(size), "-o", out, SVG],
            check=True,
        )
        print(f"wrote {out}")
    shutil.copyfile(
        os.path.join(ICONS, "icon-512.png"),
        os.path.join(ICONS, "icon-512-maskable.png"),
    )
    print("wrote icon-512-maskable.png (copy of icon-512.png)")


if __name__ == "__main__":
    main()