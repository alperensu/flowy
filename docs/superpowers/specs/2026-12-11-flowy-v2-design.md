# Flowy v2 — Tasarım Belgesi

Tarih: 2026-12-11 · Durum: taslak, onay bekliyor

## 1. Niyet ve neden

Flowy, açık kaynak bir Spotify alternatifi masaüstü müzik uygulamasıdır. Eski Flowy (Next.js + Electron, `alperensu/flowy`) referans değildir; v2 sıfırdan, Rust ile yazılır. Bu, sahibinin amatörce (hobi) yürüttüğü bir projedir; "daha mantıklı yol varsa onu kullanırız" esnekliği vardır.

Flowy'yi rakiplerinden (özellikle 51k yıldızlı Spotube: Kotlin/Compose, VLC, AGPL) ayıracak şey:
- **Tamamen Rust, çok az RAM, anında açılış.**
- **Çok akıcı (smooth) animasyonlar** ve **hafif glassmorphism** ile güzel bir arayüz.
- **Arkadaşlarla birlikte dinleme.**

## 2. Hedefler, hedef olmayanlar, başarısızlık sayılanlar

**Hedefler**
- YouTube Music'ten arama, sanatçı/albüm/çalma listesi gezme ve çalma.
- Kaynak bağımsız eklenti yapısı baştan hazır: YouTube Music, eklenti arayüzünü uygulayan yerleşik bir sağlayıcıdır.
- Oda koduyla birlikte dinleme (Jam).
- Düşük kaynak tüketimi (ölçülebilir hedefler §6'da).

**Hedef olmayanlar (şimdilik)**
- Mobil sürüm, web sürümü.
- Flowy'ye ait hesap sistemi, bulut senkronizasyonu (YouTube Music hesabı bağlama ise kapsamda, §6.2).
- Spotify/MusicBrainz/yerel dosya/Jellyfin sağlayıcıları (eklenti yapısı bunlara hazır olacak, yazımları sonraki aşama).
- Eski Flowy kodunu taşımak.

**Başarısızlık sayılanlar (teknik olarak çalışsa bile)**
- Takılan, 60 FPS altına düşen veya "web sayfası gibi" hissettiren animasyonlar.
- Electron sınıfı RAM tüketimi (yüzlerce MB).
- Spotify'ın adı, logosu veya görünüşünün kopyası olmak. Flowy kendi markasıdır.
- Spotube kodunun kopyalanması (AGPL; fikirlerinden öğrenmek serbest, kod kopyalanmaz).

## 3. Kısıtlar ve bilinen riskler

- **YouTube kullanım şartları:** YouTube'dan ses çekmek ToS'a aykırıdır; YouTube tarafındaki değişikliklerle ara ara bozulma ve repoya DMCA şikayeti riski kabul edildi. Bu yüzden YouTube erişimi tek bir sağlayıcı modülünde izole edilir; bozulduğunda yalnız o modül güncellenir.
- **Platform:** Önce Windows 11. Kod Linux/macOS'u engellemeyecek şekilde yazılır ama ilk sürümde yalnız Windows test edilir.
- **Slint sürümü:** 1.19.x (backdrop-blur 1.19.0 ile geldi). Bulanıklık yalnız **Skia** renderer'da güvenilir; Skia zorunlu.
- **Bulanıklık maliyeti:** Slint'in backdrop-blur'u Gaussian ve pahalı (slint-ui/slint#15248). "Hafif" glassmorphism bu yüzden ölçülü kullanılır (§5.3).
- **Ses formatı:** Symphonia Opus çözmez; YouTube'un AAC/m4a (itag 140 vb.) akışı kullanılır.

## 4. Yaklaşımlar (değerlendirilen ve seçilen)

**Arayüz çatısı**
| Seçenek | Artı | Eksi |
|---|---|---|
| **Slint (seçildi)** | Rust'a özgü, GPU çizimi, dilde yerleşik animasyon/geçiş, 1.19'dan beri `backdrop-blur`, olgun Windows desteği, canlı önizleme, düşük RAM | Web kadar serbest değil; blur pahalı |
| GPUI (Zed) | En akıcı/hızlı | Belge az, API kararsız, Windows yeni, eleman bulanıklığı yok (yalnız pencere Mica) |
| Tauri | Güzel arayüz en kolay, CSS backdrop-filter | WebView2 yüzünden 100–200 MB RAM; ana hedefe ters |

Sahibi Slint'i seçti.

**Müzik kaynağı**
- A) YouTube doğrudan · B) kaynak bağımsız eklentiler · C) yalnız kendi müziğin.
- Sahibinin kararı: **YouTube Music ile başla, eklenti yapısı baştan hazır olsun** (A'nın kullanıcı deneyimi + B'nin mimarisi).

