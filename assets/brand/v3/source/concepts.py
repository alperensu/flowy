"""Flowy v3 işaret konseptleri (512 ızgara). Her sınıf: mark(mode, small) -> (svg iç içerik, defs)."""
import math
from lib import Concept, poly_d


def grad(id_, c1, c2, x1=0, y1=0, x2=1, y2=1):
    return (f'<linearGradient id="{id_}" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}">'
            f'<stop offset="0" stop-color="{c1}"/><stop offset="1" stop-color="{c2}"/></linearGradient>')


def fit(pts, box=(56, 56, 456, 456)):
    """Noktaları kutuya optik ortalayarak ölçekle (en büyük kenar kutuya)."""
    xs = [p[0] for p in pts]; ys = [p[1] for p in pts]
    w = max(xs) - min(xs); h = max(ys) - min(ys)
    s = min((box[2] - box[0]) / w, (box[3] - box[1]) / h)
    cx = (max(xs) + min(xs)) / 2; cy = (max(ys) + min(ys)) / 2
    return [((x - cx) * s + 256, (y - cy) * s + 256) for x, y in pts], s


# ---------------------------------------------------------------- 1
class Salyangoz(Concept):
    slug = "1-salyangoz"
    title = "1 · Salyangoz"
    idea = "Kulaktaki salyangoz (koklea) gibi içe kıvrılan tek çizgi dışarı açılıp bir ses dalgasına dönüşür: ses kulağa akar."
    colors = {"a": "#6E7BFF", "b": "#B07CFF", "light_a": "#4B4FE0", "light_b": "#7A3FE0", "glow": "#6E7BFF"}

    def centerline(self):
        pts = []
        c = (0.0, 0.0)
        # içten dışa spiral (ekran koordinatı, y aşağı); t azalırken saat yönünün tersine döner
        t0, t1 = math.pi / 2 + 2 * math.pi * 1.15, math.pi / 2
        n = 220
        for i in range(n + 1):
            t = t0 + (t1 - t0) * i / n
            u = i / n
            r = 34 + 150 * u ** 1.05
            pts.append((c[0] + r * math.cos(t), c[1] + r * math.sin(t)))
        # alttan sağa çıkan dalga kuyruğu: bir tepe, sonra yukarı yükselen uç
        x0, y0 = pts[-1]
        L = 230
        for i in range(1, 121):
            u = i / 120
            x = x0 + L * u
            y = y0 - 150 * (math.sin(math.pi * u - math.pi / 2) + 1) / 2 * u ** 0.6
            pts.append((x, y))
        return pts

    def mark(self, mode="dark", small=False):
        pts, s = fit(self.centerline(), (70, 70, 442, 442))
        sw = (64 if small else 46)
        if mode == "mono":
            stroke = "currentColor"; defs = ""
        else:
            a, b = (self.colors["a"], self.colors["b"]) if mode == "dark" else (self.colors["light_a"], self.colors["light_b"])
            defs = grad("g1", a, b, 0, 1, 1, 0); stroke = "url(#g1)" if not small else a
        return (f'<path d="{poly_d(pts)}" fill="none" stroke="{stroke}" stroke-width="{sw}" '
                f'stroke-linecap="round" stroke-linejoin="round"/>', defs)




def squircle_d(x0=56, y0=56, x1=456, y1=456, k=0.20):
    """Süper elips benzeri yumuşak kare (kübik eğrilerle)."""
    w = x1 - x0; h = y1 - y0
    a = w * k
    return (f"M{x0+a},{y0} L{x1-a},{y0} C{x1-a*0.15},{y0} {x1},{y0+a*0.15} {x1},{y0+a} "
            f"L{x1},{y1-a} C{x1},{y1-a*0.15} {x1-a*0.15},{y1} {x1-a},{y1} "
            f"L{x0+a},{y1} C{x0+a*0.15},{y1} {x0},{y1-a*0.15} {x0},{y1-a} "
            f"L{x0},{y0+a} C{x0},{y0+a*0.15} {x0+a*0.15},{y0} {x0+a},{y0} Z")


def wave_pts(x0, x1, yc, amp, periods=1.0, phase=0.0, n=160):
    return [(x0 + (x1 - x0) * i / n,
             yc + amp * math.sin(phase + 2 * math.pi * periods * i / n)) for i in range(n + 1)]


