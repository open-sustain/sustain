#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 AnnoyingTechnology
"""Turns a window screenshot into a fullscreen one, for the laptop mockups.

A GNOME window capture carries a transparent margin holding the window's
shadow, and rounded corners. This keeps the window alone, cropped to its
fully opaque pixels, and squares its corners: in each corner, a pixel that
is not opaque, or not the colour of the window's chrome there, takes the
colour its row has just past the corner. The chrome must be a flat colour
along each row in the corners (a header bar and a status bar are); the
script stops rather than guess when the capture does not look like that.

Usage: fullscreen-shot.py <window-shot.png> <fullscreen-shot.png>
"""

import sys

from PIL import Image

# Larger than the rounded corners of a GNOME window at 2x scale (about
# 18 px), and small enough to stay inside the chrome.
CORNER = 24
# A pixel this close to its row's chrome colour, per channel, is chrome.
TOLERANCE = 8


def fullscreen(shot: Image.Image) -> Image.Image:
    shot = shot.convert("RGBA")
    opaque = shot.getchannel("A").point(lambda alpha: 255 if alpha == 255 else 0)
    box = opaque.getbbox()
    if box is None:
        sys.exit("the screenshot has no opaque pixel")
    window = shot.crop(box)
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
            chrome = pixels[corner_x + step_x * CORNER, y]
            for column in range(CORNER):
                x = corner_x + step_x * column
                pixel = pixels[x, y]
                is_chrome = pixel[3] == 255 and all(
                    abs(channel - reference) <= TOLERANCE
                    for channel, reference in zip(pixel[:3], chrome[:3])
                )
                if not is_chrome:
                    if column + row >= CORNER:
                        sys.exit(f"the corner at ({x}, {y}) is not flat chrome")
                    pixels[x, y] = chrome

    return window.convert("RGB")


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    fullscreen(Image.open(sys.argv[1])).save(sys.argv[2], optimize=True)


if __name__ == "__main__":
    main()