**Eklenti teknolojisi** (benim kararım): WebAssembly (Extism veya doğrudan wasmtime). Gerekçe: herhangi bir dille yazılabilir, sandbox'lı, izin modeli kurulabilir. Lua daha hafif ama tek dile bağlar ve yalıtımı zayıf.

## 5. Tasarım

### 5.1 Genel mimari (Cargo workspace)

```
flowy/
├── crates/
│   ├── flowy-app/        # Slint arayüzü, giriş noktası, view-model'ler
│   ├── flowy-core/       # Kuyruk, çalma durumu, kütüphane, olay veriyolu
│   ├── flowy-audio/      # Akış indirme + symphonia çözme + cpal çıkışı
│   ├── flowy-plugin-api/ # Sağlayıcı trait'leri ve ortak modeller (eklenti sözleşmesi)
│   ├── flowy-plugin-host/# WASM eklenti yükleyici, izinler
│   ├── flowy-ytmusic/    # Yerleşik YouTube Music sağlayıcısı (rustypipe)
│   ├── flowy-store/      # SQLite (rusqlite), görsel önbelleği
│   └── flowy-jam/        # Birlikte dinleme istemcisi + saat eşleme
└── jam-server/           # Cloudflare Worker + Durable Objects (TypeScript)
```

- Async çalışma zamanı: tokio. Arayüz iş parçacığı asla ağ veya disk beklemez; arka plan görevleri sonuçlarını `slint::invoke_from_event_loop` ile arayüze iter.

### 5.2 Eklenti sözleşmesi

Spotube'daki ayrım izlenir (kod değil fikir): iki yetenek türü.

- **MetadataProvider:** `search`, `track`, `album`, `artist`, `playlist`, `home_feed` (öneri/keşif rafları).
- **AudioProvider:** `resolve_streams(track) -> Vec<AudioStream>` (URL, codec, bitrate, süre geçerliliği), isteğe bağlı `search`.
- İleride: `LyricsProvider` (ör. LRCLib), `ScrobbleProvider`.

Ortak modeller (`Track`, `Album`, `Artist`, `Playlist`, `Thumbnail`, `AudioStream`) `flowy-plugin-api` içinde; her nesne `provider_id` ile etiketlenir, böylece ileride Spotify bilgisi + YouTube sesi gibi çapraz eşleştirme eklenebilir.

- Yerleşik YouTube Music sağlayıcısı bu trait'leri doğrudan Rust'ta uygular (WASM değil, performans için).
- Harici eklentiler WASM modülü + `plugin.toml` manifest (ad, sürüm, api sürümü, yetenekler, izinler: `network:<alan>`, `storage`).
- Eklenti host'u ağ erişimini izinli alanlarla sınırlar, zaman aşımı ve bellek sınırı uygular.
- İlk sürümde eklentiler yerel klasörden yüklenir; çevrimiçi eklenti mağazası/keşfi kapsam dışı.

### 5.3 Arayüz, animasyon ve glassmorphism

**Renderer:** Skia + OpenGL (`winit-skia-opengl`) varsayılan, uygulama içinde sabitlenir. Faz 0 ölçümü (Slint 1.19.1): Skia wgpu/D3D12 ~175 MB boşta, Skia OpenGL ~105 MB, Skia software ~35 MB; GPU yollarında blur açık/kapalı ~280 FPS, software'de blur açıkken geçişlerde 43–60 FPS.
- **Hafif mod (ayar):** Skia software + saydamlık efektleri kapalı (~35 MB, ~88 FPS). Zayıf GPU veya düşük RAM için.
- Mica/Acrylic `window-vibrancy` ile çalıştığı doğrulandı; pencere oluştuktan sonra (Slint Timer ile) uygulanır, isteğe bağlı ayar.

