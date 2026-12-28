# Flowy marka kimliği

Bu belge Flowy'nin logosunu, uygulama ikonunu ve kelime işaretini tanımlar. Dosyalar `assets/brand/` altındadır. Arayüz renkleri ve tipografi için ana kaynak `docs/design/flowy-ui-brief.md` belgesidir.

## 1. İşaret: "Kayan Plak", "Gün batımı" renkleriyle

Bir plak dalga biçimli bir kesikle ikiye ayrılır ve iki yarısı ters yönlere kayar. Tek ve sabit bir logo vardır: günün saatine göre değişmez, ikon seçici yoktur. Taslak süreci `docs/design/brand-v3.md` belgesindedir.

**Yarıların yatay kayması kaldırılmaz ve azaltılmaz.** İşareti Pepsi küresinden ayıran budur.

## 2. Yapı (512 × 512 ızgara)

Disk yarıçapı 176, dalga genliği 46, dalga boyu 512'dir. Üst yarı sola, alt yarı sağa kayar.

| Çeşit | Kayma | Boşluk | Kullanım |
|---|---|---|---|
| Normal | 48 | 30 | Renkli işaret, 33 px ve üstü; kilit |
| Küçük | 44 | 50 | 32 px ve altı, bildirim simgesi, boş durumlar |
| Tek renk | 48 | 40 | Paylaşım kartı, mini oynatıcı, Android tek renk ikonu |

Yollar pişmiştir: maske, `clipPath` ve grup dönüşümü yoktur, çünkü Android VectorDrawable maske desteklemez. Geometrinin tek kaynağı `assets/brand/source/mark.py` dosyasıdır.

## 3. Kelime işareti

`flowy`, küçük harf ve elle çizilmiş tek kalınlıkta (30 birim) harflerden oluşur. Font kullanılmaz. Kilitte işaret 520 birim genişliktedir, kelimeyle arasında 105 birim boşluk vardır ve dikeyde kelimenin çıkıntı–iniş aralığına ortalanır.

## 4. Renk

| Kullanım | Renk |
|---|---|
| Üst yarı, koyu zemin | `#FF5F7E` → `#FF8A66` (çapraz) |
| Alt yarı, koyu zemin | `#FFA94D` → `#FFD788` (çapraz) |
| Üst yarı, açık zemin | `#D6245A` → `#DC4A2C` |
| Alt yarı, açık zemin | `#C65A12` → `#BA750C` |
| İkon zemini | `#3A1430` → `#1E0A1C` (dikey) |
| Kelime | Koyu zeminde `#F2F1EE`, açık zeminde `#0E0F13` |
| Arayüz vurgusu | Mercan `#FF8A72` |
| Tek renk | `currentColor` |

Açık zemin renkleri `#F4F1EB` üstünde en az 3,3:1 karşıtlık verir; koyu zemin renkleri açık zeminde kullanılmaz. Kehribar `#E6B980` marka rengi değildir. Ayarlarda seçilebilir bir vurgu ve uyarı rengi olarak kalır.

## 5. Uygulama ikonu

- `icon/flowy.ico`: 16, 24, 32, 48, 64, 128 ve 256 px. Her boyut SVG'den doğrudan çizilir. İşaret 48 px ve üstünde %82, 32 px'te %92, 24 px ve altında %95 ölçektedir; 32 px ve altında küçük çeşit kullanılır. 24 px ve altında karo kenar payı bırakmaz, böylece kenarı bulanmaz.
- `icon/flowy-{512,256,128,64,32,16}.png`, kaynak `icon/flowy-icon.svg` ve `icon/flowy-icon-small.svg`. Discord `flowy-128.png` dosyasını GitHub'dan okur, adı değişmez.
- Android: uyarlanır ikonun zemini geçişlidir, işaret 33 dp yarıçaplı güvenli dairenin içindedir. Eski sürümler için `mipmap-*` PNG'leri de üretilir.

## 6. Boşluk ve en küçük boyut

- **Güvenli alan:** her yanda işaret yüksekliğinin en az %25'i.
- **En küçük boyut:** işaret tek başına 16 px, kilit 96 px genişlik.
- İşaret döndürülmez, ana hatla çizilmez, iki yarının renkleri yer değiştirmez.

## 7. Yılın izi

Yıl kartı, yıl hikâyesi ve ay kartındaki iz işaretin aynı geometrisini tek ve kesintisiz bir çizgi olarak izler. Ocak üst yarının sol ucunda başlar, üst yayı saat yönünde dolaşır, ortadaki dalgadan geri döner, alt yayı dolaşıp aralıkta sağ uçta biter. Yarıların kayması korunur. Yaydan dalgaya dönüş 52 birim yarıçaplıdır; dönüşün içindeki gün çizgileri komşularına değmeyecek kadar kısalır. Kaynağı `crates/flowy-app/src/cards/trace.rs` dosyasıdır; `mark.py` içindeki yarıçap, kayma veya dalga değişirse orası da değişir.

## 8. Yeniden üretim

`python assets/brand/source/build.py .` şunların tümünü yazar: `assets/brand/`, `crates/flowy-app/ui/brand/`, Android ikonları ve README bannerlarındaki kilit. `resvg-py`, `Pillow` ve sosyal önizleme için Windows'taki Segoe UI gerekir.

## 9. Tarihçe

### Önceki işaret: "Dalga sırtı f" (v2-c)

Küçük harf bir **f**, tek bir su hareketi olarak çizilir. Soldan gelen düz bir **su çizgisi** gövdeye yumuşak bir kavisle bağlanır ve yukarı çıkar. Gövdenin üstündeki kanca bir **dalga sırtı** gibi öne doğru devrilir ve açık bir dudakla biter. Kapalı bir iç alan yoktur. Gövde taban çizgisine kadar iner, böylece işaret f olarak okunur. Tek bir fikir iki biçimde okunur: "flowy"nin baş harfi ve durgun sudan yükselip kıvrılan bir dalga. Sakin, yuvarlak uçlu, tek kalınlıkta çizgiler kullanır. Bu çizgiler arayüzdeki Lucide ikonlarının ince çizgili diliyle uyumludur.

#### Birinci tur (`assets/brand/concepts/overview.png`)

Bu sayfa üç konsepti 512, 64, 32 ve 16 px'te gösterir. Hepsi koyu (`#0E0F13`) ve açık (`#F5F3EF`) zeminde yer alır, 32 ve 16 px ayrıca büyütülmüştür.

| Konsept | Fikir | Karar |
|---|---|---|
| 1 · Dalga sırtı f | Kancası dalga gibi kıvrılan f | Yön olarak seçildi, ikinci turda düzeltildi (aşağıda). |
| 2 · Akıntı damlası | İçinden negatif boşlukla S biçiminde bir akıntı geçen dolu damla | Elendi. Su şirketi ve hava durumu ikonlarına fazla yakın (jenerik), müzikle bağı zayıf, 16 px'te iki parçaya bölünüyor. |
| 3 · Tek çizgi ilmek | Yataydan yükselip ilmek atan ve yeniden yataya dönen tek çizgi (el yazısı l) | Elendi. İmza veya kurdele süsü gibi okunuyor, ilmeğin içi 16 px'te kapanıyor. |

Ara turda elenenler: albüm kapağının ana hattından akan çizgi (a/q harfi gibi okundu), "kavuşma y" (sıradan bir y'ye dönüştü) ve el yazısı tek çizgi f (alt ilmeği dolup leke gibi göründü).

#### İkinci tur (`assets/brand/concepts/overview-v2.png`)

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

### v2 için incelenen referanslar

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
