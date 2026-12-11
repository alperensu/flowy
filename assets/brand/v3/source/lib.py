"""Flowy v3 marka konseptleri için ortak çizim ve çıktı araçları.

Her konsept `mark(mode, small)` fonksiyonu verir: 512x512 tasarım ızgarasında SVG iç içeriği.
mode: "dark" | "light" | "mono" ; small: küçük boyut (16-32 px) için kalınlaştırılmış çeşit.
Rasterleştirme resvg_py ile yapılır; mockup'lar Pillow ile birleştirilir.
"""
import io
import math
import os

import resvg_py
from PIL import Image, ImageDraw, ImageFont

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))
V3 = os.path.join(ROOT, "assets", "brand", "v3")
SHOT = os.path.join(ROOT, "docs", "design", "shots", "logo-in-app-1440.png")

BG_DARK = "#0E0F12"
BG_LIGHT = "#F5F4F0"
TB_DARK = "#202020"
TB_LIGHT = "#F3F3F3"
INK = "#15161B"
WHITE = "#F2F1EE"


def svg_doc(inner, w=512, h=512, vb=None, bg=None, defs=""):
    vb = vb or f"0 0 {w} {h}"
    bgr = f'<rect width="100%" height="100%" fill="{bg}"/>' if bg else ""
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="{vb}">'
            f'<defs>{defs}</defs>{bgr}{inner}</svg>')


def raster(svg):
    return Image.open(io.BytesIO(bytes(resvg_py.svg_to_bytes(svg_string=svg)))).convert("RGBA")


def poly_d(pts, closed=False):
    s = "M" + " L".join(f"{x:.2f},{y:.2f}" for x, y in pts)
    return s + (" Z" if closed else "")


def lum(hexc):
    hexc = hexc.lstrip("#")
    c = [int(hexc[i:i + 2], 16) / 255 for i in (0, 2, 4)]
    c = [x / 12.92 if x <= 0.03928 else ((x + 0.055) / 1.055) ** 2.4 for x in c]
    return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]


def contrast(a, b):
    la, lb = sorted([lum(a), lum(b)], reverse=True)
    return (la + 0.05) / (lb + 0.05)


def font(sz, bold=False):
    name = "segoeuib.ttf" if bold else "segoeui.ttf"
    try:
        return ImageFont.truetype(os.path.join("C:/Windows/Fonts", name), sz)
    except OSError:
        return ImageFont.load_default()


