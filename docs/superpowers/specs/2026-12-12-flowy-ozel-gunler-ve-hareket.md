# Flowy: özel günler ve hareket tasarımı

Tarih: 2026-12-12. Durum: kullanıcı isteği ("özel günlere özel şeyler olsun, Türk milli bayramlarına özel; insanların 'oha bunu nasıl düşünmüşler' diyeceği animasyonlar"). Bu belge Görev 8 (sayfalar) bittikten sonraki arayüz işlerinin bağlayıcı kaynağıdır.

## 1. Genel ilkeler

- Etkiler müziğin önüne geçmez: ince, kısa, bağlama uygun. Okunabilirlik ve tıklanabilirlik hiçbir etkide bozulmaz.
- Her etki Ayarlar > Görünüm altında kapatılabilir: "Özel gün süslemeleri" (varsayılan açık) ve "Hareketi azalt" (Windows'un animasyon ayarını da izler).
- Hafif mod (yazılım çizici) açıkken parçacık etkileri kapalıdır; yalnızca renk ve statik süsleme kalır.
- Bütçe: etki çalışırken boşta CPU artışı tek çekirdekte ≤ %2, bellek artışı ≤ 8 MB. Pencere küçültülmüş ya da görünmezken tüm animasyon zamanlayıcıları durur.
- Tarihler yerel saatle hesaplanır. Dini bayram tarihleri elle uydurulmaz: Diyanet'in yayımladığı takvimden doğrulanan bir tablo kullanılır (kaynak bağlantısı kodda yorum olarak), tabloda olmayan yıl için o bayram etkisi gösterilmez.

## 2. Özel günler takvimi

| Gün | Tarih | Ton | Etki |
|---|---|---|---|
| Yılbaşı | 20 Aralık – 1 Ocak | neşeli | Oynatma çubuğunun üst kenarına ve kenar çubuğuna hafif kar yağar; kar tanecikleri çubuğun üst kenarında birikir, fare geçince dağılır. 31 Aralık 23:59:50'de geri sayım, 00:00'da vurgu renginde kısa bir havai fişek patlaması (yalnız uygulama açıksa, bir kez). |
| 23 Nisan, Ulusal Egemenlik ve Çocuk Bayramı | 23 Nisan | neşeli | Kenar çubuğu logosunun yanında küçük Türk bayrağı; oynat düğmesine basınca renkli kâğıt (konfeti) kısa patlaması; selamlama metni. |
| 19 Mayıs, Atatürk'ü Anma, Gençlik ve Spor Bayramı | 19 Mayıs | coşkulu | Bayrak dalgalanması (kenar çubuğu başlığında, ince); ilerleme çubuğu kırmızı-beyaz. |
| 15 Temmuz, Demokrasi ve Milli Birlik Günü | 15 Temmuz | ağırbaşlı | Yalnız küçük bayrak ve selamlama metni; şenlik etkisi yok. |
| 30 Ağustos, Zafer Bayramı | 30 Ağustos | coşkulu | Bayrak + ilerleme çubuğu kırmızı-beyaz; açılışta kısa defne çelengi çizim animasyonu. |
| 29 Ekim, Cumhuriyet Bayramı | 28 Ekim 13:00 – 29 Ekim sonu | en coşkulu | Açılışta tam pencere üstünde 2 saniyelik ay-yıldız çizim animasyonu (doğru oranlarla), ardından kenar çubuğunda dalgalanan bayrak; 29 Ekim 19:23'te bir kez havai fişek. Vurgu rengi kırmızıya döner (kapağa bağlı renk yerine), ayardan "kapak rengini koru" seçilebilir. |
| 10 Kasım, Atatürk'ü Anma Günü | 10 Kasım | yas | Hiçbir şenlik etkisi yok. Tüm arayüz hafifçe soluklaşır (doygunluk düşer), kenar çubuğunda siyah kurdele ve "Saygı ve özlemle anıyoruz." 09:05'te çalan müzik 1 dakika yavaşça kısılır ve duraklar, ekranda saygı duruşu bildirimi çıkar; 1 dakika sonra kaldığı yerden devam eder. Bu davranış ayardan kapatılabilir ("10 Kasım 09:05 saygı duruşu", varsayılan açık). |
| Ramazan Bayramı | Diyanet tablosu (3 gün, arife dahil değil) | sıcak | Kenar çubuğunda hilal ve fener; arka plan ışığı sıcak altın tona kayar; "İyi bayramlar". |
| Kurban Bayramı | Diyanet tablosu (4 gün) | sıcak | Ramazan Bayramı ile aynı dil, farklı motif (fener yok, hilal + yıldız). |
| Sevgililer Günü | 14 Şubat | hafif | Beğen düğmesine basınca kalp parçacıkları normalden büyük ve pembe-kırmızı. |
| Anneler Günü / Babalar Günü | Mayıs'ın 2. pazarı / Haziran'ın 3. pazarı | hafif | Ana sayfada selamlama metni ve küçük çiçek / kravat motifi. |
| Flowy'nin doğum günü | kurulum yıldönümü | kişisel | "Flowy ile 1 yıl" kartı + o yılın en çok dinlenen şarkısını çalma önerisi (istatistiklerden). |
| Yılın Özeti dönemi | 1 – 31 Aralık | kişisel | Ana sayfada "2026 Özetin hazır" kartı (veri yetersizse kart gösterilmez). |

Türk bayrağı, Türk Bayrağı Kanunu ve Tüzüğü'ndeki oranlarla vektör olarak çizilir (yıldız ve hilal ölçüleri tüzükteki tablodan); renk #E30A17. Bayrak hiçbir zaman yere düşen, kırılan, ters dönen bir animasyonda kullanılmaz; yalnız dalgalanma ve beliriş.

Uygulamada test için gizli bir geliştirici bayrağı: `FLOWY_FAKE_DATE=2026-10-29T19:22:50` ortam değişkeni.

## 3. Hareket sistemi ("oha" anları)

Ortak altyapı: `Motion` jetonları (süre, yay sertliği, gecikme) tek yerde; tüm geçişler yay (spring) eğrisiyle; aynı anda en fazla bir büyük geçiş.

1. **Logo kendini çizer.** Uygulama açılırken tek çizgili Flowy logosu su çizgisinden başlayıp dalga sırtına kadar 700 ms'de çizilir, sonra kenar çubuğundaki yerine küçülerek uçar. (Logo tek çizgi olduğu için bu doğal ve özgün.)
2. **Müzikle nefes alan arayüz.** Ses motoru çalınan PCM'den ucuz bir zarf (RMS + vuruş tespiti, 30 Hz) çıkarır. Arka plan ışığı, oynat düğmesinin halesi ve kapak gölgesi vuruşlarla çok hafifçe nabız atar. Sessiz bölümlerde durur. Ayarlardan kapatılabilir.
3. **Kapaktan sayfaya uçuş.** Bir albüm/çalma listesi kapağına tıklayınca kapak bulunduğu yerden sayfa başlığındaki yerine büyüyerek uçar (paylaşılan öğe geçişi); geri dönünce geri uçar.
4. **Şarkı değişiminde renk akışı.** Yeni kapağın renkleri arka planda soldan sağa sıvı gibi akarak eskisinin yerini alır (düz geçiş yerine yönlü maske).
5. **Oynat ↔ duraklat şekil dönüşümü.** Üçgen iki çubuğa yay eğrisiyle biçim değiştirir.
6. **Beğen patlaması.** Kalp dolarken vurgu renginde 10–14 küçük parçacık saçılır, kalp hafifçe zıplar; beğeni kaldırılınca kalp içe doğru söner.
7. **İlerleme çubuğu dalga önizlemesi.** Fare ilerleme çubuğunun üstüne gelince çubuk ince bir ses dalgası şekline dönüşür (önceden hesaplanmış kaba dalga biçimi), fare gidince düz çizgiye geri yumuşar.
8. **Sözler karaoke dolumu.** Senkronlu sözlerde etkin satır kelime kelime soldan sağa vurgu rengiyle dolar, sıradaki satır yay eğrisiyle yukarı kayar.
9. **Kuyrukta fiziksel sürükleme.** Sürüklenen satır hafifçe büyür ve gölge kazanır, diğerleri yay eğrisiyle yer açar.
10. **Ses düğmesi.** Ses %0'a inince hoparlör simgesindeki dalgalar tek tek söner, %100'e çıkınca dalgalar dışa doğru yayılır.
11. **Bağlantı kesilince.** Oynatma çubuğundaki ilerleme çizgisi ince bir "nefes tutma" titreşimiyle bekler, bağlantı gelince akmaya devam eder (ani donma yerine).
12. **Kişilik etiketleri ve Yılın Özeti.** Hikâye ekranları arasında kapaklar 3B hissi veren bir yığın halinde kayar; sayılar sayaç gibi yukarı akar.

Her madde için kabul ölçütü: 1440 ve 900 genişlikte ekran kaydı (GIF), Hafif modda kapalı olduğu kanıtı, CPU ölçümü.

## 4. Sıra

1. Görev 8 bitince: hareket altyapısı (Motion jetonları, vuruş zarfı ses motorunda), madde 5, 6, 1, 3, 4.
2. Özel gün altyapısı (takvim modülü, tarih tablosu, geliştirici bayrağı), Yılbaşı ve 29 Ekim / 10 Kasım önce (Aralık ayında olduğumuz için Yılbaşı ilk yayında görünmeli).
3. Kalan hareket maddeleri ve kalan özel günler.
