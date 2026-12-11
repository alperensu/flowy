import io, sys, os, resvg_py
from PIL import Image, ImageDraw
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from v2 import baked_c, variant, centred, small_sw, SW

def mark_paths(sw=SW, color="currentColor"):
    """Final mark: water line -> up the stem -> open crest (concept v2-c), centred in 512."""
    return baked_c(sw, 0.80, color)

def tile_svg(sw=SW, inner=0.62):
    """App icon: ink tile with a hairline glass edge, mark centred inside."""
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
            '<defs><linearGradient id="e" x1="0" y1="0" x2="0" y2="1">'
            '<stop offset="0" stop-color="#FFFFFF" stop-opacity="0.22"/>'
            '<stop offset="0.5" stop-color="#FFFFFF" stop-opacity="0.06"/>'
            '<stop offset="1" stop-color="#FFFFFF" stop-opacity="0.10"/></linearGradient></defs>'
            '<rect x="16" y="16" width="480" height="480" rx="112" fill="#17181E"/>'
            '<rect x="18" y="18" width="476" height="476" rx="110" fill="none" stroke="url(#e)" stroke-width="4"/>'
            + baked_c(sw, inner, AMBER) + '</svg>')

AMBER = "#E6B980"
DEEP = "#9C6A2C"
INK = "#0E0F13"
LIGHT = "#F5F3EF"

def render(svg, w, h=None, bg=None):
    data = resvg_py.svg_to_bytes(svg_string=svg, width=w, height=h or w, background=bg)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")

# ---------------- wordmark ----------------
# Monoline lowercase built on the mark's rules. Baseline y=0, x-height 180, ascender 300,
# descender 115, stroke 30, round caps/joins. Units are local; lockup scales them.
WS = 30
def word_paths(color="currentColor", sw=WS):
    a = f'stroke="{color}" stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round" fill="none"'
    p = []
    fx = 50
    p.append(f"M{fx} 0 V-230 A70 70 0 0 1 {fx+105} -290.6")          # f: stem + hook (r70, 120 deg)
    p.append(f"M{fx-50} -180 H{fx+60}")                                # f: crossbar at x-height
    lx = fx + 165
    p.append(f"M{lx} -300 V-46 A46 46 0 0 0 {lx+46} 0")               # l: stem flowing out to the right
    ox = lx + 210
    p.append(f"M{ox-90} -90 A90 90 0 1 1 {ox+90} -90 A90 90 0 1 1 {ox-90} -90 Z")  # o
    wx = ox + 152
    p.append(f"M{wx} -180 L{wx+55} 0 L{wx+110} -165 L{wx+165} 0 L{wx+220} -180")   # w
    yx = wx + 268
    p.append(f"M{yx} -180 L{yx+90} 0")                                  # y left arm
    p.append(f"M{yx+180} -180 L{yx+32.5} 115")                          # y right arm + descender
    return "".join(f'<path {a} d="{d}"/>' for d in p), yx + 195          # paths, right edge


def wordmark_only_svg(color):
    paths, right = word_paths(color)
    w = right + 15
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="-15 -320 {w} 455" width="{w}" height="455">'
            f'{paths}</svg>')

def lockup_svg(word_color, mark_color, pad=0):
    paths, right = word_paths(word_color)
    msw = 44                                   # lighter mark stroke in the lockup
    probe = render('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">' + mark_paths(msw, "#000") + '</svg>', 512)
    x0, y0, x1, y1 = probe.getchannel("A").getbbox()
    ms = 440 / (y1 - y0)                       # mark spans ascender (-315) .. descender (+125)
    gap = 130
    wx_off = (x1 - x0) * ms + gap
    my_off = -95 - (y0 + (y1 - y0) / 2) * ms   # optical centre of the word
    vb_x, vb_y = -pad, -330 - pad
    vb_w = wx_off + right + 15 + 2 * pad
    vb_h = 475 + 2 * pad
    body = (f'<g transform="translate({-x0 * ms:.1f} {my_off:.1f}) scale({ms:.4f})">{mark_paths(msw, mark_color)}</g>'
            f'<g transform="translate({wx_off:.1f} 0)">{paths}</g>')
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb_x:.1f} {vb_y:.1f} {vb_w:.1f} {vb_h:.1f}" '
            f'width="{vb_w:.0f}" height="{vb_h:.0f}">{body}</svg>'), vb_w, vb_h
