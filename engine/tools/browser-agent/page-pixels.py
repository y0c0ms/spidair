#!/usr/bin/env python3
"""page-pixels.py: does the terminal show exactly the page's pixels, with nothing over or under them?

  page-pixels.py SCREENSHOT PAGE  PAGE is a picture of the hidden display taken at the same time

Finds the page in the screenshot and compares every pixel. Names the first and the last cell rows on their own: text left in the
cells shows there first. Exit 1 when a pixel differs by more than 4 levels (a terminal rounds colours by 1 or 2).
Needs numpy and Pillow."""
import argparse
import sys

import numpy as np
from PIL import Image

ROW = 21  # about one cell row, in pixels


def load(path):
    return np.asarray(Image.open(path).convert("RGB")).astype(int)


def find(shot, page):
    """Where the page's top left corner is in the screenshot: the place where a sparse set of its pixels fits best."""
    height, width, _ = page.shape
    ys, xs = np.arange(3, height, 37), np.arange(3, width, 41)
    want = page[np.ix_(ys, xs)]
    best = (float("inf"), 0, 0)
    for top in range(shot.shape[0] - height + 1):
        for left in range(shot.shape[1] - width + 1):
            wrong = np.abs(shot[np.ix_(ys + top, xs + left)] - want).mean()
            best = min(best, (wrong, top, left))
    return best[1:]


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("screenshot")
    args.add_argument("page")
    args = args.parse_args()
    shot, page = load(args.screenshot), load(args.page)
    if any(s < p for s, p in zip(shot.shape, page.shape)):
        sys.exit(f"the screenshot {shot.shape[1::-1]} is smaller than the page {page.shape[1::-1]}")
    top, left = find(shot, page)
    height, width, _ = page.shape
    wrong = np.abs(shot[top : top + height, left : left + width] - page).max(axis=2) > 4
    parts = {"first row": wrong[:ROW], "last row": wrong[-ROW:], "whole page": wrong}
    counts = {name: int(part.sum()) for name, part in parts.items()}
    print(f"{width}x{height} at {left},{top}: pixels that are not the page's: " + ", ".join(f"{n} {c}" for n, c in counts.items()))
    sys.exit(1 if wrong.any() else 0)


if __name__ == "__main__":
    main()
