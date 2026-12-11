import io, math, os, sys, resvg_py
from PIL import Image, ImageDraw, ImageFont

AMBER, DEEP, INK, LIGHT = "#E6B980", "#9C6A2C", "#0E0F13", "#F5F3EF"

def render(svg, w, h=None, bg=None):
    data = resvg_py.svg_to_bytes(svg_string=svg, width=w, height=h or w, background=bg)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")

def f(v):
    return f"{v:.1f}".rstrip("0").rstrip(".")

def crest(sx, top_y, R, r, deg):
    """stem top (sx, top_y) -> semicircle R -> curl r for `deg` degrees (clockwise from rightmost point)."""
    rx = sx + 2 * R
    cx = rx - r
    t = math.radians(deg)
    ex, ey = cx + r * math.cos(t), top_y + r * math.sin(t)
    large = 1 if deg > 180 else 0
    return f"A{R} {R} 0 0 1 {f(rx)} {top_y} A{r} {r} 0 {large} 1 {f(ex)} {f(ey)}"

def taper(x1, x2, y, r1, r2):
    """filled tapered bar, round ends: radius r1 at x1, r2 at x2"""
    d = x2 - x1
    a = math.asin((r1 - r2) / d)
    c, s = math.cos(a), math.sin(a)
    # tangent points (top/bottom) on each circle
    p1t = (x1 + r1 * s, y - r1 * c); p1b = (x1 + r1 * s, y + r1 * c)
    p2t = (x2 + r2 * s, y - r2 * c); p2b = (x2 + r2 * s, y + r2 * c)
    return (f"M{f(p1t[0])} {f(p1t[1])} L{f(p2t[0])} {f(p2t[1])} A{r2} {r2} 0 0 1 {f(p2b[0])} {f(p2b[1])} "
            f"L{f(p1b[0])} {f(p1b[1])} A{r1} {r1} 0 1 1 {f(p1t[0])} {f(p1t[1])} Z")

SW = 52
def variant(name, sw=SW):
    st = f'fill="none" stroke="C" stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round"'
    sx, ty, R = 196, 200, 118
    if name == "a":   # stem+hook+crest 130deg, straight bar from stem to under crest
        return (f'<path {st} d="M{sx} 470 V{ty} {crest(sx, ty, R, 52, 130)}"/>'
                f'<path {st} d="M150 352 H404"/>')
    if name == "b":   # crest 100deg (open lip), tapered water-line bar thinning to the right
        return (f'<path {st} d="M{sx} 470 V{ty} {crest(sx, ty, R, 54, 100)}"/>'
                f'<path fill="C" d="{taper(150, 430, 352, sw / 2, sw / 2 * 0.55)}"/>')
    if name == "c":   # stem bottom -> crest in one stroke; water line from the left bends up into the stem
        rf = 64
        return (f'<path {st} d="M{sx} 470 V{ty} {crest(sx, ty, R, 52, 120)}"/>'
                f'<path {st} d="M60 352 H{sx - rf} A{rf} {rf} 0 0 0 {sx} {352 - rf} V{352 - rf - 24}"/>')
    if name == "d":   # one stroke: stem bottom -> crest; bar is the stroke's own exit: crest -> no; bar flows right from stem with fillet down-right
        rf = 56
        return (f'<path {st} d="M{sx} 470 V{ty} {crest(sx, ty, R, 52, 120)}"/>'
                f'<path {st} d="M{sx} {352 - rf} A{rf} {rf} 0 0 0 {sx + rf} 352 H420"/>')
    raise KeyError(name)

def centred(body, sw=SW, fill_ratio=0.80, color=AMBER):
    """Measure the rendered bbox and return a transform that centres it with equal padding."""
    probe = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">{body.replace("C\"", "#000\"")}</svg>'
    im = render(probe, 512)
    x0, y0, x1, y1 = im.getchannel("A").getbbox()
    w, h = x1 - x0, y1 - y0
    k = fill_ratio * 512 / max(w, h)
    tx = 256 - k * (x0 + w / 2)
    ty = 256 - k * (y0 + h / 2)
    return f'translate({tx:.2f} {ty:.2f}) scale({k:.4f})', (x0, y0, x1, y1)

def mark_svg(name, color, sw=SW, fill_ratio=0.80):
    body = variant(name, sw)
    tr, _ = centred(body, sw, fill_ratio)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
            f'<g transform="{tr}">{body.replace(chr(34) + "C" + chr(34), chr(34) + color + chr(34))}</g></svg>')

def tile_svg(name, sw=SW, inner=0.60):
    body = variant(name, sw)
    tr, _ = centred(body, sw, inner)
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'
            '<defs><linearGradient id="e" x1="0" y1="0" x2="0" y2="1">'
            '<stop offset="0" stop-color="#FFFFFF" stop-opacity="0.22"/>'
            '<stop offset="0.5" stop-color="#FFFFFF" stop-opacity="0.06"/>'
            '<stop offset="1" stop-color="#FFFFFF" stop-opacity="0.10"/></linearGradient></defs>'
            '<rect x="16" y="16" width="480" height="480" rx="112" fill="#17181E"/>'
            '<rect x="18" y="18" width="476" height="476" rx="110" fill="none" stroke="url(#e)" stroke-width="4"/>'
            f'<g transform="{tr}">{body.replace(chr(34) + "C" + chr(34), chr(34) + AMBER + chr(34))}</g></svg>')

