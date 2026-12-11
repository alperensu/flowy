# Flowy marka kimliği

Bu belge Flowy v2'nin logosunu, uygulama ikonunu ve kelime işaretini tanımlar. Dosyalar `assets/brand/` altındadır. Arayüz renkleri ve tipografi için ana kaynak `docs/design/flowy-ui-brief.md` belgesidir.

## 1. Seçilen işaret: "Dalga sırtı f"

Küçük harf bir **f**. Gövde yukarı çıkar, kanca bir dalga sırtı gibi öne kıvrılır ve kendi içine döner. Yatay çizgi kısa bir sağ uçla gövdeyi keser, sola doğru uzayarak bir su çizgisi gibi durur. Tek bir fikir iki biçimde okunur: "flowy"nin baş harfi ve kıyıya varmadan kıvrılan bir akıntı. Sakin, yuvarlak uçlu, tek kalınlıkta çizgiler kullanır. Bu çizgiler arayüzdeki Lucide ikonlarının ince çizgili diliyle uyumludur.

`assets/brand/concepts/overview.png` dosyası üç konsepti 512, 64, 32 ve 16 px boyutlarında gösterir. Hepsi koyu (`#0E0F13`) ve açık (`#F5F3EF`) zeminde, 32 ve 16 px ayrıca büyütülmüş olarak yer alır.

| Konsept | Fikir | Karar |
|---|---|---|
| 1 · Dalga sırtı f | Kancası dalga gibi kıvrılan f, su çizgisi olarak uzayan yatay çizgi | **Seçildi.** 16 px'te bile f olarak okunuyor, fikri tek bakışta anlaşılıyor, yasak listesindeki hiçbir şeye benzemiyor. |
| 2 · Akıntı damlası | İçinden negatif boşlukla S biçiminde bir akıntı geçen dolu damla | Elendi. Su şirketi ve hava durumu ikonlarına fazla yakın (jenerik), müzikle bağı zayıf, 16 px'te iki parçaya bölünüyor. |
| 3 · Tek çizgi ilmek | Yataydan yükselip ilmek atan ve yeniden yataya dönen tek çizgi (el yazısı l) | Elendi. Zarif ama imza veya kurdele süsü gibi okunuyor, ilmeğin içi 16 px'te kapanıyor, "flowy" ile bağı dolaylı. |