**Glassmorphism ("hafif"):**
- Pencere zemini: albüm kapağından türetilmiş, önceden bulanıklaştırılmış büyük arka plan görüntüsü (Rust tarafında bir kez blur edilir, önbelleğe alınır). Şarkı değişince çapraz geçişle (crossfade) değişir. Bu, her karede canlı blur maliyeti olmadan derinlik verir.
- Cam paneller (kenar çubuğu, alt çalar çubuğu, açılır menüler, modal'lar): yarı saydam dolgu + ince açık kenarlık + Slint `backdrop-blur` (düşük sigma). Aynı anda ekranda en fazla birkaç blur alanı.
- Windows 11 Mica/Acrylic pencere zemini **doğrulanmamış** (window-vibrancy + `with_winit_window`); denenir, çalışmazsa yukarıdaki görüntü tabanlı zemin yeterlidir. Ana tasarım buna bağımlı değildir.
- Ayarlarda "Saydamlık efektleri" anahtarı: kapalıyken blur yerine düz yarı saydam dolgu (zayıf GPU'lar için).

**Animasyon ilkeleri:**
- Tüm durum değişimleri animasyonlu: sayfa geçişleri (kayma + solma), hover/basma ölçekleri, kuyruğa ekleme, ilerleme çubuğu, ses seviyesi, şarkı değişiminde kapak ve arka plan geçişi.
- Süreler 150–350 ms, ease-out/özel cubic-bezier eğrileri; yay (spring) hissi gereken yerlerde (çalar çubuğu genişleme, Şimdi Çalıyor açılışı) özel eğri.
- Kare hedefi: 60 FPS altına hiç düşmemek; yüksek yenileme hızı (120/144 Hz) Windows'ta **doğrulanmamış**, desteklenirse kullanılır.
- Listeler sanallaştırılır (Slint `ListView`), uzun listelerde kaydırma akıcı kalır.
- Kapaklar arka planda çözülüp küçültülür; arayüze hazır `slint::Image` gider, ana iş parçacığında görüntü çözme yok.

**Görsel yön:** Koyu tema öncelikli; eski Flowy'den hafifçe esinlenilebilir ama bağlayıcı değil. Spotify'ın yeşili/düzeni kopyalanmaz. Tasarım ayrıca hazırlanır (klişe listesi + referans + ekran görüntüsüyle ayrı tasarım incelemesi).

**Ekranlar (v1):**
- Ana sayfa (YouTube Music keşif rafları)
- Arama (anlık sonuçlar: şarkı, sanatçı, albüm, çalma listesi)
- Sanatçı sayfası, albüm sayfası, çalma listesi sayfası
- Kütüphane: beğenilen şarkılar, yerel çalma listeleri, son çalınanlar
- Şimdi Çalıyor (tam ekran, büyük kapak, bulanık zemin)
- Kuyruk paneli
- Jam paneli (oda oluştur/katıl, katılımcılar)
- Ayarlar (ses kalitesi, saydamlık, önbellek boyutu, eklentiler)
- Alt çalar çubuğu her zaman görünür

### 5.4 Ses hattı

1. AudioProvider akış URL'lerini döndürür; en iyi AAC/m4a akışı seçilir (kalite ayarına göre).
2. `flowy-audio` HTTP Range ile parça parça indirir (reqwest), halka arabelleğe yazar; seek = yeni Range isteği.
3. symphonia çözer, cpal ile çalınır; örnek hızı dönüştürme gerekirse `rubato`.
4. Sıradaki şarkı mevcut bitmeden önceden çözülmeye başlar (boşluksuz geçiş). Crossfade isteğe bağlı ayar.
5. Ses seviyesi normalleştirme: YouTube'un loudness bilgisi varsa kullanılır.
6. Akış URL'si süresi dolarsa sessizce yeniden çözümlenir.
7. Sistem medya tuşları ve Windows medya kontrolleri (SMTC): `souvlaki`.

### 5.5 Veri ve önbellek

- SQLite (`rusqlite`, WAL): beğenilenler, yerel çalma listeleri, geçmiş, ayarlar, sağlayıcı yanıt önbelleği (TTL'li).
- Görsel önbelleği: diskte boyutlandırılmış kapaklar + bellek içi LRU (bayt sınırlı, varsayılan ~32 MB).
- Çevrimdışı indirme v1 kapsamı dışı.

### 5.6 Birlikte dinleme (Jam)

- **Model:** Oda sahibi (host) oda açar, 6 karakterlik kod alır (karışabilen karakterler hariç alfabe, kriptografik rastgele). Arkadaş kodu girerek katılır.
- **Sunucu:** `jam-server/`, Cloudflare Worker + oda başına bir Durable Object, WebSocket. Sunucu yalnız durum aktarır, ses aktarmaz.
- **Senkron:** Host otoritesi. Oda durumu = `{track, kaynak, pozisyon_ms, sunucu_zamanı_ms, çalıyor_mu}` çapası; misafirler `pozisyon = pozisyon_ms + (sunucu_şimdi − sunucu_zamanı_ms)` ile hesaplar. NTP tarzı saat ofseti (en düşük gidiş-dönüşlü örnekler). Sapma eşiği aşılırsa misafir seek yapar.
- **Ses:** Her katılımcı aynı şarkıyı kendi bağlantısıyla aynı sağlayıcıdan çeker (host hangi kaynağı çalıyorsa o).
- **Yetkiler:** Varsayılan olarak herkes sıraya şarkı önerebilir/ekleyebilir; çal/duraklat/atla host'ta, host isterse herkese açar.
- **Sohbet:** Yok (Discord vb. kullanılır).
- **Güvenlik:** Oda kodu tahmin edilemez; oda başına katılımcı ve mesaj hızı sınırı; sunucu istemciden gelen host iddiasına güvenmez, host kimliği oda açılışında verilen gizli anahtarla doğrulanır. Boş oda belirli sürede kapanır.
- **Dağıtım:** Cloudflare hesabına deploy sahibinin onayıyla yapılır.

### 5.7 Performans hedefleri (benim önerim, ölçülerek doğrulanır)

- Soğuk açılıştan ilk etkileşime: < 500 ms.
- Boşta RAM (Windows working set): ≈ 130 MB'ı geçmez; çalarken ve bir albüm sayfası açıkken ≈ 160 MB'ı geçmez (sahibinin kararı 2026-12-11, Faz 0 ölçümüne göre; her koşulda Spotify masaüstünden belirgin az). "Hafif mod": ≈ 40 MB.
- Arama tuşlaması → sonuç: ağ hariç < 16 ms arayüz tepkisi.
- Kaydırma ve geçişlerde 60 FPS altına düşmemek.

### 5.8 Açık kaynak ve dağıtım

- Lisans (benim kararım, değiştirilebilir): **GPL-3.0-or-later**. Gerekçe: Slint'in GPLv3 seçeneğiyle doğrudan uyumlu, ek atıf şartı yok; çatallanmaların da açık kalmasını sağlar. (Alternatif: MIT + Slint royalty-free lisansı, uygulamada "Made with Slint" atfı gerekir.)
- GitHub'da açık repo; public yapma ve sürüm yayını sahibinin onayıyla.
- Windows kurulum paketi (MSI veya Inno/NSIS) ve taşınabilir zip; ileride winget.

## 6. Yol haritası (benim önerim)

1. **Faz 1 — Çekirdek çalar:** workspace, eklenti sözleşmesi (trait'ler), yerleşik YouTube Music sağlayıcısı, ses hattı, kuyruk, ana ekranlar, glass + animasyon sistemi, SQLite, medya tuşları. Performans hedefleri ölçülür.
2. **Faz 2 — Eklenti host'u:** WASM yükleyici, izinler, örnek eklenti (ör. LRCLib şarkı sözü), Ayarlar > Eklentiler.
3. **Faz 3 — Jam:** jam-server + istemci + Jam paneli.
4. Sonrası: başka sağlayıcılar (Spotify bilgisi, MusicBrainz, yerel dosyalar, Jellyfin/Subsonic), çevrimdışı indirme, Linux/macOS.

## 6.1 İnceleme sonrası netleştirilenler (benim kararlarım)

- **Faz 0 — YouTube spike'ı (ilk iş):** rustypipe ile oturum açmadan arama + AAC/m4a (itag 140) akış URL'si alıp symphonia ile çalabildiğimizi kanıtlayan küçük bir deneme. İmza çözme / PO-token gereksinimi burada ortaya çıkar. Başarısızsa yedek yol: `yt-dlp` alt süreci yalnız akış URL'si çözümü için. Uygulamanın geri kalanı bu kanıttan sonra başlar.
- **Eklenti sözleşmesi WASM sınırına göre şekillenir:** trait'ler Faz 1'den itibaren serileştirilebilir (serde) girdi/çıktı alır, referans/yaşam süresi sızdırmaz, tüm çağrılar async ve zaman aşımlı. Böylece Faz 2'de yerleşik sağlayıcı ile WASM eklentisi aynı sözleşmeyi kullanır, yeniden yazım gerekmez.
- **Performans hedefleri ölçüt değil hedeftir:** Sahibinin bilgisayarında ölçülür ve her fazda raporlanır. Çakışmada efekt geri çekilir, akıcılık korunur. "Saydamlık efektleri" varsayılan açık; ölçülen FPS düşükse otomatik kapanır.
- **Ses:** Boşluksuz geçiş "en iyi çaba" (sıradaki önceden çözülür, AAC priming/padding mükemmel olmayabilir). Crossfade Faz 1'de yok, sonraya; ses motoru yine de ileride iki kaynak karıştırmaya izin verecek şekilde tek bir karıştırıcı (mixer) üzerinden çalar.
- **Jam ayrıntıları:**
  - Oda boyutu en fazla 10 kişi (arkadaş grubu).
  - Kuyruk ve çapa sunucuda (Durable Object) tutulur; geç katılan veya bağlantısı kopan yeniden bağlanınca tam durumu alır.
  - Host ayrılırsa oda duraklar; 60 sn içinde dönmezse host yetkisi en eski katılımcıya geçer.
  - Bir misafir şarkıyı çalamazsa (bölge/akış hatası) kendi ekranında "senin için çalınamadı" görür, oda devam eder; o misafir sıradaki şarkıda yeniden eşlenir. Geride kalan misafir için oda beklemez.
  - Kimlik doğrulama: oda kodu + host gizli anahtarı yeterli; hesap yok. Cloudflare ücretsiz katmanı hedeflenir: kalp atışı 15 sn, saat eşleme katılımda 5 örnek + dakikada 1.
- **Faz 1 teslimi:** yerelde çalışan uygulama + GitHub Actions'ta build/test/clippy. Kurulum paketi Faz 1 sonunda, CI'da performans ölçümü yok (yerelde betikle).

## 6.1.1 Faz 0 ses sonucu (2026-12-11)

- rustypipe 0.11.4 arama ve bilgi için çalışıyor (oturumsuz). Ancak verdiği iOS akış adresi ilk 1 MiB'tan sonra 403 dönüyor (PO token eklemek de çözmedi); diğer rustypipe istemcileri imza çözemiyor.
- Çalışan yol: oynatma adresini Flowy kendisi alır: `youtubei/v1/player` isteği VISIONOS istemci bağlamıyla, rustypipe'tan gelen `visitorData` ile. Sonuç sınırsız itag 140 AAC adresi; 1 MiB'lık Range parçalarıyla okunur. Ölçüm: ilk sese ~2,2–2,8 sn (1,5 sn'si ölü düğüm beklemesi), seek 7–26 ms, tepe RAM ~31 MB.
- Bu yüzden `flowy-ytmusic` iki katmanlıdır: bilgi = rustypipe; oynatma adresi = Flowy'nin kendi istemci-bağlamı modülü, birden çok bağlamı sırayla deneyebilecek şekilde (VISIONOS → yt-dlp alt süreci yedeği).
- Googlevideo düğüm yedeği zorunlu: bağlanma zaman aşımı 1,5 sn, sonra `mn=` ikinci düğüm; çalışan düğüm hatırlanır.

## 6.2 YouTube Music oturumu ve reklamsızlık (sahibinin kararı)

- **İkisi de olacak:** Varsayılan oturumsuz (arama, gezme, çalma, Flowy'nin yerel kütüphanesi). İsteğe bağlı "YouTube Music hesabını bağla": beğeniler, çalma listeleri ve kişisel ana sayfa gelir.
- **Reklamsızlık en önemli şart:** Flowy ses akışını doğrudan çeker, YouTube oynatıcısını kullanmaz; bu yüzden hem oturumsuz hem oturumlu modda reklam hiç çalınmaz/gösterilmez. Uygulamaya hiçbir reklam, izleyici (tracker) veya telemetri eklenmez. Bu bir kabul ölçütüdür: test sırasında reklam segmenti veya reklam isteği görülürse hata sayılır.
- **Giriş yöntemi:** rustypipe'ın desteklediği yol (OAuth cihaz kodu veya tarayıcı çerezi içe aktarma) Faz 0 spike'ında doğrulanır. Oturum bilgisi yalnız Windows Kimlik Bilgisi Yöneticisi'nde (`keyring` crate) tutulur; diske, loga veya SQLite'a düz metin yazılmaz. Arayüzde hesabın işaretlenme riski bağlarken bir kez açıkça söylenir.
- **Sıra:** Hesap bağlama Faz 1'in son maddesi; çekirdek oturumsuz akış önce biter.

## 7. Uygulayıcıya bırakılanlar

- Crate'lerin kesin sürümleri, iç modül yapısı, hata türleri.
- Extism mi doğrudan wasmtime mı (Faz 2 başında küçük karşılaştırma ile).
- Animasyon eğrilerinin kesin değerleri (tasarım incelemesinde ayarlanır).
- Kurulum paketi aracı.
- Test stratejisi ayrıntıları (çekirdek mantık için birim testleri, sağlayıcı için kayıtlı yanıtlarla testler, performans hedefleri için ölçüm betiği).