# ---------------------------------------------------------------- 2
class Bulusma(Concept):
    slug = "2-bulusma"
    title = "2 · Buluşma"
    idea = "Yumuşak bir karo, tek bir dalga yarığıyla iki parçaya ayrılır; iki parça birbirine kenetlenir: iki dinleyici, tek akış (Jam)."
    colors = {"a": "#FF7A59", "b": "#F0386B", "light_a": "#E2522E", "light_b": "#C81E57", "glow": "#FF5A6A"}

    def mark(self, mode="dark", small=False):
        gap = 58 if small else 36
        amp = 58 if small else 66
        wp = wave_pts(30, 482, 262, amp, 1.0, math.pi)
        top = [(30, 20)] + wp + [(482, 20)]
        bot = [(30, 500)] + wp + [(482, 500)]
        if mode == "mono":
            ca = cb = "currentColor"
        elif mode == "dark":
            ca, cb = self.colors["a"], self.colors["b"]
        else:
            ca, cb = self.colors["light_a"], self.colors["light_b"]
        defs = (f'<clipPath id="sq2"><path d="{squircle_d(60, 60, 452, 452, 0.26)}"/></clipPath>'
                f'<mask id="gap2" maskUnits="userSpaceOnUse" x="0" y="0" width="512" height="512">'
                f'<rect width="512" height="512" fill="#fff"/>'
                f'<path d="{poly_d(wp)}" fill="none" stroke="#000" stroke-width="{gap}" stroke-linecap="butt"/></mask>')
        inner = (f'<g clip-path="url(#sq2)" mask="url(#gap2)">'
                 f'<path d="{poly_d(top, True)}" fill="{ca}"/><path d="{poly_d(bot, True)}" fill="{cb}"/></g>')
        return inner, defs


# ---------------------------------------------------------------- 3
class Kurdele(Concept):
    slug = "3-kurdele"
    title = "3 · Kurdele"
    idea = "Ses dalgasının zarfı, kendi etrafında iki kez bükülen bir kurdele olarak çizilir; bükümlerde ön ve arka yüz renk değiştirir."
    colors = {"a": "#C9F24B", "b": "#7FD13B", "light_a": "#4F7A00", "light_b": "#2F5A00", "glow": "#B7F04A"}

    def mark(self, mode="dark", small=False):
        n = 240
        L = 520
        amps = [0.62, 1.0, 0.62] if not small else [0.8, 1.0, 0.8]
        W = 118 if not small else 132
        cl = []
        for i in range(n + 1):
            u = i / n
            x = L * u
            y = -70 * math.sin(2 * math.pi * u * 0.75 - 0.4)
            cl.append((x, y))
        # normal yönleri
        segs = []
        for si in range(3):
            a0 = si * n // 3; a1 = (si + 1) * n // 3
            up, dn = [], []
            for i in range(a0, a1 + 1):
                x, y = cl[i]
                j0 = max(0, i - 1); j1 = min(n, i + 1)
                dx = cl[j1][0] - cl[j0][0]; dy = cl[j1][1] - cl[j0][1]
                d = math.hypot(dx, dy)
                nx, ny = -dy / d, dx / d
                s = (i - a0) / (a1 - a0)
                w = W * amps[si] * math.sin(math.pi * s) ** 0.85
                up.append((x + nx * w, y + ny * w)); dn.append((x - nx * w, y - ny * w))
            segs.append(up + dn[::-1])
        allp = [p for s in segs for p in s]
        fitted, sc = fit(allp, (48, 48, 464, 464))
        # parçaları aynı dönüşümle çevir
        xs = [p[0] for p in allp]; ys = [p[1] for p in allp]
        cx = (max(xs) + min(xs)) / 2; cy = (max(ys) + min(ys)) / 2
        tr = lambda p: ((p[0] - cx) * sc + 256, (p[1] - cy) * sc + 256)
        if mode == "mono":
            cols = ["currentColor"] * 3
        else:
            a, b = (self.colors["a"], self.colors["b"]) if mode == "dark" else (self.colors["light_a"], self.colors["light_b"])
            cols = [a, b, a]
        inner = "".join(f'<path d="{poly_d([tr(p) for p in s], True)}" fill="{c}"/>' for s, c in zip(segs, cols))
        return f'<g transform="rotate(-28 256 256)">{inner}</g>', ""


