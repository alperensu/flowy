import io, sys, os, resvg_py
from PIL import Image, ImageDraw

AMBER = "#E6B980"
DEEP = "#9C6A2C"
INK = "#0E0F13"
LIGHT = "#F5F3EF"

def mark_paths(sw=52, curl=62, color="currentColor"):
    # Wave-crest f. Stem x=196, hook radius 122, inner curl radius `curl`.
    R = 122
    cx_end = 196 + 2 * R          # 440
    x_curl_end = cx_end - 2 * curl
    a = f'stroke="{color}" stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round" fill="none"'
    return (f'<path {a} d="M196 432 V208 A{R} {R} 0 0 1 {cx_end} 208 A{curl} {curl} 0 0 1 {x_curl_end} 208"/>'
            f'<path {a} d="M72 316 H232"/>')

def mark_svg(color, sw=52, curl=62, extra=""):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
            f'{extra}{mark_paths(sw, curl, color)}</svg>')

def render(svg, w, h=None, bg=None):
    data = resvg_py.svg_to_bytes(svg_string=svg, width=w, height=h or w, background=bg)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")

def tile_svg(sw, curl, scale):
    # Dark ink tile with hairline glass edge, mark centred.
    off = 256 - 256 * scale
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
            '<defs><linearGradient id="e" x1="0" y1="0" x2="0" y2="1">'
            '<stop offset="0" stop-color="#FFFFFF" stop-opacity="0.22"/>'
            '<stop offset="0.5" stop-color="#FFFFFF" stop-opacity="0.06"/>'
            '<stop offset="1" stop-color="#FFFFFF" stop-opacity="0.10"/></linearGradient></defs>'
            '<rect x="16" y="16" width="480" height="480" rx="112" fill="#17181E"/>'
            '<rect x="18" y="18" width="476" height="476" rx="110" fill="none" stroke="url(#e)" stroke-width="4"/>'
            f'<g transform="translate({off} {off}) scale({scale})">{mark_paths(sw, curl, AMBER)}</g></svg>')

if __name__ == "__main__":
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    sheet = Image.new("RGB", (1500, 700), "#555")
    y = 10
    for bg in ("#202020", "#F3F3F3"):
        sheet.paste(Image.new("RGB", (1500, 340), bg), (0, y))
        x = 10
        for name, svg in (("tile", tile_svg(52, 62, 0.62)), ("tile-heavy", tile_svg(64, 58, 0.66)),
                          ("bare-amber", mark_svg(AMBER)), ("bare-deep", mark_svg("#B7803F", 60, 58))):
            for sz in (16, 24, 32):
                im = render(svg, sz).resize((sz * 6, sz * 6), Image.NEAREST)
                sheet.paste(im, (x, y + 20), im)
                x += sz * 6 + 8
            x += 20
        y += 350
    sheet.save(f"{out}/icon-test.png")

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

WORD_BOX = (-15, -320, None, 455)   # x, y, w(computed), h

def wordmark_only_svg(color):
    paths, right = word_paths(color)
    w = right + 15
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="-15 -320 {w} 455" width="{w}" height="455">'
            f'{paths}</svg>')

def lockup_svg(word_color, mark_color, pad=0):
    # mark scaled so its visual height (398u) spans ascender->descender (~445u word units)
    ms = 1.04
    paths, right = word_paths(word_color)
    # mark visual box: x 46..466, y 60..458  -> scaled
    mx0, my0 = 46 * ms, 60 * ms
    mw, mh = 420 * ms, 398 * ms
    gap = 130
    wx_off = mw + gap
    # vertical: centre of mark on word optical centre (-300..+115 => -92)
    my_off = -92 - (my0 + mh / 2)
    vb_x = -pad
    vb_y = -320 - pad
    vb_w = wx_off + right + 15 + 2 * pad
    vb_h = 455 + 2 * pad
    body = (f'<g transform="translate({-mx0:.1f} {my_off:.1f}) scale({ms})">{mark_paths(44, 62, mark_color)}</g>'
            f'<g transform="translate({wx_off:.1f} 0)">{paths}</g>')
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb_x:.1f} {vb_y:.1f} {vb_w:.1f} {vb_h:.1f}" '
            f'width="{vb_w:.0f}" height="{vb_h:.0f}">{body}</svg>'), vb_w, vb_h
