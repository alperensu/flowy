import os, sys
from PIL import Image, ImageDraw, ImageFont
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from final import *
import v2

REPO = sys.argv[1]
B = os.path.join(REPO, "assets", "brand")
for d in ("", "concepts", "icon", "png"):
    os.makedirs(os.path.join(B, d), exist_ok=True)

def w(path, text):
    with open(os.path.join(B, path), "w", encoding="utf-8", newline="\n") as f:
        f.write(text + "\n")

HEAD = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">'

# ---------- concepts ----------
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
    w(f"concepts/{name}.svg", HEAD + body.replace("COLOR", AMBER) + "</svg>")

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
    for bg, col in ((INK, AMBER), (LIGHT, DEEP)):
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
    w(f"concepts/v2-{n}.svg", v2.mark_svg(n, AMBER))
v2.sheet(list(V2_LABELS), V2_LABELS, os.path.join(B, "concepts", "overview-v2.png"))

# ---------- final mark ----------
w("flowy-mark.svg", HEAD + mark_paths(SW, AMBER) + "</svg>")
w("flowy-mark-mono.svg", HEAD + mark_paths(SW, "currentColor") + "</svg>")
w("flowy-mark-small.svg", HEAD + mark_paths(64, "currentColor") + "</svg>")

lock_dark, lw, lh = lockup_svg("#F2F1EE", AMBER, 24)
lock_light, _, _ = lockup_svg(INK, DEEP, 24)
lock_mono, _, _ = lockup_svg("currentColor", "currentColor", 24)
w("flowy-wordmark.svg", lock_dark)
w("flowy-wordmark-light.svg", lock_light)
w("flowy-wordmark-mono.svg", lock_mono)

# ---------- app icon ----------
def icon_svg(sz):
    return tile_svg(small_sw(sz), 0.68 if sz <= 32 else 0.62)
w("icon/flowy-icon.svg", icon_svg(512))
w("icon/flowy-icon-small.svg", icon_svg(16))
for sz in (512, 256, 128, 64, 32, 16):
    render(icon_svg(sz), sz).save(os.path.join(B, "icon", f"flowy-{sz}.png"))
ico_sizes = [16, 24, 32, 48, 64, 128, 256]
imgs = [render(icon_svg(s), s) for s in ico_sizes]
imgs[-1].save(os.path.join(B, "icon", "flowy.ico"), format="ICO",
              sizes=[(s, s) for s in ico_sizes], append_images=imgs[:-1])

# ---------- review renders of final mark ----------
for bg, col, tag in ((INK, AMBER, "dark"), (LIGHT, DEEP, "light")):
    for sz in (512, 64, 32, 16):
        render(HEAD + mark_paths(small_sw(sz), col) + "</svg>", sz, bg=bg).save(
            os.path.join(B, "png", f"flowy-mark-{tag}-{sz}.png"))
render(lock_dark, int(lw), int(lh), INK).save(os.path.join(B, "png", "flowy-wordmark-dark.png"))
render(lock_light, int(lw), int(lh), LIGHT).save(os.path.join(B, "png", "flowy-wordmark-light.png"))

# ---------- social preview 1280x640 ----------
lock_social, _, _ = lockup_svg("#F2F1EE", AMBER, 24)
inner = lock_social[lock_social.index(">") + 1: lock_social.rindex("</svg>")]
scale = 640 / lw
tx = (1280 - lw * scale) / 2
bg = ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 640" width="1280" height="640">'
      '<defs>'
      '<radialGradient id="a" cx="0.18" cy="0.95" r="0.9"><stop offset="0" stop-color="#C98A4B" stop-opacity="0.55"/>'
      '<stop offset="0.55" stop-color="#7A4A2C" stop-opacity="0.18"/><stop offset="1" stop-color="#0E0F13" stop-opacity="0"/></radialGradient>'
      '<radialGradient id="b" cx="0.92" cy="0.05" r="0.75"><stop offset="0" stop-color="#6B3B52" stop-opacity="0.45"/>'
      '<stop offset="1" stop-color="#0E0F13" stop-opacity="0"/></radialGradient>'
      '<linearGradient id="v" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#0E0F13" stop-opacity="0.35"/>'
      '<stop offset="0.5" stop-color="#0E0F13" stop-opacity="0.55"/><stop offset="1" stop-color="#0E0F13" stop-opacity="0.75"/></linearGradient>'
      '</defs>'
      '<rect width="1280" height="640" fill="#0E0F13"/><rect width="1280" height="640" fill="url(#a)"/>'
      '<rect width="1280" height="640" fill="url(#b)"/><rect width="1280" height="640" fill="url(#v)"/>'
      f'<g transform="translate({tx:.1f} 190) scale({scale:.4f}) translate(24 354)">{inner}</g>'
      '</svg>')
img = render(bg, 1280, 640).convert("RGB")
d = ImageDraw.Draw(img, "RGBA")
tf = ImageFont.truetype("C:/Windows/Fonts/segoeui.ttf", 34)
tag = "Reklamsız, hafif, akıcı müzik."
tw = d.textlength(tag, font=tf)
d.text(((1280 - tw) / 2, 452), tag, font=tf, fill=(242, 241, 238, 158))
img.save(os.path.join(B, "social-preview.png"))
print("ok", lw, lh)