# ---------------------------------------------------------------- 4
class Mizrap(Concept):
    slug = "4-mizrap"
    title = "4 · Mızrap"
    idea = "Bağlama ve gitar mızrabı biçimi, içinden geçen bir dalga yarığıyla ikiye ayrılır: teli titreten an, akışa dönüşen ses."
    colors = {"a": "#5D7BFF", "b": "#3D55F5", "light_a": "#3346E6", "light_b": "#2433B8", "glow": "#4F6BFF"}

    def mark(self, mode="dark", small=False):
        pick = ("M256,46 C360,46 452,92 452,178 C452,282 344,396 284,452 "
                "C268,467 244,467 228,452 C168,396 60,282 60,178 C60,92 152,46 256,46 Z")
        gap = 56 if small else 34
        wp = wave_pts(20, 492, 214, 44 if not small else 40, 1.0, 0)
        top = [(20, 0)] + wp + [(492, 0)]
        bot = [(20, 512)] + wp + [(492, 512)]
        if mode == "mono":
            ca = cb = "currentColor"
        elif mode == "dark":
            ca, cb = self.colors["a"], self.colors["b"]
        else:
            ca, cb = self.colors["light_a"], self.colors["light_b"]
        defs = (f'<clipPath id="pk4"><path d="{pick}"/></clipPath>'
                f'<mask id="gap4" maskUnits="userSpaceOnUse" x="0" y="0" width="512" height="512">'
                f'<rect width="512" height="512" fill="#fff"/>'
                f'<path d="{poly_d(wp)}" fill="none" stroke="#000" stroke-width="{gap}"/></mask>')
        inner = (f'<g transform="rotate(-24 256 256)"><g clip-path="url(#pk4)" mask="url(#gap4)">'
                 f'<path d="{poly_d(top, True)}" fill="{ca}"/><path d="{poly_d(bot, True)}" fill="{cb}"/></g></g>')
        return inner, defs


# ---------------------------------------------------------------- 5
class Bauhaus(Concept):
    slug = "5-dalga-modulu"
    title = "5 · Dalga Modülü"
    idea = "Dört dolu yarım daire iki sıra dalga kurar (tepe + çukur, iki kez); Bauhaus modülü gibi döşenip desene dönüşebilir."
    colors = {"a": "#FF5C8A", "b": "#6E7BFF", "light_a": "#D6245A", "light_b": "#4B4FE0", "glow": "#8A6BFF"}

    def mark(self, mode="dark", small=False):
        r = 92
        g = 16 if not small else 28
        def dome(cx, cy): return f"M{cx-r},{cy} A{r},{r} 0 0 1 {cx+r},{cy} Z"
        def bowl(cx, cy): return f"M{cx-r},{cy} A{r},{r} 0 0 0 {cx+r},{cy} Z"
        if mode == "mono":
            ca = cb = "currentColor"
        elif mode == "dark":
            ca, cb = self.colors["b"], self.colors["a"]
        else:
            ca, cb = self.colors["light_b"], self.colors["light_a"]
        H = 3 * r + g
        yA = 256 - H / 2 + r
        yB = yA + r + g
        x1, x2 = 256 - r - g / 2, 256 + r + g / 2
        inner = (f'<path d="{dome(x1, yA)}" fill="{ca}"/><path d="{bowl(x2, yA)}" fill="{ca}"/>'
                 f'<path d="{dome(x1, yB)}" fill="{cb}"/><path d="{bowl(x2, yB)}" fill="{cb}"/>')
        return inner, ""


