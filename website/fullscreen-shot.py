#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 AnnoyingTechnology
"""Turns a window screenshot into a fullscreen one, for the laptop mockups.

A GNOME window capture carries a transparent margin holding the window's
shadow, and rounded corners. This keeps the window alone, cropped to the
rows and columns that are mostly opaque (an edge that falls between two
pixels is left out), and squares its corners: in each corner row, the
pixels outside the rounded edge take the colour of the row's first opaque
pixel. That holds whether the corner shows chrome (a header bar) or
content running to the window's edge (a hidden status bar). The script
stops when the capture does not look like a window.

Usage: fullscreen-shot.py <window-shot.png> <fullscreen-shot.png>
"""

import sys

from PIL import Image

# Larger than the rounded corners of a GNOME window at 2x scale (about
# 30 px).
CORNER = 40


def mostly_opaque(averages: bytes) -> list[int]:
    """The indices whose share of opaque pixels is over half."""
    return [index for index, average in enumerate(averages) if average > 127]


def fullscreen(shot: Image.Image) -> Image.Image:
    shot = shot.convert("RGBA")
    opaque = shot.getchannel("A").point(lambda alpha: 255 if alpha == 255 else 0)
    rows = mostly_opaque(opaque.resize((1, opaque.height), Image.Resampling.BOX).tobytes())
    columns = mostly_opaque(opaque.resize((opaque.width, 1), Image.Resampling.BOX).tobytes())
    if not rows or not columns:
        sys.exit("the screenshot has no opaque window")
    window = shot.crop((columns[0], rows[0], columns[-1] + 1, rows[-1] + 1))
    width, height = window.size
    pixels = window.load()

    for y in range(CORNER, height - CORNER):
        for x in (0, width - 1):
            if pixels[x, y][3] != 255:
                sys.exit(f"the window's side is not opaque at ({x}, {y}): not a window capture")

    for corner_x, corner_y, step_x, step_y in (
        (0, 0, 1, 1),
        (width - 1, 0, -1, 1),
        (0, height - 1, 1, -1),
        (width - 1, height - 1, -1, -1),
    ):
        for row in range(CORNER):
            y = corner_y + step_y * row
            edge = next(
                (column for column in range(CORNER) if pixels[corner_x + step_x * column, y][3] == 255),
                None,
            )
            if edge is None:
                sys.exit(f"the corner at row {y} is rounder than {CORNER} px: not a window capture")
            colour = pixels[corner_x + step_x * edge, y]
            for column in range(edge):
                pixels[corner_x + step_x * column, y] = colour

    return window.convert("RGB")


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    fullscreen(Image.open(sys.argv[1])).save(sys.argv[2], optimize=True)


if __name__ == "__main__":
    main()
