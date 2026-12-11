"""Kelime işareti yardımcıları: OFL değişken fontu örnekle, 'flowy' harflerini SVG yoluna çevir."""
import os
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen

FONT_DIR = os.environ.get("FLOWY_FONT_DIR", os.path.join(os.path.dirname(__file__), "fonts"))
_cache = {}

def font(name, **axes):
    key = (name, tuple(sorted(axes.items())))
    if key not in _cache:
        f = TTFont(os.path.join(FONT_DIR, name))
        if "fvar" in f:
            f = instantiateVariableFont(f, axes)
        _cache[key] = f
    return _cache[key]

def glyphs(text, name, tracking=0, kern=None, **axes):
    """Her harf için (d, x, adv) döndürür. Birim: font birimi, y yukarı -> SVG için çevrilmiş (y aşağı), taban 0."""
    f = font(name, **axes)
    cmap = f.getBestCmap(); gs = f.getGlyphSet(); hmtx = f["hmtx"]
    out = []; x = 0
    for i, ch in enumerate(text):
        g = cmap[ord(ch)]
        pen = SVGPathPen(gs)
        tp = TransformPen(pen, (1, 0, 0, -1, x, 0))
        gs[g].draw(tp)
        adv = hmtx[g][0]
        out.append((pen.getCommands(), x, adv, ch))
        x += adv + tracking
        if kern and i + 1 < len(text):
            x += kern.get(text[i:i + 2], 0)
    upm = f["head"].unitsPerEm
    os2 = f["OS/2"]
    return out, x - tracking, upm, getattr(os2, "sxHeight", 0), getattr(os2, "sCapHeight", 0)


class Wordmark:
    """'flowy' kelime işareti: OFL fonttan (Unbounded, SemiBold) dışa çevrilmiş yollar.

    Özel düzenleme: sıkı aralık ve "wy" bağı. w'nin son kolu ile y'nin ilk kolu tepede birleşir,
    böylece \\/\\/\\/ biçiminde kesintisiz bir dalga (salınım) oluşur.
    """

    def __init__(self, fontfile="Unbounded.ttf", tracking=-18, kern=None, **axes):
        kern = {"wy": -170, "fl": -10, "lo": -6} if kern is None else kern
        gl, w, upm, xh, cap = glyphs("flowy", fontfile, tracking, kern, **axes)
        self.gl, self.w, self.xh = gl, w, xh

    def paths(self, color):
        parts = "".join(f'<path d="{d}"/>' for d, *_ in self.gl)
        return f'<g fill="{color}">{parts}</g>', self.w, self.xh, 0
