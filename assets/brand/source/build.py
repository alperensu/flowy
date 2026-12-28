"""Flowy marka dosyalarını yeniden üretir: python build.py <repo>

assets/brand, uygulamanın ui/brand kopyaları, Android ikonları ve README bannerlarındaki kilit
tek geometriden (mark.py) çıkar. resvg-py ve Pillow ister; sosyal önizleme Segoe UI kullanır.
"""
import os, re, sys
from PIL import Image, ImageDraw, ImageFont
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from final import *
from mark import *
import v2

REPO = sys.argv[1]
B = os.path.join(REPO, "assets", "brand")
UI = os.path.join(REPO, "crates", "flowy-app", "ui", "brand")
RES = os.path.join(REPO, "android", "app", "src", "main", "res")
for d in ("", "concepts", "icon", "png"):
    os.makedirs(os.path.join(B, d), exist_ok=True)

def write(path, text):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text + "\n")

def w(path, text):
    write(os.path.join(B, path), text)

# ---------- v2 taslakları (tarihsel) ----------
S = 'fill="none" stroke="COLOR" stroke-width="52" stroke-linecap="round" stroke-linejoin="round"'
CONCEPTS = {
 "1-dalga-f": ("Dalga sırtı f (seçilen)",
   f'<path {S} d="M196 432 V208 A122 122 0 0 1 440 208 A62 62 0 0 1 316 208"/><path {S} d="M72 316 H232"/>'),
 "2-akinti-damla": ("Akıntı damlası (elendi)",
   '<defs><mask id="g" maskUnits="userSpaceOnUse" x="0" y="0" width="512" height="512"><rect width="512" height="512" fill="#fff"/>'
   '<path d="M60 352 C150 270 250 270 290 330 C330 390 400 380 460 300" fill="none" stroke="#000" stroke-width="34" stroke-linecap="round"/></mask></defs>'
   '<path mask="url(#g)" fill="COLOR" d="M256 56 L380.8 222.4 A156 156 0 1 1 131.2 222.4 Z"/>'),
 "3-ilmek-l": ("Tek çizgi ilmek (elendi)",
   f'<path {S} d="M40 392 C150 392 262 350 312 250 C352 170 344 68 284 68 C224 68 206 170 224 262 C240 344 300 392 472 392"/>'),
}
for name, (_, body) in CONCEPTS.items():
    w(f"concepts/{name}.svg", HEAD + body.replace("COLOR", v2.AMBER) + "</svg>")

