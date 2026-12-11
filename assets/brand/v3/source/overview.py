"""Tek karşılaştırma sayfası: assets/brand/v3/overview.png"""
import os
from PIL import Image, ImageDraw
import lib, concepts, wm

VERDICT = {
    "1-salyangoz": ("ELENDİ", "küçük harf 'e' ya da salyangoz kıvrımı gibi okunuyor, jenerik"),
    "2-bulusma": ("2. SIRA", "güçlü ve 16 px'te net; ama 'dalgalı karo' türü sık görülür"),
    "3-kurdele": ("ELENDİ", "yaprak / filiz / kelebek okunuyor, müzik bağı kayboluyor"),
    "4-mizrap": ("ELENDİ", "eğik hâli kahve çekirdeği, dik hâli konum pini gibi okunuyor"),
    "5-dalga-modulu": ("3. SIRA", "desen sistemi için iyi; tek başına şifreli, 16 px'te dağılıyor"),
    "6-kavusma": ("ELENDİ", "uçak ya da çatal gibi okunuyor"),
    "7-kayan-disk": ("ÖNERİLEN", "plak + dalga + hareket tek bakışta; 16 px'te net, rakiplere benzemiyor"),
    "8-orgu": ("ELENDİ", "oynatıcıdaki karıştır (shuffle) ikonuyla karışıyor"),
}

cw, ch = 590, 330
cols = 2
rows = (len(concepts.CONCEPTS) + 1) // 2
W = cw * cols + 30
top = 110
H = top + ch * rows + 300
im = Image.new("RGB", (W, H), "#16171C")
d = ImageDraw.Draw(im)
d.text((24, 20), "Flowy marka v3 · konsept karşılaştırması", fill="#fff", font=lib.font(34, True))
d.text((24, 66), "Her kartta: 512 koyu ve açık zemin, 32 ve 16 px, 16 px ×4 büyütme, uygulama ikonu. Kırmızı = elendi.",
       fill="#aaa", font=lib.font(17))
for i, c in enumerate(concepts.CONCEPTS):
    x = 15 + (i % cols) * cw
    y = top + (i // cols) * ch
    v, why = VERDICT[c.slug]
    killed = v == "ELENDİ"
    col = "#3A1E22" if killed else ("#1F3326" if v == "ÖNERİLEN" else "#1E2230")
    d.rounded_rectangle((x, y, x + cw - 15, y + ch - 15), 18, fill=col)
    d.text((x + 16, y + 12), c.title, fill="#fff", font=lib.font(22, True))
    d.text((x + 16, y + 42), f"{v}: {why}", fill="#FF8C8C" if killed else "#9FE3B0", font=lib.font(14))
    for j, (mode, bg) in enumerate((("dark", lib.BG_DARK), ("light", lib.BG_LIGHT))):
        t = Image.new("RGB", (180, 180), bg)
        m = lib.raster(c.mark_svg(mode, False, 160))
        t.paste(m, (10, 10), m)
        im.paste(t, (x + 16 + j * 190, y + 72))
    t = Image.new("RGB", (165, 180), lib.TB_DARK)
    for s, (px, py) in ((32, (14, 14)), (16, (60, 22))):
        m = lib.raster(c.mark_svg("dark", True, s))
        t.paste(m, (px, py), m)
    b = Image.new("RGBA", (16, 16), lib.TB_DARK)
    b.alpha_composite(lib.raster(c.mark_svg("dark", True, 16)))
    t.paste(b.resize((64, 64), Image.NEAREST), (92, 6))
    ic = lib.raster(c.icon_svg(96))
    t.paste(ic, (34, 78), ic)
    im.paste(t, (x + 396, y + 72))
# önerilen kilit
y = top + rows * ch
rec = [c for c in concepts.CONCEPTS if c.slug == "7-kayan-disk"][0]
word = wm.Wordmark(wght=600)
for j, mode in enumerate(("dark", "light")):
    g, defs, w, h = rec.lockup(word, mode, 120)
    bg = lib.BG_DARK if mode == "dark" else lib.BG_LIGHT
    x = 15 + j * cw
    d.rounded_rectangle((x, y, x + cw - 15, y + 270), 18, fill=bg)
    lk = lib.raster(lib.svg_doc(g, int(w) + 2, h, f"0 0 {w+2:.1f} {h}", None, defs))
    im.paste(lk, (x + (cw - 15 - lk.width) // 2, y + 50), lk)
    d.text((x + 20, y + 214), "Önerilen kilit: 7 · Kayan Plak + 'flowy' (Unbounded SemiBold, OFL, wy bağı)",
           fill="#888" if mode == "dark" else "#555", font=lib.font(14))
im.save(os.path.join(lib.V3, "overview.png"))
print("ok")
