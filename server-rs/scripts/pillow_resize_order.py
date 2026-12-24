"""Pillow <= 12's resize pass order, on Pillow 13.

Pillow 13 runs the vertical pass of a resize first when the height shrinks by
more than twice what the width does (`horizontal_first` in
`ImagingResampleInner`, Resample.c); Pillow <= 12 ran the horizontal pass
first unless the image was over 100 times taller than wide. The 8-bit path
rounds after every pass, so on the images where the two disagree (tall
portraits, mostly) the result differs by one level on a few percent of the
pixels.

`lrg-imaging`'s `resize_plane` keeps the old order on purpose (see the comment
there), so the goldens it is checked against have to be made with it too.
`install()` makes `Image.resize` split every resize that needs both passes into
two single-pass calls in Pillow 12's order, which is exactly what Pillow 12
computed in one; a single-pass resize is the same in both versions.
Pillow itself stays on 13 for its security fixes: only the order is the old one.

Call `install()` once, before anything resizes, in every script whose output a
Rust test compares against: the golden writers and the export verifiers.
"""

from __future__ import annotations

from PIL import Image

_pillow_resize = Image.Image.resize


def _resize(self, size, resample=None, box=None, reducing_gap=None):
    width, height = (int(v) for v in size)
    left, top, right, bottom = box if box is not None else (0, 0, self.width, self.height)
    horizontal = width != self.width or left != 0 or right != self.width
    vertical = height != self.height or top != 0 or bottom != self.height
    if (
        not (horizontal and vertical)
        # NEAREST has no passes. "1" and "P" always resize with it; "LA" and
        # "RGBA" are premultiplied by Pillow and passed back in here.
        or resample == Image.Resampling.NEAREST
        or self.mode in ("1", "P", "LA", "RGBA")
    ):
        return _pillow_resize(self, size, resample, box, reducing_gap)
    if reducing_gap is not None:
        # Pillow reduces first and resizes the rest; nothing here uses it, so
        # it is refused rather than run in the new order without a word.
        raise NotImplementedError("pillow_resize_order: reducing_gap is not supported")
    if self.height > self.width * 100 and height < self.height:
        # Pillow 12's one exception, in its `Image.resize`: an image over 100
        # times taller than wide that loses height went vertical first.
        tall = _pillow_resize(self, (self.width, height), resample, (0, top, self.width, bottom))
        return _pillow_resize(tall, (width, height), resample, (left, 0, right, height))
    wide = _pillow_resize(self, (width, self.height), resample, (left, 0, right, self.height))
    return _pillow_resize(wide, (width, height), resample, (0, top, width, bottom))


def install() -> None:
    """Route `Image.resize` through the horizontal-first split. Idempotent."""
    Image.Image.resize = _resize