font = ImageFont.truetype("C:/Windows/Fonts/seguisb.ttf", 24)
sizes = [512, 64, 32, 16]
panel_w = 512 + 64 + 32 + 16 + 4 * 30 + 128 + 128 + 50
sheet = Image.new("RGB", (40 + 2 * panel_w + 40, 30 + 3 * 600), "#1B1C21")
d = ImageDraw.Draw(sheet)
y = 20
for name, (label, body) in CONCEPTS.items():
    d.text((20, y), f"{name}  -  {label}   (512 / 64 / 32 / 16 gerçek boyut, 32x4 ve 16x8 büyütülmüş)", fill="#DDDDDD", font=font)
    y += 44
    x = 20
    for bg, col in ((v2.INK, v2.AMBER), (v2.LIGHT, v2.DEEP)):
        sheet.paste(Image.new("RGB", (panel_w, 532), bg), (x, y))
        xx = x + 10
        svg = HEAD + body.replace("COLOR", col) + "</svg>"
        for sz in sizes:
            im = render(svg, sz)
            sheet.paste(im, (xx, y + 10 + (512 - sz) // 2), im); xx += sz + 30
        for sz, z in ((32, 4), (16, 8)):
            im = render(svg, sz).resize((sz * z, sz * z), Image.NEAREST)
            sheet.paste(im, (xx, y + 10 + (512 - sz * z) // 2), im); xx += sz * z + 20
        x += panel_w + 40
    y += 556
sheet.save(os.path.join(B, "concepts", "overview.png"))

V2_LABELS = {
    "a": "v2-a  kıvrım 130°, düz çubuk gövdeden kıvrımın altına (elendi: ₣ / kutu okunuyor)",
    "b": "v2-b  kıvrım 100°, sağa incelen su çizgisi (elendi: kapalı iç alan, ₣)",
    "c": "v2-c  tek çizgi: su çizgisi -> gövdeye kavisle yukarı -> açık sırt (SEÇİLEN)",
    "d": "v2-d  gövde + sırt, çubuk gövdeden kavisle sağa (elendi: E / Ꞓ okunuyor)",
}
for n in V2_LABELS:
    w(f"concepts/v2-{n}.svg", v2.mark_svg(n, v2.AMBER))
v2.sheet(list(V2_LABELS), V2_LABELS, os.path.join(B, "concepts", "overview-v2.png"))

# ---------- işaret ----------
marks = {
    "flowy-mark.svg": color_svg(),
    "flowy-mark-light.svg": color_svg(light=True),
    "flowy-mark-mono.svg": HEAD + mono_mark() + "</svg>",
    "flowy-mark-small.svg": HEAD + mono_mark(SMALL) + "</svg>",
    "flowy-mark-small-color.svg": color_svg(SMALL),
    "flowy-mark-small-color-light.svg": color_svg(SMALL, light=True),
}
for name, svg in marks.items():
    w(name, svg)
    write(os.path.join(UI, name), svg)

def lockup_mark(light):
    defs, body = color_mark(REGULAR, *lockup_placement(), light=light)
    return f"<defs>{defs}</defs>{body}"

lock_dark = LOCKUP_HEAD + lockup_mark(False) + lockup_word(WHITE) + "</svg>"
lock_light = LOCKUP_HEAD + lockup_mark(True) + lockup_word(INK) + "</svg>"
w("flowy-wordmark.svg", lock_dark)
w("flowy-wordmark-light.svg", lock_light)
k, tx, ty = lockup_placement()
w("flowy-wordmark-mono.svg", LOCKUP_HEAD + mono_mark(MONO, "currentColor", k, tx, ty) + lockup_word("currentColor") + "</svg>")
write(os.path.join(UI, "flowy-lockup-mark.svg"), LOCKUP_HEAD + lockup_mark(False) + "</svg>")
write(os.path.join(UI, "flowy-lockup-mark-light.svg"), LOCKUP_HEAD + lockup_mark(True) + "</svg>")
write(os.path.join(UI, "flowy-lockup-word.svg"), LOCKUP_HEAD + lockup_word("currentColor") + "</svg>")

# ---------- uygulama ikonu ----------
w("icon/flowy-icon.svg", icon_svg(512))
w("icon/flowy-icon-small.svg", icon_svg(16))
for sz in (512, 256, 128, 64, 32, 16):
    render(icon_svg(sz), sz).save(os.path.join(B, "icon", f"flowy-{sz}.png"))
render(icon_svg(256), 256).save(os.path.join(UI, "flowy-icon-256.png"))
ico_sizes = [16, 24, 32, 48, 64, 128, 256]
imgs = [render(icon_svg(s), s) for s in ico_sizes]
imgs[-1].save(os.path.join(B, "icon", "flowy.ico"), format="ICO",
              sizes=[(s, s) for s in ico_sizes], append_images=imgs[:-1])

# ---------- Android ----------
XML = '<?xml version="1.0" encoding="utf-8"?>\n<!-- assets/brand/source/build.py üretir; elle düzenlenmez. -->\n'

def vector(size, paths, aapt=False):
    ns = '\n    xmlns:aapt="http://schemas.android.com/aapt"' if aapt else ""
    return (f'{XML}<vector xmlns:android="http://schemas.android.com/apk/res/android"{ns}\n'
            f'    android:width="{size}dp"\n    android:height="{size}dp"\n'
            f'    android:viewportWidth="{size}"\n    android:viewportHeight="{size}">\n{paths}</vector>')

def flat(size, variant, k, color):
    return vector(size, "".join(f'    <path\n        android:fillColor="{color}"\n        android:pathData="{d}" />\n'
                                for d in halves(variant, *centred(k, size), nd=3)))

# 108 dp tuvalde güvenli daire 33 dp yarıçaplıdır; işaretin uçları merkezden 223 birim uzaktadır.
ADAPTIVE = 0.13
assert 226 * ADAPTIVE <= 33
place = centred(ADAPTIVE, 108)
paths = ""
for d, (a, b), box in zip(halves(REGULAR, *place, nd=3), (UPPER, LOWER), gradient_boxes(REGULAR, *place)):
    x1, y1, x2, y2 = (num(v) for v in box)
    paths += (f'    <path android:pathData="{d}">\n        <aapt:attr name="android:fillColor">\n'
              f'            <gradient\n                android:type="linear"\n'
              f'                android:startX="{x1}"\n                android:startY="{y1}"\n'
              f'                android:endX="{x2}"\n                android:endY="{y2}"\n'
              f'                android:startColor="{a}"\n                android:endColor="{b}" />\n'
              f'        </aapt:attr>\n    </path>\n')
draw = lambda name: os.path.join(RES, "drawable", name)
write(draw("ic_launcher_foreground.xml"), vector(108, paths, aapt=True))
write(draw("ic_launcher_monochrome.xml"), flat(108, MONO, ADAPTIVE, "#FF000000"))
write(draw("ic_stat_flowy.xml"), flat(24, SMALL, 22 / 440, "#FFFFFFFF"))
write(draw("ic_launcher_background.xml"),
      f'{XML}<shape xmlns:android="http://schemas.android.com/apk/res/android" android:shape="rectangle">\n'
      f'    <gradient android:angle="270" android:startColor="{BG[0]}" android:endColor="{BG[1]}" />\n</shape>')

def legacy(size, round_):
    rx = 256 if round_ else 112
    defs, body = color_mark(REGULAR, *centred(0.84 if round_ else 0.86))
    return render(f'{HEAD}<defs>{BG_DEF}{defs}</defs><rect width="512" height="512" rx="{rx}" fill="url(#zemin)"/>{body}</svg>', size)

for density, size in (("mdpi", 48), ("hdpi", 72), ("xhdpi", 96), ("xxhdpi", 144), ("xxxhdpi", 192)):
    for name, round_ in (("ic_launcher", False), ("ic_launcher_round", True)):
        legacy(size, round_).save(os.path.join(RES, f"mipmap-{density}", name + ".png"))

# ---------- son işaretin inceleme görselleri ----------
for bg, light, tag in ((INK, False, "dark"), (LIGHT, True, "light")):
    for sz in (512, 64, 32, 16):
        render(color_svg(SMALL if sz <= 32 else REGULAR, light), sz, bg=bg).save(
            os.path.join(B, "png", f"flowy-mark-{tag}-{sz}.png"))
size = (round(LOCKUP_W), LOCKUP_H)
render(lock_dark, *size, INK).save(os.path.join(B, "png", "flowy-wordmark-dark.png"))
render(lock_light, *size, LIGHT).save(os.path.join(B, "png", "flowy-wordmark-light.png"))

# ---------- README bannerları (yalnız kilit satırı) ----------
BANNER_K = 0.36
banner_x = 640 - (LOCKUP_W - 2 * PAD) * BANNER_K / 2
for tag, light, word in (("dark", False, WHITE), ("light", True, INK)):
    line = (f'  <g transform="translate({banner_x:.1f} 189.4) scale({BANNER_K})">'
            f'{lockup_mark(light)}{lockup_word(word)}</g>')
    for lang in ("", "-tr"):
        path = os.path.join(REPO, "assets", "readme", f"banner-{tag}{lang}.svg")
        with open(path, encoding="utf-8") as f:
            text = f.read()
        text, n = re.subn(r'(?m)^  <g transform="translate\(.*</g>$', lambda _: line, text)
        assert n == 1, path
        write(path, text.rstrip("\n"))

# ---------- sosyal önizleme 1280x640 ----------
scale = 640 / LOCKUP_W
bg = ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 640" width="1280" height="640">'
      '<defs>'
      f'<linearGradient id="z" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{BG[0]}"/><stop offset="1" stop-color="{BG[1]}"/></linearGradient>'
      f'<radialGradient id="a" cx="0.16" cy="1" r="0.8"><stop offset="0" stop-color="{LOWER[0]}" stop-opacity="0.30"/>'
      f'<stop offset="1" stop-color="{LOWER[0]}" stop-opacity="0"/></radialGradient>'
      f'<radialGradient id="b" cx="0.92" cy="0" r="0.75"><stop offset="0" stop-color="{UPPER[0]}" stop-opacity="0.28"/>'
      f'<stop offset="1" stop-color="{UPPER[0]}" stop-opacity="0"/></radialGradient>'
      '</defs>'
      '<rect width="1280" height="640" fill="url(#z)"/><rect width="1280" height="640" fill="url(#a)"/>'
      '<rect width="1280" height="640" fill="url(#b)"/>'
      f'<g transform="translate(320 190) scale({scale:.4f}) translate({PAD} {330 + PAD})">{lockup_mark(False)}{lockup_word(WHITE)}</g>'
      '</svg>')
img = render(bg, 1280, 640).convert("RGB")
d = ImageDraw.Draw(img, "RGBA")
tf = ImageFont.truetype("C:/Windows/Fonts/segoeui.ttf", 34)
tag = "Reklamsız, hafif, akıcı müzik."
d.text(((1280 - d.textlength(tag, font=tf)) / 2, 452), tag, font=tf, fill=(242, 241, 238, 190))
img.save(os.path.join(B, "social-preview.png"))
print("ok", LOCKUP_W, LOCKUP_H)
