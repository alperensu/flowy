# Flowy marka kimliği

Bu belge Flowy v2'nin logosunu, uygulama ikonunu ve kelime işaretini tanımlar. Dosyalar `assets/brand/` altındadır. Arayüz renkleri ve tipografi için ana kaynak `docs/design/flowy-ui-brief.md` belgesidir.

## 1. Seçilen işaret: "Dalga sırtı f" (v2-c)

Küçük harf bir **f**, tek bir su hareketi olarak çizilir. Soldan gelen düz bir **su çizgisi** gövdeye yumuşak bir kavisle bağlanır ve yukarı çıkar. Gövdenin üstündeki kanca bir **dalga sırtı** gibi öne doğru devrilir ve açık bir dudakla biter. Kapalı bir iç alan yoktur. Gövde taban çizgisine kadar iner, böylece işaret f olarak okunur. Tek bir fikir iki biçimde okunur: "flowy"nin baş harfi ve durgun sudan yükselip kıvrılan bir dalga. Sakin, yuvarlak uçlu, tek kalınlıkta çizgiler kullanır. Bu çizgiler arayüzdeki Lucide ikonlarının ince çizgili diliyle uyumludur.

### Birinci tur (`assets/brand/concepts/overview.png`)

Bu sayfa üç konsepti 512, 64, 32 ve 16 px'te gösterir. Hepsi koyu (`#0E0F13`) ve açık (`#F5F3EF`) zeminde yer alır, 32 ve 16 px ayrıca büyütülmüştür.

| Konsept | Fikir | Karar |
|---|---|---|
| 1 · Dalga sırtı f | Kancası dalga gibi kıvrılan f | Yön olarak seçildi, ikinci turda düzeltildi (aşağıda). |
| 2 · Akıntı damlası | İçinden negatif boşlukla S biçiminde bir akıntı geçen dolu damla | Elendi. Su şirketi ve hava durumu ikonlarına fazla yakın (jenerik), müzikle bağı zayıf, 16 px'te iki parçaya bölünüyor. |
| 3 · Tek çizgi ilmek | Yataydan yükselip ilmek atan ve yeniden yataya dönen tek çizgi (el yazısı l) | Elendi. İmza veya kurdele süsü gibi okunuyor, ilmeğin içi 16 px'te kapanıyor. |