def small_sw(sz):
    return 72 if sz <= 24 else (64 if sz <= 32 else SW)

def sheet(names, labels, out):
    font = ImageFont.truetype("C:/Windows/Fonts/seguisb.ttf", 22)
    sizes = [512, 64, 32, 16]
    pw = 512 + 64 + 32 + 16 + 4 * 24 + 128 + 128 + 40
    tb = 300
    W = 20 + 2 * (pw + 20) + tb * 2 + 40
    row_h = 580
    S = Image.new("RGB", (W, 30 + len(names) * row_h), "#1B1C21")
    d = ImageDraw.Draw(S)
    y = 16
    for n in names:
        d.text((20, y), labels[n], fill="#DDDDDD", font=font)
        y += 40
        x = 20
        for bg, col in ((INK, AMBER), (LIGHT, DEEP)):
            S.paste(Image.new("RGB", (pw, 532), bg), (x, y))
            xx = x + 10
            for sz in sizes:
                im = render(mark_svg(n, col, small_sw(sz)), sz)
                S.paste(im, (xx, y + 10 + (512 - sz) // 2), im); xx += sz + 24
            for sz, z in ((32, 4), (16, 8)):
                im = render(mark_svg(n, col, small_sw(sz)), sz).resize((sz * z, sz * z), Image.NEAREST)
                S.paste(im, (xx, y + 10 + (512 - sz * z) // 2), im); xx += sz * z + 20
            x += pw + 20
        # taskbar test: tile vs bare at 32 and 16 (x4 nearest) on #202020 and #F3F3F3
        for tbg in ("#202020", "#F3F3F3"):
            S.paste(Image.new("RGB", (tb, 532), tbg), (x, y))
            d.text((x + 8, y + 6), f"görev çubuğu {tbg}", fill="#888888", font=font)
            yy = y + 44
            for label, mk in (("karo", lambda sz: tile_svg(n, small_sw(sz), 0.62 if sz > 32 else 0.68)),
                              ("çıplak", lambda sz: mark_svg(n, AMBER if tbg == "#202020" else DEEP, small_sw(sz), 0.9))):
                xx = x + 10
                for sz in (32, 16):
                    im = render(mk(sz), sz).resize((sz * 4, sz * 4), Image.NEAREST)
                    S.paste(im, (xx, yy), im); xx += sz * 4 + 16
                    im1 = render(mk(sz), sz)
                    S.paste(im1, (xx, yy), im1); xx += sz + 16
                d.text((x + 10, yy + 132), label, fill="#888888", font=font)
                yy += 220
            x += tb + 20
        y += row_h - 40
    S.save(out)

def baked_c(sw=SW, fill_ratio=0.80, color="currentColor"):
    """Variant c with the centring transform baked into the coordinates."""
    tr, _ = centred(variant("c", sw), sw, fill_ratio)
    tx, ty, k = [float(v) for v in tr.replace("translate(", "").replace(") scale(", " ").replace(")", "").split()]
    P = lambda x, y: f"{f(k * x + tx)} {f(k * y + ty)}"
    sx, top, R, r, rf, deg = 196, 200, 118, 52, 64, 120
    rx = sx + 2 * R; cx = rx - r; t = math.radians(deg)
    ex, ey = cx + r * math.cos(t), top + r * math.sin(t)
    a = f'fill="none" stroke="{color}" stroke-width="{f(sw * k)}" stroke-linecap="round" stroke-linejoin="round"'
    d1 = (f"M{P(sx, 470)} V{f(k * top + ty)} A{f(R * k)} {f(R * k)} 0 0 1 {P(rx, top)} "
          f"A{f(r * k)} {f(r * k)} 0 0 1 {P(ex, ey)}")
    d2 = (f"M{P(60, 352)} H{f(k * (sx - rf) + tx)} A{f(rf * k)} {f(rf * k)} 0 0 0 {P(sx, 352 - rf)} "
          f"V{f(k * (352 - rf - 24) + ty)}")
    return f'<path {a} d="{d1}"/><path {a} d="{d2}"/>'

if __name__ == "__main__":
    labels = {
        "a": "v2-a  kıvrım 130°, düz çubuk gövdeden kıvrımın altına",
        "b": "v2-b  kıvrım 100° (açık dudak), sağa incelen su çizgisi",
        "c": "v2-c  tek çizgi: soldan su çizgisi -> gövdeye kavisle yukarı -> sırt; alt gövde devam",
        "d": "v2-d  gövde + sırt 120°; çubuk gövdeden kavisle sağa akar",
    }
    sheet(list(labels), labels, sys.argv[1])
