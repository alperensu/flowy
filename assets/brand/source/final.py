import io, resvg_py
from PIL import Image
from mark import BG, REGULAR, SMALL, centred, color_mark

INK, WHITE = "#0E0F13", "#F2F1EE"
LIGHT = "#F5F3EF"
HEAD = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'


def render(svg, w, h=None, bg=None):
    data = resvg_py.svg_to_bytes(svg_string=svg, width=w, height=h or w, background=bg)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")


def color_svg(variant=REGULAR, light=False):
    defs, body = color_mark(variant, light=light)
    return f"{HEAD}<defs>{defs}</defs>{body}</svg>"


BG_DEF = ('<linearGradient id="zemin" x1="0" y1="0" x2="0" y2="1">'
          f'<stop offset="0" stop-color="{BG[0]}"/><stop offset="1" stop-color="{BG[1]}"/></linearGradient>')


def icon_svg(size):
    """Uygulama ikonu: gün batımı karosu, saç teli kenar, ortada işaret."""
    small = size <= 32
    # 24 px ve altında 16 birimlik pay piksele oturmaz ve kenarı bulandırır: karo tuvali doldurur.
    m = 0 if size <= 24 else 16
    rx = 128 - m
    defs, body = color_mark(SMALL if small else REGULAR, *centred(0.95 if not m else 0.92 if small else 0.82))
    return (f'{HEAD}<defs>{BG_DEF}<linearGradient id="kenar" x1="0" y1="0" x2="0" y2="1">'
            '<stop offset="0" stop-color="#fff" stop-opacity=".22"/>'
            f'<stop offset=".5" stop-color="#fff" stop-opacity=".05"/></linearGradient>{defs}</defs>'
            f'<rect x="{m}" y="{m}" width="{512 - 2 * m}" height="{512 - 2 * m}" rx="{rx}" fill="url(#zemin)"/>'
            f'<rect x="{m + 2}" y="{m + 2}" width="{508 - 2 * m}" height="{508 - 2 * m}" rx="{rx - 2}" fill="none" stroke="url(#kenar)" stroke-width="4"/>'
            f'{body}</svg>')


# ---------------- kelime işareti ----------------
# Tek kalınlıkta küçük harfler: taban çizgisi 0, x-yüksekliği 180, çıkıntı 300, iniş 115,
# çizgi 30, yuvarlak uç. Birimler yereldir, kilit ölçekler.
WS = 30


def word_paths(color="currentColor", sw=WS):
    a = f'stroke="{color}" stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round" fill="none"'
    fx = 50
    lx = fx + 165
    ox = lx + 210
    wx = ox + 152
    yx = wx + 268
    p = [
        f"M{fx} 0 V-230 A70 70 0 0 1 {fx + 105} -290.6",                                # f: gövde ve kanca
        f"M{fx - 50} -180 H{fx + 60}",                                                  # f: yatay çizgi
        f"M{lx} -300 V-46 A46 46 0 0 0 {lx + 46} 0",                                    # l
        f"M{ox - 90} -90 A90 90 0 1 1 {ox + 90} -90 A90 90 0 1 1 {ox - 90} -90 Z",      # o
        f"M{wx} -180 L{wx + 55} 0 L{wx + 110} -165 L{wx + 165} 0 L{wx + 220} -180",     # w
        f"M{yx} -180 L{yx + 90} 0",                                                     # y: sol kol
        f"M{yx + 180} -180 L{yx + 32.5} 115",                                           # y: sağ kol ve iniş
    ]
    return "".join(f'<path {a} d="{d}"/>' for d in p), yx + 180


# Kilit: işaret 520 birim genişlikte ve kelimenin çıkıntı–iniş aralığının ortasında.
PAD, MARK_W, GAP = 24, 520, 105
WORD_X = MARK_W + GAP
_, _RIGHT = word_paths()
LOCKUP_W = WORD_X + _RIGHT + WS / 2 + 2 * PAD
LOCKUP_H = 475 + 2 * PAD
LOCKUP_HEAD = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{-PAD} {-330 - PAD} {LOCKUP_W:g} {LOCKUP_H}" '
               f'width="{LOCKUP_W:g}" height="{LOCKUP_H}">')


def lockup_placement():
    k = MARK_W / (2 * (176 + 48))
    return k, -(256 - 176 - 48) * k, -92.5 - 256 * k


def lockup_word(color):
    return f'<g transform="translate({WORD_X} 0)">{word_paths(color)[0]}</g>'