Ara turda elenenler: albüm kapağının ana hattından akan çizgi (a/q harfi gibi okundu), "kavuşma y" (sıradan bir y'ye dönüştü) ve el yazısı tek çizgi f (alt ilmeği dolup leke gibi göründü).

### İkinci tur (`assets/brand/concepts/overview-v2.png`)

Birinci turdaki f'nin üç sorunu vardı:

- 180° iç kıvrım kapanıp "fp" ya da koç boynuzu gibi okunuyordu.
- Solda uzun, sağda kısa olan yatay çizgi "+" gibi duruyordu.
- İşaret üstte ağır ve sola kaymıştı.

Dört çeşit denendi. Sayfada her çeşit 512, 64, 32 ve 16 px'te koyu ve açık zeminde yer alır. Yanında ikon karolu ve karosuz hâliyle 32 ve 16 px'te koyu (`#202020`) ve açık (`#F3F3F3`) görev çubuğu üstünde gösterilir.

| Çeşit | Karar |
|---|---|
| v2-a: kıvrım 130°, düz çubuk gövdeden kıvrımın altına | Elendi. Çubuk ile kanca bir kutu kapatıyor, "₣" (frank işareti) gibi okunuyor. |
| v2-b: kıvrım 100°, sağa incelen su çizgisi | Elendi. Aynı kutu ve "₣" okuması var, incelen uç 16 px'te kayboluyor. |
| **v2-c: soldan su çizgisi gövdeye kavisle bağlanıp yukarı çıkar, sırt 120° açık biter** | **Seçildi.** Kapalı iç alan yok, "+" yok. Su çizgisi, gövde ve sırt tek bir akış olarak okunuyor, 16 px'te f kalıyor. |
| v2-d: çubuk gövdeden kavisle sağa akar | Elendi. "E" ya da "Ꞓ" gibi okunuyor. |

Koordinatör çubuğun sağa, sırtın altına uzanmasını da önerdi. Bu yön (a, b, d) denendi. Üçünde de çubuk ile kanca arasında kapalı bir alan oluştu ve harf "₣/E"ye döndü. Önerinin öbür yarısı ise uygulandı: su çizgisi gövdeye tek akışla bağlanıp sırta çıkıyor.

## 2. Yapı (512 × 512 ızgara)

İşaret ilk olarak bir tasarım ızgarasında kuruldu, sonra merkezlenip ölçeklendi. Son SVG koordinatları pişirilmiştir (`flowy-mark.svg`).

- **Tasarım ızgarası** (ölçek 1):
  - Çizgi kalınlığı **52**, uçlar ve birleşimler yuvarlak.
  - Gövde: x = 196, y 470'ten 200'e.
  - Kanca: yarıçapı **118** olan yarım çember, (432, 200) noktasına iner.
  - Sırt: yarıçapı **52** (bir çizgi kalınlığı) olan yay, en sağ noktadan saat yönünde **120°** döner ve sola-yukarı bakan açık bir dudakla biter. Kapalı iç alan oluşmaz.
  - Su çizgisi: y = 352'de x 60'tan gelir ve yarıçapı **64** olan bir kavisle gövdeye teğet bağlanır.
  - Gövde, kanca ve sırt tek yoldur. Su çizgisi gövdenin içinde biten ikinci bir yoldur, böylece birleşim yerinde dikiş görünmez.
- **Optik merkezleme:** çizilmiş görüntünün sınır kutusu ölçülür. Büyük kenar tuvalin **%80**'ine (410 px) ölçeklenir ve kutu tuvalin tam ortasına taşınır. Her yanda eşit boşluk kalır (yatayda 58–454, dikeyde 51–461). Son dosyada çizgi kalınlığı 48,4'tür.
- **Küçük boyut çeşidi** (`flowy-mark-small.svg`): tasarım ızgarasında çizgi 64. İkonun 16–24 px karelerinde 72, 32 px'te 64 kullanılır. Böylece sırtın açıklığı ve su çizgisiyle gövde arasındaki boşluk kapanmaz.

## 3. Kelime işareti

`flowy`, küçük harf ve **elle çizilmiş tek kalınlıkta** harflerden oluşur. Font kullanılmadı, tüm harfler SVG yolu olduğu için font lisansı gerekmez. Kurallar işaretle aynıdır: yuvarlak uç, sabit çizgi (30 birim), geometrik yaylar.

- Taban çizgisi 0, x-yüksekliği 180, çıkıntı 300, iniş 115.
- **f**: gövde ve 70 birimlik kanca (120° yay). Dalga sırtı ve su çizgisi yalnız işarete özeldir, kelime işaretinde tekrar edilmez. Yatay çizgi x-yüksekliğindedir.
- **l**: taban çizgisinde sağa akan 46 birimlik yayla biter. Bu, kelime içindeki "akış" ayrıntısıdır ve o harfine doğru yol verir.
- **o**: 90 birim yarıçaplı tam çember. **w**: yuvarlak birleşimli sivri biçim (orta tepe 165'te). **y**: düz kollar, iniş sola uzar.
- Kilit (işaret ve kelime): kilitte işaret daha ince çizilir (tasarım ızgarasında 44), böylece kelimeye göre ağırlığı dengelenir. İşaretin yüksekliği kelimenin çıkıntı-iniş aralığına (440 birim) eşitlenir. İşaret ile kelime arasında 130 birim boşluk bulunur. İşaretin dikey merkezi bu aralığın ortasına hizalıdır.

## 4. Renk

| Kullanım | Renk |
|---|---|
| İşaret, koyu zemin (varsayılan) | Kehribar `#E6B980` (arayüzün varsayılan vurgusu) |
| İşaret, açık zemin | Koyu kehribar `#9C6A2C` |
| Kelime, koyu zemin | Sıcak beyaz `#F2F1EE` |
| Kelime, açık zemin | Mürekkep `#0E0F13` |
| Tek renk | `currentColor` (`flowy-mark-mono.svg`, `flowy-wordmark-mono.svg`). Siyah, beyaz veya herhangi bir düz renk. |
| İkon karosu | `#17181E` dolgu ve üst kenarda saç teli cam parıltısı (`#FFFFFF` %22 → %6), arayüzdeki yüzen panel kenarıyla aynı dil |

Açık kehribar (`#E6B980`) açık zeminde kullanılmaz, kontrastı yetersizdir. İşaret gradyanla, gölgeyle veya parıltıyla kullanılmaz.

## 5. Uygulama ikonu

Windows görev çubuğu açık da olabilir, koyu da. `overview-v2.png` sayfasının sağında karolu ve karosuz ikon, 32 ve 16 px'te `#202020` ve `#F3F3F3` görev çubuğu üstünde karşılaştırılır. Karosuz işaret iki zeminde de okunur, ancak bunun için renginin zemine göre değişmesi gerekir: koyu zeminde açık kehribar, açık zeminde koyu kehribar. Tek bir .ico dosyası görev çubuğunun temasını bilemez. Açık kehribar açık zeminde zayıf kalır. Bu yüzden ikon, işareti koyu mürekkep bir karo üstünde taşır ve her iki zeminde aynı kontrastı verir. Karo düz renktir, gradyan dolgu yoktur. Yalnız arayüzdeki cam panellerin 1 px kenar parıltısını tekrarlar.

- `assets/brand/icon/flowy.ico`: 16, 24, 32, 48, 64, 128 ve 256 px. Her boyut SVG'den doğrudan çizildi, büyük boyuttan küçültülmedi. İşaretin karo içindeki doluluğu ve tasarım ızgarasındaki çizgi kalınlığı boyuta göre değişir: 16–24 px'te %68 doluluk ve 72 kalınlık, 32 px'te %68 ve 64, 48 px ve üstünde %62 ve 52.
- `icon/flowy-{512,256,128,64,32,16}.png`, kaynak `icon/flowy-icon.svg` ve `icon/flowy-icon-small.svg`.
- İkon uygulamaya bağlanmadı. Bağlama işi `crates/flowy-app` tarafındadır.

## 6. Boşluk ve en küçük boyut

- **Güvenli alan:** işaretin her yanında en az **işaret yüksekliğinin %25'i kadar** boşluk bırakılır. Kilitte bu boşluk kilidin tamamının dışında uygulanır.
- **En küçük boyut:** işaret tek başına 16 px. 32 px ve altında `flowy-mark-small.svg` kullanılır. Kilit en az **96 px genişlik** olmalıdır, daha küçükte yalnız işaret kullanılır.
- İşaret döndürülmez, eğilmez, ana hatla çizilmez, kıvrım kesilmez, renkleri yer değiştirmez (kelime kehribar, işaret beyaz olmaz).

## 7. Diğer dosyalar

- `assets/brand/social-preview.png` (1280×640): koyu, kapak tonlu oda zemini (kehribar ve gül renginde iki hafif ışık, üstünde arayüzdeki gibi aşağı doğru koyulaşan mürekkep örtü), ortada kilit ve "Reklamsız, hafif, akıcı müzik." sloganı. Slogan Segoe UI ile rasterleştirildi, font dosyası dağıtılmıyor.
- `assets/brand/png/`: son işaretin koyu ve açık zeminde 512/64/32/16 render'ları ve kilit PNG'leri.
- `assets/brand/source/`: tüm SVG ve PNG'leri yeniden üreten Python betikleri (`python build.py <repo>`; `resvg-py` ve `Pillow` gerekir, sosyal önizleme ile özet tablosu için Windows'taki Segoe UI fontlarını kullanır).

## 8. İncelenen referanslar

Bu oturumda canlı okunanlar (metin olarak, görsel inceleme yapılmadı):

- **Benifex logosu** (DesignRush vaka sayfası): elle çizilmiş, kurdele gibi ilmek atan tek çizgili bir "B" harfi, vektörde birkaç çapa noktasından geçen tek yol. Aldığımız: rahat görünen ama altında geometrik mantık olan tek çizgi.
- **The Long Sentence kimliği** (Contra vaka sayfası): sürekli çizgi işaret en güçlü öğe, tipografi geri planda, işaret ve kelime arasında her ölçekte sabit bir ilişki var. Aldığımız: sade kelime işareti ve sabit kilit oranı.
- **Apple Design Awards 2026 duyurusu** (apple.com newsroom): ikonlar metinde anlatılmıyor, yalnız tek odaklı, kendi temasına bağlı görseller öne çıkıyor.
- Apple HIG "App icons" sayfası metin olarak gelmedi. Oradan bildiğimiz ilkeler (tek odak noktası, küçük boyutta okunurluk, ikonda metin olmaması) aşağıdaki gibi bellekten alınmıştır.

Bellekten tarif edilenler (bu oturumda açılıp bakılmadı):

- **Airbnb "Bélo"**: tek bir yolun birden çok anlamı (konum, kalp, A) taşıması. Aldığımız: harf ve imgenin tek çizgide birleşmesi.
- **Arc Browser ikonu**: yumuşak, kendi üstüne dönen tek kurdele biçimi. Aldığımız: kıvrımın sakinliği. Almadığımız: renkli gradyan.
- **Linear**: ölçülü, tutarlı geometri ve ayrıntısız bir işaret.
- **Things 3 ve Overcast ikonları**: tek odak, sade karo, küçük boyutta güçlü siluet.

Yasak liste kontrolü (müzik notası, kulaklık, daire içinde oynat üçgeni, ekolayzer, bütün fikri oluşturan ses dalgası, plak, Spotify çizgileri, fikirsiz gradyan, gradyan karoda F, gölge ve kabartma, bilinen markalar): seçilen işaret hiçbirini kullanmıyor. Karo düz renk, gradyan dolgu yok. Ancak "karoda harf" çizgisine yakın durduğumuz kabul edilmeli; karo yalnızca uygulama ikonunda kullanılır. Bu yakınlığı karonun düzlüğü ve işaretin kendi fikri dengeliyor.