Ara turda elenenler: albüm kapağının ana hattından akan çizgi (a/q harfi gibi okundu) ve iki kolun tek kuyrukta birleştiği "kavuşma y" (sıradan bir y'ye dönüştü). El yazısı tek çizgi f de denendi. Alt ilmeği dolup leke gibi göründüğü için bırakıldı.

### Bilinen risk
Kancanın iç kıvrımı, f ile birlikte büyük boyutta hafif bir "fp" ya da koç boynuzu çağrışımı yapabilir. Kıvrımın yarıçapı, sayaç (iç boşluk) en az bir çizgi kalınlığında kalacak biçimde seçildi. Daha az kıvrım ise dalga fikrini kaybettiriyor. Kullanıcı geri bildirimine göre kıvrım açısı 180°'den yaklaşık 140°'ye indirilebilir.

## 2. Yapı (512 × 512 ızgara)

- Çizgi kalınlığı **52**, uçlar ve birleşimler yuvarlak.
- Gövde: x = 196, y 208 → 432.
- Kanca: merkezi (318, 208), yarıçapı **122** olan yarım çember. Gövdenin üstünden sağa, (440, 208) noktasına iner.
- Kıvrım: merkezi (378, 208), yarıçapı **62** (yaklaşık R/2) olan yarım çember. İçeri döner ve (316, 208) noktasında yukarı bakan yuvarlak uçla biter. Kıvrım ile kanca arasındaki iç boşluk ve kıvrım ile gövde arasındaki boşluk en az 52 birimdir (bir çizgi kalınlığı).
- Yatay çizgi: y = 316, x 72 → 232. Sol kol uzun (su çizgisi), sağ uç gövdeden 36 birim taşar.
- Görsel sınır kutusu x 46–466, y 60–458. Işaretin merkezi tuvalin ortasındadır ve tuvalin yaklaşık %80'ini doldurur.
- Küçük boyut çeşidi (`flowy-mark-small.svg`, ikonun 16–32 px karesi): çizgi 64 (ikonda 16–24 px için 70), kıvrım yarıçapı 58. Böylece küçük piksel ızgarasında kıvrım iç boşluğu kapanmaz.

## 3. Kelime işareti

`flowy`, küçük harf ve **elle çizilmiş tek kalınlıkta** harflerden oluşur. Font kullanılmadı, tüm harfler SVG yolu olduğu için font lisansı gerekmez. Kurallar işaretle aynıdır: yuvarlak uç, sabit çizgi (30 birim), geometrik yaylar.

- Taban çizgisi 0, x-yüksekliği 180, çıkıntı 300, iniş 115.
- **f**: gövde ve 70 birimlik kanca (120° yay). Kıvrım yalnız işarete özeldir, kelime işaretinde tekrar edilmez. Yatay çizgi x-yüksekliğindedir.
- **l**: taban çizgisinde sağa akan 46 birimlik yayla biter. Bu, kelime içindeki "akış" ayrıntısıdır ve o harfine doğru yol verir.
- **o**: 90 birim yarıçaplı tam çember. **w**: yuvarlak birleşimli sivri biçim (orta tepe 165'te). **y**: düz kollar, iniş sola uzar.
- Kilit (işaret ve kelime): işaret 1,04 ölçeklidir ve kilitte 44 kalınlıkta çizilir, böylece kelimeye göre ağırlığı dengelenir. İşaret ile kelime arasında 130 birim boşluk bulunur. İşaretin dikey merkezi, kelimenin çıkıntı-iniş aralığının ortasına hizalıdır.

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

Windows görev çubuğu açık da olabilir, koyu da. Çıplak kehribar işaret açık görev çubuğunda kayboluyor (16, 24 ve 32 px'te `#202020` ve `#F3F3F3` üzerinde denendi). Bu yüzden ikon, işareti koyu mürekkep bir karo üstünde taşır. Karo düz renktir, gradyan dolgu yoktur. Yalnız arayüzdeki cam panellerin 1 px kenar parıltısını tekrarlar.

- `assets/brand/icon/flowy.ico`: 16, 24, 32, 48, 64, 128 ve 256 px. Her boyut SVG'den doğrudan çizildi, büyük boyuttan küçültülmedi. 16–24 px'te 70 kalınlık ve 0,70 ölçek, 32 px'te 64 ve 0,66, 48 px ve üstünde 52 ve 0,62 kullanılır.
- `icon/flowy-{512,256,128,64,32,16}.png`, kaynak `icon/flowy-icon.svg` ve `icon/flowy-icon-small.svg`.
- İkon uygulamaya bağlanmadı. Bağlama işi `crates/flowy-app` tarafındadır.

## 6. Boşluk ve en küçük boyut

- **Güvenli alan:** işaretin her yanında en az **kanca yarıçapı kadar** (R = 122/512, yaklaşık işaret yüksekliğinin %30'u) boşluk bırakılır. Kilitte bu boşluk kilidin tamamının dışında uygulanır.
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

Yasak liste kontrolü (müzik notası, kulaklık, daire içinde oynat üçgeni, ekolayzer, dalga çizgisi, plak, Spotify çizgileri, fikirsiz gradyan, gradyan karoda F, gölge ve kabartma, bilinen markalar): seçilen işaret hiçbirini kullanmıyor. Karo düz renk, gradyan dolgu yok. Ancak "karoda harf" çizgisine yakın durduğumuz kabul edilmeli. Bu yakınlığı karonun düzlüğü ve işaretin kendi fikri dengeliyor.