class Concept:
    """Alt sınıflar: slug, title, idea, colors (dict), mark(mode, small) -> (inner, defs)."""
    slug = ""
    title = ""
    idea = ""
    colors = {}
    tile = INK  # uygulama ikonu karosu

    def mark(self, mode="dark", small=False):
        raise NotImplementedError

    # --- SVG ---
    def mark_svg(self, mode="dark", small=False, size=512, bg=None):
        inner, defs = self.mark(mode, small)
        return svg_doc(inner, size, size, "0 0 512 512", bg, defs)

    def icon_svg(self, size=512, small=False):
        """Uygulama ikonu: koyu karo + koyu zemin rengindeki işaret, saç teli kenar parıltısı."""
        inner, defs = self.mark("dark", small)
        defs += ('<linearGradient id="edge" x1="0" y1="0" x2="0" y2="1">'
                 '<stop offset="0" stop-color="#fff" stop-opacity=".22"/>'
                 '<stop offset=".5" stop-color="#fff" stop-opacity=".05"/></linearGradient>')
        pad = 0 if small else 16
        r = 112 if not small else 120
        tile = (f'<rect x="{pad}" y="{pad}" width="{512-2*pad}" height="{512-2*pad}" rx="{r}" fill="{self.tile}"/>'
                f'<rect x="{pad+2}" y="{pad+2}" width="{512-2*pad-4}" height="{512-2*pad-4}" rx="{r-2}" '
                f'fill="none" stroke="url(#edge)" stroke-width="4"/>')
        scale = 0.74 if not small else 0.80
        off = 256 * (1 - scale)
        return svg_doc(tile + f'<g transform="translate({off},{off}) scale({scale})">{inner}</g>',
                       size, size, "0 0 512 512", None, defs)

    # --- çıktılar ---
    def out(self, *p):
        d = os.path.join(V3, self.slug, *p[:-1])
        os.makedirs(d, exist_ok=True)
        return os.path.join(d, p[-1])

    def build(self, wordmark):
        sv = {}
        for mode in ("dark", "light", "mono"):
            open(self.out(f"mark-{mode}.svg"), "w", encoding="utf-8").write(self.mark_svg(mode))
        open(self.out("mark-small.svg"), "w", encoding="utf-8").write(self.mark_svg("dark", True))
        open(self.out("icon.svg"), "w", encoding="utf-8").write(self.icon_svg())
        for mode, bg in (("dark", BG_DARK), ("light", BG_LIGHT)):
            for s in (512, 64, 32, 16):
                im = raster(self.mark_svg(mode, s <= 32, s, bg))
                im.save(self.out("png", f"mark-{mode}-{s}.png"))
        for s in (512, 256, 64, 48, 32, 24, 16):
            raster(self.icon_svg(s, s <= 32)).save(self.out("png", f"icon-{s}.png"))
        self.lockup_svgs(wordmark)
        self.taskbar()
        self.in_app(wordmark)
        self.social(wordmark)
        self.sheet()

    # kilit: işaret + kelime
    def lockup(self, wordmark, mode="dark", h=120):
        inner, defs = self.mark(mode, False)
        wcol = {"dark": WHITE, "light": INK, "mono": "currentColor"}[mode]
        wpaths, ww, wh, base = wordmark.paths(wcol)
        # işaret yüksekliği h; kelime x-yüksekliği işaretin ~%42'si
        k = h / 512
        wk = (h * 0.42) / wh          # x-yüksekliği işaret yüksekliğinin %42si
        asc = 785 * wk                # f'nin üst ucu
        gap = h * 0.20
        W = h + gap + ww * wk
        by = h / 2 + asc / 2          # işaretin merkezi = taban ile çıkıntı arasının ortası
        g = (f'<g transform="scale({k})">{inner}</g>'
             f'<g transform="translate({h+gap},{by:.2f}) scale({wk})">{wpaths}</g>')
        return g, defs, W, h

    def lockup_svgs(self, wordmark):
        for mode in ("dark", "light", "mono"):
            g, defs, W, H = self.lockup(wordmark, mode)
            open(self.out(f"lockup-{mode}.svg"), "w", encoding="utf-8").write(
                svg_doc(g, int(W) + 1, H, f"0 0 {W:.1f} {H}", None, defs))

    def taskbar(self):
        W, H = 760, 300
        img = Image.new("RGB", (W, H), "#888")
        d = ImageDraw.Draw(img)
        for i, (bg, fg) in enumerate(((TB_DARK, "#ddd"), (TB_LIGHT, "#222"))):
            y0 = i * 150
            d.rectangle((0, y0, W, y0 + 150), fill=bg)
            d.text((14, y0 + 8), f"Görev çubuğu {bg}  ·  ikon 16 / 24 / 32 px  ·  çıplak işaret 32 px  ·  ×4 büyütme", fill=fg, font=font(14))
            x = 20
            for s in (16, 24, 32):
                ic = raster(self.icon_svg(s, s <= 32))
                img.paste(ic, (x, y0 + 60 + (32 - s) // 2), ic)
                x += 48
            mm = "dark" if i == 0 else "light"
            bare = raster(self.mark_svg(mm, True, 32))
            img.paste(bare, (x, y0 + 60), bare)
            x += 60
            # büyütmeler
            for s in (16, 24):
                ic = raster(self.icon_svg(s, True))
                bgim = Image.new("RGBA", (s, s), bg)
                bgim.alpha_composite(ic)
                z = bgim.resize((s * 4, s * 4), Image.NEAREST)
                img.paste(z, (x, y0 + 36))
                x += s * 4 + 20
            b16 = Image.new("RGBA", (16, 16), bg)
            b16.alpha_composite(raster(self.mark_svg(mm, True, 16)))
            img.paste(b16.resize((64, 64), Image.NEAREST), (x, y0 + 36))
        img.save(self.out("taskbar.png"))

    def in_app(self, wordmark):
        im = Image.open(SHOT).convert("RGB")
        px = im.load()
        # eski kilidi sil: her satırı aynı satırdaki sağdaki pikselle doldur
        for y in range(26, 66):
            c = px[200, y]
            for x in range(30, 200):
                px[x, y] = c
        # boş durum çipindeki eski glifi sil
        for y in range(436, 466):
            for x in range(835, 866):
                if (x - 850) ** 2 + (y - 450) ** 2 <= 24 ** 2:
                    px[x, y] = (27, 28, 32)
        g, defs, W, H = self.lockup(wordmark, "dark", 30)
        lk = raster(svg_doc(g, int(W) + 2, 30, f"0 0 {W+2:.1f} 30", None, defs))
        im.paste(lk, (36, 31), lk)
        ch = raster(self.mark_svg("dark", True, 26))
        im.paste(ch, (837, 437), ch)
        im.save(self.out("in-app-1440.png"))
        im.crop((0, 0, 480, 300)).resize((960, 600), Image.LANCZOS).save(self.out("in-app-zoom.png"))

    def social(self, wordmark):
        g, defs, W, H = self.lockup(wordmark, "dark", 170)
        x = (1280 - W) / 2
        glow = self.colors.get("glow", "#5B6CFF")
        defs += (f'<radialGradient id="sg" cx=".3" cy=".35" r=".8"><stop offset="0" stop-color="{glow}" stop-opacity=".16"/>'
                 f'<stop offset="1" stop-color="{glow}" stop-opacity="0"/></radialGradient>')
        svg = svg_doc(f'<rect width="1280" height="640" fill="url(#sg)"/><g transform="translate({x:.1f},205)">{g}</g>',
                      1280, 640, None, BG_DARK, defs)
        im = raster(svg).convert("RGB")
        d = ImageDraw.Draw(im)
        t = "Reklamsız, hafif, akıcı müzik."
        f = font(34)
        tw = d.textlength(t, font=f)
        d.text(((1280 - tw) / 2, 455), t, fill="#C9C8C4", font=f)
        im.save(self.out("social-preview.png"))

    def sheet(self):
        """Konsept özet kartı: 512 koyu/açık, 64/32/16 + 16 büyütme, mono, ikon."""
        W, H = 1200, 430
        im = Image.new("RGB", (W, H), "#1A1B20")
        d = ImageDraw.Draw(im)
        d.text((20, 12), f"{self.title}", fill="#fff", font=font(26, True))
        d.text((20, 48), self.idea, fill="#aaa", font=font(15))
        x = 20
        for mode, bg in (("dark", BG_DARK), ("light", BG_LIGHT)):
            tile = Image.new("RGB", (300, 340), bg)
            m = raster(self.mark_svg(mode, False, 200))
            tile.paste(m, (50, 14), m)
            xx = 14
            for s in (64, 32, 16):
                mm = raster(self.mark_svg(mode, s <= 32, s))
                tile.paste(mm, (xx, 232 + (64 - s) // 2), mm)
                xx += s + 14
            b = Image.new("RGBA", (16, 16), bg)
            b.alpha_composite(raster(self.mark_svg(mode, True, 16)))
            tile.paste(b.resize((64, 64), Image.NEAREST), (xx + 6, 232))
            im.paste(tile, (x, 76))
            x += 312
        tile = Image.new("RGB", (240, 340), "#FFFFFF")
        m = raster(self.mark_svg("mono", False, 160)) if True else None
        tile.paste(m, (40, 20), m)
        ic = raster(self.icon_svg(128))
        tile.paste(ic, (56, 196), ic)
        im.paste(tile, (x, 76))
        x += 252
        tile = Image.new("RGB", (W - x - 20, 340), BG_DARK)
        im.paste(tile, (x, 76))
        im.save(self.out("sheet.png"))
        return im
