# Flowy marka v3 (süreç belgesi; seçilen: 7 · Kayan Plak)

Kayan Plak, "Gün batımı" renkleriyle onaylandı ve `docs/design/brand.md` belgesinde tanımlıdır. v3 taslakları `assets/brand/v3/` altındadır. Karşılaştırma sayfası `assets/brand/v3/overview.png` dosyasıdır.

Sahibin istediği dört değişiklik:

1. Daha cesur, akılda kalan, müzik ve akış hissi veren bir biçim.
2. Kehribar dışında bir renk.
3. "f" harfi olmayan soyut bir sembol.
4. Yeniden tasarlanmış bir "flowy" kelime işareti.

## 1. Referanslar

Dribbble arama ve etiket sayfaları otomatik okumaya boş döndü. Tek tek shot sayfaları da açılmadı. Aşağıdaki Dribbble maddeleri yalnızca arama sonucundaki başlık ve açıklamadan çıkarıldı (**metinden**), görsellerine bakılmadı. "Görüldü" işaretli maddelerin içeriği okundu.

| # | Kaynak | Not |
|---|---|---|
| 1 | [Deezer, Koto yeniden markalama](https://www.creativeboom.com/work/kotos-refreshed-identity-for-music-platform-deezer-is-built-on-a-beating-heart/) (görüldü) | "Atan kalp" işareti, kalp atışı ile ritim arasında geçiş yapar. Mor renk. **Kaçınılacak:** kalp biçimi ve mor ağırlık. |
| 2 | [Apple Music, ses ile yapılan kimlik (Ekim 2026)](https://www.marketing-interactive.com/apple-music-makes-waves-with-new-identity-built-by-sound) (görüldü) | Titreşim, dalga ve kırılma ile biçimlenen nota ikonu, yanında kalın küçük harf SF Pro. **Kaçınılacak:** nota ve sıvı dalga yüzeyi. |
| 3 | [LogoLounge 2026 trend raporu](https://www.logolounge.com/trend/2026-logo-trend-report) / [GDUSA özeti](https://gdusa.com/features/logo-trends-report/?y=2026) (arama özeti) | Ana tema hareket. İşaretler dönmek, solmak ve davranmak için kuruluyor. |
| 4 | [ManyPixels 2026 trendleri](https://www.manypixels.co/blog/brand-design/logo-design-trends) (arama özeti) | Logo artık tek bir sabit işaret değil, ekrana göre uyum sağlayan bir sistem. |
| 5 | [Inkbot 2026 trendleri](https://inkbotdesign.com/logo-design-trends/) (arama özeti) | "Minimalizm trend değil, taktiktir." İşaret hareket edecek biçimde kurulur. |
| 6 | [Creative Bloq 2026 trendleri](https://www.creativebloq.com/design/logos-icons/these-logo-design-trends-will-define-2026) (görüldü, kısmi) | "Living logos" (canlı logolar): katılıktan esnekliğe geçiş. |
| 7 | [Awwwards Sound-Audio siteleri](https://www.awwwards.com/websites/sound-audio/) (görüldü, liste) | Örnek: [Garcy Studio, SOTD 04.12.2026](https://www.awwwards.com/sites/garcy-studio), [Daddy Yankee, SOTD 01.12.2026](https://www.awwwards.com/sites/daddy-yankee). Sesle ilgili güçlü siteler sesi tek bir hareket fikriyle taşıyor. |
| 8 | [Awwwards, Thirtysixstudio sonic identity](https://www.awwwards.com/inspiration/sound-music-sonic-identity-thirtysixstudio) (görüldü, metin) | Ses kimliği ile etkileşim birlikte tasarlanıyor. |
| 9 | [Awwwards, 3D audio visualizer (Matt DesLauriers)](https://www.awwwards.com/inspiration/3d-audio-visualizer-by-matt-deslauriers-2) (metinden) | Sesin hareketli görselleştirilmesi. |
| 10 | [Dribbble, C Audio Waves (B. Harbaruk)](https://dribbble.com/shots/25743215-C-Audio-Waves-Logo-Design-For-Sale) (metinden) | Harfe gömülmüş dalgalar. **Kaçınılacak tür:** harf + dalga. |
| 11 | [Dribbble, Loop Earplugs](https://dribbble.com/shots/16653886-Loop-Earplugs-Logo) (metinden) | Müzik ürünü için ambigram biçiminde döngü. |
| 12 | [Dribbble, Geometric M sound waves](https://dribbble.com/shots/25820420-Geometric-Letter-M-Logo-Design-Inspired-by-Sound-Waves) / [Music Wave M](https://dribbble.com/shots/15517226-Music-Wave-M-Letter-Logo) (metinden) | Sahnede en sık görülen klişe "harf + ses dalgası". Bu yüzden v3'te harf yok. |
| 13 | [Dribbble, sound-wave etiketi](https://dribbble.com/tags/sound-wave) (metinden) | 200'den fazla benzer dalga logosu var. Düz bir dalga çizgisi tek başına ayırt edici olmaz. |

Rakip işaretlerden kaçınılacak biçimler:

- Spotify: daire içinde üç yay.
- YouTube Music: halka içinde oynat üçgeni.
- Apple Music: nota.
- Tidal: dört elmas.
- Deezer: kalp atışı ve mor.
- SoundCloud: bulut ve çubuklar.
- Amazon Music: gülümseme oku, camgöbeği ve mor.

Bu yüzden v3'te düz camgöbeği ve mor ana renk olarak seçilmedi.

## 2. Konseptler ve karar

Her konsept klasöründe (`assets/brand/v3/<konsept>/`) şu dosyalar bulunur:

- İşaret: `mark-{dark,light,mono}.svg`, küçük boyut çeşidi `mark-small.svg`.
- Uygulama ikonu: `icon.svg` ve `png/icon-*.png` (16–512 px).
- PNG işaretler: `png/mark-{dark,light}-{512,64,32,16}.png`.
- Kilit (işaret + kelime): `lockup-*.svg`.
- `taskbar.png`: `#202020` ve `#F3F3F3` görev çubuğu, ×4 büyütme ile.
- `in-app-1440.png` ve `in-app-zoom.png`: kenar çubuğu logosu ile boş durum işareti değiştirilmiş ekran.
- `social-preview.png` (1280×640) ve `sheet.png`.

| Konsept | Karar | Neden |
|---|---|---|
| 1 · Salyangoz | Elendi | Küçük harf "e" ya da salyangoz kıvrımı gibi okunuyor, jenerik. Eski tek çizgi ilmeğin sorununu tekrarlıyor. |
| 2 · Buluşma | **2.** | Güçlü ve 16 px'te net. Ancak "dalgalı karo" sık görülen bir tür. |
| 3 · Kurdele | Elendi | Yaprak, filiz ya da kelebek gibi okunuyor. |
| 4 · Mızrap | Elendi | Dik hâli konum pini, eğik hâli kahve çekirdeği gibi okunuyor. |
| 5 · Dalga Modülü | **3.** | Desen sistemi olarak iyi. Tek başına şifreli kalıyor, 16 px'te dağılıyor. |
| 6 · Kavuşma | Elendi | Uçak ya da çatal gibi okunuyor. |
| **7 · Kayan Plak** | **Önerilen** | Aşağıya bakın. |
| 8 · Örgü | Elendi | Oynatıcıdaki karıştır (shuffle) düğmesiyle karışıyor. |

### Önerilen: 7 · Kayan Plak

Bir plak dalga biçimli bir kesikle ikiye ayrılır ve iki yarısı ters yönlere kayar. Plak, dalga ve hareket tek bakışta okunur. Harf, nota, kulaklık ve yay kullanmaz.

- **Küçük boyut:** Dolu ve kalın bir biçim olduğu için 16 px görev çubuğunda da okunur (`7-kayan-disk/taskbar.png`).
- **Renk:** "Mercan" geçişi.
  - Koyu zeminde `#FF5C8A` → `#FF9A5C`.
  - Açık zeminde `#D6245A` → `#D9591A`.
  - Kontrast koyu zeminde 5,5–9,2:1, açık zeminde 3,5–4,5:1. İkisi de grafik öğe için gereken 3:1'in üstünde.
  - Tek renk sürümü `currentColor` kullanır. Küçük boyutta geçiş tek renge iner.
- **Bilinen risk:** Tek renk ve simetrik çizildiğinde Pepsi küresine benzeyebilir. Bunu yarıların belirgin kayması önler (512 ızgarada 48 birim). Bu kayma kaldırılmamalı.

### Kelime işareti

- **Font:** [Unbounded](https://github.com/googlefonts/unbounded), SemiBold (wght 600). SIL Open Font License 1.1, metin `assets/brand/v3/source/OFL-Unbounded.txt` dosyasındadır. Harfler SVG yoluna çevrildi, kullanmak için font gerekmez.
- **Özelleştirme:**
  - Aralık sıkı (-18).
  - **"wy" bağı:** w'nin son kolu ile y'nin ilk kolu tepede birleşir, böylece kesintisiz bir salınım çizgisi oluşur.
  - Kuyruk denemesi elendi, çünkü jenerik bir "swoosh" gibi duruyordu.

## 3. Hareket (önerilen işaret)

İşaret iki yarım disk ve bir dalga kesik yolundan oluşur. Kesik, merkez çizgisi olarak çizilmiş tek bir yoldur. Bu yüzden çizilerek açılma (draw-on) yapılabilir.

1. **Açılış (yaklaşık 700 ms):**
   - 0–250 ms: Disk tek parça olarak %92'den %100 ölçeğe ve 0'dan 1 opaklığa gelir.
   - 150–450 ms: Dalga kesiği soldan sağa çizilir (maskedeki çizginin `stroke-dashoffset` değeri 1'den 0'a iner).
   - 400–700 ms: Üst yarı sola, alt yarı sağa 0'dan 48 birime kayar (ease-out, hafif yaylanma).
2. **Vuruş nabzı (çalarken, isteğe bağlı):** Her vuruşta yarılar arasındaki kayma 48 ile 56 birim arasında gidip gelir (yaklaşık 120 ms çıkış, 300 ms dönüş). Disk ölçeği 1,00 ile 1,03 arasında değişir. Duraklatınca 48'de durur. "Hareketi azalt" ayarı açıksa nabız kapanır, açılış yalnız opaklık geçişi olur.
3. **Jam (ileride):** İki yarı iki dinleyiciyi temsil eder. Bağlanma anında yarılar birbirine yaklaşıp yeniden ayrılır.

## 4. Yeniden üretme

```
# Unbounded[wght].ttf (google/fonts ofl/unbounded) bir klasöre indirilir
set FLOWY_FONT_DIR=<klasör>
python assets/brand/v3/source/build.py      # tüm konseptler
python assets/brand/v3/source/overview.py   # karşılaştırma sayfası
```

Gereken paketler: `resvg_py`, `Pillow`, `fontTools`. Ekran mockup'ı `docs/design/shots/logo-in-app-1440.png` dosyasının kopyasından üretilir, özgün dosya değiştirilmez.
