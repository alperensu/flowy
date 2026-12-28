"""Kayan Plak: dalga biçimli bir kesikle ikiye ayrılıp ters yönlere kayan disk.

Bütün yollar pişmiş gelir (maske, clipPath, grup dönüşümü yok): aynı geometri SVG'de,
Slint'te ve maskesi olmayan Android VectorDrawable'da kullanılır.
"""
import math

# Yarıların yatay kayması işareti Pepsi küresinden ayırır; kaldırılmaz.
R, AMP, C = 176, 46, 256
REGULAR = (48, 30)   # (kayma, boşluk): renkli işaret, 33 px ve üstü
SMALL = (44, 50)     # 32 px ve altı
MONO = (48, 40)      # tek renk: iki yarıyı yalnız boşluk ayırır

UPPER, LOWER = ("#FF5F7E", "#FF8A66"), ("#FFA94D", "#FFD788")
UPPER_LIGHT, LOWER_LIGHT = ("#D6245A", "#DC4A2C"), ("#C65A12", "#BA750C")
BG = ("#3A1430", "#1E0A1C")


def num(v, nd=2):
    s = f"{v:.{nd}f}".rstrip("0").rstrip(".")
    return "0" if s == "-0" else s


def _half(variant, side, k, tx, ty, nd):
    """Yarım disk: dalganın `boşluk/2` ötelenmiş eğrisi + disk yayı. side -1 üst, 1 alt."""
    shift, gap = variant
    cx, w = C + side * shift, 2 * math.pi / 512

    def edge(x):
        """Ötelenmiş dalganın noktası ve teğeti (x'e göre türev)."""
        slope, bend = -AMP * w * math.cos(w * x), AMP * w * w * math.sin(w * x)
        n = math.hypot(1, slope)
        o = side * gap / 2
        stretch = 1 - o * bend / n ** 3
        return ((x - o * slope / n, C - AMP * math.sin(w * x) + o / n), (stretch, slope * stretch))

    def cross(lo, hi):
        out = lambda x: math.hypot(edge(x)[0][0] - cx, edge(x)[0][1] - C) - R
        a = out(lo)
        assert a * out(hi) < 0
        for _ in range(60):
            mid = (lo + hi) / 2
            if a * out(mid) > 0:
                lo = mid
            else:
                hi = mid
        return lo

    x0, x1 = cross(cx - R - 60, cx), cross(cx, cx + R + 60)
    P = lambda x, y: f"{num(k * x + tx, nd)},{num(k * y + ty, nd)}"
    parts, n = [], 6
    step = (x1 - x0) / n
    for i in range(n):
        (ax, ay), (dx, dy) = edge(x0 + i * step)
        (bx, by), (ex, ey) = edge(x0 + (i + 1) * step)
        h = step / 3
        parts.append(f"C{P(ax + dx * h, ay + dy * h)} {P(bx - ex * h, by - ey * h)} {P(bx, by)}")
    # Yay tepe/dip noktasından bölünür: büyük yay bayrağına gerek kalmaz.
    r, sweep = num(k * R, nd), 0 if side < 0 else 1
    start = edge(x0)[0]
    arc = f"A{r},{r} 0 0 {sweep} {P(cx, C + side * R)} A{r},{r} 0 0 {sweep} {P(*start)}"
    return f"M{P(*start)} {' '.join(parts)} {arc}Z"


def halves(variant=REGULAR, k=1.0, tx=0.0, ty=0.0, nd=2):
    return _half(variant, -1, k, tx, ty, nd), _half(variant, 1, k, tx, ty, nd)


def gradient_boxes(variant=REGULAR, k=1.0, tx=0.0, ty=0.0):
    """Geçiş kesilmeden önceki tam diskin köşesinden köşesine gider (onaylanan görünüm)."""
    return [tuple(k * v + t for v, t in ((C + s * variant[0] - R, tx), (C - R, ty),
                                         (C + s * variant[0] + R, tx), (C + R, ty)))
            for s in (-1, 1)]


def color_mark(variant=REGULAR, k=1.0, tx=0.0, ty=0.0, light=False):
    """Renkli işaret: (defs içeriği, yollar)."""
    colors = (UPPER_LIGHT, LOWER_LIGHT) if light else (UPPER, LOWER)
    defs = body = ""
    for name, d, (a, b), box in zip(("ust", "alt"), halves(variant, k, tx, ty), colors,
                                    gradient_boxes(variant, k, tx, ty)):
        x1, y1, x2, y2 = map(num, box)
        defs += (f'<linearGradient id="{name}" gradientUnits="userSpaceOnUse" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}">'
                 f'<stop offset="0" stop-color="{a}"/><stop offset="1" stop-color="{b}"/></linearGradient>')
        body += f'<path fill="url(#{name})" d="{d}"/>'
    return defs, body


def mono_mark(variant=MONO, color="currentColor", k=1.0, tx=0.0, ty=0.0):
    return "".join(f'<path fill="{color}" d="{d}"/>' for d in halves(variant, k, tx, ty))


def centred(k, size=512):
    """`k` ölçekli işareti `size` karesine ortalayan (k, tx, ty)."""
    return k, size / 2 - C * k, size / 2 - C * k