# ---------------------------------------------------------------- 8
class Orgu(Concept):
    slug = "8-orgu"
    title = "8 · Örgü"
    idea = "İki dalga bir kez üst üste geçip örülür: iki kişinin aynı şarkıda buluşması (Jam), tek düğümde."
    colors = {"a": "#5D7BFF", "b": "#FF5C8A", "light_a": "#3346E6", "light_b": "#D6245A", "glow": "#8A6BFF"}

    def mark(self, mode="dark", small=False):
        A = 120
        n = 160
        ua, ub = 0.12, 0.88
        pa = [(90 + 332 * (i / n), 256 + A * math.sin(2 * math.pi * (ua + (ub - ua) * i / n))) for i in range(n + 1)]
        pb = [(x, 512 - y) for x, y in pa]
        sw = 58 if not small else 76
        gap = 22 if not small else 26
        if mode == "mono":
            ca = cb = "currentColor"
        elif mode == "dark":
            ca, cb = self.colors["a"], self.colors["b"]
        else:
            ca, cb = self.colors["light_a"], self.colors["light_b"]
        mid = pb[n // 2 - 30: n // 2 + 31]
        defs = (f'<mask id="m8" maskUnits="userSpaceOnUse" x="0" y="0" width="512" height="512">'
                f'<rect width="512" height="512" fill="#fff"/>'
                f'<path d="{poly_d(mid)}" fill="none" stroke="#000" stroke-width="{sw + 2*gap}" stroke-linecap="butt"/></mask>')
        st = 'fill="none" stroke-linecap="round" stroke-linejoin="round"'
        inner = (f'<path d="{poly_d(pa)}" {st} stroke="{ca}" stroke-width="{sw}" mask="url(#m8)"/>'
                 f'<path d="{poly_d(pb)}" {st} stroke="{cb}" stroke-width="{sw}"/>')
        return inner, defs


# ---------------------------------------------------------------- 6
class Kavusma(Concept):
    slug = "6-kavusma"
    title = "6 · Kavuşma"
    idea = "Soldan ayrı başlayan üç dalga sağda tek bir akışta birleşir: farklı şarkılar, farklı dinleyiciler, tek yayın (Jam)."
    colors = {"a": "#38D6C4", "b": "#5D7BFF", "light_a": "#0E8F82", "light_b": "#3346E6", "glow": "#45B8E0"}

    def lines(self):
        out = []
        for k, y0 in enumerate((-150, 0, 150)):
            pts = []
            for i in range(161):
                u = i / 160
                e = (1 - u) ** 1.6  # ayrılık sağa doğru söner
                y = y0 * e + 44 * math.sin(2 * math.pi * (u * 1.1) + k * 0.9) * (1 - u) * 0.9
                pts.append((u * 400, y))
            pts += [(400 + 70 * i / 10, 0) for i in range(1, 11)]
            out.append(pts)
        return out

    def mark(self, mode="dark", small=False):
        ls = self.lines()
        allp = [p for l in ls for p in l]
        _, sc = fit(allp, (78, 78, 434, 434))
        xs = [p[0] for p in allp]; ys = [p[1] for p in allp]
        cx = (max(xs) + min(xs)) / 2; cy = (max(ys) + min(ys)) / 2
        tr = lambda p: ((p[0] - cx) * sc + 256, (p[1] - cy) * sc + 256)
        sw = 70 if small else 50
        if mode == "mono":
            defs = ""; st = "currentColor"
        else:
            a, b = (self.colors["a"], self.colors["b"]) if mode == "dark" else (self.colors["light_a"], self.colors["light_b"])
            defs = grad("g6", a, b, 0, 0, 1, 0); st = "url(#g6)"
        inner = "".join(f'<path d="{poly_d([tr(p) for p in l])}" fill="none" stroke="{st}" stroke-width="{sw}" '
                        f'stroke-linecap="round" stroke-linejoin="round"/>' for l in ls)
        return inner, defs


# ---------------------------------------------------------------- 7
class KayanDisk(Concept):
    slug = "7-kayan-disk"
    title = "7 · Kayan Plak"
    idea = "Bir plak, dalga biçimli bir kesikle ikiye ayrılır ve iki yarı ters yönlere kayar: dönen plaktan akan müzik."
    colors = {"a": "#FF5C8A", "b": "#FF9A5C", "light_a": "#D6245A", "light_b": "#D9591A", "glow": "#FF6A80"}

    def mark(self, mode="dark", small=False):
        R = 176
        sh = 48 if not small else 44
        gap = 30 if not small else 50
        wp = wave_pts(0, 512, 256, 46, 1.0, math.pi)
        top = [(0, 0)] + wp + [(512, 0)]
        bot = [(0, 512)] + wp + [(512, 512)]
        if mode == "mono":
            ca = cb = "currentColor"; defs = ""
        else:
            a, b = (self.colors["a"], self.colors["b"]) if mode == "dark" else (self.colors["light_a"], self.colors["light_b"])
            ca = cb = "url(#g7)"; defs = grad("g7", a, b, 0, 0, 1, 1)
        defs += (f'<mask id="gap7" maskUnits="userSpaceOnUse" x="0" y="0" width="512" height="512">'
                 f'<rect width="512" height="512" fill="#fff"/>'
                 f'<path d="{poly_d(wp)}" fill="none" stroke="#000" stroke-width="{gap}"/></mask>'
                 f'<clipPath id="t7"><path d="{poly_d(top, True)}"/></clipPath>'
                 f'<clipPath id="b7"><path d="{poly_d(bot, True)}"/></clipPath>')
        hole = 26 if not small else 0
        disc = (f'<path fill-rule="evenodd" d="M{256-R},256 a{R},{R} 0 1 0 {2*R},0 a{R},{R} 0 1 0 {-2*R},0 Z'
                + (f' M{256-hole},256 a{hole},{hole} 0 1 0 {2*hole},0 a{hole},{hole} 0 1 0 {-2*hole},0 Z' if hole else '')
                + '" ')
        inner = (f'<g mask="url(#gap7)">'
                 f'<g clip-path="url(#t7)"><g transform="translate({-sh},0)">{disc}fill="{ca}"/></g></g>'
                 f'<g clip-path="url(#b7)"><g transform="translate({sh},0)">{disc}fill="{cb}"/></g></g></g>')
        return inner, defs


CONCEPTS = [Salyangoz(), Bulusma(), Kurdele(), Mizrap(), Bauhaus(), Kavusma(), KayanDisk(), Orgu()]
